//! One control client's thread: registration (broadcast enrolment, held
//! state replay, attach announcement) and the read-dispatch-reply loop.

use super::*;
use crate::mux::tree::with_tree;

/// The stack a connection's reader thread is spawned with: the thread that
/// runs command dispatch, screen capture and the replay export. A release
/// daemon's measured peak on this thread is 48 KiB (capture of a 30,000-line
/// scrollback, the replay export and a 120-deep hook frame, linux/arm64,
/// 2026-12-11); this is eight times that. The reader and writer stacks are
/// what one observer adds to the daemon's virtual memory, so their size is
/// what keeps an ordinary observer under 1 MiB: the platform adds 84 KiB to
/// every thread on glibc and about 200 KiB on macOS, so an observer costs
/// about 0.7 MiB on Linux and 0.9 MiB on macOS. `None` is the platform's
/// default (2 MiB): a debug build keeps it, because the same work measured
/// 264 KiB unoptimized and an unoptimized panic with a backtrace overflowed
/// every stack under 1 MiB, which would turn a handler's contained panic
/// into the daemon's abort.
#[cfg(not(debug_assertions))]
pub(super) const CLIENT_READER_STACK: Option<usize> = Some(384 * 1024);
/// [`CLIENT_READER_STACK`] in a debug build: the platform default.
#[cfg(debug_assertions)]
pub(super) const CLIENT_READER_STACK: Option<usize> = None;

/// The stack a connection's writer thread is spawned with. That thread
/// dequeues lines and writes them; a release daemon's measured peak is
/// 12 KiB (same measurement as [`CLIENT_READER_STACK`]), a tenth of this.
/// Same rule for debug builds.
#[cfg(not(debug_assertions))]
pub(super) const CLIENT_WRITER_STACK: Option<usize> = Some(128 * 1024);
/// [`CLIENT_WRITER_STACK`] in a debug build: the platform default.
#[cfg(debug_assertions)]
pub(super) const CLIENT_WRITER_STACK: Option<usize> = None;

/// Where a connection's command numbers start. A reply body can hold any text
/// a pane printed, and its number is what tells the closing line apart, so a
/// program must not be able to predict it.
fn first_command_number(client_id: u64) -> u32 {
    use std::hash::{BuildHasher as _, RandomState};
    RandomState::new().hash_one(client_id) as u32
}

/// A connection's one-time join to the broadcast registry. Deferred until
/// the first control command (or error reply), so hook-only connections
/// never receive pushes; the abort handle moves into the registry then.
/// Registration also replays held state (ENH-037): one `%pane-exited` per
/// held pane and one `%layout-change` per zoomed window, queued on the
/// client's own channel ahead of its first command's reply.
pub(super) struct Registration {
    pub(super) done: bool,
    /// The `%client-attached` announcement has gone out. It waits for the
    /// connection's first size report (`refresh-client -C`) so one-shot
    /// command clients, which never report one, are neither announced nor
    /// missed.
    pub(super) announced: bool,
    pub(super) abort: Option<ConnectionAbort>,
    pub(super) live_pane_output: bool,
}

impl Registration {
    pub(super) fn ensure(
        &mut self,
        tree: &Arc<Mutex<MuxTree>>,
        clients: &Clients,
        client_id: u64,
        tx: &ClientTx,
        queued: &Arc<AtomicUsize>,
        evicted: &Arc<AtomicBool>,
    ) {
        if self.done {
            return;
        }
        // Snapshot held state and join the broadcast set under one tree-lock
        // hold: a death marked after the snapshot is broadcast to a set that
        // already includes this client. The one overlap — a pane in the
        // snapshot whose broadcast has not yet gone out — delivers
        // `%pane-exited` twice; that is idempotent (the state is "held with
        // code N"), so it is documented rather than de-duplicated. Lock
        // order is `tree` then `clients`, everywhere the two nest (the
        // pane-stream seed, the replay's fallback, the cadence gauges,
        // `idle_empty`). Taking `tree` under `clients` deadlocks them all.
        let replay = {
            let guard = tree.lock();
            let lines = held_state_replay_lines(&guard);
            clients.lock().push((
                client_id,
                tx.clone(),
                Arc::clone(queued),
                Arc::clone(evicted),
                self.abort.take().expect("abort is registered once"),
                self.live_pane_output,
            ));
            lines
        };
        for line in replay {
            if tx.send(line).is_err() {
                break;
            }
        }
        self.done = true;
        // The connected-client count is a gauge the cadence worker reads on
        // each of its passes, and it sleeps between them.
        crate::mux::background::wake();
    }

    /// Announce the connection once it holds a reported view. The push goes
    /// to every registered client but this one, so the joining client never
    /// hears itself.
    fn announce_if_sized(&mut self, tree: &Arc<Mutex<MuxTree>>, clients: &Clients, client_id: u64) {
        if self.announced || !self.done || !tree.lock().client_views.contains_key(&client_id) {
            return;
        }
        self.announced = true;
        crate::mux::metrics::Metrics::global().client_attached();
        push_to_clients_except(
            clients,
            client_id,
            emit(&TmuxNotification::ClientAttached {
                client: client_id.to_string(),
            }),
        );
    }
}

/// Serve one connected client: a writer thread draining a channel, and this
/// thread reading lines. The socket carries two grammars (Phase 5),
/// classified by [`parse_line`]: a JSON hook report (a line whose first
/// non-whitespace byte is `{`) is answered in place; anything else is a tmux
/// control command. Broadcast registration is deferred until the first
/// CONTROL command, so a hook connection — the
/// send-one-line/read-one-reply/close pattern herdr's integration scripts
/// use — never receives pushed notifications. On disconnect, only this
/// client's broadcast sender is removed — the accept loop and the tree are
/// untouched.
/// Peer attribution captured at accept: what the transport can say about
/// the process on the other end. `pid` arrives from ucred transports
/// (Linux/FreeBSD/Windows); xucred transports (macOS) expose only the
/// effective uid — the kernel holds the pid there (LOCAL_PEEREID returns
/// it on an accepted socket) but interprocess 2.x neither queries it nor
/// exposes the fd a hand-rolled getsockopt would need (card 01a1b228).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PeerAttribution {
    pub pid: Option<i32>,
    pub euid: Option<u32>,
}

/// Read the peer attribution off a freshly accepted stream. `None` when
/// the transport refuses creds — attribution is best-effort and never
/// gates the connection.
pub(super) fn peer_attribution(stream: &LocalStream) -> Option<PeerAttribution> {
    #[cfg(unix)]
    use interprocess::local_socket::traits::StreamCommon as _;
    let creds = stream.peer_creds().ok()?;
    // Windows named-pipe transports expose only the pid, as u32; xucred
    // transports (macOS) carry no pid at all — only the euid. ucred
    // transports (Linux/FreeBSD) carry both as i32/u32.
    #[cfg(windows)]
    return Some(PeerAttribution {
        pid: creds.pid().map(|p| p as i32),
        euid: None,
    });
    #[cfg(not(windows))]
    Some(PeerAttribution {
        pid: creds.pid(),
        euid: creds.euid(),
    })
}

/// The rejected-command log suffix naming who is on the other end: the
/// pid plus the image path where the platform gives a pid, the euid
/// otherwise, nothing when even the creds refused.
pub(super) fn describe_peer(peer: Option<PeerAttribution>, exe: Option<&str>) -> String {
    let Some(peer) = peer else {
        return String::new();
    };
    match peer.pid {
        Some(pid) => match exe {
            Some(exe) => format!(" (pid {pid}, exe {exe})"),
            None => format!(" (pid {pid})"),
        },
        None => match peer.euid {
            Some(euid) => format!(" (uid {euid})"),
            None => String::new(),
        },
    }
}

