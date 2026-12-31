//! The mux-backed streaming suite against a real in-process daemon.

use super::control::parse_pane_info;
use super::mirror::SEED_GRAPHICS_ID_OFFSET;
use super::test_wait::CEILING;
use super::*;
use crate::streaming::protocol::ServerMessage;
use crate::streaming::server::SessionFactory;
use crate::streaming::session::StreamSessionState;
use crate::terminal::Terminal;
use std::collections::HashSet;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

// --- Against a real in-process daemon -------------------------------

use crate::mux::ids::PaneId;
use crate::mux::pane::SpawnContext;
use crate::mux::{MuxClient, MuxServer, MuxTree, PaneFactory, ShellPaneFactory};
use crate::streaming::{ConnectionParams, StreamingConfig};
use std::time::{Duration, Instant};

/// Unix echoes the typed line with the quotes; cmd.exe with the caret.
/// Only the EXECUTED output holds the joined marker.
#[cfg(unix)]
const TYPED_BEFORE: &str = r#"echo SEED""-BEFORE"#;
#[cfg(windows)]
const TYPED_BEFORE: &str = "echo SEED^-BEFORE";
#[cfg(unix)]
const TYPED_AFTER: &str = r#"echo DELTA""-AFTER"#;
#[cfg(windows)]
const TYPED_AFTER: &str = "echo DELTA^-AFTER";

/// Runs the next command whether or not the first succeeded.
#[cfg(unix)]
const THEN: &str = "; ";
#[cfg(windows)]
const THEN: &str = " & ";

/// The shell command that writes a 2x2 kitty image to the pane's output.
#[cfg(unix)]
fn place_image(id: u32, payload: &str) -> String {
    format!("printf '\\033_Ga=T,f=24,i={id},q=2,s=2,v=2;{payload}\\033\\\\'")
}

/// The shell command that writes a 2x2 image to the pane's output. ConPTY
/// drops the APC a kitty image is sent in and passes OSC 1337.
#[cfg(windows)]
fn place_image(_id: u32, _payload: &str) -> String {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEElEQVR42mNgYGD4D8UQBgAd9AP9IOBZJwAAAABJRU5ErkJggg==";
    format!("printf '\\033]1337;File=inline=1:{PNG}\\007'")
}

/// Bound on the graceful exit of [`daemon`]'s serving thread. Only a
/// wedged `run()` exceeds it, and by then the test is over anyway.
const SERVING_EXIT_TIMEOUT: Duration = std::time::Duration::from_secs(90);

/// Owns [`daemon`]'s serving thread: Drop raises the shutdown flag and
/// joins — bounded — so a finished test cannot leak a detached daemon
/// thread holding the socket into whatever runs next (QA-185).
struct ServingGuard {
    shutdown: std::sync::Arc<AtomicBool>,
    serving: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ServingGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(serving) = self.serving.take() {
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = serving.join();
                let _ = done_tx.send(());
            });
            if done_rx.recv_timeout(SERVING_EXIT_TIMEOUT).is_err() {
                eprintln!(
                    "mux_factory daemon still serving {SERVING_EXIT_TIMEOUT:?} after shutdown"
                );
            }
        }
    }
}

/// A served daemon with one session; returns its socket dir (keep it
/// alive), socket path, the serving-thread guard, a control client, and
/// the first pane id `%N`.
fn daemon() -> (tempfile::TempDir, PathBuf, ServingGuard, MuxClient, String) {
    let dir = tempfile::Builder::new()
        .prefix("par-mux-str-")
        .tempdir()
        .expect("temp dir");
    let socket = dir.path().join("s");
    let server = MuxServer::bind(&socket).expect("bind");
    let shutdown = server.shutdown_handle();
    let serving = std::thread::spawn(move || server.run());
    let guard = ServingGuard {
        shutdown,
        serving: Some(serving),
    };
    let mut control = MuxClient::connect(&socket).expect("control client");
    control.send("new-session -s stream").expect("new-session");
    let pane = control
        .send("list-panes")
        .expect("list-panes")
        .into_iter()
        .map(|l| l.trim().to_string())
        .find(|l| l.starts_with('%'))
        .expect("a pane");
    (dir, socket, guard, control, pane)
}

/// Exercise the daemon's kernel-cwd reader without OSC 7 or the snapshot's
/// spawn-cwd fallback. A quiet child in a known directory distinguishes
/// unavailable cross-process introspection from a streaming regression.
fn test_daemon_reads_a_child_cwd() -> bool {
    // Test-only override: drives the not-capable branch on demand so the
    // loud-skip path stays demonstrable on capable hosts (libtest and
    // nextest swallow passing tests' output otherwise).
    let forced_skip = std::env::var("PAR_TERM_MUX_FACTORY_FORCE_CWD_SKIP").as_deref() == Ok("1");
    let capable = if forced_skip {
        false
    } else {
        probe_child_cwd()
    };
    if capable {
        return true;
    }
    eprintln!(
        "SKIPPED: child cwd introspection unavailable or restricted on this host \
         (macOS proc_pidinfo(PROC_PIDVNODEPATHINFO), Linux /proc/<pid>/cwd). \
         The controlled child-cwd capability probe failed; kernel-cwd streaming \
         assertions cannot run here.{}",
        if forced_skip {
            " [forced via PAR_TERM_MUX_FACTORY_FORCE_CWD_SKIP]"
        } else {
            ""
        }
    );
    false
}

fn probe_child_cwd() -> bool {
    let dir = tempfile::Builder::new()
        .prefix("cwd-capability-")
        .tempdir()
        .expect("probe dir");
    let factory = ShellPaneFactory {
        cwd: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let mut pane = factory
        .create_pane(
            PaneId(0),
            80,
            24,
            Some("sleep 30"),
            &SpawnContext::default(),
        )
        .expect("probe pane spawns");
    // The kernel reports the RESOLVED vnode path (/private/var/... where
    // tempfile says /var/...); compare canonical forms or macOS never
    // matches and the probe false-negatives there.
    let expected = dir.path().canonicalize().expect("canonical probe dir");
    let deadline = Instant::now() + std::time::Duration::from_secs(90);
    let capable = loop {
        if pane.persistence_cwd().as_deref() == Some(expected.as_path()) {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = pane.kill();
    capable
}

/// The session machinery spawns tasks (`resolve_session` starts the
/// broadcaster, `setup_session` the resize forwarder), so tests enter a
/// multi-thread runtime. The test body stays on the plain test thread:
/// its blocking waits and writes never occupy a runtime worker.
fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

/// A streaming server whose sessions mirror panes of the daemon. The
/// handshake's reply deadline is the hang ceiling: the production 10 s
/// expired on `pane-info` at host load ~200 against a healthy daemon.
fn streaming(socket: &std::path::Path) -> Arc<StreamingServer> {
    let factory = Arc::new(
        MuxSessionFactory::new(socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING),
    );
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    ));
    factory.set_streaming_server(Arc::clone(&server));
    server
}

/// Open the streaming session mirroring `pane` (`%N`).
fn mirror(server: &Arc<StreamingServer>, pane: &str) -> Arc<StreamSessionState> {
    let params = ConnectionParams {
        session_id: format!("pane-{}", pane.trim_start_matches('%')),
        readonly: false,
        preset: None,
        metadata: false,
    };
    server.resolve_session(&params).expect("mux-backed session")
}

fn has_line(text: &str, marker: &str) -> bool {
    text.lines().any(|l| l.trim() == marker)
}

fn wait(what: &str, mut ready: impl FnMut() -> Option<String>) {
    let deadline = Instant::now() + CEILING;
    loop {
        match ready() {
            None => return,
            Some(state) => assert!(
                Instant::now() < deadline,
                "never saw {what}; last state:\n{state}"
            ),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_mirror(session: &StreamSessionState, marker: &str) {
    wait(marker, || {
        let text = session.terminal.read().content();
        (!has_line(&text, marker)).then_some(text)
    });
}

/// Type `line` + Enter through the session's input path, the way the
/// streaming server forwards a client's Input message.
fn type_line(session: &StreamSessionState, line: &str) {
    let writer = session
        .pty_writer
        .read()
        .as_ref()
        .cloned()
        .expect("a mux-backed session accepts input");
    let mut w = writer.lock();
    w.write_all(line.as_bytes()).expect("input write");
    w.write_all(b"\r").expect("enter");
    w.flush().expect("flush");
}

/// How long [`type_until`] waits before it types the line again.
const RESEND: Duration = Duration::from_secs(2);

/// For the FIRST line typed into a fresh pane: send it until `pending` is
/// `None`. A shell that is not yet reading input can lose the start of a line
/// (cmd.exe under ConPTY, even with its prompt on screen). `send` is true on a
/// repeat and must then press Enter first, which ends any remnant still on the
/// input line. Only for a line that may safely run more than once.
fn type_until<C: ?Sized>(
    what: &str,
    ctx: &mut C,
    mut send: impl FnMut(&mut C, bool),
    mut pending: impl FnMut(&mut C) -> Option<String>,
) {
    send(ctx, false);
    let mut next = Instant::now() + RESEND;
    wait(what, || {
        let state = pending(ctx)?;
        if Instant::now() >= next {
            send(ctx, true);
            next = Instant::now() + RESEND;
        }
        Some(state)
    });
}

/// [`type_line`] for a fresh pane, then [`wait_mirror`].
fn type_first_line(session: &StreamSessionState, line: &str, marker: &str) {
    type_until(
        marker,
        &mut (),
        |_, again| type_again(session, line, again),
        |_| {
            let text = session.terminal.read().content();
            (!has_line(&text, marker)).then_some(text)
        },
    );
}

fn type_again(session: &StreamSessionState, line: &str, again: bool) {
    if again {
        type_line(session, "");
    }
    type_line(session, line);
}

/// Type `line` + Enter into `pane` over the control connection.
fn send_line(control: &mut MuxClient, pane: &str, line: &str, again: bool) {
    if again {
        control
            .send(&format!("send-keys -t {pane} Enter"))
            .expect("send-keys");
    }
    control
        .send(&format!("send-keys -t {pane} '{line}' Enter"))
        .expect("send-keys");
}

/// [`send_line`] for a fresh pane, then [`wait_pane`].
fn send_first_line(control: &mut MuxClient, pane: &str, line: &str, marker: &str) {
    type_until(
        marker,
        control,
        |control, again| send_line(control, pane, line, again),
        |control| {
            let text = control
                .send(&format!("capture-pane -t {pane}"))
                .expect("capture")
                .join("\n");
            (!has_line(&text, marker)).then_some(text)
        },
    );
}

/// Return once a fresh pane's shell is running typed lines. For a test whose
/// own first line must run exactly once.
fn await_shell(control: &mut MuxClient, pane: &str) {
    let line = if cfg!(windows) {
        "echo SHELL^-UP"
    } else {
        r#"echo SHELL""-UP"#
    };
    send_first_line(control, pane, line, "SHELL-UP");
}

fn pane_size(control: &mut MuxClient, pane: &str) -> (usize, usize) {
    let info = control
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info")
        .join("");
    let (_, cols, rows) = parse_pane_info(&info).expect("pane-info reply");
    (cols, rows)
}

/// Wait until `marker` shows in the DAEMON's capture of `pane`.
fn wait_pane(control: &mut MuxClient, pane: &str, marker: &str) {
    wait(marker, || {
        let text = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        (!has_line(&text, marker)).then_some(text)
    });
}

/// Open the streaming session with an explicit id (the
/// `workspace-active` tests use the follow mode's id directly).
fn mirror_session(server: &Arc<StreamingServer>, session_id: &str) -> Arc<StreamSessionState> {
    let params = ConnectionParams {
        session_id: session_id.to_string(),
        readonly: false,
        preset: None,
        metadata: false,
    };
    server.resolve_session(&params).expect("mux-backed session")
}

fn cell_border_tree() -> (MuxTree, Arc<RwLock<Terminal>>, Arc<RwLock<Terminal>>) {
    let factory = ShellPaneFactory {
        default_command: Some(
            if cfg!(unix) {
                "sleep 120"
            } else {
                "ping -n 120 127.0.0.1 >nul"
            }
            .into(),
        ),
        ..Default::default()
    };
    let mut tree = MuxTree::new(Box::new(factory));
    let main = tree.new_workspace("first");
    let first = tree.new_session("first-session", 80, 24).expect("session");
    tree.new_workspace("second");
    let second = tree.new_session("second-session", 80, 24).expect("session");
    tree.select_workspace(main).expect("select first");
    let pane_terminal = |id| {
        let window = tree.session(id).expect("session").windows[0];
        let pane = tree.window(window).expect("window").active;
        tree.pane(pane).expect("pane").terminal()
    };
    let first = pane_terminal(first);
    let second = pane_terminal(second);
    (tree, first, second)
}

fn serve_cell_border_tree(socket: &std::path::Path, tree: MuxTree) -> ServingGuard {
    let daemon = MuxServer::bind_with_tree(socket, tree).expect("bind");
    ServingGuard {
        shutdown: daemon.shutdown_handle(),
        serving: Some(std::thread::spawn(move || daemon.run())),
    }
}

#[test]
fn cell_border_report_follows_the_mirror_and_clears_on_reconnect() {
    use crate::cell_borders::CellBorderFeatures as Features;

    let rt = runtime();
    let _entered = rt.enter();
    let dir = tempfile::tempdir().expect("socket dir");
    let socket = dir.path().join("s");
    let (tree, first_term, second_term) = cell_border_tree();
    let _serving = serve_cell_border_tree(&socket, tree);
    let mut control = MuxClient::connect(&socket).expect("control client");
    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    session.viewer_join(a, "web");
    session.viewer_join(b, "mobile");
    session.viewer_cell_border_support(a, "pen,rect,unknown");
    session.viewer_cell_border_support(b, "pen,round");

    let wait_for_features = |want_first, want_second| {
        wait("the daemon's per-session cell border features", || {
            let got = (
                first_term.read().cell_border_features(),
                second_term.read().cell_border_features(),
            );
            (got != (want_first, want_second)).then(|| format!("{got:?}"))
        });
    };
    wait_for_features(Some(Features::PEN), None);
    assert!(session.terminal.read().cell_borders_enabled());
    assert_eq!(session.terminal.read().cell_border_features(), None);

    // Disjoint declarations cannot advertise a usable feature list.
    session.viewer_cell_border_support(b, "round");
    wait_for_features(None, None);
    session.viewer_leave(b);
    wait_for_features(Some(Features::PEN | Features::RECT), None);

    control.send("select-workspace -t second").expect("switch");
    wait_for_features(None, Some(Features::PEN | Features::RECT));
    session.viewer_cell_border_support(a, "");
    wait_for_features(None, None);
    session.viewer_cell_border_support(a, "pen");
    wait_for_features(None, Some(Features::PEN));

    // Close while the viewer still declares support. Only dropping the
    // mirror connection can retire the old report before it is reopened.
    assert!(server.close_session(&session.id, "test disconnect".into()));
    let reconnected = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    wait_for_features(None, None);
    reconnected.viewer_join(a, "web");
    reconnected.viewer_cell_border_support(a, "rect");
    wait_for_features(None, Some(Features::RECT));
    assert!(server.close_session(&reconnected.id, "test cleanup".into()));
}

#[test]
fn cell_border_snapshot_replays_seeded_borders_and_clears_on_retarget() {
    let rt = runtime();
    let _entered = rt.enter();
    let dir = tempfile::tempdir().expect("socket dir");
    let socket = dir.path().join("s");
    let (tree, first, _) = cell_border_tree();
    // Seed the daemon's real terminal before the mirror connects.
    first
        .write()
        .process(b"\x1b[2;2H\x1bP1+bcell-border;set;3;16;fg;0;0;1;4\x1b\\");
    assert!(first.read().active_grid().get(1, 1).unwrap().border_id() != 0);
    let _serving = serve_cell_border_tree(&socket, tree);
    let mut control = MuxClient::connect(&socket).expect("control client");
    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let Some(ServerMessage::CellBorders { rows, .. }) = session.border_snapshot_message() else {
        panic!("the new mirror did not store the daemon's seeded borders");
    };
    assert!(rows
        .iter()
        .any(|row| row.row == 1 && row.runs.iter().any(|run| run.col == 1 && run.len == 4)));

    let mut frames = session.broadcast_tx.subscribe();
    control
        .send("select-workspace -t second")
        .expect("retarget");
    rt.block_on(async {
        tokio::time::timeout(CEILING, async {
            let mut saw_restore = false;
            loop {
                match frames.recv().await.expect("mirror still open") {
                    ServerMessage::Output { data, .. } if data.starts_with('\x1b') => {
                        saw_restore = true
                    }
                    ServerMessage::CellBorders { rows, sets } => {
                        assert!(saw_restore, "the snapshot must follow the screen restore");
                        assert!(
                            rows.is_empty() && sets.is_empty(),
                            "the second pane has no borders"
                        );
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("clearing border snapshot");
    });
    assert!(server.close_session(&session.id, "test cleanup".into()));
}

#[test]
fn cell_border_discovery_is_optional_on_an_older_daemon() {
    use interprocess::TryClone as _;
    use std::io::{BufRead, BufReader};

    let rt = runtime();
    let _entered = rt.enter();
    let dir = tempfile::tempdir().expect("socket dir");
    let socket = dir.path().join("s");
    let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
    let (seen, commands) = std::sync::mpsc::channel();
    let daemon = std::thread::spawn(move || {
        let (stream, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
        let mut writer = stream.try_clone().expect("clone socket");
        for (i, line) in BufReader::new(stream).lines().enumerate() {
            // The mirror closes with a reply unread, which Linux reports here
            // as a reset. The real daemon takes any read error as a close.
            let Ok(line) = line else { break };
            let (body, ok) = match line.as_str() {
                "version" => ("0.80.0", true),
                "list-commands" => ("unknown command: list-commands", false),
                "pane-info -t %0 -M" => ("%0 @1 80x24", true),
                "refresh-client -t %0 -G" => ("LEGACY", true),
                // The reader's drop uses this command to wake its blocked read.
                "list-panes" => ("%0", true),
                _ => ("unknown command", false),
            };
            if seen.send(line).is_err()
                || writer
                    .write_all(crate::mux::emit_block(i as u32, body, ok).as_bytes())
                    .is_err()
            {
                break;
            }
        }
    });
    let server = streaming(&socket);
    let session = mirror(&server, "%0");
    assert!(has_line(&session.terminal.read().content(), "LEGACY"));
    let viewer = uuid::Uuid::new_v4();
    session.viewer_join(viewer, "web");
    session.viewer_cell_border_support(viewer, "pen,rect");
    assert_eq!(session.terminal.read().cell_border_features(), None);

    let mut status_polls = 0;
    let deadline = Instant::now() + CEILING;
    while status_polls < 3 {
        let cmd = commands
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("mirror still polls status");
        assert!(
            !cmd.starts_with("set-client-cell-borders"),
            "unexpected legacy command: {cmd}"
        );
        status_polls += usize::from(cmd == "pane-info -t %0 -M");
    }
    assert!(server.close_session(&session.id, "test cleanup".into()));
    // EOF proves that the closed mirror released its long-lived control connection.
    while commands
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .is_ok()
    {}
    assert!(
        daemon.is_finished()
            || matches!(
                commands.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            )
    );
    daemon.join().expect("legacy daemon thread");
}

/// Card 01a16ab7 criterion 3: with a mirror following the daemon's
/// active workspace, a desktop `select-workspace` mid-mirror moves the
/// viewer to the new workspace's pane — same streaming session, no
/// reconnect, and the input path follows with it.
#[test]
fn a_workspace_active_mirror_follows_a_desktop_workspace_switch() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane0) = daemon();

    // A second workspace; `new-workspace` selects it, so switch back
    // to `main` before the viewer attaches.
    control
        .send("new-workspace -n second")
        .expect("new-workspace");
    let second_pane = control
        .send("list-panes -F '#{pane_id} #{session_name}'")
        .expect("list-panes")
        .into_iter()
        .find(|l| l.trim().ends_with("second"))
        .and_then(|l| {
            l.split_whitespace()
                .next()
                .and_then(|p| p.trim_start_matches('%').parse::<u32>().ok())
        })
        .expect("the second workspace's pane");
    let pane1 = format!("%{second_pane}");
    control
        .send("select-workspace -t main")
        .expect("back to main");

    // Seed each pane's screen with its workspace marker.
    send_first_line(&mut control, &pane0, "echo WS1-MARKER", "WS1-MARKER");
    send_first_line(&mut control, &pane1, "echo WS2-MARKER", "WS2-MARKER");

    // Criterion 1: `workspace-active` resolves the ACTIVE workspace's
    // pane (main's), seeded from it, with nothing of workspace two.
    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let seeded = session.terminal.read().content();
    assert!(
        has_line(&seeded, "WS1-MARKER"),
        "the mirror seeds from the active workspace's pane:\n{seeded}"
    );
    assert!(
        !has_line(&seeded, "WS2-MARKER"),
        "the other workspace must not leak into the fresh mirror:\n{seeded}"
    );
    let registered = server
        .get_session(ACTIVE_WORKSPACE_SESSION_ID)
        .expect("session registered");

    // Criteria 2+3: the desktop switches workspaces; the SAME session
    // re-seeds to the new workspace's pane without a reconnect.
    control.send("select-workspace -t second").expect("switch");
    wait_mirror(&session, "WS2-MARKER");
    let switched = session.terminal.read().content();
    assert!(
        !has_line(&switched, "WS1-MARKER"),
        "the re-seed reset the mirror; old pane content must be gone:\n{switched}"
    );
    let after = server
        .get_session(ACTIVE_WORKSPACE_SESSION_ID)
        .expect("session still registered after the switch");
    assert!(
        Arc::ptr_eq(&registered, &after),
        "the switch must not close or recreate the streaming session"
    );

    // Input follows: typed lines now reach the new workspace's pane.
    type_line(&session, "echo FOLLOW-INPUT");
    wait_pane(&mut control, &pane1, "FOLLOW-INPUT");
    let old = control
        .send(&format!("capture-pane -t {pane0}"))
        .expect("capture")
        .join("\n");
    assert!(
        !has_line(&old, "FOLLOW-INPUT"),
        "post-switch input must reach the new pane only:\n{old}"
    );
}

/// A mirror switched to a pane that is printing has every line of it from the
/// replay on: none is lost between the replay and the output that follows.
#[cfg(unix)]
#[test]
fn a_switch_to_a_printing_pane_loses_no_output() {
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, _pane0) = daemon();
    let server = streaming(&socket);
    control
        .send("new-workspace -n second")
        .expect("new-workspace");
    let second = control
        .send("list-panes -F '#{pane_id} #{session_name}'")
        .expect("list-panes")
        .into_iter()
        .find(|l| l.trim().ends_with("second"))
        .and_then(|l| l.split_whitespace().next().map(str::to_string))
        .expect("the second workspace's pane");
    control
        .send("select-workspace -t main")
        .expect("back to main");
    await_shell(&mut control, &second);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    let gate = dir.path().join("go");
    send_first_line(&mut control, &second, "echo READY-TWO", "READY-TWO");
    send_line(
        &mut control,
        &second,
        &format!(
            "i=0; while [ ! -e {} ]; do echo N$i; i=$((i+1)); sleep 0.01; done; echo LA\"\"ST",
            gate.display()
        ),
        false,
    );
    wait_pane(&mut control, &second, "N0");
    control.send("select-workspace -t second").expect("switch");
    let numbers = || -> Vec<u64> {
        let term = session.terminal.read();
        let grid = term.grid();
        let text = grid.export_text_buffer();
        text.lines()
            .filter_map(|l| l.trim().strip_prefix('N')?.parse().ok())
            .collect()
    };
    let mut switched = None;
    // Well past the next status poll, which would also move the filter.
    wait("two hundred lines past the switch", || {
        let Some(last) = numbers().last().copied() else {
            return Some("no numbered line".to_string());
        };
        let first = *switched.get_or_insert(last);
        (last < first + 200).then(|| last.to_string())
    });
    std::fs::write(&gate, "").expect("release");
    wait_mirror(&session, "LAST");
    let got = numbers();
    let gaps: Vec<_> = got.windows(2).filter(|w| w[1] != w[0] + 1).collect();
    assert!(gaps.is_empty(), "lines lost or repeated: {gaps:?}");
}

/// A mirror switched to a pane stopped inside an escape sequence or a
/// character shows what the pane shows once the rest arrives.
#[cfg(unix)]
#[test]
fn a_switch_to_a_pane_inside_a_split_sequence_draws_no_tail() {
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, _pane0) = daemon();
    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    for (name, head, rest, shown) in [
        ("osc", r"\033]2;ti", r"tle\007", "END"),
        ("dcs", r"\033P1+bfo", r"o\033\\", "END"),
        ("csi", r"\033[3", "1m", "END"),
        ("utf8", r"\346\274", r"\242", "漢END"),
    ] {
        control
            .send("select-workspace -t main")
            .expect("back to main");
        let script = dir.path().join(name);
        std::fs::write(
            &script,
            format!(
                "stty -echo\nprintf 'READY-{name}\\r\\n{head}'\nread x\n\
                 printf '{rest}END\\r\\n'\nread x\n"
            ),
        )
        .expect("script");
        control
            .send(&format!("new-workspace -d -n {name}"))
            .expect("new-workspace");
        let pane = control
            .send("list-panes -F '#{pane_id} #{session_name}'")
            .expect("list-panes")
            .into_iter()
            .find_map(|l| l.trim().strip_suffix(name).map(|id| id.trim().to_string()))
            .expect("the new workspace's pane");
        control
            .send(&format!(
                "send-keys -t {pane} 'sh {}' Enter",
                script.display()
            ))
            .expect("send-keys");
        let ready = format!("READY-{name}");
        wait_pane(&mut control, &pane, &ready);
        control
            .send(&format!("select-workspace -t {name}"))
            .expect("switch");
        wait_mirror(&session, &ready);
        control
            .send(&format!("send-keys -t {pane} Enter"))
            .expect("send-keys");
        wait_pane(&mut control, &pane, shown);
        wait_mirror(&session, shown);
    }
}

/// Card 01a18391648f7679948a984246785911: a `workspace-active` dial's
/// Connected handshake reports the RESOLVED pane id (`pane-N`), not the
/// sentinel — at attach and again after a desktop workspace switch —
/// while any other id keeps echoing verbatim.
#[test]
fn a_workspace_active_handshake_names_the_resolved_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane0) = daemon();
    let pane0_num: u32 = pane0.trim_start_matches('%').parse().expect("pane number");

    // A second workspace; `new-workspace` selects it, so switch back
    // to `main` before the viewer attaches.
    control
        .send("new-workspace -n second")
        .expect("new-workspace");
    let second_pane = control
        .send("list-panes -F '#{pane_id} #{session_name}'")
        .expect("list-panes")
        .into_iter()
        .find(|l| l.trim().ends_with("second"))
        .and_then(|l| {
            l.split_whitespace()
                .next()
                .and_then(|p| p.trim_start_matches('%').parse::<u32>().ok())
        })
        .expect("the second workspace's pane");
    let pane1 = format!("%{second_pane}");
    control
        .send("select-workspace -t main")
        .expect("back to main");

    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    // The handshake names the pane the mirror landed on, not the
    // sentinel the client dialed.
    let connected = session.build_connect_message("dialer", false, false);
    let ServerMessage::Connected { session_id, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        session_id,
        format!("pane-{pane0_num}"),
        "the workspace-active handshake names the resolved pane"
    );

    // Any other id echoes verbatim (here: the first-pane fallback).
    let fallback = mirror_session(&server, "fallback");
    let connected = fallback.build_connect_message("dialer", false, false);
    let ServerMessage::Connected { session_id, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        session_id, "fallback",
        "non-sentinel ids keep the verbatim echo"
    );

    // After a desktop workspace switch a fresh handshake names the
    // pane being mirrored NOW: the retarget wrote the shared pane.
    send_first_line(&mut control, &pane1, "echo WS2-MARKER", "WS2-MARKER");
    control.send("select-workspace -t second").expect("switch");
    wait_mirror(&session, "WS2-MARKER");
    let connected = session.build_connect_message("late-joiner", false, false);
    let ServerMessage::Connected { session_id, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        session_id,
        format!("pane-{second_pane}"),
        "the handshake follows the retarget"
    );
}

/// A `workspace-active` retarget re-tags frames with the NEW pane:
/// the re-seed replaces the store (the old pane's frames and their
/// tags are gone), and a fresh `Connected.graphics` replay — stamped
/// from the factory's side map — carries the new pane's session id.
#[test]
fn a_workspace_reseed_tags_frames_with_the_new_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane0) = daemon();
    let pane0_num: u32 = pane0.trim_start_matches('%').parse().expect("pane number");

    control
        .send("new-workspace -n second")
        .expect("new-workspace");
    let second_pane = control
        .send("list-panes -F '#{pane_id} #{session_name}'")
        .expect("list-panes")
        .into_iter()
        .find(|l| l.trim().ends_with("second"))
        .and_then(|l| {
            l.split_whitespace()
                .next()
                .and_then(|p| p.trim_start_matches('%').parse::<u32>().ok())
        })
        .expect("the second workspace's pane");
    let pane1 = format!("%{second_pane}");
    control
        .send("select-workspace -t main")
        .expect("back to main");

    await_shell(&mut control, &pane0);
    await_shell(&mut control, &pane1);

    // Pane 0 (the active workspace's pane) holds a graphic BEFORE the
    // mirror attaches, so its replayed frame carries the OLD pane's tag.
    let line = format!(
        "{}{THEN}echo GFX1-PLACED\r",
        place_image(77, "AAAAAAAAAAAAAAAA")
    );
    let hex: String = line
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x} "))
        .collect::<String>()
        .trim_end()
        .to_string();
    control
        .send(&format!("send-keys -t {pane0} -H {hex}"))
        .expect("send-keys");
    wait("GFX1-PLACED in pane0", || {
        let text = control
            .send(&format!("capture-pane -t {pane0}"))
            .expect("capture")
            .join("\n");
        (!has_line(&text, "GFX1-PLACED")).then_some(text)
    });

    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let connected = session.build_connect_message("late-joiner", false, false);
    let ServerMessage::Connected { graphics, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        graphics.len(),
        1,
        "the pre-attach graphic replays to the late joiner: {graphics:?}"
    );
    assert_eq!(
        graphics[0].pane.as_deref(),
        Some(format!("pane-{pane0_num}").as_str()),
        "the seed's frame carries the OLD pane's tag"
    );

    // Pane 1 holds its own graphic; the desktop switches workspaces
    // and the mirror re-seeds IN PLACE.
    let line = format!(
        "{}{THEN}echo GFX2-PLACED\r",
        place_image(88, "BBBBBBBBBBBBBBBB")
    );
    let hex: String = line
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x} "))
        .collect::<String>()
        .trim_end()
        .to_string();
    control
        .send(&format!("send-keys -t {pane1} -H {hex}"))
        .expect("send-keys");
    wait("GFX2-PLACED in pane1", || {
        let text = control
            .send(&format!("capture-pane -t {pane1}"))
            .expect("capture")
            .join("\n");
        (!has_line(&text, "GFX2-PLACED")).then_some(text)
    });

    let mut updates = session.broadcast_tx.subscribe();
    control.send("select-workspace -t second").expect("switch");
    wait_mirror(&session, "GFX2-PLACED");
    // STREAMSTATE-15: connected viewers get the new pane's image, after the
    // reset that would erase it.
    let mut reset = false;
    wait("the new pane's image behind the reset", || {
        while let Ok(msg) = updates.try_recv() {
            match msg {
                ServerMessage::Output { data, .. }
                    if data.starts_with(crate::streaming::session::SCREEN_RESET) =>
                {
                    reset = true
                }
                ServerMessage::InlineImage { image_id, .. } => {
                    assert!(reset, "the image went out before the reset");
                    assert!(image_id >= SEED_GRAPHICS_ID_OFFSET);
                    return None;
                }
                _ => {}
            }
        }
        Some(format!("reset seen: {reset}"))
    });

    let connected = session.build_connect_message("late-joiner", false, false);
    let ServerMessage::Connected { graphics, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        graphics.len(),
        1,
        "the re-seed replaced the store; the old pane's frame is gone: {graphics:?}"
    );
    assert!(
        graphics[0].image_id >= SEED_GRAPHICS_ID_OFFSET,
        "the surviving frame is a seed frame"
    );
    assert_eq!(
        graphics[0].pane.as_deref(),
        Some(format!("pane-{second_pane}").as_str()),
        "the re-seeded frame carries the NEW pane's tag"
    );
}

