//! The control-mode socket server.
//!
//! One Unix socket, one accept loop, one thread-per-client writer. Pane output
//! is pushed to connected clients from the PTY reader callback as bytes arrive
//! — there is no polling anywhere in this path, which is the whole point of
//! the module (see `par-mux.md`). Command dispatch itself lives in
//! `crate::mux::dispatch`: this module hands each parsed command over and
//! keeps the accept loop, client threads, and broadcast sinks.

#[cfg(test)]
use crate::mux::command::parse_command;
use crate::mux::command::{parse_line, Line};
use crate::mux::config::EffectiveConfig;
use crate::mux::dispatch::{
    dispatch_command, hidden_keyboard_token, program_colors, replay_reply_body_with_history,
    replay_reply_flags, workspace_roster_changed, workspace_roster_fingerprint, Ctx,
};
use crate::mux::emit::{emit, emit_block};
use crate::mux::ids::{PaneId, WindowId};
use crate::mux::ipc::{
    accept_connection, bind_local_listener, prepare_socket_path, ConnectionAbort, LocalListener,
    LocalStream,
};
use crate::mux::pane::{OutputSink, ShellPaneFactory};
use crate::mux::persist::{save_owned_state, PersistState, SaveOrigin};
use crate::mux::tree::MuxTree;
use par_term_emu_core::tmux_control::TmuxNotification;
// The Windows LocalListener wrapper exposes accept/set_nonblocking as
// inherent methods, so the trait import is only reachable — and only used —
// on Unix.
#[cfg(unix)]
use interprocess::local_socket::traits::Listener as _;
use interprocess::TryClone as _;
use parking_lot::Mutex;
use std::io::{BufRead, BufReader, Write};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The least time between two scrapes — the fallback state pass over panes
/// whose agent reports no state hook (par-mux.md Phase 5 scrape tier). A
/// scrape runs when something changed (a pane's output, a command) and
/// this long has passed since the last one, so a pane that floods costs
/// one scrape a second. It used to run on this interval whether or not
/// anything had changed.
const SCRAPE_INTERVAL: Duration = Duration::from_secs(1);

/// How long the cadence worker waits before it scrapes with nothing having
/// asked for it: the backstop for a change that sends no wake, where the
/// scrape used to run every second.
const SCRAPE_BACKSTOP: Duration = Duration::from_secs(30);

/// How often the cadence worker runs the pane reaper when nothing woke it.
/// The reaper is the pass that closes panes whose child exited (tmux
/// semantics: a pane dies with its process). A pane's exit wakes the worker
/// at once ([`note_pane_exit`]): on Unix through the reader seeing the end
/// of its output, on Windows through a wait on the process handle, since
/// the ConPTY reader never sees that end. So this pass is only the backstop
/// for an exit that sends no wake: a pane whose child left while one of
/// its background jobs still holds the terminal open, so the reader never
/// sees the end of its output, or a pane whose wait could not be registered.
const REAP_INTERVAL: Duration = Duration::from_secs(5);

/// The cadence worker's tick while plugin hook children are tracked: their
/// deadlines can be as short as 1 ms, so it keeps this short cadence then.
/// With none tracked the worker sleeps to its next deadline instead
/// (IMP-004: a 10 ms tick made an idle daemon's two busiest threads).
const CADENCE_TICK: Duration = Duration::from_millis(10);

/// How long a persisting daemon tolerates an empty tree — zero sessions
/// (connected clients notwithstanding), or only dead panes with no client
/// connected — before exiting (tmux's `exit-empty`: the last session dying
/// under an attached client still ends the server, and the client learns
/// through the broadcast %exit). The grace keeps the two races it could
/// lose won instead: a session created (or a pane respawned) within the
/// window resets the clock, and a logout's SIGTERM — which follows pane
/// deaths within moments — beats the grace, so the reboot-race resurrection
/// ([`SaveOrigin::Shutdown`]) stays intact. `daemon.exit-empty = false`
/// (the live config) holds the daemon past the grace however long it sits
/// empty.
#[cfg(not(test))]
const EXIT_EMPTY_GRACE: Duration = Duration::from_secs(5);

/// Tests run the accept loop for real; a 5 s grace would dominate every
/// test's runtime.
#[cfg(test)]
const EXIT_EMPTY_GRACE: Duration = Duration::from_millis(300);

/// Per-client broadcast queue byte budget (ARC-011, byte-budgeted: the
/// 4096-line cap it replaced pinned an amount of memory that swings with
/// the line size — short PTY fragments (~40 B per line, the shape a
/// loaded host's read fragmentation produces) crossed 4096 lines at only
/// ~160 KiB and evicted a modestly lagging observer mid-flood, its
/// payload tail never arriving; full-size lines pinned ~128 MiB at the
/// same count). A `%output` line carries one PTY read (up to 16 KiB raw,
/// roughly doubled by escape encoding), so a stalled client pins a known
/// amount at most before eviction; past that it is disconnected — and
/// the disconnect frees the queue (ENH-012) — rather than growing the
/// daemon without bound (tmux's own policy for a control client that
/// stops draining). A flood of short fragments stays under this budget
/// by orders of magnitude (`flood_short_lines_do_not_evict_a_lagging_
/// observer` in `tests/mux_attach.rs`).
/// cap: Bytes of broadcast lines queued per control-socket client before the daemon evicts it.
const CLIENT_QUEUE_BYTES: usize = 8 * 1024 * 1024;

/// Aggregate byte bound across every connected client's broadcast queue
/// (ARC-008): the per-client budget alone lets K stalled clients pin
/// K x CLIENT_QUEUE_BYTES. When the summed queue byte counters cross
/// this line, the client holding the DEEPEST queue is evicted — the
/// stalled one — while live clients keep draining. A counter only grows
/// while pushes outpace a client's writer, so crossing the aggregate
/// takes a genuine multi-client stall; and a client queued under
/// `CLIENT_QUEUE_BYTES / 4` is never the victim, so a healthy crowd of
/// shallow queues cannot be murdered by the sum of their small shares.
/// cap: Bytes of broadcast lines queued across all control-socket clients before the daemon evicts the deepest queue.
const CLIENT_QUEUE_AGGREGATE_BYTES: usize = CLIENT_QUEUE_BYTES * 2;

/// The smallest real broadcast line: a `%output` line's framing alone
/// (`%output %N ` prefix, escape expansion, the `\n`) stays above this,
/// so the item bound below never binds before the byte budget for a
/// real line shape.
const MIN_BROADCAST_LINE_BYTES: usize = 16;

/// The per-client queue's item bound: a pathological backstop derived from
/// the byte budget at [`MIN_BROADCAST_LINE_BYTES`]. Real lines exceed the
/// minimum, so the byte budget binds first for every real line shape and the
/// item bound only fires for degenerate sub-minimum fragments, and for a
/// client that pipelines commands without reading the replies. The queue is
/// an unbounded crossbeam list channel that allocates lazily, so the bound is
/// checked against its length instead of being preallocated: a std
/// `sync_channel` of this size reserves 16 MiB per connection up front.
/// cap: Broadcast queue items per control-socket client before the daemon evicts it (backstop to the CLIENT_QUEUE_BYTES budget).
const CLIENT_QUEUE_MAX_ITEMS: usize = CLIENT_QUEUE_BYTES / MIN_BROADCAST_LINE_BYTES;

/// A hook connection is one frame in, one reply out, so a connection whose
/// undelivered replies pass this budget has stopped reading. Hook
/// connections never join the broadcast set, so the fan-out's eviction
/// never sees them; the hook path enforces this bound itself and closes
/// the connection.
/// cap: Bytes of undelivered replies queued for one hook connection before the daemon closes it.
const HOOK_QUEUE_BYTES: usize = 64 * 1024;

/// The sending half of a control client's queue.
pub(crate) type ClientTx = crossbeam_channel::Sender<String>;

/// The receiving half of a control client's queue.
pub(crate) type ClientRx = crossbeam_channel::Receiver<String>;

/// The sending half of the persist worker's inbox: one `(number, origin,
/// state)` per save request, numbered by [`collect_save`]. A crossbeam channel so the worker can wait on it and on its
/// exit signal together, woken by a save and by nothing else.
pub(crate) type PersistTx = crossbeam_channel::Sender<(u64, SaveOrigin, PersistState)>;

/// The receiving half of the persist worker's inbox.
pub(crate) type PersistRx = crossbeam_channel::Receiver<(u64, SaveOrigin, PersistState)>;

/// Collect a save capture and number it under one tree-lock hold. Captures
/// finish off the lock and can reach the worker out of order; the number is
/// their true order. It counts outside the tree, which `load-layout` replaces.
pub(crate) fn collect_save(tree: &Mutex<MuxTree>) -> (u64, crate::mux::persist::PersistCapture) {
    static CAPTURES: AtomicU64 = AtomicU64::new(1);
    crate::mux::tree::with_tree(tree, |tree| {
        let number = CAPTURES.fetch_add(1, Ordering::Relaxed);
        (number, tree.collect_persist_capture())
    })
}

/// A fresh client queue. Unbounded and lazily allocated, so an idle
/// connection costs a few hundred bytes; depth is policed against
/// [`CLIENT_QUEUE_MAX_ITEMS`] by the fan-out and the read loop.
pub(crate) fn client_channel() -> (ClientTx, ClientRx) {
    crossbeam_channel::unbounded()
}

/// Per-line byte budget for the control-socket read loop (SEC-104). A line
/// is accumulated until its newline, so without a budget a client streaming
/// an unterminated line grows the daemon's memory until the socket closes.
/// Over budget answers one `%error` block and closes the connection — same
/// exposure class as the queue depth above (peer-euid-verified same user),
/// so this bounds accidental growth, not an adversary.
/// cap: Bytes accumulated from one control-socket client line before the daemon closes it.
const MAX_CONTROL_LINE_BYTES: usize = 1024 * 1024;