/// The peer's executable path from its pid. Best-effort: an exited pid or
/// a platform that hides the mapping yields `None`.
pub(super) fn exe_of_pid(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_client(
    stream: LocalStream,
    tree: Arc<Mutex<MuxTree>>,
    clients: Clients,
    persist: Option<PersistTx>,
    shutdown: Option<ShutdownSignal>,
    abort: ConnectionAbort,
    config: Option<Arc<Mutex<EffectiveConfig>>>,
    output_epoch: OutputEpoch,
    layouts_dir: Option<PathBuf>,
    in_flight: Option<Arc<InFlight>>,
) {
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;

    let client_id = CLIENT_SEQ.fetch_add(1, Ordering::Relaxed);
    let peer = peer_attribution(&stream);
    crate::mux::metrics::Metrics::global().client_connected();
    // Bounded per ARC-011: a client that stops draining is evicted by
    // [`push_to_clients`] once its queue fills, rather than buffering every
    // `%output` line forever.
    let (tx, rx) = client_channel();
    // Eviction's signal to this connection's threads (ENH-012): the
    // [`evicted`] flag, and a wake to each thread parked on it, delivered
    // through the registry entry's abort handle. The writer parks on its
    // queue and on the evict signal; the reader (Unix) parks in `poll(2)` on
    // its socket and on a wake pipe, so a connection with nothing to do has
    // no timer at all — it used to wake twice every 200 ms to look at the
    // flag. A wedged writer still learns of the flag at its send timeout.
    // Named pipes (Windows) reject I/O timeouts and have no descriptor to
    // poll, so there the evictor also aborts the blocked calls through
    // `cancel_blocked_io`. Without one of these the writer stays blocked in a
    // full socket buffer and the queued lines are retained forever (measured
    // live).
    let evicted = Arc::new(AtomicBool::new(false));
    // The queued-line counter (ARC-008): the fan-out increments it on every
    // successful push, the writer decrements it as lines drain. The fan-out
    // sums the counters to enforce the aggregate eviction bound; entries
    // removed from the registry stop counting, so a client that leaves with
    // lines still queued cannot leak its share into the sum.
    let queued = Arc::new(AtomicUsize::new(0));
    // The writer's wake. One signal says everything a burst would; the
    // evictor never waits for the writer to take it.
    let (evict_tx, evict_rx) = crossbeam_channel::bounded(1);
    // The reader's wake. A connection that could not get a pipe keeps the
    // recv-timeout poll (a leaked pipe would cost two descriptors).
    #[cfg(unix)]
    let reader_wake = (!crate::mux::fd_reserve::is_tight())
        .then(|| crate::mux::server::wake::WakePipe::new().ok().map(Arc::new))
        .flatten();
    #[cfg(unix)]
    let poll_input = reader_wake
        .clone()
        .and_then(|pipe| socket_raw_fd(&stream).map(|socket| (socket, pipe)));
    #[cfg(unix)]
    let abort = abort.with_wakes(evict_tx, reader_wake);
    #[cfg(windows)]
    let abort = abort.with_evict(evict_tx);
    // The abort handle moves to the registry on first registration — hook
    // connections never register and drop theirs with the frame.
    let registration = Registration {
        done: false,
        announced: false,
        abort: Some(abort),
        live_pane_output: true,
    };

    let replies = Arc::new(ReplyLedger::default());

    let Ok(writer_join) = spawn_writer(
        &stream,
        rx,
        evict_rx,
        Arc::clone(&queued),
        Arc::clone(&evicted),
        (Arc::clone(&clients), client_id),
        Arc::clone(&replies),
    ) else {
        return;
    };

    // A polled reader only reads after `poll(2)` says its socket can be
    // read, so it needs no recv timeout; without a wake pipe the connection
    // keeps the timeout poll.
    #[cfg(unix)]
    if poll_input.is_none() {
        let _ = stream.set_recv_timeout(Some(EVICTION_POLL));
    }
    #[cfg(not(unix))]
    let _ = stream.set_recv_timeout(Some(EVICTION_POLL));
    #[cfg(unix)]
    let client_fd = socket_raw_fd(&stream);
    let mut reader = BufReader::new(stream);
    let mut connection = Connection {
        in_flight,
        #[cfg(unix)]
        client_fd,
        #[cfg(not(unix))]
        client_fd: None,
        client_id,
        tree,
        clients,
        persist,
        shutdown,
        config,
        layouts_dir,
        tx,
        queued: Arc::clone(&queued),
        evicted,
        replies,
        registration,
        command_number: first_command_number(client_id),
        stream: None,
        #[cfg(unix)]
        poll_input,
        #[cfg(not(windows))]
        stream_ended_at: None,
        #[cfg(not(windows))]
        stream_checked_at: std::time::Instant::now(),
        hook_only: false,
        output_epoch,
        peer,
    };
    // A connection with a wake pipe reads its socket itself, through the
    // buffer's handle on it; any other reads through the buffer.
    #[cfg(unix)]
    let flow = if let Some((socket, wake)) = connection.poll_input.take() {
        let mut lines = PolledLines::new();
        connection.serve_polled(reader.get_mut(), &mut lines, socket, &wake)
    } else {
        connection.serve(&mut reader)
    };
    #[cfg(not(unix))]
    let flow = connection.serve(&mut reader);
    connection.drain_writer(writer_join, flow);
    connection.teardown();
}

/// The content of the sentinel item [`Connection::drain_writer`] queues at
/// close: an empty line. The writer's final-item branch ignores the write
/// result, so the sentinel writes no bytes — the client sees only what was
/// queued ahead of it — and just ends the writer.
const CLOSE_SENTINEL: &str = "";

/// How long [`Connection::drain_writer`] waits for the writer to flush the
/// queue before the teardown proceeds without it. A healthy peer drains in
/// microseconds; the bound is for a peer that half-closed and never reads,
/// whose writes never complete (the writer's own send timeout is
/// [`EVICTION_POLL`]).
const CLOSE_JOIN_BOUND: Duration = Duration::from_secs(2);

/// The accepted socket's descriptor, for `poll(2)`.
#[cfg(unix)]
fn socket_raw_fd(stream: &LocalStream) -> Option<std::os::fd::RawFd> {
    use std::os::fd::AsRawFd as _;

    match stream {
        interprocess::local_socket::Stream::UdSocket(inner) => Some(inner.inner().as_raw_fd()),
    }
}

/// Spawn a connection's reader thread — the accept loop's one thread per
/// control connection, on which `serve` reads and dispatches its lines —
/// on [`CLIENT_READER_STACK`].
pub(super) fn spawn_client_reader(
    serve: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .stack_size_opt(CLIENT_READER_STACK)
        .name("par-mux-client".into())
        .spawn(serve)
}

/// [`thread::Builder::stack_size`] for a size the build profile decides.
trait BuilderStackSize {
    /// Set `stack` when the profile sets one; keep the platform default
    /// otherwise.
    fn stack_size_opt(self, stack: Option<usize>) -> Self;
}

impl BuilderStackSize for std::thread::Builder {
    fn stack_size_opt(self, stack: Option<usize>) -> Self {
        match stack {
            Some(bytes) => self.stack_size(bytes),
            None => self,
        }
    }
}

/// Start the connection's writer thread: it drains the client's queue to a
/// clone of the socket until the queue closes, a write fails, eviction is
/// flagged, or it has written a [`final_item`] — after which it raises the
/// eviction flag and aborts the connection's blocked I/O through its
/// registry entry (`owner`), so the reader wakes and the connection tears
/// down without waiting for the client to hang up. Fails only when the
/// socket cannot be cloned. The handle returns so the close path can join
/// the writer ([`Connection::drain_writer`]) before the teardown removes
/// the registry entry the writer's exit paths read.
fn spawn_writer(
    stream: &LocalStream,
    rx: ClientRx,
    evict: crossbeam_channel::Receiver<()>,
    queued: Arc<AtomicUsize>,
    evicted: Arc<AtomicBool>,
    owner: (Clients, u64),
    replies: Arc<ReplyLedger>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;

    let writer = stream.try_clone();
    #[cfg(unix)]
    let writer = writer.or_else(|err| {
        if crate::mux::fd_reserve::release() {
            return stream.try_clone();
        }
        Err(err)
    });
    let mut writer = writer?;
    let _ = writer.set_send_timeout(Some(EVICTION_POLL));
    std::thread::Builder::new()
        .stack_size_opt(CLIENT_WRITER_STACK)
        .name("par-mux-client-writer".into())
        .spawn(move || write_client_queue(&mut writer, rx, evict, queued, evicted, owner, replies))
}

/// A connection's writer loop: it drains the client's queue to `writer`
/// until the queue closes, a write fails, the evict signal arrives, or it
/// has written a [`final_item`] — after which it raises the eviction flag and
/// aborts the connection's blocked I/O through its registry entry
/// (`owner`), so the reader wakes and the connection tears down without
/// waiting for the client to hang up.
/// Write one queued item to the client: the counter arithmetic, the
/// stream marker, the final marker, and the write itself. Returns whether
/// the writer loop keeps going — false where it would have broken (an
/// eviction flag raised under it, a failed write, or the final item
/// written).
fn write_queued_item(
    writer: &mut LocalStream,
    line: String,
    evicted: &AtomicBool,
    queued: &AtomicUsize,
    stream_pane: &mut Option<String>,
    owner: &(Clients, u64),
    replies: &ReplyLedger,
) -> bool {
    if evicted.load(Ordering::Relaxed) {
        return false;
    }
    // Every line that leaves the queue passes here while the entry is
    // live; the counter is the fan-out's queued-byte estimate (broadcast
    // pushes add the line's bytes; replies and replays are uncounted), so
    // a drain subtracts only what may have been counted — clamped at
    // zero. The clamp biases the stall counter low for draining clients,
    // the approximation the stall bound affords: a stalled client never
    // drains, so its counter climbs monotonically toward eviction.
    let drained = line.len();
    let current = queued.load(Ordering::Relaxed);
    if current > 0 {
        if drained >= current {
            queued.store(0, Ordering::Relaxed);
        } else {
            queued.fetch_sub(drained, Ordering::Relaxed);
        }
    }
    let reply_bytes = replies.dequeued(&line);
    let (last, line) = take_final_marker(line);
    let line = match take_stream_marker(line) {
        (Some(pane), rest) => {
            *stream_pane = Some(pane);
            rest
        }
        (None, line) => line,
    };
    let passes = stream_pane
        .as_deref()
        .is_none_or(|pane| pane_stream_passes(&line, pane));
    let wrote = if passes {
        write_line(writer, &line, evicted)
    } else {
        Ok(())
    };
    replies.written(reply_bytes);
    // The cancel waits until the final line is written: it aborts every
    // pending call on the pipe, the writer's own `WriteFile` included.
    // The eviction flag goes up HERE, after the bytes are on the wire —
    // `end_connection_with` left it down while the line was only queued,
    // so the writer's poll boundaries (the eviction check at the top of
    // the loop, write_line's wake-abort on an earlier line) could not
    // abandon the queue and drop the %exit (card 01a1a5c2: the flag going
    // up at queue time lost the notification under load).
    if last {
        evicted.store(true, Ordering::Relaxed);
        cancel_connection_io(&owner.0, owner.1);
        return false;
    }
    wrote.is_ok()
}

pub(super) fn write_client_queue(
    writer: &mut LocalStream,
    rx: ClientRx,
    evict: crossbeam_channel::Receiver<()>,
    queued: Arc<AtomicUsize>,
    evicted: Arc<AtomicBool>,
    owner: (Clients, u64),
    replies: Arc<ReplyLedger>,
) {
    // A reader parked on the backlog must not outlive this loop.
    let _close = CloseLedger(Arc::clone(&replies));
    // The pane a raw stream narrowed this connection to — set by the
    // stream marker in queue order, so everything queued before the
    // stream's reply is delivered unfiltered and everything after it is
    // filtered.
    let mut stream_pane: Option<String> = None;
    loop {
        // Test-only scripted writer delay (card 01a1a5c2's regression):
        // while armed, the writer holds BEFORE dequeuing, so a test can
        // land the %exit teardown item in the queue and observe the
        // eviction flag still down. Released by the test or the deadline
        // in test_writer_delay_wait, so a panicked test cannot wedge the
        // suite's writers for longer than the deadline.
        #[cfg(test)]
        test_writer_delay_wait();
        // The writer parks on its queue and on the evict signal together: it
        // used to look at the eviction flag every 200 ms. An evictor raises
        // the flag and sends the signal, so a parked writer wakes, and one
        // still draining a backlog stops at its next item.
        crossbeam_channel::select! {
        recv(rx) -> next => match next {
            Ok(line) => {
                if !write_queued_item(
                    writer,
                    line,
                    &evicted,
                    &queued,
                    &mut stream_pane,
                    &owner,
                    &replies,
                ) {
                    break;
                }
            }
            // Every sender is gone (crossbeam delivers the lines still
            // buffered before this error).
            Err(crossbeam_channel::RecvError) => break,
        },
        recv(evict) -> signalled => match signalled {
            // Evicted: the flag is up and the evictor signalled — queued
            // lines are dropped on purpose.
            Ok(()) => break,
            // The evict SENDER was dropped without a signal: an
            // unregistered connection's frame ended (a hook reporter never
            // registers, so its abort handle — holding this sender — drops
            // with the frame). This is the connection ending, not an
            // eviction, so the queue must still drain: the latch contract
            // ends the connection once its refusal has been SENT, and a
            // random arm pick here could drop the queued refusal the frame
            // is still owed. Deliver what is queued, then exit.
            Err(crossbeam_channel::RecvError) => {
                while let Ok(line) = rx.try_recv() {
                    if !write_queued_item(
                        writer,
                        line,
                        &evicted,
                        &queued,
                        &mut stream_pane,
                        &owner,
                        &replies,
                    ) {
                        break;
                    }
                }
                break;
            }
        },
        }
    }
}

/// Whether the read loop keeps reading after a line was handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Close,
    FinalQueued,
}

impl Flow {
    /// `Close` when a send to the client's queue failed — the writer is
    /// gone, so nothing more can reach the client.
    fn after_send<E>(sent: Result<(), E>) -> Self {
        if sent.is_err() {
            Flow::Close
        } else {
            Flow::Continue
        }
    }
}

/// The in-band item that narrows a connection to one pane's raw stream:
/// a NUL (never present in an emitted line) plus the pane id, ahead of the
/// stream's reply block in the same queue item.
fn stream_marker(pane: PaneId) -> String {
    format!("\0{pane}\n")
}

/// The reply that ends a hook connection's first non-JSON line.
const HOOK_ONLY_LINE: &str =
    "{\"error\":\"this connection reports agent state and carries JSON lines only\"}\n";

/// Split a queue item into its stream marker's pane id (if it carries
/// one) and the bytes to write.
fn take_stream_marker(item: String) -> (Option<String>, String) {
    match item
        .strip_prefix('\0')
        .and_then(|rest| rest.split_once('\n'))
    {
        Some((pane, rest)) => (Some(pane.to_string()), rest.to_string()),
        None => (None, item),
    }
}