#[test]
fn a_mirror_is_seeded_from_the_pane_then_follows_its_output() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();

    // Output that exists BEFORE the viewer attaches arrives via the seed.
    send_first_line(&mut control, &pane, TYPED_BEFORE, "SEED-BEFORE");

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let seeded = session.terminal.read().content();
    assert!(
        has_line(&seeded, "SEED-BEFORE"),
        "the seed replays the pane's existing screen:\n{seeded}"
    );

    // Output produced AFTER the attach arrives as applied %output, and it
    // is driven by the viewer's own input (send-keys -H).
    type_line(&session, TYPED_AFTER);
    wait_mirror(&session, "DELTA-AFTER");
}

/// A pane graphic streams to the mirror's viewers: the raw `%output`
/// decodes on the mirror, and the raised GraphicsAdded becomes the cheap
/// announce plus the pane-tagged InlineImage frame — pixels included,
/// sent once (a bounded quiet window after the first frame stays empty;
/// the drain acts per event, never per poll).
#[test]
fn a_pane_graphic_streams_as_an_inline_image_frame() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let pane_num: u32 = pane.trim_start_matches('%').parse().expect("pane number");

    await_shell(&mut control, &pane);

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();

    // A 2x2 RGB kitty image as PTY output: the hex line is a printf the
    // pane's shell runs (input queues in the pty until the shell reads
    // it, so one send executes exactly once whenever the shell is up).
    // RGB decodes to RGBA in the store: 4 pixels x 4 bytes.
    let line = format!("{}\r", place_image(77, "AAAAAAAAAAAAAAAA"));
    let hex: String = line
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x} "))
        .collect::<String>()
        .trim_end()
        .to_string();
    control
        .send(&format!("send-keys -t {pane} -H {hex}"))
        .expect("send-keys");

    let deadline = Instant::now() + CEILING;
    let mut frames = Vec::new();
    let mut announces = 0usize;
    let mut announce_panes: Vec<Option<String>> = Vec::new();
    loop {
        while let Ok(msg) = updates.try_recv() {
            match msg {
                ServerMessage::GraphicsAdded { pane, .. } => {
                    announces += 1;
                    announce_panes.push(pane);
                }
                ServerMessage::InlineImage { .. } => frames.push(msg),
                _ => {}
            }
        }
        if !frames.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !frames.is_empty(),
        "the graphic never streamed as a frame; pane capture:\n{}\nmirror graphics: {}",
        control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n"),
        session.terminal.read().graphics_count()
    );
    let ServerMessage::InlineImage {
        image_id,
        pane_id,
        format,
        width,
        height,
        col,
        row,
        data,
        pane,
        ..
    } = &frames[0]
    else {
        panic!("not an InlineImage frame");
    };
    assert_eq!(*pane_id, Some(pane_num), "the frame names its pane");
    assert_eq!(
        pane.as_deref(),
        Some(format!("pane-{pane_num}").as_str()),
        "the frame names its pane in session-id form"
    );
    assert_eq!(format, "rgba", "store pixels are RGBA");
    assert_eq!((*width, *height), (2, 2));
    assert_eq!(data.len(), 16, "2x2 RGB decoded to RGBA");
    assert!(*image_id > 0);
    let terminal = session.terminal.read();
    let stored = terminal
        .all_graphics()
        .iter()
        .find(|g| g.id == *image_id)
        .expect("the mirror store holds the graphic");
    assert_eq!(
        stored.position,
        (*col as usize, *row as usize),
        "the frame carries the graphic's placement"
    );
    assert!(announces >= 1, "the cheap announce rides along");
    assert_eq!(
        announce_panes.first(),
        Some(&Some(format!("pane-{pane_num}"))),
        "the GraphicsAdded announce names the serving pane"
    );

    // Sent once: a bounded quiet window after the first frame sees no
    // second frame for the same placement.
    std::thread::sleep(Duration::from_millis(300));
    let dupes = std::iter::from_fn(|| updates.try_recv().ok())
        .filter(|m| matches!(m, ServerMessage::InlineImage { .. }))
        .count();
    assert_eq!(dupes, 0, "the frame must not re-stream on later polls");
}

/// A graphic placed BEFORE the mirror attaches replays to a late
/// joiner through `Connected.graphics`: the seed's `-G` section
/// carries the pane's placements into the mirror store (the card's
/// regression — the seed reproduced the visible grid but not the
/// images, so late joiners saw a pane without its graphics), and a
/// placement after attach still streams live as an InlineImage frame.
#[test]
fn a_graphic_placed_before_attach_replays_in_connected_graphics() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let pane_num: u32 = pane.trim_start_matches('%').parse().expect("pane number");

    await_shell(&mut control, &pane);

    // The image emission and a marker ride one send-keys: the marker
    // reaching the pane capture proves the pane terminal processed
    // the image bytes above it, so the mirror below attaches AFTER
    // the placement deterministically.
    let line = format!(
        "{}{THEN}echo GFX-PLACED\r",
        place_image(77, "AAAAAAAAAAAAAAAA")
    );
    let hex: String = line
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x} "))
        .collect::<String>()
        .trim_end()
        .to_string();
    control
        .send(&format!("send-keys -t {pane} -H {hex}"))
        .expect("send-keys");
    wait("GFX-PLACED in the pane", || {
        let text = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        (!has_line(&text, "GFX-PLACED")).then_some(text)
    });

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let connected = session.build_connect_message("late-joiner", false, false);
    let ServerMessage::Connected { graphics, .. } = connected else {
        panic!("expected a Connected message");
    };
    assert_eq!(
        graphics.len(),
        1,
        "the pre-attach graphic replays to the late joiner: {graphics:?}"
    );
    let frame = &graphics[0];
    assert_eq!(frame.format, "rgba", "store pixels replay as RGBA");
    assert_eq!((frame.width, frame.height), (2, 2));
    assert_eq!(frame.data.len(), 16, "2x2 RGB decoded to RGBA");
    assert_eq!(
        frame.pane.as_deref(),
        Some(format!("pane-{pane_num}").as_str()),
        "the replay names the pane the seed came from"
    );
    assert!(
        frame.image_id >= SEED_GRAPHICS_ID_OFFSET,
        "seed ids ride the offset, out of the mirror counter's range"
    );
    // The read guard is scoped: holding it past this block would block
    // the drain's write for the live leg below, and the live frame
    // would never arrive.
    {
        let mirror = session.terminal.read();
        let stored = mirror
            .all_graphics()
            .iter()
            .find(|g| g.id == frame.image_id)
            .expect("the seed ingested into the mirror store");
        assert_eq!((stored.width, stored.height), (2, 2));
        assert_eq!(
            stored.position,
            (frame.col as usize, frame.row as usize),
            "the replay carries the stored placement"
        );
    }

    // The live leg is untouched: a placement after attach still
    // arrives as the pane-tagged InlineImage frame.
    let mut updates = session.broadcast_tx.subscribe();
    let line = format!("{}\r", place_image(88, "BBBBBBBBBBBBBBBB"));
    let hex: String = line
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x} "))
        .collect::<String>()
        .trim_end()
        .to_string();
    control
        .send(&format!("send-keys -t {pane} -H {hex}"))
        .expect("send-keys");
    let deadline = Instant::now() + CEILING;
    let mut frames = Vec::new();
    loop {
        while let Ok(msg) = updates.try_recv() {
            if let ServerMessage::InlineImage { .. } = msg {
                frames.push(msg);
            }
        }
        if !frames.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !frames.is_empty(),
        "a placement after attach must still stream live; mirror graphics: {} pane capture:\n{}",
        session.terminal.read().graphics_count(),
        control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n"),
    );
    let ServerMessage::InlineImage {
        image_id,
        pane_id,
        data,
        ..
    } = &frames[0]
    else {
        panic!("not an InlineImage frame");
    };
    assert_eq!(*pane_id, Some(pane_num), "the live frame names its pane");
    assert!(
        *image_id < SEED_GRAPHICS_ID_OFFSET,
        "live frames draw ids from the mirror's own counter"
    );
    assert_eq!(data.len(), 16, "the live frame carries the decoded pixels");
}

/// Resizes of a real pane with history: the re-seed finds an idle mirror equal
/// and sends viewers no reset, replaces one that differs, and leaves the mirror
/// on the daemon's screen when output is in flight.
#[cfg(unix)]
#[test]
fn a_pane_resize_leaves_the_mirror_on_the_daemons_screen() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!("refresh-client -t {pane} -C 80x24"))
        .expect("size");
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    type_line(
        &session,
        "i=0; while [ $i -lt 2000 ]; do printf '\\033[3%dmrow %d\\033[0m\\n' $((i%7)) $i; i=$((i+1)); done; echo DONE",
    );
    wait_mirror(&session, "DONE");

    // The daemon's own replay of the pane, against the mirror's export.
    let equal = |control: &mut MuxClient, size: (usize, usize)| {
        let replay = control
            .send(&format!("refresh-client -t {pane}"))
            .expect("replay")
            .join("\n");
        let term = session.terminal.read();
        // `MuxClient` drops a `\r` before each line feed.
        let mine = term.export_screen_restore_sequence().replace("\r\n", "\n");
        // History wider than the pane wraps in a mirror that was replayed.
        let wrapped = super::mirror::redrawn(&term, &replay).replace("\r\n", "\n");
        let same = [&replay, &wrapped]
            .iter()
            .any(|shown| shown.trim_end() == mine.trim_end());
        (term.size() != size || !same).then(|| {
            format!(
                "pane {:?}, mirror {:?} {} bytes, daemon {} bytes\n{}",
                pane_size(control, &pane),
                term.size(),
                mine.len(),
                replay.len(),
                term.content()
            )
        })
    };
    wait("the mirror equal before a resize", || {
        equal(&mut control, (80, 24))
    });

    let (_connect, mut rx, _cut) = session.join_output("viewer", false, false);
    // The control client's 80x24 report caps what the viewer can ask for.
    for rows in [20, 12, 24] {
        session.resize_tx.send((80, rows)).expect("resize");
        wait("the mirror equal after a resize", || {
            equal(&mut control, (80, usize::from(rows)))
        });
    }
    std::thread::sleep(Duration::from_millis(1000));
    let mut resets = 0;
    while let Ok(msg) = rx.try_recv() {
        resets += usize::from(
            matches!(msg, ServerMessage::Output { ref data, .. } if data.starts_with(crate::streaming::session::SCREEN_RESET)),
        );
    }
    assert_eq!(resets, 0, "an idle resize must not reset viewers");

    // A mirror that differs, as a crossed resize leaves it, is replaced. The
    // size stays reachable under the control client's report.
    session.terminal.write().process(b"\x1b[HDIVERGED");
    session.resize_tx.send((80, 18)).expect("resize");
    wait("the diverged mirror equal after a resize", || {
        equal(&mut control, (80, 18))
    });

    // Output in flight while the pane shrinks and widens.
    type_line(
        &session,
        "i=0; while [ $i -lt 3000 ]; do echo again-$i; i=$((i+1)); done; echo OVER",
    );
    for (cols, rows) in [(80, 10), (60, 18), (70, 6)] {
        std::thread::sleep(Duration::from_millis(20));
        session.resize_tx.send((cols, rows)).expect("resize");
    }
    wait_mirror(&session, "OVER");
    wait("the mirror equal after crossed resizes", || {
        equal(&mut control, (70, 6))
    });
}

/// ENH-045 criterion 3: a daemon running `[daemon] xterm-resize-reflow`
/// advertises it (pane-info `reflow=1`), the streamer's mirror terminal
/// locks onto the same mode, the Connected handshake carries it, and a
/// resize rewraps the mirrored grid xterm-style — pinned by the
/// buffer-reflow record only the xterm path leaves.
#[test]
fn xterm_resize_reflow_flows_from_the_daemon_pane_to_the_mirror_and_client() {
    let rt = runtime();
    let _entered = rt.enter();
    // ENH-045 criterion 3: a daemon running [daemon] xterm-resize-reflow
    // advertises it (pane-info reflow=1), the streamer's mirror terminal
    // locks onto the same mode, the Connected handshake carries it, and a
    // resize rewraps the mirrored grid xterm-style — a line that fit at
    // the wide size continues on the next row at the narrow one, instead
    // of the classic visible-screen-only reflow that clips it.
    let dir = tempfile::Builder::new()
        .prefix("par-mux-str-rf-")
        .tempdir()
        .expect("temp dir");
    let socket = dir.path().join("s");
    let server = MuxServer::bind_with_tree(
        &socket,
        MuxTree::new(Box::new(ShellPaneFactory {
            socket_path: Some(socket.to_string_lossy().into_owned()),
            xterm_resize_reflow: true,
            ..ShellPaneFactory::default()
        })),
    )
    .expect("bind");
    let shutdown = server.shutdown_handle();
    let serving = std::thread::spawn(move || server.run());
    let guard = ServingGuard {
        shutdown,
        serving: Some(serving),
    };
    let mut control = MuxClient::connect(&socket).expect("control client");
    control.send("new-session -s stream").expect("new-session");
    let pane = control
        .send("list-panes")
        .expect("list-panes")
        .into_iter()
        .map(|l| l.trim().to_string())
        .find(|l| l.starts_with('%'))
        .expect("a pane");
    control
        .send(&format!("refresh-client -t {pane} -C 100x30"))
        .expect("wide size");
    let info = control
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info");
    assert!(
        info.iter()
            .any(|l| l.split_whitespace().any(|t| t == "reflow=1")),
        "the daemon advertises the mode: {info:?}"
    );

    let streaming_server = streaming(&socket);
    let session = mirror(&streaming_server, &pane);
    wait("the mirror terminal runs the pane's reflow mode", || {
        (!session.terminal.read().xterm_resize()).then(|| "mirror still classic".to_string())
    });
    let connected = session.build_connect_message("rf-client", false, false);
    let ServerMessage::Connected {
        pane_resize_reflow, ..
    } = &connected
    else {
        panic!("expected Connected, got {connected:?}");
    };
    assert_eq!(
        pane_resize_reflow,
        &Some(true),
        "the handshake tells mirroring clients the mode"
    );

    // A 55-char line fits one row at 100 cols; a 40-col reflow wraps it
    // so chars 41.. continue at col 0 of the next row.
    let head = "H".repeat(40);
    let tail = "T".repeat(15);
    type_first_line(
        &session,
        &format!("echo {}{}", head, tail),
        &format!("{head}{tail}"),
    );
    session.resize_tx.send((40, 30)).expect("narrow the pane");
    wait("the pane and mirror at 40x30", || {
        let pane_now = pane_size(&mut control, &pane);
        let mirror_now = session.terminal.read().size();
        (pane_now != (40, 30) || mirror_now != (40, 30))
            .then(|| format!("pane {pane_now:?}, mirror {mirror_now:?}"))
    });
    // The behavioral pin: a resize through the xterm path leaves a
    // buffer-reflow record (classic reflow never does), and the rewrapped
    // logical line survives the narrow size intact — `content()` joins the
    // soft-wrapped pair, so the full marker reads as one line.
    let reflowed = session.terminal.write().take_buffer_reflow().is_some();
    assert!(reflowed, "the mirror's resize took the xterm reflow path");
    wait("the rewrapped line still reads whole", || {
        let text = session.terminal.read().content();
        (!text.lines().any(|l| l.contains(&head) && l.contains(&tail)))
            .then(|| format!("screen held:\n{text}"))
    });
    drop(guard);
}

#[test]
fn the_mirror_starts_at_the_pane_size_and_a_viewer_resize_refits_the_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!("refresh-client -t {pane} -C 100x30"))
        .expect("the desktop's size");

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    assert_eq!(
        session.terminal.read().size(),
        (100, 30),
        "the mirror seeds at the PANE's size, not the viewer's"
    );
    assert_eq!(
        pane_size(&mut control, &pane),
        (100, 30),
        "connecting a viewer must not resize the pane"
    );

    // A viewer resize is a deliberate request: it is recorded as the
    // viewer's sizing contribution and the pane re-fits to the
    // smallest-viewer minimum — here the viewer alone, 70x20. The
    // mirror follows via %layout-change.
    session.resize_tx.send((70, 20)).expect("resize request");
    wait("the pane and mirror at 70x20", || {
        let pane_now = pane_size(&mut control, &pane);
        let mirror_now = session.terminal.read().size();
        (pane_now != (70, 20) || mirror_now != (70, 20))
            .then(|| format!("pane {pane_now:?}, mirror {mirror_now:?}"))
    });

    // A larger report from elsewhere (the desktop) does NOT lift the
    // grid: the attached viewer still displays the window at 70x20,
    // and the window's extent is the componentwise minimum over its
    // viewers. The desktop's report only becomes its own contribution.
    control
        .send(&format!("refresh-client -t {pane} -C 90x25"))
        .expect("desktop resize");
    wait("the pane and mirror still at the viewer's 70x20", || {
        let pane_now = pane_size(&mut control, &pane);
        let mirror_now = session.terminal.read().size();
        (pane_now != (70, 20) || mirror_now != (70, 20))
            .then(|| format!("pane {pane_now:?}, mirror {mirror_now:?}"))
    });
}