/// How long a control-socket line may sit partly received with no new bytes
/// before the daemon closes the connection. The line budget above bounds
/// one line's size, not how long a client may hold it: without a stall
/// bound a few hundred clients each parking a nearly full line pin that
/// memory until they hang up. A connection that is merely idle between
/// lines is not affected.
/// cap: Seconds a control-socket line may stay partly received with no new bytes before the daemon closes the connection.
const PARTIAL_LINE_STALL: Duration = Duration::from_secs(10);

/// How long shutdown waits for the host-probe worker before detaching it
/// (SEC-133).
const PROBE_JOIN_BOUND: Duration = Duration::from_secs(1);

/// How long shutdown waits for replies still owed to clients. Only a client
/// that does not read costs any of it.
const REPLY_FLUSH_BOUND: Duration = Duration::from_secs(2);

/// The badge refresher's shutdown join bound: a `git status` read may be
/// in flight (bounded at 2 s), plus slack.
const BADGE_JOIN_BOUND: Duration = Duration::from_secs(3);

/// The cadence worker's shutdown join bound (SEC-133): the worker is woken
/// with the shutdown request, so the bound covers one pass plus whatever
/// duty it is mid-flight in.
const CADENCE_JOIN_BOUND: Duration = Duration::from_secs(3);

/// How long the accept path backs off from a transient accept fault (a
/// full descriptor table, a connection that vanished before acceptance)
/// before it accepts again.
const ACCEPT_FAULT_BACKOFF: Duration = Duration::from_secs(1);

/// The Windows accept thread's shutdown join bound: the loop's nudge
/// connection ends its `accept` at once, unless the thread is in a backoff
/// from a transient fault.
#[cfg(windows)]
const ACCEPTOR_JOIN_BOUND: Duration = Duration::from_secs(3);

/// How long the connection that ends the Windows accept thread stays
/// connected before it gives up on its own.
#[cfg(windows)]
const NUDGE_PATIENCE: Duration = Duration::from_secs(5);

/// How often an evicted client's connection threads re-check the eviction
/// flag. Both the writer and the reader of a connection run with
/// send/recv timeouts of this length, so eviction tears a wedged client
/// down within about two polls even though a blocked socket call cannot
/// be interrupted from outside.
const EVICTION_POLL: Duration = Duration::from_millis(200);

/// Monotonic client ids, so a disconnecting client's broadcast sender can be
/// removed eagerly rather than waiting for the next broadcast to fail.
static CLIENT_SEQ: AtomicU64 = AtomicU64::new(0);

// Server seams (ARC-003): line protocol plumbing, the per-client thread,
// broadcast/reply sinks, dead-pane reaping, and the hook-only pane endpoints.
// The accept loop (`MuxServer`) stays here, on the wake primitives in
// `wake` (IMP-004) and, on Windows, the accept thread in `accept`.
#[cfg(windows)]
mod accept;
mod admission;
mod broadcast;
mod client;
mod endpoint;
mod protocol;
mod reap;
pub(crate) mod wake;
#[cfg(windows)]
use accept::{AcceptFeed, Incoming};
use broadcast::*;
pub(crate) use broadcast::{
    broadcast_layout_change, broadcast_notification, capture_range, layout_change_notification,
    pane_output_sink, record_and_broadcast, replay_pane_exited_lines, replay_window_add_lines,
    window_add_notification, OutputEpoch,
};
use client::*;
pub(crate) use endpoint::PaneEndpoint;
use endpoint::*;
pub use endpoint::{sweep_pane_endpoint_remnants, sweep_pane_endpoints_at_shutdown};
use protocol::*;
// The attach client's reader reuses the daemon's bounded-line helper
// (ENH-058): one definition, two sides of the socket.
pub(crate) use protocol::{fill_line_bounded, is_poll_wake, LineFill};
use reap::*;
pub use wake::ShutdownSignal;
#[cfg(unix)]
use wake::{wait_readable, Waited, WakePipe};

/// Connected clients' broadcast senders, keyed by their monotonic id.
/// One registered control client: its identity, its bounded queue sender
/// (ARC-011), its queued-line counter (ARC-008 — incremented by the
/// fan-out's successful pushes, decremented by the writer as lines drain;
/// the sum across entries is the aggregate the eviction bound checks), the
/// eviction flag [`push_to_clients`] sets when the queue overflows — the
/// connection's own threads poll it to tear down (ENH-012) — and the
/// abort handle that unblocks those threads on Windows, where no timeout
/// ever wakes them. The last field is whether this connection subscribes to
/// live pane output, fixed at registration.
pub(crate) type ClientEntry = (
    u64,
    ClientTx,
    Arc<AtomicUsize>,
    Arc<AtomicBool>,
    ConnectionAbort,
    bool,
);
pub(crate) type Clients = Arc<Mutex<Vec<ClientEntry>>>;

/// Why the accept loop ended — the final save's snapshot semantics hang on
/// the difference between a requested shutdown (any emptiness may be the
/// reboot race) and an exit-when-empty (the emptiness is deliberate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopExit {
    /// SIGTERM or `kill-server` raised the shutdown flag.
    Requested,
    /// A listener fault ended the loop.
    Fault,
    /// An empty tree — zero sessions, or only dead panes with no client
    /// connected — held past [`EXIT_EMPTY_GRACE`]: tmux's exit-empty.
    Empty,
}

/// A control-mode multiplexer server listening on a local socket.
pub struct MuxServer {
    /// Behind an `Arc` because the Windows accept thread accepts on it too.
    listener: Arc<LocalListener>,
    path: PathBuf,
    tree: Arc<Mutex<MuxTree>>,
    clients: Clients,
    /// Per-instance shutdown request (ARC-016): the flag every loop checks
    /// and the wake that reaches each one. The binary's signal handler
    /// reaches it through [`Self::shutdown_signal`].
    shutdown: ShutdownSignal,
    /// Set once [`Self::shutdown_handle`] has handed out the plain flag: a
    /// bare store cannot wake a parked loop, so from then on the accept
    /// loop keeps the 10 ms idle poll every server had before IMP-004.
    legacy_poll: AtomicBool,
    /// ENH-039: connections accepted by the tree's pane endpoints (the
    /// opt-in `--pane-endpoints` mode), forwarded by their accept threads
    /// through [`pane_endpoint_channel`]; drained and served by the accept
    /// loop after each of its waits. `None` = the mode is off.
    pane_connections: Option<PaneEndpointRx>,
    reader_admission: admission::ReaderAdmission,
    /// The daemon's applied settings (`reload-config` diffs against and
    /// reports from this copy). `None` when the embedder did not set one —
    /// `reload-config` then answers with an explicit error rather than a
    /// fake reload.
    config: Option<Arc<Mutex<crate::mux::config::EffectiveConfig>>>,
    /// The daemon-wide output epoch (see `pane_output_sink`): bumped by
    /// every `%output` fan-out, read by the pane-stream seed's race check.
    output_epoch: OutputEpoch,
    /// The cadence worker's reap backstop ([`REAP_INTERVAL`]; tests lengthen it).
    reap_interval: Duration,
    /// The cadence worker's scrape backstop ([`SCRAPE_BACKSTOP`]; tests
    /// lengthen it).
    scrape_backstop: Duration,
    /// The in-flight dispatch counter (PM-013): every command execution
    /// raises it, so the shutdown save can order itself after every
    /// acknowledged command and mutating commands are fenced once the
    /// shutdown is requested.
    in_flight: Arc<InFlight>,
    /// Test seam: how many times each idle loop was ended by its backstop
    /// rather than by a wake, and the passes the cadence worker ran.
    #[cfg(test)]
    idle: Arc<IdleCounters>,
    /// Test seam (Windows): where a test sends the accept thread's reports.
    #[cfg(all(test, windows))]
    accept_faults: Arc<Mutex<Option<crossbeam_channel::Sender<accept::AcceptReport>>>>,
    /// Makes the persist worker's thread spawn fail.
    #[cfg(test)]
    fail_worker_spawn: bool,
    /// Makes the badge and probe threads' spawns fail.
    #[cfg(test)]
    fail_optional_spawns: bool,
    /// Makes the cadence thread's spawn fail.
    #[cfg(test)]
    fail_cadence_spawn: bool,
}

/// The idle loops' backstop timeouts, for the tests that pin that an idle
/// server's loops are woken by something and not by their own timers.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct IdleCounters {
    /// Accept-loop waits that ran to their own deadline. There is none to
    /// run to any more: only a server on the legacy poll has one.
    pub(crate) accept_rechecks: AtomicU64,
    /// Cadence sleeps that ran to their deadline.
    pub(crate) cadence_deadlines: AtomicU64,
    /// Passes the cadence worker ran, woken or by deadline.
    pub(crate) passes: AtomicU64,
    /// Scrape passes the cadence worker ran.
    pub(crate) scrapes: AtomicU64,
    /// Passes in which the cadence worker parked on a scrape deadline:
    /// output or a wake waiting behind [`SCRAPE_INTERVAL`], or the backstop.
    pub(crate) scrape_deadlines: AtomicU64,
    /// Passes in which the cadence worker parked on the progress interval.
    pub(crate) progress_deadlines: AtomicU64,
}

impl MuxServer {
    /// Bind to `path`, refusing a path a live server already owns and
    /// reclaiming one only a stale remnant holds.
    ///
    /// Access control is the transport's: mode `0600` on Unix, an owner-only
    /// security descriptor on Windows — see [`crate::mux::ipc`].
    pub fn bind(path: &Path) -> std::io::Result<Self> {
        // The factory exports the socket path so panes it spawns can run
        // hook scripts that report back (the Phase 5 env contract).
        let factory = ShellPaneFactory {
            socket_path: Some(path.to_string_lossy().into_owned()),
            ..ShellPaneFactory::default()
        };
        Self::bind_with_tree(path, MuxTree::new(Box::new(factory)))
    }