/// The in-band prefix of a connection's last queue item. SOH, like the
/// stream marker's NUL, never starts an emitted line.
const FINAL_MARKER: char = '\u{1}';

/// `line` as the connection's last item: the writer writes it, aborts the
/// connection's blocked I/O, and exits.
pub(super) fn final_item(line: &str) -> String {
    format!("{FINAL_MARKER}{line}")
}

/// Split a queue item into whether it is the connection's last and the
/// item itself (stream marker, if any, still attached).
fn take_final_marker(item: String) -> (bool, String) {
    match item.strip_prefix(FINAL_MARKER) {
        Some(rest) => (true, rest.to_string()),
        None => (false, item),
    }
}

/// Abort `client_id`'s blocked socket I/O through its registry entry's
/// [`ConnectionAbort`] — a no-op on Unix, where the eviction flag's poll
/// wakes the threads, and a `CancelIoEx` on Windows, where nothing else
/// would.
fn cancel_connection_io(clients: &Clients, client_id: u64) {
    if let Some((.., abort, _)) = clients.lock().iter().find(|(id, ..)| *id == client_id) {
        abort.cancel_blocked_io();
    }
}

/// What a raw pane stream delivers: reply blocks (the connection's own
/// commands), the pane's `%output`/`%pane-exited`/`%pane-respawned`, and
/// `%exit`. Every other broadcast is dropped at the writer.
pub(super) fn pane_stream_passes(line: &str, pane: &str) -> bool {
    if line.starts_with("%begin ") || line == "%exit\n" {
        return true;
    }
    let names_pane = |rest: Option<&str>| {
        rest.and_then(|rest| rest.strip_prefix(pane))
            .is_some_and(|tail| tail.starts_with(' ') || tail.starts_with('\n'))
    };
    names_pane(line.strip_prefix("%output "))
        || names_pane(line.strip_prefix("%pane-exited "))
        || names_pane(line.strip_prefix("%pane-respawned "))
}

/// Queue `line` as `client_id`'s last item. Its writer drains what is
/// queued (this line included), then aborts the connection's blocked I/O,
/// so both connection threads exit — on Unix their poll sees the eviction
/// flag the writer raises after the final write; on Windows the abort wakes
/// the reader parked in `ReadFile` — and the socket closes.
///
/// The eviction flag stays DOWN while the final line is only queued (card
/// 01a1a5c2): the writer's poll boundaries check it, and a writer delayed
/// under load that crossed a boundary after the flag was raised abandoned
/// the queue and dropped the `%exit` the queued line carries. Queuing it is
/// the success case; the flag goes up when the writer has written the line
/// ([`spawn_writer`]'s final-item branch). A queue that refused the line (a
/// client stalled at its eviction bound) still flags immediately — there is
/// nothing the writer can deliver anyway, and the entry must tear down.
fn end_connection_with(clients: &Clients, client_id: u64, line: &str) {
    let guard = clients.lock();
    if let Some((_, tx, queued, evicted, ..)) = guard.iter().find(|(id, ..)| *id == client_id) {
        let item = final_item(line);
        if tx.try_send(item.clone()).is_ok() {
            queued.fetch_add(item.len(), Ordering::Relaxed);
        } else {
            evicted.store(true, Ordering::Relaxed);
        }
    }
}

/// A connection narrowed to one pane by `observe-pane`/`control-pane`.
#[derive(Clone, Copy, Debug)]
struct PaneStreamMode {
    /// `control-pane`: later commands still dispatch.
    control: bool,
    /// The streamed pane: once it leaves the tree the connection ends.
    /// Unix only; on Windows the watch thread holds the pane itself.
    #[cfg(not(windows))]
    pane: PaneId,
}

/// How long an ended stream's connection may stay registered before it is
/// evicted: a client too wedged to drain `%exit` keeps the writer parked in
/// its write, so the writer never reaches its own cancel.
const STREAM_END_GRACE: Duration = Duration::from_secs(5);

/// Windows only. Watch a streamed pane until it leaves the tree, then end
/// the connection with `%exit`; returns early once the connection itself is
/// gone. A named pipe's reads and writes never time out, so a connection's
/// own threads cannot wake to run the watch the way they do on Unix
/// (`Connection::watch_stream`) — a silent observer's reader sits in
/// `ReadFile` for as long as the client lives. This thread polls at the
/// eviction cadence instead, and after [`STREAM_END_GRACE`] with the client
/// still registered it flags the connection and aborts its blocked I/O: a
/// client too slow to drain the `%exit` keeps the writer parked in its
/// write, so the writer never reaches its own cancel.
#[cfg(windows)]
fn spawn_pane_stream_watch(
    tree: Arc<Mutex<MuxTree>>,
    clients: Clients,
    client_id: u64,
    pane: PaneId,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("par-mux-stream-watch".into())
        .spawn(move || loop {
            std::thread::sleep(EVICTION_POLL);
            if !clients.lock().iter().any(|(id, ..)| *id == client_id) {
                return;
            }
            if with_tree(&tree, |t| t.pane(pane).is_none()) {
                end_connection_with(&clients, client_id, "%exit\n");
                let deadline = std::time::Instant::now() + STREAM_END_GRACE;
                while clients.lock().iter().any(|(id, ..)| *id == client_id) {
                    if std::time::Instant::now() >= deadline {
                        if let Some((_, _, _, evicted, ..)) =
                            clients.lock().iter().find(|(id, ..)| *id == client_id)
                        {
                            evicted.store(true, Ordering::Relaxed);
                        }
                        cancel_connection_io(&clients, client_id);
                        return;
                    }
                    std::thread::sleep(EVICTION_POLL);
                }
                return;
            }
        })
        .map(drop)
}

/// The seed/replay export's race budget: how many times a raced export
/// re-runs OFF the clients lock before one final export runs UNDER it.
const MAX_SEED_EXPORT_RETRIES: u32 = 3;

/// The observe-pane seed's and the refresh-client replay's export race
/// check, retried off the clients lock. `first` is the export already in
/// hand with `first_baseline` the epoch sampled before it ran; each raced
/// check drops the lock, re-samples, and re-exports OFF the lock — the
/// seed content advances toward the live grid while every pane's fan-out
/// keeps flowing — and returns the value whose check passed, still under
/// the lock, for the caller's enqueue. A check that races
/// `MAX_SEED_EXPORT_RETRIES` times runs `last`, which takes the clients
/// lock and exports UNDER it — no marker can enqueue between it and the reply, the
/// original ordered shape — so a pathologically busy server converges
/// instead of starving the seed. `last` belongs to the caller because the
/// lock order is tree then clients: a caller whose export reads the tree
/// locks it inside `last`, before the clients lock.
fn stabilize_seed_export<'a, T>(
    first: T,
    first_baseline: u64,
    reexport: impl Fn() -> T,
    last: impl FnOnce() -> (T, parking_lot::MutexGuard<'a, Vec<ClientEntry>>),
    epoch: &OutputEpoch,
    clients: &'a Clients,
) -> (T, parking_lot::MutexGuard<'a, Vec<ClientEntry>>) {
    let mut value = first;
    let mut before = first_baseline;
    let mut retries = MAX_SEED_EXPORT_RETRIES;
    loop {
        let guard = clients.lock();
        let raced = epoch.get() != before;
        if !raced {
            return (value, guard);
        }
        drop(guard);
        if retries == 0 {
            // The original ordered shape: export under the lock so no
            // marker can enqueue between it and the reply.
            return last();
        }
        retries -= 1;
        before = epoch.get();
        value = reexport();
    }
}

/// The work a shutdown lets finish: dispatches ahead of the final save
/// (PM-013), and their replies ahead of the process exit.
#[derive(Default)]
pub(super) struct InFlight {
    pub(super) dispatching: AtomicUsize,
    owed: Mutex<usize>,
    paid: parking_lot::Condvar,
}

impl InFlight {
    fn owe_reply(&self) -> OwedReply<'_> {
        *self.owed.lock() += 1;
        OwedReply(self)
    }

    pub(super) fn wait_for_replies(&self, bound: Duration) {
        let deadline = std::time::Instant::now() + bound;
        let mut owed = self.owed.lock();
        while *owed > 0 {
            if self.paid.wait_until(&mut owed, deadline).timed_out() {
                log::warn!("par-mux: exiting with {} replies unwritten", *owed);
                return;
            }
        }
    }
}

struct OwedReply<'a>(&'a InFlight);

impl Drop for OwedReply<'_> {
    fn drop(&mut self) {
        *self.0.owed.lock() -= 1;
        self.0.paid.notify_all();
    }
}

/// The replies queued for one connection and not yet written. Broadcasts have
/// their own byte bound at the fan-out; this one stops the connection's
/// reader, so a client that pipelines commands without reading cannot queue
/// replies without limit.
#[derive(Default)]
pub(super) struct ReplyLedger {
    backlog: Mutex<ReplyBacklog>,
    drained: parking_lot::Condvar,
}

#[derive(Default)]
struct ReplyBacklog {
    /// Each unwritten reply's heap address and length, in queue order. The
    /// address tells the writer's reply items from broadcast lines.
    pending: std::collections::VecDeque<(usize, usize)>,
    bytes: usize,
    /// The writer is gone: nothing more will drain.
    closed: bool,
}

impl ReplyLedger {
    fn queued(&self, item: &str) {
        if item.is_empty() {
            return;
        }
        let mut backlog = self.backlog.lock();
        backlog
            .pending
            .push_back((item.as_ptr() as usize, item.len()));
        backlog.bytes += item.len();
    }

    /// The length to give back once `item` is written; 0 for a broadcast.
    fn dequeued(&self, item: &str) -> usize {
        let mut backlog = self.backlog.lock();
        match backlog.pending.front() {
            Some(&(address, len)) if address == item.as_ptr() as usize && len == item.len() => {
                backlog.pending.pop_front();
                len
            }
            _ => 0,
        }
    }

    fn written(&self, len: usize) {
        if len > 0 {
            self.backlog.lock().bytes -= len;
            self.drained.notify_all();
        }
    }

    /// Park until every queued reply is written, the writer is gone, the
    /// connection is evicted or `bound` passes.
    fn wait_until_written(&self, evicted: &AtomicBool, bound: Duration) {
        let deadline = std::time::Instant::now() + bound;
        let mut backlog = self.backlog.lock();
        while backlog.bytes > 0 && !backlog.closed && !evicted.load(Ordering::Relaxed) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return;
            }
            self.drained.wait_for(&mut backlog, left.min(EVICTION_POLL));
        }
    }

    fn close(&self) {
        self.backlog.lock().closed = true;
        self.drained.notify_all();
    }

    /// Park until the backlog is within budget, the writer is gone or the
    /// connection is evicted. `tick` runs between waits.
    fn wait_for_room(&self, evicted: &AtomicBool, mut tick: impl FnMut()) {
        loop {
            {
                let mut backlog = self.backlog.lock();
                if backlog.bytes <= CLIENT_QUEUE_BYTES
                    || backlog.closed
                    || evicted.load(Ordering::Relaxed)
                {
                    return;
                }
                // Timed: eviction raises its flag without this condvar.
                self.drained.wait_for(&mut backlog, EVICTION_POLL);
            }
            tick();
        }
    }
}