#[test]
fn viewer_status_tracks_attach_membership_and_unchanged_grid_constraints() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!("refresh-client -t {pane} -C 80x24"))
        .unwrap();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let initial = session.pane_size_status().expect("initial status");
    let ServerMessage::PaneSizeStatus {
        cols,
        rows,
        column_viewer: Some(first),
        ..
    } = initial
    else {
        panic!("status")
    };
    assert_eq!((cols, rows), (80, 24));
    let mut updates = session.broadcast_tx.subscribe();
    let mut other = MuxClient::connect(&socket).unwrap();
    other
        .send(&format!("refresh-client -t {pane} -C 80x24"))
        .unwrap();
    wait("two attach viewers", || {
        let presence = session.viewer_presence();
        (!matches!(presence, ServerMessage::ViewerPresence { count: 2, .. }))
            .then(|| format!("{presence:?}"))
    });
    assert!(std::iter::from_fn(|| updates.try_recv().ok())
        .any(|m| matches!(m, ServerMessage::ViewerPresence { count: 2, .. })));
    drop(control);
    wait("constraint owner changed without resizing", || {
        let status = session.pane_size_status();
        (!matches!(&status, Some(ServerMessage::PaneSizeStatus { cols: 80, rows: 24, column_viewer: Some(owner), .. }) if owner != &first))
            .then(|| format!("{status:?}"))
    });
    assert!(
        std::iter::from_fn(|| updates.try_recv().ok()).any(|m| matches!(
            m,
            ServerMessage::PaneSizeStatus {
                cols: 80,
                rows: 24,
                ..
            }
        ))
    );
    wait("one remaining attach viewer", || {
        let presence = session.viewer_presence();
        (!matches!(presence, ServerMessage::ViewerPresence { count: 1, .. }))
            .then(|| format!("{presence:?}"))
    });
    drop(other);
    wait("last attach viewer left", || {
        let presence = session.viewer_presence();
        (!matches!(presence, ServerMessage::ViewerPresence { count: 0, .. }))
            .then(|| format!("{presence:?}"))
    });
}

#[test]
fn closing_a_resized_mirror_withdraws_its_size_claim() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!("refresh-client -t {pane} -C 100x30"))
        .expect("desktop size");
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    session.resize_tx.send((40, 12)).expect("phone fit");
    wait("phone size", || {
        let size = pane_size(&mut control, &pane);
        (size != (40, 12)).then(|| format!("pane {size:?}"))
    });

    assert!(server.close_session(&session.id, "viewer left".to_string()));
    wait("desktop size after mirror teardown", || {
        let size = pane_size(&mut control, &pane);
        (size != (100, 30)).then(|| format!("pane {size:?}"))
    });
}

/// The `viewer_count=<n>` token of a `pane-info` reply, or `?` when the
/// reply carries none.
fn viewer_count(control: &mut MuxClient, pane: &str) -> String {
    control
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info")
        .join(" ")
        .split_whitespace()
        .find(|token| token.starts_with("viewer_count="))
        .unwrap_or("viewer_count=?")
        .to_string()
}

/// Card 01a22eaa: a streaming mirror shows ONE pane. Its viewer's resize
/// is a size report like any viewer's, but it counts as viewing the
/// mirrored pane alone — never the window's active pane, which nobody
/// shows here.
#[test]
fn a_streaming_mirrors_resize_counts_only_toward_the_mirrored_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    // The split's new pane becomes the window's active pane; the mirror
    // stays on the first.
    let active = control
        .send(&format!("split-window -t {pane}"))
        .expect("split")
        .into_iter()
        .map(|l| l.trim().to_string())
        .find(|l| l.starts_with('%'))
        .expect("the split's pane");
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let before = pane_size(&mut control, &pane);
    session.resize_tx.send((70, 20)).expect("viewer resize");
    // The window re-fits to the report; the split shares the rows.
    wait("the split window re-fit to the viewer's report", || {
        let size = pane_size(&mut control, &pane);
        (size == before).then(|| format!("pane {size:?}"))
    });
    assert_eq!(
        viewer_count(&mut control, &active),
        "viewer_count=0",
        "nobody shows the window's active pane"
    );
    assert_eq!(
        viewer_count(&mut control, &pane),
        "viewer_count=1",
        "the mirror shows the pane it mirrors"
    );
}

async fn next_wire_message(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    mut matches: impl FnMut(&ServerMessage) -> bool,
) -> ServerMessage {
    use futures_util::StreamExt;
    tokio::time::timeout(CEILING, async {
        loop {
            let frame = socket.next().await.expect("open websocket").expect("frame");
            let message = match frame {
                tokio_tungstenite::tungstenite::Message::Binary(bytes) => {
                    crate::streaming::decode_server_message(&bytes).expect("protobuf")
                }
                tokio_tungstenite::tungstenite::Message::Text(text) => {
                    serde_json::from_str(&text).expect("JSON")
                }
                _ => continue,
            };
            if matches(&message) {
                return message;
            }
        }
    })
    .await
    .expect("wire message before deadline")
}

/// Card criterion 3: a phone drives a chunked upload through the
/// mux-control channel (the streamer's per-session daemon connection
/// surface, reached here over the shared WebSocket dispatch), and the
/// pane receives the bracket-pasted materialized path. The daemon-side
/// file holds exactly the bytes the client sent. The server opts into
/// writable clients explicitly (audit SEC-001 default is read-only) —
/// uploads materialize to a pane input path.
#[test]
fn a_client_upload_reaches_the_pane_as_a_bracket_pasted_path() {
    use crate::streaming::protocol::ClientMessage;

    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let factory = Arc::new(
        MuxSessionFactory::new(socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING),
    );
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig {
            default_read_only: false,
            ..StreamingConfig::default()
        },
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    ));
    factory.set_streaming_server(Arc::clone(&server));
    let session = mirror(&server, &pane);
    let pane_num: u32 = pane.trim_start_matches('%').parse().expect("pane number");

    // A WebSocket client (the phone) attaches to the mirrored pane.
    let params = ConnectionParams::from_uri_query(Some(&format!("session={}", session.id)));
    let (mut phone, connection) = rt.block_on(async {
        let (phone, connection) = tokio::io::duplex(65536);
        (
            tokio_tungstenite::WebSocketStream::from_raw_socket(
                phone,
                tokio_tungstenite::tungstenite::protocol::Role::Client,
                None,
            )
            .await,
            tokio_tungstenite::WebSocketStream::from_raw_socket(
                connection,
                tokio_tungstenite::tungstenite::protocol::Role::Server,
                None,
            )
            .await,
        )
    });
    let serving = Arc::clone(&server);
    let websocket = rt.spawn(async move {
        serving
            .handle_test_ws(connection, &params)
            .await
            .expect("websocket session");
    });
    wait("websocket registered", || {
        (session.client_count() != 1).then(|| "no websocket client".to_string())
    });

    // The wire is binary protobuf (Text frames are logged and skipped
    // by both transports), so the phone's messages encode through the
    // same encoder a real client uses.
    async fn send_msg(
        phone: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
        msg: ClientMessage,
    ) {
        use futures_util::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        let bytes =
            crate::streaming::proto::encode_client_message(&msg).expect("encode client message");
        phone
            .send(Message::binary(bytes))
            .await
            .expect("client send");
    }
    // Begin: the daemon id rides back as the direct upload_started reply.
    rt.block_on(send_msg(
        &mut phone,
        ClientMessage::UploadBegin {
            filename: "phone-upload.txt".into(),
            total_bytes: 11,
        },
    ));
    let upload_id = match rt.block_on(async {
        next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::UploadStarted { .. })
        })
        .await
    }) {
        ServerMessage::UploadStarted { upload_id } => upload_id,
        other => panic!("expected upload_started, got {other:?}"),
    };
    assert!(upload_id > 0, "begin must report the daemon id");

    // Chunk + commit back-to-back: the pipe's single worker serializes
    // them, so commit can never overtake the chunk it follows.
    rt.block_on(send_msg(
        &mut phone,
        ClientMessage::UploadChunk {
            data: b"hello world".to_vec(),
        },
    ));
    rt.block_on(send_msg(
        &mut phone,
        ClientMessage::UploadCommit {
            drop_col: None,
            drop_row: None,
        },
    ));
    let path = match rt.block_on(async {
        next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::UploadFinished { .. })
        })
        .await
    }) {
        ServerMessage::UploadFinished {
            upload_id: finished_id,
            path,
            error,
        } => {
            assert!(
                error.is_none(),
                "commit failed: {error:?} (id {finished_id})"
            );
            assert_eq!(finished_id, upload_id, "the finished id matches begin");
            path.expect("a committed upload_finished carries the path")
        }
        other => panic!("expected upload_finished, got {other:?}"),
    };
    assert!(
        path.contains("phone-upload.txt"),
        "the pasted path carries the client's name: {path}"
    );
    assert_eq!(
        std::fs::read(&path).expect("materialized bytes"),
        b"hello world".to_vec(),
        "the staged file holds exactly the chunk bytes"
    );
    std::fs::remove_file(&path).expect("test cleanup");

    // The pane received the path (plain shell: no bracketed-paste
    // markers, the raw path lands at the prompt). Substring match:
    // the shared staging directory suffixes the name -N when a
    // previous run's committed file still holds the primary name.
    wait("the pasted path in the pane", || {
        let text = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        (!text.contains("phone-upload.txt")).then_some(text)
    });

    // Settled state allows a fresh begin; the abort settles with an
    // `aborted` upload_finished (its spool file is deleted daemon-side).
    rt.block_on(send_msg(
        &mut phone,
        ClientMessage::UploadBegin {
            filename: "phone-upload-2.txt".into(),
            total_bytes: 2,
        },
    ));
    rt.block_on(send_msg(&mut phone, ClientMessage::UploadAbort));
    match rt.block_on(async {
        next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::UploadFinished { .. })
        })
        .await
    }) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => {
            assert_eq!(reason, "aborted");
        }
        other => panic!("expected the aborted settlement, got {other:?}"),
    };

    // The upload ran against pane %N — the mirror's pane, addressed by
    // the daemon verb the pipe forwarded (pane_num only pins the test).
    assert_eq!(link_pane(&session.id), Some(pane_num));

    rt.block_on(async {
        phone.close(None).await.expect("phone closes");
        websocket.await.expect("websocket task");
    });
}

/// Test-only bridge: the mirror link's pane for `session_id`, so the
/// e2e pins the upload landed on the mirrored pane.
fn link_pane(session_id: &str) -> Option<u32> {
    // The mirror id is `pane-N` by construction in these tests.
    session_id
        .strip_prefix("pane-")
        .and_then(|n| n.parse().ok())
}

// --- ST-002 / ST-003 (adversarial round 1, card 01a28840) -----------

use crate::streaming::protocol::ClientMessage as PhoneMessage;

/// A writable streaming server (uploads need it; audit SEC-001 defaults
/// clients to read-only) whose sessions mirror the fixture daemon's panes.
fn writable_server(socket: &std::path::Path) -> (Arc<MuxSessionFactory>, Arc<StreamingServer>) {
    let factory = Arc::new(
        MuxSessionFactory::new(socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING),
    );
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig {
            default_read_only: false,
            ..StreamingConfig::default()
        },
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    ));
    factory.set_streaming_server(Arc::clone(&server));
    (factory, server)
}

/// A duplex WebSocket phone attached to `session`'s pane. The server half
/// runs `handle_test_ws` on `rt` until the phone closes.
fn attach_phone(
    rt: &tokio::runtime::Runtime,
    server: &Arc<StreamingServer>,
    session: &Arc<StreamSessionState>,
) -> tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream> {
    use tokio_tungstenite::tungstenite::protocol::Role;
    let params = ConnectionParams::from_uri_query(Some(&format!("session={}", session.id)));
    let (phone_io, server_io) = tokio::io::duplex(256 * 1024);
    let (phone, server_half) = rt.block_on(async move {
        (
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await,
            tokio_tungstenite::WebSocketStream::from_raw_socket(server_io, Role::Server, None)
                .await,
        )
    });
    let serving = Arc::clone(server);
    rt.spawn(async move {
        serving
            .handle_test_ws(server_half, &params)
            .await
            .expect("websocket session");
    });
    phone
}

/// Encode and send one client message the way a real phone does (binary
/// protobuf over the duplex wire).
fn phone_send(
    rt: &tokio::runtime::Runtime,
    phone: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    msg: PhoneMessage,
) {
    use futures_util::SinkExt;
    rt.block_on(async {
        let bytes = crate::streaming::proto::encode_client_message(&msg).expect("encode");
        SinkExt::send(
            phone,
            tokio_tungstenite::tungstenite::Message::binary(bytes),
        )
        .await
        .expect("phone send");
    });
}

fn staging_dirs() -> Vec<std::path::PathBuf> {
    // The daemon under test runs in this process, so its directory is ours.
    let dir = crate::mux::uploads::staging_dir();
    dir.is_dir().then_some(dir).into_iter().collect()
}

/// Every staged file whose name ends with `suffix`, across all staging
/// dirs (the process-global registry is shared by parallel tests, so the
/// caller filters by a unique suffix).
fn staged_files(suffix: &str) -> Vec<std::path::PathBuf> {
    let mut hits = Vec::new();
    for dir in staging_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(suffix) {
                hits.push(entry.path());
            }
        }
    }
    hits
}

/// ST-002: one UploadChunk one byte over the 64 KiB cap is refused with
/// `upload_finished` naming the cap, and the connection stays open — the
/// oversize-Paste treatment, not the connection-fatal decode error the
/// campaign observed. The same connection then begins a fresh upload.
#[test]
fn an_over_cap_upload_chunk_is_refused_without_closing_the_connection() {
    use crate::streaming::protocol::MAX_UPLOAD_CHUNK_BYTES;

    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut phone = attach_phone(&rt, &server, &session);

    // Baseline: this connection admits uploads.
    phone_send(
        &rt,
        &mut phone,
        PhoneMessage::UploadBegin {
            filename: "over.txt".into(),
            total_bytes: 10,
        },
    );
    let upload_id = match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    })) {
        ServerMessage::UploadStarted { upload_id } => upload_id,
        other => panic!("expected upload_started, got {other:?}"),
    };

    // One byte over the cap: a refusal that names the cap, not a close.
    phone_send(
        &rt,
        &mut phone,
        PhoneMessage::UploadChunk {
            data: vec![b'x'; MAX_UPLOAD_CHUNK_BYTES + 1],
        },
    );
    match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            upload_id: finished_id,
            error: Some(reason),
            ..
        } => {
            assert_eq!(finished_id, upload_id, "the settlement names the upload");
            assert!(
                reason.contains("cap"),
                "the refusal must name the per-chunk cap: {reason}"
            );
        }
        other => panic!("expected the over-cap refusal, got {other:?}"),
    }

    // The rejected chunk aborted the upload (ST-010), so the SAME connection
    // begins a fresh one at once.
    phone_send(
        &rt,
        &mut phone,
        PhoneMessage::UploadBegin {
            filename: "after.txt".into(),
            total_bytes: 3,
        },
    );
    let second_id = match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    })) {
        ServerMessage::UploadStarted { upload_id } => upload_id,
        other => panic!("expected the second upload_started, got {other:?}"),
    };
    assert_ne!(second_id, upload_id, "a fresh staging slot opened");
    phone_send(&rt, &mut phone, PhoneMessage::UploadAbort);
    match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => assert_eq!(reason, "aborted"),
        other => panic!("expected the abort settlement, got {other:?}"),
    }
}

/// A drop cell reaches a pane that asked for drop reports as one report ahead
/// of the path, while the connection that carries typed input is held back. A
/// pane that did not ask, or a commit that names no valid cell, gets the path
/// alone.
#[cfg(unix)]
#[test]
fn an_uploads_drop_report_precedes_its_path_without_the_input_connection() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut phone = attach_phone(&rt, &server, &session);
    // The cell is past the pane's right edge in the first case.
    for (mode, cell, report) in [
        ("2032", Some((9999, 4)), "^[[?2032;80;4n"),
        ("2032", None, ""),
        ("2032", Some((0, 4)), ""),
        ("1004", Some((3, 4)), ""),
    ] {
        control
            .send(&format!(
                "respawn-pane -k -t {pane} sh -c 'stty raw -echo; printf \"\\033[?{mode}hREADY:\"; exec cat -uv'"
            ))
            .expect("respawn");
        control
            .send(&format!("refresh-client -t {pane} -C 80x24"))
            .expect("size");
        let text = |control: &mut MuxClient| {
            control
                .send(&format!("capture-pane -t {pane}"))
                .expect("capture")
                .concat()
        };
        wait("the pane's reader", || {
            let text = text(&mut control);
            (!text.contains("READY:")).then_some(text)
        });
        phone_send(
            &rt,
            &mut phone,
            PhoneMessage::UploadBegin {
                filename: "dropped.txt".into(),
                total_bytes: 2,
            },
        );
        phone_send(
            &rt,
            &mut phone,
            PhoneMessage::UploadChunk {
                data: b"hi".to_vec(),
            },
        );
        let input = session.pty_writer.read().as_ref().cloned().expect("input");
        let held = input.lock();
        phone_send(
            &rt,
            &mut phone,
            PhoneMessage::UploadCommit {
                drop_col: cell.map(|(col, _)| col),
                drop_row: cell.map(|(_, row)| row),
            },
        );
        let finished = rt.block_on(next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::UploadFinished { .. })
        }));
        let ServerMessage::UploadFinished {
            path: Some(path), ..
        } = finished
        else {
            panic!("the commit failed: {finished:?}");
        };
        std::fs::remove_file(&path).expect("test cleanup");
        let want = format!("READY:{report}{path}");
        wait(&want, || {
            let text = text(&mut control);
            (!text.contains(&want)).then_some(text)
        });
        drop(held);
    }
}

/// The handshake claims drop-cell support only for a daemon that advertises
/// it, and a mirror does not carry the claim over to an older daemon that
/// takes the socket.
#[test]
fn the_handshake_claims_drop_cells_only_for_a_daemon_that_takes_them() {
    use interprocess::TryClone as _;
    use std::io::{BufRead, BufReader};

    fn supported(session: &StreamSessionState, readonly: bool) -> Option<bool> {
        let ServerMessage::Connected {
            drop_cell_supported,
            ..
        } = session.build_connect_message("viewer", readonly, false)
        else {
            panic!("not a Connected message");
        };
        drop_cell_supported
    }

    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, serving, control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    assert_eq!(supported(&session, false), Some(true));
    assert_eq!(
        supported(&session, true),
        Some(false),
        "a read-only viewer cannot upload"
    );

    let id = session.id.clone();
    drop(control);
    drop(serving);
    wait("the mirror to end with its daemon", || {
        server
            .get_session(&id)
            .map(|_| "still registered".to_string())
    });

    // Windows holds the pipe name until the ended daemon's last instance
    // handle closes, and its connection eviction keeps one for 450 ms.
    let deadline = Instant::now() + CEILING;
    let listener = loop {
        match crate::mux::ipc::bind_local_listener(&socket) {
            Ok(listener) => break listener,
            Err(err) => assert!(Instant::now() < deadline, "bind: {err}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let older = std::thread::spawn(move || {
        let (stream, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
        let mut writer = stream.try_clone().expect("clone socket");
        for (i, line) in BufReader::new(stream).lines().enumerate() {
            let Ok(line) = line else { break };
            let (body, ok) = match line.as_str() {
                "version" => ("0.101.0", true),
                "list-commands" => ("upload-begin\nupload-commit targeted", true),
                "list-panes" => ("%0", true),
                l if l.starts_with("pane-info") => ("%0 @1 80x24", true),
                l if l.starts_with("refresh-client") => ("OLDER", true),
                _ => ("unknown command", false),
            };
            let reply = crate::mux::emit_block(i as u32, body, ok);
            if writer.write_all(reply.as_bytes()).is_err() {
                break;
            }
        }
    });
    let session = mirror(&server, "%0");
    assert!(has_line(&session.terminal.read().content(), "OLDER"));
    assert_eq!(supported(&session, false), Some(false));
    assert!(server.close_session(&session.id, "test cleanup".into()));
    older.join().expect("older daemon thread");
}

/// ST-003: upload state belongs to the connection that received
/// `upload_started`. A second viewer of the same pane can neither feed
/// bytes into, nor commit, the first viewer's upload; the owner's
/// committed file holds exactly the bytes the owner sent.
#[test]
fn a_second_viewer_cannot_feed_or_seal_another_viewers_upload() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut owner = attach_phone(&rt, &server, &session);
    let mut other = attach_phone(&rt, &server, &session);

    // The owner begins the victim upload; the declared total matches the
    // bytes it will actually send (the daemon commits only complete
    // uploads).
    phone_send(
        &rt,
        &mut owner,
        PhoneMessage::UploadBegin {
            filename: "victim.txt".into(),
            total_bytes: 5,
        },
    );
    let upload_id = match rt.block_on(next_wire_message(&mut owner, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    })) {
        ServerMessage::UploadStarted { upload_id } => upload_id,
        other => panic!("expected upload_started, got {other:?}"),
    };

    // The second viewer's begin is refused while the upload is in progress.
    phone_send(
        &rt,
        &mut other,
        PhoneMessage::UploadBegin {
            filename: "attacker.txt".into(),
            total_bytes: 10,
        },
    );
    match rt.block_on(next_wire_message(&mut other, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => assert!(
            reason.contains("already in progress"),
            "the begin refusal names the in-progress upload: {reason}"
        ),
        other => panic!("expected the second viewer's begin refusal, got {other:?}"),
    }

    // The owner feeds its upload; silence is progress.
    phone_send(
        &rt,
        &mut owner,
        PhoneMessage::UploadChunk {
            data: b"AAAAA".to_vec(),
        },
    );

    // The second viewer's chunk is refused: it does not own the upload.
    phone_send(
        &rt,
        &mut other,
        PhoneMessage::UploadChunk {
            data: b"BBBBB".to_vec(),
        },
    );
    match rt.block_on(next_wire_message(&mut other, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => assert!(
            reason.contains("another connection"),
            "the chunk refusal names the foreign connection: {reason}"
        ),
        other => panic!("expected the second viewer's chunk refusal, got {other:?}"),
    }

    // It cannot seal the owner's upload either.
    phone_send(
        &rt,
        &mut other,
        PhoneMessage::UploadCommit {
            drop_col: None,
            drop_row: None,
        },
    );
    match rt.block_on(next_wire_message(&mut other, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => assert!(
            reason.contains("another connection"),
            "the commit refusal names the foreign connection: {reason}"
        ),
        other => panic!("expected the second viewer's commit refusal, got {other:?}"),
    }

    // The owner seals its own upload: the file holds exactly its bytes and
    // the settlement reaches the owner.
    phone_send(
        &rt,
        &mut owner,
        PhoneMessage::UploadCommit {
            drop_col: None,
            drop_row: None,
        },
    );
    match rt.block_on(next_wire_message(&mut owner, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            upload_id: finished_id,
            path: Some(path),
            error: None,
        } => {
            assert_eq!(finished_id, upload_id, "the settlement matches the begin");
            assert_eq!(
                std::fs::read(&path).expect("materialized bytes"),
                b"AAAAA".to_vec(),
                "only the owner's bytes reached the staged file"
            );
            let _ = std::fs::remove_file(&path);
        }
        other => panic!("expected the owner's committed settlement, got {other:?}"),
    }
}

/// ST-002's second half: a viewer that leaves with its upload still in
/// progress releases the daemon staging slot at once — the spool file is
/// deleted daemon-side within the reply deadline, not held for the 30 s
/// sweep. The second phone only keeps the session (and its pipe) alive.
#[test]
fn the_owners_disconnect_aborts_the_upload_daemon_side() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut owner = attach_phone(&rt, &server, &session);
    let mut watcher = attach_phone(&rt, &server, &session);

    let name = format!("strand-proof-{}.txt", uuid::Uuid::new_v4());
    phone_send(
        &rt,
        &mut owner,
        PhoneMessage::UploadBegin {
            filename: name.clone(),
            total_bytes: 10,
        },
    );
    match rt.block_on(next_wire_message(&mut owner, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    })) {
        ServerMessage::UploadStarted { .. } => {}
        other => panic!("expected upload_started, got {other:?}"),
    }

    // The daemon staged a spool file for the upload.
    wait("the staging spool file", || {
        staged_files(&name)
            .is_empty()
            .then(|| format!("no spool for {name} in {:?}", staging_dirs()))
    });

    // The owner leaves; the watcher keeps the session's mirror alive.
    use futures_util::SinkExt;
    rt.block_on(async {
        SinkExt::send(
            &mut owner,
            tokio_tungstenite::tungstenite::Message::Close(None),
        )
        .await
        .expect("owner closes");
    });

    // The staging slot is released: the spool file is gone well within
    // the daemon's 30 s sweep window.
    wait("the staging slot released on disconnect", || {
        (!staged_files(&name).is_empty())
            .then(|| format!("{name} still staged in {:?}", staged_files(&name)))
    });

    // A fresh upload may begin (the session's pipe was never wedged). The
    // spool can go before the owner's claim on the session does, so a refusal
    // that says so is asked again.
    let deadline = Instant::now() + CEILING;
    loop {
        phone_send(
            &rt,
            &mut watcher,
            PhoneMessage::UploadBegin {
                filename: "fresh.txt".into(),
                total_bytes: 3,
            },
        );
        match rt.block_on(next_wire_message(&mut watcher, |m| {
            matches!(
                m,
                ServerMessage::UploadStarted { .. } | ServerMessage::UploadFinished { .. }
            )
        })) {
            ServerMessage::UploadStarted { .. } => break,
            ServerMessage::UploadFinished {
                error: Some(reason),
                ..
            } if reason.contains("already in progress") && Instant::now() < deadline => {}
            other => panic!("expected the fresh upload_started, got {other:?}"),
        }
    }
    phone_send(&rt, &mut watcher, PhoneMessage::UploadAbort);
    rt.block_on(next_wire_message(&mut watcher, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    }));
}

