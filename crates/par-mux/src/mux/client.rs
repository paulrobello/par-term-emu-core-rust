//! The control-mode client: connect, auto-spawn, command, and pushed
//! notifications.
//!
//! Command replies and asynchronous notifications use separate paths: `send`
//! consumes `%begin`/`%end` blocks, while [`MuxClient::notifications`] carries
//! everything else, parsed. A reader that conflated the two would deadlock the
//! first time pane output arrived mid-command.

use crate::mux::ipc::{connect_local_stream, default_socket_path, LocalStream};
use crate::mux::server::{fill_line_bounded, is_poll_wake, LineFill};
use interprocess::TryClone as _;
use par_term_emu_core::tmux_control::{TmuxControlParser, TmuxNotification};
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long `send` waits for a reply block before giving up.
///
/// A command that outlives it was still written to the daemon: the daemon
/// may be running it, or may have finished, when the client gives up.
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the client reader wakes to notice a dropped handle. Mirrors the
/// daemon-side eviction poll: after [`MuxClient::drop`], the connection
/// closes within about one of these plus the daemon's own EOF poll.
const CLIENT_READER_POLL: Duration = Duration::from_millis(200);
/// Per-line byte budget for the client reader. A healthy daemon's longest
/// line is a `show-buffer` body under the daemon's own 1 MiB input budget
/// (a `%output` line is at most ~64 KiB), so 4x that never trips; a broken
/// daemon streaming an unterminated line gets the connection closed
/// instead of growing this process without bound.
/// cap: Bytes accumulated from one daemon reply or notification line before the client closes the connection.
const MAX_REPLY_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Per-client notification queue byte budget (SEC-012), the client-side
/// mirror of the daemon's `CLIENT_QUEUE_BYTES`. The reader thread drains the
/// socket whatever the consumer is doing, so a frontend that stalls (a
/// modal, a hung plugin) would otherwise let this queue grow with every
/// `%output` line for as long as the stall lasts. Past the budget the
/// connection is CLOSED, the same policy the daemon applies to a client
/// that stops draining (tmux's own rule): a silent drop-oldest queue would
/// tear holes in a pane byte stream the consumer cannot detect, while a
/// disconnect surfaces as `ConnectionAborted` — a state the consumer can
/// see and resync from.
/// cap: Bytes of parsed daemon notifications queued for a client's consumer before the reader closes the connection.
const CLIENT_NOTIFICATION_QUEUE_BYTES: usize = 8 * 1024 * 1024;

/// The smallest per-item size credited by the queue's byte ledger,
/// mirroring the daemon's `MIN_BROADCAST_LINE_BYTES`. Every parsed
/// `TmuxNotification` accounts strictly more than this (the enum's inline
/// size alone exceeds 16 bytes), so the byte budget always binds before
/// the item backstop for real notifications.
/// cap: Smallest per-item size credited by the client notification queue's byte ledger (daemon `MIN_BROADCAST_LINE_BYTES` parity).
const MIN_NOTIFICATION_BYTES: usize = 16;

/// The notification queue's item bound, a backstop to the byte budget,
/// derived like the daemon's `CLIENT_QUEUE_MAX_ITEMS`: budget over the
/// smallest accounted item. The two bounds coincide by construction, so
/// this binds only if the byte ledger ever undercounts. Safe to derive
/// because the queue channel is crossbeam's unbounded list flavor, which
/// allocates lazily in 32-slot chunks — the daemon's per-client queue uses
/// the same flavor; a bounded Array flavor of this size would preallocate
/// tens of MiB per connection. Overflow closes the connection like the
/// byte budget.
/// cap: Parsed notification items queued per client before the reader closes the connection (backstop to the CLIENT_NOTIFICATION_QUEUE_BYTES budget).
const CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS: usize =
    CLIENT_NOTIFICATION_QUEUE_BYTES / MIN_NOTIFICATION_BYTES;

/// How long `connect_or_spawn_at` keeps retrying after spawning a daemon.
const SPAWN_CONNECT_DEADLINE: Duration = Duration::from_secs(10);

/// A connect that expired: the daemon is there and did not take it.
#[derive(Debug)]
struct NotTaken(String);

impl std::fmt::Display for NotTaken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotTaken {}

pub(crate) fn not_taken(path: &Path, budget: Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        NotTaken(format!(
            "the daemon on {} is there but did not take the connection within {}ms",
            path.display(),
            budget.as_millis()
        )),
    )
}

/// Whether `err` is [`not_taken`]'s: it already names the daemon's path.
#[cfg(feature = "attach")]
pub(crate) fn is_not_taken(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|inner| inner.is::<NotTaken>())
}

/// First command on a one-shot control connection. Older daemons ignore the
/// option and acknowledge a targetless, sizeless refresh as a no-op.
#[doc(hidden)]
pub const COMMAND_ONLY_PRELUDE: &str = "refresh-client --no-pane-output";

/// A control-mode client connected (or connectable) to a par-mux daemon.
pub struct MuxClient {
    writer: LocalStream,
    reply_rx: Receiver<Reply>,
    /// Crossbeam so the attach wait can select over it and the stdin
    /// channel together (card 01a19d78).
    notifications_rx: crossbeam_channel::Receiver<TmuxNotification>,
    /// Set by [`MuxClient::discard_notifications`]: the reader parses
    /// pushed lines but drops them instead of queueing them.
    discard_notifications: Arc<AtomicBool>,
    /// The daemon this client spawned, when it started one. Held so the
    /// spawner can end what it created via [`MuxClient::kill_spawned_daemon`];
    /// `None` when the client attached to an existing server.
    spawned_daemon: Option<std::process::Child>,
    /// Replies owed ahead of the next command's own, in daemon order. The
    /// daemon answers in order and the reply channel is FIFO, so each
    /// arriving block belongs to the front entry: abandoned (timed-out) and
    /// fire-and-forget replies are dropped, async ones are parked in
    /// `completed`. A sync wait first resolves everything ahead of it,
    /// otherwise a late reply would answer the following command.
    owed: VecDeque<Owed>,
    /// Async replies resolved while a sync wait or [`MuxClient::poll_replies`]
    /// was reading, not yet handed to the caller.
    completed: VecDeque<(u64, Reply)>,
    next_token: u64,
    /// Set by [`Drop for MuxClient`]; the reader thread checks it on every
    /// wake so the handle dropping closes the connection instead of leaving
    /// it to whichever daemon push arrives next.
    closed: Arc<AtomicBool>,
    #[cfg_attr(not(unix), allow(dead_code))]
    reader: Option<std::thread::JoinHandle<()>>,
}

/// Who a not-yet-arrived reply block belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owed {
    /// A sync command timed out; discard its reply.
    Abandoned,
    /// A fire-and-forget command; discard its reply.
    Forget,
    /// A [`MuxClient::send_nowait`] command; deliver its reply by token.
    Async(u64),
}

impl MuxClient {
    /// Connect to a daemon already listening at `path`.
    pub fn connect(path: &Path) -> io::Result<Self> {
        let stream = connect_local_stream(path)?;
        Self::from_stream(stream)
    }

    /// [`Self::connect`] with a bounded connect: always returns by `deadline`.
    ///
    /// The blocking connect is the unbounded step of a command cycle: a
    /// daemon hung with a full accept backlog blocks every later connect
    /// with no error to retry on. Replies are already bounded by
    /// `REPLY_TIMEOUT` through `send_checked`, so with this the roster
    /// watcher's whole fetch cycle (connect + `list-agents` reply) is
    /// bounded and a hung daemon delays the redial instead of wedging the
    /// thread forever.
    // `pub` (doc-hidden) only for callers outside this crate: the root crate's
    // streaming roster watcher and the `par-mux` binary's client commands and
    // stop/restart path.
    #[doc(hidden)]
    pub fn connect_bounded(path: &Path, deadline: Instant) -> io::Result<Self> {
        let stream = super::ipc::connect_local_stream_bounded(path, deadline)?;
        Self::from_stream(stream)
    }

    /// [`Self::connect_bounded`] with `budget` as the wait. Its expiry names
    /// the daemon as there, so no caller reports it as absent or replaces it.
    pub(crate) fn connect_within(path: &Path, budget: Duration) -> io::Result<Self> {
        Self::connect_bounded(path, Instant::now() + budget).map_err(|err| {
            if err.kind() == io::ErrorKind::TimedOut {
                not_taken(path, budget)
            } else {
                err
            }
        })
    }