/// Closes a ledger on every writer exit path.
struct CloseLedger(Arc<ReplyLedger>);

impl Drop for CloseLedger {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// One control connection's reader-side state: what every line handler
/// needs to register, number, dispatch, and reply.
struct Connection {
    client_id: u64,
    tree: Arc<Mutex<MuxTree>>,
    clients: Clients,
    persist: Option<PersistTx>,
    shutdown: Option<ShutdownSignal>,
    config: Option<Arc<Mutex<EffectiveConfig>>>,
    /// The daemon's layouts dir (the state dir's `layouts` sibling); `None`
    /// without a persisting server — the store keeps the platform default.
    layouts_dir: Option<PathBuf>,
    tx: ClientTx,
    queued: Arc<AtomicUsize>,
    evicted: Arc<AtomicBool>,
    replies: Arc<ReplyLedger>,
    registration: Registration,
    command_number: u32,
    stream: Option<PaneStreamMode>,
    /// The socket and wake pipe the reader parks on (`poll(2)`) instead of
    /// a recv timeout; `None` keeps the timeout poll.
    #[cfg(unix)]
    poll_input: Option<(std::os::fd::RawFd, Arc<crate::mux::server::wake::WakePipe>)>,
    /// When the streamed pane was found gone and `%exit` was queued: the
    /// grace after this bounds how long a client that never drains it stays
    /// registered. Unix only: Windows runs the watch from a thread
    /// ([`spawn_pane_stream_watch`]) that keeps this state itself.
    #[cfg(not(windows))]
    stream_ended_at: Option<std::time::Instant>,
    /// When the stream watch last looked at the tree, so a reader busy with
    /// commands takes the tree lock for it at most once per
    /// [`EVICTION_POLL`]. Unix only, with the field above.
    #[cfg(not(windows))]
    stream_checked_at: std::time::Instant,
    /// Set once the connection has sent an agent-state hook frame: it
    /// carries JSON lines only from then on, so the rest of a split or
    /// hostile frame is never dispatched as a control command.
    hook_only: bool,
    /// The daemon-wide output epoch — the seed export's race check.
    output_epoch: OutputEpoch,
    /// What the transport said about the peer at accept (card 01a1b228).
    peer: Option<PeerAttribution>,
    /// What the shutdown path waits for (PM-013), raised around the commands
    /// this connection dispatches.
    in_flight: Option<Arc<InFlight>>,
    /// The client socket's raw fd (PM-015): a parked wait-output probes
    /// it for the client's hang-up. `None` on fd-less transports. Unread
    /// on Windows, where the probe has no fd to peek.
    #[cfg_attr(not(unix), allow(dead_code))]
    client_fd: Option<i32>,
}

impl Connection {
    /// The read loop: classify each line read and hand it to its handler
    /// until the connection closes or a handler ends it.
    fn serve<R: BufRead>(&mut self, reader: &mut R) -> Flow {
        loop {
            self.wait_for_reply_room();
            self.watch_stream_if_due();
            // A fresh handle: the wake callback borrows the rest of this
            // connection while the line reader holds the flag.
            let evicted = Arc::clone(&self.evicted);
            let flow = match read_control_line_waking(reader, &evicted, PARTIAL_LINE_STALL, || {
                self.watch_stream()
            }) {
                ControlLine::Line(line) => self.on_line(line),
                ControlLine::Closed => Flow::Close,
                ControlLine::Oversize => self.on_oversize(),
                ControlLine::Undecodable(undecodable_len, first) => {
                    self.on_undecodable(undecodable_len, first)
                }
            };
            if flow != Flow::Continue {
                return flow;
            }
        }
    }

    /// The read loop for a connection with a wake pipe: between lines the
    /// thread parks in `poll(2)` on its socket and on the pipe, with no
    /// timer unless a line is partly received or a raw pane stream's watch
    /// is due. [`Self::serve`] is the path that wakes on the recv timeout.
    #[cfg(unix)]
    fn serve_polled<R: std::io::Read>(
        &mut self,
        socket: &mut R,
        lines: &mut PolledLines,
        socket_fd: std::os::fd::RawFd,
        wake: &WakePipe,
    ) -> Flow {
        loop {
            self.wait_for_reply_room();
            self.watch_stream_if_due();
            let evicted = Arc::clone(&self.evicted);
            // A raw pane stream's watch keeps its cadence; any other
            // connection has no timer at all.
            let tick = self.stream.is_some().then_some(EVICTION_POLL);
            let wake_fd = wake.read_raw_fd();
            let flow = match lines.read_line(
                socket,
                &evicted,
                PARTIAL_LINE_STALL,
                tick,
                |timeout| match wait_readable(
                    [socket_fd, wake_fd],
                    timeout.unwrap_or(Duration::MAX),
                ) {
                    Waited::Readable => Polled::Readable,
                    Waited::Woken => {
                        wake.drain();
                        Polled::Woken
                    }
                    Waited::TimedOut => Polled::TimedOut,
                },
                || self.watch_stream(),
            ) {
                ControlLine::Line(line) => self.on_line(line),
                ControlLine::Closed => Flow::Close,
                ControlLine::Oversize => self.on_oversize(),
                ControlLine::Undecodable(undecodable_len, first) => {
                    self.on_undecodable(undecodable_len, first)
                }
            };
            if flow != Flow::Continue {
                return flow;
            }
        }
    }

    /// Leave the socket unread while the client is behind on its replies.
    fn wait_for_reply_room(&mut self) {
        let replies = Arc::clone(&self.replies);
        let evicted = Arc::clone(&self.evicted);
        replies.wait_for_room(&evicted, || self.watch_stream_if_due());
    }

    /// The raw pane stream's watch, between two lines. A reader busy with
    /// commands is never woken by its recv timeout, so this keeps the
    /// watch's cadence for it too. Windows runs the watch from
    /// [`spawn_pane_stream_watch`] instead: nothing here.
    #[cfg(not(windows))]
    fn watch_stream_if_due(&mut self) {
        if self.stream.is_some() && self.stream_checked_at.elapsed() >= EVICTION_POLL {
            self.stream_checked_at = std::time::Instant::now();
            self.watch_stream();
        }
    }

    /// The raw pane stream's watch: queue `%exit` once the streamed pane has
    /// left the tree, then evict a connection still registered after
    /// [`STREAM_END_GRACE`]. A pane's removal has no per-connection signal to
    /// park on, so this is polled — on this thread's own periodic wakes,
    /// which the eviction poll already produces, so a stream costs no thread
    /// of its own (PM-036: one did, 2 MiB of address space per observer).
    /// Windows has no such wake: a named-pipe read never times out, so
    /// [`spawn_pane_stream_watch`] keeps a thread there.
    #[cfg(not(windows))]
    fn watch_stream(&mut self) {
        let Some(mode) = self.stream else {
            return;
        };
        if self.stream_ended_at.is_none() {
            if with_tree(&self.tree, |t| t.pane(mode.pane).is_some()) {
                return;
            }
            end_connection_with(&self.clients, self.client_id, "%exit\n");
            self.stream_ended_at = Some(std::time::Instant::now());
        } else if self
            .stream_ended_at
            .is_some_and(|since| since.elapsed() >= STREAM_END_GRACE)
        {
            self.evicted.store(true, Ordering::Relaxed);
            cancel_connection_io(&self.clients, self.client_id);
        }
    }

    #[cfg(windows)]
    fn watch_stream_if_due(&mut self) {}

    #[cfg(windows)]
    fn watch_stream(&mut self) {}

    /// Queue one item for this connection's writer. The queue is unbounded,
    /// so the depth bound lives here: a client that pipelines commands
    /// without reading their replies is closed at
    /// [`CLIENT_QUEUE_MAX_ITEMS`] queued items rather than growing the
    /// daemon without limit.
    fn enqueue(&self, item: String) -> Result<(), ()> {
        if self.tx.len() >= CLIENT_QUEUE_MAX_ITEMS {
            return Err(());
        }
        self.replies.queued(&item);
        self.tx.send(item).map_err(|_| ())
    }

    /// Register (once) and take the next command number — the shared
    /// prologue of every numbered reply.
    fn next_command(&mut self) -> u32 {
        self.registration.ensure(
            &self.tree,
            &self.clients,
            self.client_id,
            &self.tx,
            &self.queued,
            &self.evicted,
        );
        self.command_number = self.command_number.wrapping_add(1);
        self.command_number
    }

    /// SEC-104: over-budget accumulation is answered like a malformed
    /// command and the connection is closed, whether the line is complete
    /// or still unterminated.
    fn on_oversize(&mut self) -> Flow {
        // PM-021: a JSON-latched connection reads its refusal as one JSON
        // line — a hook reporter parses its one reply — and the latch
        // contract closes on refused lines.
        if self.hook_only {
            let _ = self.enqueue("{\"error\":\"line exceeds 1 MiB budget\"}\n".to_string());
            return Flow::Close;
        }
        let command_number = self.next_command();
        self.enqueue_final(&emit_block(
            command_number,
            "line exceeds 1 MiB budget, closing connection",
            false,
        ))
    }

    /// A non-UTF-8 line (e.g. send-keys -l carrying Latin-1 bytes) was read
    /// through its newline, so the stream stays line-framed, but its
    /// contents are unusable. Answer it like a parse error — a numbered
    /// %error block — instead of dropping the whole client. A JSON-latched
    /// connection gets the refusal as one JSON line instead (PM-021) and
    /// is closed like any other refused line.
    fn on_undecodable(&mut self, undecodable_len: usize, first_byte: Option<u8>) -> Flow {
        let command_number = self.next_command();
        par_term_emu_core::debug_error!(
            "MUX",
            "non-UTF-8 command line #{} from client {} ({} bytes)",
            command_number,
            self.client_id,
            undecodable_len
        );
        if self.hook_only {
            let _ = self.enqueue("{\"error\":\"line is not valid UTF-8\"}\n".to_string());
            return Flow::Close;
        }
        // PM-021: a first frame that looked like JSON ({ ... }) is a hook
        // reporter too — its refusal reads as one JSON line, and the
        // connection stays open (it has not latched yet).
        if first_byte == Some(b'{') {
            return Flow::after_send(
                self.enqueue("{\"error\":\"line is not valid UTF-8\"}\n".to_string()),
            );
        }
        Flow::after_send(self.enqueue(emit_block(command_number, "line is not valid UTF-8", false)))
    }

    /// One line, two grammars: [`parse_line`] classifies. A hook report is
    /// answered in place (no registration, no command number); a control
    /// command — or a parse error — is a numbered dispatch.
    ///
    /// The grammar latches on the first hook frame: after it, only JSON
    /// lines are read. A report split over several lines, or one whose
    /// text carries a raw newline, otherwise had its later lines parsed as
    /// control commands on a connection that then joined the broadcast. A
    /// frame that is not JSON also ends the connection once its error has
    /// been sent.
    fn on_line(&mut self, mut line: String) -> Flow {
        while line.ends_with('\n') || line.ends_with('\r') {
            line.pop();
        }
        // PM-039: reporters prepend a UTF-8 BOM (U+FEFF) surprisingly
        // often; classified verbatim, the frame became the control error
        // 'unknown command: \u{feff}{...}' and the report was lost. Strip
        // ONE leading BOM before grammar classification.
        if let Some(stripped) = line.strip_prefix('\u{feff}') {
            line = stripped.to_string();
        }
        if !line.trim_start().starts_with('{') {
            if self.hook_only {
                return self.enqueue_final(HOOK_ONLY_LINE);
            }
            return match parse_line(&line) {
                Ok(Line::Hook(report)) => self.on_hook(&report, false),
                Ok(Line::Control(command)) => self.on_control(command, &line),
                Err(err) => self.on_parse_error(&err, &line),
            };
        }
        self.hook_only = true;
        let malformed = serde_json::from_str::<serde_json::Value>(&line).is_err();
        self.on_hook(&line, malformed)
    }