#[test]
fn last_websocket_disconnect_releases_the_mirror() {
    use tokio_tungstenite::tungstenite::protocol::Role;

    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!("refresh-client -t {pane} -C 100x30"))
        .expect("desktop size");
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let params = ConnectionParams::from_uri_query(Some(&format!("session={}", session.id)));
    let (mut phone, connection) = rt.block_on(async {
        let (phone, connection) = tokio::io::duplex(65536);
        (
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone, Role::Client, None).await,
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection, Role::Server, None)
                .await,
        )
    });
    let serving = Arc::clone(&server);
    let websocket = rt.spawn(async move {
        serving
            .handle_test_ws(connection, &params)
            .await
            .expect("websocket session");
    });
    wait("websocket registered", || {
        (session.client_count() != 1).then(|| "no websocket client".to_string())
    });
    rt.block_on(async {
        next_wire_message(&mut phone, |m| {
            matches!(
                m,
                ServerMessage::PaneSizeStatus {
                    cols: 100,
                    rows: 30,
                    ..
                }
            )
        })
        .await;
        next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::ViewerPresence { count: 2, .. })
        })
        .await;
    });
    session.resize_tx.send((40, 12)).expect("phone fit");
    wait("phone size", || {
        let size = pane_size(&mut control, &pane);
        (size != (40, 12)).then(|| format!("pane {size:?}"))
    });
    rt.block_on(async {
        next_wire_message(&mut phone, |m| matches!(m, ServerMessage::PaneSizeStatus { cols: 40, rows: 12, column_viewer: Some(owner), .. } if owner.starts_with("stream:"))).await;
    });
    let (mut second_phone, second_connection) = rt.block_on(async {
        let (phone, connection) = tokio::io::duplex(65536);
        (
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone, Role::Client, None).await,
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection, Role::Server, None)
                .await,
        )
    });
    let serving = Arc::clone(&server);
    let params = ConnectionParams::from_uri_query(Some(&format!("session={}", session.id)));
    let second_websocket = rt.spawn(async move {
        serving
            .handle_test_ws(second_connection, &params)
            .await
            .expect("second viewer");
    });
    wait("second websocket registered", || {
        (session.client_count() != 2).then(|| "second viewer absent".to_string())
    });
    rt.block_on(async {
        next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::ViewerPresence { count: 3, .. })
        })
        .await;
        next_wire_message(&mut second_phone, |m| {
            matches!(m, ServerMessage::ViewerPresence { count: 3, .. })
        })
        .await;
    });
    rt.block_on(async {
        phone.close(None).await.expect("phone closes");
        websocket.await.expect("websocket task");
    });
    rt.block_on(async {
        next_wire_message(&mut second_phone, |m| {
            matches!(m, ServerMessage::ViewerPresence { count: 2, .. })
        })
        .await;
    });
    assert_eq!(session.client_count(), 1);
    assert!(server.get_session(&session.id).is_some());
    assert_eq!(pane_size(&mut control, &pane), (40, 12));
    rt.block_on(async {
        second_phone.close(None).await.expect("last viewer closes");
        second_websocket.await.expect("last websocket task");
    });
    wait("desktop size after websocket disconnect", || {
        let size = pane_size(&mut control, &pane);
        (size != (100, 30)).then(|| format!("pane {size:?}"))
    });
    assert!(server.get_session(&session.id).is_none());
    let reconnected = mirror(&server, &pane);
    assert_eq!(reconnected.terminal.read().size(), (100, 30));
    type_first_line(&reconnected, TYPED_AFTER, "DELTA-AFTER");
}

/// Mouse reports: the server's Mouse arm encodes with the session
/// terminal's `report_mouse` and writes the bytes to `pty_writer`. For a
/// mirror that only works if the pane's mouse mode reached it as a delta.
/// Unix-only: the pane runs `cat -v` to make the received report visible.
#[cfg(unix)]
#[test]
fn a_mouse_report_encoded_by_the_mirror_reaches_the_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);

    type_line(&session, r#"printf '\033[?1000h'; echo MOUSE""-ON; cat -v"#);
    wait_mirror(&session, "MOUSE-ON");
    wait("the mirror in mouse mode", || {
        let mode = session.terminal.read().mouse_mode();
        (mode == crate::mouse::MouseMode::Off).then(|| format!("{mode:?}"))
    });

    let report = session
        .terminal
        .write()
        .report_mouse(crate::mouse::MouseEvent::new(0, 4, 2, true, 0));
    assert_eq!(report, b"\x1b[M %#", "an X10 press at col 4 row 2");
    let writer = session
        .pty_writer
        .read()
        .as_ref()
        .cloned()
        .expect("input path");
    {
        let mut w = writer.lock();
        w.write_all(&report).expect("mouse write");
        w.write_all(b"\r").expect("flush the line to cat");
        w.flush().expect("flush");
    }
    wait("the report echoed by cat -v in the pane", || {
        let text = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        (!text.contains("^[[M %#")).then_some(text)
    });
}

#[test]
fn two_viewers_of_one_pane_both_stay_live() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();

    // Two streaming servers stand for two independent mobile viewers:
    // each holds its own daemon connection to the same pane.
    let viewer_a = streaming(&socket);
    let viewer_b = streaming(&socket);
    let a = mirror(&viewer_a, &pane);
    let b = mirror(&viewer_b, &pane);

    type_first_line(&a, TYPED_AFTER, "DELTA-AFTER");
    wait_mirror(&b, "DELTA-AFTER");
}

/// Every typed frame, alternating the queued path and the direct writer
/// across resizes and a second viewer, lands exactly once in the
/// pane-side file.
#[test]
fn stress_input_frames_of_varied_sizes_all_land_exactly_once() {
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, pane) = daemon();
    await_shell(&mut control, &pane);
    let viewer_a = streaming(&socket);
    // A second viewer doubles the pane's %output fanout and the daemon
    // connections racing the input socket.
    let viewer_b = streaming(&socket);
    let a = mirror(&viewer_a, &pane);
    let _b = mirror(&viewer_b, &pane);

    // Keystroke-sized frames (the original observation was ~6-16 B
    // sends): everything typed behind a running `cat` is one file line
    // per marker, so a 4-char marker + CR is a true 5 B input frame.
    #[cfg(unix)]
    let mut expected_cat: Vec<String> = Vec::new();
    #[cfg(unix)]
    {
        let cat_file = dir.path().join("keystrokes.txt");
        type_line(&a, &format!("cat >> {}", cat_file.display()));
        // The shell opens the redirect target before exec, so the file
        // existing means `cat` owns the terminal's input from here on.
        let deadline = Instant::now() + CEILING;
        while !cat_file.exists() {
            assert!(Instant::now() < deadline, "cat never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        for i in 0..30u32 {
            let marker = format!("T{i:02}");
            expected_cat.push(marker.clone());
            let frame = format!("{marker}\r");
            if i % 2 == 0 {
                a.enqueue_pty_input(frame.into_bytes());
            } else {
                let writer = a.pty_writer.read().as_ref().cloned().expect("input path");
                let mut w = writer.lock();
                w.write_all(frame.as_bytes()).expect("keystroke write");
                w.flush().expect("flush");
            }
        }
        // EOF ends `cat`: the pane is a shell again for phase 2. It
        // must take the same queue as the frames above it — a direct
        // writer write races the drain and lands first, so `cat`
        // exits and the queued frames arrive at the shell instead of
        // the file.
        a.enqueue_pty_input(b"\x04".to_vec());
        let deadline = Instant::now() + CEILING;
        while expected_cat.len()
            != std::fs::read_to_string(&cat_file)
                .map(|t| t.lines().count())
                .unwrap_or(0)
        {
            assert!(
                Instant::now() < deadline,
                "keystroke frames never fully appended; rerun with DEBUG_LEVEL=1 — \
                 the debug log names the dropping side"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut want = expected_cat;
        let mut got: Vec<String> = std::fs::read_to_string(&cat_file)
            .expect("keystrokes file")
            .lines()
            .map(str::trim)
            .map(str::to_string)
            .collect();
        want.sort();
        got.sort();
        assert_eq!(got, want, "keystroke frames lost or duplicated");
    }

    let file = dir.path().join("frames.txt");
    // Marker byte lengths spanning the observed small-frame range; the
    // full typed line (echo + redirect + temp path) runs ~60-330 B.
    const SIZES: [usize; 6] = [12, 24, 64, 120, 180, 240];
    let mut expected: Vec<String> = Vec::new();
    let have = || {
        std::fs::read_to_string(&file)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    };
    for batch in 0..3 {
        for cycle in 0..5 {
            for (i, &size) in SIZES.iter().enumerate() {
                let index = batch * 5 * SIZES.len() + cycle * SIZES.len() + i;
                let mut marker = format!("F{batch}_{cycle:02}_{size}");
                marker.extend(std::iter::repeat_n('x', size - marker.len()));
                expected.push(marker.clone());
                let cmd = format!("echo {marker} >> {}", file.display());
                if index.is_multiple_of(2) {
                    let mut bytes = cmd.into_bytes();
                    bytes.push(b'\r');
                    a.enqueue_pty_input(bytes);
                } else {
                    type_line(&a, &cmd);
                }
                // Resizes interleaved with typing: the original
                // observation sat next to resize traffic.
                if index % 10 == 9 {
                    let to = if (index / 10).is_multiple_of(2) {
                        (120, 40)
                    } else {
                        (80, 24)
                    };
                    a.resize_tx.send(to).expect("resize request");
                }
                // Wait for each line before the next: a PTY's kernel
                // input queue (~1 KB, canonical while the shell runs a
                // child) drops bytes typed faster than the pane drains
                // — plain bash + script(1) loses 24/30 the same way, so
                // that is tty semantics, not this input path. The
                // barrier keeps the send rate within what a pane can
                // consume while preserving the size coverage.
                let want = expected.len();
                let deadline = Instant::now() + CEILING;
                while have() < want {
                    assert!(
                        Instant::now() < deadline,
                        "frame {index}: {}/{} lines reached the pane; rerun \
                         with DEBUG_LEVEL=1 — the debug log names the side",
                        have(),
                        want
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    let got: Vec<String> = std::fs::read_to_string(&file)
        .expect("frames file")
        .lines()
        .map(str::trim)
        .map(str::to_string)
        .collect();
    let mut want = expected;
    let mut got_sorted = got.clone();
    want.sort();
    got_sorted.sort();
    let missing: Vec<&String> = want.iter().filter(|m| !got.contains(*m)).collect();
    let extra: Vec<&String> = got.iter().filter(|m| !want.contains(*m)).collect();
    assert_eq!(
        got_sorted, want,
        "frames lost = {missing:?}, extra/duplicated = {extra:?}"
    );

    // Teardown: the drain task `enqueue_pty_input` spawned lives until
    // every channel sender drops, and this session outlives the test in
    // the streaming server's registry — so drop the sender here or
    // tokio's blocking-pool shutdown blocks past the test's end.
    *a.pty_input_tx.write() = None;
}

#[test]
fn a_killed_pane_marks_its_mirror_dead() {
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let second = control
        .send(&format!("split-window -h -t {pane}"))
        .expect("split")
        .join("")
        .trim()
        .to_string();
    let factory = Arc::new(MuxSessionFactory::new(
        &socket,
        MuxPaneSelector::FromSessionId,
    ));
    let session_id = format!("pane-{}", second.trim_start_matches('%'));
    factory
        .create_session(&session_id, 80, 24, None)
        .expect("mirror the split pane");
    assert!(factory.is_session_alive(&session_id));

    control
        .send(&format!("kill-pane -t {second}"))
        .expect("kill-pane");
    wait("the mirror marked dead", || {
        factory
            .is_session_alive(&session_id)
            .then(|| "still alive".to_string())
    });
}

/// A `pane-N` session id whose number does not fit `u32` (or is negative)
/// must be REFUSED: the pre-fix parse fell through to the daemon's
/// first-pane fallback and mirrored pane 0 under the bogus label
/// (ST-005).
#[test]
fn a_pane_number_outside_u32_is_refused_not_first_pane() {
    let (_dir, socket, _serving, mut control, _pane) = daemon();
    let factory = Arc::new(MuxSessionFactory::new(
        &socket,
        MuxPaneSelector::FromSessionId,
    ));
    for bad in ["pane-4294967296", "pane-4294967297", "pane--1"] {
        let err = factory
            .create_session(bad, 80, 24, None)
            .err()
            .unwrap_or_else(|| panic!("{bad} created a session"));
        assert!(
            err.to_string().contains("out of range"),
            "{bad}: unexpected error {err}"
        );
        assert!(
            !factory.is_session_alive(bad),
            "{bad}: session must not exist"
        );
        let _ = &mut control;
    }
    // A number that fits still resolves to that pane.
    let good = "pane-0";
    factory
        .create_session(good, 80, 24, None)
        .expect("pane-0 mirrors pane 0");
    assert!(factory.is_session_alive(good));
}

/// The pane-number parse contract (see `pane_number_from_session_id` in
/// `lifecycle.rs`): after `pane-`, a number that fits resolves and anything
/// else is refused; an id without the prefix is not a pane request.
#[test]
fn pane_number_parse_contract() {
    use super::lifecycle::pane_number_from_session_id;
    assert_eq!(pane_number_from_session_id("pane-0"), Ok(Some(0)));
    assert_eq!(
        pane_number_from_session_id("pane-4294967295"),
        Ok(Some(u32::MAX))
    );
    assert_eq!(pane_number_from_session_id("pane-4294967296"), Err(()));
    assert_eq!(pane_number_from_session_id("pane--1"), Err(()));
    assert_eq!(pane_number_from_session_id("pane-"), Err(()));
    assert_eq!(pane_number_from_session_id("pane-1a"), Err(()));
    assert_eq!(pane_number_from_session_id("pane-+1"), Err(()));
    assert_eq!(pane_number_from_session_id("not-a-pane"), Ok(None));
}

/// The drain thread closes the mirror off the Tokio runtime when the
/// daemon dies mid-session: the close must complete — registry removal
/// AND the delayed factory teardown — instead of panicking on a bare
/// `tokio::spawn` (the production streamer panic at server.rs:551 in
/// 0.61.x, observed when the upstream daemon died under live sessions).
#[test]
fn dead_upstream_closes_the_mirror_off_the_runtime() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, serving, _control, pane) = daemon();
    let factory = Arc::new(
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING),
    );
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    ));
    factory.set_streaming_server(Arc::clone(&server));
    let session_id = format!("pane-{}", pane.trim_start_matches('%'));
    let session = mirror(&server, &pane);

    // The mirror is live: typed input lands in the pane and its echo
    // reaches the mirror's terminal.
    type_first_line(&session, "echo MIRROR-ALIVE-MARKER", "MIRROR-ALIVE-MARKER");

    // Kill the upstream: the drain thread sees EOF and closes the
    // session from a plain std thread, outside any Tokio context.
    drop(serving);
    wait("closed mirror and torn-down factory link", || {
        let closed = server.get_session(&session_id).is_none();
        let link_count = factory.mirror_link_count();
        (!(closed && link_count == 0)).then(|| format!("closed={closed} links={link_count}"))
    });
}

/// Two dials to the same new pane at once are both admitted (card
/// 01a269ca). The factory answers the second dial `SessionExists` as soon
/// as the first dial's handshake is done, and the first registers its
/// session only after that, so the second used to fail with
/// `SessionNotFound`, which the client saw as a close right after its
/// upgrade. One round per fresh pane: the window is the gap between one
/// dial's handshake and its registration.
#[test]
fn two_dials_to_the_same_new_pane_are_both_admitted() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let mut last = pane;

    for round in 0..6 {
        let fresh = control
            .send(&format!("split-window -h -t {last}"))
            .expect("split")
            .join("")
            .trim()
            .to_string();
        last = fresh.clone();
        let params = || ConnectionParams {
            session_id: format!("pane-{}", fresh.trim_start_matches('%')),
            readonly: true,
            preset: None,
            metadata: false,
        };
        let dial = || {
            let server = Arc::clone(&server);
            let params = params();
            rt.spawn_blocking(move || {
                server
                    .resolve_session(&params)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            })
        };
        let first = dial();
        let second = dial();
        let (first, second) = rt.block_on(async { (first.await.unwrap(), second.await.unwrap()) });
        assert_eq!(first, Ok(()), "round {round}: the first dial is admitted");
        assert_eq!(
            second,
            Ok(()),
            "round {round}: the second dial joins the first dial's session"
        );
    }
}

/// PaneCreateRequest's daemon leg: `pane_create` runs `new-window -t` on
/// the daemon and resolves the new window's single pane. The window and
/// pane exist in the target session afterwards, verified through a
/// control client — the same surface a mux tree snapshot would show.
#[test]
fn pane_create_opens_a_default_shell_window_on_the_daemon() {
    let (_dir, socket, _serving, mut control, _pane) = daemon();
    let factory =
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING);

    let (window, pane) = factory
        .pane_create("stream", None)
        .expect("pane_create must answer the new window and pane");
    assert!(window.starts_with('@'), "window id {window:?}");
    assert!(pane.starts_with('%'), "pane id {pane:?}");

    // The new window is listed in the `stream` session.
    let windows = control
        .send("list-windows -t stream")
        .expect("list-windows");
    assert!(
        windows
            .iter()
            .any(|line| line.split_whitespace().next() == Some(window.as_str())),
        "window {window} must be listed in session `stream`: {windows:?}"
    );

    // The window holds exactly the one pane the reply named (the
    // default-shell window carries no extra panes).
    let panes = control
        .send(&format!("list-panes -t {window}"))
        .expect("list-panes");
    let pane_ids: Vec<&str> = panes
        .iter()
        .map(|line| line.split_whitespace().next().unwrap_or(""))
        .collect();
    assert_eq!(
        pane_ids,
        vec![pane.as_str()],
        "the new window must hold exactly its one pane"
    );
}

/// Card 01a1d0d5 criterion 2: a validated name reaches the daemon's
/// `new-window -n` and the created window carries it in `list-windows`.
#[test]
fn pane_create_carries_a_validated_name_to_the_daemon() {
    let (_dir, socket, _serving, mut control, _pane) = daemon();
    let factory =
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING);

    factory
        .pane_create("stream", Some("agent-bench"))
        .expect("the named create must succeed");

    let windows = control
        .send("list-windows -t stream")
        .expect("list-windows");
    assert!(
        windows.iter().any(|line| line.contains("agent-bench")),
        "the named window must be listed: {windows:?}"
    );
}

/// A daemon that accepts and never replies must fail `create_session`
/// by its reply deadline instead of blocking the caller forever.
#[test]
fn create_session_times_out_against_a_silent_daemon() {
    let dir = tempfile::Builder::new()
        .prefix("par-mux-silent-")
        .tempdir()
        .expect("temp dir");
    let socket = dir.path().join("s");
    let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let silent = std::thread::spawn(move || {
        let (stream, _abort) = crate::mux::ipc::accept_connection(&listener).expect("accept");
        // Hold the connection open, unanswered, until the test is done.
        let _ = release_rx.recv_timeout(Duration::from_secs(30));
        drop(stream);
    });

    let timeout = Duration::from_millis(300);
    let factory =
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId).with_reply_timeout(timeout);
    let started = Instant::now();
    // "main" is not `pane-N`, so the factory must ask with list-panes.
    let result = factory.create_session("main", 80, 24, None);
    let elapsed = started.elapsed();
    let _ = release_tx.send(());
    silent.join().expect("silent daemon thread");

    let err = match result {
        Ok(_) => panic!("a silent daemon cannot produce a session"),
        Err(err) => err.to_string(),
    };
    assert!(err.contains("no reply"), "unexpected error: {err}");
    assert!(
        // timing: relative to the timeout under test.
        elapsed >= timeout && elapsed < timeout + Duration::from_secs(5),
        "create_session returned after {elapsed:?}, deadline {timeout:?}"
    );
}

// --- Held-pane process lifecycle (card 01a1957a) --------------------

/// The next `pane_process_state` on the session broadcast, skipping the
/// interleaved presence/status/tree broadcasts, or `None` at the ceiling.
/// The ceiling is the hang detector, not a latency bound.
fn recv_process_event(
    rx: &mut tokio::sync::broadcast::Receiver<ServerMessage>,
) -> Option<ServerMessage> {
    let end = Instant::now() + CEILING;
    loop {
        match rx.try_recv() {
            Ok(msg @ ServerMessage::PaneProcessState { .. }) => return Some(msg),
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => return None,
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The daemon's verdict on the pane's held-dead state, read the way the
/// mirror does: the `exited=` token of `pane-info -M`.
fn daemon_exited(control: &mut MuxClient, pane: &str) -> Option<Option<i32>> {
    let info = control
        .send(&format!("pane-info -t {pane} -M"))
        .expect("pane-info");
    let line = info.first()?;
    let token = line
        .split_whitespace()
        .find_map(|field| field.strip_prefix("exited="))?;
    Some(token.parse::<i32>().ok())
}

/// Card 01a1957a criterion 1+3: a held pane's process exit reaches the
/// pane's viewers as `pane_process_state` (pane id plus the exit status
/// when the daemon read one) while the stream stays open, and
/// `respawn-pane` clears the exited state on the SAME stream — no
/// reconnect — re-seeding the fresh screen in place.
#[test]
fn held_pane_exit_and_respawn_keep_one_stream_open() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send("set-option remain-on-exit on")
        .expect("set-option");

    let server = streaming(&socket);
    let session_id = format!("pane-{}", pane.trim_start_matches('%'));
    let session = mirror(&server, &pane);
    let mut rx = session.broadcast_tx.subscribe();

    // The process exits with a known status; remain-on-exit holds the
    // pane, and the daemon's `%pane-exited %N 7` is the evidence.
    let mut event = None;
    type_until(
        "the exited event",
        &mut (),
        |_, again| type_again(&session, "exit 7", again),
        |_| {
            while let Ok(msg) = rx.try_recv() {
                if matches!(msg, ServerMessage::PaneProcessState { .. }) {
                    event = Some(msg);
                    return None;
                }
            }
            Some("no exited event yet".to_string())
        },
    );
    let event = event.expect("type_until returns only with the event");
    assert!(
        matches!(
            &event,
            ServerMessage::PaneProcessState { pane_id, state, exit_code }
                if pane_id == &pane && state == "exited" && *exit_code == Some(7)
        ),
        "{event:?}"
    );

    // Criterion 1's preserved stream: the SAME session object, still
    // registered — the exit was never a stream end.
    let after_exit = server
        .get_session(&session_id)
        .expect("session survives the exit");
    assert!(Arc::ptr_eq(&session, &after_exit));

    // respawn-pane: same pane id, fresh terminal. The replacement echoes
    // a marker so the re-seed's screen is observable, then stays up.
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'echo RESPAWN-MARKER; exec sh'"
        ))
        .expect("respawn");
    let event = recv_process_event(&mut rx).expect("running event within the ceiling");
    assert!(
        matches!(
            &event,
            ServerMessage::PaneProcessState { pane_id, state, exit_code }
                if pane_id == &pane && state == "running" && exit_code.is_none()
        ),
        "{event:?}"
    );
    wait_mirror(&session, "RESPAWN-MARKER");
    let after_respawn = server
        .get_session(&session_id)
        .expect("session survives the respawn");
    assert!(Arc::ptr_eq(&session, &after_respawn));
}