    /// The transparency entry point: connect to the default socket for `name`,
    /// starting a daemon if none is running.
    ///
    /// Before spawning, the pre-0.52 default path is probed (Unix only): a
    /// daemon from before the per-UID socket-directory move still serves it
    /// with every session it owns, and a fresh daemon here would strand it
    /// invisibly. Whatever answers there is attached instead — the client's
    /// version check then surfaces the mismatch — so an upgrade can never
    /// leave two daemons for one name.
    ///
    /// The probe only runs when `XDG_RUNTIME_DIR` is unset: pre-0.52 clients
    /// preferred that directory when it was set, so under XDG the legacy name
    /// was never this user's default and probing it only reaches sockets
    /// someone else planted. The legacy file must also be a socket this user
    /// owns (`legacy_socket_is_trustworthy`) — it sits in the shared temp
    /// dir — and the connect itself verifies the serving daemon's euid.
    pub fn connect_or_spawn(name: &str) -> io::Result<Self> {
        // PT-021: a library client bypasses the CLI's clap parser, so the
        // daemon-name rules gate here — without them a name like
        // `sub/../../trav` places the daemon socket outside the socket
        // directory.
        crate::mux::ipc::validate_daemon_name(name)
            .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason))?;
        let path = default_socket_path(name);
        #[cfg(unix)]
        let legacy = std::env::var_os("XDG_RUNTIME_DIR")
            .is_none()
            .then(|| crate::mux::ipc::legacy_socket_path(name));
        #[cfg(not(unix))]
        let legacy: Option<PathBuf> = None;
        Self::connect_or_spawn_paths(&path, legacy.as_deref())
    }

    /// [`Self::connect_or_spawn`] with its env-derived paths already resolved:
    /// `legacy` is the pre-0.52 path to probe before spawning (Unix only).
    /// Tests pass paths here instead of mutating the process env (QA-196).
    fn connect_or_spawn_paths(path: &Path, legacy: Option<&Path>) -> io::Result<Self> {
        match Self::connect_within(path, REPLY_TIMEOUT) {
            Ok(client) => return Ok(client),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(err),
            Err(_) => {}
        }
        #[cfg(unix)]
        if let Some(legacy) = legacy {
            if crate::mux::ipc::legacy_socket_is_trustworthy(legacy) {
                match Self::connect_within(legacy, REPLY_TIMEOUT) {
                    Ok(client) => return Ok(client),
                    Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(err),
                    Err(_) => {}
                }
            }
        }
        #[cfg(not(unix))]
        let _ = legacy;
        Self::connect_or_spawn_at(path)
    }

    /// Connect to a daemon at `path`, spawning one when no live server owns it.
    ///
    /// A daemon that is there but takes no connection within
    /// [`REPLY_TIMEOUT`] is a `TimedOut` error, and nothing is spawned.
    ///
    /// Losing the spawn race is not an error: another client's daemon won the
    /// path, and connecting to the winner is the correct outcome.
    ///
    /// A daemon that cannot be STARTED at all — a missing or unrunnable
    /// `par-mux` binary — fails immediately, naming the paths that were tried.
    /// Only a daemon that really was spawned earns `SPAWN_CONNECT_DEADLINE`:
    /// retrying a socket nothing will ever bind buries the real cause under
    /// ten seconds of generic connect errors.
    pub fn connect_or_spawn_at(path: &Path) -> io::Result<Self> {
        match Self::connect_within(path, REPLY_TIMEOUT) {
            Ok(client) => return Ok(client),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(err),
            Err(_) => {}
        }
        // Auto-spawning from inside a pane would start a nested daemon: the
        // spawn inherits this env, PAR_MUX_ENV included, so the daemon's own
        // guard would kill it at startup — surfacing here only as the full
        // ten seconds of connect retries. Refuse up front with the reason
        // instead; connecting to an existing daemon, the branch above, is
        // unaffected.
        if let Some(reason) = super::nested_daemon_refusal() {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, reason));
        }
        let candidates = daemon_binary_candidates()?;
        let mut last_err = io::Error::new(
            io::ErrorKind::NotFound,
            "cannot locate the par-mux daemon binary",
        );
        for bin in &candidates {
            match Self::spawn_and_connect(bin, path) {
                Ok(client) => return Ok(client),
                // A candidate that could not even be STARTED (missing,
                // unrunnable) moves the search on to the next one; only
                // when every candidate failed is the error surfaced, naming
                // them all. A spawn that started but never bound its socket
                // already consumed its own deadline inside spawn_and_connect
                // — trying further candidates would multiply the wait.
                Err(err) if err.kind() == io::ErrorKind::NotFound => last_err = err,
                Err(err) => {
                    return Err(io::Error::new(
                        err.kind(),
                        format!(
                            "the par-mux daemon binary at {} started but failed to serve {}: {err}",
                            bin.display(),
                            path.display()
                        ),
                    ));
                }
            }
        }
        Err(io::Error::new(
            last_err.kind(),
            format!(
                "no par-mux daemon binary could be started (tried {}): {} — build it, \
                 place it next to the executable, or install it on PATH",
                candidates
                    .iter()
                    .map(|c| c.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                last_err
            ),
        ))
    }

    /// Start `bin` as the daemon for `socket`, then wait for it to bind.
    ///
    /// Split out of [`Self::connect_or_spawn_at`] so tests can drive the two
    /// outcomes whose costs differ by ten seconds — an unspawnable binary and
    /// a spawned daemon slow to bind — against a chosen binary path, rather
    /// than against whatever the ambient target directory happens to hold.
    fn spawn_and_connect(bin: &Path, socket: &Path) -> io::Result<Self> {
        let daemon = spawn_daemon(bin, socket)?;
        let deadline = Instant::now() + SPAWN_CONNECT_DEADLINE;
        loop {
            // Every attempt gets time to run: one refused for an expired
            // deadline would read as a daemon that is there.
            let by = deadline.max(Instant::now() + Duration::from_millis(100));
            match Self::connect_bounded(socket, by) {
                Ok(mut client) => {
                    client.spawned_daemon = Some(daemon);
                    return Ok(client);
                }
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(last) => return Err(last),
            }
        }
    }

    fn from_stream(stream: LocalStream) -> io::Result<Self> {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Stream as _;

        let writer = stream.try_clone()?;
        let (reply_tx, reply_rx) = channel::<Reply>();
        let (notification_tx, notifications_rx) =
            crossbeam_channel::unbounded::<TmuxNotification>();
        let discard_notifications = Arc::new(AtomicBool::new(false));
        let discard = Arc::clone(&discard_notifications);
        // Best-effort: named pipes (Windows) reject I/O timeouts, so there
        // the reader still needs a push to observe the flag — the same
        // graceful degradation the daemon's connection threads accept.
        let _ = stream.set_recv_timeout(Some(CLIENT_READER_POLL));
        let closed = Arc::new(AtomicBool::new(false));
        let reader_closed = Arc::clone(&closed);
        let reader = std::thread::spawn(move || {
            reader_loop(stream, reply_tx, notification_tx, &discard, reader_closed)
        });
        Ok(Self {
            writer,
            reply_rx,
            notifications_rx,
            discard_notifications,
            spawned_daemon: None,
            owed: VecDeque::new(),
            completed: VecDeque::new(),
            next_token: 0,
            closed,
            reader: Some(reader),
        })
    }

    /// Drop the handle and wait for its reader thread to end, within
    /// [`CLIENT_READER_POLL`]: a caller that forks next must have one thread.
    // Unix only: a named pipe's read has no timeout to end it.
    #[cfg(unix)]
    #[doc(hidden)]
    pub fn close_and_join(mut self) {
        let reader = self.reader.take();
        drop(self);
        if let Some(reader) = reader {
            // A reader that panicked has ended too.
            let _ = reader.join();
        }
    }

    /// Run one command and return its reply block's body lines.
    ///
    /// A block closed by `%error` still returns its body (the error text) as
    /// `Ok` — the tmux-compatible shape. Use [`Self::send_ok`] as the
    /// recommended path when a daemon rejection should be an `Err`, or
    /// [`Self::send_checked`] to tell the two closings apart yourself.
    pub fn send(&mut self, command: &str) -> io::Result<Vec<String>> {
        self.send_checked(command).map(|reply| reply.body)
    }

    /// Run one command and return its reply block's body lines, with a
    /// block the daemon closed with `%error` returned as an `Err` carrying
    /// that block's error text — the recommended path over [`Self::send`]
    /// for callers that act on rejection, so a daemon refusal can never
    /// masquerade as an empty or textual success. Use
    /// [`Self::send_checked`] when the raw [`Reply`] is wanted.
    pub fn send_ok(&mut self, command: &str) -> io::Result<Vec<String>> {
        let reply = self.send_checked(command)?;
        if !reply.ok {
            return Err(io::Error::other(format!(
                "{command} rejected: {}",
                reply.body.join("\n")
            )));
        }
        Ok(reply.body)
    }

    /// Run one command and return its reply block, including whether the
    /// daemon closed it with `%end` (success) or `%error` (failure).
    pub fn send_checked(&mut self, command: &str) -> io::Result<Reply> {
        self.send_checked_timeout(command, REPLY_TIMEOUT)
    }

    /// [`Self::send_checked`] bounded by `timeout` instead of the 10 s
    /// default. A timed-out command's reply is still owed: it is counted
    /// and discarded when it arrives, so later commands keep reading
    /// their own replies.
    pub fn send_checked_timeout(&mut self, command: &str, timeout: Duration) -> io::Result<Reply> {
        self.write_line(command)?;
        let deadline = Instant::now() + timeout;
        // Replies already owed to earlier commands arrive before this one's.
        let mut ahead = self.owed.len();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.reply_rx.recv_timeout(remaining) {
                Ok(reply) if ahead > 0 => {
                    ahead -= 1;
                    self.resolve_front(reply);
                }
                Ok(reply) => return Ok(reply),
                Err(RecvTimeoutError::Timeout) => {
                    self.owed.push_back(Owed::Abandoned);
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("no reply block within {}ms", timeout.as_millis()),
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "server closed the connection",
                    ));
                }
            }
        }
    }

    /// Assign an arrived reply to the front owed entry.
    fn resolve_front(&mut self, reply: Reply) {
        if let Some(Owed::Async(token)) = self.owed.pop_front() {
            self.completed.push_back((token, reply));
        }
    }

    /// One call is one command. The wire is line-based, so a newline inside
    /// `command` would end it and start another: text forwarded through a
    /// payload could run `kill-server` as its second line.
    fn write_line(&mut self, command: &str) -> io::Result<()> {
        if command.contains(['\n', '\r']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "command contains a newline; one call carries one command",
            ));
        }
        writeln!(self.writer, "{command}")?;
        self.writer.flush()
    }

    /// Write `command` without waiting; its reply is returned by
    /// [`Self::poll_replies`] under the returned token.
    pub fn send_nowait(&mut self, command: &str) -> io::Result<u64> {
        self.write_line(command)?;
        let token = self.next_token;
        self.next_token += 1;
        self.owed.push_back(Owed::Async(token));
        Ok(token)
    }

    /// Write `command` without waiting; its reply is read and discarded.
    pub fn send_forget(&mut self, command: &str) -> io::Result<()> {
        self.write_line(command)?;
        self.owed.push_back(Owed::Forget);
        Ok(())
    }

    /// Resolve every reply that has already arrived and return the async
    /// ones, in order. Never blocks.
    pub fn poll_replies(&mut self) -> Vec<(u64, Reply)> {
        while let Ok(reply) = self.reply_rx.try_recv() {
            self.resolve_front(reply);
        }
        self.completed.drain(..).collect()
    }

    /// Fire-and-forget and async commands whose reply has not arrived yet.
    pub fn outstanding(&self) -> usize {
        self.owed
            .iter()
            .filter(|owed| !matches!(owed, Owed::Abandoned))
            .count()
    }

    /// Pushed notifications (`%output` and friends), already parsed.
    ///
    /// The receiver type is [`crate::mux::crossbeam_channel`] (re-exported
    /// from the `mux` module so embedders need no crossbeam-channel
    /// manifest entry). The queue behind it is bounded (SEC-012): past
    /// `CLIENT_NOTIFICATION_QUEUE_BYTES` (8 MiB) of queued notifications
    /// (heap capacities counted) the reader CLOSES THE CONNECTION — the daemon's
    /// own policy for a client that stops draining — instead of dropping
    /// queued notifications silently or growing without bound. A consumer
    /// that keeps draining stays connected and keeps FIFO order; a stalled
    /// consumer gets a visible `ConnectionAborted` on its next
    /// [`MuxClient::send`] and `Disconnected` on this receiver, which is
    /// the resync signal.
    pub fn notifications(&self) -> &crossbeam_channel::Receiver<TmuxNotification> {
        &self.notifications_rx
    }

    /// Stop queueing pushed notifications: from now on the reader drops
    /// them as they arrive. For a caller that only reads replies (the
    /// `par-mux --cmd` client) — an unread queue would spend its whole
    /// budget on output the caller will never look at, for as long as a
    /// command such as `wait-output` stays parked. The socket is still
    /// read in full, so the daemon never sees this client back up.
    pub fn discard_notifications(&self) {
        self.discard_notifications.store(true, Ordering::Relaxed);
        while self.notifications_rx.try_recv().is_ok() {}
    }

    /// Terminate the daemon this client spawned, if it started one.
    ///
    /// The tmux model is daemon-outlives-client, so this is deliberately
    /// NOT a `Drop` impl — a disconnecting client must not kill the server
    /// other clients are using. It exists for tests and tooling that own
    /// the daemon they created. A client that attached to an existing
    /// server is a no-op.
    pub fn kill_spawned_daemon(&mut self) -> io::Result<()> {
        match self.spawned_daemon.as_mut() {
            Some(child) => {
                let _ = child.kill();
                child.wait().map(|_| ())
            }
            None => Ok(()),
        }
    }

    /// The pid of the daemon this client auto-spawned, if it started one.
    ///
    /// The exec preserves the pid, so this is the serving daemon's pid for
    /// as long as it lives. Tests assert session/process-group facts about
    /// the spawned daemon through it; `kill_spawned_daemon` remains the way
    /// to end it.
    pub fn spawned_daemon_pid(&self) -> Option<u32> {
        self.spawned_daemon.as_ref().map(|child| child.id())
    }
}