    fn enqueue_final(&self, reply: &str) -> Flow {
        match self.enqueue(final_item(reply)) {
            Ok(()) => Flow::FinalQueued,
            Err(()) => Flow::Close,
        }
    }

    fn on_hook(&mut self, report: &str, malformed: bool) -> Flow {
        // A hook frame is a command like any other: a read-only stream
        // refuses it, as a numbered block so the stream filter delivers
        // the refusal.
        if self.stream.is_some_and(|mode| !mode.control) {
            let command_number = self.next_command();
            let reply = emit_block(
                command_number,
                "observe-pane: this connection is a read-only pane stream",
                false,
            );
            return if malformed {
                self.enqueue_final(&reply)
            } else {
                Flow::after_send(self.enqueue(reply))
            };
        }
        let (reply, broadcast) = crate::mux::hooks::handle_report(report, &self.tree);
        if let Some(notification) = broadcast {
            record_and_broadcast(&self.tree, &self.clients, &notification);
        }
        // A report is not a command, so the cadence worker is not woken for
        // it by dispatch: the claim it wrote is what the liveness sweep and
        // the progress tick read, and the worker sleeps between its passes.
        crate::mux::background::wake();
        // Counted before the send, so the writer's drain subtraction never
        // runs ahead of the count; only a connection that stopped reading
        // accumulates past the budget.
        let reply_bytes = reply.len();
        let queued = self.queued.fetch_add(reply_bytes, Ordering::Relaxed) + reply_bytes;
        let flow = if malformed {
            self.enqueue_final(&reply)
        } else {
            Flow::after_send(self.enqueue(reply))
        };
        if flow == Flow::Close {
            return flow;
        }
        if queued >= HOOK_QUEUE_BYTES {
            log::warn!(
                "par-mux: closing hook connection {}: {queued} reply bytes undelivered \
                 exceeds the {HOOK_QUEUE_BYTES} hook byte budget (not reading)",
                self.client_id
            );
            self.evicted.store(true, Ordering::Relaxed);
            return Flow::Close;
        }
        flow
    }

    fn on_control(&mut self, command: crate::mux::command::MuxCommand, line: &str) -> Flow {
        // Only the standalone prelude can opt out, and only on initial registration.
        if !self.registration.done && line == crate::mux::client::COMMAND_ONLY_PRELUDE {
            self.registration.live_pane_output = false;
        }
        let command_number = self.next_command();
        let client_id = self.client_id;
        if let Some(mode) = self.stream {
            let refusal = if !mode.control {
                Some("observe-pane: this connection is a read-only pane stream")
            } else if matches!(command, crate::mux::command::MuxCommand::PaneStream { .. }) {
                Some("control-pane: this connection is already a pane stream")
            } else {
                None
            };
            if let Some(refusal) = refusal {
                return Flow::after_send(self.enqueue(emit_block(command_number, refusal, false)));
            }
        }
        if let crate::mux::command::MuxCommand::PaneStream { pane, control } = command {
            return self.on_pane_stream(command_number, pane, control);
        }
        // The seed replay form (`refresh-client -t %N` with no `-C`/`-p`)
        // is ordered like the pane-stream seed above (card 01a19947): its
        // reply is enqueued under the clients lock with the output-epoch
        // re-check, so every `%output` enqueued before the reply is
        // reflected in it and the attach client's replay-covered discard
        // loses no raced byte. The size-report forms mutate the tree and
        // broadcast `%layout-change`, so they keep the normal path.
        if let crate::mux::command::MuxCommand::RefreshClient {
            pane: Some(_),
            size: None,
            cell_pixels: None,
            ..
        } = &command
        {
            return self.on_ordered_replay(command_number, command, line);
        }
        par_term_emu_core::debug_log!(
            "MUX",
            "received #{} from client {}: {}",
            command_number,
            client_id,
            summarize_line(line)
        );
        let ctx = Ctx {
            tree: &self.tree,
            clients: &self.clients,
            command_number,
            shutdown: self.shutdown.as_ref(),
            config: self.config.as_deref(),
            client_id: Some(client_id),
            layouts_dir: self.layouts_dir.as_deref(),
            output_epoch: &self.output_epoch,
            in_flight: self.in_flight.as_deref().map(|f| &f.dispatching),
            client_fd: self.client_fd,
        };
        // Owed from before the dispatch: a shutdown that lands between the
        // dispatch and the enqueue must still see it. A command that parks
        // never mutates, so none holds the exit up.
        let in_flight = self.in_flight.clone();
        let _owed = (command.mutates()
            || matches!(command, crate::mux::command::MuxCommand::KillServer))
        .then(|| in_flight.as_deref().map(InFlight::owe_reply));
        let dispatch_started = std::time::Instant::now();
        // Issuer-only lines are replies too: charged and item-bounded, and
        // queued where dispatch emits them, ahead of any newer broadcast.
        let refused = std::cell::Cell::new(false);
        let issue = |line| {
            let queued = self.enqueue(line).is_ok();
            refused.set(refused.get() || !queued);
            queued
        };
        let reply = dispatch_contained(command, &ctx, self.persist.as_ref(), Some(&issue));
        if dispatch_started.elapsed() > Duration::from_millis(100) {
            par_term_emu_core::debug_log!(
                "MUX",
                "client {client_id} dispatch of command #{command_number} took {:?}",
                dispatch_started.elapsed()
            );
        }
        if reply_is_error(&reply) {
            // A rejected command writes nothing to any pane and has no
            // other trace; without this log the rejection is invisible on
            // both sides of the socket.
            par_term_emu_core::debug_error!(
                "MUX",
                "command #{} from client {}{} rejected: {}",
                command_number,
                client_id,
                self.peer_suffix(),
                summarize_line(line)
            );
        }
        if refused.get() || self.enqueue(reply).is_err() {
            return Flow::Close;
        }
        if self
            .shutdown
            .as_ref()
            .is_some_and(ShutdownSignal::is_raised)
        {
            self.replies
                .wait_until_written(&self.evicted, REPLY_FLUSH_BOUND);
        }
        self.registration
            .announce_if_sized(&self.tree, &self.clients, client_id);
        Flow::Continue
    }

    /// `observe-pane`/`control-pane`: reply with the pane's seed and
    /// narrow this connection to the pane. The seed is read and the
    /// marker-plus-reply item queued under the clients lock — the lock
    /// every `%output` push takes — so no push for this connection lands
    /// between the two: output queued ahead of the reply is already in the
    /// seed, output queued behind it is not.
    fn on_pane_stream(
        &mut self,
        command_number: u32,
        target: crate::mux::ids::Target<PaneId>,
        control: bool,
    ) -> Flow {
        let verb = if control {
            "control-pane"
        } else {
            "observe-pane"
        };
        let streamed = {
            let guard = self.tree.lock();
            // A typed id resolves without an existence check.
            let resolved = guard.resolve_pane_target(target).and_then(|id| {
                guard
                    .pane(id)
                    .map(|pane| (id, pane))
                    .ok_or(crate::mux::pane::MuxError::NoSuchPane(id))
            });
            let (pane_id, pane) = match resolved {
                Ok(found) => found,
                Err(err) => {
                    drop(guard);
                    return Flow::after_send(self.enqueue(emit_block(
                        command_number,
                        &format!("{verb}: {err}"),
                        false,
                    )));
                }
            };
            let exited = pane.dead().then(|| {
                pane.exit_code()
                    .map_or_else(|| " exited=?".to_string(), |code| format!(" exited={code}"))
            });
            // The keyboard state goes on the header: the seed body does not
            // carry it, and an escape there would reach observers' terminals.
            // A finished process asked for nothing.
            let dead = pane.dead();
            let seed_item = |seed: &str,
                             cols: usize,
                             rows: usize,
                             generation: u64,
                             (hidden, colors, keyboard, modify_other_keys): &(
                String,
                String,
                u16,
                u8,
            )| {
                let body = format!(
                    "pane {pane_id} {cols}x{rows}{} gen={generation}{hidden} colors={colors} \
                     kbd={keyboard} mok={modify_other_keys}\n{seed}",
                    exited.as_deref().unwrap_or_default()
                );
                format!(
                    "{}{}",
                    stream_marker(pane_id),
                    emit_block(command_number, &body, true)
                )
            };
            // The seed must reach this client BEFORE any %output the seed
            // does not already reflect, and every %output enqueue needs
            // the clients lock — so the ORDERING needs the lock, not the
            // export. Export off the lock, re-sampling the output epoch
            // around each raced attempt via `stabilize_seed_export`
            // (MAX_SEED_EXPORT_RETRIES off-lock re-exports before one
            // lock-held fallback): a pane with deep scrollback no longer
            // pauses every pane's fan-out even when its export races
            // output. The epoch baseline is sampled BEFORE the export: any
            // marker processed while the export runs bumps the epoch, so
            // the re-check under the lock sees it and re-exports. (Sampling
            // after the export only covers the lock-acquisition gap — the
            // seed_export_racing_output_stays_ordered failure on the
            // macos runner: a load-slowed export lost markers that raced
            // it while the check compared two equal post-export loads.)
            let before = self.output_epoch.get();
            // The export-time apply stamp rides the seed (the pane-stream
            // consumer's fence anchor, card 01a205ba); captured in the SAME
            // terminal read as the export so the pair cannot split across a
            // raced chunk.
            let export = || {
                let terminal = pane.terminal();
                let term = terminal.read();
                (
                    term.export_screen_restore_sequence(),
                    term.size(),
                    pane.apply_generation(),
                    broadcast::seed_tail(&term),
                    self.output_epoch.breaks(pane_id),
                    if dead {
                        (String::new(), String::new(), 0, 0)
                    } else {
                        (
                            hidden_keyboard_token(&term),
                            program_colors(&term),
                            term.keyboard_flags(),
                            term.modify_other_keys_mode(),
                        )
                    },
                )
            };
            let (seed, clients) = stabilize_seed_export(
                export(),
                before,
                export,
                // The tree is already held here.
                || {
                    let clients = self.clients.lock();
                    (export(), clients)
                },
                &self.output_epoch,
                &self.clients,
            );
            let (seed, (cols, rows), generation, tail, breaks, keys) = seed;
            self.output_epoch
                .owe(&clients, self.client_id, pane_id, breaks, generation, tail);
            let item = seed_item(&seed, cols, rows, generation, &keys);
            match self.enqueue(item) {
                Ok(()) => pane_id,
                Err(()) => return Flow::Close,
            }
        };
        self.stream = Some(PaneStreamMode {
            control,
            #[cfg(not(windows))]
            pane: streamed,
        });
        // Windows only (see `spawn_pane_stream_watch`); without its watch an
        // ended pane would never close this stream, so a refused thread
        // closes the connection instead.
        #[cfg(windows)]
        if spawn_pane_stream_watch(
            Arc::clone(&self.tree),
            Arc::clone(&self.clients),
            self.client_id,
            streamed,
        )
        .is_err()
        {
            return Flow::Close;
        }
        Flow::Continue
    }