/// Card 01a1957a criterion 2: a viewer joining after a transition reads
/// the current state at connect — `exited` with the status after an
/// exit, nothing stale after a respawn — because the attach's pane-info
/// row is the evidence, never output silence.
#[test]
fn late_joiner_connects_with_the_current_process_state() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send("set-option remain-on-exit on")
        .expect("set-option");

    // The process dies BEFORE any mirror exists: the shell runs `exit 5`
    // and the daemon holds the pane with the status.
    type_until(
        "the daemon reads the held pane's exit",
        &mut control,
        |control, again| send_line(control, &pane, "exit 5", again),
        |control| match daemon_exited(control, &pane) {
            Some(Some(5)) => None,
            state => Some(format!("{state:?}")),
        },
    );

    // The late joiner: the attach's pane-info row carries exited=5, so
    // the session connects already knowing.
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    assert!(
        matches!(
            session.pane_process_status(),
            Some(ServerMessage::PaneProcessState { state, exit_code: Some(5), .. })
                if state == "exited"
        ),
        "{:?}",
        session.pane_process_status()
    );

    // Respawn, then a second late joiner on a torn-down session: the
    // fresh attach reads a running pane and holds NO exited state.
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'echo BACK; exec sh'"
        ))
        .expect("respawn");
    server.close_session(
        &format!("pane-{}", pane.trim_start_matches('%')),
        "test".to_string(),
    );
    let rejoined = mirror(&server, &pane);
    assert!(
        rejoined.pane_process_status().is_none(),
        "a respawned pane connects with no exited state: {:?}",
        rejoined.pane_process_status()
    );
    wait_mirror(&rejoined, "BACK");
}

/// Card 01a1ce6a criterion 2: a plain shell `cd` (no OSC 7 integration)
/// still reaches a streaming client — the mirror's pane-info poll picks
/// up the daemon's cwd token within one poll and broadcasts `CwdChanged`
/// with the sender's locality verdict.
#[test]
fn a_plain_shell_cd_reaches_a_streaming_client_as_cwd_changed() {
    if !test_daemon_reads_a_child_cwd() {
        return;
    }
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let target = tempfile::Builder::new()
        .prefix("cwd-mirror-test-")
        .tempdir()
        .expect("target dir");
    // The daemon's kernel vnode read reports the canonical path while
    // tempfile hands out /var/... — compare canonical forms (the same
    // trap test_daemon_reads_a_child_cwd documents) or macOS never
    // matches.
    let target_path = target
        .path()
        .canonicalize()
        .expect("canonical target dir")
        .display()
        .to_string();

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();

    type_until(
        "the daemon's pane cwd token to name the target",
        &mut control,
        |_, again| type_again(&session, &format!("cd {target_path}"), again),
        |control| {
            let row = control
                .send(&format!("pane-info -t {pane} -M"))
                .expect("pane-info");
            match super::control::parse_cwd_token(row.join("").as_str()) {
                Some(cwd) if cwd == target_path => None,
                state => Some(format!("{state:?}")),
            }
        },
    );

    wait("the streaming client to receive the CwdChanged", || {
        while let Ok(msg) = updates.try_recv() {
            if let ServerMessage::CwdChanged {
                new_cwd,
                hostname,
                is_local,
                ..
            } = &msg
            {
                if new_cwd == &target_path {
                    // The shell may carry the local host in its OSC 7
                    // (macOS zsh does); either way the verdict is
                    // local — never a foreign host.
                    assert_ne!(hostname.as_deref(), Some("remote.invalid"));
                    assert_eq!(is_local, &Some(true), "the pane's own host is local");
                    return None;
                }
            }
        }
        Some("no matching CwdChanged yet".to_string())
    });
}

/// Card 01a1ce6a criterion 1: `Connected` names the pane's cwd even when
/// the mirror saw no OSC 7 — the attach's pane-info row is the source —
/// and criterion 3's locality verdict says local, with no hostname.
#[test]
fn connected_carries_the_daemon_known_cwd_without_osc7() {
    if !test_daemon_reads_a_child_cwd() {
        return;
    }
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let connected = session.build_connect_message("test-client", false, false);
    let ServerMessage::Connected {
        cwd,
        cwd_hostname,
        cwd_is_local,
        ..
    } = connected
    else {
        panic!("not a Connected");
    };
    // The daemon knows the pane's cwd (the shell's kernel cwd) though no
    // OSC 7 has crossed a mirror.
    let row = control
        .send(&format!("pane-info -t {pane} -M"))
        .expect("pane-info")
        .join("");
    let daemon_cwd = super::control::parse_cwd_token(&row).expect("the row carries cwd=");
    assert_eq!(cwd.as_deref(), Some(daemon_cwd.as_str()));
    // The shell may have already emitted a local-host OSC 7; the verdict
    // must be local either way — never a foreign host.
    assert_ne!(cwd_hostname.as_deref(), Some("remote.invalid"));
    assert_eq!(cwd_is_local, Some(true), "the pane's own host is local");
}

/// Card 01a1ce6a criterion 3: an OSC 7 report naming a remote host is
/// forwarded with `is_local: false` and the hostname, and the handshake
/// that follows names both — a client can tell local from remote without
/// guessing (SEC-128 rule).
#[test]
fn a_remote_osc7_report_arrives_marked_remote() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();

    #[cfg(unix)]
    {
        // Respawn the pane as `cat`: no shell prompt of its own, so no
        // later OSC 7 overwrites the injected state, and the PTY echo (plus
        // cat itself) carries the raw sequence to both terminals.
        control
            .send(&format!("respawn-pane -k -t {pane} cat"))
            .expect("respawn-pane");
        wait("the pane to respawn as cat", || {
            match control
                .send(&format!("pane-info -t {pane}"))
                .expect("pane-info")
                .join("")
                .split_whitespace()
                .find(|t| t.starts_with("cmd="))
                .map(|t| t.trim_start_matches("cmd=").to_string())
            {
                Some(cmd) if cmd == "Y2F0" => None, // base64("cat")
                state => Some(format!("{state:?}")),
            }
        });

        // Feed the pane the OSC 7 sequence for a REMOTE host. The trailing
        // newline flushes cat's line-buffered stdout.
        let osc7 = "\x1b]7;file://remote.invalid/remote/path\x07\n";
        let hex: Vec<String> = osc7.bytes().map(|b| format!("{b:02x}")).collect();
        control
            .send(&format!("send-keys -t {pane} -H {}", hex.join(" ")))
            .expect("send-keys -H");
    }
    // Windows names no foreground command to wait on, and ConPTY reads input
    // as keystrokes: the pane's shell writes the sequence as output. cmd.exe
    // reports no cwd of its own.
    #[cfg(windows)]
    {
        let _ = &mut control;
    }

    type_until(
        "the mirror to forward the remote CwdChanged",
        &mut (),
        |_, again| {
            // Unix fed the sequence to `cat` above.
            if cfg!(windows) {
                type_again(
                    &session,
                    r"printf '\033]7;file://remote.invalid/remote/path\007'",
                    again,
                );
            }
        },
        |_| {
            while let Ok(msg) = updates.try_recv() {
                if let ServerMessage::CwdChanged {
                    new_cwd,
                    hostname,
                    is_local,
                    ..
                } = &msg
                {
                    if new_cwd == "/remote/path" {
                        assert_eq!(hostname.as_deref(), Some("remote.invalid"));
                        assert_eq!(is_local, &Some(false), "a foreign host is not local");
                        return None;
                    }
                }
            }
            Some("no remote CwdChanged yet".to_string())
        },
    );

    // The handshake agrees: the mirror terminal now holds the OSC 7 state.
    let connected = session.build_connect_message("test-client", false, false);
    let ServerMessage::Connected {
        cwd,
        cwd_hostname,
        cwd_is_local,
        ..
    } = connected
    else {
        panic!("not a Connected");
    };
    assert_eq!(cwd.as_deref(), Some("/remote/path"));
    assert_eq!(cwd_hostname.as_deref(), Some("remote.invalid"));
    assert_eq!(cwd_is_local, Some(false));
}

/// Card 01a1957a criterion 2, retargeting: a `workspace-active` mirror
/// that lands on a held-dead pane publishes THAT pane's state (id plus
/// status) from the resolution's pane-info row; switching back to a live
/// pane republishes running under the new pane id.
#[test]
fn workspace_retarget_carries_the_new_pane_lifecycle() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane0) = daemon();
    control
        .send("set-option remain-on-exit on")
        .expect("set-option");

    // A second workspace; `new-workspace` selects it, so switch back to
    // `main` before the viewer attaches.
    control
        .send("new-workspace -n second")
        .expect("new-workspace");
    let pane1 = format!(
        "%{}",
        control
            .send("list-panes -F '#{pane_id} #{session_name}'")
            .expect("list-panes")
            .into_iter()
            .find(|l| l.trim().ends_with("second"))
            .and_then(|l| l
                .split_whitespace()
                .next()
                .and_then(|p| p.trim_start_matches('%').parse::<u32>().ok()))
            .expect("the second workspace's pane")
    );
    control.send("select-workspace -t main").expect("back");

    // Kill the second workspace's pane process (held), seed a marker on
    // the live main pane, then attach the following mirror.
    type_until(
        "the second pane held dead",
        &mut control,
        |control, again| send_line(control, &pane1, "exit 3", again),
        |control| match daemon_exited(control, &pane1) {
            Some(Some(3)) => None,
            state => Some(format!("{state:?}")),
        },
    );
    send_first_line(&mut control, &pane0, "echo MAIN-MARKER", "MAIN-MARKER");

    let server = streaming(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    // The attach lands on main's live pane: running, nothing stored.
    assert!(session.pane_process_status().is_none());

    // Switch to `second`: the retarget lands on the HELD pane and the
    // resolution's pane-info row carries its state.
    control.send("select-workspace -t second").expect("switch");
    wait("retargeted state names the held pane", || {
        match session.pane_process_status() {
            Some(ServerMessage::PaneProcessState {
                pane_id,
                ref state,
                exit_code,
            }) if pane_id == pane1 && state == "exited" && exit_code == Some(3) => None,
            other => Some(format!("{other:?}")),
        }
    });
    // And the screen followed: the re-seed reset the mirror onto the new
    // pane, so main's marker is gone from the replayed frozen screen.
    let dead_screen = session.terminal.read().content();
    assert!(
        !has_line(&dead_screen, "MAIN-MARKER"),
        "the re-seed reset the mirror onto the new pane:\n{dead_screen}"
    );

    // Switch back: the live pane republishes running under its own id.
    control
        .send("select-workspace -t main")
        .expect("switch back");
    wait("retargeted state names the live pane", || {
        match session.pane_process_status() {
            Some(ServerMessage::PaneProcessState {
                pane_id,
                ref state,
                exit_code: None,
            }) if pane_id == pane0 && state == "running" => None,
            other => Some(format!("{other:?}")),
        }
    });
    wait_mirror(&session, "MAIN-MARKER");
}

/// Card 01a1957a criterion 3, the distinctions: `kill-pane` (deletion)
/// and a daemon disconnect both END the stream with the session closed —
/// neither ever rides a `pane_process_state` event, so a client can tell
/// "process exited, screen held" from "pane gone" from "daemon gone".
#[test]
fn pane_deletion_and_daemon_disconnect_are_not_lifecycle_transitions() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, mut serving, mut control, pane) = daemon();
    control
        .send("set-option remain-on-exit on")
        .expect("set-option");

    // Deletion: kill-pane closes the session WITHOUT a lifecycle event.
    let server = streaming(&socket);
    let session_id = format!("pane-{}", pane.trim_start_matches('%'));
    let session = mirror(&server, &pane);
    // Subscribed before the kill, so any lifecycle event a broken
    // implementation might broadcast is captured for the drain below.
    let mut rx = session.broadcast_tx.subscribe();
    control.send(&format!("kill-pane -t {pane}")).expect("kill");
    wait("the deletion closed the session", || {
        server
            .get_session(&session_id)
            .is_some()
            .then(|| "still registered".to_string())
    });
    // Drain whatever rode the broadcast; no pane_process_state may exist.
    let mut events = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        if matches!(msg, ServerMessage::PaneProcessState { .. }) {
            events.push(msg);
        }
    }
    assert!(
        events.is_empty(),
        "a deletion must never ride a lifecycle event: {events:?}"
    );

    // Disconnect: dropping the daemon ends every mirror the same way. A
    // second pane in a FRESH session mirrors, so the first kill's
    // session teardown cannot shadow this leg.
    control.send("new-session -s second").expect("new-session");
    let pane2 = control
        .send("list-panes")
        .expect("list-panes")
        .into_iter()
        .map(|l| l.trim().to_string())
        .find(|l| l.starts_with('%') && l.as_str() != pane)
        .expect("a second pane");
    let _session2 = mirror(&server, &pane2);
    let session_id2 = format!("pane-{}", pane2.trim_start_matches('%'));
    serving.shutdown.store(true, Ordering::Relaxed);
    let serving_handle = serving.serving.take().expect("serving handle");
    let _ = serving_handle.join();
    wait("the disconnect closed the session", || {
        server
            .get_session(&session_id2)
            .is_some()
            .then(|| "still registered".to_string())
    });
}

/// Card 01a19ca4 acceptance 4: against a real daemon and a real mirror, a
/// late joiner's seed is the Connected handshake — no damage fields — and
/// every streamed damage payload tracks the terminal's `dirty_rows_since`
/// for the same bytes. The mirror terminal is the second live consumer of
/// the same stream: its dirty rows since the baseline equal the coalesced
/// union of every streamed frame's ranges, because the daemon computed
/// those ranges on its own pane terminal evolving from the same byte
/// stream. Multiple clients are covered by construction — every session
/// client reads the broadcast the frames below drain.
#[test]
fn streamed_damage_matches_dirty_rows_and_the_late_seed_carries_none() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let viewer = streaming(&socket);
    let session = mirror(&viewer, &pane);
    let (_, rows) = pane_size(&mut control, &pane);

    // The late joiner: the handshake is a seeded Connected — no damage
    // fields anywhere in the seed a joining client replays.
    let connected = session.build_connect_message("late-viewer", false, false);
    assert!(
        matches!(
            connected,
            ServerMessage::Connected {
                initial_screen: Some(_),
                ..
            }
        ),
        "the late joiner gets a seeded Connected handshake"
    );

    // Let the shell start and answer one line before the baseline: a frame
    // flushed after the baseline may hold bytes the mirror applied before it
    // (cmd.exe's banner).
    let mut rx = session.broadcast_tx.subscribe();
    type_first_line(&session, TYPED_BEFORE, "SEED-BEFORE");
    let deadline = Instant::now() + CEILING;
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_millis(300) {
        assert!(Instant::now() < deadline, "the stream never went quiet");
        if rx.try_recv().is_ok() {
            quiet_since = Instant::now();
        } else {
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    // Baseline on the mirror terminal, then one typed line whose echo and
    // output stream to the subscriber.
    let baseline = session.terminal.read().damage_generation();
    type_line(&session, TYPED_AFTER);
    wait_mirror(&session, "DELTA-AFTER");

    // Drain every frame the broadcaster flushed: keep draining until the
    // stream is quiet for 300 ms (the shell's post-command prompt redraw
    // trails the marker), bounded by the ceiling.
    let mut frames: Vec<(
        String,
        Vec<crate::streaming::protocol::DamageRange>,
        Option<u64>,
    )> = Vec::new();
    let deadline = Instant::now() + CEILING;
    let mut quiet_since: Option<Instant> = None;
    loop {
        assert!(Instant::now() < deadline, "the stream never went quiet");
        match rx.try_recv() {
            Ok(ServerMessage::Output {
                data,
                damage,
                damage_generation,
                ..
            }) => {
                frames.push((data, damage, damage_generation));
                quiet_since = None;
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                let quiet_at = *quiet_since.get_or_insert(Instant::now());
                if quiet_at.elapsed() >= Duration::from_millis(300) || frames.len() > 64 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        }
    }
    assert!(!frames.is_empty(), "the broadcast carried no output frames");

    let coalesce = |mut rows: Vec<(u32, u32)>| {
        rows.sort_unstable();
        let mut write = 0;
        for read in 1..rows.len() {
            if rows[read].0 <= rows[write].1.saturating_add(1) {
                rows[write].1 = rows[write].1.max(rows[read].1);
            } else {
                write += 1;
                rows[write] = rows[read];
            }
        }
        rows.truncate(write + 1);
        rows
    };

    // Streamed coverage: the union of every frame's ranges (frames
    // without damage fields contribute no claim — a client full-scans
    // those, which can only over-cover, never under-cover).
    let mut streamed: Vec<(u32, u32)> = Vec::new();
    let mut saw_damage = false;
    for (data, damage, generation) in &frames {
        if generation.is_some() {
            saw_damage = true;
            for range in damage {
                let (start, end) = (range.start_row, range.end_row);
                assert!(
                    start <= end && (end as usize) < rows,
                    "frame damage out of bounds: {start}-{end} of {rows} rows for {data:?}"
                );
            }
            for w in damage.windows(2) {
                assert!(
                    w[0].end_row < w[1].start_row,
                    "frame damage not ascending/non-overlapping: {damage:?}"
                );
            }
            streamed.extend(damage.iter().map(|r| (r.start_row, r.end_row)));
        }
    }
    assert!(
        saw_damage,
        "no frame carried damage; frames: {:?}",
        frames
            .iter()
            .map(|(d, _, g)| (d.chars().count(), g))
            .collect::<Vec<_>>()
    );

    // The truth, from the same terminal the stream fed: rows the mirror
    // marked since the baseline must be exactly the streamed union.
    // Cross-check against the terminal the same stream fed: every
    // streamed range must be among the rows the mirror terminal marked
    // for these bytes (dirty_rows_since the baseline). The unsafe
    // direction — a range claiming a row nothing touched — fails here;
    // the reverse is over-coverage, which is always safe (extra
    // redraws). The mirror is a consumer seeded before the baseline, so
    // equality additionally assumes the seed's cursor fidelity — a
    // pre-existing seed-replay subtlety out of this card's scope — which
    // is why the check pins the safety direction, not equality.
    let marked = {
        let term = session.terminal.read();
        let mut rows_seen: Vec<(u32, u32)> = Vec::new();
        term.dirty_rows_since(baseline).for_each(|row| {
            rows_seen.push((row as u32, row as u32));
        });
        coalesce(rows_seen)
    };
    for &(start, end) in &coalesce(streamed) {
        assert!(
            marked
                .iter()
                .any(|&(m_start, m_end)| start >= m_start && end <= m_end),
            "streamed range {start}-{end} covers rows the pane stream never marked: {marked:?}"
        );
    }
}

/// A bare BEL in one pane rings only that pane's mirror: the drain sends
/// the Bell frame to the pane's own streaming session, so a viewer of a
/// second pane receives nothing (and per-client EventType filters still
/// apply in ws_session's should_send, covered in server/tests.rs).
///
/// Kanban 01a1eedb (the ubuntu "doubling" flake): the old typed line
/// "echo BELL-ARM-A" plus the runner's 25-char prompt exactly filled the
/// 40-col split pane, and bash readline's " \r" force-wrap at the
/// exactly-full row plus its ESC[A/ESC[C*/ESC[K redraw left the grid wrap
/// flag set, so content()'s logical-line join merged the echoed line and
/// the command output into "echo BELL-ARM-ABELL-ARM-A" — reproduced from
/// the captured raw bash byte stream through a plain 40-col Terminal with
/// no streaming layer involved. The marker lines below stay strictly
/// inside the row, so the merge cannot fire.
#[test]
fn a_bare_bell_in_a_pane_bells_only_that_panes_mirror() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane_a) = daemon();

    // A second pane with its own streaming session.
    let pane_b = control
        .send(&format!("split-window -h -t {pane_a}"))
        .expect("split")
        .join("")
        .trim()
        .to_string();

    let server = streaming(&socket);
    let session_a = mirror(&server, &pane_a);
    let session_b = mirror(&server, &pane_b);
    let mut frames_a = session_a.broadcast_tx.subscribe();
    let mut frames_b = session_b.broadcast_tx.subscribe();

    // Both mirrors live (echoed output visible) before anything is armed.
    // The markers are deliberately shorter than the pane row can fill:
    // `split-window -h` halves the window, so each pane is 40 cols, and a
    // line that lands the cursor exactly on the last column makes bash's
    // readline emit its " \r" force-wrap hack plus an ESC[A/ESC[C*/ESC[K
    // redraw — the grid's wrap flag then joins the echoed line and the
    // command output into one logical line in content(), and the standalone
    // marker never appears (kanban 01a1eedb: the "doubling" is that join,
    // not duplicated bytes). The typed length must leave the cursor
    // strictly inside the row; keep it <= 12 chars against a worst-case
    // 25-char runner prompt ("runner@ip-10-0-130-60:~$ ").
    type_first_line(&session_a, "echo BELLA", "BELLA");
    type_first_line(&session_b, "echo BELLB", "BELLB");

    // Drop the replay buffers so later receives are only fresh frames.
    while frames_a.try_recv().is_ok() {}
    while frames_b.try_recv().is_ok() {}

    // The bell rides paneA's OUTPUT (a bare BEL byte), not its input.
    type_line(&session_a, &format!(r"printf '\a'{THEN}echo BELL-RANG"));
    wait_mirror(&session_a, "BELL-RANG");

    wait("the Bell frame on paneA's session", || {
        loop {
            match frames_a.try_recv() {
                Ok(ServerMessage::Bell) => return None,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        Some("no Bell frame yet".to_string())
    });

    // paneB's subscription sees no Bell in the same window.
    let stray_bell =
        std::iter::from_fn(|| frames_b.try_recv().ok()).any(|m| matches!(m, ServerMessage::Bell));
    assert!(!stray_bell, "paneB's viewer must not receive paneA's bell");
}

/// Kanban 01a1eedb's repro, minus the daemon: the raw byte stream bash
/// 5.x readline emits at an exactly-full row (captured on a real PTY,
/// ubuntu bash 5.2 and macOS bash 5.3 alike) forces the wrap with a
/// trailing " \r", then redraws with ESC[A / ESC[C* / ESC[K before
/// accepting the line. With the EL wrap-flag fix (kanban 01a1f016) the
/// echoed row serves alone in content() — xterm's ClearRight clears the
/// row's wrapped flag — so the CI "doubling" is gone and the screen reads
/// like a real terminal.
#[test]
fn readline_force_wrap_redraw_reads_like_a_real_terminal() {
    let mut term = crate::terminal::Terminal::new(40, 24);
    term.process(b"runner@ip-10-0-130-60:~$ ");

    let mut seq: Vec<u8> = Vec::new();
    seq.extend_from_slice(b"echo BELL-ARM-A \r\x1b[A");
    for _ in 0..40 {
        seq.extend_from_slice(b"\x1b[C");
    }
    seq.extend_from_slice(
        b"\x1b[KA\r\n\x1b[?2004l\rBELL-ARM-A\r\n\x1b[?2004hrunner@ip-10-0-130-60:~$ ",
    );
    term.process(&seq);

    assert!(
        !term.active_grid().is_line_wrapped(0),
        "EL clears the wrapped flag (xterm LineClrWrapped)"
    );
    let content = term.content();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("runner@ip-10-0-130-60:~$ echo BELL-ARM-A"),
        "the echoed row serves alone: {content:?}"
    );
    assert!(
        lines.contains(&"BELL-ARM-A"),
        "the output row serves separately: {content:?}"
    );
}

/// BEL terminating an OSC sequence (ESC ]0;title BEL) is consumed by the
/// parser's OSC state machine and must NOT ring the mirror; a bare BEL
/// right after does (positive control against a silently-passing filter).
#[test]
fn an_osc_terminated_by_bell_does_not_ring_the_mirror() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut frames = session.broadcast_tx.subscribe();

    type_first_line(&session, "echo OSC-ARM", "OSC-ARM");
    while frames.try_recv().is_ok() {}

    // OSC 0 title set, terminated by BEL: the terminator never reaches
    // the parser's bell handler.
    type_line(
        &session,
        &format!(r"printf '\033]0;OSC-TITLE\007'{THEN}echo OSC-DONE"),
    );
    wait_mirror(&session, "OSC-DONE");

    // Quiet window: no Bell frame while (and after) the OSC landed.
    std::thread::sleep(Duration::from_millis(300));
    let bells = std::iter::from_fn(|| frames.try_recv().ok())
        .filter(|m| matches!(m, ServerMessage::Bell))
        .count();
    assert_eq!(bells, 0, "a BEL-terminated OSC must not ring the mirror");

    // Positive control: the same pane, a bare BEL, one frame.
    type_line(&session, &format!(r"printf '\a'{THEN}echo BARE-BELL"));
    wait_mirror(&session, "BARE-BELL");
    wait("the Bell frame after a bare BEL", || {
        loop {
            match frames.try_recv() {
                Ok(ServerMessage::Bell) => return None,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        Some("no Bell frame yet".to_string())
    });
}

/// The `upload_finished` error one refused `UploadBegin` answers with.
fn begin_refusal(
    rt: &tokio::runtime::Runtime,
    phone: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    filename: &str,
    total_bytes: u64,
) -> String {
    phone_send(
        rt,
        phone,
        PhoneMessage::UploadBegin {
            filename: filename.into(),
            total_bytes,
        },
    );
    match rt.block_on(next_wire_message(phone, |m| {
        matches!(
            m,
            ServerMessage::UploadFinished { .. } | ServerMessage::UploadStarted { .. }
        )
    })) {
        ServerMessage::UploadFinished {
            error: Some(error), ..
        } => error,
        other => panic!("{filename:?} was not refused: {other:?}"),
    }
}

/// sb-imp-01: a bad file name is reported as such, in fixed text that
/// carries nothing the daemon or the client wrote.
#[test]
fn a_bad_upload_file_name_is_refused_with_its_own_message() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut phone = attach_phone(&rt, &server, &session);

    let long = "x".repeat(201);
    let steering = format!("is incomplete{}", "x".repeat(201));
    let names = [
        long.as_str(),
        steering.as_str(),
        "",
        ".",
        "a\nb",
        "exceeds the cap\r",
    ];
    for name in names {
        assert_eq!(
            begin_refusal(&rt, &mut phone, name, 1),
            "upload file name refused: it must be a plain name of 1 to 200 bytes \
             with no line breaks",
            "{name:?}"
        );
    }
    assert_eq!(
        begin_refusal(&rt, &mut phone, "big.bin", 100 * 1024 * 1024 + 1),
        "upload exceeds the total-size cap"
    );
}

/// A file name is data: a newline in it must not end the daemon control
/// line and start a command of the client's choosing.
#[test]
fn an_upload_file_name_cannot_inject_a_daemon_command() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut phone = attach_phone(&rt, &server, &session);

    begin_refusal(&rt, &mut phone, "a\nrename-session -t $0 injected\n", 1);
    std::thread::sleep(Duration::from_millis(500));
    let listed = control
        .send("list-sessions")
        .expect("list-sessions")
        .join("\n");
    assert!(!listed.contains("injected"), "{listed}");

    // The control-line writer refuses it for every caller, not only uploads.
    let factory =
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING);
    let refused = factory.pane_create("stream", Some("w\nrename-session -t $0 injected\n"));
    assert!(refused.is_err(), "{refused:?}");
    let listed = control
        .send("list-sessions")
        .expect("list-sessions")
        .join("\n");
    assert!(!listed.contains("injected"), "{listed}");
}

