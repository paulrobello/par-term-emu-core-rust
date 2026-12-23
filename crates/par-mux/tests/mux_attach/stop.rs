//! SIGTSTP leaves the terminal as a detach does and stops the client; a
//! continue sets it up again and repaints.

use super::client::host_terminal;
use super::*;

/// The daemon's pane reporting a host is left with while the client runs.
const MODES: &str = r"printf '\033[>5u\033[?1000h\033[?2004h'; echo MODES''ON";

fn signal(pid: u32, signal: libc::c_int) {
    // SAFETY: signals a child this test spawned and has not reaped.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, signal) }, 0);
}

/// Wait for the client to stop, without reaping it.
fn wait_stopped(pid: u32) {
    let deadline = Instant::now() + common::CEILING;
    loop {
        let mut status = 0;
        // SAFETY: valid status pointer, a child of this process.
        let got = unsafe {
            libc::waitpid(
                pid as libc::pid_t,
                &mut status,
                libc::WUNTRACED | libc::WNOHANG,
            )
        };
        if got == pid as libc::pid_t && libc::WIFSTOPPED(status) {
            return;
        }
        assert!(Instant::now() < deadline, "the client did not stop");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn cooked(host: &AttachHost) -> bool {
    let termios = host.master.get_termios().expect("termios");
    termios.local_flags.bits() & libc::ICANON != 0
}

fn drain(host: &AttachHost, seen: &mut Vec<u8>) {
    while let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(200)) {
        seen.extend(bytes);
    }
}

/// A running client with a pane that turned modes on, and everything the
/// host has received.
fn client_with_modes(
    tag: &str,
    mode: &str,
) -> (
    MuxFixture,
    common::DaemonGuard,
    par_mux::mux::MuxClient,
    String,
    AttachHost,
    Vec<u8>,
) {
    let (fixture, daemon, mut client) = fixture_with_session(tag);
    let pane = session_first_pane(&mut client, "$0");
    let (host, _stderr) = spawn_attach_mode(&fixture, &["-t", &pane], mode);
    // Modes sent before the first draw would arrive in the replay, which
    // does not carry them all.
    // The status row names the session once the client has drawn. Render
    // mode writes it cell by cell, so this reads the screen.
    let mut seen = Vec::new();
    let deadline = Instant::now() + common::CEILING;
    while !host_terminal(&seen).content().contains("att") {
        assert!(Instant::now() < deadline, "{tag}: nothing drawn");
        if let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
    client
        .send(&format!("send-keys -t {pane} -l \"{MODES}\""))
        .expect("send-keys");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("Enter");
    seen.extend(expect_output(
        &host,
        b"MODESON",
        Duration::from_secs(20),
        "the pane's modes",
    ));
    (fixture, daemon, client, pane, host, seen)
}

/// Stop the client and check what the shell gets.
fn stop(host: &AttachHost, seen: &mut Vec<u8>, pid: u32) {
    signal(pid, libc::SIGTSTP);
    wait_stopped(pid);
    drain(host, seen);
    let term = host_terminal(seen);
    assert_eq!(term.keyboard_flags(), 0, "keyboard reporting is off");
    assert!(!term.bracketed_paste());
    assert_eq!(
        term.mouse_mode(),
        par_term_emu_core::terminal::Terminal::new(1, 1).mouse_mode()
    );
    assert!(!term.is_alt_screen_active());
    assert!(cooked(host), "the terminal is in cooked mode");
}

/// Continue, and check that the screen and the status row are drawn again
/// and that input reaches the pane.
fn resume(
    host: &mut AttachHost,
    seen: &mut Vec<u8>,
    pid: u32,
    client: &mut par_mux::mux::MuxClient,
    pane: &str,
) {
    // What the shell printed meanwhile.
    seen.extend_from_slice(b"\x1b[2J\x1b[Hshell output");
    let from = seen.len();
    signal(pid, libc::SIGCONT);
    let deadline = Instant::now() + common::CEILING;
    loop {
        let after = plain_text(&seen[from..]);
        let screen = host_terminal(seen).content();
        if after.contains("MODESON") && screen.contains("att") && !cooked(host) {
            break;
        }
        assert!(Instant::now() < deadline, "no repaint: {after:?}");
        if let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
    drain(host, seen);
    assert!(!host_terminal(seen).content().contains("shell output"));
    host.to_child
        .write_all(b"echo AFTER''CONT\r")
        .expect("type");
    let deadline = Instant::now() + common::CEILING;
    while !client
        .send(&format!("capture-pane -t {pane} -p"))
        .expect("capture")
        .concat()
        .contains("AFTERCONT")
    {
        assert!(Instant::now() < deadline, "input does not reach the pane");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn passthrough_stops_clean_and_repaints_on_continue() {
    let (_fixture, _daemon, mut client, pane, mut host, mut seen) =
        client_with_modes("ptstop", "passthrough");
    let pid = host.child.process_id().expect("pid");
    // Twice: the handler stays, and so does what it restores.
    for _ in 0..2 {
        stop(&host, &mut seen, pid);
        resume(&mut host, &mut seen, pid, &mut client, &pane);
        let term = host_terminal(&seen);
        assert_eq!(term.keyboard_flags(), 5, "the pane's keyboard reporting");
        assert!(term.bracketed_paste());
        assert_ne!(
            term.mouse_mode(),
            par_term_emu_core::terminal::Terminal::new(1, 1).mouse_mode()
        );
    }
    host.killer.kill().ok();
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_stops_clean_and_repaints_on_continue() {
    let (_fixture, _daemon, mut client, pane, mut host, mut seen) =
        client_with_modes("rdstop", "render");
    let pid = host.child.process_id().expect("pid");
    for _ in 0..2 {
        stop(&host, &mut seen, pid);
        resume(&mut host, &mut seen, pid, &mut client, &pane);
        let term = host_terminal(&seen);
        assert!(term.is_alt_screen_active());
        assert!(term.bracketed_paste());
        assert_ne!(
            term.mouse_mode(),
            par_term_emu_core::terminal::Terminal::new(1, 1).mouse_mode(),
            "mouse capture"
        );
    }
    host.killer.kill().ok();
}

/// The stop waits for a reply the daemon owes, and then happens.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_while_a_reply_is_pending_still_stops() {
    let (_fixture, daemon, mut client, pane, mut host, mut seen) =
        client_with_modes("stopreply", "passthrough");
    let pid = host.child.process_id().expect("pid");
    signal(daemon.id(), libc::SIGSTOP);
    // The status row redraws twice a second after asking the daemon, so
    // silence means the client is waiting for a reply.
    let deadline = Instant::now() + common::CEILING;
    while host
        .output_rx
        .recv_timeout(Duration::from_millis(1500))
        .is_ok()
    {
        assert!(Instant::now() < deadline, "the client never waited");
    }
    signal(pid, libc::SIGTSTP);
    signal(daemon.id(), libc::SIGCONT);
    wait_stopped(pid);
    drain(&host, &mut seen);
    assert!(cooked(&host));
    resume(&mut host, &mut seen, pid, &mut client, &pane);
    host.killer.kill().ok();
}

/// A TERM or HUP that arrives while stopped ends the client, which leaves
/// the terminal to whoever has it by then.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_termination_while_stopped_leaves_the_terminal_alone() {
    for (tag, mode, ending) in [
        ("stopterm", "passthrough", libc::SIGTERM),
        ("stophup", "render", libc::SIGHUP),
    ] {
        let (_fixture, _daemon, _client, _pane, mut host, mut seen) = client_with_modes(tag, mode);
        let pid = host.child.process_id().expect("pid");
        stop(&host, &mut seen, pid);
        let from = seen.len();
        signal(pid, ending);
        signal(pid, libc::SIGCONT);
        let deadline = Instant::now() + common::CEILING;
        let code = loop {
            if let Some(status) = host.child.try_wait().expect("status") {
                break status.exit_code();
            }
            assert!(Instant::now() < deadline, "{tag}: the client did not end");
            std::thread::sleep(Duration::from_millis(20));
        };
        drain(&host, &mut seen);
        assert_eq!(code, 128 + ending as u32, "{tag}");
        let after = String::from_utf8_lossy(&seen[from..]);
        assert!(!after.contains("\x1b[?1049h"), "{tag}: {after:?}");
        assert!(!after.contains("\x1b[2J"), "{tag}: {after:?}");
        assert!(cooked(&host), "{tag}");
    }
}

/// The session picker gives the terminal back too, and draws again.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_session_picker_stops_clean_and_redraws() {
    let (fixture, _daemon, mut client) = fixture_with_session("pickstop");
    common::send(&mut client, "new-session -s other").expect("second session");
    let config = "[client]\nsidebar-on-launch = false\nsession-picker = true\n";
    let (mut host, _stderr) = spawn_attach_with_config(&fixture, &[], "passthrough", config);
    let mut seen = expect_output(&host, b"\x1b[?25l", Duration::from_secs(20), "the picker");
    drain(&host, &mut seen);
    let pid = host.child.process_id().expect("pid");
    signal(pid, libc::SIGTSTP);
    wait_stopped(pid);
    drain(&host, &mut seen);
    assert!(cooked(&host));
    assert!(host_terminal(&seen).cursor().visible);
    signal(pid, libc::SIGCONT);
    expect_output(&host, b"other", Duration::from_secs(20), "the picker again");
    assert!(!cooked(&host));
    host.killer.kill().ok();
}
