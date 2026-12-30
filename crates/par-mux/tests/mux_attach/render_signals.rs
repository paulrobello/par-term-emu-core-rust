//! A termination signal ends an attach through its normal teardown.

use super::*;

/// TERM, HUP, INT and QUIT each leave the host with report modes off and
/// exit `128 + N`, in both modes.
#[test]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
fn termination_signals_restore_the_host_terminal() {
    for (mode, restored) in [
        ("render", &b"\x1b[?2004l"[..]),
        ("passthrough", &b"\x1b[r\x1b[?6l"[..]),
    ] {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT] {
            let fixture = MuxFixture::new("sig");
            let _daemon = common::spawn_daemon_auto_remove(&fixture);
            wait_listening(fixture.socket());
            let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
            client.send("new-session -s t").expect("session");
            let (mut host, _) = spawn_attach_mode(&fixture, &[], mode);
            // The status row names the session once the pump is up.
            expect_output(&host, b"t", Duration::from_secs(10), "attached");
            // Echoed input proves the startup is over and the pump runs.
            expect_pumping(&mut host);
            let pid = host.child.process_id().expect("pid") as libc::pid_t;
            // SAFETY: signals the child this test spawned and still owns.
            assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
            let tail = wait_for_output(&host, b"\x00-never", common::CEILING);
            assert_eq!(
                child_exit(&mut host, common::CEILING),
                Some(128 + signal),
                "{mode} signal {signal}"
            );
            assert!(
                output_contains(&tail, restored),
                "{mode} signal {signal}: no restore in {:?}",
                String::from_utf8_lossy(&tail)
            );
        }
    }
}