/// One command's reply block: its body lines, and whether the daemon closed
/// it with `%end` (`ok`) or `%error`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The lines between `%begin` and the closing line.
    pub body: Vec<String>,
    /// `true` for `%end`, `false` for `%error`.
    pub ok: bool,
    /// The replay fence (card 01a205ba): a successful refresh-client
    /// replay reply carries its export-time damage generation in the
    /// closing line's flags (`gen=<N>`), so a client drops every pane
    /// chunk stamped at or before it instead of re-applying bytes the
    /// replay already painted. `None` on an error close and from a
    /// pre-fence daemon.
    pub generation: Option<u64>,
    /// The replayed pane resizes the xterm.js way (`Terminal::set_xterm_resize`,
    /// ENH-045) and its replay reply says so with `reflow=1` in the closing
    /// line's flags (card 01a22d75): a client that mirrors the pane's bytes
    /// resizes its own terminal the same way, or every refit leaves it one
    /// row off the daemon grid. `false` for every other reply, on an error
    /// close, and from a daemon older than the flag.
    pub reflow: bool,
    /// The replayed pane's keyboard state, which the body does not carry:
    /// its Kitty keyboard flags (`kbd=<flags>`) and modifyOtherKeys level
    /// (`mok=<level>`). `None` from a daemon that does not say.
    pub keyboard: Option<(u16, u8)>,
    /// The colours a program set in the replayed pane, as the OSC 4, 10, 11
    /// and 12 sequences of `Terminal::program_color_sequences` (`colors=` in
    /// the closing line's flags, base64). Empty when it set none. `None` when
    /// the token is missing (an older daemon), malformed or too large.
    pub colors: Option<String>,
    /// The main screen's keyboard state while the alternate screen is shown,
    /// its flag stack (oldest first) and flags (`kbdmain=` in the closing
    /// line's flags). `None` when there is none, from an older daemon, and
    /// for a malformed token.
    pub hidden_keyboard: Option<(Vec<u16>, u16)>,
    /// The replayed pane's Kitty keyboard flag stack, oldest first: the
    /// entries `kbdstack=` names on a replay's closing line. Empty when the
    /// token is missing (every other reply, an older daemon, an empty stack),
    /// malformed or longer than 16 entries.
    pub keyboard_stack: Vec<u16>,
}

/// The daemon's flag space on a reply's closing line (`%end <command-number>
/// <ok> …`): the replay fence `gen=<N>` (card 01a205ba) and the replayed
/// pane's resize reflow `reflow=1` (card 01a22d75) and keyboard state
/// `kbd=<flags> mok=<level>`. Only the tokens after the fixed prefix read as
/// flags.
pub(crate) fn closing_flags(line: &str) -> (Option<u64>, bool, Option<(u16, u8)>) {
    let mut generation = None;
    let mut reflow = false;
    let (mut keyboard, mut modify_other_keys) = (None, None);
    for token in line.split_whitespace().skip(3) {
        if let Some(digits) = token.strip_prefix("gen=") {
            generation = digits.parse().ok();
        } else if token == "reflow=1" {
            reflow = true;
        } else if let Some(digits) = token.strip_prefix("kbd=") {
            keyboard = digits.parse().ok();
        } else if let Some(digits) = token.strip_prefix("mok=") {
            modify_other_keys = digits.parse().ok();
        }
    }
    (generation, reflow, keyboard.zip(modify_other_keys))
}

/// The most numbers a `kbdmain=` token holds: 16 stack entries and the flags.
const MAX_HIDDEN_KEYBOARD_NUMBERS: usize = 17;

/// The `kbdmain=<stack entries>,<flags>` token among `tokens`, on the closing
/// line of a replay and on the seed header. The last number is the flags.
pub(crate) fn hidden_keyboard_token<'a>(
    mut tokens: impl Iterator<Item = &'a str>,
) -> Option<(Vec<u16>, u16)> {
    let list = tokens.find_map(|token| token.strip_prefix("kbdmain="))?;
    let mut numbers = Vec::new();
    for digits in list.split(',') {
        if numbers.len() == MAX_HIDDEN_KEYBOARD_NUMBERS
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        numbers.push(digits.parse::<u16>().ok()?);
    }
    let flags = numbers.pop()?;
    Some((numbers, flags))
}

/// The most entries a `kbdstack=` token holds.
const MAX_KEYBOARD_STACK_ENTRIES: usize = 16;

/// The `kbdstack=<stack entries>` token among `tokens`, on the closing line of
/// a replay; empty when it is missing or not valid. The streaming mirror
/// (`seed_keyboard_stack`) reads the same grammar.
pub(crate) fn keyboard_stack_token<'a>(mut tokens: impl Iterator<Item = &'a str>) -> Vec<u16> {
    let Some(list) = tokens.find_map(|token| token.strip_prefix("kbdstack=")) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for digits in list.split(',') {
        if entries.len() == MAX_KEYBOARD_STACK_ENTRIES
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return Vec::new();
        }
        let Ok(entry) = digits.parse() else {
            return Vec::new();
        };
        entries.push(entry);
    }
    entries
}

/// The longest colour token read: all 256 palette entries and the three
/// defaults encode to less than 6 KiB.
const MAX_COLORS_TOKEN_BYTES: usize = 8 * 1024;

/// The `colors=<base64>` token among `tokens`: the program colours of a pane,
/// on the closing line of its replay and on the seed header. Only complete
/// colour sequences in the form `Terminal::program_color_sequences` writes are
/// accepted, so the token carries nothing else into a terminal.
pub(crate) fn colors_token<'a>(mut tokens: impl Iterator<Item = &'a str>) -> Option<String> {
    use base64::Engine as _;
    let encoded = tokens.find_map(|token| token.strip_prefix("colors="))?;
    if encoded.len() > MAX_COLORS_TOKEN_BYTES {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let sequences = String::from_utf8(decoded).ok()?;
    sequences
        .split_inclusive('\x07')
        .all(is_color_sequence)
        .then_some(sequences)
}

/// One `OSC 4;<index>;#rrggbb BEL` or `OSC 10|11|12;#rrggbb BEL`.
fn is_color_sequence(sequence: &str) -> bool {
    let Some(body) = sequence
        .strip_prefix("\x1b]")
        .and_then(|rest| rest.strip_suffix('\x07'))
    else {
        return false;
    };
    let Some((head, color)) = body.rsplit_once(";#") else {
        return false;
    };
    let code_ok = match head.strip_prefix("4;") {
        Some(index) => index.bytes().all(|b| b.is_ascii_digit()) && index.parse::<u8>().is_ok(),
        None => matches!(head, "10" | "11" | "12"),
    };
    code_ok && color.len() == 6 && color.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `cell=<width>x<height>` token of a replay reply's closing line.
fn closing_cell_size(line: &str) -> Option<(u16, u16)> {
    let token = line.split_whitespace().skip(3);
    let (width, height) = token
        .filter_map(|t| t.strip_prefix("cell="))
        .next()?
        .split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?)).filter(|(w, h)| *w > 0 && *h > 0)
}

impl Drop for MuxClient {
    fn drop(&mut self) {
        // The reader thread holds the stream this handle was built from, so
        // closing the writer alone would leave the daemon connection open
        // until some push happened to wake the reader into forwarding to a
        // dead channel. Flag it instead: with a recv timeout set (Unix), the
        // reader wakes within [`CLIENT_READER_POLL`], drops the stream, and
        // the daemon sees EOF. Named pipes (Windows) reject recv timeouts,
        // so there a command is sent to make the daemon answer: without it a
        // quiet daemon keeps this dropped client attached, with its size claim.
        self.closed.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        {
            if let Ok(mut wake) = self.writer.try_clone() {
                // Off this thread: a write to a hung daemon can block.
                std::thread::spawn(move || {
                    let _ = writeln!(wake, "version");
                    let _ = wake.flush();
                });
            }
        }
    }
}

/// The sole producer's ledger of queued notification sizes (SEC-012). The
/// consumer only ever pops the channel head, so between syncs the ledger
/// can only OVERSTATE the queue — a consumer pop that has landed since the
/// last [`NotificationLedger::sync`] — and an overstatement trips the cap
/// slightly early, never late. It therefore needs no lock with the
/// consumer: `sync` trims its head to the channel's `len()` before each
/// push and the running total is exact again.
#[derive(Default)]
struct NotificationLedger {
    sizes: VecDeque<usize>,
    bytes: usize,
}

impl NotificationLedger {
    /// Trim the ledger head to a snapshot of the queue's item count. Every
    /// pop is a head pop (crossbeam is FIFO), so the trim is the exact
    /// correction.
    fn sync(&mut self, queued: usize) {
        while self.sizes.len() > queued {
            match self.sizes.pop_front() {
                Some(size) => self.bytes = self.bytes.saturating_sub(size),
                None => break,
            }
        }
    }

    /// The ledger half of one successful push.
    fn record_push(&mut self, size: usize) {
        self.sizes.push_back(size);
        self.bytes += size;
    }
}

/// True when admitting one more notification of `size` bytes with `queued`
/// items already in the channel would pass either queue bound: the byte
/// budget (which an oversized single notification passes by itself, since
/// the ledger total is never negative) or the item backstop. Exhaustive
/// over both bounds so no third rule can grow later unnoticed.
fn notification_overflows(ledger_bytes: usize, size: usize, queued: usize) -> bool {
    ledger_bytes + size > CLIENT_NOTIFICATION_QUEUE_BYTES
        || queued + 1 > CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS
}

/// Rough in-memory size of one notification: its fixed size plus the heap
/// capacity of every payload it carries. Only the queue byte budget
/// consumes this, so precision is unnecessary, and overestimation is the
/// safe direction for a memory bound — it drops slightly earlier than the
/// true usage would require. Exhaustive over the enum, so a new
/// `TmuxNotification` variant fails to compile here until its payloads are
/// accounted.
fn notification_bytes(notification: &TmuxNotification) -> usize {
    use TmuxNotification as N;

    let cap = |s: &String| s.capacity();
    std::mem::size_of_val(notification)
        + match notification {
            N::Begin { flags, .. } | N::End { flags, .. } | N::Error { flags, .. } => cap(flags),
            N::Output { pane_id, data, .. } | N::ExtendedOutput { pane_id, data, .. } => {
                cap(pane_id) + data.capacity()
            }
            N::OutputDamage {
                pane_id, ranges, ..
            } => cap(pane_id) + ranges.capacity() * std::mem::size_of::<(u32, u32)>(),
            N::PaneModeChanged { pane_id }
            | N::Pause { pane_id }
            | N::Continue { pane_id }
            | N::PaneRespawned { pane_id } => cap(pane_id),
            N::CellSize { .. } => 0,
            N::WindowPaneChanged { window_id, pane_id } => cap(window_id) + cap(pane_id),
            N::WindowClose { window_id }
            | N::UnlinkedWindowClose { window_id }
            | N::UnlinkedWindowAdd { window_id } => cap(window_id),
            N::SessionWindowChanged {
                session_id,
                window_id,
            } => cap(session_id) + cap(window_id),
            N::WindowAdd {
                window_id,
                window_layout,
                window_visible_layout,
                window_raw_flags,
            }
            | N::LayoutChange {
                window_id,
                window_layout,
                window_visible_layout,
                window_raw_flags,
            } => {
                cap(window_id)
                    + cap(window_layout)
                    + cap(window_visible_layout)
                    + cap(window_raw_flags)
            }
            N::WindowRenamed { window_id, name } | N::UnlinkedWindowRenamed { window_id, name } => {
                cap(window_id) + cap(name)
            }
            N::SessionChanged { session_id, name } | N::SessionRenamed { session_id, name } => {
                cap(session_id) + cap(name)
            }
            N::ClientSessionChanged {
                client,
                session_id,
                name,
            } => cap(client) + cap(session_id) + cap(name),
            N::ClientDetached { client } | N::ClientAttached { client } => cap(client),
            N::ClientLeft {
                client,
                session_id,
                window_id,
            } => {
                cap(client) + session_id.as_ref().map_or(0, cap) + window_id.as_ref().map_or(0, cap)
            }
            N::PaneExited { pane_id, .. } => cap(pane_id),
            N::AgentStateChanged {
                pane_id,
                agent,
                state,
                source,
                ws,
                msg,
            } => cap(pane_id) + cap(agent) + cap(state) + cap(source) + cap(ws) + cap(msg),
            N::AgentReleased { pane_id, agent } | N::AgentTelemetryChanged { pane_id, agent } => {
                cap(pane_id) + cap(agent)
            }
            N::PaneTitleChanged { pane_id, title } => cap(pane_id) + cap(title),
            N::PaneBorderColor { pane_id, color } => cap(pane_id) + cap(color),
            N::SubscriptionChanged {
                name,
                session_id,
                window_id,
                pane_id,
                value,
            } => {
                cap(name)
                    + session_id.as_ref().map_or(0, cap)
                    + window_id.as_ref().map_or(0, cap)
                    + pane_id.as_ref().map_or(0, cap)
                    + cap(value)
            }
            N::PasteBufferChanged { name } | N::PasteBufferDeleted { name } => cap(name),
            N::Notification { title, body } => cap(title) + cap(body),
            N::ReplyBody { data, .. } => data.capacity(),
            N::Unknown { line } => cap(line),
            N::TerminalOutput { data } => data.capacity(),
            N::SessionsChanged | N::WorkspacesChanged | N::ConfigChanged | N::Exit { .. } => 0,
        }
}