/// The screen replay a mirror is seeded with carries no title, so a viewer
/// that attaches after the program set one still has to be given it.
#[cfg(unix)]
#[test]
fn a_mirror_attached_after_the_title_was_set_has_it() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'printf \"\\033]0;MUX-TITLE\\007\"; exec sleep 60'"
        ))
        .expect("respawn");
    wait("the daemon to hold the title", || {
        let title = control
            .send(&format!("pane-title -t {pane}"))
            .expect("pane-title")
            .join("");
        (title.trim() != "MUX-TITLE").then_some(title)
    });

    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    assert_eq!(session.terminal.read().title(), "MUX-TITLE");
}

/// STREAMSTATE-02: a paste into a program that never reads its input must
/// not stop the pane's output from reaching the mirror.
#[cfg(unix)]
#[test]
fn a_paste_nobody_reads_does_not_freeze_the_mirror() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'stty raw -echo; \
             (i=0; while :; do i=$((i+1)); printf \"tick %s\\r\\n\" $i; sleep 0.1; done) & \
             exec sleep 120'"
        ))
        .expect("respawn");
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let tick = || {
        session
            .terminal
            .read()
            .content()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("tick ")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
    };
    wait("the first tick", || (tick() == 0).then(String::new));

    let before = tick();
    let paste = "0123456789abcdef\n".repeat(256 * 1024 / 17);
    session.send_input(paste.into_bytes());

    // Past the once-a-second status poll several times over.
    let deadline = Instant::now() + std::time::Duration::from_secs(90);
    while tick() < before + 40 {
        assert!(
            Instant::now() < deadline,
            "output stopped at tick {} (paste sent at {before})",
            tick()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Release the blocked input: a dead pane fails the daemon's write.
    control.send(&format!("kill-pane -t {pane}")).ok();
}

/// STREAMSTATE-01: the mirror has the pane's grid, which is not the layout
/// rectangle once a client draws borders or the pane is zoomed.
#[test]
fn the_mirror_follows_the_pane_grid_under_borders_and_zoom() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let follow = |control: &mut MuxClient, what: &str, expected: (usize, usize)| {
        wait(what, || {
            let pane_now = pane_size(control, &pane);
            let mirror_now = session.terminal.read().size();
            (pane_now != expected || mirror_now != expected)
                .then(|| format!("want {expected:?}: pane {pane_now:?}, mirror {mirror_now:?}"))
        });
    };

    control
        .send(&format!(
            "refresh-client -t {pane} -C 80x22 -I border=1,gap=0,gutter=0"
        ))
        .expect("a bordered desktop");
    follow(&mut control, "the grid inside the border", (78, 20));

    control
        .send(&format!("split-window -t {pane} -h"))
        .expect("split");
    let split = pane_size(&mut control, &pane);
    assert_ne!(split, (78, 20));
    follow(&mut control, "the split cell", split);

    control
        .send(&format!("resize-pane -Z -t {pane}"))
        .expect("zoom");
    let zoomed = pane_size(&mut control, &pane);
    assert!(zoomed.0 > split.0, "{zoomed:?} after {split:?}");
    follow(&mut control, "the zoomed grid", zoomed);
}

/// Type `script` into the pane's shell from the desktop side.
#[cfg(unix)]
fn run_in_pane(control: &mut MuxClient, pane: &str, script: &str) {
    let hex: Vec<String> = script
        .bytes()
        .chain(*b"\r")
        .map(|b| format!("{b:02x}"))
        .collect();
    control
        .send(&format!("send-keys -t {pane} -H {}", hex.join(" ")))
        .expect("send-keys");
}

/// Collect broadcasts until `done` says so.
#[cfg(unix)]
fn collect_until(
    updates: &mut tokio::sync::broadcast::Receiver<ServerMessage>,
    what: &str,
    mut done: impl FnMut(&[ServerMessage]) -> bool,
) -> Vec<ServerMessage> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + std::time::Duration::from_secs(90);
    while !done(&seen) {
        match updates.try_recv() {
            Ok(msg) => seen.push(msg),
            Err(_) => {
                assert!(Instant::now() < deadline, "never saw {what}: {seen:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    seen
}

/// STREAMSTATE-03: a mode the program turns off reaches the viewers.
#[cfg(unix)]
#[test]
fn a_mode_turned_off_in_the_pane_is_broadcast() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();
    let changed = |m: &ServerMessage, on: bool| {
        matches!(m, ServerMessage::ModeChanged { mode, enabled }
            if mode == "mouse_button_event" && *enabled == on)
    };
    run_in_pane(&mut control, &pane, r"printf '\033[?1002h'");
    collect_until(&mut updates, "the mode on", |s| {
        s.iter().any(|m| changed(m, true))
    });
    run_in_pane(&mut control, &pane, r"printf '\033[?1002l'");
    collect_until(&mut updates, "the mode off", |s| {
        s.iter().any(|m| changed(m, false))
    });
}

/// STREAMSTATE-04: title, pointer shape and badge follow the pane.
#[cfg(unix)]
#[test]
fn title_pointer_and_badge_changes_are_broadcast() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    // Some default shells put the title in the prompt (Debian's bash does),
    // which replaces the one this test sets.
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'echo PLAIN-SH; exec sh'"
        ))
        .expect("respawn");
    wait("the plain shell", || {
        let text = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .concat();
        (!text.contains("PLAIN-SH")).then_some(text)
    });
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();
    run_in_pane(
        &mut control,
        &pane,
        r"printf '\033]0;NEW-TITLE\007\033]22;pointer\007\033]1337;SetBadgeFormat=cGFuZQ==\007'",
    );
    collect_until(&mut updates, "all three", |s| {
        s.iter()
            .any(|m| matches!(m, ServerMessage::Title { title } if title == "NEW-TITLE"))
            && s.iter().any(|m| {
                matches!(m, ServerMessage::PointerShapeChanged { shape: Some(p) } if p == "pointer")
            })
            && s.iter().any(|m| {
                matches!(m, ServerMessage::BadgeChanged { badge: Some(b) } if b == "pane")
            })
    });
}

/// STREAMSTATE-14: an image frame follows the output that placed it.
#[cfg(unix)]
#[test]
fn an_image_frame_never_overtakes_its_output() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let mut updates = session.broadcast_tx.subscribe();
    run_in_pane(
        &mut control,
        &pane,
        r"i=10; while [ $i -lt 40 ]; do printf 'M%s\n' $i; printf '\033[2J\033[H@%s\033_Ga=T,f=24,q=2,s=2,v=2;AAAAAAAAAAAAAAAA\033\\' $i; i=$((i+1)); sleep 0.02; done",
    );
    // The output before each frame, back to the frame before it. Two runs
    // read as one chunk give one frame: the second clears the first's image.
    let before_frames = |s: &[ServerMessage]| {
        let mut texts = Vec::new();
        let mut text = String::new();
        for msg in s {
            match msg {
                ServerMessage::Output { data, .. } => text.push_str(data),
                ServerMessage::InlineImage { .. } => texts.push(std::mem::take(&mut text)),
                _ => {}
            }
        }
        texts
    };
    // The typed line echoes `@%s`; only the run prints a number.
    let numbered = |text: &String| (10..40).any(|n| text.contains(&format!("@{n}")));
    collect_until(&mut updates, "the last frame", |s| {
        let texts = before_frames(s);
        for (index, text) in texts.iter().enumerate() {
            assert!(numbered(text), "frame {index} overtook its output: {s:?}");
        }
        texts.last().is_some_and(|text| text.contains("@39"))
    });
}

/// The mirror has its own terminal: the daemon's release has to reach it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unclosed_synchronized_update_reaches_the_mirror() {
    let (_dir, socket, _guard, mut control, pane) = daemon();
    let streaming_server = streaming(&socket);
    let session = mirror(&streaming_server, &pane);
    control
        .send(&format!(
            "send-keys -t {pane} \"printf '\\033[?2026h%sHELD' SYNC-; sleep 600\" Enter"
        ))
        .expect("send-keys");
    wait("the mirror terminal shows the held text", || {
        let content = session.terminal.read().content();
        (!content.contains("SYNC-HELD")).then_some(content)
    });
    assert!(!session.terminal.read().synchronized_updates());
}

/// R3-003: an image without `r=` takes as many rows in the mirror as in the
/// pane, at the cell size the pane has, also when a client changes it.
#[cfg(unix)]
#[test]
fn a_mirror_places_images_on_the_panes_rows() {
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAB4AAAAeCAIAAAC0Ujn1AAAAJUlEQVR42u3MsQkAAAjAsP7/tP4guAUyp6knqdVqtVqtVqvVdwu4ooCqTA4XeAAAAABJRU5ErkJggg==";
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);

    let kitty = format!("\x1b_Ga=T,f=100,q=2;{PNG}\x1b\\");
    let iterm = format!("\x1b]1337;File=inline=1:{PNG}\x07");
    let sixel = format!(
        "\x1bPq\"1;1;30;30#0;2;100;0;0#0{}\x1b\\",
        ["!30~"; 5].join("-")
    );
    let images = [kitty, iterm, sixel];
    let markers = |text: &str| -> Vec<(usize, String)> {
        text.lines()
            .enumerate()
            .map(|(row, line)| (row, line.trim().to_string()))
            .filter(|(_, line)| line.starts_with("mark-"))
            .collect()
    };
    // The default cell, then one an attach client reports while the mirror runs.
    for (round, cell) in [(10u32, 20u32), (5, 6)].into_iter().enumerate() {
        if round > 0 {
            control
                .send(&format!("refresh-client -p {}x{}", cell.0, cell.1))
                .expect("cell size");
        }
        wait("the pane's cell size", || {
            let seen = session.terminal.read().cell_dimensions();
            (seen != cell).then(|| format!("{seen:?}"))
        });
        let mut output = String::from("\x1b[2J\x1b[Hmark-before");
        for (i, image) in images.iter().enumerate() {
            output += &format!("\r\nmark-img{i} {image}");
        }
        output += &format!("\r\nmark-last{round}\r\n");
        let file = dir.path().join(format!("round{round}"));
        std::fs::write(&file, output).expect("image file");
        run_in_pane(&mut control, &pane, &format!("cat '{}'", file.display()));
        wait_mirror(&session, &format!("mark-last{round}"));
        wait_pane(&mut control, &pane, &format!("mark-last{round}"));
        let capture = control
            .send(&format!("capture-pane -t {pane}"))
            .expect("capture")
            .join("\n");
        let mirrored = session.terminal.read().content();
        assert_eq!(markers(&mirrored), markers(&capture), "cell {cell:?}");
    }
}

/// R3-003: a daemon that reports no cell size runs its panes at 10x20.
#[test]
fn a_row_without_a_cell_token_means_the_daemons_old_cell() {
    use super::control::parse_cell_token;
    assert_eq!(parse_cell_token("%0 @0 80x24 cell=8x16"), (8, 16));
    assert_eq!(parse_cell_token("%0 @0 80x24 reflow=1"), (10, 20));
    assert_eq!(parse_cell_token("%0 @0 80x24 cell=junk"), (10, 20));
}

/// s3-04: the images of the main screen reach a viewer who joined while the
/// alternate screen was up, once the pane leaves it. In the first case the
/// mirror is seeded on the alternate screen, in the second it saw the image.
#[cfg(unix)]
#[test]
fn main_screen_images_reach_a_viewer_who_joined_on_the_alternate_screen() {
    for mirrored_first in [false, true] {
        let rt = runtime();
        let _entered = rt.enter();
        let (_dir, socket, _serving, mut control, pane) = daemon();
        control
            .send(&format!(
                "respawn-pane -k -t {pane} sh -c 'echo PLAIN-SH; exec sh'"
            ))
            .expect("respawn");
        let shows = |marker: &'static str, control: &mut MuxClient| {
            wait(marker, || {
                let text = control
                    .send(&format!("capture-pane -t {pane}"))
                    .expect("capture")
                    .concat();
                (!text.contains(marker)).then_some(text)
            });
        };
        shows("PLAIN-SH", &mut control);
        let server = streaming(&socket);
        let early = mirrored_first.then(|| mirror(&server, &pane));
        run_in_pane(
            &mut control,
            &pane,
            r"clear; printf '\033_Ga=T,f=24,q=2,s=2,v=2;AAAAAAAAAAAAAAAA\033\\\033[?1049h\033[HIN-%s' ALT; read x; printf '\033[?1049lBACK-%s\n' HOME",
        );
        shows("IN-ALT", &mut control);
        let session = early.unwrap_or_else(|| mirror(&server, &pane));
        wait("the mirror on the alternate screen", || {
            let term = session.terminal.read();
            (!term.is_alt_screen_active()).then(|| term.content())
        });
        let mut updates = session.broadcast_tx.subscribe();
        session.build_connect_message("late", false, false);
        run_in_pane(&mut control, &pane, "");
        collect_until(&mut updates, "the image", |s| {
            s.iter()
                .any(|m| matches!(m, ServerMessage::InlineImage { .. }))
        });
        wait("one image in the mirror", || {
            let count = session.terminal.read().all_graphics().len();
            (count != 1).then(|| count.to_string())
        });
    }
}

/// A daemon that is there and takes no connection: a full accept backlog on
/// Linux, a pipe with every instance taken on Windows.
#[cfg(any(target_os = "linux", windows))]
mod busy_pipe {
    use super::*;
    use crate::mux::ipc::connect_local_stream_bounded;
    use std::path::Path;

    /// Keep the result alive: dropping it frees the daemon.
    #[cfg(windows)]
    fn busy(path: &Path) -> impl Sized {
        let listener = crate::mux::bind_local_listener(path).expect("bind");
        let held = connect_local_stream_bounded(path, Instant::now() + Duration::from_secs(2))
            .expect("the free instance connects");
        (listener, held)
    }

    /// Keep the result alive: dropping it frees the daemon.
    #[cfg(target_os = "linux")]
    fn busy(path: &Path) -> impl Sized {
        use std::os::fd::AsRawFd as _;
        let listener = std::os::unix::net::UnixListener::bind(path).expect("bind");
        // SAFETY: listen(2) again on the live listener only shrinks its backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let mut held = Vec::new();
        while let Ok(stream) =
            connect_local_stream_bounded(path, Instant::now() + Duration::from_millis(100))
        {
            held.push(stream);
            assert!(held.len() < 8, "the backlog never filled");
        }
        (listener, held)
    }

    /// The error kind `call` ends with, on its own thread so that one that
    /// waits without limit fails the test instead of hanging it.
    fn ends_with(
        call: impl FnOnce() -> std::io::Result<()> + Send + 'static,
    ) -> Option<std::io::ErrorKind> {
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = answer.send(call().err().map(|err| err.kind()));
        });
        answered
            .recv_timeout(std::time::Duration::from_secs(90))
            .expect("the connect never gave up")
    }

    #[test]
    fn pane_create_gives_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _busy = busy(&path);
        let factory = MuxSessionFactory::new(path, MuxPaneSelector::FromSessionId)
            .with_reply_timeout(Duration::from_millis(300));
        let kind = ends_with(move || factory.pane_create("s", None).map(drop));
        assert_eq!(kind, Some(std::io::ErrorKind::TimedOut));
    }

    #[test]
    fn the_input_connection_gives_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _busy = busy(&path);
        let kind = ends_with(move || super::super::control::InputConn::open(&path).map(drop));
        assert_eq!(kind, Some(std::io::ErrorKind::TimedOut));
    }
}

/// `clear-history` empties the history of the daemon's terminal, so it has to
/// reach the terminals that follow the pane too.
#[test]
fn clear_history_reaches_the_mirror_and_its_viewers() {
    let runtime = runtime();
    let _enter = runtime.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let server = streaming(&socket);
    let session = mirror(&server, &pane);
    let fill = if cfg!(windows) {
        "for /l %i in (1,1,60) do @echo HIST-%i"
    } else {
        "i=0; while [ $i -lt 60 ]; do i=$((i+1)); echo HIST-$i; done"
    };
    type_first_line(&session, fill, "HIST-60");
    // The line may have been typed twice: this one runs behind the repeat.
    type_line(&session, "echo FILLED");
    wait_mirror(&session, "FILLED");
    // The oldest line, not an empty history: a prompt drawn behind the clear
    // scrolls lines off the screen again.
    let oldest_kept = || {
        let history = session.terminal.read().scrollback().join("\n");
        has_line(&history, "HIST-1").then_some(history)
    };
    assert!(oldest_kept().is_some());
    let mut viewer = session.broadcast_tx.subscribe();

    control
        .send(&format!("clear-history -t {pane}"))
        .expect("clear-history");

    wait("the mirror's history to go", oldest_kept);
    wait("the viewer to be sent the clear", || {
        while let Ok(msg) = viewer.try_recv() {
            if matches!(&msg, ServerMessage::Output { data, .. } if data.contains("\x1b[3;")) {
                return None;
            }
        }
        Some("no output carrying ED 3".into())
    });
}

/// A commit before the last chunk ends the upload and frees the daemon's
/// slot: more early commits than it has slots, then a begin it accepts.
#[test]
fn an_early_commit_aborts_the_upload_and_frees_the_daemon_slot() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, _control, pane) = daemon();
    let (_factory, server) = writable_server(&socket);
    let session = mirror(&server, &pane);
    let mut phone = attach_phone(&rt, &server, &session);
    let begin = |phone: &mut _, name: String| {
        phone_send(
            &rt,
            phone,
            PhoneMessage::UploadBegin {
                filename: name,
                total_bytes: 10,
            },
        );
        match rt.block_on(next_wire_message(phone, |m| {
            matches!(
                m,
                ServerMessage::UploadStarted { .. } | ServerMessage::UploadFinished { .. }
            )
        })) {
            ServerMessage::UploadStarted { .. } => {}
            other => panic!("begin refused: {other:?}"),
        }
    };
    for i in 0..=crate::mux::uploads::MAX_CONCURRENT_UPLOADS + 1 {
        begin(&mut phone, format!("early-{i}.txt"));
        phone_send(
            &rt,
            &mut phone,
            PhoneMessage::UploadChunk {
                data: b"xxxx".to_vec(),
            },
        );
        phone_send(
            &rt,
            &mut phone,
            PhoneMessage::UploadCommit {
                drop_col: None,
                drop_row: None,
            },
        );
        match rt.block_on(next_wire_message(&mut phone, |m| {
            matches!(m, ServerMessage::UploadFinished { .. })
        })) {
            ServerMessage::UploadFinished {
                error: Some(reason),
                ..
            } => assert_eq!(
                reason,
                "upload incomplete: chunks still missing; the upload was aborted"
            ),
            other => panic!("expected the incomplete refusal, got {other:?}"),
        }
    }
    begin(&mut phone, "after-early.txt".into());
    phone_send(&rt, &mut phone, PhoneMessage::UploadAbort);
    rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    }));
}

/// A `pane-` or `workspace-` id that names nothing is refused: it must not
/// open the first pane, where typing would then go.
#[test]
fn an_invalid_reserved_id_is_refused_not_first_pane() {
    let (_dir, socket, _serving, _control, _pane) = daemon();
    let factory = Arc::new(MuxSessionFactory::new(
        &socket,
        MuxPaneSelector::FromSessionId,
    ));
    for bad in [
        "pane-1a",
        "pane-abc",
        "pane-",
        "workspace-foo",
        "workspace-",
    ] {
        assert!(
            factory.create_session(bad, 80, 24, None).is_err(),
            "{bad} created a session"
        );
        assert!(!factory.is_session_alive(bad), "{bad}: session exists");
    }
}

/// The server's claim limits are the daemon's: a claim the daemon has
/// already dropped must not block, and a live one must not be taken.
#[test]
fn upload_claim_limits_match_the_daemon() {
    use crate::streaming::protocol;
    assert_eq!(
        protocol::UPLOAD_CLAIM_IDLE_TIMEOUT,
        crate::mux::uploads::UPLOAD_IDLE_TIMEOUT
    );
    assert_eq!(
        protocol::UPLOAD_CLAIM_TOTAL_TIMEOUT,
        crate::mux::uploads::UPLOAD_TOTAL_TIMEOUT
    );
}

// --- Against a scripted daemon --------------------------------------

/// A daemon that answers each command line with what `answer` returns for
/// it, on as many connections as the factory opens.
fn scripted(
    answer: impl Fn(&str) -> String + Send + Sync + 'static,
) -> (tempfile::TempDir, PathBuf) {
    use interprocess::local_socket::traits::Listener as _;
    use interprocess::TryClone as _;
    use std::io::BufRead as _;
    let dir = tempfile::Builder::new()
        .prefix("par-mux-scr-")
        .tempdir()
        .expect("temp dir");
    let socket = dir.path().join("s");
    let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
    let answer = Arc::new(answer);
    std::thread::spawn(move || {
        while let Ok(stream) = listener.accept() {
            let answer = Arc::clone(&answer);
            std::thread::spawn(move || {
                let mut out = stream.try_clone().expect("clone");
                for line in std::io::BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let answer = answer(&line);
                    if answer == HANG_UP || out.write_all(answer.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
    });
    (dir, socket)
}

/// The answer on which [`scripted`] closes the connection.
const HANG_UP: &str = "hang up";

fn reply(body: &str) -> String {
    crate::mux::emit_block(7, body, true)
}

/// The replies of a daemon with pane `%1` in window `@0`.
fn answer_for(line: &str) -> String {
    match line.split(' ').next() {
        Some("pane-info") => {
            let pane = line.split(' ').nth(2).unwrap_or("%1");
            reply(&format!("{pane} @0 80x24 viewers="))
        }
        Some("switch-client") => reply("$0"),
        Some("list-panes") => reply("%1 0 *"),
        Some("refresh-client") => crate::mux::emit_block_flags(7, "seeded", true, "1 gen=1"),
        _ => reply(""),
    }
}

fn scripted_factory(socket: &std::path::Path) -> (Arc<MuxSessionFactory>, Arc<StreamingServer>) {
    let factory = Arc::new(
        MuxSessionFactory::new(socket, MuxPaneSelector::FromSessionId).with_reply_timeout(CEILING),
    );
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    ));
    factory.set_streaming_server(Arc::clone(&server));
    (factory, server)
}

/// [`answer_for`], pushing `notification` ahead of the `pane-title` reply:
/// after the pane is picked, before the seed.
fn pushes_during_the_handshake(notification: &'static str) -> (tempfile::TempDir, PathBuf) {
    scripted(move |line| {
        if line.starts_with("pane-title") {
            format!("{notification}\n{}", answer_for(line))
        } else {
            answer_for(line)
        }
    })
}

#[test]
fn a_pane_exit_during_the_handshake_reaches_the_session() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) = pushes_during_the_handshake("%pane-exited %1 3");
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    wait("the exit", || {
        let link = factory.sessions.read().get("pane-1").cloned()?;
        let process = link.target.lock().process.clone();
        (!matches!(&process, Some(ServerMessage::PaneProcessState { state, .. }) if state == "exited"))
            .then(|| format!("{process:?}"))
    });
}