    /// [`Self::bind`] serving an already-built `tree` — the restore path
    /// (D3.5): the daemon startup rebuilt the tree from persisted state via
    /// [`crate::mux::persist::PersistState`], and this server serves it
    /// instead of a fresh one. Every restored pane is wired to push its
    /// output to connected clients exactly as a newly created pane is.
    pub fn bind_with_tree(path: &Path, tree: MuxTree) -> std::io::Result<Self> {
        #[cfg(unix)]
        raise_nofile_soft_limit();
        // PT-020: after the soft-limit raise, take the descriptor pool the
        // pane-spawn gate spends from — the accept loop keeps its reserve
        // even when the hard limit itself is small.
        #[cfg(unix)]
        crate::mux::fd_reserve::arm();
        // The tree's programs are already running: a start that fails here
        // takes them with it.
        let tree = Arc::new(Mutex::new(tree));
        let (listener, shutdown) = prepare_socket_path(path)
            .and_then(|()| bind_local_listener(path))
            .and_then(|listener| Ok((Arc::new(listener), ShutdownSignal::new()?)))
            .inspect_err(|_| kill_panes(&tree))?;
        // PM-018: a save-failed marker left by a previous daemon on this
        // socket describes THAT daemon's exit, not this one's — drop it.
        let _ = std::fs::remove_file(save_failed_marker(path));

        let clients: Clients = Arc::new(Mutex::new(Vec::new()));
        let output_epoch: OutputEpoch = Arc::default();
        wire_all_pane_outputs(&tree, &clients, &output_epoch);

        Ok(Self {
            listener,
            path: path.to_path_buf(),
            tree,
            clients,
            shutdown,
            legacy_poll: AtomicBool::new(false),
            pane_connections: None,
            reader_admission: admission::ReaderAdmission::default(),
            config: None,
            output_epoch,
            reap_interval: REAP_INTERVAL,
            scrape_backstop: SCRAPE_BACKSTOP,
            in_flight: Arc::default(),
            #[cfg(test)]
            idle: Arc::default(),
            #[cfg(all(test, windows))]
            accept_faults: Arc::default(),
            #[cfg(test)]
            fail_worker_spawn: false,
            #[cfg(test)]
            fail_optional_spawns: false,
            #[cfg(test)]
            fail_cadence_spawn: false,
        })
    }

    /// [`Self::bind_with_tree`] serving pane endpoints too (ENH-039): the
    /// daemon's `--pane-endpoints` mode wires the factory half of
    /// [`pane_endpoint_channel`] into its pane factory and hands the
    /// server half here. Connections the endpoints accept are answered for
    /// their pane only — the four hook-report methods — never as control
    /// commands.
    pub fn bind_with_tree_and_pane_endpoints(
        path: &Path,
        tree: MuxTree,
        pane_connections: PaneEndpointRx,
    ) -> std::io::Result<Self> {
        let mut server = Self::bind_with_tree(path, tree)?;
        #[cfg(unix)]
        let mut pane_connections = pane_connections;
        #[cfg(unix)]
        pane_connections.set_wake(Arc::clone(server.shutdown.pipe()));
        server.pane_connections = Some(pane_connections);
        Ok(server)
    }

    /// Apply the startup reader limit and publish the daemon's applied
    /// settings for `reload-config`. Call after bind, before
    /// `run`/`run_persisting`.
    pub fn set_config(&mut self, config: Arc<Mutex<EffectiveConfig>>) {
        let limit = std::num::NonZeroUsize::new(config.lock().max_active_readers);
        self.reader_admission.set_limit(limit);
        self.config = Some(config);
    }

    /// The path this server is listening on.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Lengthen what the idle loops wait for before they look on their own
    /// (tests): the cadence worker's reap backstop and its scrape
    /// backstop. With both far away, a loop that still reacts does so
    /// because something woke it.
    #[cfg(test)]
    pub(crate) fn set_idle_backstops(
        &mut self,
        reap_interval: Duration,
        scrape_backstop: Duration,
    ) {
        self.reap_interval = reap_interval;
        self.scrape_backstop = scrape_backstop;
    }

    /// The idle loops' backstop counts ([`IdleCounters`]), readable while
    /// the server serves (tests).
    #[cfg(test)]
    pub(crate) fn idle_counts(&self) -> Arc<IdleCounters> {
        Arc::clone(&self.idle)
    }

    /// A test's handle for making the accept loop take its fault path.
    #[cfg(all(test, windows))]
    fn accept_fault_injector(&self) -> accept::AcceptFaultInjector {
        accept::AcceptFaultInjector::new(Arc::clone(&self.accept_faults))
    }

    /// Accept connections until the listener is closed or shutdown is
    /// requested, with no on-disk persistence — the embedding choice for
    /// tests and in-process use. The daemon binary runs
    /// [`Self::run_persisting`] instead (D3.3).
    pub fn run(self) {
        if let Err(err) = self.run_with_state_path(None) {
            log::error!("par-mux: {err}");
        }
        self.in_flight.wait_for_replies(REPLY_FLUSH_BOUND);
        release_socket_path(&self.path);
    }

    /// [`Self::run`] with the whole state atomically saved to `state_path`
    /// after every mutating dispatch — the mode the `par-mux` daemon runs
    /// in. On a requested shutdown (Task 3.5) a final save captures content
    /// that arrived since the last structural one, so a clean SIGTERM never
    /// loses the last window; a listener fault that ends the loop takes the
    /// same save on its way out, so an accept error never silently discards
    /// unsaved work. An exit-when-empty (below: no sessions or only dead
    /// panes, whatever clients are attached) saves with [`SaveOrigin::ShutdownEmpty`]:
    /// an empty tree clears the last-good snapshot, while an all-dead tree
    /// refreshes it so the next start respawns those panes.
    /// Callers resolve the path with
    /// [`crate::mux::persist::state_file_path`].
    pub fn run_persisting(self, state_path: PathBuf) {
        if let Err(err) = self.try_run_persisting(state_path) {
            log::error!("par-mux: {err}");
        }
    }

    /// [`Self::run_persisting`], reporting a server that could not start its
    /// worker threads. It has served nothing then, the state file is left as
    /// it was, and the socket is released.
    pub fn try_run_persisting(self, state_path: PathBuf) -> std::io::Result<()> {
        self.try_run_persisting_in_place(state_path)
    }

    /// [`Self::try_run_persisting`] that leaves the server alive. Dropping a
    /// pane waits up to 2 s for its reader thread, which cannot finish while
    /// a detached child holds the pane's terminal, so a process about to exit
    /// must not drop them.
    pub fn try_run_persisting_in_place(&self, state_path: PathBuf) -> std::io::Result<()> {
        let exit = self.run_with_state_path(Some(state_path.clone()));
        let exit = match exit {
            Ok(exit) => exit,
            Err(err) => {
                // A hangup from a later drop is not enough for every
                // program, and the next start resumes what still runs.
                kill_panes(&self.tree);
                release_socket_path(&self.path);
                return Err(err);
            }
        };
        // The exit reason on the record: this line is the difference
        // between "the daemon died several times today" staying a mystery
        // and becoming a one-log-look diagnosis (the 2026-10-27 crash-loop
        // forensics had no exit evidence at all).
        log::info!(
            "par-mux: daemon exiting ({})",
            match exit {
                LoopExit::Empty => "exit-when-empty",
                LoopExit::Fault => "listener fault",
                LoopExit::Requested => "stop request",
            }
        );
        // The final save needs descriptors, and no pane will want them.
        #[cfg(unix)]
        crate::mux::fd_reserve::release();
        let origin = match exit {
            LoopExit::Empty => SaveOrigin::ShutdownEmpty,
            LoopExit::Fault | LoopExit::Requested => SaveOrigin::Shutdown,
        };
        // PM-013: the save must snapshot everything the daemon ever
        // acknowledged — wait (bounded) for every in-flight dispatch to
        // finish before capturing. Mutating commands are fenced once the
        // shutdown is requested, so this window only drains work that
        // started before it.
        let drain_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while self.in_flight.dispatching.load(Ordering::Relaxed) > 0
            && std::time::Instant::now() < drain_deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if let Err(err) = crate::mux::persist::save_off_lock(&self.tree, &state_path, origin) {
            log::error!("par-mux: final state save failed: {err}");
            // PM-018: carry the failure to the stopping client — the
            // reply was already sent before this save ran, so a marker
            // next to the socket is what `--stop`/`--restart` reads when
            // the daemon is gone.
            let _ = std::fs::write(save_failed_marker(&self.path), err.to_string());
        }
        // Every pane's kill escalation finishes before the process can exit.
        kill_panes(&self.tree);
        // The writer threads die with the process, and the `kill-server`
        // reply may still be in one's queue.
        self.in_flight.wait_for_replies(REPLY_FLUSH_BOUND);
        // The socket path is released only AFTER the final save is on disk.
        // `par-mux --stop`/`--restart` waits for the socket to stop
        // accepting, so an unlink inside the accept-loop teardown made that
        // wait return before this save ran — the next daemon's restore could
        // then read a missing or stale state file (the intermittent
        // "fresh daemon came up empty" handoff bug).
        release_socket_path(&self.path);
        Ok(())
    }

    /// A shareable handle to this server's shutdown flag (ARC-016): storing
    /// `true` stops this instance's accept loop. One atomic store, so a
    /// signal handler may write it directly. Instances are independent — a
    /// handle cannot stop another server in the same process.
    ///
    /// A bare store cannot wake a loop that is parked. A server that handed
    /// out this handle therefore keeps its accept loop on a 10 ms idle poll,
    /// the behavior every server had before IMP-004, and the other loops
    /// end when that loop wakes them on its way out.
    /// [`Self::shutdown_signal`] is the handle that wakes them all at once.
    pub fn shutdown_handle(&self) -> Arc<AtomicBool> {
        self.legacy_poll.store(true, Ordering::Relaxed);
        Arc::clone(self.shutdown.flag())
    }