    /// The seed replay (`refresh-client -t %N`, no `-C`/`-p`): the pane's
    /// screen-restore reply is enqueued under the clients lock with the
    /// output-epoch re-check — the observe-pane seed's shape — so every
    /// `%output` enqueued before the reply is reflected in it and every
    /// byte the pane produces during the seed arrives either in the reply
    /// or after it. The attach client discards pre-reply output as
    /// replay-covered (card 01a19947): without this ordering, a byte
    /// racing the capture→enqueue gap is discarded uncovered and lost.
    ///
    /// Lock discipline: tree, then clients, then terminal-read, the same
    /// order as the observe-pane seed. The off-lock attempts release the
    /// tree before the clients lock is taken; the fallback holds both. The reply send never blocks under the lock: the queue is
    /// unbounded, so a client past its depth bound is closed instead.
    fn on_ordered_replay(
        &mut self,
        command_number: u32,
        command: crate::mux::command::MuxCommand,
        line: &str,
    ) -> Flow {
        par_term_emu_core::debug_log!(
            "MUX",
            "received #{} from client {}: {}",
            command_number,
            self.client_id,
            summarize_line(line)
        );
        // Destructured before the dispatch moves the command: the raced
        // re-export needs the pane target and the `-G` flag.
        let (pane_target, history, graphics) = match &command {
            crate::mux::command::MuxCommand::RefreshClient {
                pane,
                history,
                graphics,
                ..
            } => (pane.clone(), *history, *graphics),
            _ => (None, None, false),
        };

        let ctx = Ctx {
            tree: &self.tree,
            clients: &self.clients,
            command_number,
            shutdown: self.shutdown.as_ref(),
            config: self.config.as_deref(),
            client_id: Some(self.client_id),
            layouts_dir: self.layouts_dir.as_deref(),
            output_epoch: &self.output_epoch,
            in_flight: self.in_flight.as_deref().map(|f| &f.dispatching),
            client_fd: self.client_fd,
        };
        // A streamer from before the filter asks a mirror's new pane for its
        // replay before `pane-info -M` names it: the filter moves here, ahead
        // of the export, so the output in between is not dropped.
        if let crate::mux::command::MuxCommand::RefreshClient {
            pane: Some(target),
            size: None,
            graphics: true,
            ..
        } = &command
        {
            crate::mux::tree::with_tree(&self.tree, |tree| {
                if let Ok(id) = tree.resolve_pane_target(target.clone()) {
                    self.output_epoch.move_mirror(self.client_id, id);
                }
            });
        }
        // The epoch baseline is sampled BEFORE the export (the observe-pane
        // seed's lesson: sampling after only covers the lock-acquisition
        // gap — a load-slowed export loses markers that raced it while the
        // check compared two equal post-export loads).
        let before = self.output_epoch.get();
        // A seed replay has no issuer-only lines: the reply is all it queues.
        let reply = dispatch_contained(command, &ctx, self.persist.as_ref(), None);
        // Resolve the re-export handle before any clients lock is taken. A pane that resolved
        // for the dispatch but vanished since keeps the first reply — an
        // error block, whose ordering is irrelevant.
        let terminal = pane_target.and_then(|target| {
            let id = self.tree.lock().resolve_pane_target(target).ok();
            id.and_then(|id| self.tree.lock().pane(id).map(|pane| (id, pane.terminal())))
        });
        // The raced re-export runs through `stabilize_seed_export`: the
        // dispatched capture is the first export (baseline `before`), and a
        // raced check re-exports OFF the clients lock until a stable window
        // (the lock-held export remains the bounded fallback), so a pane
        // with deep scrollback never pauses every client's fan-out during a
        // refresh replay. A pane that resolved for the dispatch but vanished
        // since keeps the first reply — an error block, whose ordering is
        // irrelevant.
        let (reply, _clients) = match terminal {
            Some((id, terminal)) if !reply_is_error(&reply) => {
                let tree = Arc::clone(&self.tree);
                // The stamp reads the pane's apply counter fresh on every
                // attempt, under the same guard nesting the dispatch path
                // uses (tree, then terminal read) so the value cannot trail
                // the exported grid. The caller holds the tree lock: the
                // fallback takes it before the clients lock.
                let epoch = Arc::clone(&self.output_epoch);
                let read = |tree: &MuxTree,
                            export: &dyn Fn(
                    &par_term_emu_core::terminal::Terminal,
                    u64,
                ) -> String| {
                    let pane = tree.pane(id);
                    let terminal = pane.map_or_else(|| Arc::clone(&terminal), |p| p.terminal());
                    let term = terminal.read();
                    let stamp = pane.map_or(0, |p| p.apply_generation());
                    (
                        export(&term, stamp),
                        broadcast::seed_tail(&term),
                        stamp,
                        epoch.breaks(id),
                    )
                };
                // Same rule as the dispatch's export: the stamp is read
                // alongside the body, and rides the flags, not the body.
                let export_from = |tree: &MuxTree| {
                    read(tree, &|term, stamp| {
                        crate::mux::emit_block_flags(
                            command_number,
                            &replay_reply_body_with_history(term, history, graphics),
                            true,
                            &replay_reply_flags(term, stamp),
                        )
                    })
                };
                let export = || with_tree(&tree, export_from);
                // The tail belongs to the dispatched capture only if nothing
                // was applied since.
                let (_, tail, stamp, breaks) =
                    with_tree(&tree, |tree| read(tree, &|_, _| String::new()));
                let token = format!("gen={stamp}");
                let unchanged = reply
                    .lines()
                    .last()
                    .is_some_and(|end| end.split_whitespace().any(|field| field == token));
                let first = if unchanged {
                    (reply, tail, stamp, breaks)
                } else {
                    export()
                };
                let ((reply, tail, stamp, breaks), clients) = stabilize_seed_export(
                    first,
                    before,
                    export,
                    || {
                        with_tree(&tree, |tree| {
                            let clients = self.clients.lock();
                            (export_from(tree), clients)
                        })
                    },
                    &self.output_epoch,
                    &self.clients,
                );
                self.output_epoch
                    .owe(&clients, self.client_id, id, breaks, stamp, tail);
                (reply, clients)
            }
            _ => (reply, self.clients.lock()),
        };
        Flow::after_send(self.enqueue(reply))
    }

    /// The rejection-log suffix naming the peer (" (pid 123, exe …)" /
    /// " (uid …)") — creds captured at accept, the exe resolved from the
    /// pid at log time so a reconnect storm is attributable in one line
    /// (card 01a1b228).
    fn peer_suffix(&self) -> String {
        let exe = self.peer.and_then(|p| p.pid).and_then(exe_of_pid);
        describe_peer(self.peer, exe.as_deref())
    }

    fn on_parse_error(&mut self, err: &str, line: &str) -> Flow {
        let command_number = self.next_command();
        par_term_emu_core::debug_error!(
            "MUX",
            "unparseable command #{} from client {}{}: {} ({})",
            command_number,
            self.client_id,
            self.peer_suffix(),
            summarize_line(line),
            err
        );
        Flow::after_send(self.enqueue(emit_block(command_number, err, false)))
    }

    /// Keep the abort sender alive until the writer consumes the final item.
    /// Dropping it first can wake the writer's evict arm ahead of queued replies.
    fn drain_writer(&self, writer: std::thread::JoinHandle<()>, flow: Flow) {
        if flow != Flow::FinalQueued && !self.evicted.load(Ordering::Relaxed) {
            let _ = self.tx.send(final_item(CLOSE_SENTINEL));
        }
        if !join_bounded(writer, CLOSE_JOIN_BOUND) {
            self.evicted.store(true, Ordering::Relaxed);
            if let Some(abort) = &self.registration.abort {
                abort.cancel_blocked_io();
            } else {
                cancel_connection_io(&self.clients, self.client_id);
            }
        }
    }