/// Split one connection's byte stream into reply blocks and notifications.
fn reader_loop(
    stream: LocalStream,
    reply_tx: Sender<Reply>,
    notification_tx: crossbeam_channel::Sender<TmuxNotification>,
    discard: &AtomicBool,
    closed: Arc<AtomicBool>,
) {
    let mut reader = BufReader::new(stream);
    let mut parser = TmuxControlParser::new(true);
    // The cell size last handed to the consumer.
    let mut cell_size = None;
    // The open reply block: its command number and body so far.
    let mut open: Option<(u32, Vec<String>)> = None;
    // The SEC-012 ledger: the sole producer's running total of the queue's
    // accounted bytes, resynced before every push.
    let mut ledger = NotificationLedger::default();
    loop {
        if closed.load(Ordering::Relaxed) {
            break;
        }
        let line = match read_daemon_line(&mut reader, MAX_REPLY_LINE_BYTES, &closed) {
            DaemonLine::Line(line) => line,
            DaemonLine::Oversize => {
                log::warn!(
                    "par-mux client: daemon line exceeded {MAX_REPLY_LINE_BYTES} bytes; \
                     closing the connection"
                );
                break;
            }
            // EOF, a read fault, or a non-UTF-8 line: the same clean break
            // `lines()` produced, so a pending command reports
            // ConnectionAborted on the dropped reply channel.
            DaemonLine::Closed => break,
        };
        match framing(&line) {
            // A begin opens a block only when none is open — the daemon
            // writes each block atomically, so a begin inside an open
            // block is content that happens to look like framing.
            Some((Framing::Begin, number)) if open.is_none() => {
                open = Some((number, Vec::new()));
            }
            // A close ends the block only when it carries the SAME command
            // number as the begin that opened it (tmux's own rule). Reply
            // bodies are written raw — a pane that printed %end/%begin
            // lines rides them into capture-pane/show-buffer bodies, and a
            // mismatched close must stay content or every later command
            // would answer with the previous one's leftover block.
            Some((kind @ (Framing::End | Framing::Error), number)) if matches!(open, Some((open_number, _)) if open_number == number) =>
            {
                let (_, body) = open.take().expect("the guard matched an open block");
                // The closing line's trailing tokens are the daemon's flag
                // space: the replay fence and the replayed pane's resize
                // reflow ride there (cards 01a205ba, 01a22d75).
                let (generation, reflow, keyboard) = closing_flags(&line);
                // A replay reply names the daemon's cell size. It reaches the
                // consumer as the broadcast of a change does, ahead of the
                // pane output that follows the reply.
                let told = closing_cell_size(&line)
                    .filter(|s| Some(*s) != cell_size && !discard.load(Ordering::Relaxed));
                if let Some(size) = told {
                    let (width, height) = size;
                    let notification = TmuxNotification::CellSize { width, height };
                    ledger.sync(notification_tx.len());
                    let bytes = notification_bytes(&notification);
                    if !notification_overflows(ledger.bytes, bytes, notification_tx.len())
                        && notification_tx.try_send(notification).is_ok()
                    {
                        ledger.record_push(bytes);
                        cell_size = Some(size);
                    }
                }
                let reply = Reply {
                    body,
                    ok: kind == Framing::End,
                    generation,
                    reflow,
                    keyboard,
                    colors: colors_token(line.split_whitespace().skip(3)),
                    hidden_keyboard: hidden_keyboard_token(line.split_whitespace().skip(3)),
                    keyboard_stack: keyboard_stack_token(line.split_whitespace().skip(3)),
                };
                if reply_tx.send(reply).is_err() {
                    break;
                }
            }
            _ => {
                if let Some((_, body)) = open.as_mut() {
                    body.push(line);
                } else {
                    // lines() strips the terminator; the parser only emits
                    // complete lines, so hand it back the newline it
                    // buffers on.
                    let mut framed = line.clone().into_bytes();
                    framed.push(b'\n');
                    let mut forwarded = true;
                    'notifications: for notification in parser.parse(&framed) {
                        if discard.load(Ordering::Relaxed) {
                            continue;
                        }
                        // SEC-012: the queue is bounded and overflow
                        // disconnects, like the daemon's rule. The ledger
                        // can only overstate between syncs (the consumer
                        // pops heads), so the check never underestimates.
                        let size = notification_bytes(&notification);
                        ledger.sync(notification_tx.len());
                        if notification_overflows(ledger.bytes, size, notification_tx.len()) {
                            log::warn!(
                                "par-mux client: notification queue exceeded its budget \
                                 ({CLIENT_NOTIFICATION_QUEUE_BYTES} bytes / \
                                 {CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS} items); \
                                 closing the connection"
                            );
                            forwarded = false;
                            break 'notifications;
                        }
                        // The queue bounds above mean the channel never
                        // fills: try_send only fails when the consumer is
                        // gone, which ends the reader like any other dead
                        // channel.
                        if let TmuxNotification::CellSize { width, height } = notification {
                            cell_size = Some((width, height));
                        }
                        if notification_tx.try_send(notification).is_err() {
                            forwarded = false;
                            break 'notifications;
                        }
                        ledger.record_push(size);
                    }
                    if !forwarded {
                        break;
                    }
                }
            }
        }
    }
}

/// One line from the daemon, as `reader_loop` consumes it.
#[derive(Debug, PartialEq, Eq)]
enum DaemonLine {
    /// A line with its `\n` (and a preceding `\r`) stripped, like `Lines`;
    /// also an unterminated final line read before EOF.
    Line(String),
    /// EOF with nothing pending, a read fault, or a non-UTF-8 line: the
    /// same clean break `lines()` produced, so a pending command reports
    /// ConnectionAborted on the dropped reply channel.
    Closed,
    /// The line passed `max` bytes.
    Oversize,
}

/// One bounded daemon line. `fill_line_bounded` keeps the bytes raw across
/// read wakes, so a healthy sender's pause never loses a partial line, and
/// an unterminated stream trips the budget without a newline — the
/// property `Lines` lacks (it grows one `String` without limit).
fn read_daemon_line<R: BufRead>(reader: &mut R, max: usize, closed: &AtomicBool) -> DaemonLine {
    let mut buf = Vec::new();
    loop {
        // A poll wake re-enters here before the next fill, so a Drop while
        // parked in the read ends this line read promptly.
        if closed.load(Ordering::Relaxed) {
            return DaemonLine::Closed;
        }
        match fill_line_bounded(reader, &mut buf, max) {
            Ok(LineFill::Complete) => break,
            Ok(LineFill::Eof) if buf.is_empty() => return DaemonLine::Closed,
            Ok(LineFill::Eof) => break,
            Ok(LineFill::Oversize) => return DaemonLine::Oversize,
            // The stream carries CLIENT_READER_POLL so Drop closes the
            // connection; a wake must keep `buf` (Lines would drop it).
            Err(err) if is_poll_wake(&err) => continue,
            Err(_) => return DaemonLine::Closed,
        }
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    String::from_utf8(buf).map_or(DaemonLine::Closed, DaemonLine::Line)
}

/// Which framing line a connection line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    Begin,
    End,
    Error,
}

/// Parse a `%begin`/`%end`/`%error` line into its kind and command number
/// (`%begin <time> <number> <flags>`). `None` when the line is not framing
/// or is malformed — the first whitespace field must be exactly the
/// keyword, and the number must parse, so body content that merely starts
/// with `%end` does not qualify.
fn framing(line: &str) -> Option<(Framing, u32)> {
    let mut fields = line.split_whitespace();
    let kind = match fields.next()? {
        "%begin" => Framing::Begin,
        "%end" => Framing::End,
        "%error" => Framing::Error,
        _ => return None,
    };
    let _timestamp = fields.next()?;
    let number = fields.next()?.parse().ok()?;
    Some((kind, number))
}

/// Where the par-mux daemon binary is looked up, in order: next to our own
/// executable first, then on `PATH` — the bundled daemon (shipped beside the
/// par-term binary in releases) wins over whatever an older install left on
/// `PATH`, while a `cargo install par-term-emu-core-rust --bin par-mux`-style
/// standalone install stays reachable when no sibling exists.
///
/// Returns a list; the caller tries each in order and the combined error
/// names every path tried, so the resolution order stays visible at the
/// failure where it mattered.
fn daemon_binary_candidates() -> io::Result<Vec<PathBuf>> {
    #[cfg(unix)]
    let file_name = "par-mux";
    #[cfg(windows)]
    let file_name = "par-mux.exe";

    let mut candidates = vec![exe_sibling_daemon(file_name)?];
    // PATH lookup second. `which`-style search via the PATH env var: skip
    // empty segments (embedded `::`), and only propose entries that exist,
    // so the spawn error names real candidates rather than every PATH miss.
    if let Some(path_var) = std::env::var_os("PATH") {
        candidates.extend(path_daemon_candidates(&path_var, file_name));
    }
    Ok(candidates)
}

/// Nearest ancestor of `dir` (`dir` itself first, at most six levels up)
/// that contains `file_name`.
///
/// Six levels covers both layouts test binaries actually land in: classic
/// builds put them in `<target>/<profile>/deps` (one hop from the bin in
/// `<target>/<profile>`), while cargo 1.100's build-dir split puts them in
/// `<target>/<profile>/build/<pkg>/<hash>/out` (four hops).
fn daemon_sibling_from(dir: &Path, file_name: &str) -> Option<PathBuf> {
    let mut cur = dir.to_path_buf();
    for _ in 0..6 {
        let candidate = cur.join(file_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        cur = cur.parent()?.to_path_buf();
    }
    None
}

/// The exe-relative half of [`daemon_binary_candidates`]: the daemon bin
/// sitting next to our own executable.
fn exe_sibling_daemon(file_name: &str) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let Some(exe_dir) = exe.parent().map(Path::to_path_buf) else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "cannot locate the par-mux daemon binary: {} has no parent directory",
                exe.display()
            ),
        ));
    };
    // Resolve through the real layouts first; when no ancestor holds the
    // bin, keep the classic deps-walk target as the candidate so a cold
    // tree still fails naming the familiar build-it location.
    if let Some(found) = daemon_sibling_from(&exe_dir, file_name) {
        return Ok(found);
    }
    let profile_dir = if exe_dir.file_name() == Some(std::ffi::OsStr::new("deps")) {
        exe_dir.parent().map(Path::to_path_buf).unwrap_or(exe_dir)
    } else {
        exe_dir
    };
    Ok(profile_dir.join(file_name))
}