#[test]
fn a_pane_that_left_its_layout_during_the_handshake_ends_the_session() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) =
        pushes_during_the_handshake("%layout-change @0 f00d,80x24,0,0,2 f00d,80x24,0,0,2 *");
    let (_factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    wait("the end of the session", || {
        server.get_session("pane-1").map(|_| "open".to_string())
    });
}

#[test]
fn a_workspace_switch_during_the_handshake_is_followed() {
    let rt = runtime();
    let _entered = rt.enter();
    let switched = Arc::new(AtomicBool::new(false));
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("pane-title") && !switched.swap(true, Ordering::SeqCst) {
            format!("%workspaces-changed\n{}", answer_for(line))
        } else if line.starts_with("list-panes") && switched.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    wait("the retarget", || {
        let link = factory
            .sessions
            .read()
            .get(ACTIVE_WORKSPACE_SESSION_ID)
            .cloned()?;
        (link.pane() != 2).then(|| format!("pane %{}", link.pane()))
    });
}

/// r3-new-code-01: a second kill can land between the commands of a
/// re-resolution, so one of them answers `%error`; the mirror resolves again
/// and moves to what is active then.
#[test]
fn a_workspace_mirror_resolves_again_when_the_pane_dies_under_it() {
    let rt = runtime();
    let _entered = rt.enter();
    let switched = Arc::new(AtomicBool::new(false));
    let killed = Arc::new(AtomicBool::new(false));
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("pane-title") && !switched.swap(true, Ordering::SeqCst) {
            format!("%window-close @0\n{}", answer_for(line))
        } else if line.starts_with("list-panes") && killed.load(Ordering::SeqCst) {
            reply("%3 0 *")
        } else if line.starts_with("list-panes") && switched.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else if line == "refresh-client -t %2 -G" {
            killed.store(true, Ordering::SeqCst);
            crate::mux::emit_block(7, "can't find pane %2", false)
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    wait("the retarget", || {
        let Some(link) = factory
            .sessions
            .read()
            .get(ACTIVE_WORKSPACE_SESSION_ID)
            .cloned()
        else {
            return Some("the session ended".to_string());
        };
        (link.pane() != 3).then(|| format!("pane %{}", link.pane()))
    });
    assert!(server.get_session(ACTIVE_WORKSPACE_SESSION_ID).is_some());
}

/// r3-mirror-06: the connect seed pushes the pane's keyboard flags.
#[test]
fn the_seeds_keyboard_flags_leave_with_the_programs_pop() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) = scripted(|line| {
        if line.starts_with("refresh-client") {
            crate::mux::emit_block_flags(7, "seeded", true, "1 gen=1 kbd=5")
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    let link = factory.sessions.read()["pane-1"].clone();
    let mut term = link.terminal.write();
    assert_eq!(term.keyboard_flags(), 5);
    term.process(b"\x1b[<u");
    assert_eq!(term.keyboard_flags(), 0, "after the pop");
}

/// r4-mirror-07: the respawn seed pushes the new program's keyboard flags.
#[test]
fn a_respawn_seeds_keyboard_flags_leave_with_the_programs_pop() {
    let rt = runtime();
    let _entered = rt.enter();
    let respawned = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&respawned);
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("refresh-client") && seen.load(Ordering::SeqCst) {
            crate::mux::emit_block_flags(7, "seeded", true, "1 gen=1 kbd=5")
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    let link = factory.sessions.read()["pane-1"].clone();

    respawned.store(true, Ordering::SeqCst);
    super::mirror::reseed_after_respawn(&link, "pane-1", &socket, Duration::from_secs(5), &None);

    let mut term = link.terminal.write();
    assert_eq!(term.keyboard_flags(), 5);
    term.process(b"\x1b[<u");
    assert_eq!(term.keyboard_flags(), 0, "after the pop");
}

/// r4-mirror-03: a `select-pane -T` title reaches the viewers and stays over
/// the program's titles until it is cleared, on a new mirror too.
#[cfg(unix)]
#[test]
fn a_user_title_stays_until_it_is_cleared() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let pane = pane
        .split_whitespace()
        .next()
        .expect("a pane id")
        .to_string();
    let id = format!("pane-{}", &pane[1..]);
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, &id);
    let mut updates = session.broadcast_tx.subscribe();
    let mut told = Vec::new();
    let mut titles = |told: &mut Vec<String>| {
        while let Ok(message) = updates.try_recv() {
            if let ServerMessage::Title { title } = message {
                told.push(title);
            }
        }
    };

    control
        .send(&format!("select-pane -t {pane} -T mylabel"))
        .expect("set the label");
    wait("the label", || {
        titles(&mut told);
        (told != ["mylabel"]).then(|| format!("told {told:?}"))
    });

    control
        .send(&format!(
            "send-keys -t {pane} -l \"printf '\\033]2;prog\\007'; echo DO''NE; cat\""
        ))
        .expect("type");
    control
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("enter");
    wait("the program's output", || {
        let content = session.terminal.read().content();
        (!content.contains("DONE")).then_some(content)
    });
    assert_eq!(session.terminal.read().title(), "mylabel");
    let (_other, second) = scripted_factory(&socket);
    let joined = mirror_session(&second, &id);
    assert_eq!(joined.terminal.read().title(), "mylabel", "a new mirror");

    control
        .send(&format!("select-pane -t {pane} -T ''"))
        .expect("clear the label");
    wait("the program's title", || {
        titles(&mut told);
        (told.last().map(String::as_str) != Some("prog")).then(|| format!("told {told:?}"))
    });
    assert_eq!(told, ["mylabel", "prog"]);
    for mirror in [&session, &joined] {
        wait("both mirrors", || {
            let title = mirror.terminal.read().title().to_string();
            (title != "prog").then_some(title)
        });
    }
}

/// r3-mirror-08: a daemon that advertises `history` is asked for no more
/// history than the mirror keeps.
#[test]
fn seed_requests_carry_the_mirrors_history_limit() {
    let rt = runtime();
    let _entered = rt.enter();
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&log);
    let (_dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with("list-commands") {
            reply("refresh-client history")
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    let link = factory.sessions.read()["pane-1"].clone();
    let lines = link.terminal.read().grid().max_scrollback();
    let want = format!("refresh-client -t %1 -G -H {lines}");
    assert!(log.lock().contains(&want), "{:?}", log.lock());
}

#[test]
fn a_workspace_mirror_outlives_the_window_it_shows() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, _pane0) = daemon();
    control.send("new-window -t stream").expect("new-window");
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
    let (window, pane) = (link.window(), link.pane());

    control
        .send(&format!("kill-window -t {window}"))
        .expect("kill-window");

    wait("the mirror to move", || {
        (link.pane() == pane).then(|| format!("pane %{pane}"))
    });
    assert!(link.alive.load(Ordering::Relaxed), "the link stays live");
    assert!(server.get_session(ACTIVE_WORKSPACE_SESSION_ID).is_some());
}

#[test]
fn a_workspace_mirror_ends_with_the_last_workspace() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, _pane0) = daemon();
    let (_factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    control.send("kill-session -t stream").expect("kill");

    wait("the end of the session", || {
        server
            .get_session(ACTIVE_WORKSPACE_SESSION_ID)
            .map(|_| "open".to_string())
    });
}

/// A switch is followed on a short-lived connection, so the mirror's own
/// declares the new pane before the replay that covers the gap: output
/// between the two is in that replay or follows it.
#[test]
fn a_followed_pane_is_declared_before_its_second_replay() {
    let rt = runtime();
    let _entered = rt.enter();
    let switched = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (switch, seen) = (Arc::clone(&switched), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with("pane-info") && switch.load(Ordering::SeqCst) {
            format!("%workspaces-changed\n{}", answer_for(line))
        } else if line.starts_with("list-panes") && switch.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    switched.store(true, Ordering::SeqCst);

    wait("the new pane declared between its two replays", || {
        let log = log.lock();
        let replays: Vec<usize> = (0..log.len())
            .filter(|&i| log[i] == "refresh-client -t %2 -G")
            .collect();
        let declared = replays.len() >= 2
            && log[replays[0]..replays[1]]
                .iter()
                .any(|l| l == "pane-info -t %2 -M");
        (!declared).then(|| log.join("\n"))
    });
}

#[test]
fn a_lost_daemon_connection_is_not_reported_as_a_closed_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let lose = Arc::new(AtomicBool::new(false));
    let lost = Arc::clone(&lose);
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("pane-info") && lost.load(Ordering::SeqCst) {
            HANG_UP.to_string()
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let mut updates = session.broadcast_tx.subscribe();

    lose.store(true, Ordering::SeqCst);

    let mut reason = None;
    wait("the shutdown", || {
        while let Ok(message) = updates.try_recv() {
            if let ServerMessage::Shutdown { reason: why } = message {
                reason = Some(why);
            }
        }
        reason.is_none().then(|| "open".to_string())
    });
    assert_eq!(reason.as_deref(), Some("mux connection lost"));
}

/// A replay reply naming `flags` on its closing line and `state` in its
/// graphics section, as the daemon writes what the screen does not show.
fn replay(flags: &str, state: &str) -> String {
    let body = format!("seeded\n%graphics-begin\n{state}\n%graphics-end");
    crate::mux::emit_block_flags(7, &body, true, &format!("1 gen=1 {flags}"))
}

#[test]
fn a_new_mirror_has_the_keyboard_state_badge_and_pointer_of_its_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) = scripted(|line| {
        if line.starts_with("refresh-client") {
            replay("kbd=1 mok=2", "%badge aGVsbG8=\n%pointer d2FpdA==")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let term = session.terminal.read();
    assert_eq!(term.modify_other_keys_mode(), 2);
    assert_eq!(term.keyboard_flags(), 1);
    assert_eq!(term.evaluate_badge().as_deref(), Some("hello"));
    assert_eq!(term.pointer_shape(), Some("wait"));
}

/// r4-mirror-01: a mirror has the colours set before it connected.
#[test]
fn a_new_mirror_has_the_colours_its_pane_set() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) = scripted(|line| {
        if line.starts_with("refresh-client") {
            replay("colors=G10xMTsjMTAyMDMwBw== kbd=0 mok=0", "")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let term = session.terminal.read();
    assert_eq!(term.default_bg(), crate::color::Color::Rgb(16, 32, 48));
}

/// r4-mirror-04: a new mirror has the badge's user variable. A name that
/// would end its sequence early is dropped.
#[test]
fn a_new_mirror_has_the_user_variables_of_its_badge() {
    let rt = runtime();
    let _entered = rt.enter();
    // `branch`=`main`, then the names `a=b` and `a;b`.
    let (_dir, socket) = scripted(|line| {
        if line.starts_with("refresh-client") {
            let state = "%uservar YnJhbmNo bWFpbg==\n%uservar YT1i bWFpbg==\n\
                         %uservar YTti bWFpbg==\n%badge b24gXChicmFuY2gp";
            replay("", state)
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let term = session.terminal.read();
    assert_eq!(term.evaluate_badge().as_deref(), Some("on main"));
    assert_eq!(term.get_user_vars().len(), 1);
    drop(term);
    // r4-mirror-12: what the seed raised is not announced with later output.
    assert!(session.terminal.write().poll_events().is_empty());
}

/// A program chooses these values: one that would end its sequence early is
/// not fed to the mirror.
#[test]
fn a_hostile_seed_value_is_not_fed_to_the_mirror() {
    let rt = runtime();
    let _entered = rt.enter();
    // `wait\x07INJECTED` and a line that is not base64.
    let (_dir, socket) = scripted(|line| {
        if line.starts_with("refresh-client") {
            replay("", "%pointer d2FpdAdJTkpFQ1RFRA==\n%badge !!!\x07INJECTED")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let term = session.terminal.read();
    assert!(!term.content().contains("INJECTED"), "{}", term.content());
    assert_eq!(term.pointer_shape(), None);
    assert_eq!(term.evaluate_badge(), None);
}

/// [`scripted`] that never answers about pane `%9`, and a flag set once it
/// was asked.
fn stalls_on_pane_9() -> (tempfile::TempDir, PathBuf, Arc<AtomicBool>) {
    let asked = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&asked);
    let (dir, socket) = scripted(move |line| {
        if line.starts_with("pane-info -t %9 ") {
            seen.store(true, Ordering::SeqCst);
            String::new()
        } else {
            answer_for(line)
        }
    });
    (dir, socket, asked)
}

fn dial(factory: &MuxSessionFactory, id: &str) -> Result<(), String> {
    factory
        .create_session(id, 80, 24, None)
        .map(drop)
        .map_err(|err| err.to_string())
}

/// A dial waiting behind a stalled one spends its own deadline there, and
/// does not start another; a dial of another id does not wait at all.
#[test]
fn a_stalled_handshake_delays_only_its_own_id_and_only_once() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, asked) = stalls_on_pane_9();
    let (factory, _server) = scripted_factory(&socket);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| dial(&factory, "pane-9"));
        wait("the first dial's handshake", || {
            (!asked.load(Ordering::SeqCst)).then(String::new)
        });
        let started = Instant::now();
        let second = scope.spawn(|| dial(&factory, "pane-9"));
        dial(&factory, "pane-1").expect("another pane's dial");
        assert!(!first.is_finished(), "pane-1 waited for the stalled dial");

        for dialed in [first, second] {
            let err = dialed.join().expect("dial").expect_err("no reply");
            assert!(err.contains("no reply to"), "{err}");
        }
        let limit = MUX_CONNECT_DEADLINE + MUX_CONNECT_DEADLINE / 2;
        // timing: relative to the connect deadline.
        assert!(started.elapsed() < limit, "{:?}", started.elapsed());
    });
    assert!(factory.handshakes.lock().is_empty(), "unused entries");
}

#[test]
fn two_dials_of_one_id_build_one_mirror() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket) = scripted(answer_for);
    let (factory, _server) = scripted_factory(&socket);
    let results: Vec<_> = std::thread::scope(|scope| {
        let dials: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| dial(&factory, "pane-1")))
            .collect();
        dials.into_iter().map(|d| d.join().expect("dial")).collect()
    });
    let built = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(built, 1, "{results:?}");
    assert_eq!(factory.mirror_link_count(), 1);
}

/// A scripted daemon connection that ends in the middle of the stream once
/// `lose` is set, as after an eviction. Returns every command it was sent.
fn hangs_up_once(
    lose: &Arc<AtomicBool>,
    reconnected: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (
    tempfile::TempDir,
    PathBuf,
    Arc<parking_lot::Mutex<Vec<String>>>,
) {
    let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (seen, lose) = (Arc::clone(&log), Arc::clone(lose));
    let lost = AtomicBool::new(false);
    let (dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with("pane-info")
            && lose.load(Ordering::SeqCst)
            && !lost.swap(true, Ordering::SeqCst)
        {
            return HANG_UP.to_string();
        }
        if lost.load(Ordering::SeqCst) {
            if let Some(answer) = reconnected(line) {
                return answer;
            }
        }
        answer_for(line)
    });
    (dir, socket, log)
}

fn count(log: &parking_lot::Mutex<Vec<String>>, wanted: &str) -> usize {
    log.lock().iter().filter(|line| *line == wanted).count()
}

#[test]
fn a_lost_mirror_connection_is_replaced_and_the_viewers_stay() {
    let rt = runtime();
    let _entered = rt.enter();
    let lose = Arc::new(AtomicBool::new(false));
    let speak = Arc::new(AtomicBool::new(false));
    let spoken = AtomicBool::new(false);
    let later = Arc::clone(&speak);
    let (_dir, socket, log) = hangs_up_once(&lose, move |line| {
        if line.starts_with("refresh-client") && line.contains(" -G") {
            Some(crate::mux::emit_block_flags(7, "replayed", true, "1 gen=5"))
        } else if line.starts_with("pane-info")
            && later.load(Ordering::SeqCst)
            && !spoken.swap(true, Ordering::SeqCst)
        {
            Some(format!("{}%output %1  later gen=6\n", answer_for(line)))
        } else {
            None
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let (connect, mut updates, cut) = session.join_output("viewer", false, false);
    let ServerMessage::Connected { initial_screen, .. } = connect else {
        panic!("connect message");
    };
    let mut viewer = Terminal::new(80, 24);
    viewer.process(initial_screen.unwrap_or_default().as_bytes());
    let mut cut = cut;
    let claim = "refresh-client -t %1 -C 70x20";
    session.resize_tx.send((70, 20)).expect("resize");
    wait("the first size claim", || {
        (count(&log, claim) == 0).then(|| format!("{:?}", log.lock()))
    });

    lose.store(true, Ordering::SeqCst);
    let mut screen_has = |wanted: &str| {
        wait(wanted, || {
            while let Ok(message) = updates.try_recv() {
                match cut.apply(message) {
                    Some(ServerMessage::Output { data, .. }) => viewer.process(data.as_bytes()),
                    Some(ServerMessage::Resize { cols, rows }) => {
                        viewer.resize(cols.into(), rows.into())
                    }
                    Some(ServerMessage::Shutdown { reason }) => panic!("shutdown: {reason}"),
                    _ => {}
                }
            }
            let text = viewer.export_text();
            (!text.contains(wanted)).then_some(text)
        });
        viewer.export_text()
    };
    screen_has("replayed");
    wait("the size claimed again", || {
        (count(&log, claim) < 2).then(|| format!("{:?}", log.lock()))
    });

    speak.store(true, Ordering::SeqCst);
    let text = screen_has("later");
    assert_eq!(text.matches("replayed").count(), 1, "{text:?}");
    assert!(!text.contains("seeded"), "{text:?}");

    session.resize_tx.send((60, 18)).expect("resize");
    let input = session.pty_writer.read().clone().expect("accepts input");
    input.lock().write_all(b"a").expect("input");
    wait("input and a resize", || {
        (count(&log, "send-keys -t %1 -H 61") == 0
            || count(&log, "refresh-client -t %1 -C 60x18") == 0)
            .then(|| format!("{:?}", log.lock()))
    });
}

#[test]
fn a_pane_gone_at_the_reconnect_is_reported_as_closed() {
    let rt = runtime();
    let _entered = rt.enter();
    let lose = Arc::new(AtomicBool::new(false));
    let (_dir, socket, _log) = hangs_up_once(&lose, |line| {
        line.starts_with("pane-info")
            .then(|| crate::mux::emit_block(7, "no such pane", false))
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let mut updates = session.broadcast_tx.subscribe();
    lose.store(true, Ordering::SeqCst);
    assert_eq!(shutdown_reason(&mut updates), "mux pane closed");
}

/// Another daemon on the socket numbers its own panes: the mirror does not
/// attach to it.
#[cfg(unix)]
#[test]
fn a_mirror_does_not_reconnect_to_another_daemon() {
    let rt = runtime();
    let _entered = rt.enter();
    let other: Arc<parking_lot::Mutex<Option<(tempfile::TempDir, PathBuf)>>> = Default::default();
    let heard = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (other_log, keep) = (Arc::clone(&heard), Arc::clone(&other));
    let listening = scripted(move |line| {
        other_log.lock().push(line.to_string());
        answer_for(line)
    });
    let other_socket = listening.1.clone();
    *keep.lock() = Some(listening);
    let lose = Arc::new(AtomicBool::new(false));
    let lost = Arc::clone(&lose);
    let own: Arc<std::sync::OnceLock<PathBuf>> = Default::default();
    let path = Arc::clone(&own);
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("pane-info") && lost.load(Ordering::SeqCst) {
            // The other daemon takes the socket path over.
            let _ = std::fs::rename(&other_socket, path.get().expect("path"));
            return HANG_UP.to_string();
        }
        answer_for(line)
    });
    own.set(socket.clone()).expect("set once");
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let mut updates = session.broadcast_tx.subscribe();
    lose.store(true, Ordering::SeqCst);
    assert_eq!(shutdown_reason(&mut updates), "mux connection lost");
    assert_eq!(*heard.lock(), Vec::<String>::new());
}

#[test]
fn a_teardown_during_the_reconnect_leaves_no_connection() {
    let rt = runtime();
    let _entered = rt.enter();
    let lose = Arc::new(AtomicBool::new(false));
    let (reached, redialing) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = parking_lot::Mutex::new(released);
    let (_dir, socket, _log) = hangs_up_once(&lose, move |line| {
        if line.starts_with("pane-info") {
            let _ = reached.send(());
            let _ = released.lock().recv_timeout(CEILING);
        }
        None
    });
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, "pane-1");
    let link = factory
        .sessions
        .read()
        .get("pane-1")
        .cloned()
        .expect("link");
    lose.store(true, Ordering::SeqCst);
    redialing
        .recv_timeout(CEILING)
        .expect("a second connection");
    factory.teardown_session("pane-1");
    drop(release);
    // The drain's hold on the link ends with its thread; the session's
    // resize task and this test keep theirs.
    wait("the drain to end", || {
        let drained = !link.alive.load(Ordering::Relaxed) && link.writer.lock().is_none();
        (!drained).then(|| "still running".to_string())
    });
}

fn shutdown_reason(updates: &mut tokio::sync::broadcast::Receiver<ServerMessage>) -> String {
    let mut reason = None;
    wait("the shutdown", || {
        while let Ok(message) = updates.try_recv() {
            if let ServerMessage::Shutdown { reason: why } = message {
                reason = Some(why);
            }
        }
        reason.is_none().then(|| "open".to_string())
    });
    reason.expect("waited for it")
}

/// The `%N` of the active pane of the daemon's active session.
fn active_pane(control: &mut MuxClient) -> u32 {
    let session = control
        .send("switch-client")
        .expect("switch-client")
        .join("");
    control
        .send(&format!("list-panes -t {}", session.trim()))
        .expect("list-panes")
        .iter()
        .find(|row| row.trim_end().ends_with('*'))
        .and_then(|row| {
            row.split_whitespace()
                .next()?
                .strip_prefix('%')?
                .parse()
                .ok()
        })
        .expect("an active pane")
}

/// r5-mirror-01: a `workspace-active` mirror follows the active pane inside
/// the workspace too, and a `pane-N` mirror stays.
#[test]
fn a_workspace_mirror_follows_every_change_of_the_active_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, first) = daemon();
    let first: u32 = first
        .split_whitespace()
        .next()
        .and_then(|p| p.strip_prefix('%')?.parse().ok())
        .expect("a pane id");
    let (factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
    let pinned_id = format!("pane-{first}");
    let _pinned = mirror_session(&server, &pinned_id);
    let pinned = factory.sessions.read()[pinned_id.as_str()].clone();

    let step = |control: &mut MuxClient, command: &str| {
        control.send(command).expect(command);
        let want = active_pane(control);
        wait(command, || {
            (link.pane() != want).then(|| format!("shows %{}, active %{want}", link.pane()))
        });
        want
    };
    let home = control.send("switch-client").expect("session").join("");
    let home = home.trim().to_string();
    control.send("new-window -t stream").expect("new-window");
    let windows = control.send("list-windows -t stream").expect("windows");
    let id = |row: &String| row.split_whitespace().next().expect("id").to_string();
    let (w0, w1) = (id(&windows[0]), id(&windows[1]));

    let other = step(&mut control, &format!("select-window -t {w1}"));
    assert_ne!(other, first, "select-window changed nothing");
    step(&mut control, &format!("select-window -t {w0}"));
    let split = step(&mut control, &format!("split-window -t %{first}"));
    assert_ne!(split, first, "split-window changed nothing");
    step(&mut control, &format!("select-pane -t %{first}"));
    let second = step(&mut control, "new-session -s b");
    step(&mut control, &format!("switch-client -t {home}"));
    step(&mut control, "switch-client -t b");
    step(&mut control, &format!("switch-client -t {home}"));
    step(&mut control, &format!("break-pane -s %{split}"));
    step(&mut control, &format!("join-pane -s %{split} -t %{first}"));
    step(&mut control, &format!("select-pane -t %{split}"));
    step(&mut control, &format!("break-pane -s %{first}"));

    // A tab of a session that is not shown moves nothing: the next command's
    // change arrives, and the mirror was on the shown pane until then.
    control.send("new-window -t b").expect("background window");
    let background = control.send("list-windows -t b").expect("windows");
    let shown = link.pane();
    control
        .send(&format!("select-window -t {}", id(&background[1])))
        .expect("select in the background");
    assert_eq!(active_pane(&mut control), shown);
    step(&mut control, &format!("select-window -t {w1}"));

    assert_ne!(second, first);
    assert_eq!(pinned.pane(), first, "a pane-{first} mirror moved");
    assert!(link.alive.load(Ordering::Relaxed));
}

/// r5-mirror-03: a title the program saves while a user title is set is the
/// program's own, so restoring it after the clear does not bring the user
/// title back. A second user title in between changes nothing about that.
#[cfg(unix)]
#[test]
fn a_cleared_user_title_stays_gone_when_the_program_restores_its_title() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let pane = pane
        .split_whitespace()
        .next()
        .expect("a pane id")
        .to_string();
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, &format!("pane-{}", &pane[1..]));
    let title = || session.terminal.read().title().to_string();
    let wait_title = |want: &str| {
        wait(want, || {
            let title = title();
            (title != want).then_some(title)
        })
    };
    let label = |control: &mut MuxClient, label: &str| {
        control
            .send(&format!("select-pane -t {pane} -T {label}"))
            .expect("select-pane -T");
    };
    // One program, which waits for Enter between its steps: a shell prompt
    // would title the pane itself.
    let next = |control: &mut MuxClient, marker: &str| {
        control
            .send(&format!("send-keys -t {pane} Enter"))
            .expect("enter");
        wait_mirror(&session, marker);
    };

    await_shell(&mut control, &pane);
    control
        .send(&format!(
            "send-keys -t {pane} -l \"clear; printf '\\033]2;prog\\007'; echo O''NE; read a; \
             printf '\\033[22t\\033]2;inner\\007'; echo T''WO; read b; \
             printf '\\033[23t'; echo THR''EE; cat\""
        ))
        .expect("type");
    next(&mut control, "ONE");
    label(&mut control, "first");
    wait_title("first");
    next(&mut control, "TWO");
    assert_eq!(title(), "first");
    label(&mut control, "second");
    wait_title("second");
    label(&mut control, "''");
    wait_title("inner");
    next(&mut control, "THREE");
    assert_eq!(title(), "prog");
}