    /// This server's shutdown request with its wake (IMP-004):
    /// [`ShutdownSignal::request`] ends the accept loop, the cadence,
    /// host-probe and git-badge workers at once, each where it is parked.
    pub fn shutdown_signal(&self) -> ShutdownSignal {
        self.shutdown.clone()
    }

    fn run_with_state_path(&self, state_path: Option<PathBuf>) -> std::io::Result<LoopExit> {
        // The loop must be able to NOTICE a shutdown request while idle,
        // but `accept` transparently retries EINTR, so a blocking accept
        // never returns on a signal (observed: the daemon ignored SIGTERM
        // entirely). Nonblocking accept is the escape: between connections
        // the loop parks in `poll(2)` on the listener and on the wake pipe
        // (`wait_for_work`), and a shutdown request writes to the pipe.
        // This poll is on the ACCEPT path only; pane output remains pure
        // push, which is the property the module header states.
        #[cfg(unix)]
        {
            use interprocess::local_socket::ListenerNonblockingMode;
            self.listener
                .set_nonblocking(ListenerNonblockingMode::Accept)
                .expect("the listener was just bound");
        }
        // Windows has no descriptor to poll, so there the listener stays
        // blocking and its accept runs on a thread that feeds this loop
        // (`accept`).
        #[cfg(windows)]
        let accept_feed = {
            let listener = Arc::clone(&self.listener);
            let shutdown = Arc::clone(self.shutdown.flag());
            #[cfg(test)]
            let started = AcceptFeed::start(listener, shutdown, Arc::clone(&self.accept_faults));
            #[cfg(not(test))]
            let started = AcceptFeed::start(listener, shutdown);
            match started {
                Ok(feed) => feed,
                Err(err) => {
                    log::error!(
                        "par-mux: cannot start the accept thread ({err}) — saving state and exiting"
                    );
                    self.shutdown.request();
                    return Ok(LoopExit::Fault);
                }
            }
        };

        // ARC-003: the persist worker owns serialization + fsync, off the
        // tree lock. Dispatch captures a PersistState under the lock (cheap
        // clones) and sends it here; bursts coalesce to the newest state.
        let (persist_tx, persist_exit, persist_worker) = match state_path
            .clone()
            .map(|path| {
                #[cfg(test)]
                if self.fail_worker_spawn {
                    return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
                }
                let save_error =
                    crate::mux::tree::with_tree(&self.tree, |t| Arc::clone(&t.save_error));
                spawn_persist_worker(path, save_error)
            })
            .transpose()
            .map_err(|err| {
                std::io::Error::new(
                    err.kind(),
                    format!("cannot start the persist worker: {err}"),
                )
            })? {
            Some((tx, exit, join)) => (Some(tx), Some(exit), Some(join)),
            None => (None, None, None),
        };

        // Linux + the shutdown-inhibit feature: hold a logind delay lock
        // and push a Shutdown save to the worker when the host announces
        // shutdown (MUX_DECISIONS.md D9). Absent elsewhere and when the system
        // bus is unreachable — the daemon serves on without it.
        #[cfg(all(target_os = "linux", feature = "shutdown-inhibit"))]
        if let Some(tx) = persist_tx.as_ref() {
            let saver = std::sync::Arc::new(crate::mux::shutdown_inhibit::SaveOnShutdown::new(
                Arc::clone(&self.tree),
                tx.clone(),
            ));
            crate::mux::shutdown_inhibit::spawn_shutdown_inhibitor(saver);
        }

        // The plugin tier loads from `plugins/` beside the state file;
        // an empty or absent directory is an empty engine (plugins.rs).
        if let Some(dir) = state_path.as_ref().and_then(|path| path.parent()) {
            crate::mux::plugins::set_engine_from(dir.to_path_buf());
        }

        // Named-layout commands resolve the store beside the state file, so
        // a `--state-dir` daemon keeps layouts out of the platform state
        // dir (card 01a1792e655b752cbcccab2276134eca).
        let layouts_dir: Option<PathBuf> = state_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(|dir| dir.join("layouts"));

        // The scrape tier rides the cadence worker as its heartbeat:
        // pattern overrides live beside the state file when there is one.
        let engine = Arc::new(crate::mux::scrape::ScrapeEngine::load(
            state_path
                .as_ref()
                .and_then(|path| path.parent())
                .map(|dir| dir.join("agent-patterns"))
                .as_deref(),
        ));
        self.tree.lock().scrape_engine = Some(Arc::clone(&engine));

        // Card 01a1764da374: the background cadence (scrape tick, dead-pane
        // reap, plugin hook reaps, exit-when-empty) owns its own thread, off
        // the accept loop. Inline in the accept loop's idle arm, one wedged
        // call between accepts froze every cadence duty at once — a labeled
        // pane went unscraped for ~50 minutes while control commands stayed
        // instant (observed 2026-10-26). The loop below accepts and
        // dispatches; this thread keeps the cadence.
        let exit_request: Arc<Mutex<Option<LoopExit>>> = Arc::new(Mutex::new(None));
        let cadence_worker = {
            let handles = CadenceHandles {
                tree: Arc::clone(&self.tree),
                clients: Arc::clone(&self.clients),
                engine: Arc::clone(&engine),
                shutdown: self.shutdown.clone(),
                config: self.config.clone(),
                persist_tx: persist_tx.clone(),
                output_epoch: Arc::clone(&self.output_epoch),
                exit_request: Arc::clone(&exit_request),
                persisting: state_path.is_some(),
                reap_interval: self.reap_interval,
                scrape_backstop: self.scrape_backstop,
                clock: crate::mux::background::clock(),
                #[cfg(test)]
                idle: Arc::clone(&self.idle),
            };
            #[cfg(test)]
            let refused = self.fail_cadence_spawn;
            #[cfg(not(test))]
            let refused = false;
            if refused {
                Err(std::io::ErrorKind::WouldBlock.into())
            } else {
                std::thread::Builder::new()
                    .name("par-mux-cadence".into())
                    .spawn(move || run_cadence_loop(&handles))
            }
        };
        // It is required: it reaps panes and ends an empty daemon. The
        // caller reports this and no save follows, so the saved tree stays.
        let cadence_worker = cadence_worker.map_err(|err| {
            std::io::Error::new(
                err.kind(),
                format!("cannot start the cadence worker: {err}"),
            )
        })?;
        // The two workers below are extras: at the process limit the daemon
        // serves without them.
        #[cfg(test)]
        let refused = self.fail_optional_spawns;
        #[cfg(not(test))]
        let refused = false;
        let optional = |what: &str, spawned: std::io::Result<JoinHandle<()>>| {
            spawned
                .inspect_err(|err| log::warn!("par-mux: serving without {what}: {err}"))
                .ok()
        };
        let refusal = || Err(std::io::ErrorKind::WouldBlock.into());

        // Card 01a0e3f1205371619309073eb5f803d6: the host-probe sweep
        // (disk + git per pane cwd) owns its own thread — its
        // deadline-bounded git invocations must never stall the accept
        // loop's idle poll or any roster query, which reads only what
        // the sweep already wrote.
        let probe_worker = optional(
            "the host probe",
            if refused {
                refusal()
            } else {
                crate::mux::host_probe::spawn_host_probe_worker(
                    Arc::clone(&self.tree),
                    Arc::clone(self.shutdown.flag()),
                    Arc::clone(&self.clients),
                )
            },
        );

        // The async-badge card: the git-badge refresher owns every
        // bounded `git status` run behind the sidebar badges, off every
        // reply path — a snapshot's git rows cost cache reads alone.
        // Same reasoning as the probe worker above.
        let badge_worker = optional(
            "git badges",
            if refused {
                refusal()
            } else {
                crate::mux::git_status::spawn_badge_refresher(
                    Arc::clone(&self.tree),
                    Arc::clone(self.shutdown.flag()),
                    self.config.clone(),
                )
            },
        );

        let mut exit = LoopExit::Requested;

        loop {
            if self.shutdown.requested() {
                // Tell the clients the daemon is ending deliberately, so
                // they do not have to infer death from a dropped socket.
                broadcast_notification(&self.clients, &TmuxNotification::Exit { reason: None });
                break;
            }
            // What the loop waits on is the platform's: the listener itself
            // on Unix, the accept thread's channel on Windows. Either way it
            // serves what came in and names a listener fault, if there was
            // one.
            #[cfg(unix)]
            let fault = match accept_connection(&self.listener) {
                Ok((stream, abort)) => {
                    self.serve_connection(stream, abort, persist_tx.clone(), layouts_dir.clone());
                    None
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    self.wait_for_work();
                    self.drain_pane_connections();
                    None
                }
                // A signal may land mid-accept; that is not a listener fault.
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => None,
                // Transient accept faults back off instead of dying: a full
                // descriptor table (EMFILE/ENFILE — a burst of clients, or
                // a leak elsewhere) or a connection that vanished before
                // acceptance. tmux's server pauses accepting on
                // ENFILE/EMFILE the same way. Held sockets keep working;
                // new clients retry.
                // A full table is what the reserve is for: give it up and
                // accept the waiting connection at once.
                Err(err)
                    if is_transient_accept_fault(&err)
                        && matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
                        && crate::mux::fd_reserve::release() =>
                {
                    log::warn!("par-mux: descriptors exhausted; serving from the reserve");
                    None
                }
                Err(err) if is_transient_accept_fault(&err) => {
                    log::warn!("par-mux: accept backed off ({err}); still serving");
                    std::thread::sleep(ACCEPT_FAULT_BACKOFF);
                    None
                }
                Err(err) => Some(err),
            };
            #[cfg(windows)]
            let fault = match self.next_connection(&accept_feed) {
                Incoming::Connection((stream, abort)) => {
                    self.serve_connection(stream, abort, persist_tx.clone(), layouts_dir.clone());
                    None
                }
                Incoming::Pane((stream, abort, pane_id)) => {
                    self.serve_pane_connection(stream, abort, pane_id);
                    self.drain_pane_connections();
                    None
                }
                // The accept thread took the backoff itself.
                Incoming::BackedOff(err) => {
                    log::warn!("par-mux: accept backed off ({err}); still serving");
                    None
                }
                Incoming::Fault(err) => Some(err),
                // The loop's own check of the flag comes first.
                Incoming::Woken => None,
                Incoming::Tick => {
                    #[cfg(test)]
                    self.idle.accept_rechecks.fetch_add(1, Ordering::Relaxed);
                    None
                }
            };
            if let Some(err) = fault {
                log::error!("par-mux: listener fault ({err}) — saving state and exiting");
                // A fault ends the server exactly like a shutdown
                // request, so the request is raised here too: the persist
                // worker's channel cannot close while connected clients
                // hold sender clones (a silent one holds its forever),
                // and the request — not the sender count — is what ends
                // the worker below.
                self.shutdown.request();
                exit = LoopExit::Fault;
                break;
            }
        }

        // The accept thread's `accept` returns only for a connection, and
        // every exit of the loop has the shutdown flag set: one connection
        // ends the thread.
        #[cfg(windows)]
        accept_feed.stop(&self.path);

        // A shutdown stored through the plain flag (`shutdown_handle`) woke
        // nobody: the background workers sleep until a wake or their own
        // deadline, which can be far off. The accept loop was the one loop
        // polling for that flag, so it wakes them on its way out.
        crate::mux::background::wake();

        // The cadence worker holds a persist-sender clone and its
        // exit-when-empty duty may be what requested the shutdown, so it
        // joins BEFORE the persist worker drains: its final reap send still
        // lands, and the ARC-003 ordering (worker drained before the final
        // save) holds. At most CADENCE_JOIN_BOUND, then detached (SEC-133) —
        // the wake ends its sleep, so the bound covers one pass plus
        // whatever duty it is mid-flight in.
        if !join_bounded(cadence_worker, CADENCE_JOIN_BOUND) {
            par_term_emu_core::debug_error!(
                "MUX",
                "cadence worker still running at shutdown; detached"
            );
        }
        // An exit-when-empty verdict is the cadence thread's: it hands the
        // LoopExit here and raises the flag; the loop below only observed
        // the flag. A fault or a requested shutdown keeps its own verdict.
        if exit == LoopExit::Requested {
            if let Some(requested) = exit_request.lock().take() {
                exit = requested;
            }
        }

        // Shutdown ordering (ARC-003): join the persist worker BEFORE
        // `run_persisting`'s final synchronous save, so the worker's
        // in-flight write and the final save never touch the same tmp file
        // concurrently. Every loop exit raises the shutdown flag (request,
        // fault, or exit-when-empty) and every exit takes the final save,
        // so the worker is always drained first.
        drop(persist_tx);
        if self.shutdown.requested() {
            if let Some(worker) = persist_worker {
                // A connected client holds a sender, so the inbox alone
                // would never close under it: the exit signal ends the wait.
                if let Some(exit) = persist_exit {
                    let _ = exit.send(());
                }
                let _ = worker.join();
            }
            // At most PROBE_JOIN_BOUND, then detached (SEC-133): the wake
            // normally ends the worker's sleep at once, but a probe blocked
            // on a wedged filesystem must not hold the daemon's exit.
            if probe_worker.is_some_and(|worker| !join_bounded(worker, PROBE_JOIN_BOUND)) {
                par_term_emu_core::debug_error!(
                    "MUX",
                    "host probe still running at shutdown; detached"
                );
            }
            // At most BADGE_JOIN_BOUND, then detached: the refresher is woken
            // off its 2 s tick, so the bound covers the wake plus slack.
            if badge_worker.is_some_and(|worker| !join_bounded(worker, BADGE_JOIN_BOUND)) {
                par_term_emu_core::debug_error!(
                    "MUX",
                    "git badge refresher still running at shutdown; detached"
                );
            }
        }
        // The socket file is unlinked by the mode's owner — `run` at once,
        // `run_persisting` only after its final save (see there for why the
        // order is load-bearing for --stop/--restart).
        Ok(exit)
    }

