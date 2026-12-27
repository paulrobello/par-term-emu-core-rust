//! The Windows accept path (card 01a268f1253772ef8c42c90f2870dffc).
//!
//! A named-pipe listener has no descriptor to `poll(2)`, so on Windows the
//! accept loop used to sleep 10 ms between looks at its listener, a hundred
//! wakeups a second with nothing connected. The blocking `accept` now runs
//! on a thread of its own ([`AcceptFeed`]) and hands each connection to the
//! loop over a channel. The loop waits on that channel, on the pane
//! endpoints' queue and on the shutdown request. Each is a lasting record
//! rather than a one-time signal: a connection, a queued hook report or a
//! request that lands while the loop is busy is still there when it waits
//! again.
//!
//! The thread's `accept` returns only for a connection, so the loop ends the
//! thread with one connection of its own ([`AcceptFeed::stop`]).

use super::*;

/// One connection the accept thread took.
type Connection = (LocalStream, ConnectionAbort);

/// Why the accept thread paused or stopped.
pub(super) enum AcceptReport {
    /// A transient accept fault: the thread backed off and keeps accepting.
    BackedOff(std::io::Error),
    /// A listener fault: the thread stopped.
    Fault(std::io::Error),
}

/// What the loop handles next.
pub(super) enum Incoming {
    /// A control connection.
    Connection(Connection),
    /// A connection a pane endpoint accepted.
    Pane(PaneEndpointItem),
    /// The accept thread backed off from a transient fault and went on.
    BackedOff(std::io::Error),
    /// The listener failed and the accept thread stopped.
    Fault(std::io::Error),
    /// A shutdown request reached the wait.
    Woken,
    /// A server on the legacy poll waited out its tick.
    Tick,
}

/// A test's way to make the accept loop take its fault path: it reports a
/// listener fault the way the accept thread does. A real one cannot be made
/// from outside a named pipe.
#[cfg(all(test, windows))]
#[derive(Clone)]
pub(super) struct AcceptFaultInjector(Arc<Mutex<Option<crossbeam_channel::Sender<AcceptReport>>>>);

#[cfg(all(test, windows))]
impl AcceptFaultInjector {
    pub(super) fn new(faults: Arc<Mutex<Option<crossbeam_channel::Sender<AcceptReport>>>>) -> Self {
        Self(faults)
    }

    pub(super) fn inject(&self, err: std::io::Error) {
        if let Some(reports) = self.0.lock().as_ref() {
            let _ = reports.send(AcceptReport::Fault(err));
        }
    }
}

/// The accept thread and the channels it feeds.
pub(super) struct AcceptFeed {
    /// Connections in the order the thread took them.
    accepted: crossbeam_channel::Receiver<Connection>,
    reports: crossbeam_channel::Receiver<AcceptReport>,
    thread: Option<JoinHandle<()>>,
}