    /// Every registered connection ends here — a clean disconnect, a socket
    /// EOF, and an eviction (its flag ends the read loop) alike. Hook-only
    /// connections never registered and have nothing to undo.
    fn teardown(self) {
        if !self.registration.done {
            return;
        }
        let client_id = self.client_id;
        self.clients.lock().retain(|(id, ..)| *id != client_id);
        self.output_epoch.forget_client(client_id);
        // A client leaving is what can leave only dead panes with nobody
        // connected: the exit-when-empty shape. It also changes the
        // connected-client gauge. The cadence worker sleeps between its
        // passes (IMP-004), so it is woken for both.
        crate::mux::background::wake();
        // The disconnect drops the connection's sizing contribution; the
        // windows it constrained may grow to the remaining viewers'
        // minimum, and the grown windows broadcast `%layout-change` to the
        // clients that are still attached. The displayed view is read
        // first, for the `%client-left` line that follows the layout
        // changes (dispatch's layout-then-lifecycle order).
        let (resized, displayed) = {
            let mut guard = self.tree.lock();
            let displayed = guard.client_views.get(&client_id).and_then(|view| {
                let session = guard.session_of_window(view.window)?;
                Some((session.to_string(), view.window.to_string()))
            });
            (guard.clear_client_view(client_id), displayed)
        };
        // Windows that grew re-fit their panes under the lock above.
        crate::mux::tree::deliver_pending_observer_events(&self.tree);
        for window_id in resized {
            broadcast_layout_change(&self.tree, &self.clients, window_id);
        }
        // Only an announced client is missed: a connection that never
        // reported a size was never introduced to its peers.
        if self.registration.announced {
            let (session_id, window_id) = displayed.unzip();
            record_and_broadcast(
                &self.tree,
                &self.clients,
                &TmuxNotification::ClientLeft {
                    client: client_id.to_string(),
                    session_id,
                    window_id,
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/split_seed_tests.rs"]
mod split_seed_tests;

#[cfg(test)]
mod pane_stream_tests {
    use super::{
        final_item, pane_stream_passes, stream_marker, take_final_marker, take_stream_marker,
    };
    use crate::mux::ids::PaneId;

    #[test]
    fn the_filter_passes_replies_exit_and_only_the_streamed_panes_lines() {
        for line in [
            "%begin 1 2 1\n",
            "%exit\n",
            "%output %3 abc\n",
            "%pane-exited %3 0\n",
            "%pane-exited %3\n",
            "%pane-respawned %3\n",
        ] {
            assert!(pane_stream_passes(line, "%3"), "{line:?} passes");
        }
        for line in [
            "%output %30 abc\n",
            "%output %4 abc\n",
            "%layout-change @1 x x \n",
            "%sessions-changed\n",
            "%agent-state-changed %3 claude idle\n",
            "%pane-exited %31 0\n",
        ] {
            assert!(!pane_stream_passes(line, "%3"), "{line:?} is dropped");
        }
    }

    #[test]
    fn the_marker_splits_off_ahead_of_the_reply_it_rides_with() {
        let item = format!("{}%begin 1 1 1\n%end 1 1 1\n", stream_marker(PaneId(7)));
        let (pane, rest) = take_stream_marker(item);
        assert_eq!(pane.as_deref(), Some("%7"));
        assert_eq!(rest, "%begin 1 1 1\n%end 1 1 1\n");
        let (none, plain) = take_stream_marker("%output %7 x\n".to_string());
        assert_eq!(none, None);
        assert_eq!(plain, "%output %7 x\n");
    }

    #[test]
    fn the_final_marker_flags_only_the_last_item_and_leaves_its_bytes_intact() {
        let (last, line) = take_final_marker(final_item("%exit\n"));
        assert!(last);
        assert_eq!(line, "%exit\n");
        assert!(
            pane_stream_passes(&line, "%3"),
            "the final %exit passes the filter"
        );
        let (last, line) = take_final_marker("%output %3 x\n".to_string());
        assert!(!last);
        assert_eq!(line, "%output %3 x\n");
        let marked = format!("{}%begin 1 1 1\n", stream_marker(PaneId(3)));
        let (last, line) = take_final_marker(marked.clone());
        assert!(!last, "a stream-marked reply is not a final item");
        assert_eq!(line, marked);
    }
}

#[cfg(test)]
mod peer_attribution_tests {
    #[cfg(target_os = "linux")]
    use super::exe_of_pid;
    #[cfg(unix)]
    use super::peer_attribution;
    use super::{describe_peer, PeerAttribution};

    #[test]
    fn the_suffix_names_each_attribution_shape() {
        let full = PeerAttribution {
            pid: Some(1234),
            euid: Some(501),
        };
        assert_eq!(
            describe_peer(Some(full), Some("/usr/bin/foo")),
            " (pid 1234, exe /usr/bin/foo)"
        );
        assert_eq!(describe_peer(Some(full), None), " (pid 1234)");
        let uid_only = PeerAttribution {
            pid: None,
            euid: Some(501),
        };
        assert_eq!(describe_peer(Some(uid_only), None), " (uid 501)");
        let bare = PeerAttribution {
            pid: None,
            euid: None,
        };
        assert_eq!(describe_peer(Some(bare), None), "");
        assert_eq!(describe_peer(None, None), "");
    }

    /// The capture path works against a real socket: the creds the
    /// transport reports name this process — pid on ucred platforms
    /// (Linux), euid on every unix platform. The positive control for the
    /// rejection log's attribution suffix.
    #[cfg(unix)]
    #[test]
    fn a_fresh_connection_reports_this_process_creds() {
        use crate::mux::ipc::{accept_connection, bind_local_listener, connect_local_stream};
        let dir = tempfile::Builder::new()
            .prefix("par-mux-peer-creds-")
            .tempdir()
            .expect("tempdir");
        let path = dir.path().join("creds.sock");
        let listener = bind_local_listener(&path).expect("bind");
        let client = connect_local_stream(&path).expect("connect");
        let (server, _abort) = accept_connection(&listener).expect("accept");
        let creds = peer_attribution(&server).expect("creds readable");
        #[cfg(target_os = "linux")]
        assert_eq!(
            creds.pid,
            Some(std::process::id() as i32),
            "ucred pid names the client process"
        );
        #[cfg(not(target_os = "linux"))]
        let _ = creds.pid; // xucred transports (macOS) carry no pid
                           // SAFETY: geteuid takes no arguments and cannot fail.
        let euid = unsafe { libc::geteuid() };
        assert_eq!(creds.euid, Some(euid), "the euid rides the creds");
        drop(client);
    }

    /// The exe lookup resolves a live pid's image path (Linux).
    #[cfg(target_os = "linux")]
    #[test]
    fn exe_of_pid_resolves_this_process_image() {
        let exe = exe_of_pid(std::process::id() as i32).expect("live pid resolves");
        assert!(exe.contains("par_mux") || exe.contains("deps"), "got {exe}");
    }
}

#[cfg(test)]
mod flow_tests {
    use super::Flow;

    #[test]
    fn a_failed_send_closes_and_a_landed_one_continues() {
        assert_eq!(Flow::after_send::<()>(Ok(())), Flow::Continue);
        assert_eq!(Flow::after_send(Err(())), Flow::Close);
    }
}

/// Test-only scripted writer delay (card 01a1a5c2): while armed, every
/// client writer holds BEFORE dequeuing its next queue item, so a test can
/// land the `%exit` teardown item in a client's queue and assert the
/// connection's eviction flag is still down — the fixed ordering
/// `end_connection_with` now enforces. Global while armed; the regression
/// test releases it through a drop guard so even a panic cannot leave the
/// whole suite's writers parked past the 10 s deadline.
#[cfg(test)]
static TEST_WRITER_DELAY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Held by each test that arms the delay: one release would free another's.
#[cfg(test)]
pub(super) static TEST_WRITER_DELAY_SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[cfg(test)]
fn test_writer_delay_wait() {
    use std::time::{Duration, Instant};
    if TEST_WRITER_DELAY.load(Ordering::Relaxed) {
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        while TEST_WRITER_DELAY.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Arm the test-only writer delay. See [`TEST_WRITER_DELAY`].
#[cfg(test)]
pub(super) fn test_writer_delay_arm() {
    TEST_WRITER_DELAY.store(true, Ordering::Relaxed);
}

/// Release the test-only writer delay. See [`TEST_WRITER_DELAY`].
#[cfg(test)]
pub(super) fn test_writer_delay_release() {
    TEST_WRITER_DELAY.store(false, Ordering::Relaxed);
}

#[cfg(test)]
mod output_subscription_tests {
    use super::*;

    #[test]
    fn command_only_registration_skips_live_output_and_still_gets_lifecycle_pushes() {
        let clients: Clients = Arc::default();
        let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
            crate::mux::dispatch::tests::DeadPaneFactory,
        ))));
        let epoch: OutputEpoch = Arc::default();
        let connect = |client_id: u64| {
            let (tx, rx) = client_channel();
            let connection = Connection {
                client_id,
                tree: Arc::clone(&tree),
                clients: Arc::clone(&clients),
                persist: None,
                shutdown: None,
                config: None,
                layouts_dir: None,
                tx,
                queued: Arc::default(),
                evicted: Arc::default(),
                replies: Arc::default(),
                registration: Registration {
                    done: false,
                    announced: false,
                    abort: Some(ConnectionAbort::none()),
                    live_pane_output: true,
                },
                command_number: 0,
                stream: None,
                #[cfg(unix)]
                poll_input: None,
                #[cfg(not(windows))]
                stream_ended_at: None,
                #[cfg(not(windows))]
                stream_checked_at: std::time::Instant::now(),
                hook_only: false,
                output_epoch: Arc::clone(&epoch),
                peer: None,

                in_flight: None,

                client_fd: None,
            };
            (connection, rx)
        };
        let (mut command, command_rx) = connect(1);
        let (mut subscriber, subscriber_rx) = connect(2);
        command.on_line("refresh-client --no-pane-output".into());
        assert!(!reply_is_error(&command_rx.try_recv().unwrap()));
        subscriber.on_line("version".into());
        subscriber_rx.try_recv().unwrap();
        subscriber.on_line("refresh-client --no-pane-output".into());
        subscriber_rx.try_recv().unwrap();

        let output = pane_output_sink(&clients, PaneId(3), &epoch);
        output(b"a", 1, 2, &[(0, 0)]);
        output(b"b", 1, 3, &[]);
        let pair = subscriber_rx.try_recv().unwrap();
        assert!(pair.starts_with("%output %3 "));
        assert!(pair.contains("\n%pane-damage %3 "));
        let raw = subscriber_rx.try_recv().unwrap();
        assert!(raw.starts_with("%output %3 "));
        assert!(!raw.contains("%pane-damage"));
        assert!(command_rx.is_empty());
        assert_eq!(command.queued.load(Ordering::Relaxed), 0);
        assert!(!command.evicted.load(Ordering::Relaxed));

        push_to_clients(&clients, "%pane-exited %3 0\n".into());
        assert_eq!(command_rx.try_recv().unwrap(), "%pane-exited %3 0\n");
        assert_eq!(subscriber_rx.try_recv().unwrap(), "%pane-exited %3 0\n");
        command.on_line("version".into());
        assert!(!reply_is_error(&command_rx.try_recv().unwrap()));
    }
}

/// The replay's lock-held fallback runs against the other tree-then-clients
/// path. It takes the two locks in one order or the daemon stops for good.
#[cfg(test)]
mod replay_lock_order_tests {
    use super::*;

    const ROUNDS: usize = 2_000;

    #[test]
    fn a_raced_replay_and_a_registration_do_not_deadlock() {
        let mut tree = MuxTree::new(Box::new(crate::mux::dispatch::tests::DeadPaneFactory));
        tree.new_session("s", 80, 24).expect("session");
        let tree = Arc::new(Mutex::new(tree));
        let clients: Clients = Arc::default();
        let epoch: OutputEpoch = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = crossbeam_channel::unbounded::<&str>();

        // Output on every check, so every replay reaches the fallback.
        let flood = {
            let epoch = Arc::clone(&epoch);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    epoch.note_output();
                }
            })
        };

        let (tx, rx) = client_channel();
        let mut replaying = Connection {
            client_id: 1,
            tree: Arc::clone(&tree),
            clients: Arc::clone(&clients),
            persist: None,
            shutdown: None,
            config: None,
            layouts_dir: None,
            tx,
            queued: Arc::default(),
            evicted: Arc::default(),
            replies: Arc::default(),
            registration: Registration {
                done: true,
                announced: true,
                abort: None,
                live_pane_output: false,
            },
            command_number: 0,
            stream: None,
            #[cfg(unix)]
            poll_input: None,
            #[cfg(not(windows))]
            stream_ended_at: None,
            #[cfg(not(windows))]
            stream_checked_at: std::time::Instant::now(),
            hook_only: false,
            output_epoch: Arc::clone(&epoch),
            peer: None,
            in_flight: None,
            client_fd: None,
        };
        let replay_done = done_tx.clone();
        let replaying_over = Arc::clone(&stop);
        let joining_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            for _ in 0..ROUNDS {
                replaying.on_line("refresh-client -t %0".into());
                let reply = rx.try_recv().expect("replay reply");
                assert!(!reply_is_error(&reply), "{reply}");
            }
            replaying_over.store(true, Ordering::Relaxed);
            let _ = replay_done.send("replay");
        });

        let (joining_tree, joining_clients) = (Arc::clone(&tree), Arc::clone(&clients));
        std::thread::spawn(move || {
            let (tx, _rx) = client_channel();
            while !joining_stop.load(Ordering::Relaxed) {
                let mut registration = Registration {
                    done: false,
                    announced: false,
                    abort: Some(ConnectionAbort::none()),
                    live_pane_output: false,
                };
                registration.ensure(
                    &joining_tree,
                    &joining_clients,
                    2,
                    &tx,
                    &Arc::default(),
                    &Arc::default(),
                );
                joining_clients.lock().clear();
            }
            let _ = done_tx.send("registration");
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        for _ in 0..2 {
            done_rx
                .recv_deadline(deadline)
                .expect("both threads finish; a timeout here is a tree/clients deadlock");
        }
        flood.join().expect("flood thread");
    }
}

/// Every reply line a connection's reader queues is charged to its ledger
/// and held to the item bound, so a client that never reads stops being read.
#[cfg(test)]
mod reply_charge_tests {
    use super::*;

