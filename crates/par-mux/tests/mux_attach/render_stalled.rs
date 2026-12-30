//! A render client attached to a daemon that stops answering says so.

use super::*;

/// Resumes a stopped daemon or client even when an assertion fails, so it can
/// be shut down.
pub(super) struct Resume(pub(super) libc::pid_t);

impl Drop for Resume {
    fn drop(&mut self) {
        // SAFETY: signals a process this test spawned.
        unsafe { libc::kill(self.0, libc::SIGCONT) };
    }
}

#[test]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
fn a_stopped_daemon_raises_the_busy_flash() {
    let fixture = MuxFixture::new("stall");
    let daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s t").expect("session");
    client.send("new-window -t $0 -n w2").expect("window");
    let (mut host, _) = spawn_attach_render(&fixture, &[]);
    expect_output(&host, b"w2", Duration::from_secs(10), "attached");
    // Echoed input proves the startup is over and the pump runs.
    expect_pumping(&mut host);

    let pid = daemon.id() as libc::pid_t;
    // SAFETY: signals the daemon this test spawned.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let resume = Resume(pid);
    for chord in [&b"\x02n"[..], b"\x02%"] {
        host.to_child.write_all(chord).expect("chord");
        host.to_child.flush().expect("flush");
    }
    expect_output(&host, b"daemon busy", Duration::from_secs(30), "flash");
    drop(resume);
    let _ = host.killer.kill();
}