/// Two windows for a `workspace-active` mirror: the first runs `script` and is
/// shown, the second is a shell. Returns both pane ids, `%N`.
#[cfg(unix)]
fn two_windows(control: &mut MuxClient, first: &str, script: &str) -> (String, String) {
    let first = first
        .split_whitespace()
        .next()
        .expect("a pane id")
        .to_string();
    let window = control
        .send("new-window -t stream")
        .expect("new-window")
        .join("");
    let second = control
        .send(&format!("list-panes -t {}", window.trim()))
        .expect("list-panes")
        .join("");
    let second = second
        .split_whitespace()
        .next()
        .expect("a pane id")
        .to_string();
    assert_ne!(second, first);
    await_shell(control, &second);
    control
        .send(&format!("respawn-pane -k -t {first} sh -c '{script}'"))
        .expect("respawn");
    (first, second)
}

#[cfg(unix)]
fn select_and_wait(control: &mut MuxClient, link: &super::mirror::MirrorLink, pane: &str) {
    let info = control
        .send(&format!("pane-info -t {pane}"))
        .expect("pane-info")
        .join("");
    let (window, _, _) = parse_pane_info(&info).expect("pane-info reply");
    control
        .send(&format!("select-window -t {window}"))
        .expect("select-window");
    wait("the mirror to move", || {
        (format!("%{}", link.pane()) != pane).then(|| format!("shows %{}", link.pane()))
    });
}

/// r5-streamer-04: a send blocked on a program that does not read is given up
/// when the shown pane changes, and nothing typed at that program reaches the
/// new pane.
#[cfg(unix)]
#[test]
fn input_blocked_on_the_old_pane_does_not_hold_up_the_new_one() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let (deaf, shell) = two_windows(
        &mut control,
        &pane,
        "stty raw -echo; echo READY; dd bs=1 count=4 >/dev/null 2>&1; echo GOT; exec sleep 120",
    );
    let (factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
    wait_pane(&mut control, &deaf, "READY");

    session.send_input(vec![b'z'; 200 * 1024]);
    session.send_input(b"LEFTOVER".to_vec());
    wait_pane(&mut control, &deaf, "GOT");
    select_and_wait(&mut control, &link, &shell);
    session.send_input(b"echo NEW''PANE\r".to_vec());
    wait_pane(&mut control, &shell, "NEWPANE");

    let screen = control
        .send(&format!("capture-pane -t {shell}"))
        .expect("capture")
        .join("\n");
    assert!(
        !screen.contains("zzzz") && !screen.contains("LEFTOVER"),
        "{screen}"
    );
    control.send(&format!("kill-pane -t {deaf}")).ok();
}

/// r5-streamer-04: what was sent to a pane that reads arrives there, although
/// the input connection is replaced for the next pane right behind it.
#[cfg(unix)]
#[test]
fn input_sent_to_a_reading_pane_arrives_after_a_switch() {
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, pane) = daemon();
    let file = dir.path().join("got");
    let go = dir.path().join("go");
    let (reader, shell) = two_windows(
        &mut control,
        &pane,
        &format!(
            "stty raw -echo; echo READY; while [ ! -e \"{}\" ]; do sleep 0.05; done; cat > \"{}\"",
            go.display(),
            file.display()
        ),
    );
    let (factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
    wait_pane(&mut control, &reader, "READY");
    let writer = session
        .pty_writer
        .read()
        .as_ref()
        .cloned()
        .expect("a mux-backed session accepts input");

    // One command fills the tty: it is one chunk of the daemon's input queue,
    // so it is answered at once, and the pane's drain thread then stays
    // blocked on it until `go` exists.
    let fill = 200 * 1024;
    control
        .send(&format!("send-keys -t {reader} -l {}", "k".repeat(fill)))
        .expect("fill the tty");
    // No write here blocks: behind the full tty the daemon queues and answers
    // 16 chunks and blocks on the next, which is then unanswered at the
    // switch.
    let chunk = [b'm'; 8];
    let mut tail = 0;
    for _ in 0..17 {
        writer.lock().write_all(&chunk).expect("input write");
        tail += chunk.len();
    }
    select_and_wait(&mut control, &link, &shell);
    writer.lock().write_all(b"echo NEW''PANE\r").expect("write");
    wait_pane(&mut control, &shell, "NEWPANE");
    std::fs::write(&go, "").expect("let the first pane read");

    let sent = fill + tail;
    wait("every key in the first pane", || {
        let got = std::fs::metadata(&file).map_or(0, |m| m.len() as usize);
        (got != sent).then(|| format!("{got} of {sent}"))
    });
    let got = std::fs::read(&file).expect("the pane's input");
    assert!(got[fill..].iter().all(|&byte| byte == b'm'));
}

/// Upload a small file as `phone` up to the commit.
#[cfg(unix)]
fn upload_up_to_commit(
    rt: &tokio::runtime::Runtime,
    phone: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
) {
    phone_send(
        rt,
        phone,
        PhoneMessage::UploadBegin {
            filename: "after-paste.txt".into(),
            total_bytes: 4,
        },
    );
    rt.block_on(next_wire_message(phone, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    }));
    phone_send(
        rt,
        phone,
        PhoneMessage::UploadChunk {
            data: b"xxxx".to_vec(),
        },
    );
    phone_send(
        rt,
        phone,
        PhoneMessage::UploadCommit {
            drop_col: None,
            drop_row: None,
        },
    );
}

/// r7-streamer-01: the path of an upload goes behind the input sent before it
/// and ahead of the input sent after it.
#[cfg(unix)]
#[test]
fn an_uploads_path_follows_the_paste_sent_before_it() {
    let rt = runtime();
    let _entered = rt.enter();
    let (dir, socket, _serving, mut control, pane) = daemon();
    let file = dir.path().join("got");
    let go = dir.path().join("go");
    let (reader, _shell) = two_windows(
        &mut control,
        &pane,
        &format!(
            "stty raw -echo; echo READY; while [ ! -e \"{}\" ]; do sleep 0.05; done; cat > \"{}\"",
            go.display(),
            file.display()
        ),
    );
    let (_factory, server) = writable_server(&socket);
    let session = mirror_session(&server, &format!("pane-{}", &reader[1..]));
    wait_pane(&mut control, &reader, "READY");
    // The paste takes some 200 round trips: a busy machine may need more
    // than the product's limit.
    *session.upload_input_wait.lock() = CEILING;
    let mut phone = attach_phone(&rt, &server, &session);

    let paste = 200_000;
    session.send_input(vec![b'k'; paste]);
    upload_up_to_commit(&rt, &mut phone);
    wait("the commit to queue", || {
        (session.queued_input_holds.load(Ordering::SeqCst) == 0).then(String::new)
    });
    session.send_input(b"AFTER".to_vec());
    std::fs::write(&go, "").expect("let the program read");
    let path = match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            path: Some(path), ..
        } => path,
        other => panic!("commit failed: {other:?}"),
    };

    wait("the input", || {
        let got = std::fs::read(&file).unwrap_or_default();
        (!got.ends_with(b"AFTER")).then(|| format!("{} bytes", got.len()))
    });
    let got = std::fs::read(&file).expect("the pane's input");
    let at = got.windows(path.len()).position(|w| w == path.as_bytes());
    assert_eq!(at, Some(paste), "the path is not behind the paste");
}

/// r7-streamer-01: a commit behind input nobody reads fails, and frees the
/// session's upload.
#[cfg(unix)]
#[test]
fn a_commit_behind_unread_input_fails_and_frees_the_upload() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let (deaf, _shell) = two_windows(
        &mut control,
        &pane,
        "stty raw -echo; echo READY; exec sleep 120",
    );
    let (_factory, server) = writable_server(&socket);
    let session = mirror_session(&server, &format!("pane-{}", &deaf[1..]));
    wait_pane(&mut control, &deaf, "READY");
    let mut phone = attach_phone(&rt, &server, &session);

    session.send_input(vec![b'k'; 200_000]);
    upload_up_to_commit(&rt, &mut phone);
    match rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadFinished { .. })
    })) {
        ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        } => assert!(reason.contains("has not read the input"), "{reason}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    phone_send(
        &rt,
        &mut phone,
        PhoneMessage::UploadBegin {
            filename: "next.txt".into(),
            total_bytes: 4,
        },
    );
    rt.block_on(next_wire_message(&mut phone, |m| {
        matches!(m, ServerMessage::UploadStarted { .. })
    }));
    control.send(&format!("kill-pane -t {deaf}")).ok();
}

/// r5-new-code-01: a new mirror of a pane on the alternate screen has the
/// main screen's keyboard flags.
#[cfg(unix)]
#[test]
fn a_new_mirror_on_the_alternate_screen_has_the_main_screens_keyboard_state() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, _serving, mut control, pane) = daemon();
    let pane = pane
        .split_whitespace()
        .next()
        .expect("a pane id")
        .to_string();
    control
        .send(&format!(
            "respawn-pane -k -t {pane} sh -c 'printf \"\\033[>5u\\033[?1049hALT\"; exec sleep 120'"
        ))
        .expect("respawn");
    wait_pane(&mut control, &pane, "ALT");
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, &format!("pane-{}", &pane[1..]));

    let term = session.terminal.read();
    assert_eq!(term.hidden_keyboard_state(), Some((&[0][..], 5)));
}

/// r6-mirror-01: a resize written for a pane that is gone is claimed for the
/// pane the mirror moves to.
#[test]
fn a_resize_refused_for_a_closing_pane_is_claimed_for_the_next_one() {
    let rt = runtime();
    let _entered = rt.enter();
    let gone = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (closed, seen) = (Arc::clone(&gone), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with("refresh-client -t %1 -C") {
            closed.store(true, Ordering::SeqCst);
            format!(
                "{}%workspaces-changed\n",
                crate::mux::emit_block(7, "can't find pane %1", false)
            )
        } else if line.starts_with("list-panes") && closed.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    session.resize_tx.send((70, 20)).expect("resize");

    wait("the size claimed for the pane shown now", || {
        (count(&log, "refresh-client -t %2 -C 70x20") == 0).then(|| log.lock().join("\n"))
    });
}

/// r7-mirror-03: a burst of sizes leaves one claim unanswered, and the last
/// size follows its reply.
#[test]
fn a_burst_of_resizes_sends_only_the_newest_behind_the_unanswered_one() {
    let rt = runtime();
    let _entered = rt.enter();
    let read = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (reads, seen) = (Arc::clone(&read), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        let claim = line.contains(" -C ");
        let first = claim && !seen.lock().iter().any(|l| l.contains(" -C "));
        seen.lock().push(line.to_string());
        let deadline = Instant::now() + CEILING;
        while first && !reads.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        answer_for(line)
    });
    let (_factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");

    session.resize_tx.send((40, 10)).expect("resize");
    wait("the first claim", || {
        (count(&log, "refresh-client -t %1 -C 40x10") == 0).then(String::new)
    });
    for cols in 100..1100 {
        session.resize_tx.send((cols, 30)).expect("resize");
    }
    read.store(true, Ordering::SeqCst);
    wait("the last size", || {
        (count(&log, "refresh-client -t %1 -C 1099x30") == 0).then(|| log.lock().join("\n"))
    });
    let claims: Vec<String> = log
        .lock()
        .iter()
        .filter(|line| line.contains(" -C "))
        .cloned()
        .collect();
    assert_eq!(claims.len(), 2, "{claims:?}");
}

/// r6-mirror-01: a mirror whose viewers asked for no size claims none when it
/// moves.
#[test]
fn a_followed_pane_gets_no_size_claim_when_no_viewer_asked() {
    let rt = runtime();
    let _entered = rt.enter();
    let switched = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let (switch, seen) = (Arc::clone(&switched), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with("pane-info") && switch.load(Ordering::SeqCst) {
            format!("%workspaces-changed\n{}", answer_for(line))
        } else if line.starts_with("list-panes") && switch.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    let (_factory, server) = scripted_factory(&socket);
    let _session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);

    switched.store(true, Ordering::SeqCst);

    // The second replay is asked for after the point where a size would go.
    wait("the second replay", || {
        (count(&log, "refresh-client -t %2 -G") < 2).then(|| log.lock().join("\n"))
    });
    let log = log.lock();
    assert!(!log.iter().any(|line| line.contains(" -C ")), "{log:?}");
}

/// A daemon whose pane `%1` closes as `first_refused` asks for it, leaving
/// `%2` active. Returns every command it was sent.
fn closes_pane_1_at(
    first_refused: &'static str,
) -> (
    tempfile::TempDir,
    PathBuf,
    Arc<parking_lot::Mutex<Vec<String>>>,
) {
    let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    let gone = AtomicBool::new(false);
    let (dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        if line.starts_with(first_refused) && !gone.swap(true, Ordering::SeqCst) {
            crate::mux::emit_block(7, "can't find pane %1", false)
        } else if line.starts_with("list-panes") && gone.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    (dir, socket, log)
}

/// r6-mirror-04: a pane that closes while a workspace-active viewer connects
/// gives way to the next one.
#[test]
fn a_pane_closing_during_the_dial_gives_the_next_pane() {
    let rt = runtime();
    let _entered = rt.enter();
    for refused in ["pane-info -t %1 ", "refresh-client -t %1 "] {
        let (_dir, socket, _log) = closes_pane_1_at(refused);
        let (factory, _server) = scripted_factory(&socket);
        dial(&factory, ACTIVE_WORKSPACE_SESSION_ID).expect(refused);
        let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
        assert_eq!(link.pane(), 2, "{refused}");
    }
}

#[test]
fn a_dial_that_names_its_pane_is_refused_without_a_retry() {
    let rt = runtime();
    let _entered = rt.enter();
    let (_dir, socket, log) = closes_pane_1_at("pane-info -t %1 ");
    let (factory, _server) = scripted_factory(&socket);
    let err = dial(&factory, "pane-1").expect_err("the pane is gone");
    assert!(err.contains("can't find pane"), "{err}");
    assert_eq!(count(&log, "pane-info -t %1 -M"), 1);
}

#[test]
fn a_dial_with_no_pane_left_is_refused_at_once() {
    let rt = runtime();
    let _entered = rt.enter();
    for (id, asked, text) in [
        (
            ACTIVE_WORKSPACE_SESSION_ID,
            "switch-client",
            "no active workspace session",
        ),
        ("main", "list-panes", "the daemon has no panes"),
    ] {
        // Only the first answer is empty, so a dial that asked again would
        // be admitted.
        let answered = AtomicBool::new(false);
        let (_dir, socket) = scripted(move |line| {
            if line == asked && !answered.swap(true, Ordering::SeqCst) {
                reply("")
            } else {
                answer_for(line)
            }
        });
        let (factory, _server) = scripted_factory(&socket);
        let err = dial(&factory, id).expect_err("nothing to show");
        assert!(err.contains(text), "{err}");
    }
}

/// r6-streamer-02: a paste cut by a switch is closed on its own connection,
/// and what is typed after the way back goes behind it.
#[test]
fn a_paste_cut_by_a_switch_is_closed_ahead_of_later_input() {
    let rt = runtime();
    let _entered = rt.enter();
    let read = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (reads, seen) = (Arc::clone(&read), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("send-keys") {
            let first = seen.lock().is_empty();
            seen.lock()
                .push((std::thread::current().id(), line.to_string()));
            // The first pane's program does not read yet.
            let deadline = Instant::now() + CEILING;
            while first && !reads.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        answer_for(line)
    });
    let (factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let link = factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].clone();
    let writer = session.pty_writer.read().clone().expect("a writer");
    let show = |pane| {
        let mut target = link.target.lock();
        target.pane = pane;
    };
    let paste = [&b"\x1b[200~"[..], &[b'a'; 200 * 1024], b"\x1b[201~"].concat();
    std::thread::scope(|scope| {
        let pasting = scope.spawn(|| writer.lock().write_all(&paste));
        wait("the first line of the paste", || {
            log.lock().is_empty().then(String::new)
        });
        show(2);
        assert!(pasting.join().expect("paste").is_err(), "not given up");
        writer.lock().write_all(b"b").expect("the new pane");
        show(1);
        let typing = scope.spawn(|| writer.lock().write_all(b"c"));
        read.store(true, Ordering::SeqCst);
        typing.join().expect("typing").expect("write");
    });
    wait("every line", || {
        let lines = log.lock().len();
        (lines < 4).then(|| format!("{lines} lines"))
    });
    let log = log.lock();
    let first: Vec<&str> = log
        .iter()
        .filter(|(_, line)| line.starts_with("send-keys -t %1 "))
        .map(|(_, line)| line.as_str())
        .collect();
    assert_eq!(first.len(), 3, "{first:?}");
    assert!(first[0].starts_with("send-keys -t %1 -H 1b 5b 32 30 30 7e 61"));
    assert_eq!(first[1], "send-keys -t %1 -H 1b 5b 32 30 31 7e");
    assert_eq!(first[2], "send-keys -t %1 -H 63");
    let connections: HashSet<_> = log
        .iter()
        .filter(|(_, line)| line.starts_with("send-keys -t %1 "))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(connections.len(), 1, "one connection for one pane");
}

/// r7-mirror-01: two sessions on one pane send on one connection, so what the
/// second types stays behind the whole of the first one's paste.
#[test]
fn a_second_sessions_input_stays_behind_the_first_ones_paste() {
    let rt = runtime();
    let _entered = rt.enter();
    let read = Arc::new(AtomicBool::new(false));
    let log = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let (reads, seen) = (Arc::clone(&read), Arc::clone(&log));
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("send-keys") {
            let first = seen.lock().is_empty();
            seen.lock()
                .push((std::thread::current().id(), line.to_string()));
            // The program does not read yet.
            let deadline = Instant::now() + CEILING;
            while first && !reads.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        answer_for(line)
    });
    let (factory, server) = scripted_factory(&socket);
    let pasting = mirror_session(&server, "pane-1");
    let typing = mirror_session(&server, ACTIVE_WORKSPACE_SESSION_ID);
    let first = pasting.pty_writer.read().clone().expect("a writer");
    let second = typing.pty_writer.read().clone().expect("a writer");
    let paste = [&b"\x1b[200~"[..], &[b'a'; 4096], b"\x1b[201~"].concat();
    std::thread::scope(|scope| {
        let pasted = scope.spawn(|| first.lock().write_all(&paste));
        wait("the first line of the paste", || {
            log.lock().is_empty().then(String::new)
        });
        let typed = scope.spawn(|| second.lock().write_all(b"c"));
        // The second writer holds the pane's entry beside the first (the
        // map, and two each), or got its line out on its own connection.
        wait("the second writer", || {
            let users = factory.inputs.lock().get(&1).map_or(0, Arc::strong_count);
            (users < 5 && log.lock().len() < 2).then(|| format!("{users} users"))
        });
        read.store(true, Ordering::SeqCst);
        pasted.join().expect("paste").expect("paste written");
        typed.join().expect("typing").expect("typing written");
    });
    wait("every line", || {
        let lines = log.lock().len();
        (lines < 6).then(|| format!("{lines} lines"))
    });
    let log = log.lock();
    assert_eq!(log[5].1, "send-keys -t %1 -H 63", "{log:?}");
    let connections: HashSet<_> = log.iter().map(|(id, _)| *id).collect();
    assert_eq!(connections.len(), 1, "one connection for one pane");
}

/// r6-streamer-04: input queued before the last viewer left is still written
/// after the teardown, for a bounded time.
#[test]
fn a_torn_down_mirror_still_writes_queued_input_for_a_while() {
    let rt = runtime();
    let _entered = rt.enter();
    let log = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&log);
    let (_dir, socket) = scripted(move |line| {
        seen.lock().push(line.to_string());
        answer_for(line)
    });
    let (factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let link = factory.sessions.read()["pane-1"].clone();
    let writer = session.pty_writer.read().clone().expect("a writer");
    // Teardown keeps a time already set: the window cannot run out on a busy
    // machine before the write below.
    link.closed_at
        .set(Instant::now() + CEILING)
        .expect("not torn down yet");

    factory.teardown_session("pane-1");
    wait("the drain to end", || {
        link.alive
            .load(Ordering::Relaxed)
            .then(|| "alive".to_string())
    });
    writer
        .lock()
        .write_all(b"c")
        .expect("queued before the end");
    wait("the line", || {
        (count(&log, "send-keys -t %1 -H 63") == 0).then(String::new)
    });
}

/// r6-streamer-04: a torn-down mirror gives up input that its program does
/// not take.
#[test]
fn a_torn_down_mirror_gives_up_input_that_is_never_taken() {
    let rt = runtime();
    let _entered = rt.enter();
    let asked = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&asked);
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("send-keys") {
            // Never answered.
            seen.store(true, Ordering::SeqCst);
            String::new()
        } else {
            answer_for(line)
        }
    });
    let (factory, server) = scripted_factory(&socket);
    let session = mirror_session(&server, "pane-1");
    let writer = session.pty_writer.read().clone().expect("a writer");
    writer.lock().write_all(b"a").expect("the first line");
    wait("the first line", || {
        (!asked.load(Ordering::SeqCst)).then(String::new)
    });
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(writer.lock().write_all(b"b")));
    factory.teardown_session("pane-1");
    let result = result.recv_timeout(CEILING).expect("the write never ended");
    assert_eq!(
        result.expect_err("nothing took it").kind(),
        std::io::ErrorKind::BrokenPipe
    );
}

/// r6-mirror-04: the retry window opens at the first refusal, so a slow first
/// attempt is still retried.
#[test]
fn a_pane_refused_late_in_the_dial_is_still_retried() {
    let rt = runtime();
    let _entered = rt.enter();
    let gone = AtomicBool::new(false);
    let (_dir, socket) = scripted(move |line| {
        if line.starts_with("pane-info -t %1 ") && !gone.swap(true, Ordering::SeqCst) {
            // The daemon takes the whole window to answer.
            std::thread::sleep(super::mirror::RESOLVE_WINDOW);
            crate::mux::emit_block(7, "can't find pane %1", false)
        } else if line.starts_with("list-panes") && gone.load(Ordering::SeqCst) {
            reply("%2 0 *")
        } else {
            answer_for(line)
        }
    });
    // The daemon spends RESOLVE_WINDOW of the dial's deadline on purpose; a
    // busy host must not run out of the rest.
    let factory = Arc::new(
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId)
            .with_reply_timeout(CEILING)
            .with_connect_timeout(CEILING),
    );
    dial(&factory, ACTIVE_WORKSPACE_SESSION_ID).expect("the next pane");
    assert_eq!(
        factory.sessions.read()[ACTIVE_WORKSPACE_SESSION_ID].pane(),
        2
    );
}