    fn connection() -> (Connection, ClientRx) {
        let mut tree = MuxTree::new(Box::new(crate::mux::dispatch::tests::DeadPaneFactory));
        tree.new_session("s", 80, 24).expect("session");
        let (tx, rx) = client_channel();
        let connection = Connection {
            client_id: 7,
            tree: Arc::new(Mutex::new(tree)),
            clients: Arc::default(),
            persist: None,
            shutdown: None,
            config: None,
            layouts_dir: None,
            tx,
            queued: Arc::default(),
            evicted: Arc::default(),
            replies: Arc::default(),
            registration: Registration {
                done: false,
                announced: false,
                abort: Some(ConnectionAbort::none()),
                live_pane_output: false,
            },
            command_number: 0,
            stream: None,
            #[cfg(unix)]
            poll_input: None,
            #[cfg(not(windows))]
            stream_ended_at: None,
            #[cfg(not(windows))]
            stream_checked_at: std::time::Instant::now(),
            hook_only: false,
            output_epoch: Arc::default(),
            peer: None,
            in_flight: None,
            client_fd: None,
        };
        (connection, rx)
    }

    #[test]
    fn every_queued_reply_line_is_charged_to_the_ledger() {
        let cases: [(&str, &[u8]); 4] = [
            ("undecodable line", b"\xff\n\xff\n"),
            ("undecodable JSON line", b"{\xff\n{\xff\n"),
            (
                "hook on a read-only stream",
                b"observe-pane -t %0\n{}\n{}\n",
            ),
            ("replay verb", b"window-add-replay -t $0\n"),
        ];
        for (name, input) in cases {
            let (mut connection, rx) = connection();
            // Registration replays the held panes once; drain that first.
            connection.serve(&mut std::io::Cursor::new(b"version\n".to_vec()));
            while let Ok(item) = rx.try_recv() {
                connection.replies.dequeued(&item);
            }
            connection.serve(&mut std::io::Cursor::new(input.to_vec()));
            let charged = connection.replies.backlog.lock().pending.len();
            assert!(rx.len() >= 2, "{name}: {} items", rx.len());
            assert_eq!(charged, rx.len(), "{name}: items charged / items queued");
        }
    }

    /// An issuer-only line is queued where dispatch emits it, ahead of the
    /// save: queued later, it would land behind a newer broadcast. The
    /// rendezvous channel holds the command inside its persist step.
    #[test]
    fn an_issuer_only_line_is_queued_before_the_command_saves() {
        let (mut connection, rx) = connection();
        let (persist_tx, persist_rx) = crossbeam_channel::bounded(0);
        connection.persist = Some(persist_tx);
        let command = std::thread::spawn(move || {
            connection.on_line("new-session -s t".into());
        });
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let item = rx
                .recv_deadline(deadline)
                .expect("%session-changed is queued while the save is pending");
            if item.starts_with("%session-changed") {
                break;
            }
        }
        persist_rx
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("the save was still pending");
        command.join().expect("command thread");
    }

    #[test]
    fn undecodable_lines_from_a_client_that_does_not_read_are_bounded() {
        let (mut connection, rx) = connection();
        let lines = CLIENT_QUEUE_MAX_ITEMS + 1000;
        let input = b"\xff\n".repeat(lines);
        let replies = Arc::clone(&connection.replies);
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let reader = std::thread::spawn(move || {
            connection.serve(&mut std::io::Cursor::new(input));
            let _ = done_tx.send(());
        });
        // The reader either closes at the item bound or parks on the bytes.
        let deadline = Instant::now() + Duration::from_secs(60);
        while done_rx.try_recv().is_err() && replies.backlog.lock().bytes <= CLIENT_QUEUE_BYTES {
            assert!(
                Instant::now() < deadline,
                "the reader neither closed nor parked"
            );
            std::thread::yield_now();
        }
        assert!(
            rx.len() <= CLIENT_QUEUE_MAX_ITEMS,
            "{} replies queued for a client that reads none",
            rx.len()
        );
        replies.close();
        reader.join().expect("reader thread");
    }
}

/// The seed/replay export race check's retry contract, pinned against the
/// scripted epoch: a stable epoch keeps the first export without calling
/// the re-export at all; a race that lands during the first export
/// converges with one off-lock re-export; a race that never settles takes
/// the lock-held fallback after exactly `MAX_SEED_EXPORT_RETRIES`
/// off-lock attempts (four re-export calls total), and terminates.
#[cfg(test)]
mod seed_export_tests {
    use super::*;

    #[test]
    fn a_stable_epoch_keeps_the_first_export_without_reexporting() {
        let epoch: OutputEpoch = Arc::default();
        let clients: Clients = Arc::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let (value, _guard) = stabilize_seed_export(
            "v0".to_string(),
            epoch.get(),
            move || {
                counter.fetch_add(1, Ordering::Relaxed);
                "v1".to_string()
            },
            || unreachable!("no fallback without a sustained race"),
            &epoch,
            &clients,
        );
        assert_eq!(value, "v0");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_single_race_converges_with_one_off_lock_reexport() {
        let epoch: OutputEpoch = Arc::default();
        let clients: Clients = Arc::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let before = epoch.get();
        // The racing output lands during the caller's first export.
        let first = {
            epoch.note_output();
            "v0".to_string()
        };
        let (value, _guard) = stabilize_seed_export(
            first,
            before,
            move || {
                counter.fetch_add(1, Ordering::Relaxed);
                "v1".to_string()
            },
            || unreachable!("no fallback without a sustained race"),
            &epoch,
            &clients,
        );
        assert_eq!(value, "v1");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_sustained_race_takes_the_lock_held_fallback_after_the_retry_budget() {
        let epoch: OutputEpoch = Arc::default();
        let clients: Clients = Arc::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let racing = Arc::clone(&epoch);
        let before = epoch.get();
        let first = {
            epoch.note_output();
            "v0".to_string()
        };
        let export = move || {
            let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
            // Every re-export races fresh output, the sustained-flood shape.
            racing.note_output();
            format!("v{n}")
        };
        let (value, _guard) = stabilize_seed_export(
            first,
            before,
            &export,
            || {
                let guard = clients.lock();
                (export(), guard)
            },
            &epoch,
            &clients,
        );
        assert_eq!(
            calls.load(Ordering::Relaxed),
            (MAX_SEED_EXPORT_RETRIES + 1) as usize,
            "three off-lock retries then the lock-held fallback"
        );
        assert_eq!(value, format!("v{}", MAX_SEED_EXPORT_RETRIES + 1));
    }
}

/// The writer must drain a connection's queue when the connection ends by
/// sender-drop rather than an eviction signal: a hook reporter never
/// registers, so its abort handle — holding the evict channel's sender —
/// drops with the frame, and a writer that picked the ready evict arm over
/// the ready queue arm dropped the queued refusal the client was still
/// owed (the split-frame suite test flaked on exactly this). The loop
/// compounds one dice roll per iteration: any dropped refusal fails the
/// test, so a regressed writer cannot pass 25 rounds by luck.
#[cfg(all(test, unix))]
mod writer_queue_tests {
    use super::*;

    #[test]
    fn the_writer_drains_a_refusal_whose_evict_sender_dropped() {
        use crate::mux::ipc::{accept_connection, bind_local_listener, connect_local_stream};
        use interprocess::local_socket::traits::Stream as _;
        const ROUNDS: usize = 25;
        for round in 0..ROUNDS {
            let dir = tempfile::Builder::new()
                .prefix("par-mux-writer-drain-")
                .tempdir()
                .expect("tempdir");
            let path = dir.path().join("w.sock");
            let listener = bind_local_listener(&path).expect("bind");
            let client = connect_local_stream(&path).expect("connect");
            let (mut server, _abort) = accept_connection(&listener).expect("accept");
            drop(listener);

            let refusal = "{\"error\":\"invalid JSON: EOF while parsing\"}\n".to_string();
            let (tx, rx) = crossbeam_channel::unbounded::<String>();
            tx.send(refusal.clone()).expect("queue the refusal");
            // The hook-connection-end shape: the queue's sender and the
            // evict sender both drop before the writer starts, so its
            // first select sees both arms ready.
            drop(tx);
            let (evict_tx, evict_rx) = crossbeam_channel::bounded::<()>(1);
            drop(evict_tx);
            let evicted = Arc::new(AtomicBool::new(false));

            // The read timeout installs BEFORE the writer spawns: the
            // writer can flush and tear the socket down mid-round under
            // load, and a setsockopt on a hung-up peer returns EINVAL.
            client
                .set_recv_timeout(Some(crate::mux::test_wait::CEILING))
                .expect("timeout installs");
            let evicted_for_writer = Arc::clone(&evicted);
            let writer = std::thread::spawn(move || {
                write_client_queue(
                    &mut server,
                    rx,
                    evict_rx,
                    Arc::new(AtomicUsize::new(0)),
                    evicted_for_writer,
                    (Arc::default(), 1),
                    Arc::default(),
                );
            });

            let mut got = String::new();
            {
                use std::io::Read as _;
                (&client)
                    .read_to_string(&mut got)
                    .expect("read to the writer's end");
            }
            assert_eq!(
                got, refusal,
                "round {round}: the queued refusal must reach the client before the socket closes"
            );
            writer.join().expect("the writer exits");
            assert!(
                !evicted.load(Ordering::Relaxed),
                "round {round}: a drain is not an eviction — the flag stays down"
            );
        }
    }

    /// A client that pipelines large replies and reads none stops being read
    /// at the reply budget, and is served again as its queue drains.
    #[test]
    fn replies_to_a_client_that_does_not_read_stop_at_the_byte_budget() {
        const REQUESTS: usize = 40;
        const PAYLOAD: usize = 1024 * 1024;
        let mut tree = MuxTree::new(Box::new(crate::mux::dispatch::tests::DeadPaneFactory));
        tree.set_buffer("default", "x".repeat(PAYLOAD));
        let (tx, rx) = client_channel();
        let replies = Arc::new(ReplyLedger::default());
        let mut connection = Connection {
            client_id: 7,
            tree: Arc::new(Mutex::new(tree)),
            clients: Arc::default(),
            persist: None,
            shutdown: None,
            config: None,
            layouts_dir: None,
            tx,
            queued: Arc::default(),
            evicted: Arc::default(),
            replies: Arc::clone(&replies),
            registration: Registration {
                done: false,
                announced: false,
                abort: Some(ConnectionAbort::none()),
                live_pane_output: false,
            },
            command_number: 0,
            stream: None,
            #[cfg(unix)]
            poll_input: None,
            #[cfg(not(windows))]
            stream_ended_at: None,
            #[cfg(not(windows))]
            stream_checked_at: std::time::Instant::now(),
            hook_only: false,
            output_epoch: Arc::default(),
            peer: None,
            in_flight: None,
            client_fd: None,
        };
        let input = "show-buffer\n".repeat(REQUESTS);
        let reader = std::thread::spawn(move || {
            connection.serve(&mut std::io::Cursor::new(input.into_bytes()));
        });
        std::thread::sleep(std::time::Duration::from_secs(1));
        let queued = replies.backlog.lock().bytes;
        assert!(
            queued <= CLIENT_QUEUE_BYTES + 2 * PAYLOAD,
            "queued {queued} bytes of replies"
        );
        assert!(!reader.is_finished(), "the reader must be parked");

        let mut answered = 0;
        while let Ok(item) = rx.recv_timeout(crate::mux::test_wait::CEILING) {
            answered += usize::from(item.len() > PAYLOAD);
            let len = replies.dequeued(&item);
            replies.written(len);
        }
        assert_eq!(answered, REQUESTS, "every request is answered once");
        reader.join().expect("the reader ends at end of input");
    }
}