    /// Park the accept loop until something happens (IMP-004). On Unix that
    /// is `poll(2)` on the listener and on the wake pipe, with no timeout: a
    /// connection, a queued pane-endpoint connection and a shutdown request
    /// each end the wait at once, where the loop used to sleep 10 ms between
    /// looks and then to look again by itself once a second. No recheck is
    /// kept: a listener that went bad without a wake fails its next `accept`
    /// and takes the fault path. The one timed wait is a server that handed
    /// out the plain shutdown flag, which a bare store cannot wake.
    #[cfg(unix)]
    fn wait_for_work(&self) {
        let pipe = self.shutdown.pipe();
        let bounded = if self.legacy_poll.load(Ordering::Relaxed) {
            CADENCE_TICK
        } else {
            Duration::MAX
        };
        let waited = wait_readable(
            [listener_raw_fd(&self.listener), pipe.read_raw_fd()],
            bounded,
        );
        let by_deadline = waited == Waited::TimedOut;
        pipe.drain();
        #[cfg(not(test))]
        let _ = by_deadline;
        #[cfg(test)]
        if by_deadline {
            self.idle.accept_rechecks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// What came in over the listener or the pane endpoints (Windows), or
    /// a shutdown wake, or the end of a legacy poll's tick.
    #[cfg(windows)]
    fn next_connection(&self, feed: &AcceptFeed) -> Incoming {
        let pane = self
            .pane_connections
            .as_ref()
            .map(|connections| &connections.inner);
        let tick = self
            .legacy_poll
            .load(Ordering::Relaxed)
            .then_some(CADENCE_TICK);
        feed.next(pane, self.shutdown.wake_receiver(), tick)
    }

    /// Serve one accepted control connection on a thread of its own.
    fn serve_connection(
        &self,
        stream: LocalStream,
        abort: ConnectionAbort,
        persist: Option<PersistTx>,
        layouts_dir: Option<PathBuf>,
    ) {
        // BSD/macOS accepted sockets inherit O_NONBLOCK from the
        // listening socket; the handler loop is written against
        // blocking reads, so flip the stream back.
        #[cfg(unix)]
        use interprocess::local_socket::traits::Stream as _;
        let _ = stream.set_nonblocking(false);
        let tree = Arc::clone(&self.tree);
        let clients = Arc::clone(&self.clients);
        let shutdown = Some(self.shutdown.clone());
        let config = self.config.clone();
        let output_epoch = Arc::clone(&self.output_epoch);
        let in_flight = Some(Arc::clone(&self.in_flight));
        // PM-029: at capacity the daemon used to close the new connection
        // silently (the documented shape); the client then saw a raw EPIPE
        // and agents read rc 2 as a reply-budget timeout. One unframed JSON
        // line names the configured limit before the close.
        if let Some(limit) = self.reader_admission.refused_at_limit() {
            let mut refused = stream;
            admission::write_capacity_refusal(&mut refused, limit);
            return;
        }
        let Some(serve) = self.reader_admission.wrap(move || {
            handle_client(
                stream,
                tree,
                clients,
                persist,
                shutdown,
                abort,
                config,
                output_epoch,
                layouts_dir,
                in_flight,
            );
        }) else {
            return;
        };
        // A refused thread (EAGAIN under a pids or address-space
        // limit) drops the stream, closing that one connection:
        // `std::thread::spawn` would panic the accept thread
        // and take every session down with it.
        if let Err(err) = spawn_client_reader(serve) {
            log::warn!("par-mux: refusing a connection, cannot spawn its thread ({err})");
        }
    }

    /// Serve the pane endpoints' queued connections: those already
    /// queued, without waiting for any (ENH-039).
    fn drain_pane_connections(&self) {
        let Some(pane_connections) = &self.pane_connections else {
            return;
        };
        while let Ok((stream, abort, pane_id)) = pane_connections.inner.try_recv() {
            self.serve_pane_connection(stream, abort, pane_id);
        }
    }

    /// Serve one pane-endpoint connection on a thread of its own, so one
    /// parked pane client cannot stall the accept loop; a hook exchange is
    /// one line in, one reply out.
    fn serve_pane_connection(&self, stream: LocalStream, abort: ConnectionAbort, pane_id: PaneId) {
        let tree = Arc::clone(&self.tree);
        let clients = Arc::clone(&self.clients);
        let Some(serve) = self.reader_admission.wrap(move || {
            let _ = abort;
            serve_pane_connection(stream, pane_id, &tree, &clients);
        }) else {
            return;
        };
        if let Err(err) = std::thread::Builder::new()
            .name("par-mux-pane-endpoint".into())
            .spawn(serve)
        {
            log::warn!(
                "par-mux: refusing a pane endpoint connection, cannot \
                 spawn its thread ({err})"
            );
        }
    }
}

/// The listener's descriptor. `bind` names a filesystem path, which on Unix
/// is the enum's ud-socket variant; the enum itself has no `AsFd`, only that
/// variant does.
#[cfg(unix)]
fn listener_fd(listener: &LocalListener) -> std::os::fd::BorrowedFd<'_> {
    use std::os::fd::AsFd as _;

    match listener {
        interprocess::local_socket::Listener::UdSocket(inner) => inner.as_fd(),
    }
}

/// The listener's raw descriptor, for `poll(2)`.
#[cfg(unix)]
fn listener_raw_fd(listener: &LocalListener) -> std::os::fd::RawFd {
    use std::os::fd::AsRawFd as _;
    listener_fd(listener).as_raw_fd()
}

/// How many pane exits have been noted in this process. Every pane's exit
/// callback bumps it ([`note_pane_exit`]); each cadence worker compares it
/// with what it saw on its last pass. A count, not a flag: in a process with
/// several servers (the test binary) one worker cannot take a note that
/// another worker still needs.
static PANE_EXITS: AtomicU64 = AtomicU64::new(0);

/// Note that a pane's child is gone: the callback every pane's PTY session
/// runs at its exit. It wakes the cadence worker, which then runs the
/// reaper at once; without it the worker's backstop ([`REAP_INTERVAL`])
/// would be what closes the pane.
pub(crate) fn note_pane_exit() {
    PANE_EXITS.fetch_add(1, Ordering::Relaxed);
    crate::mux::background::wake();
}

/// Whether the tree is what exit-when-empty counts as empty: zero sessions
/// (connected clients do not hold a daemon), or only dead panes with no
/// client connected. The cadence worker's check reads it, and so does
/// whatever can make it true — a dispatch, a client leaving — to know
/// whether to wake that worker.
pub(crate) fn idle_empty(tree: &Arc<Mutex<MuxTree>>, clients: &Clients) -> bool {
    let guard = tree.lock();
    guard.sessions().is_empty() || (guard.all_panes_dead() && clients.lock().is_empty())
}

/// Unlink the listener's socket file (on Windows, the marker file) so
/// `ls par-mux-*.sock` lists only live daemons — a `--stop` that leaves
/// the file behind reads as a daemon that is still there. A crash skips
/// this; the next bind reclaims the stale remnant (`prepare_socket_path`).
fn release_socket_path(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

/// PM-018: the final save's failure marker, next to the socket: the
/// daemon writes the save error there when the last save before exit
/// fails, `--stop`/`--restart` reads it once the socket stops accepting
/// and reports the reason with a non-zero exit. The next daemon on this
/// socket removes it at bind (a failed save must not haunt the next run).
pub fn save_failed_marker(socket: &std::path::Path) -> std::path::PathBuf {
    socket.with_extension("save-failed")
}

/// Join `handle` if it finishes within `bound`, else drop it (detaching the
/// thread). Returns whether it was joined.
fn join_bounded(handle: JoinHandle<()>, bound: Duration) -> bool {
    let deadline = std::time::Instant::now() + bound;
    while !handle.is_finished() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = handle.join();
    true
}

/// The cadence worker's shared handles (card 01a1764da374): everything the
/// background duties touch, grouped so the spawn site and the loop read as
/// one unit. Inline in the accept loop's idle arm these duties shared one
/// failure domain with accepts — one wedged call between accepts froze
/// every duty at once, and a busy accept stream starved them behind
/// accepts.
struct CadenceHandles {
    tree: Arc<Mutex<MuxTree>>,
    clients: Clients,
    engine: Arc<crate::mux::scrape::ScrapeEngine>,
    shutdown: ShutdownSignal,
    config: Option<Arc<Mutex<EffectiveConfig>>>,
    persist_tx: Option<PersistTx>,
    output_epoch: OutputEpoch,
    exit_request: Arc<Mutex<Option<LoopExit>>>,
    persisting: bool,
    /// The reaper's backstop ([`MuxServer::reap_interval`]).
    reap_interval: Duration,
    /// The scrape backstop ([`MuxServer::scrape_backstop`]).
    scrape_backstop: Duration,
    /// The clock the worker parks on: the daemon's, or a test's own.
    clock: crate::mux::background::Clock,
    #[cfg(test)]
    idle: Arc<IdleCounters>,
}

/// The least time between two saves that hook reports ask for.
const CLAIM_SAVE_INTERVAL: Duration = Duration::from_secs(1);

/// Save the agent claims hook reports changed, at most once per
/// [`CLAIM_SAVE_INTERVAL`]: a logout or a crash may let no command through to
/// save them. Returns how long until an owed save is due.
fn save_claims(
    tree: &Mutex<MuxTree>,
    persist_tx: &PersistTx,
    last_save: &mut Option<Instant>,
) -> Option<Duration> {
    let rest = last_save.map_or(Duration::ZERO, |at| {
        CLAIM_SAVE_INTERVAL.saturating_sub(at.elapsed())
    });
    let live = crate::mux::tree::with_tree_mut(tree, |tree| {
        if tree.claims_unsaved.is_empty() {
            return None;
        }
        if !rest.is_zero() {
            return Some(false);
        }
        // A pane that has ended is the reaper's to save: a command save of a
        // tree it emptied would clear the last-good snapshot.
        let marked = std::mem::take(&mut tree.claims_unsaved);
        Some(marked.iter().any(|id| {
            tree.panes
                .get_mut(id)
                .is_some_and(|pane| pane.poll_running())
        }))
    });
    match live {
        Some(false) if !rest.is_zero() => return Some(rest),
        Some(true) => {}
        _ => return None,
    }
    let (number, capture) = collect_save(tree);
    match capture.try_capture() {
        Ok(state) => {
            let _ = persist_tx.send((number, SaveOrigin::Command, state));
        }
        Err(err) => log::warn!("par-mux: agent claim save skipped: {err}"),
    }
    *last_save = Some(Instant::now());
    None
}

/// The cadence worker's loop: the scrape pass, dead-pane reap, plugin hook
/// reaps, agent progress, claim saves, exit-when-empty.
///
/// It sleeps until the earliest of its deadlines instead of ticking
/// (IMP-004: a 10 ms tick made this thread and the accept loop an idle
/// daemon's two busiest, about 940 context switches per 10 s each). What
/// should not wait for a deadline wakes it through
/// [`crate::mux::background`]: a pane's exit ([`note_pane_exit`]), which
/// runs the reaper at once; a pane's output (`OutputTally::note_output`),
/// which is what the scrape pass
/// reads; a command that changed the tree; a plugin hook, whose children
/// need the short tick; and a shutdown request. A wake that lands while the
/// worker is mid-pass still ends the sleep after it: the stamp is taken
/// before the pass.
///
/// The scrape pass is the one duty that used to keep a one-second tick of
/// its own. It runs when something asked for it — output since the last
/// scrape, or a wake — once [`SCRAPE_INTERVAL`] has passed since the last
/// one, so a pane that floods costs one scrape a second and an idle daemon
/// none. Two deadlines stay around it, each armed only while it has
/// something to wait for: a claim the liveness sweep found gone once waits
/// for the scrape that confirms it
/// ([`crate::mux::scrape::liveness_confirm_pending`]), and
/// [`SCRAPE_BACKSTOP`] is the pass for a change that sent no wake. The
/// progress tick keeps its interval only while a claimed pane is running
/// ([`crate::mux::progress::tracks_any`]).
///
/// The exit-when-empty verdict rides `exit_request` back to the accept
/// loop, which only observes the request.
fn run_cadence_loop(handles: &CadenceHandles) {
    let CadenceHandles {
        tree,
        clients,
        engine,
        shutdown,
        config,
        persist_tx,
        output_epoch,
        exit_request,
        persisting,
        reap_interval,
        scrape_backstop,
        clock,
        #[cfg(test)]
        idle,
    } = handles;
    // The first pass scrapes at once, before any pane has had time to
    // print: a daemon reads the panes it restored on no timer.
    let mut last_scrape: Option<Instant> = None;
    let since_scrape =
        |last_scrape: Option<Instant>| last_scrape.map_or(Duration::MAX, |at| at.elapsed());
    let mut scrape_owed = false;
    let mut confirm_pending = false;
    let mut scraped_output = output_epoch.get();
    let mut last_reap = Instant::now();
    let mut last_progress = Instant::now();
    let mut last_claim_save = None;
    let mut trim = crate::mux::allocator::TrimSchedule::default();
    // When the daemon (persisting only) first observed an empty tree —
    // zero sessions (clients do not hold it), or only dead panes with no
    // client connected — reset to None the moment a session (or live pane)
    // returns. Held past EXIT_EMPTY_GRACE it hands the loop an
    // [LoopExit::Empty] verdict (when `daemon.exit-empty` is on, the
    // default; off, it never fires).
    let mut empty_since: Option<Instant> = None;
    let mut status_pending = false;
    let mut exits_seen = PANE_EXITS.load(Ordering::Relaxed);
    loop {
        // Before anything is read below: a wake that lands during this pass
        // then ends the sleep after it.
        let stamp = clock.stamp();
        if shutdown.requested() {
            return;
        }
        #[cfg(test)]
        idle.passes.fetch_add(1, Ordering::Relaxed);
        // When to look again if nothing wakes the worker.
        let mut next = Duration::MAX;
        crate::mux::plugins::reap_expired_hooks();
        // Kanban 01a18d2606: fold the live counts into the OTLP gauges (a
        // no-op unless the otel feature is built and enabled — the stub
        // instruments do nothing). Every pass, not only a scrape: a client
        // that connected or left wakes the worker and is counted at once.
        {
            let t = tree.lock();
            let open_panes = t.pane_count();
            crate::mux::metrics::Metrics::global().sync_gauges(
                t.sessions().len() as i64,
                open_panes as i64,
                clients.lock().len() as i64,
            );
            // The reaper judges this count; every pass records it, so a
            // burst that opens and closes between two reap passes still
            // counts as having been open.
            trim.note_open_panes(open_panes);
        }

        // Output since the last scrape asks for the next one. So does a
        // claim waiting on its confirm once a full interval has passed:
        // scrapes never come closer together than that, which is what makes
        // the second mismatch proof.
        scrape_owed |= output_epoch.get() != scraped_output;
        let elapsed = since_scrape(last_scrape);
        scrape_owed |= confirm_pending && elapsed >= SCRAPE_INTERVAL;
        let scrape_armed = scrape_owed || elapsed >= *scrape_backstop;
        if scrape_armed {
            if elapsed >= SCRAPE_INTERVAL {
                // The next chunk must be able to wake the worker again
                // before the count is read: output that lands from here on
                // is not in this scrape and has to ask for the next one.
                scraped_output = output_epoch.scraping();
                for notification in crate::mux::scrape::scrape_tick(tree, engine) {
                    record_and_broadcast(tree, clients, &notification);
                }
                last_scrape = Some(Instant::now());
                scrape_owed = false;
                confirm_pending = crate::mux::scrape::liveness_confirm_pending(tree);
                #[cfg(test)]
                idle.scrapes.fetch_add(1, Ordering::Relaxed);
            } else {
                // Owed, but too soon after the last one.
                next = next.min(SCRAPE_INTERVAL.saturating_sub(elapsed));
                #[cfg(test)]
                idle.scrape_deadlines.fetch_add(1, Ordering::Relaxed);
            }
        }
        // A claim one mismatch from being cleared: its confirming scrape is
        // a deadline, because a dead agent sends no output and no command.
        if confirm_pending {
            next = next.min(SCRAPE_INTERVAL.saturating_sub(since_scrape(last_scrape)));
            #[cfg(test)]
            idle.scrape_deadlines.fetch_add(1, Ordering::Relaxed);
        }
        next = next.min(scrape_backstop.saturating_sub(since_scrape(last_scrape)));
        // The reaper runs when a pane's exit woke the worker, and otherwise
        // on its backstop: for an exit that sends no note, and on Windows,
        // where the reader never sees one.
        let exits = PANE_EXITS.load(Ordering::Relaxed);
        let reap_now = last_reap.elapsed() >= *reap_interval || exits != exits_seen;
        exits_seen = exits;
        if reap_now {
            status_pending = reap_dead_panes(
                tree,
                clients,
                config.as_ref(),
                persist_tx.as_ref(),
                output_epoch,
            );
            last_reap = Instant::now();
        }
        // Closed panes leave free pages inside the allocator's arenas
        // that it does not return by itself. Once half of at least eight
        // panes have closed since the last time, hand them back on every
        // pass while that keeps releasing memory.
        if reap_now || trim.is_active() {
            let panes = crate::mux::tree::with_tree(tree, |tree| tree.pane_count());
            if let Some(pass) = trim.note_panes(panes, Instant::now()) {
                let before = crate::mux::allocator::resident_bytes();
                if crate::mux::allocator::TRIM_SUPPORTED {
                    // A false return only says this call found nothing: pane
                    // threads may still be freeing their grids.
                    crate::mux::allocator::trim_memory();
                    if pass.first {
                        log::info!(
                            "par-mux: trimmed the allocator after panes closed \
                             ({} panes were open, {} remain)",
                            pass.most_panes,
                            pass.panes
                        );
                    }
                    let released = match (before, crate::mux::allocator::resident_bytes()) {
                        (Some(before), Some(after)) => before.saturating_sub(after),
                        _ => 0,
                    };
                    trim.trimmed(released, Instant::now());
                } else {
                    trim.stop();
                }
            }
        }
        if trim.is_active() {
            next = next.min(CADENCE_TICK);
        }
        next = next.min(reap_interval.saturating_sub(last_reap.elapsed()));
        // A pane whose output ended before its exit status was readable is
        // asked again on the short tick until the status is there.
        if status_pending {
            next = next.min(CADENCE_TICK);
        }
        // Agent progress (transcript growth, process CPU): the liveness
        // signal for headless workers, on its own slower cadence — it
        // reads the process table and sysinfo, and nothing it finds is
        // urgent. Only a claimed pane that is running is sampled, so only
        // then is the interval a deadline.
        if crate::mux::progress::tracks_any(tree) {
            if last_progress.elapsed() >= crate::mux::progress::PROGRESS_INTERVAL {
                crate::mux::progress::progress_tick(tree);
                last_progress = Instant::now();
            }
            next = next.min(
                crate::mux::progress::PROGRESS_INTERVAL.saturating_sub(last_progress.elapsed()),
            );
            #[cfg(test)]
            idle.progress_deadlines.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(tx) = persist_tx.as_ref() {
            if let Some(rest) = save_claims(tree, tx, &mut last_claim_save) {
                next = next.min(rest);
            }
        }
        // A plugin hook child can be killed at a deadline as short as 1 ms,
        // and one that exits on its own is collected on the next pass: keep
        // the short tick for as long as any is tracked.
        if crate::mux::plugins::hooks_running() > 0 {
            next = next.min(CADENCE_TICK);
        }
        // Exit-when-empty, the persisting daemon only: an embedded `run()`
        // server serves until stopped, whatever it holds. Clients do NOT
        // hold an empty daemon — the last session dying under an attached
        // client exits it after the grace, and the client learns through
        // the %exit every shutdown broadcasts (tmux exit-empty semantics;
        // the manual-pass report). `daemon.exit-empty = false` (the live
        // applied config) skips the check entirely; a server without an
        // applied config keeps the built-in on default.
        if *persisting
            && config
                .as_ref()
                .is_none_or(|config| config.lock().exit_empty)
        {
            // "Empty" counts a tree whose every pane is dead too, but only
            // with no client connected: held panes (remain-on-exit,
            // keep-one-tab) are what an attached client shows its exit cue
            // and respawns over, so a client holds them; with nobody
            // connected and nothing alive, the daemon collects itself
            // instead of lingering on frozen screens.
            let tree_is_empty = idle_empty(tree, clients);
            empty_since = match (tree_is_empty, empty_since) {
                (true, Some(since)) => Some(since),
                (true, None) => Some(Instant::now()),
                (false, _) => None,
            };
            if let Some(since) = empty_since {
                if since.elapsed() >= EXIT_EMPTY_GRACE {
                    // Held empty past the grace: exit through the same %exit +
                    // final-save path every shutdown takes, recorded as Empty
                    // so the save's origin clears the last-good snapshot.
                    if shutdown.requested() {
                        return;
                    }
                    exit_request.lock().replace(LoopExit::Empty);
                    log::info!("par-mux: tree empty; daemon exiting (exit-when-empty)");
                    shutdown.request();
                    return;
                }
                // The grace's end is a deadline: the daemon does not wait
                // for its next tick to notice it has passed.
                next = next.min(EXIT_EMPTY_GRACE.saturating_sub(since.elapsed()));
            }
        }
        let by_deadline = clock.park_until(stamp, Instant::now() + next);
        #[cfg(not(test))]
        let _ = by_deadline;
        #[cfg(test)]
        if by_deadline {
            idle.cadence_deadlines.fetch_add(1, Ordering::Relaxed);
        }
        // Whatever a wake changed, the next scrape reads it.
        scrape_owed |= !by_deadline;
    }
}

/// Kill every pane at once, escalation included (SIGHUP, then SIGKILL).
/// Dropping the panes at exit cannot be relied on: a process that ignores
/// SIGHUP outlived the daemon, and the next start ran a second copy.
fn kill_panes(tree: &Mutex<MuxTree>) {
    let kills = crate::mux::tree::with_tree_mut(tree, |guard| {
        let mut unkilled = Vec::new();
        std::thread::scope(|scope| {
            for (&id, pane) in &mut guard.panes {
                let spawned = std::thread::Builder::new()
                    .name("par-mux-pane-kill".into())
                    .spawn_scoped(scope, move || {
                        let _ = pane.kill();
                    });
                if let Err(err) = spawned {
                    log::warn!("par-mux: cannot spawn a pane kill thread ({err}); killing inline");
                    unkilled.push(id);
                }
            }
        });
        for id in unkilled {
            if let Some(pane) = guard.panes.get_mut(&id) {
                let _ = pane.kill();
            }
        }
        Arc::clone(&guard.kills)
    });
    // A pane killed just before the stop has left the tree with its kill
    // still running.
    kills.wait(std::time::Duration::from_secs(2));
}

/// Spawn the persist worker (ARC-003): the one thread that serializes and
/// fsyncs state, so no dispatch ever holds the tree lock across a write.
/// Dispatch captures a [`PersistState`] under the lock and sends it here;
/// the worker coalesces bursts to the newest state before writing. Also
/// returns the signal that ends the worker: a connected client holds an
/// inbox sender, so the inbox closing is no exit signal.
fn spawn_persist_worker(
    path: PathBuf,
    save_error: Arc<Mutex<Option<String>>>,
) -> std::io::Result<(PersistTx, crossbeam_channel::Sender<()>, JoinHandle<()>)> {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let join = std::thread::Builder::new()
        .name("par-mux-persist".into())
        .spawn(move || {
            let save = |origin, state, path: &Path| {
                let saved = save_owned_state(origin, state, path);
                *save_error.lock() = saved.as_ref().err().map(ToString::to_string);
                saved
            };
            persist_worker_loop(rx, exit_rx, &path, save, || {
                crate::mux::allocator::trim_memory();
            });
        })?;
    Ok((tx, exit_tx, join))
}

/// The worker's loop, generic over the write op and the release that follows
/// it, so the coalescing test can count writes through a delegating closure
/// instead of the file.
///
/// It waits on exactly two things: a save to write, and the exit signal. It
/// is woken by a save and by nothing else (IMP-004: it used to wake every
/// 200 ms to look at the shutdown flag). The exit conditions are that signal
/// and the channel disconnecting (no senders remain).
fn persist_worker_loop<W, R>(
    rx: PersistRx,
    exit: crossbeam_channel::Receiver<()>,
    path: &Path,
    mut write: W,
    mut release: R,
) where
    W: FnMut(SaveOrigin, PersistState, &Path) -> Result<(), crate::mux::persist::PersistError>,
    R: FnMut(),
{
    // The highest capture number handed to `write`.
    let mut accepted = 0;
    let mut write_newest = |mut newest: (u64, SaveOrigin, PersistState)| {
        // Coalesce to the latest collected, which need not be the last to
        // arrive: captures finish off the tree lock.
        while let Ok(queued) = rx.try_recv() {
            if queued.0 > newest.0 {
                newest = queued;
            }
        }
        if newest.0 <= accepted {
            return;
        }
        accepted = newest.0;
        if let Err(err) = write(newest.1, newest.2, path) {
            log::error!("par-mux: state save to {} failed: {err}", path.display());
        }
        release();
    };
    loop {
        crossbeam_channel::select! {
            recv(rx) -> newest => match newest {
                Ok(newest) => write_newest(newest),
                Err(_) => break,
            },
            recv(exit) -> _ => {
                // A dispatch may have raced the exit: drain once more
                // before leaving.
                if let Ok(newest) = rx.try_recv() {
                    write_newest(newest);
                }
                break;
            },
        }
    }
}

// ---- ENH-039: per-pane hook-only endpoints (the opt-in `--pane-endpoints`
// daemon mode) ----

type PaneEndpointItem = (LocalStream, ConnectionAbort, PaneId);

/// The factory half of the pane-endpoint channel: a bound endpoint hands
/// each accepted connection here, and the server's accept loop serves it
/// against the live tree once it wakes for it. A newtype so the public
/// factory field need not name the crate-internal connection tuple. The
/// queue is a crossbeam channel so that on Windows, where nothing polls
/// it, the accept loop can wait on it beside its connections.
#[derive(Clone, Debug)]
pub struct PaneEndpointTx {
    inner: crossbeam_channel::Sender<PaneEndpointItem>,
    /// The accept loop's wake pipe, shared with the receiving half: it is
    /// set once a server has that half, and a queued connection pokes it.
    #[cfg(unix)]
    wake: Arc<Mutex<Option<Arc<WakePipe>>>>,
    /// The endpoints panes hold, by socket path.
    bound: Arc<Mutex<BoundEndpoints>>,
}

type BoundEndpoints = std::collections::HashMap<PathBuf, std::sync::Weak<PaneEndpoint>>;

impl PaneEndpointTx {
    /// `pane_id`'s endpoint beside `control_socket`: the one a pane already
    /// holds, else a new bind. A pane replacing one with the same id
    /// (`respawn-pane`, `load-layout -f`) is spawned while the old pane is
    /// still alive, and the socket closes when the last holder drops it.
    pub(crate) fn endpoint(
        &self,
        control_socket: &Path,
        pane_id: PaneId,
    ) -> std::io::Result<Arc<PaneEndpoint>> {
        let path = pane_endpoint_path(control_socket, pane_id);
        let mut bound = self.bound.lock();
        bound.retain(|_, endpoint| endpoint.strong_count() > 0);
        if let Some(live) = bound.get(&path).and_then(std::sync::Weak::upgrade) {
            return Ok(live);
        }
        let endpoint = Arc::new(PaneEndpoint::bind(control_socket, pane_id, self.clone())?);
        bound.insert(path, Arc::downgrade(&endpoint));
        Ok(endpoint)
    }

    /// Queue a connection for the accept loop and wake it (IMP-004). Blocks
    /// only while the queue is full, which backpressures the caller as the
    /// bare channel does.
    pub(crate) fn send(
        &self,
        connection: PaneEndpointItem,
    ) -> Result<(), crossbeam_channel::SendError<PaneEndpointItem>> {
        self.inner.send(connection)?;
        #[cfg(unix)]
        if let Some(pipe) = self.wake.lock().as_ref() {
            pipe.wake();
        }
        Ok(())
    }
}

/// The server half: drained by [`MuxServer`]'s accept loop.
#[derive(Debug)]
pub struct PaneEndpointRx {
    inner: crossbeam_channel::Receiver<PaneEndpointItem>,
    #[cfg(unix)]
    wake: Arc<Mutex<Option<Arc<WakePipe>>>>,
}

impl PaneEndpointRx {
    /// Make a queued connection wake the accept loop through `pipe`
    /// (IMP-004): the loop parks between connections instead of polling.
    #[cfg(unix)]
    fn set_wake(&mut self, pipe: Arc<WakePipe>) {
        *self.wake.lock() = Some(Arc::clone(&pipe));
        // A connection queued before now had no pipe to wake.
        pipe.wake();
    }
}

/// The pair a `--pane-endpoints` daemon wires between its pane factory and
/// its server. Bounded: a wedged server backpressures the endpoint accept
/// threads (the kernel accept queue then fills) instead of growing the
/// daemon without bound.
pub fn pane_endpoint_channel() -> (PaneEndpointTx, PaneEndpointRx) {
    let (tx, rx) = crossbeam_channel::bounded(64);
    #[cfg(unix)]
    let wake = Arc::new(Mutex::new(None));
    (
        PaneEndpointTx {
            inner: tx,
            #[cfg(unix)]
            wake: Arc::clone(&wake),
            bound: Arc::default(),
        },
        PaneEndpointRx {
            inner: rx,
            #[cfg(unix)]
            wake,
        },
    )
}

/// Whether an accept error is a transient the accept loop should back off
/// from and keep serving (card 01a0d9b47393): a full descriptor table, or a
/// connection that vanished before acceptance. Everything else is a real
/// listener fault.
#[cfg(unix)]
fn is_transient_accept_fault(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ConnectionAborted
        || matches!(err.raw_os_error(), Some(libc::EMFILE) | Some(libc::ENFILE))
}

/// Windows named-pipe listeners surface no descriptor-table errors; only
/// the vanished-connection case applies.
#[cfg(not(unix))]
fn is_transient_accept_fault(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ConnectionAborted
}

/// Raise the RLIMIT_NOFILE soft limit toward the hard limit at daemon start
/// (card 01a0d9b2fd2c).
///
/// The daemon inherits its spawner's limits: under launchd or the Dock on
/// macOS that is a soft limit of 256, and at roughly four descriptors per
/// pane the 60th pane is where new-window starts failing with EMFILE.
/// herdr raises its server to 8192 the same way. An unbounded hard limit
/// (the macOS default) is not infinity to the kernel, so a concrete 8192 is
/// requested in that case instead. Failures are logged and survived — the
/// raise is headroom, not a guarantee.
///
/// Idempotent. Public for the daemon binary, which restores a saved tree
/// (one spawn per pane) before it binds the server.
#[cfg(unix)]
pub fn raise_nofile_soft_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid rlimit out-pointer.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
        log::warn!("par-mux: getrlimit(RLIMIT_NOFILE) failed — serving at the inherited limit");
        return;
    }
    let (soft, hard) = (limit.rlim_cur, limit.rlim_max);
    let target = if hard == libc::RLIM_INFINITY {
        8192
    } else {
        hard
    };
    if soft >= target {
        return;
    }
    limit.rlim_cur = target;
    // SAFETY: the limit came from getrlimit with only rlim_cur raised.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        log::warn!(
            "par-mux: raising the RLIMIT_NOFILE soft limit past {soft} failed — serving at {soft}"
        );
        return;
    }
    log::info!("par-mux: raised the RLIMIT_NOFILE soft limit {soft} -> {target}");
}