impl AcceptFeed {
    /// Start the accept thread over `listener`. It stops by itself once
    /// `shutdown` is set and its current `accept` has returned.
    pub(super) fn start(
        listener: Arc<LocalListener>,
        shutdown: Arc<AtomicBool>,
        #[cfg(test)] faults: Arc<Mutex<Option<crossbeam_channel::Sender<AcceptReport>>>>,
    ) -> std::io::Result<Self> {
        let (accepted, accepted_rx) = crossbeam_channel::unbounded::<Connection>();
        let (reports, reports_rx) = crossbeam_channel::unbounded::<AcceptReport>();
        #[cfg(test)]
        {
            *faults.lock() = Some(reports.clone());
        }
        let thread = std::thread::Builder::new()
            .name("par-mux-accept".into())
            .spawn(move || {
                loop {
                    if shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    match accept_connection(&listener) {
                        Ok(connection) => {
                            if accepted.send(connection).is_err() {
                                return;
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                        // A vanished connection is not a listener fault: the
                        // thread backs off, as the loop it replaced did.
                        Err(err) if is_transient_accept_fault(&err) => {
                            let _ = reports.send(AcceptReport::BackedOff(err));
                            std::thread::sleep(ACCEPT_FAULT_BACKOFF);
                        }
                        Err(err) => {
                            let _ = reports.send(AcceptReport::Fault(err));
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            accepted: accepted_rx,
            reports: reports_rx,
            thread: Some(thread),
        })
    }

    /// End the accept thread. Every exit of the loop has the shutdown flag
    /// set, so the thread ends as soon as its `accept` returns, and a
    /// connection is what makes it return. The connection made here is held
    /// until the server closes it: one that left again before the thread
    /// took it would be a client that came and went, which the thread
    /// discards unseen and then waits on for another.
    pub(super) fn stop(mut self, path: &Path) {
        let path = path.to_path_buf();
        // Bounded by the nudge's own read timeout, so it may be left behind.
        let _ = std::thread::Builder::new()
            .name("par-mux-accept-nudge".into())
            .spawn(move || hold_a_connection(&path));
        if let Some(thread) = self.thread.take() {
            if !join_bounded(thread, ACCEPTOR_JOIN_BOUND) {
                log::warn!("par-mux: accept thread still running at shutdown; detached");
            }
        }
        // `self` goes out of scope with the thread gone, and the nudge's
        // connection, if the thread took it, closes with the channel.
    }

    /// What the loop handles next. `pane` is the endpoints' queue, and
    /// `tick` is how long a server on the legacy poll waits before it looks
    /// at the plain shutdown flag again.
    pub(super) fn next(
        &self,
        pane: Option<&crossbeam_channel::Receiver<PaneEndpointItem>>,
        shutdown: &crossbeam_channel::Receiver<()>,
        tick: Option<Duration>,
    ) -> Incoming {
        use crossbeam_channel::TryRecvError;

        // A queued connection is served at once. A queue with no sender
        // left is not waited on: it would end every wait at once.
        let pane = match pane.map(crossbeam_channel::Receiver::try_recv) {
            Some(Ok(item)) => return Incoming::Pane(item),
            Some(Err(TryRecvError::Empty)) => pane,
            Some(Err(TryRecvError::Disconnected)) | None => None,
        };
        let never = crossbeam_channel::never::<PaneEndpointItem>();
        let pane = pane.unwrap_or(&never);
        // The arms are the same with and without a tick; only a server on
        // the legacy poll waits with a bound.
        macro_rules! wait_for {
            ($($bound:tt)*) => {
                crossbeam_channel::select! {
                    recv(self.accepted) -> connection => match connection {
                        Ok(connection) => Incoming::Connection(connection),
                        // The thread is gone. It reported why before it left.
                        Err(_) => match self.reports.recv() {
                            Ok(AcceptReport::Fault(err)) | Ok(AcceptReport::BackedOff(err)) => Incoming::Fault(err),
                            Err(_) => Incoming::Fault(std::io::Error::other(
                                "the accept thread stopped without reporting why",
                            )),
                        },
                    },
                    recv(self.reports) -> report => match report {
                        Ok(AcceptReport::BackedOff(err)) => Incoming::BackedOff(err),
                        Ok(AcceptReport::Fault(err)) => Incoming::Fault(err),
                        Err(_) => Incoming::Fault(std::io::Error::other(
                            "the accept thread stopped without reporting why",
                        )),
                    },
                    recv(shutdown) -> _ => Incoming::Woken,
                    recv(pane) -> item => match item {
                        Ok(item) => Incoming::Pane(item),
                        // Its last sender left since the look above: the
                        // next wait skips this queue.
                        Err(_) => Incoming::Tick,
                    },
                    $($bound)*
                }
            };
        }
        match tick {
            Some(tick) => wait_for!(default(tick) => Incoming::Tick),
            None => wait_for!(),
        }
    }
}

/// Connect to the listener at `path` and stay connected until the server
/// closes the connection, or this long passes.
fn hold_a_connection(path: &Path) {
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;

    let Ok(mut stream) = crate::mux::ipc::connect_local_stream(path) else {
        return;
    };
    if stream.set_recv_timeout(Some(NUDGE_PATIENCE)).is_err() {
        return;
    }
    let _ = std::io::Read::read(&mut stream, &mut [0u8; 1]);
}
