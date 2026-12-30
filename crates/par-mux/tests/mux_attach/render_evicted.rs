//! A render client the daemon evicts for falling behind a flood reconnects.

use super::*;

/// Stopping the client while its pane floods overruns the daemon's
/// per-client byte budget; once it runs again it shows the pane's screen
/// instead of exiting with a lost connection.
#[test]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
fn an_evicted_render_client_reconnects_and_repaints() {
    let fixture = MuxFixture::new("evict");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s t").expect("session");
    let pane = session_first_pane(&mut client, "$0");
    let (mut host, _) = spawn_attach_render(&fixture, &[]);
    expect_output(&host, b"t", Duration::from_secs(10), "attached");
    // Echoed input proves the startup is over and the pump runs.
    expect_pumping(&mut host);

    let pid = host.child.process_id().expect("pid") as libc::pid_t;
    // SAFETY: signals the child this test spawned and still owns.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    let resume = render_stalled::Resume(pid);
    // 26 MB of pane output, three times the daemon's 8 MiB budget.
    // A file marks the flood's end: a control client polling for it would
    // be flooded, and evicted, itself.
    let done = fixture.dir().join("flooded");
    let line = "A".repeat(64);
    client
        .send(&format!(
            "send-keys -t {pane} \"yes {line} | head -n 400000; touch {}\" Enter",
            done.display()
        ))
        .expect("flood");
    let end = Instant::now() + common::CEILING;
    while !done.exists() {
        assert!(Instant::now() < end, "the flood never finished");
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(resume);

    expect_output(
        &host,
        b"reconnected to the daemon",
        Duration::from_secs(30),
        "reconnect",
    );
    assert_eq!(child_exit(&mut host, Duration::from_millis(500)), None);
    let _ = host.killer.kill();
}
