//! Hook-only per-pane endpoints (ENH-039): naming, binding, remnant
//! sweeping, and serving one endpoint connection.

use super::*;

/// Max pane endpoints one daemon binds. Past the cap a new pane gets NO
/// endpoint: `PAR_MUX_SOCKET` stays unset for it rather than falling back
/// to the full control socket, which would silently restore the
/// least-privilege hole the mode exists to close. The count is the
/// endpoint socket files already beside the control socket at bind time
/// (the startup sweep has removed the stale ones). Documented in
/// docs/MUX.md "Agent Hook Reports".
pub(crate) const MAX_PANE_ENDPOINTS: usize = 256;

/// The file-name prefix of a pane endpoint beside `control_socket`:
/// `<control stem>.pane-<N>.sock`.
pub(super) fn pane_endpoint_prefix(control_socket: &Path) -> String {
    let name = control_socket
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(".sock").unwrap_or(&name);
    format!("{stem}.pane-")
}

/// The socket path of `pane_id`'s endpoint: beside the control socket, in
/// the same guarded runtime directory, so the directory guard and the 0600
/// bind mode apply unchanged.
pub(super) fn pane_endpoint_path(control_socket: &Path, pane_id: PaneId) -> PathBuf {
    control_socket.with_file_name(format!(
        "{}{pane_id}.sock",
        pane_endpoint_prefix(control_socket)
    ))
}

/// Whether a directory entry name is one of `control_socket`'s pane
/// endpoints (the sweep's candidate test).
pub(super) fn is_pane_endpoint_name(control_socket: &Path, name: &str) -> bool {
    name.starts_with(&pane_endpoint_prefix(control_socket)) && name.ends_with(".sock")
}

/// How long an endpoint's accept thread sleeps between looks at its listener
/// when it has no wake pipe to park on.
const ENDPOINT_POLL: Duration = Duration::from_millis(100);

/// What a pane endpoint's accept thread waits on between connections.
pub(super) enum EndpointWait {
    /// Parked in `poll(2)` on the listener and on a wake pipe, with no
    /// timeout: a connection or the pipe's wake ends the wait at once.
    #[cfg(unix)]
    Parked(Arc<WakePipe>),
    /// Nonblocking accepts on a timed poll: the thread sleeps
    /// [`ENDPOINT_POLL`] between looks at its closed flag.
    Poll,
}

/// The wait a pane endpoint's accept thread gets on this platform: a wake
/// pipe on Unix, and the timed poll where a listener has no descriptor to
/// poll (Windows named pipes) or when the pipe cannot be made.
pub(super) fn endpoint_wait() -> EndpointWait {
    #[cfg(unix)]
    {
        match WakePipe::new() {
            Ok(pipe) => EndpointWait::Parked(Arc::new(pipe)),
            Err(err) => {
                log::warn!(
                    "par-mux: pane endpoint has no wake pipe ({err}); its accept thread polls"
                );
                EndpointWait::Poll
            }
        }
    }
    #[cfg(not(unix))]
    {
        EndpointWait::Poll
    }
}

