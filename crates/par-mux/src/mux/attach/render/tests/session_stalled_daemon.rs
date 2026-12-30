//! A daemon that stops answering: the attached client says so, and a new
//! attach gives up within one startup budget.

use super::*;
use crate::mux::attach::conn::INTERACTIVE_TIMEOUT;

#[test]
fn an_unanswered_command_raises_the_daemon_busy_flash() {
    let mut script = FakeScript::default();
    script
        .delays
        .insert("split-window".to_string(), INTERACTIVE_TIMEOUT * 3);
    let (_rx, mut conn, mut session) = two_pane_session("stalled", script);
    let start = std::time::Instant::now();
    session.flash_stalled_daemon(&mut conn, start);
    conn.send_forget("split-window").expect("written");
    session.flash_stalled_daemon(&mut conn, start);
    assert_eq!(session.chrome.flash_text(), None, "not yet late");
    session.flash_stalled_daemon(&mut conn, start + INTERACTIVE_TIMEOUT);
    assert_eq!(session.chrome.flash_text(), Some("daemon busy"));
}

/// A command sent as each reply lands keeps one owed; that is traffic, not
/// a stall.
#[test]
fn steady_traffic_is_not_a_stall() {
    let mut script = FakeScript::default();
    script
        .delays
        .insert("split-window".to_string(), INTERACTIVE_TIMEOUT * 3);
    let (_rx, mut conn, mut session) = two_pane_session("busy-traffic", script);
    let start = std::time::Instant::now();
    conn.send_forget("list-panes").expect("written");
    session.flash_stalled_daemon(&mut conn, start);
    let deadline = start + crate::mux::test_wait::CEILING;
    while conn.outstanding() > 0 {
        assert!(std::time::Instant::now() < deadline, "no reply");
        conn.poll_replies();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    conn.send_forget("split-window").expect("written");
    session.flash_stalled_daemon(&mut conn, start + INTERACTIVE_TIMEOUT);
    assert_eq!(session.chrome.flash_text(), None);
}

/// The listener never accepts, as a stopped daemon never does: the connect
/// lands in its backlog and every read goes unanswered.
#[cfg(unix)]
#[test]
fn attach_startup_gives_up_within_one_budget() {
    use crate::mux::attach::conn::{AttachConn, STARTUP_TIMEOUT};
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("s.sock");
    let _listener = crate::mux::bind_local_listener(&path).expect("bind");
    let start = std::time::Instant::now();
    let err = AttachConn::connect(&path).err().expect("no daemon answers");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    // timing: relative to the startup budget.
    assert!(
        start.elapsed() < STARTUP_TIMEOUT + STARTUP_TIMEOUT / 2,
        "{:?}",
        start.elapsed()
    );
}