/// The PATH half of [`daemon_binary_candidates`]: every PATH entry that
/// actually holds the daemon binary. Split out as a pure function of the
/// PATH value so tests can drive it with a synthetic PATH instead of
/// mutating the process environment.
fn path_daemon_candidates(path_var: &std::ffi::OsStr, file_name: &str) -> Vec<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|entry| !entry.as_os_str().is_empty())
        .map(|entry| entry.join(file_name))
        .filter(|candidate| candidate.is_file())
        .collect()
}

/// Start `bin` as a par-mux daemon owning `socket`.
///
/// A spawn failure is returned, not swallowed: it means no process will ever
/// bind `socket`, so the caller has to fail now rather than spend
/// `SPAWN_CONNECT_DEADLINE` waiting on a daemon that was never started. The
/// error names the path tried and keeps the OS error kind, so a missing
/// binary stays distinguishable from one that is present but unexecutable.
///
/// The child handle is returned so the spawner can end the daemon later —
/// dropping it (as an earlier version did) orphans a live process, one leak
/// per spawn.
fn spawn_daemon(bin: &Path, socket: &Path) -> io::Result<std::process::Child> {
    let mut command = std::process::Command::new(bin);
    // --foreground: this spawner owns the child's lifecycle (it is killed
    // through the held Child), so the spawned process must BE the daemon —
    // the default daemonize-to-background would orphan a grandchild this
    // handle can never name.
    command
        .arg("--socket")
        .arg(socket)
        .arg("--foreground")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Detach into a fresh session (herdr's pre_exec setsid; tmux daemonizes
    // its server for the same reason): a daemon left in the spawner's
    // process group dies with that terminal's SIGHUP/SIGINT — taking every
    // pane, unsaved — and Ctrl-Z stops it. After setsid it leads its own
    // session with no controlling tty, so terminal-generated signals can
    // never reach it. Between fork and exec the child's pid cannot equal any
    // existing pgid, so the setsid cannot fail with EPERM.
    // SAFETY: the pre_exec hook runs in the forked child before exec, where
    // only async-signal-safe work is sound. It calls setsid(2) (listed as
    // async-signal-safe) and, on failure, builds an OS-error io::Error, which
    // only reads errno and allocates nothing; it touches no lock or heap.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().map_err(|err| {
        io::Error::new(
            err.kind(),
            format!(
                "cannot start the par-mux daemon binary at {}: {err} — build it \
                     or place it next to the executable",
                bin.display()
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::ipc::bind_local_listener;

    #[test]
    fn daemon_sibling_walk_finds_the_bin_from_both_cargo_layouts() {
        let root = std::env::temp_dir().join(format!("ptecr-sibling-{}", std::process::id()));
        let deps = root.join("target/debug/deps");
        let out = root.join("target/debug/build/par-mux/a5fdeaf04a8c1f9f/out");
        std::fs::create_dir_all(&deps).expect("deps tree");
        std::fs::create_dir_all(&out).expect("out tree");
        let bin = root.join("target/debug/par-mux");
        std::fs::write(&bin, b"").expect("bin file");
        // Classic layout: one hop up from deps/.
        assert_eq!(
            daemon_sibling_from(&deps, "par-mux").as_deref(),
            Some(bin.as_path())
        );
        // cargo 1.100 build-dir layout: four hops up from out/.
        assert_eq!(
            daemon_sibling_from(&out, "par-mux").as_deref(),
            Some(bin.as_path())
        );
        // No bin anywhere on the walk: None, caller keeps the classic
        // deps-walk fallback so cold-tree failures name the usual spot.
        std::fs::remove_file(&bin).expect("remove bin");
        assert_eq!(daemon_sibling_from(&deps, "par-mux"), None);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
    // Windows serves its wrapper listener, whose accept is inherent.
    #[cfg(unix)]
    use interprocess::local_socket::traits::Listener as _;

    /// How long the slow-bind daemon waits before binding its socket. Long
    /// enough that a caller which did not retry would miss it, short enough to
    /// stay far below `SPAWN_CONNECT_DEADLINE`.
    const SLOW_BIND_DELAY: Duration = Duration::from_millis(300);
    /// The bar the fast-fail path must clear. The bug was that an unspawnable
    /// binary cost the full `SPAWN_CONNECT_DEADLINE` (10s); anything near a
    /// second means the retry loop was entered anyway.
    // timing: under the 10 s spawn-connect deadline a retry loop would take.
    const FAST_FAIL_BUDGET: Duration = Duration::from_secs(8);

    /// `notifications()` hands embedders a crossbeam receiver (card 01a19d78);
    /// the re-export under `mux` is the only way they can handle that type
    /// without declaring crossbeam-channel in their own manifests.
    #[test]
    fn crossbeam_channel_is_reexported_for_embedders() {
        let (tx, rx) = crate::mux::crossbeam_channel::unbounded::<u8>();
        tx.send(1).expect("send");
        assert_eq!(rx.try_recv(), Ok(1));
    }

    /// A socket path that no other test run can ever name, cleaned up even
    /// when the test panics.
    ///
    /// A `process::id()`-derived path in the shared temp dir repeats once the
    /// OS recycles that pid, so a remnant of an earlier run collides with a
    /// later one, and a trailing `remove_file` never runs on a panic — see
    /// `mux::ipc`'s `TempSocket`, which this mirrors. The guard is returned
    /// alongside the path (not just held internally) so callers can keep it
    /// alive for as long as the socket must exist — a binder thread spawned
    /// after this call still needs the directory to be there when it binds.
    fn temp_socket(tag: &str) -> (tempfile::TempDir, PathBuf) {
        // Short prefix and tag: a slow-bind test binds a real socket here,
        // and macOS caps a Unix socket path at 104 bytes.
        let dir = tempfile::Builder::new()
            .prefix("par-mux-cli-")
            .tempdir()
            .expect("create temp dir for socket");
        let path = dir.path().join(tag);
        (dir, path)
    }

    /// A binary path guaranteed not to exist, so `spawn` must fail.
    ///
    /// The parent directory is absent too: a bare missing file next to the
    /// test binary would start existing the moment a full `cargo test` built
    /// the real `par-mux`, and the test would silently stop testing anything.
    /// Built inside a `TempDir` (removed on drop) rather than a
    /// `process::id()`-derived name in the shared temp dir, so a leftover
    /// from an earlier run can never collide with this one.
    fn missing_binary(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("absent").join("par-mux")
    }

    /// A binary that exists and spawns cleanly: this test process itself.
    ///
    /// libtest rejects `--socket` and exits immediately, which is exactly the
    /// stub wanted here — a real child process that never binds the socket,
    /// leaving the bind to the listener the test raises on its own schedule.
    fn spawnable_stub() -> PathBuf {
        std::env::current_exe().expect("the test binary's own path")
    }

    #[test]
    fn an_unspawnable_daemon_binary_fails_fast_and_names_the_path() {
        let (dir, socket) = temp_socket("nospawn");
        let bin = missing_binary(&dir);

        let started = Instant::now();
        let err = MuxClient::spawn_and_connect(&bin, &socket)
            .err()
            .expect("a daemon binary that cannot be started is an error");
        let elapsed = started.elapsed();

        // timing: relative to the spawn-connect deadline.
        assert!(
            elapsed < FAST_FAIL_BUDGET,
            "a daemon binary that cannot be started must fail immediately, not \
             after the {}s spawn-connect deadline — nothing will ever bind the \
             socket, so every retry is waste. Took {elapsed:?}",
            SPAWN_CONNECT_DEADLINE.as_secs()
        );
        let message = err.to_string();
        assert!(
            message.contains(&bin.display().to_string()),
            "the error must name the binary path that was tried, or the caller \
             cannot tell a missing daemon from an unreachable socket: {message}"
        );
        assert_eq!(
            err.kind(),
            io::ErrorKind::NotFound,
            "an absent binary keeps its OS error kind, so a missing daemon \
             stays distinguishable from one present but unexecutable: {message}"
        );
    }

    #[test]
    fn a_spawned_daemon_slow_to_bind_still_gets_the_retry_deadline() {
        let (dir, socket) = temp_socket("slowbind");
        let bind_at = socket.clone();

        // The daemon that binds late. The retry loop must outlast this.
        let binder = std::thread::spawn(move || {
            std::thread::sleep(SLOW_BIND_DELAY);
            let listener = bind_local_listener(&bind_at).expect("late bind");
            // One accept: the client only has to reach a live socket, and
            // holding the stream briefly keeps its reader thread attached.
            let stream = listener.accept().expect("accept the retrying client");
            std::thread::sleep(Duration::from_millis(100));
            drop(stream);
        });

        let started = Instant::now();
        let client = MuxClient::spawn_and_connect(&spawnable_stub(), &socket);
        let elapsed = started.elapsed();

        assert!(
            client.is_ok(),
            "a daemon that really was spawned must keep the full {}s deadline \
             to bind — fast-failing this case would break every slow start: {:?}",
            SPAWN_CONNECT_DEADLINE.as_secs(),
            client.err()
        );
        assert!(
            elapsed >= SLOW_BIND_DELAY,
            "the connect can only have succeeded by retrying past the bind \
             delay — {elapsed:?} is too fast to have waited for it"
        );
        // timing: the contract is that deadline.
        assert!(
            elapsed < SPAWN_CONNECT_DEADLINE,
            "the retry loop must still be bounded: {elapsed:?}"
        );

        drop(client);
        binder.join().expect("binder thread");
        drop(dir);
    }

    /// A daemon answering on the pre-0.52 default path must be attached, not
    /// silently replaced: 0.52 moved the default socket into a per-UID
    /// directory, and without the probe a fresh daemon would be spawned for
    /// the same name while the old one kept its sessions invisibly.
    ///
    /// Drives the path-injected seam: the env-derived paths `connect_or_spawn`
    /// computes are passed in, so no process env is mutated (QA-196).
    #[cfg(unix)]
    #[test]
    fn a_legacy_path_daemon_is_attached_not_replaced_by_a_second_spawn() {
        let (dir, legacy) = temp_socket("legacy.sock");
        // Where the post-0.52 default would live: absent, so the connect
        // there fails and the legacy probe runs.
        let new_path = dir.path().join("new").join("default.sock");

        // The "legacy daemon": a listener on the pre-0.52 path. MuxClient
        // sends no handshake at connect, so a held accept is a live daemon
        // from the client's point of view.
        let listener = bind_local_listener(&legacy).expect("bind the legacy path");
        let holder = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept the probing client");
            std::thread::sleep(Duration::from_millis(200));
            drop(stream);
        });

        let client = MuxClient::connect_or_spawn_paths(&new_path, Some(&legacy))
            .expect("attach to the legacy daemon");

        assert!(
            client.spawned_daemon.is_none(),
            "a daemon answered on the legacy path — spawning a second one for \
             the same name strands the old daemon and its sessions"
        );
        assert!(
            !new_path.exists(),
            "no daemon may bind the new default path while the legacy one is \
             alive: {}",
            new_path.display()
        );

        drop(client);
        holder.join().expect("holder thread");
        drop(dir);
    }

    #[test]
    fn the_daemon_binary_resolves_next_to_the_current_executable_first() {
        let candidates = daemon_binary_candidates().expect("the current exe has a directory");
        let bin = candidates
            .first()
            .expect("the exe-relative candidate is always present");
        let name = bin
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .expect("a binary file name");
        assert!(
            name.starts_with("par-mux"),
            "the first daemon-binary candidate is par-mux: {}",
            bin.display()
        );
        // Test binaries live in <target>/<profile>/deps while the daemon is
        // the sibling bin one level up, so `deps` must have been walked out of.
        assert_ne!(
            bin.parent().and_then(Path::file_name),
            Some(std::ffi::OsStr::new("deps")),
            "the deps walk-out did not happen: {}",
            bin.display()
        );
    }

    /// The PATH fallback half of the resolution order, driven through the
    /// pure [`path_daemon_candidates`]: a PATH entry holding par-mux
    /// contributes that candidate, and a PATH with no par-mux anywhere
    /// contributes nothing.
    #[test]
    fn a_daemon_on_path_is_a_candidate_and_a_path_without_one_adds_none() {
        let (dir, _socket) = temp_socket("pathlookup");
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create the PATH entry");
        #[cfg(unix)]
        let daemon = bin_dir.join("par-mux");
        #[cfg(windows)]
        let daemon = bin_dir.join("par-mux.exe");
        std::fs::write(&daemon, b"").expect("write the daemon stub");

        // A PATH with only the stub's directory in it yields exactly the
        // stub, as its own entry — nothing more, nothing less.
        let path_with = std::env::join_paths([&bin_dir]).expect("join a single PATH entry");
        let with = path_daemon_candidates(&path_with, file_name());
        assert_eq!(
            with,
            vec![daemon.clone()],
            "a PATH entry holding par-mux contributes exactly that candidate"
        );

        // A PATH pointing at a directory with no par-mux in it yields none.
        let empty = dir.path().join("no-bin-here");
        std::fs::create_dir_all(&empty).expect("create the empty PATH entry");
        let path_without = std::env::join_paths([&empty]).expect("join a single PATH entry");
        let without = path_daemon_candidates(&path_without, file_name());
        assert!(
            without.is_empty(),
            "a PATH entry without par-mux must not contribute candidates: {:?}",
            without
        );
    }

    /// A daemon already serving the primary path is attached through both
    /// public entry points without spawning anything, and ending "the
    /// spawned daemon" on such a client is a no-op, never a kill of a
    /// server other clients share.
    #[cfg(unix)]
    #[test]
    fn a_live_daemon_is_attached_without_spawning() {
        let (dir, socket) = temp_socket("live.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let holder = std::thread::spawn(move || {
            let a = listener.accept().expect("first client");
            let b = listener.accept().expect("second client");
            std::thread::sleep(Duration::from_millis(200));
            drop((a, b));
        });

        let mut via_paths =
            MuxClient::connect_or_spawn_paths(&socket, None).expect("attach via paths");
        let mut via_at = MuxClient::connect_or_spawn_at(&socket).expect("attach via at");
        for client in [&mut via_paths, &mut via_at] {
            assert_eq!(client.spawned_daemon_pid(), None);
            client
                .kill_spawned_daemon()
                .expect("no spawned daemon: a no-op");
        }
        drop((via_paths, via_at));
        holder.join().expect("holder thread");
        drop(dir);
    }

    /// A busy daemon is there: the error is `TimedOut`, and nothing is
    /// spawned in its place, which would fail with another message.
    #[cfg(target_os = "linux")]
    #[test]
    fn connect_or_spawn_gives_up_on_a_daemon_that_takes_no_connection() {
        use crate::mux::ipc::full_backlog::{answered, listener};
        let (_dir, socket) = temp_socket("busy.sock");
        let _full = listener(&socket);
        let path = socket.clone();
        let err = answered(move || MuxClient::connect_or_spawn_at(&path).err())
            .expect("no client from a daemon that takes no connection");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "the daemon on {} is there but did not take the connection within 10000ms",
                socket.display()
            )
        );
    }

    /// The same for the daemon still on the pre-0.52 path: it is not stranded
    /// behind a new one.
    #[cfg(target_os = "linux")]
    #[test]
    fn connect_or_spawn_gives_up_on_a_busy_legacy_daemon() {
        use crate::mux::ipc::full_backlog::{answered, listener};
        let (dir, legacy) = temp_socket("legacy.sock");
        let _full = listener(&legacy);
        let path = dir.path().join("new.sock");
        let new_path = path.clone();
        let err =
            answered(move || MuxClient::connect_or_spawn_paths(&new_path, Some(&legacy)).err())
                .expect("no client from a daemon that takes no connection");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert!(!path.exists(), "a second daemon was started");
    }

    /// Connecting where nothing listens is an error, not a hang or a
    /// silent spawn.
    #[test]
    fn connect_to_an_absent_socket_errors() {
        let (_dir, socket) = temp_socket("absent.sock");
        assert!(MuxClient::connect(&socket).is_err());
    }

    /// Drives the reader loop against a scripted server: a notification
    /// sent before the reply reaches `notifications()` parsed; framing
    /// lines carrying another command's number stay body content; a block
    /// closed by `%error` comes back `ok: false` with its body; and a
    /// server that closes the connection mid-command surfaces as
    /// `ConnectionAborted`, not a hang.
    #[cfg(unix)]
    #[test]
    fn replies_and_notifications_are_split_by_the_reader() {
        use std::io::{BufRead as _, Write as _};
        let (dir, socket) = temp_socket("script.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();

            assert_eq!(lines.next().unwrap().unwrap(), "capture-pane -t %1");
            writer
                .write_all(
                    b"%output %1 hi\\012\n\
                      %begin 1 5 1\n\
                      row one\n\
                      %end 1 4 1\n\
                      %begin 1 9 1\n\
                      %end 1 5 1\n",
                )
                .unwrap();

            assert_eq!(lines.next().unwrap().unwrap(), "kill-pane -t %9");
            writer
                .write_all(b"%begin 2 6 1\nno such pane: %9\n%error 2 6 1\n")
                .unwrap();

            assert_eq!(lines.next().unwrap().unwrap(), "list-panes");
            // Close without answering.
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        let reply = client.send_checked("capture-pane -t %1").expect("reply");
        assert_eq!(
            reply,
            Reply {
                body: vec![
                    "row one".to_string(),
                    "%end 1 4 1".to_string(),
                    "%begin 1 9 1".to_string(),
                ],
                ok: true,
                generation: None,
                reflow: false,
                keyboard: None,
                colors: None,
                hidden_keyboard: None,
                keyboard_stack: Vec::new(),
            },
            "mismatched framing numbers are content"
        );
        assert_eq!(
            client
                .notifications()
                .recv_timeout(crate::mux::test_wait::CEILING)
                .expect("the pre-reply notification"),
            TmuxNotification::Output {
                pane_id: "%1".to_string(),
                generation: None,
                data: b"hi\n".to_vec(),
            }
        );

        let reply = client.send_checked("kill-pane -t %9").expect("reply");
        assert_eq!(
            reply,
            Reply {
                body: vec!["no such pane: %9".to_string()],
                ok: false,
                generation: None,
                reflow: false,
                keyboard: None,
                colors: None,
                hidden_keyboard: None,
                keyboard_stack: Vec::new(),
            }
        );

        let err = client.send("list-panes").expect_err("server hung up");
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted, "{err}");
        server.join().expect("server thread");
        drop(dir);
    }

    /// A reply-only client under a stream of pushed output: with
    /// `discard_notifications` none of the `%output` lines sent ahead of
    /// the reply is queued (the reader handles every line before the
    /// block that follows them), while a default client queues them all —
    /// the control that proves the count measures the channel. PUSHED
    /// stays under both queue bounds so the keeping client is never
    /// disconnected mid-control by the SEC-012 bound it is not testing.
    #[cfg(unix)]
    #[test]
    fn discarded_notifications_are_never_queued() {
        use std::io::{BufRead as _, Write as _};
        const PUSHED: usize = 800;
        let (dir, socket) = temp_socket("discard.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let stream = listener.accept().expect("accept");
                let mut writer = stream.try_clone().expect("clone");
                let mut lines = std::io::BufReader::new(stream).lines();
                assert_eq!(lines.next().unwrap().unwrap(), "wait-output -t %1 -m X");
                for n in 0..PUSHED {
                    writeln!(writer, "%output %1 line-{n}\\012").unwrap();
                }
                writer.write_all(b"%begin 1 1 1\nX\n%end 1 1 1\n").unwrap();
            }
        });

        let mut discarding = MuxClient::connect(&socket).expect("connect");
        discarding.discard_notifications();
        let reply = discarding
            .send_checked("wait-output -t %1 -m X")
            .expect("reply");
        assert!(reply.ok);
        assert_eq!(
            discarding.notifications().try_iter().count(),
            0,
            "a discarding client queues no pushed output"
        );

        let mut keeping = MuxClient::connect(&socket).expect("connect");
        let reply = keeping
            .send_checked("wait-output -t %1 -m X")
            .expect("reply");
        assert!(reply.ok);
        assert_eq!(keeping.notifications().try_iter().count(), PUSHED);

        server.join().expect("server thread");
        drop(dir);
    }

    /// A daemon that answers each line, in order, with a block whose body is
    /// the command itself, sleeping first when the command is in `delays`.
    #[cfg(unix)]
    fn echo_daemon(
        tag: &str,
        delays: Vec<(&'static str, Duration)>,
    ) -> (tempfile::TempDir, MuxClient, std::thread::JoinHandle<()>) {
        use std::io::{BufRead as _, Write as _};
        let (dir, socket) = temp_socket(tag);
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut number = 0u32;
            for line in std::io::BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if let Some((_, delay)) = delays.iter().find(|(c, _)| *c == line) {
                    std::thread::sleep(*delay);
                }
                number += 1;
                let block = format!("%begin 1 {number} 1\n{line}\n%end 1 {number} 1\n");
                if writer.write_all(block.as_bytes()).is_err() {
                    break;
                }
            }
        });
        let client = MuxClient::connect(&socket).expect("connect");
        (dir, client, server)
    }

    #[cfg(unix)]
    fn poll_until(client: &mut MuxClient, want: usize) -> Vec<(u64, Reply)> {
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        let mut got = Vec::new();
        while got.len() < want {
            assert!(
                Instant::now() < deadline,
                "only {} of {want} replies",
                got.len()
            );
            got.extend(client.poll_replies());
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[cfg(unix)]
    #[test]
    fn async_reply_never_answers_a_later_sync_command() {
        let (_dir, mut client, _server) = echo_daemon("owed-a.sock", vec![]);
        let token = client.send_nowait("A").expect("write A");
        let reply = client.send_checked("B").expect("B");
        assert_eq!(reply.body, vec!["B".to_string()]);
        let got = client.poll_replies();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, token);
        assert_eq!(got[0].1.body, vec!["A".to_string()]);
        assert_eq!(client.outstanding(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_timed_out_wait_does_not_steal_a_later_async_or_sync_reply() {
        let (_dir, mut client, _server) =
            echo_daemon("owed-b.sock", vec![("slow", Duration::from_millis(300))]);
        let err = client
            .send_checked_timeout("slow", Duration::from_millis(40))
            .expect_err("times out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let token = client.send_nowait("C").expect("write C");
        let reply = client.send_checked("D").expect("D");
        assert_eq!(
            reply.body,
            vec!["D".to_string()],
            "the abandoned block is dropped"
        );
        let got = client.poll_replies();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, token);
        assert_eq!(got[0].1.body, vec!["C".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn async_replies_are_delivered_in_order() {
        let (_dir, mut client, _server) = echo_daemon("owed-c.sock", vec![]);
        let tokens: Vec<u64> = ["one", "two", "three"]
            .iter()
            .map(|c| client.send_nowait(c).expect("write"))
            .collect();
        let got = poll_until(&mut client, 3);
        let bodies: Vec<&str> = got.iter().map(|(_, r)| r.body[0].as_str()).collect();
        assert_eq!(bodies, ["one", "two", "three"]);
        assert_eq!(got.iter().map(|(t, _)| *t).collect::<Vec<_>>(), tokens);
    }

    #[cfg(unix)]
    #[test]
    fn forgotten_replies_are_dropped_and_drain_the_outstanding_count() {
        let (_dir, mut client, _server) = echo_daemon("owed-d.sock", vec![]);
        client.send_forget("x").expect("write x");
        client.send_forget("y").expect("write y");
        assert_eq!(client.outstanding(), 2);
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        while client.outstanding() > 0 {
            assert!(Instant::now() < deadline, "forget replies never drained");
            assert!(
                client.poll_replies().is_empty(),
                "forget replies are never returned"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A dropped handle leaves the daemon even when the daemon pushes
    /// nothing: the server reads EOF.
    #[test]
    fn a_dropped_client_disconnects_from_a_quiet_daemon() {
        use interprocess::TryClone as _;
        use std::io::Write as _;
        let (_dir, socket) = temp_socket("drop.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let (ended_tx, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            for (i, line) in std::io::BufReader::new(stream).lines().enumerate() {
                if line.is_err() {
                    break;
                }
                let reply = crate::mux::emit_block(i as u32, "ok", true);
                if writer.write_all(reply.as_bytes()).is_err() {
                    break;
                }
            }
            let _ = ended_tx.send(());
        });
        let mut client = MuxClient::connect(&socket).expect("connect");
        client.send_checked("version").expect("a reply");
        // A drop that beats the reader to its next read ends it without a
        // wake; nothing reports that the read has begun.
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(client);
        ended
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the daemon never saw the dropped client leave");
    }

    /// `read_daemon_line` strips `\n` and one preceding `\r` like `Lines`,
    /// and reads an unterminated final line before EOF.
    #[test]
    fn read_daemon_line_strips_lf_and_crlf() {
        let open = std::sync::atomic::AtomicBool::new(false);
        let mut reader = io::Cursor::new(b"a\nb\r\nc".to_vec());
        assert_eq!(
            read_daemon_line(&mut reader, 16, &open),
            DaemonLine::Line("a".into())
        );
        assert_eq!(
            read_daemon_line(&mut reader, 16, &open),
            DaemonLine::Line("b".into())
        );
        assert_eq!(
            read_daemon_line(&mut reader, 16, &open),
            DaemonLine::Line("c".into())
        );
        assert_eq!(read_daemon_line(&mut reader, 16, &open), DaemonLine::Closed);
    }

    /// A dropped handle's flag ends the line read even while data sits
    /// unread — the Drop-closes-connection contract half that keeps the
    /// daemon-side reap bounded.
    #[test]
    fn read_daemon_line_aborts_when_the_handle_is_dropped() {
        let closed = std::sync::atomic::AtomicBool::new(true);
        let mut reader = io::Cursor::new(b"data\n".to_vec());
        assert_eq!(
            read_daemon_line(&mut reader, 16, &closed),
            DaemonLine::Closed
        );
    }

    /// The budget trips mid-line without a newline — the property `Lines`
    /// lacks: it would grow one `String` forever.
    #[test]
    fn read_daemon_line_trips_the_budget_without_a_newline() {
        let open = std::sync::atomic::AtomicBool::new(false);
        let mut reader = io::Cursor::new(vec![b'x'; 300]);
        assert_eq!(
            read_daemon_line(&mut reader, 100, &open),
            DaemonLine::Oversize
        );
    }

    /// Non-UTF-8 closes the connection, matching `Lines`' InvalidData break.
    #[test]
    fn read_daemon_line_closes_on_non_utf8() {
        let open = std::sync::atomic::AtomicBool::new(false);
        let mut reader = io::Cursor::new(b"\xff\n".to_vec());
        assert_eq!(read_daemon_line(&mut reader, 16, &open), DaemonLine::Closed);
    }

    /// An unterminated daemon line past the budget ends the reader while
    /// the socket stays open: the pending `send_checked` reports
    /// `ConnectionAborted` from the dropped reply channel, not EOF.
    #[cfg(unix)]
    #[test]
    fn an_unterminated_oversize_daemon_line_aborts_the_pending_command() {
        use std::io::Write as _;
        let (dir, socket) = temp_socket("oversize.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();

            assert_eq!(lines.next().unwrap().unwrap(), "show-buffer");
            writer.write_all(b"%begin 1 5 1\n").unwrap();
            let chunk = [b'x'; 64 * 1024];
            let mut remaining = MAX_REPLY_LINE_BYTES + 1;
            while remaining > 0 {
                let take = remaining.min(chunk.len());
                writer.write_all(&chunk[..take]).unwrap();
                remaining -= take;
            }
            writer.flush().unwrap();
            // Hold the socket: a line the client never finishes reading
            // keeps the budget — not EOF — as the only way out. Blocks in
            // `next()` until the client drops its side.
            let _ = lines.next();
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        let err = client.send_checked("show-buffer").expect_err("budget trip");
        assert_eq!(
            err.kind(),
            io::ErrorKind::ConnectionAborted,
            "the budget trip must surface as the dropped reply channel, not a hang: {err}"
        );
        drop(client);
        server.join().expect("server thread");
        drop(dir);
    }

    /// The platform daemon file name, shared by the tests above.
    fn file_name() -> &'static str {
        #[cfg(unix)]
        {
            "par-mux"
        }
        #[cfg(windows)]
        {
            "par-mux.exe"
        }
    }

    /// The framing parser accepts the daemon's `%begin/%end/%error <time>
    /// <number> <flags>` shape and rejects everything else — a bare
    /// keyword, a missing or non-numeric number, and content that merely
    /// starts with a keyword are all body, not framing.
    #[test]
    fn framing_parses_only_well_formed_numbered_lines() {
        assert_eq!(framing("%begin 1780000000 4 1"), Some((Framing::Begin, 4)));
        assert_eq!(framing("%end 1780000000 4 1"), Some((Framing::End, 4)));
        assert_eq!(framing("%error 0 12 1"), Some((Framing::Error, 12)));
        assert_eq!(framing("%end"), None, "no fields at all");
        assert_eq!(framing("%end 1780000000"), None, "number missing");
        assert_eq!(framing("%end 1780000000 x 1"), None, "number not numeric");
        assert_eq!(
            framing("%endless 1780000000 4 1"),
            None,
            "keyword is a prefix of a longer word, not a field"
        );
        assert_eq!(
            framing("%output %0 1"),
            None,
            "a notification is not framing"
        );
    }

    /// `send_ok` is the recommended send (QA-006): a `%error` closing is an
    /// `Err` naming the command and carrying the daemon's error text, while
    /// the tmux-compatible `send` keeps returning the error body as `Ok` —
    /// the sharp edge this variant exists to remove.
    #[cfg(unix)]
    #[test]
    fn send_ok_turns_error_blocks_into_err_while_send_stays_ok() {
        use std::io::{BufRead as _, Write as _};
        let (dir, socket) = temp_socket("sendok.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "list-panes");
            writer
                .write_all(b"%begin 1 1 1\n%0 shell\n%1 vim\n%end 1 1 1\n")
                .unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "kill-pane -t %9");
            writer
                .write_all(b"%begin 1 2 1\nno such pane: %9\n%error 1 2 1\n")
                .unwrap();
            assert_eq!(lines.next().unwrap().unwrap(), "kill-pane -t %9");
            writer
                .write_all(b"%begin 1 3 1\nno such pane: %9\n%error 1 3 1\n")
                .unwrap();
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        // Success path: the body lines come back exactly; a caller folding
        // them into one string joins with "\n" so the line tokens stay
        // separate.
        let body = client.send_ok("list-panes").expect("%end reply is Ok");
        assert_eq!(body, vec!["%0 shell".to_string(), "%1 vim".to_string()]);
        assert_eq!(body.join("\n"), "%0 shell\n%1 vim");
        // Error path: the %error closing is an Err.
        let err = client
            .send_ok("kill-pane -t %9")
            .expect_err("%error reply is an Err");
        assert!(
            err.to_string().contains("no such pane: %9"),
            "the daemon's error text rides the Err: {err}"
        );
        assert!(
            err.to_string().contains("kill-pane"),
            "the Err names the rejected command: {err}"
        );
        // The contrast, pinned: send keeps the tmux-compatible shape and
        // hands the error body back as Ok.
        let body = client.send("kill-pane -t %9").expect("send stays Ok");
        assert_eq!(body, vec!["no such pane: %9".to_string()]);
        server.join().expect("server thread");
        drop(dir);
    }

    /// A stalled consumer cannot pin unbounded memory: once the queued
    /// notifications pass [`CLIENT_NOTIFICATION_QUEUE_BYTES`] the reader
    /// closes the connection — the daemon's own eviction rule — so the
    /// pending command reports `ConnectionAborted` instead of a reply, the
    /// receiver drains to `Disconnected`, and what was queued before the
    /// trip keeps its FIFO order (nothing was dropped to make room).
    #[cfg(unix)]
    #[test]
    fn byte_saturation_with_a_stalled_consumer_closes_the_connection() {
        use std::io::{BufRead as _, Write as _};
        let (dir, socket) = temp_socket("queue-overflow");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "flood");
            let payload = "x".repeat(64 * 1024);
            // 160 x 64 KiB accounted bytes is well past the 8 MiB budget;
            // the client consumer never drains during the flood.
            for n in 0..160u32 {
                if writeln!(writer, "%output %{n} {payload}").is_err() {
                    break;
                }
            }
            let _ = writer.write_all(b"%begin 1 1 1\ncompleted\n%end 1 1 1\n");
            let _ = writer.flush();
            drop(lines);
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        let err = client
            .send_checked_timeout("flood", crate::mux::test_wait::CEILING)
            .expect_err("the saturated queue must abort the pending command");
        assert_eq!(
            err.kind(),
            io::ErrorKind::ConnectionAborted,
            "overflow must surface as a disconnect, not a reply: {err}"
        );
        // The pre-trip prefix stays queued in order — overflow dropped
        // nothing.
        let queued: Vec<String> = client
            .notifications()
            .try_iter()
            .map(|notification| match notification {
                TmuxNotification::Output { pane_id, .. } => pane_id,
                other => panic!("unexpected notification: {other:?}"),
            })
            .collect();
        assert!(
            !queued.is_empty() && queued.len() < 160,
            "the queue must hold a bounded prefix of the flood: {} items",
            queued.len()
        );
        for (index, pane_id) in queued.iter().enumerate() {
            assert_eq!(pane_id, &format!("%{index}"), "FIFO prefix order");
        }
        assert_eq!(
            client.notifications().try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected),
            "the reader dropped its sender on the overflow"
        );
        drop(client);
        server.join().expect("server thread");
        drop(dir);
    }

    /// The item backstop must never bind before the byte budget: a flood
    /// of tiny notifications, far past the ~1100 undrained notifications
    /// the `window_add_replay_recovers_a_session_lost_to_ring_eviction`
    /// mux_daemon suite queues, stays connected — every parsed notification
    /// accounts more than [`MIN_NOTIFICATION_BYTES`] of ledger bytes, so
    /// the byte budget governs first and the count backstop is defense in
    /// depth against a ledger bug only.
    #[cfg(unix)]
    #[test]
    fn a_tiny_notification_flood_stays_connected() {
        use std::io::{BufRead as _, Write as _};
        const PUSHED: usize = 1100;
        let (dir, socket) = temp_socket("queue-flood-alive");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "flood");
            for n in 0..PUSHED as u32 {
                if writeln!(writer, "%output %9 l{n}\\012").is_err() {
                    break;
                }
            }
            let _ = writer.write_all(b"%begin 1 1 1\ncompleted\n%end 1 1 1\n");
            let _ = writer.flush();
            drop(lines);
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        let reply = client
            .send_checked_timeout("flood", crate::mux::test_wait::CEILING)
            .expect("a tiny-notification flood must not disconnect the client");
        assert!(reply.ok);
        let queued = client.notifications().try_iter().count();
        assert_eq!(queued, PUSHED, "every flood line was parsed and queued");
        drop(client);
        server.join().expect("server thread");
        drop(dir);
    }

    /// The overflow predicate, pinned at both boundaries: the item
    /// backstop derives from the byte budget (daemon parity) and binds
    /// only past the full item count; the byte budget binds exactly at
    /// its boundary — a push landing on the budget stays open, one byte
    /// past overflows.
    #[test]
    fn notification_overflows_pins_both_bounds() {
        assert_eq!(
            CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS,
            CLIENT_NOTIFICATION_QUEUE_BYTES / MIN_NOTIFICATION_BYTES,
            "the item backstop derives from the byte budget (daemon parity)"
        );
        assert!(
            notification_overflows(
                0,
                MIN_NOTIFICATION_BYTES,
                CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS
            ),
            "the MAX_ITEMS-th push must overflow regardless of byte size"
        );
        assert!(
            !notification_overflows(
                0,
                MIN_NOTIFICATION_BYTES,
                CLIENT_NOTIFICATION_QUEUE_MAX_ITEMS - 1
            ),
            "the last slot under the item bound stays open for tiny notifications"
        );
        assert!(
            !notification_overflows(
                CLIENT_NOTIFICATION_QUEUE_BYTES - MIN_NOTIFICATION_BYTES,
                MIN_NOTIFICATION_BYTES,
                0
            ),
            "a push landing exactly on the byte budget stays open"
        );
        assert!(
            notification_overflows(
                CLIENT_NOTIFICATION_QUEUE_BYTES - MIN_NOTIFICATION_BYTES + 1,
                MIN_NOTIFICATION_BYTES,
                0
            ),
            "one byte past the byte budget overflows"
        );
    }

    /// A consumer that drains resets the ledger's byte budget: after a
    /// full drain the next pushes are admitted again (no false overflow
    /// from a stale total) and FIFO order holds across the drain boundary.
    #[cfg(unix)]
    #[test]
    fn draining_restores_the_byte_budget_and_fifo_survives() {
        use std::io::{BufRead as _, Write as _};
        let (dir, socket) = temp_socket("queue-drain");
        let listener = bind_local_listener(&socket).expect("bind");
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            let payload = "y".repeat(64 * 1024);
            for phase in 0..2u32 {
                assert_eq!(lines.next().unwrap().unwrap(), format!("wave-{phase}"));
                // Half the budget per wave: enough that a ledger that never
                // synced would overflow by the second wave.
                for n in 0..64u32 {
                    writeln!(writer, "%output p{phase}-%{n} {payload}").unwrap();
                }
                let _ = writer
                    .write_all(format!("%begin 1 {phase} 1\nok\n%end 1 {phase} 1\n").as_bytes());
            }
        });

        let mut client = MuxClient::connect(&socket).expect("connect");
        let mut seen = Vec::new();
        for phase in 0..2u32 {
            let reply = client
                .send_checked_timeout(&format!("wave-{phase}"), crate::mux::test_wait::CEILING)
                .expect("a draining consumer keeps the connection alive");
            assert!(reply.ok);
            while let Ok(notification) = client
                .notifications()
                .recv_timeout(crate::mux::test_wait::CEILING)
            {
                if let TmuxNotification::Output { pane_id, .. } = notification {
                    let last = pane_id == format!("p{phase}-%63");
                    seen.push(pane_id);
                    if last {
                        break;
                    }
                }
            }
        }
        assert_eq!(seen.len(), 128, "every notification of both waves");
        for (index, pane_id) in seen.iter().enumerate() {
            let phase = index / 64;
            assert_eq!(
                pane_id,
                &format!("p{phase}-%{}", index % 64),
                "FIFO across the drain boundary"
            );
        }
        drop(client);
        server.join().expect("server thread");
        drop(dir);
    }

    /// A single notification whose accounted size alone passes the byte
    /// budget closes the connection by the same rule as a slow
    /// accumulation, and the accounting itself counts heap capacities
    /// (`String::capacity`, `Vec::capacity`), not just the enum's
    /// fixed size.
    #[test]
    fn an_overlarge_payload_overflows_alone_and_capacity_is_accounted() {
        // 9 MiB capacity in one payload: over the 8 MiB budget with an
        // empty ledger, so the oversized-single-notification rule is the
        // byte rule at ledger_bytes = 0.
        let oversized = TmuxNotification::Output {
            pane_id: "%1".to_string(),
            generation: None,
            data: vec![b'z'; CLIENT_NOTIFICATION_QUEUE_BYTES + 1024],
        };
        let size = notification_bytes(&oversized);
        assert!(
            size >= CLIENT_NOTIFICATION_QUEUE_BYTES + 1024,
            "the Vec's heap capacity must count toward the budget: {size}"
        );
        assert!(
            notification_overflows(0, size, 0),
            "a single over-budget notification overflows on an empty queue"
        );
        // Below the budget: a few 64 KiB outputs fit — the accounting must
        // not trip early either.
        let modest = TmuxNotification::Output {
            pane_id: "%1".to_string(),
            generation: None,
            data: vec![b'z'; 64 * 1024],
        };
        assert!(!notification_overflows(0, notification_bytes(&modest), 0));
    }

    #[test]
    fn the_colors_token_carries_only_colour_sequences() {
        use base64::Engine as _;
        let read = |sequences: &str| {
            let encoded = base64::engine::general_purpose::STANDARD.encode(sequences);
            let line = format!("%end 7 1 gen=4 colors={encoded}");
            colors_token(line.split_whitespace().skip(3))
        };
        let mut terminal = par_term_emu_core::terminal::Terminal::new(10, 2);
        terminal.process(b"\x1b]4;255;#010203\x07\x1b]10;#aabbcc\x07");
        terminal.process(b"\x1b]11;#112233\x07\x1b]12;#445566\x07");
        let all = terminal.program_color_sequences();
        assert_eq!(all.matches('\x07').count(), 4);
        assert_eq!(read(&all), Some(all.clone()));
        assert_eq!(read(""), Some(String::new()), "no program colours");
        for bad in [
            "text",
            "\x1b]10;#aabbcc",
            "\x1b]10;#aabbcc\x07x",
            "\x1b]52;c;aGk=\x07",
            "\x1b]0;#aabbcc\x07",
            "\x1b]4;256;#aabbcc\x07",
            "\x1b]4;+1;#aabbcc\x07",
            "\x1b]10;#aabbc\x07",
            "\x1b]10;#aabbcg\x07",
            "\x1b]10;#aabbcc\x1b[2J\x07",
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
        assert_eq!(read(&"\x1b]10;#aabbcc\x07".repeat(600)), None, "too large");
        assert_eq!(colors_token(["colors=!!!"].into_iter()), None);
        assert_eq!(colors_token(["gen=4"].into_iter()), None, "older daemon");
    }

    #[test]
    fn the_hidden_keyboard_token_is_bounded_and_validated() {
        let read = |token: &str| hidden_keyboard_token(["gen=4", token].into_iter());
        assert_eq!(read("kbdmain=5"), Some((vec![], 5)));
        assert_eq!(read("kbdmain=0,5"), Some((vec![0], 5)));
        assert_eq!(read("kbdmain=3,1,8"), Some((vec![3, 1], 8)));
        let most = format!("kbdmain={}9", "1,".repeat(16));
        assert_eq!(read(&most), Some((vec![1; 16], 9)));
        let over = format!("kbdmain={}9", "1,".repeat(17));
        for bad in [
            over.as_str(),
            "kbdmain=",
            "kbdmain=1,",
            "kbdmain=,1",
            "kbdmain=+1",
            "kbdmain=-1",
            "kbdmain=65536",
            "kbdmain=1;2",
            "kbdstack=1",
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    /// `kbdstack=` reaches `Reply` through the reader; anything but 1 to 16
    /// u16 digit strings reads as no stack.
    #[test]
    fn a_reply_carries_the_keyboard_stack_its_closing_line_names() {
        use std::io::{BufRead as _, Write as _};
        let sixteen: Vec<u16> = (1..=16).collect();
        let listed = |stack: &[u16]| {
            let entries: Vec<String> = stack.iter().map(u16::to_string).collect();
            format!("kbdstack={}", entries.join(","))
        };
        let cases: Vec<(String, Vec<u16>)> = vec![
            ("kbdstack=3,1,8 kbd=5 mok=0".into(), vec![3, 1, 8]),
            ("kbdstack=0,65535".into(), vec![0, 65535]),
            (listed(&sixteen), sixteen.clone()),
            ("kbd=5 mok=0".into(), vec![]),
            ("kbdstack=".into(), vec![]),
            ("kbdstack=x".into(), vec![]),
            ("kbdstack=1,,2".into(), vec![]),
            ("kbdstack=1,".into(), vec![]),
            (format!("{},17", listed(&sixteen)), vec![]),
            ("kbdstack=1,65536".into(), vec![]),
            ("kbdstack=+1".into(), vec![]),
            ("kbdstack=1,-2".into(), vec![]),
        ];
        let (dir, socket) = temp_socket("kbdstack.sock");
        let listener = bind_local_listener(&socket).expect("bind");
        let closings: Vec<String> = cases.iter().map(|(flags, _)| flags.clone()).collect();
        let server = std::thread::spawn(move || {
            let stream = listener.accept().expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            for (n, flags) in closings.iter().enumerate() {
                lines.next().unwrap().unwrap();
                write!(writer, "%begin 1 {n} 1\nscreen\n%end 1 {n} 1 {flags}\n").unwrap();
            }
            // Held open until the client hangs up.
            let _ = lines.next();
        });
        let mut client = MuxClient::connect(&socket).expect("connect");
        for (flags, want) in &cases {
            let reply = client.send_checked("refresh-client -t %1").expect("reply");
            assert_eq!(&reply.keyboard_stack, want, "{flags:?}");
        }
        drop(client);
        server.join().expect("server thread");
        drop(dir);
    }

    /// The closing line's flag space carries the replay fence and the
    /// replayed pane's resize reflow (card 01a22d75). Only the tokens
    /// after the fixed prefix read as flags, and only `reflow=1` counts.
    #[test]
    fn closing_flags_carry_the_fence_and_the_replay_reflow() {
        assert_eq!(
            closing_flags("%end 7 1 gen=42 reflow=1"),
            (Some(42), true, None)
        );
        assert_eq!(closing_flags("%end 7 1 reflow=1"), (None, true, None));
        assert_eq!(closing_flags("%end 7 1 gen=42"), (Some(42), false, None));
        // A pre-flag daemon's plain close, and malformed values.
        assert_eq!(closing_flags("%end 7 1"), (None, false, None));
        assert_eq!(
            closing_flags("%end 7 1 gen=4 reflow=1 kbd=5 mok=0"),
            (Some(4), true, Some((5, 0)))
        );
        // One token alone says nothing.
        assert_eq!(closing_flags("%end 7 1 kbd=5"), (None, false, None));
        assert_eq!(
            closing_flags("%error 7 1 gen=x reflow=0"),
            (None, false, None)
        );
        // The command number is not a flag.
        assert_eq!(closing_flags("%end gen=1 1 reflow=1"), (None, true, None));
    }
}