/// The accept thread's loop: each connection the endpoint accepts is
/// forwarded to `sink` until the server half is gone, and the thread ends
/// once `closed` is set.
pub(super) fn accept_pane_connections(
    listener: LocalListener,
    pane_id: PaneId,
    sink: PaneEndpointTx,
    closed: Arc<AtomicBool>,
    wait: EndpointWait,
) {
    loop {
        match accept_connection(&listener) {
            Ok((stream, abort)) => {
                if sink.send((stream, abort, pane_id)).is_err() {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                match &wait {
                    // No timeout: a connection, the drop's wake or a signal
                    // are the only things that end this wait.
                    #[cfg(unix)]
                    EndpointWait::Parked(pipe) => {
                        if wait_readable(
                            [listener_raw_fd(&listener), pipe.read_raw_fd()],
                            Duration::MAX,
                        ) == Waited::Woken
                        {
                            pipe.drain();
                        }
                    }
                    EndpointWait::Poll => std::thread::sleep(ENDPOINT_POLL),
                }
                if closed.load(Ordering::Relaxed) {
                    break;
                }
            }
            // A signal may land mid-accept; that is not a fault.
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => {
                log::warn!("par-mux: pane endpoint accept failed: {err}");
                break;
            }
        }
    }
}

/// One pane's hook-only endpoint (ENH-039): a socket beside the control
/// socket that accepts ONLY hook reports bound to its pane — a pane process
/// handed this path as `PAR_MUX_SOCKET` can report its agent state but
/// cannot drive other panes or the server. Bound by the pane factory when
/// the daemon runs with `--pane-endpoints`; dropped with the pane, which
/// unlinks the socket file (a crash or SIGKILL leaves the remnant for
/// [`sweep_pane_endpoint_remnants`]).
///
/// The accept thread holds no tree reference: accepted connections are
/// forwarded through the [`PaneEndpointTx`] channel and served by the
/// server's accept loop. A pane owning an endpoint therefore cannot keep
/// the tree — and with it the pane itself — alive; that reference cycle
/// would leak.
///
/// The accept thread parks between connections (Unix): it has no timer, so
/// a pane whose hooks report nothing costs no wakeups. `Drop` is what ends
/// it, through its wake pipe.
pub(crate) struct PaneEndpoint {
    pub(super) socket_path: PathBuf,
    accept_thread: Option<std::thread::JoinHandle<()>>,
    /// Set on drop. The accept thread looks at it after each wait: a parked
    /// wait is ended by the wake pipe below, and the timed poll sees the
    /// flag within one [`ENDPOINT_POLL`].
    closed: Arc<AtomicBool>,
    /// Poked on drop: what ends a parked accept thread's wait at once.
    #[cfg(unix)]
    wake: Option<Arc<WakePipe>>,
}

impl PaneEndpoint {
    /// Bind `pane_id`'s endpoint beside `control_socket`.
    ///
    /// Errors past [`MAX_PANE_ENDPOINTS`] live endpoints, when the path
    /// exceeds the platform socket-address limit, or on a bind failure —
    /// the factory answers any of these the same way: the pane's env
    /// contract exports NO socket, never a fallback to the full control
    /// socket.
    pub(crate) fn bind(
        control_socket: &Path,
        pane_id: PaneId,
        sink: PaneEndpointTx,
    ) -> std::io::Result<Self> {
        let socket_path = pane_endpoint_path(control_socket, pane_id);
        let live = control_socket
            .parent()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        is_pane_endpoint_name(control_socket, &entry.file_name().to_string_lossy())
                    })
                    .count()
            })
            .unwrap_or(0);
        if live >= MAX_PANE_ENDPOINTS {
            return Err(std::io::Error::other(format!(
                "pane endpoint cap reached ({MAX_PANE_ENDPOINTS})"
            )));
        }
        prepare_socket_path(&socket_path)?;
        let listener = bind_local_listener(&socket_path)?;

        // Nonblocking accept, so Drop can end the thread through `closed`
        // and its wake instead of leaving it parked in accept() forever: one
        // thread leaks per spawned pane otherwise.
        use interprocess::local_socket::ListenerNonblockingMode;
        listener
            .set_nonblocking(ListenerNonblockingMode::Accept)
            .expect("the listener was just bound");
        let closed = Arc::new(AtomicBool::new(false));
        let thread_closed = Arc::clone(&closed);
        let wait = endpoint_wait();
        #[cfg(unix)]
        let wake = match &wait {
            EndpointWait::Parked(pipe) => Some(Arc::clone(pipe)),
            EndpointWait::Poll => None,
        };
        let accept_thread = std::thread::Builder::new()
            .name(format!("par-mux-pane-endpoint-{pane_id}"))
            .spawn(move || accept_pane_connections(listener, pane_id, sink, thread_closed, wait))?;
        Ok(Self {
            socket_path,
            accept_thread: Some(accept_thread),
            closed,
            #[cfg(unix)]
            wake,
        })
    }

    /// The path to export as the pane's `PAR_MUX_SOCKET`.
    pub(crate) fn socket_path_string(&self) -> String {
        self.socket_path.to_string_lossy().into_owned()
    }
}