/// The lib test binary runs ~1300 tests in one process, in parallel, and
/// hundreds of them open PTYs and sockets: a session started from launchd
/// or the Dock inherits a soft limit of 256, and at that limit ~500 tests
/// fail with EMFILE (`Too many open files`), and the ones that do not
/// check their pane spawn wait out a whole deadline instead. Raise the
/// limit before `main`, so before any test thread exists. A constructor
/// rather than a fixture call: no single fixture is shared by every test.
#[cfg(all(test, unix))]
#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".init_array")]
static RAISE_TEST_NOFILE: extern "C" fn() = {
    extern "C" fn raise() {
        raise_nofile_soft_limit();
    }
    raise
};

/// Execute one parsed-or-not command line and render its reply block, with
/// an issuer channel — the line-level entry the unit tests below drive. The
/// socket path parses once via [`parse_line`] and enters dispatch with the
/// parsed command, so this wrapper exists for line-shaped callers.
#[cfg(test)]
fn dispatch_issued(
    line: &str,
    command_number: u32,
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    persist: Option<&PersistTx>,
    issuer: Option<&ClientTx>,
) -> String {
    match parse_command(line) {
        Ok(command) => {
            let output_epoch: OutputEpoch = Arc::default();
            let ctx = Ctx {
                tree,
                clients,
                command_number,
                shutdown: None,
                config: None,
                client_id: None,
                layouts_dir: None,
                output_epoch: &output_epoch,
                in_flight: None,
                client_fd: None,
            };
            let issue = issuer.map(|tx| move |line| tx.send(line).is_ok());
            let issue = issue
                .as_ref()
                .map(|f| f as &crate::mux::dispatch::Issuer<'_>);
            dispatch_command(command, &ctx, persist, issue)
        }
        Err(err) => emit_block(command_number, &err, false),
    }
}

/// Execute one command with no issuer channel — the in-process shape tests
/// and tooling use.
#[cfg(test)]
fn dispatch(
    line: &str,
    command_number: u32,
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    persist: Option<&PersistTx>,
) -> String {
    dispatch_issued(line, command_number, tree, clients, persist, None)
}

// Unit tests live outside the src tree (ARC-008); `#[path]` keeps them in this
// crate's `cfg(test)` build with the module path and test names unchanged. The
// `tests/unit/` subdirectory is not auto-discovered by cargo, so the file is
// not an integration target.
#[cfg(test)]
#[path = "../../../tests/unit/server_tests.rs"]
mod tests;