impl Drop for PaneEndpoint {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        #[cfg(unix)]
        if let Some(pipe) = &self.wake {
            pipe.wake();
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Remove stale pane-endpoint socket remnants beside `control_socket` at
/// daemon startup (ENH-039). `PaneEndpoint`'s `Drop` unlinks a live
/// endpoint's socket file, but a crash or SIGKILL does not — without the
/// sweep the remnants accumulate in the runtime directory. Each candidate
/// goes through [`prepare_socket_path`], which reclaims exactly the stale
/// ones (a dead socket file or a stray regular file) and refuses a live
/// one; at startup nothing of this daemon's can be live yet, and no other
/// daemon can own these names (the control socket path is exclusive).
pub fn sweep_pane_endpoint_remnants(control_socket: &Path) {
    let Some(dir) = control_socket.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_pane_endpoint_name(control_socket, &name) {
            let _ = prepare_socket_path(&entry.path());
        }
    }
}

/// PM-041: unlink every pane-endpoint socket file beside `control_socket`
/// on the daemon's clean-shutdown path. A connected endpoint client can
/// hold a `PaneEndpoint` clone past the tree's drop window, so process
/// exit then skips its `Drop`'s unlink and dead `daemon.pane-%N.sock`
/// files survive a clean `--stop`. After kill-server no endpoint of this
/// daemon can be legitimately live (the control socket path is
/// exclusive), so every endpoint-named file in the directory is ours to
/// remove.
pub fn sweep_pane_endpoints_at_shutdown(control_socket: &Path) {
    let Some(dir) = control_socket.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_pane_endpoint_name(control_socket, &name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Serve one pane-endpoint connection (ENH-039): hook reports for the
/// endpoint's pane only, answered in place; any control-command line is
/// refused with the hook-only error and the connection closed. Reuses the
/// control socket's bounded line reader (SEC-104). No registration, no
/// broadcast-set membership, no eviction — a hook connection is one line
/// in, one reply out.
pub(super) fn serve_pane_connection(
    stream: LocalStream,
    bound: PaneId,
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
) {
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(_) => return,
    };
    // PM-042: an idle endpoint connection must not pin its thread past its
    // pane's death. The recv timeout turns each blocking read into a
    // two-second cycle of wakes, and the wake checks the pane: gone means
    // the connection closes, and with it the thread and descriptors.
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;
    let _ = stream.set_recv_timeout(Some(std::time::Duration::from_secs(2)));
    // A pane connection is never in the broadcast set, so nothing ever
    // evicts it; the reader's flag doubles as the pane-gone latch below.
    let never_evicted = AtomicBool::new(false);
    let mut reader = BufReader::new(stream);
    loop {
        let pane_gone = AtomicBool::new(false);
        let mut line =
            match read_control_line_waking(&mut reader, &pane_gone, PARTIAL_LINE_STALL, || {
                if crate::mux::tree::with_tree(tree, |tree| tree.pane(bound).is_none()) {
                    pane_gone.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }) {
                ControlLine::Line(line) => line,
                ControlLine::Closed => break,
                // Over-budget or non-UTF-8 input is refused and the connection
                // closed — a pane endpoint carries one well-formed report per
                // exchange, never a stream of malformed frames.
                ControlLine::Oversize | ControlLine::Undecodable(_, _) => {
                    let _ = write_line(
                        &mut writer,
                        "{\"error\":\"hook-only endpoint\"}",
                        &never_evicted,
                    );
                    break;
                }
            };
        while line.ends_with('\n') || line.ends_with('\r') {
            line.pop();
        }
        if line.trim().is_empty() {
            continue;
        }
        match parse_line(&line) {
            Ok(Line::Hook(report)) => {
                let (reply, broadcast) = crate::mux::hooks::handle_report_for(bound, &report, tree);
                if let Some(notification) = broadcast {
                    record_and_broadcast(tree, clients, &notification);
                }
                // A report through an endpoint is not a command, so dispatch
                // does not wake the cadence worker for the claim it wrote.
                crate::mux::background::wake();
                if write_line(&mut writer, &reply, &never_evicted).is_err() {
                    break;
                }
            }
            // Anything else — a control command or an unparseable line — is
            // what the endpoint exists to refuse. The error is one JSON
            // line, then the connection closes: a client that meant to talk
            // control-mode learns immediately, not after a timeout.
            _ => {
                let _ = write_line(
                    &mut writer,
                    "{\"error\":\"hook-only endpoint\"}",
                    &never_evicted,
                );
                break;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod shutdown_sweep_tests {
    use super::*;

    /// PM-041: the shutdown sweep unlinks every endpoint-named file beside
    /// the control socket — including ones a held clone's Drop missed —
    /// and nothing else.
    #[cfg(unix)]
    #[test]
    fn the_shutdown_sweep_unlinks_endpoint_files_and_nothing_else() {
        let base = tempfile::tempdir().unwrap();
        let control = base.path().join("daemon.sock");
        std::fs::write(&control, b"").unwrap();
        // Two endpoint remnants (as a held clone leaves behind) plus a
        // stranger the sweep must not touch.
        let pane0 = base.path().join("daemon.pane-%0.sock");
        let pane1 = base.path().join("daemon.pane-%1.sock");
        let stranger = base.path().join("daemon.sock.save-failed");
        std::fs::write(&pane0, b"").unwrap();
        std::fs::write(&pane1, b"").unwrap();
        std::fs::write(&stranger, b"reason").unwrap();
        sweep_pane_endpoints_at_shutdown(&control);
        assert!(!pane0.exists(), "endpoint remnant unlinked");
        assert!(!pane1.exists(), "endpoint remnant unlinked");
        assert!(stranger.exists(), "non-endpoint files stay");
        assert!(control.exists(), "the control socket stays");
    }
}

#[cfg(all(test, unix))]
mod shared_endpoint_tests {
    use crate::mux::ids::PaneId;

    /// R3-008: a connection queued before the server attached its wake pipe
    /// is served without any control client connecting.
    #[test]
    fn a_connection_queued_before_the_server_binds_is_served() {
        use std::io::{BufRead, Write};
        let dir = tempfile::Builder::new()
            .prefix("pm-ew-")
            .tempdir()
            .expect("tempdir");
        let control = dir.path().join("c.sock");
        let (tx, rx) = crate::mux::server::pane_endpoint_channel();
        let endpoint = tx.endpoint(&control, PaneId(0)).expect("bind");
        let mut stream =
            std::os::unix::net::UnixStream::connect(&endpoint.socket_path).expect("connect");
        writeln!(stream, "version").expect("write");
        crate::mux::test_wait::until(
            "the connection is queued",
            std::time::Duration::from_secs(10),
            || (!rx.inner.is_empty()).then_some(()),
            || "nothing queued".to_string(),
        );
        let factory = crate::mux::pane::ShellPaneFactory::default();
        let tree = crate::mux::tree::MuxTree::new(Box::new(factory));
        let server = crate::mux::MuxServer::bind_with_tree_and_pane_endpoints(&control, tree, rx)
            .expect("bind the server");
        let shutdown = server.shutdown_signal();
        let running = std::thread::spawn(move || server.run());
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .expect("timeout");
        let mut reply = String::new();
        std::io::BufReader::new(stream)
            .read_line(&mut reply)
            .expect("the queued connection is served");
        assert!(reply.contains("hook-only endpoint"), "{reply}");
        shutdown.request();
        running.join().expect("the server ends");
    }

    /// A replacement pane's spawn takes the live endpoint; dropping its
    /// handle (the spawn failed) leaves the old pane's endpoint serving, and
    /// the socket goes with the last holder.
    #[test]
    fn a_dropped_replacement_leaves_the_endpoint_serving() {
        let dir = tempfile::Builder::new()
            .prefix("pm-ep-")
            .tempdir()
            .expect("tempdir");
        let control = dir.path().join("c.sock");
        let (tx, _rx) = crate::mux::server::pane_endpoint_channel();
        let old = tx.endpoint(&control, PaneId(0)).expect("bind");
        let path = old.socket_path.clone();

        drop(tx.endpoint(&control, PaneId(0)).expect("shared"));
        crate::mux::ipc::connect_local_stream(&path).expect("still accepting");

        drop(old);
        assert!(!path.exists(), "the last holder removes the socket");
        drop(tx.endpoint(&control, PaneId(0)).expect("bind again"));
    }
}
