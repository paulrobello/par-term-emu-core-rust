use super::*;

/// Every PTY-holding test funnels through here so the NOFILE raise runs
/// once: parallel test binaries inherit the OS soft limit (256 on macOS)
/// while the suites hold dozens of PTY fds — under full-gate load spawns
/// then fail or exit with junk codes mid-suite (seen 2026-10-08: a
/// non-3 exit code in kill_after_reap_is_a_silent_noop). The daemon
/// raises the same limit at startup.
fn new_test_session(cols: usize, rows: usize, scrollback: usize) -> PtySession {
    raise_nofile_for_pty_tests();
    PtySession::new(cols, rows, scrollback)
}

#[cfg(unix)]
fn raise_nofile_for_pty_tests() {
    use std::sync::Once;
    static RAISED: Once = Once::new();
    RAISED.call_once(|| {
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return;
        }
        if limit.rlim_cur < limit.rlim_max {
            limit.rlim_cur = limit.rlim_max;
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
        }
    });
}

#[cfg(not(unix))]
fn raise_nofile_for_pty_tests() {}

#[test]
fn test_new_pty_session() {
    let session = new_test_session(80, 24, 1000);
    assert_eq!(session.size(), (80, 24));
    assert!(!session.is_running());
}

/// QA-195: a mutation through the write guard republishes the geometry
/// mirror on drop, so `cursor_position()` is current without PTY output.
#[test]
fn terminal_write_guard_publishes_geometry() {
    let session = new_test_session(80, 24, 100);
    {
        let mut term = session.terminal_write();
        term.process(b"\x1b[5;10H");
    }
    assert_eq!(session.cursor_position(), (9, 4));
}

/// QA-182: a pixel extent past `u16` saturates instead of overflowing.
#[test]
fn pixel_extent_saturates_instead_of_overflowing() {
    assert_eq!(pixel_extent(80, 10), 800);
    assert_eq!(pixel_extent(2000, 40), u16::MAX);
    assert_eq!(pixel_extent(u16::MAX, u16::MAX), u16::MAX);
}

/// A session with no child (par-mux panes) advances its generation only
/// through `mark_updated` — the reader-thread bump does not exist, and a
/// generation-keyed render cache (par-term's pane cells) depends on the
/// generation advancing to ever re-read fed content.
#[test]
fn mark_updated_advances_generation_for_childless_sessions() {
    let session = new_test_session(80, 24, 1000);
    assert!(!session.is_running());
    let before = session.update_generation();

    session.mark_updated();
    assert!(session.update_generation() > before);
    assert!(session.has_updates_since(before));
}

/// The last-activity stamp: 0 before any output, epoch ms after a
/// process-fed update (the par-mux roster's `last_activity_at` reads it).
#[test]
fn last_output_epoch_ms_stamps_on_fed_updates() {
    let session = new_test_session(80, 24, 1000);
    assert_eq!(session.last_output_epoch_ms(), 0, "no output yet");
    session.mark_updated();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let stamped = session.last_output_epoch_ms();
    assert!(stamped > 0, "the update stamped a timestamp");
    assert!(
        now.saturating_sub(stamped) < 60_000,
        "the stamp is current: {stamped} vs {now}"
    );
}

#[test]
fn test_with_terminal_accessors() {
    let session = new_test_session(80, 24, 1000);
    assert_eq!(session.with_terminal(|term| term.size()), (80, 24));

    session.with_terminal_mut(|term| term.process(b"hello"));
    assert!(session
        .with_terminal(|term| term.content())
        .contains("hello"));

    // Both guards are released on return, so a fresh write lock is free.
    assert!(session.terminal_ref().try_write().is_some());
}

#[test]
fn test_get_default_shell() {
    let shell = PtySession::get_default_shell();
    assert!(!shell.is_empty());
}

#[test]
fn test_spawn_and_exit() {
    let mut session = new_test_session(80, 24, 1000);

    // Spawn a simple command that exits immediately
    #[cfg(unix)]
    let result = session.spawn("/bin/echo", &["hello"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo hello"]);

    assert!(result.is_ok());

    // Give it time to execute
    std::thread::sleep(std::time::Duration::from_millis(100));

    // Process should have exited
    let exit_code = session.try_wait();
    assert!(exit_code.is_ok());
}

#[test]
fn test_write_to_pty() {
    let mut session = new_test_session(80, 24, 1000);

    // Try writing without spawning - should fail
    let result = session.write(b"test");
    assert!(result.is_err());
}

/// `poll_running` must report an exited child even when the reader flag
/// is stale — the Windows ConPTY condition, where the pipe read never
/// observes EOF (conhost keeps its end open) so `running` stays true
/// after the child is gone. The flag is forced back up after a real
/// child's exit to simulate that reader, and only the OS handle says
/// otherwise.
#[test]
fn poll_running_reports_exit_despite_a_stale_reader_flag() {
    let mut session = new_test_session(80, 24, 1000);
    #[cfg(unix)]
    session.spawn("/bin/echo", &["bye"]).expect("spawn");
    #[cfg(windows)]
    session
        .spawn("cmd.exe", &["/C", "echo bye"])
        .expect("spawn");

    // Wait for the real exit, then simulate the ConPTY reader that never
    // noticed: the flag goes back up while the OS holds exit status.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !matches!(session.try_wait(), Ok(Some(_))) {
        assert!(
            std::time::Instant::now() < deadline,
            "child never exited for the stale-flag setup"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!session.poll_running(), "the exited child is dead");

    session.running.store(true, Ordering::SeqCst);
    assert!(
        !session.poll_running(),
        "the OS exit must outweigh a stale reader flag"
    );
    assert!(
        session.child_pid().is_none(),
        "a reaped child's PID is released and must not be served"
    );
}

/// Spawn `/bin/sh -c "exit 3"` and poll `try_wait` until it reports the
/// reap (10 s deadline) — the shared setup for the SEC-125 tests.
#[cfg(unix)]
fn spawn_and_reap_exit_3() -> PtySession {
    let mut session = new_test_session(80, 24, 1000);
    session.spawn("/bin/sh", &["-c", "exit 3"]).expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match session.try_wait() {
            Ok(Some(code)) => {
                assert_eq!(code, 3, "exit code");
                break;
            }
            _ => {
                assert!(std::time::Instant::now() < deadline, "child never exited");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
    session
}

/// SEC-125: once `try_wait` has reaped the child, its PID belongs to
/// the OS again and may be recycled, so it is no longer served.
#[cfg(unix)]
#[test]
fn reaped_child_reports_no_pid() {
    let mut session = spawn_and_reap_exit_3();
    assert!(session.child_pid().is_none());
    assert_eq!(session.try_wait().ok().flatten(), Some(3), "code is kept");
    assert_eq!(session.wait().ok(), Some(3), "wait serves the record");
}

/// SEC-125: `kill` after the reap must not signal the released PID.
/// portable-pty's `kill` sends a raw SIGHUP first, which fails with
/// ESRCH on a reaped PID (or, once recycled, hits another process).
#[cfg(unix)]
#[test]
fn kill_after_reap_is_a_silent_noop() {
    let mut session = spawn_and_reap_exit_3();
    assert!(session.kill().is_ok(), "kill after reap is a no-op");
    assert!(!session.is_running());
}

/// SEC-125: a resize after the reap updates the grid but sends no
/// SIGWINCH to the released PID.
#[cfg(unix)]
#[test]
fn resize_after_reap_sends_no_signal() {
    let mut session = spawn_and_reap_exit_3();
    let before = session.signals_sent.load(Ordering::SeqCst);
    session.resize(100, 30).expect("resize");
    session
        .resize_with_pixels(100, 30, 1000, 600)
        .expect("resize_with_pixels");
    assert_eq!(session.size(), (100, 30));
    assert_eq!(
        session.signals_sent.load(Ordering::SeqCst),
        before,
        "no SIGWINCH may reach a reaped PID"
    );
}

/// SEC-125: the resize path still signals a live child, so the guard
/// is not simply suppressing every delivery.
#[cfg(unix)]
#[test]
fn resize_of_a_live_child_still_signals() {
    let mut session = new_test_session(80, 24, 1000);
    session
        .spawn("/bin/sh", &["-c", "sleep 30"])
        .expect("spawn");
    let before = session.signals_sent.load(Ordering::SeqCst);
    session.resize(100, 30).expect("resize");
    assert!(session.signals_sent.load(Ordering::SeqCst) > before);
    session.kill().expect("kill");
}

/// SEC-125: a respawn resets the record, so the new child's PID is
/// served even though the previous child was reaped.
#[cfg(unix)]
#[test]
fn respawn_after_reap_serves_the_new_pid() {
    let mut session = spawn_and_reap_exit_3();
    session
        .spawn("/bin/sh", &["-c", "sleep 30"])
        .expect("respawn");
    assert!(session.child_pid().is_some(), "the new child has a pid");
    assert_eq!(session.try_wait().ok().flatten(), None, "and is running");
    session.kill().expect("kill");
}

#[test]
fn test_resize() {
    let mut session = new_test_session(80, 24, 1000);
    session.resize(100, 30).ok();
    assert_eq!(session.size(), (100, 30));
}

/// `Terminal::resize` records the resize itself, so a session recording
/// carries exactly one `Resize` event per `PtySession` resize call.
#[test]
fn resize_records_one_recording_event_per_call() {
    use crate::terminal::RecordingEventType;

    let mut session = new_test_session(80, 24, 1000);
    session.terminal_write().start_recording(None);
    session.resize(100, 30).ok();
    session.resize_with_pixels(120, 40, 1200, 800).ok();

    let term = session.terminal();
    let term = term.read();
    let resizes: Vec<_> = term
        .get_recording_session()
        .expect("recording active")
        .events
        .iter()
        .filter(|e| e.event_type == RecordingEventType::Resize)
        .map(|e| e.metadata)
        .collect();
    assert_eq!(resizes, vec![Some((100, 30)), Some((120, 40))]);
}

/// Poll `export_text()` until `marker` appears (5s deadline), then
/// return the final text — the shared shape for spawn-then-assert tests.
fn wait_for_text(session: &PtySession, marker: &str) -> String {
    wait_for_text_within(session, marker, std::time::Duration::from_secs(5))
}

/// [`wait_for_text`] with its own deadline.
fn wait_for_text_within(
    session: &PtySession,
    marker: &str,
    timeout: std::time::Duration,
) -> String {
    let start_wait = std::time::Instant::now();
    loop {
        let content = session.export_text();
        if content.contains(marker) || start_wait.elapsed() > timeout {
            return content;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn test_set_env() {
    let mut session = new_test_session(80, 24, 1000);
    session.set_env("TEST_VAR", "test_value");
    // The stored var must reach the spawned process: echo it through
    // the PTY and assert the value lands in the terminal.
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-$TEST_VAR"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-%TEST_VAR%"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-test_value");
    assert!(
        content.contains("ZQX-test_value"),
        "env var reached the child: {content}"
    );
}

#[test]
fn test_set_multiple_env_vars() {
    let mut session = new_test_session(80, 24, 1000);
    session.set_env("VAR1", "value1");
    session.set_env("VAR2", "value2");
    session.set_env("VAR3", "value3");
    // All three stored vars must reach the spawned process together.
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-$VAR1-$VAR2-$VAR3"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-%VAR1%-%VAR2%-%VAR3%"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-value1-value2-value3");
    assert!(
        content.contains("ZQX-value1-value2-value3"),
        "all env vars reached the child: {content}"
    );
}

#[test]
fn test_set_cwd() {
    let mut session = new_test_session(80, 24, 1000);
    #[cfg(unix)]
    let dir = "/tmp";
    #[cfg(windows)]
    let dir = "C:\\Windows";
    session.set_cwd(std::path::Path::new(dir));
    // The stored cwd must reach the spawned process: /bin/pwd prints it.
    #[cfg(unix)]
    let result = session.spawn("/bin/pwd", &[]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "cd"]);
    assert!(result.is_ok(), "spawn in {dir}: {result:?}");
    #[cfg(unix)]
    let content = wait_for_text(&session, "tmp");
    #[cfg(windows)]
    let content = wait_for_text(&session, dir);
    // On macOS /tmp is a symlink to /private/tmp, so accept either
    #[cfg(unix)]
    assert!(
        content.contains("/tmp") || content.contains("private/tmp"),
        "child ran in the set cwd: {content}"
    );
    #[cfg(windows)]
    assert!(content.contains(dir), "child ran in the set cwd: {content}");
}

#[test]
fn test_size_getters() {
    let session = new_test_session(100, 50, 2000);
    let (cols, rows) = session.size();
    assert_eq!(cols, 100);
    assert_eq!(rows, 50);
}

#[test]
fn test_terminal_access() {
    let session = new_test_session(80, 24, 1000);
    let terminal = session.terminal();
    let mut guard = terminal.write();
    guard.process(b"ZQX-TERMINAL-ACCESS");
    assert!(
        guard.content().contains("ZQX-TERMINAL-ACCESS"),
        "the write lock grants terminal access"
    );
}

#[test]
fn test_update_generation() {
    let session = new_test_session(80, 24, 1000);
    let gen1 = session.update_generation();
    let gen2 = session.update_generation();
    assert_eq!(gen1, gen2); // Should be same if no updates
}

#[test]
fn test_wait_for_update_some_after_output() {
    let mut session = new_test_session(80, 24, 1000);
    let since = session.update_generation();
    #[cfg(unix)]
    let result = session.spawn("/bin/echo", &["wait-marker"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo wait-marker"]);
    assert!(result.is_ok());
    let waited = session.wait_for_update(since, std::time::Duration::from_secs(5));
    assert!(waited.is_some(), "output should advance the generation");
}

#[cfg(unix)]
#[test]
fn test_wait_for_update_none_on_idle_timeout() {
    let mut session = new_test_session(80, 24, 1000);
    assert!(session.spawn("sleep", &["5"]).is_ok());
    // Drain whatever the spawn itself produced before timing the idle wait.
    let _ = session.wait_for_update(
        session.update_generation(),
        std::time::Duration::from_millis(200),
    );
    let since = session.update_generation();
    let start = std::time::Instant::now();
    let waited = session.wait_for_update(since, std::time::Duration::from_secs(1));
    assert!(waited.is_none(), "idle session must time out");
    assert!(start.elapsed() >= std::time::Duration::from_secs(1));
}

#[cfg(unix)]
#[test]
fn test_wait_for_update_none_promptly_when_child_exits() {
    let mut session = new_test_session(80, 24, 1000);
    assert!(session.spawn("/usr/bin/true", &[]).is_ok());
    // Wait out the child's lifetime (no output; EOF is the only signal).
    let _ = session.wait_for_update(
        session.update_generation(),
        std::time::Duration::from_secs(5),
    );
    // A wait past the current generation must return on the EOF wake,
    // not sit out the 30 s deadline: the child is gone, nothing coming.
    let since = session.update_generation();
    let start = std::time::Instant::now();
    let waited = session.wait_for_update(since, std::time::Duration::from_secs(30));
    assert!(waited.is_none());
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "EOF must wake the waiter, not the deadline"
    );
}

#[test]
fn test_wait_until_predicate_on_content() {
    let mut session = new_test_session(80, 24, 1000);
    #[cfg(unix)]
    let result = session.spawn("/bin/echo", &["wait-until-marker"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo wait-until-marker"]);
    assert!(result.is_ok());
    // 30 s budget: the marker arrives in milliseconds unloaded, but the
    // echo child can be starved past 5 s under gate load (observed
    // 2026-09-23 alongside the generation-poll flakes).
    assert!(session.wait_until(std::time::Duration::from_secs(30), |t| {
        t.content().contains("wait-until-marker")
    }));
}

#[test]
fn test_is_running_initially_false() {
    let session = new_test_session(80, 24, 1000);
    assert!(!session.is_running());
}

#[test]
fn test_new_with_different_sizes() {
    let session1 = new_test_session(40, 20, 500);
    assert_eq!(session1.size(), (40, 20));

    let session2 = new_test_session(120, 40, 2000);
    assert_eq!(session2.size(), (120, 40));

    let session3 = new_test_session(200, 60, 5000);
    assert_eq!(session3.size(), (200, 60));
}

#[test]
fn test_resize_multiple_times() {
    let mut session = new_test_session(80, 24, 1000);

    session.resize(100, 30).ok();
    assert_eq!(session.size(), (100, 30));

    session.resize(120, 40).ok();
    assert_eq!(session.size(), (120, 40));

    session.resize(60, 20).ok();
    assert_eq!(session.size(), (60, 20));
}

#[test]
fn test_resize_to_small_size() {
    let mut session = new_test_session(80, 24, 1000);
    session.resize(10, 5).ok();
    assert_eq!(session.size(), (10, 5));
}

#[test]
fn test_resize_to_large_size() {
    let mut session = new_test_session(80, 24, 1000);
    session.resize(500, 200).ok();
    assert_eq!(session.size(), (500, 200));
}

#[test]
fn test_write_empty_data() {
    let mut session = new_test_session(80, 24, 1000);
    let result = session.write(b"");
    assert!(result.is_err()); // Should fail as not spawned
}

#[test]
fn test_get_default_shell_not_empty() {
    let shell = PtySession::get_default_shell();
    assert!(!shell.is_empty());
    #[cfg(unix)]
    assert!(shell.contains("sh") || shell.contains("bash"));
}

#[test]
fn test_terminal_locked_state() {
    let session = new_test_session(80, 24, 1000);
    {
        let terminal = session.terminal();
        let _lock1 = terminal.write();
        // While holding the write lock, a second writer is excluded
        assert!(
            terminal.try_write().is_none(),
            "write lock excludes a second writer"
        );
    }
    // After releasing, the terminal is lockable again
    let terminal = session.terminal();
    let _lock2 = terminal.write();
    drop(_lock2); // Explicitly drop to avoid unused variable warning
}

#[test]
fn test_set_env_with_empty_values() {
    let mut session = new_test_session(80, 24, 1000);
    session.set_env("EMPTY_VAR", "");
    // An empty NAME cannot round-trip on Windows: portable-pty builds the
    // CreateProcessW environment block as raw `name=value\0` strings, and
    // `=value` makes the whole spawn fail — the OS rejects nameless env
    // entries by design, so this edge case is only poison-checkable where
    // execve tolerates it.
    #[cfg(unix)]
    session.set_env("", "value");
    // The edge-case entries must not poison the next spawn: echo a
    // marker through and assert it lands.
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-EMPTY-ENV-OK"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-EMPTY-ENV-OK"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-EMPTY-ENV-OK");
    assert!(
        content.contains("ZQX-EMPTY-ENV-OK"),
        "spawn works with edge-case env entries: {content}"
    );
}

#[test]
fn test_set_env_with_unicode() {
    let mut session = new_test_session(80, 24, 1000);
    session.set_env("UNICODE_VAR", "Hello 世界 🌍");
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-$UNICODE_VAR"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-%UNICODE_VAR%"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-Hello");
    // Wide glyphs occupy two cells, so export_text() renders them with
    // padding spaces — match per-character instead of as one substring.
    assert!(
        content.contains("ZQX-Hello") && ["世", "界", "🌍"].iter().all(|c| content.contains(c)),
        "unicode env var reached the child: {content}"
    );
}

#[test]
fn test_spawn_with_env() {
    let mut session = new_test_session(80, 24, 1000);

    // Create env vars to pass
    let mut env = HashMap::new();
    env.insert("TEST_VAR".to_string(), "test_value".to_string());

    // Spawn with env vars
    #[cfg(unix)]
    let result = session.spawn_with_env("/bin/echo", &["hello"], Some(&env), None);
    #[cfg(windows)]
    let result = session.spawn_with_env("cmd.exe", &["/C", "echo hello"], Some(&env), None);

    assert!(result.is_ok());
    assert!(
        session.wait_until(std::time::Duration::from_secs(30), |t| t
            .content()
            .contains("hello")),
        "the spawned command's output never arrived"
    );
}

#[test]
fn test_spawn_shell_with_env() {
    let mut session = new_test_session(80, 24, 1000);

    // Create env vars to pass
    let mut env = HashMap::new();
    env.insert("MY_SHELL_VAR".to_string(), "shell_value".to_string());

    // Spawn shell with env vars
    let result = session.spawn_shell_with_env(Some(&env), None);
    assert!(result.is_ok());

    // Shell should be running
    assert!(session.is_running());

    // Clean up
    let _ = session.kill();
}

#[test]
#[ignore = "spawns a real PTY and shell/cmd process and polls its live output for up to 5s; too slow/flaky for the default suite, run explicitly with --ignored"]
fn test_spawn_with_env_cwd() {
    let mut session = new_test_session(80, 24, 1000);

    // Spawn with cwd set to /tmp
    #[cfg(unix)]
    let result = session.spawn_with_env("/bin/pwd", &[], None, Some("/tmp"));
    #[cfg(windows)]
    let result = session.spawn_with_env("cmd.exe", &["/C", "cd"], None, Some("C:\\"));

    assert!(result.is_ok());

    // Wait for expected output with timeout
    let start_wait = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(5);
    let mut content = String::new();
    let mut found = false;

    while start_wait.elapsed() < timeout {
        content = session.export_text();
        #[cfg(unix)]
        if content.contains("/tmp") || content.contains("private/tmp") {
            found = true;
            break;
        }
        #[cfg(windows)]
        if content.contains("C:\\") {
            found = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    assert!(found, "Expected directory path in output, got: {}", content);
}

#[test]
fn test_spawn_shell_with_env_cwd() {
    let mut session = new_test_session(80, 24, 1000);

    // Spawn shell with cwd
    #[cfg(unix)]
    let dir = "/tmp";
    #[cfg(windows)]
    let dir = "C:\\";
    let result = session.spawn_shell_with_env(None, Some(dir));
    assert!(result.is_ok(), "spawn in {dir}: {result:?}");

    // Shell should be running
    assert!(session.is_running());

    // Clean up
    let _ = session.kill();
}

#[test]
fn test_env_not_leaked_to_parent() {
    // Set a unique env var name that won't exist in parent
    let unique_var = "PTY_TEST_UNIQUE_VAR_12345";

    // Verify it doesn't exist in parent before spawn
    assert!(
        std::env::var(unique_var).is_err(),
        "Test var should not exist in parent env before spawn"
    );

    let mut session = new_test_session(80, 24, 1000);

    // Create env vars to pass
    let mut env = HashMap::new();
    env.insert(unique_var.to_string(), "test_value".to_string());

    // Spawn with env vars
    #[cfg(unix)]
    let result = session.spawn_with_env("/bin/echo", &["test"], Some(&env), None);
    #[cfg(windows)]
    let result = session.spawn_with_env("cmd.exe", &["/C", "echo test"], Some(&env), None);

    assert!(result.is_ok());

    // Verify env var was NOT leaked to parent process
    assert!(
        std::env::var(unique_var).is_err(),
        "Test var should NOT exist in parent env after spawn"
    );
}

#[test]
fn test_spawn_with_env_and_set_env_combined() {
    let mut session = new_test_session(80, 24, 1000);

    // Set env vars via set_env()
    session.set_env("VAR_FROM_SET_ENV", "set_env_value");

    // Create additional env vars to pass
    let mut env = HashMap::new();
    env.insert("VAR_FROM_SPAWN".to_string(), "spawn_value".to_string());

    // Spawn with both set_env vars and additional env vars
    #[cfg(unix)]
    let result = session.spawn_with_env("/bin/echo", &["test"], Some(&env), None);
    #[cfg(windows)]
    let result = session.spawn_with_env("cmd.exe", &["/C", "echo test"], Some(&env), None);

    assert!(result.is_ok());
    assert!(
        session.wait_until(std::time::Duration::from_secs(30), |t| t
            .content()
            .contains("test")),
        "the spawned command's output never arrived"
    );
}

#[test]
fn test_spawn_with_empty_env() {
    let mut session = new_test_session(80, 24, 1000);

    // Pass empty env HashMap
    let env = HashMap::new();

    #[cfg(unix)]
    let result = session.spawn_with_env("/bin/echo", &["hello"], Some(&env), None);
    #[cfg(windows)]
    let result = session.spawn_with_env("cmd.exe", &["/C", "echo hello"], Some(&env), None);

    assert!(result.is_ok());
}
#[test]
fn test_resize_with_pixels_before_spawn() {
    let mut session = new_test_session(80, 24, 1000);
    let result = session.resize_with_pixels(100, 30, 800, 600);
    assert!(
        result.is_ok(),
        "resize_with_pixels before spawn should not error: {:?}",
        result
    );
    assert_eq!(session.size(), (100, 30));
}

#[test]
fn test_write_str_before_spawn_returns_error() {
    let mut session = new_test_session(80, 24, 1000);
    let result = session.write_str("hello");
    assert!(
        result.is_err(),
        "write_str before spawn should return error"
    );
}

#[test]
fn test_bell_count_initial() {
    let session = new_test_session(80, 24, 1000);
    assert_eq!(session.bell_count(), 0);
}

#[test]
fn test_scrollback_initial_empty() {
    let session = new_test_session(80, 24, 1000);
    let sb = session.scrollback();
    assert!(
        sb.is_empty(),
        "scrollback should be empty before any output"
    );
}

#[test]
fn test_scrollback_len_initial() {
    let session = new_test_session(80, 24, 1000);
    assert_eq!(session.scrollback_len(), 0);
}

#[test]
fn test_has_updates_since_same_generation() {
    let session = new_test_session(80, 24, 1000);
    let gen = session.update_generation();
    assert!(!session.has_updates_since(gen));
}

#[test]
fn test_has_updates_since_older_generation() {
    let session = new_test_session(80, 24, 1000);
    let gen = session.update_generation();
    // Only test if gen > 0 to avoid u64 underflow
    if gen > 0 {
        assert!(
            session.has_updates_since(gen - 1),
            "should have updates since an older generation"
        );
    }
    // If gen == 0, the session just started with no updates; skip the check.
}

#[cfg(unix)]
#[test]
fn output_has_not_ended_while_the_reader_is_behind_an_exited_child() {
    let mut session = new_test_session(80, 24, 1000);
    assert!(session.output_ended(), "nothing was spawned");
    // Hold the reader in its output callback until the child is reaped.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    session.set_output_callback(std::sync::Arc::new(move |_: &[u8]| {
        let _ = gate
            .lock()
            .expect("gate")
            .recv_timeout(std::time::Duration::from_secs(30));
    }));
    session
        .spawn("/bin/echo", &["LATE-READ-MARKER"])
        .expect("spawn echo");
    assert_eq!(session.wait().expect("wait"), 0);
    assert!(
        !session.output_ended(),
        "the reader is still in the callback"
    );
    drop(release);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !session.output_ended() {
        assert!(
            std::time::Instant::now() < deadline,
            "reader never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Regression test for issue #60: generation counter must increment
/// on every successful PTY read, even if terminal processing encounters
/// unexpected sequences (e.g., Windows ConPTY after Ctrl+C).
///
/// A child that exits before the reader's first `read()` must not lose
/// its output. On macOS the pty discards unread output once the last
/// slave fd closes; the delay forces the loaded-scheduler case every run.
#[cfg(unix)]
#[test]
fn output_of_a_child_that_exits_before_the_first_read_is_kept() {
    let mut session = new_test_session(80, 24, 1000);
    session.first_read_delay = Some(std::time::Duration::from_millis(1500));
    let gen_before = session.update_generation();
    session
        .spawn("/bin/echo", &["EARLY-EXIT-MARKER"])
        .expect("spawn echo");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while session.is_running() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !session.is_running(),
        "reader should reach EOF after echo exits"
    );
    assert!(
        session
            .terminal()
            .read()
            .content()
            .contains("EARLY-EXIT-MARKER"),
        "output written before the first read was lost: {:?}",
        session.terminal().read().content().trim()
    );
    assert!(session.update_generation() > gen_before);
}

/// This test spawns a real PTY, writes data, and verifies that
/// `has_updates_since()` correctly detects the change.
#[test]
fn test_generation_counter_increments_on_pty_output() {
    let mut session = new_test_session(80, 24, 1000);

    // Spawn a simple command that exits immediately
    #[cfg(unix)]
    let result = session.spawn("/bin/echo", &["hello"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo hello"]);

    assert!(result.is_ok());

    let gen_before = session.update_generation();

    // The reader thread bumps the generation as PTY bytes arrive; under
    // load that can trail the spawn by more than any fixed window (the
    // flake this poll replaced: "was 0, now 0" after 200 ms — and the
    // 5 s deadline here still expired under back-to-back gate load,
    // 2026-09-23). Wait on the counter itself with a deadline instead.
    // The deadline is a starvation bound, not a timing assertion —
    // green runs finish in milliseconds — so allow the same 30 s the
    // wait_for_update EOF test budgets above.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let gen_after = loop {
        let gen = session.update_generation();
        if gen > gen_before || std::time::Instant::now() > deadline {
            break gen;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    assert!(
        gen_after > gen_before,
        "generation counter should have incremented after PTY output: was {}, now {}",
        gen_before,
        gen_after
    );
    assert!(
        session.has_updates_since(gen_before),
        "has_updates_since() should return true after PTY output"
    );
}

/// Regression test for the "some regions don't update" freeze in TUI apps
/// (joe, vim, etc.) that repaint via partial line edits (DL/IL/EL).
///
/// The issue #60 pre-processing bump advances the generation BEFORE the grid
/// is written. A renderer that acquires the terminal lock in the window
/// between that bump and the write reads the not-yet-updated grid but stamps
/// its cell cache with the already-advanced generation; if this is the last
/// read of an output burst, the counter never advances again and that stale
/// content is served until the next PTY read. The second bump after the grid
/// write must move the counter PAST any value observed in that window so the
/// next frame regenerates instead of freezing.
///
/// Since the reader-loop reorder (output callback fires after the read's
/// bytes are applied), the callback observes the generation AFTER both
/// bumps of its read: it runs on the reader thread itself, so nothing of
/// that read can land after it. Asserting the callback observed >= 2
/// proves the second, content-applied bump happened before the callback
/// fired — the terminal state a callback reads is never missing the bytes
/// it is being handed. (Before the reorder the callback ran between the
/// two bumps and observed the pre-processing bump alone, value 1.)
#[test]
fn test_generation_advances_after_content_applied() {
    let mut session = new_test_session(80, 24, 1000);

    // Mirror the session's internal generation counter into the callback.
    // The `tests` module can reach the private field directly.
    let gen_counter = Arc::clone(&session.update_generation);
    let observed_in_callback = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let observed_cb = Arc::clone(&observed_in_callback);
    session.set_output_callback(Arc::new(move |_bytes: &[u8]| {
        // Runs after both the pre-processing and content-applied bumps.
        observed_cb.store(gen_counter.load(Ordering::SeqCst), Ordering::SeqCst);
    }));

    #[cfg(unix)]
    let result = session.spawn("/bin/echo", &["hello"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo hello"]);
    assert!(result.is_ok());

    // Wait for the command to run, produce output, and reach the
    // callback. A fixed sleep flakes under load — the reader thread can
    // lag the wait (observed locally 2026-09-22 under back-to-back gate
    // runs) — so poll with a deadline before asserting. 30 s, not 5 s:
    // this deadline is a starvation bound, and the 5 s bound still
    // expired under back-to-back gate load (2026-09-23) while green
    // runs finish in milliseconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let observed = loop {
        let observed = observed_in_callback.load(Ordering::SeqCst);
        let final_gen = session.update_generation();
        if (observed > 0 && final_gen >= observed) || std::time::Instant::now() >= deadline {
            break observed;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    assert!(
        observed > 0,
        "output callback should have run and observed a post-application generation"
    );
    assert!(
        observed >= 2,
        "the content-applied bump (second bump of the read) must precede the \
         output callback; callback observed generation {observed}"
    );
}

/// Reader-loop ordering contract: the output callback must fire only
/// after the bytes it receives have been applied to the terminal, so a
/// callback that reads terminal state (e.g. the mux daemon composing a
/// reattach seed for a client it is forwarding those same bytes to) can
/// never observe state that lacks them. The callback runs on the reader
/// thread itself, so before the reorder this failed deterministically —
/// the thread executing the callback was the one that had not yet taken
/// the write guard to process the bytes.
///
/// The marker search runs over the ACCUMULATED stream, not each chunk:
/// the PTY delivers bytes in read-sized chunks it does not control, so
/// under parallel-suite load `MARKERZ` can split across two callback
/// invocations and a per-chunk `windows(7)` never sees it (observed
/// 2026-10-09: two full-suite runs failed at the 30 s deadline while the
/// test passed in isolation). The child's exit status fails fast — a
/// failed printf can never deliver the marker, and burning the 30 s
/// deadline on it hides the real cause.
#[test]
fn output_callback_sees_applied_terminal_state() {
    let mut session = new_test_session(80, 24, 1000);

    let terminal = Arc::clone(session.terminal_ref());
    // Every callback invocation appends its bytes, then re-scans the
    // accumulated stream — chunk boundaries cannot hide the marker, and
    // the applied-state check runs on the invocation where it completes.
    let seen = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    // 0 = marker not seen yet, 1 = seen and state contained it, 2 = seen
    // and state lacked it. Stored once, after the check completes, so the
    // test thread never samples a "seen but not yet checked" window.
    let outcome = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let seen_probe = Arc::clone(&seen);
    let outcome_probe = Arc::clone(&outcome);
    session.set_output_callback(Arc::new(move |bytes: &[u8]| {
        let mut acc = seen_probe.lock().unwrap();
        acc.extend_from_slice(bytes);
        if acc.windows(7).any(|w| w == b"MARKERZ") {
            let text = terminal.read().grid.export_text_buffer();
            outcome_probe.store(
                if text.contains("MARKERZ") { 1 } else { 2 },
                Ordering::SeqCst,
            );
        }
    }));

    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "printf 'MARKERZ'"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo MARKERZ"]);
    assert!(result.is_ok());
    let code = session
        .wait()
        .expect("session wait should not fail for a printf");
    assert_eq!(code, 0, "printf failed, no marker can arrive");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while outcome.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_ne!(
        outcome.load(Ordering::SeqCst),
        0,
        "output callback should have received the marker bytes (callback saw {} bytes total)",
        seen.lock().unwrap().len(),
    );
    assert_eq!(
        outcome.load(Ordering::SeqCst),
        1,
        "terminal state must contain the callback's bytes by the time the callback fires"
    );
}

/// Test that generation counter increments are not blocked by terminal
/// processing issues. Simulates the Ctrl+C scenario from issue #60 by
/// spawning a shell, sending Ctrl+C, then sending normal data and
/// verifying the generation counter still advances.
#[test]
fn test_generation_counter_after_ctrl_c() {
    let mut session = new_test_session(80, 24, 1000);

    // Spawn a shell
    #[cfg(unix)]
    let result = session.spawn_shell();
    #[cfg(windows)]
    let result = session.spawn_shell();

    assert!(result.is_ok());

    // Wait for the prompt itself, not just the first update: a Ctrl+C sent
    // before the shell installs its interrupt handling kills it. ConPTY's
    // first update is its own setup output on a still-empty screen, and a
    // Ctrl+C then ends cmd.exe with STATUS_CONTROL_C_EXIT.
    assert!(
        session.wait_until(std::time::Duration::from_secs(30), |t| {
            let content = t.content();
            let content = content.trim_end();
            #[cfg(windows)]
            return content.ends_with('>');
            #[cfg(not(windows))]
            return !content.is_empty();
        }),
        "shell printed a prompt"
    );

    // Send Ctrl+C, and let its ^C echo and prompt redraw land before the
    // command, so the shell has handled the interrupt first.
    // cmd.exe draws its prompt before it starts to read: a Ctrl+C in that gap
    // draws nothing, so send it again until the shell answers.
    let gen_before_ctrl_c = session.update_generation();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        session.write(b"\x03").unwrap();
        if session
            .wait_for_update(gen_before_ctrl_c, std::time::Duration::from_secs(1))
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the shell never redrew after Ctrl+C"
        );
    }

    // Now send a normal command
    let gen_before_echo = session.update_generation();
    session.write(b"echo TEST_GENERATION\r\n").unwrap();

    assert!(
        session.wait_until(std::time::Duration::from_secs(30), |t| t
            .content()
            .contains("TEST_GENERATION")),
        "the echo never reached the screen after Ctrl+C"
    );

    // Generation MUST increment for the echo output
    let gen_after_echo = session.update_generation();
    assert!(
        gen_after_echo > gen_before_echo,
        "generation counter should increment for output after Ctrl+C: was {}, now {}",
        gen_before_echo,
        gen_after_echo
    );
    assert!(
        session.has_updates_since(gen_before_echo),
        "has_updates_since() must detect changes after Ctrl+C"
    );
}

/// ARC-001 regression: observer dispatch must run *after* the reader
/// thread's `RwLock<Terminal>` write guard is dropped, not while it is
/// still held.
///
/// Before the fix, `process()` invoked observer callbacks inline from
/// inside the write-guard scope in the reader thread's read loop. A
/// callback that then tried to lock the same `Arc<RwLock<Terminal>>`
/// (directly, or indirectly via a Python callback calling back into a
/// terminal method) would find the lock already held by this very
/// thread — `parking_lot::RwLock` is not reentrant, so `try_write()`
/// would fail every time. After the fix (`process_deferred()` +
/// delivering the returned `ObserverDispatchBatch` only after the write
/// guard is dropped), the same `try_write()` call must succeed, proving
/// no exclusive lock is held while observers run.
///
/// Unix-only: relies on `/bin/sh -c "printf '\007'"` to reliably emit a
/// single BEL byte through the PTY, which `Terminal` turns into a
/// `TerminalEvent::BellRang` observer event (see
/// `terminal::tests::observer_tests::test_observer_receives_bell_event`
/// for the non-PTY equivalent).
#[test]
#[cfg(unix)]
fn test_observer_dispatch_does_not_hold_write_lock() {
    use crate::observer::TerminalObserver;
    use crate::terminal::TerminalEvent;

    /// Observer that, on every event, probes whether the write lock on
    /// its own terminal is free.
    struct LockProbeObserver {
        terminal: Arc<RwLock<Terminal>>,
        saw_any_invocation: AtomicBool,
        lock_was_free: AtomicBool,
    }

    impl TerminalObserver for LockProbeObserver {
        fn on_event(&self, _event: &TerminalEvent) {
            if self.terminal.try_write().is_some() {
                self.lock_was_free.store(true, Ordering::SeqCst);
            }
            // Published last: the test polls this flag, and once it is
            // set this invocation's lock verdict is already visible.
            self.saw_any_invocation.store(true, Ordering::SeqCst);
        }
    }

    let mut session = new_test_session(80, 24, 1000);
    let terminal_arc = Arc::clone(session.terminal_ref());

    let probe = Arc::new(LockProbeObserver {
        terminal: Arc::clone(&terminal_arc),
        saw_any_invocation: AtomicBool::new(false),
        lock_was_free: AtomicBool::new(false),
    });
    {
        let mut term = terminal_arc.write();
        term.add_observer(probe.clone());
    }

    let result = session.spawn("/bin/sh", &["-c", "printf '\\007'"]);
    assert!(result.is_ok(), "spawn should succeed: {:?}", result);

    // Wait for the reader thread to read the BEL byte and dispatch it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !probe.saw_any_invocation.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "observer should have been invoked for the BEL event"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        probe.lock_was_free.load(Ordering::SeqCst),
        "try_write() must succeed from inside the observer callback -- the \
         reader thread must drop its write guard before delivering observer \
         events (ARC-001)"
    );
}

/// A resize that evicts zones delivers `ZoneScrolledOut` to observers
/// before it returns, and (as with the reader thread, ARC-001) only after
/// the session's write guard is dropped. Covers both resize entry points.
#[test]
fn test_resize_eviction_reaches_observers_without_write_lock() {
    use crate::observer::TerminalObserver;
    use crate::terminal::TerminalEvent;

    struct ZoneLockProbe {
        terminal: Arc<RwLock<Terminal>>,
        scrolled_out: AtomicBool,
        lock_was_free: AtomicBool,
    }

    impl TerminalObserver for ZoneLockProbe {
        fn on_zone_event(&self, event: &TerminalEvent) {
            if matches!(event, TerminalEvent::ZoneScrolledOut { .. }) {
                if self.terminal.try_write().is_some() {
                    self.lock_was_free.store(true, Ordering::SeqCst);
                }
                self.scrolled_out.store(true, Ordering::SeqCst);
            }
        }
    }

    for with_pixels in [false, true] {
        let mut session = new_test_session(20, 5, 4);
        let terminal_arc = Arc::clone(session.terminal_ref());
        let probe = Arc::new(ZoneLockProbe {
            terminal: Arc::clone(&terminal_arc),
            scrolled_out: AtomicBool::new(false),
            lock_was_free: AtomicBool::new(false),
        });
        {
            let mut term = terminal_arc.write();
            term.add_observer(probe.clone());
            let mut bytes =
                b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07"
                    .to_vec();
            for _ in 0..5 {
                bytes.extend_from_slice(b"\r\nxxxxxxxxxxxxxxxxxxxx");
            }
            term.process(&bytes);
        }
        assert!(!probe.scrolled_out.load(Ordering::SeqCst));

        if with_pixels {
            session
                .resize_with_pixels(5, 5, 50, 100)
                .expect("resize_with_pixels");
        } else {
            session.resize(5, 5).expect("resize");
        }

        assert!(
            probe.scrolled_out.load(Ordering::SeqCst),
            "observer missed ZoneScrolledOut from resize (with_pixels={with_pixels})"
        );
        assert!(
            probe.lock_was_free.load(Ordering::SeqCst),
            "resize delivered observer events under the write guard (with_pixels={with_pixels})"
        );
    }
}

#[test]
fn test_get_writer_before_spawn_is_none() {
    let session = new_test_session(80, 24, 1000);
    assert!(
        session.get_writer().is_none(),
        "writer should be None before spawn"
    );
}

#[test]
fn test_try_wait_before_spawn_returns_error() {
    let mut session = new_test_session(80, 24, 1000);
    let result = session.try_wait();
    assert!(result.is_err(), "try_wait before spawn should return error");
}

#[test]
fn test_kill_before_spawn_returns_error() {
    let mut session = new_test_session(80, 24, 1000);
    let result = session.kill();
    assert!(result.is_err(), "kill before spawn should return error");
}

#[test]
fn test_set_and_clear_output_callback() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let mut session = new_test_session(80, 24, 1000);
    let called = Arc::new(AtomicBool::new(false));
    let called_clone = called.clone();
    session.set_output_callback(Arc::new(move |_data: &[u8]| {
        called_clone.store(true, Ordering::Relaxed);
    }));
    session.clear_output_callback();
    // Drive real output through the reader thread, then assert the
    // cleared callback never fired even though content arrived.
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-CALLBACK"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-CALLBACK"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-CALLBACK");
    assert!(
        content.contains("ZQX-CALLBACK"),
        "output arrived: {content}"
    );
    assert!(
        !called.load(Ordering::Relaxed),
        "cleared callback must not fire"
    );
}

// ===================================================================
// Coverage-focused deterministic tests (no live PTY / no timing)
// ===================================================================

#[test]
fn test_child_pid_none_before_spawn() {
    // child_pid() must return None when no process has been spawned.
    let session = new_test_session(80, 24, 1000);
    assert_eq!(
        session.child_pid(),
        None,
        "child_pid should be None before spawn"
    );
}

#[test]
fn test_terminal_ref_returns_same_underlying_arc() {
    // terminal_ref() must return a reference to the SAME Arc that
    // terminal() clones — both should resolve to the same allocation.
    let session = new_test_session(80, 24, 1000);
    let cloned = session.terminal();
    let borrowed = session.terminal_ref();
    // Arc::ptr_eq confirms they point at the same allocation.
    assert!(
        Arc::ptr_eq(&cloned, borrowed),
        "terminal() and terminal_ref() must reference the same Arc"
    );
    // Sanity: the size reported through both is identical.
    assert_eq!(cloned.read().size(), borrowed.read().size());
}

#[test]
fn test_cursor_position_initial_origin() {
    // A freshly constructed terminal has its cursor at (0, 0).
    let session = new_test_session(80, 24, 1000);
    let (col, row) = session.cursor_position();
    assert_eq!(col, 0);
    assert_eq!(row, 0);
}

#[test]
fn test_get_line_in_bounds_initially_blank() {
    // A fresh terminal row exists but consists of blank (' ') cells.
    let session = new_test_session(80, 24, 1000);
    let line = session.get_line(0);
    assert!(line.is_some(), "row 0 should exist");
    let line = line.unwrap();
    assert_eq!(
        line.len(),
        80,
        "row 0 should have one cell per column initially"
    );
    assert!(
        line.chars().all(|c| c == ' '),
        "fresh row should be entirely blank spaces"
    );
}

#[test]
fn test_get_line_out_of_bounds_returns_none() {
    // Out-of-range rows must return None (no panic).
    let session = new_test_session(80, 24, 1000);
    assert!(
        session.get_line(24).is_none(),
        "row == height is out of range"
    );
    assert!(
        session.get_line(usize::MAX).is_none(),
        "huge row index is out of range"
    );
}

#[test]
fn test_content_initially_blank_or_empty() {
    // content() on a fresh terminal must not panic. It returns the
    // visible screen content; on a brand-new terminal it is blank.
    let session = new_test_session(80, 24, 1000);
    let content = session.content();
    // Every visible character should be whitespace (blank cells).
    assert!(
        content.chars().all(|c| c.is_whitespace() || c == '\n'),
        "fresh content() must contain only whitespace, got: {:?}",
        content
    );
}

#[test]
fn test_export_text_and_styled_on_fresh_terminal() {
    // export_text / export_styled must succeed on a fresh terminal
    // without panicking, even though no output has ever been processed.
    let session = new_test_session(80, 24, 1000);
    let text = session.export_text();
    let styled = session.export_styled();
    // Both must be valid UTF-8 strings (returned as String already).
    // text should be all-whitespace-or-newline; styled may contain
    // ANSI escapes so we only assert it does not panic and is a String.
    assert!(
        text.chars().all(|c| c.is_whitespace() || c == '\n'),
        "export_text on fresh terminal should be blank"
    );
    // Smoke check: styled is a string we can call .len() on without panic.
    let _ = styled.len();
}

#[test]
fn test_list_coprocesses_initially_empty() {
    // With no coprocess started, list must return an empty Vec.
    let session = new_test_session(80, 24, 1000);
    assert!(
        session.list_coprocesses().is_empty(),
        "list_coprocesses() must be empty before any start_coprocess"
    );
}

#[test]
fn test_coprocess_status_unknown_id_is_none() {
    // status of an unregistered coprocess id must return None
    // (distinguishes "no such id" from "stopped").
    let session = new_test_session(80, 24, 1000);
    assert_eq!(
        session.coprocess_status(999),
        None,
        "status for unknown id should be None"
    );
    assert_eq!(
        session.coprocess_status(0),
        None,
        "status for id 0 should be None before any coprocess started"
    );
}

#[test]
fn test_read_from_unknown_coprocess_is_err() {
    // read_from_coprocess must surface a deterministic error for an
    // unknown id (no panic, no blocking).
    let session = new_test_session(80, 24, 1000);
    let result = session.read_from_coprocess(42);
    assert!(
        result.is_err(),
        "read_from_coprocess on unknown id must return Err"
    );
    let msg = result.unwrap_err();
    assert!(
        msg.contains("42") || msg.to_lowercase().contains("not found"),
        "error message should reference the missing id or 'not found': {}",
        msg
    );
}

#[test]
fn test_read_coprocess_errors_unknown_id_is_err() {
    let session = new_test_session(80, 24, 1000);
    let result = session.read_coprocess_errors(7);
    assert!(
        result.is_err(),
        "read_coprocess_errors on unknown id must return Err"
    );
}

#[test]
fn test_write_to_unknown_coprocess_is_err() {
    // Writing to an unknown coprocess id must be a deterministic error
    // without touching any I/O.
    let session = new_test_session(80, 24, 1000);
    let result = session.write_to_coprocess(123, b"data");
    assert!(
        result.is_err(),
        "write_to_coprocess on unknown id must return Err"
    );
}

#[test]
fn test_stop_unknown_coprocess_is_err() {
    // stop_coprocess on an unknown id must return Err (no panic).
    let session = new_test_session(80, 24, 1000);
    let result = session.stop_coprocess(256);
    assert!(
        result.is_err(),
        "stop_coprocess on unknown id must return Err"
    );
}

#[test]
fn test_clear_output_callback_without_set_is_noop() {
    // clear_output_callback before any set must be safe (no panic) and
    // must not break the next spawn: drive output through afterwards.
    let mut session = new_test_session(80, 24, 1000);
    session.clear_output_callback();
    session.clear_output_callback(); // idempotent
    #[cfg(unix)]
    let result = session.spawn("/bin/sh", &["-c", "echo ZQX-NOOP-CLEAR"]);
    #[cfg(windows)]
    let result = session.spawn("cmd.exe", &["/C", "echo ZQX-NOOP-CLEAR"]);
    assert!(result.is_ok());
    let content = wait_for_text(&session, "ZQX-NOOP-CLEAR");
    assert!(
        content.contains("ZQX-NOOP-CLEAR"),
        "output flows: {content}"
    );
}

#[test]
fn test_set_env_does_not_affect_terminal_state() {
    // set_env stores vars for later spawn; it must NOT mutate the
    // terminal grid/size/cursor. Regression guard for accidental
    // side effects.
    let mut session = new_test_session(80, 24, 1000);
    let size_before = session.size();
    let cursor_before = session.cursor_position();
    let gen_before = session.update_generation();

    session.set_env("FOO", "bar");
    session.set_env("BAZ", "qux");

    assert_eq!(session.size(), size_before, "size must not change");
    assert_eq!(
        session.cursor_position(),
        cursor_before,
        "cursor must not move"
    );
    assert_eq!(
        session.update_generation(),
        gen_before,
        "generation must not advance from set_env"
    );
}

#[test]
fn test_set_cwd_does_not_affect_terminal_state() {
    // set_cwd stores a path string; it must not alter terminal state.
    let mut session = new_test_session(80, 24, 1000);
    let size_before = session.size();
    let gen_before = session.update_generation();

    session.set_cwd(std::path::Path::new("/tmp"));

    assert_eq!(session.size(), size_before);
    assert_eq!(session.update_generation(), gen_before);
}

#[test]
fn test_resize_does_not_advance_generation() {
    // resize() mutates terminal size but, unlike PTY reads, does NOT
    // bump update_generation (the counter only advances on PTY reads).
    // This pins that contract so callers relying on it for redraw
    // detection keep working.
    let mut session = new_test_session(80, 24, 1000);
    let gen_before = session.update_generation();
    let res = session.resize(90, 30);
    assert!(res.is_ok(), "resize before spawn should be ok");
    assert_eq!(session.size(), (90, 30), "size must reflect new dimensions");
    assert_eq!(
        session.update_generation(),
        gen_before,
        "resize must NOT advance the update_generation counter"
    );
}

#[test]
fn test_resize_with_pixels_zero_dimensions_no_div_by_zero() {
    // resize_with_pixels guards against cols==0 / rows==0 in its
    // per-cell division. Verify that path doesn't panic.
    let mut session = new_test_session(80, 24, 1000);
    // cols = 0 -> cell math skipped; must not divide-by-zero.
    let res = session.resize_with_pixels(0, 0, 100, 100);
    assert!(res.is_ok(), "resize_with_pixels(0,0,...) should not panic");
    // Valid resize with pixels should also work and be observable via size().
    let res = session.resize_with_pixels(40, 12, 400, 240);
    assert!(res.is_ok());
    assert_eq!(session.size(), (40, 12));
}

#[test]
fn test_resize_with_pixels_advances_size_not_generation() {
    // Same generation contract as plain resize (no PTY read happened).
    let mut session = new_test_session(80, 24, 1000);
    let gen_before = session.update_generation();
    let res = session.resize_with_pixels(100, 30, 700, 600);
    assert!(res.is_ok());
    assert_eq!(session.size(), (100, 30));
    assert_eq!(
        session.update_generation(),
        gen_before,
        "resize_with_pixels must NOT advance update_generation"
    );
}

#[test]
fn test_get_default_shell_is_absolute_path_on_unix() {
    // On Unix the default-shell resolver returns either $SHELL (when it
    // is an existing file) or /bin/sh. Either way, the result must be
    // non-empty and, on unix, start with '/' (absolute).
    let shell = PtySession::get_default_shell();
    assert!(!shell.is_empty());
    #[cfg(unix)]
    assert!(
        shell.starts_with('/'),
        "Unix default shell should be an absolute path, got: {}",
        shell
    );
}

#[test]
fn test_wait_before_spawn_returns_not_started_error() {
    // wait() on a session that never spawned must surface NotStartedError,
    // not block. (It cannot block because self.child is None.)
    let mut session = new_test_session(80, 24, 1000);
    let result = session.wait();
    assert!(
        result.is_err(),
        "wait() before spawn should return an error"
    );
    match result {
        Err(PtyError::NotStartedError) => {}
        other => panic!("expected NotStartedError, got {:?}", other),
    }
}

#[test]
fn test_try_wait_before_spawn_returns_not_started_error() {
    // Mirror of the existing try_wait test, but pin the specific variant
    // so future refactors don't silently swap error types.
    let mut session = new_test_session(80, 24, 1000);
    assert!(matches!(session.try_wait(), Err(PtyError::NotStartedError)));
}

#[test]
fn test_kill_before_spawn_returns_not_started_error() {
    let mut session = new_test_session(80, 24, 1000);
    assert!(matches!(session.kill(), Err(PtyError::NotStartedError)));
}

#[test]
fn test_write_before_spawn_returns_not_started_error() {
    // write() must fail deterministically with NotStartedError before spawn.
    let mut session = new_test_session(80, 24, 1000);
    assert!(matches!(
        session.write(b"data"),
        Err(PtyError::NotStartedError)
    ));
}

#[test]
fn test_write_str_before_spawn_returns_not_started_error() {
    // write_str delegates to write(), so the same error path applies.
    let mut session = new_test_session(80, 24, 1000);
    assert!(matches!(
        session.write_str("data"),
        Err(PtyError::NotStartedError)
    ));
}

#[test]
fn test_get_writer_is_none_before_and_after_no_spawn() {
    // The writer field stays None until a successful spawn.
    let session = new_test_session(80, 24, 1000);
    assert!(session.get_writer().is_none());
}

#[test]
fn test_scrollback_accessors_consistent_on_fresh_terminal() {
    // scrollback() and scrollback_len() must agree on a fresh terminal:
    // both should report "empty".
    let session = new_test_session(80, 24, 1000);
    let sb_vec = session.scrollback();
    let sb_len = session.scrollback_len();
    assert_eq!(sb_len, 0);
    assert_eq!(sb_vec.len(), 0);
    assert!(
        sb_len == sb_vec.len(),
        "scrollback_len() ({}) and scrollback().len() ({}) must agree",
        sb_len,
        sb_vec.len()
    );
}

#[test]
fn test_has_updates_since_future_generation_is_false() {
    // has_updates_since(gen) where gen > current must be false
    // (no updates between now and a future generation).
    let session = new_test_session(80, 24, 1000);
    let current = session.update_generation();
    assert!(
        !session.has_updates_since(current + 1),
        "has_updates_since(future_gen) must be false"
    );
    assert!(
        !session.has_updates_since(current + 1000),
        "has_updates_since(far_future_gen) must be false"
    );
}

/// The geometry mirror (ENH-023): `size()` is served from atomics the
/// resize path refreshes, so a resize is visible with no `process()`
/// call, and the cursor tracks fed output without a reader thread.
#[test]
fn size_and_cursor_serve_from_the_geometry_mirror() {
    let mut session = new_test_session(80, 24, 1000);
    assert_eq!(session.size(), (80, 24));
    assert_eq!(session.cursor_position(), (0, 0));

    session.resize(100, 30).expect("resize");
    assert_eq!(
        session.size(),
        (100, 30),
        "resize is visible from size() without any process() call"
    );

    // Fed output moves the mirrored cursor: two lines, cursor parked
    // after the text on the second row.
    session.with_terminal_mut(|term| {
        term.process(b"AB\r\nCD");
    });
    assert_eq!(session.cursor_position(), (2, 1));
    assert_eq!(
        session.snapshot_geometry(),
        ((100, 30), (2, 1)),
        "the locked snapshot agrees with the mirror"
    );
}

/// Dropping a session that was constructed but never spawned must
/// run Drop cleanly (kills coprocesses, signals reader) without
/// panicking — there is no child, no reader thread, no writer.
#[test]
fn test_drop_on_unspawned_session_does_not_panic() {
    // Dropping a session that was constructed but never spawned must
    // run Drop cleanly (kills coprocesses, signals reader) without
    // panicking — there is no child, no reader thread, no writer.
    let _session = new_test_session(80, 24, 1000);
    // Bound the scope so Drop runs before the assertion completes.
    let dropped_ok = std::panic::catch_unwind(|| {
        let _s = new_test_session(10, 5, 100);
        // explicit drop
        drop(_s);
    });
    assert!(
        dropped_ok.is_ok(),
        "Dropping an unspawned PtySession must not panic"
    );
}

/// A PTY spawned from an environment carrying PAR_MUX_* vars gets none of
/// them (they carry the OUTER pane's identity), unless set_env adds them
/// back — which is exactly how mux panes seed their own values. The
/// synthetic var proves the prefix rule covers identity vars beyond the
/// ones a daemon exports today.
/// A parent env for the env-drop tests: the real env's spawn essentials
/// (cmd.exe will not start without `SystemRoot`/`COMSPEC`, and a present
/// `HOME` keeps portable-pty off its non-thread-safe `getpwuid` fallback)
/// plus `outer`, the vars under test. Injected through
/// `parent_env_override`, so no test mutates the process env (QA-196).
fn parent_env_with(outer: &[(&str, &str)]) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    const ESSENTIALS: &[&str] = &[
        "PATH",
        "HOME",
        "SystemRoot",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "USERPROFILE",
    ];
    let mut env: Vec<(std::ffi::OsString, std::ffi::OsString)> = ESSENTIALS
        .iter()
        .filter_map(|&key| std::env::var_os(key).map(|value| (key.into(), value)))
        .collect();
    env.extend(outer.iter().map(|&(key, value)| (key.into(), value.into())));
    env
}

#[test]
fn par_mux_env_does_not_leak_into_spawned_ptys() {
    let mut session = new_test_session(80, 24, 1000);
    session.parent_env_override = Some(parent_env_with(&[(
        "PAR_MUX_LEAK_PROBE",
        "stale-outer-value",
    )]));
    // set_env runs after the drop, so this one survives as the pane's own.
    session.set_env("PAR_MUX_PANE_ID", "42");

    #[cfg(unix)]
    let (shell, flag, probe) = (
        "/bin/sh",
        "-c",
        "echo LEAK=[$PAR_MUX_LEAK_PROBE] OWN=[$PAR_MUX_PANE_ID]",
    );
    #[cfg(windows)]
    let (shell, flag, probe) = (
        "cmd.exe",
        "/C",
        "echo LEAK=[%PAR_MUX_LEAK_PROBE%] OWN=[%PAR_MUX_PANE_ID%]",
    );
    session.spawn(shell, &[flag, probe]).expect("probe spawns");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let screen = session.with_terminal(|term| term.content());
        if screen.contains("LEAK=[") {
            // sh expands an unset var to empty; cmd.exe echoes %VAR%
            // literally — both shapes prove the drop. OWN=[42] expands
            // on either shell and proves set_env survives it.
            #[cfg(unix)]
            let dropped = screen.contains("LEAK=[]");
            #[cfg(windows)]
            let dropped = screen.contains("LEAK=[%PAR_MUX_LEAK_PROBE%]");
            assert!(dropped, "the outer pane's PAR_MUX_* leaked in: {screen}");
            assert!(
                screen.contains("OWN=[42]"),
                "set_env values survive the drop: {screen}"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "probe never ran; screen so far: {screen}"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// A PTY spawned from an environment carrying the OUTER agent session's
/// identity vars gets none of them (herdr parity, pane.rs
/// apply_pane_launch_env): a pane is not a child agent of whatever
/// started the daemon, and nested-session detection keyed on these vars
/// (omp's OMPCODE check) would otherwise hide the pane's own agents
/// from rosters. set_env opts back in for an intentional child session.
#[test]
fn outer_agent_identity_env_does_not_leak_into_spawned_ptys() {
    let mut session = new_test_session(80, 24, 1000);
    session.parent_env_override = Some(parent_env_with(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "outer-session"),
        ("CLAUDE_CODE_CHILD_SESSION", "1"),
        ("CLAUDE_CODE_MESSAGING_TOKEN", "outer-token"),
        ("OMPCODE", "1"),
        ("CODEX_THREAD_ID", "outer-thread"),
    ]));
    // set_env runs after the drop, so an intentional child session can
    // opt back in.
    session.set_env("OMPCODE", "1");

    #[cfg(unix)]
    let (shell, flag, probe) = (
        "/bin/sh",
        "-c",
        "echo CC=[$CLAUDECODE] CS=[$CLAUDE_CODE_SESSION_ID] CH=[$CLAUDE_CODE_CHILD_SESSION] CT=[$CLAUDE_CODE_MESSAGING_TOKEN] OC=[$OMPCODE] CX=[$CODEX_THREAD_ID]",
    );
    #[cfg(windows)]
    let (shell, flag, probe) = (
        "cmd.exe",
        "/C",
        "echo CC=[%CLAUDECODE%] CS=[%CLAUDE_CODE_SESSION_ID%] CH=[%CLAUDE_CODE_CHILD_SESSION%] CT=[%CLAUDE_CODE_MESSAGING_TOKEN%] OC=[%OMPCODE%] CX=[%CODEX_THREAD_ID%]",
    );
    session.spawn(shell, &[flag, probe]).expect("probe spawns");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let screen = session.with_terminal(|term| term.content());
        if screen.contains("CC=[") {
            // sh expands an unset var to empty ([]); cmd.exe echoes the
            // literal %VAR% — both prove the drop. The opted-in OMPCODE
            // expands to its value on either shell.
            #[cfg(unix)]
            let (cc, cs, ch, ct, cx) = ("CC=[]", "CS=[]", "CH=[]", "CT=[]", "CX=[]");
            #[cfg(windows)]
            let (cc, cs, ch, ct, cx) = (
                "CC=[%CLAUDECODE%]",
                "CS=[%CLAUDE_CODE_SESSION_ID%]",
                "CH=[%CLAUDE_CODE_CHILD_SESSION%]",
                "CT=[%CLAUDE_CODE_MESSAGING_TOKEN%]",
                "CX=[%CODEX_THREAD_ID%]",
            );
            assert!(screen.contains(cc), "CLAUDECODE leaked: {screen}");
            assert!(
                screen.contains(cs),
                "CLAUDE_CODE_SESSION_ID leaked: {screen}"
            );
            assert!(
                screen.contains(ch),
                "CLAUDE_CODE_CHILD_SESSION leaked: {screen}"
            );
            assert!(
                screen.contains(ct),
                "CLAUDE_CODE_MESSAGING_TOKEN leaked: {screen}"
            );
            assert!(
                screen.contains("OC=[1]"),
                "set_env opt-back-in must survive the drop: {screen}"
            );
            assert!(screen.contains(cx), "CODEX_THREAD_ID leaked: {screen}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "probe never ran; screen so far: {screen}"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// ARC-004: the session's export methods build from a copy taken under the
/// read lock, and must stay byte-identical to the terminal's own exports.
#[test]
fn session_exports_match_terminal_exports() {
    let session = new_test_session(12, 4, 100);
    session.with_terminal_mut(|term| {
        for i in 0..10 {
            term.process(format!("row {i}\r\n").as_bytes());
        }
        term.process(b"a soft wrapped tail line");
    });
    let (text, styled, scrollback) =
        session.with_terminal(|term| (term.export_text(), term.export_styled(), term.scrollback()));
    assert!(!scrollback.is_empty());
    assert_eq!(session.export_text(), text);
    assert_eq!(session.export_styled(), styled);
    assert_eq!(session.scrollback(), scrollback);
}

// --- Damage-aware output callback (card 01a19ca4) ------------------------

#[cfg(unix)]
type DamageChunk = (Vec<u8>, u64, Vec<(u32, u32)>);

#[cfg(unix)]
/// Collect the chunks the reader hands the damage-aware callback.
fn collect_damage_chunks() -> (Arc<Mutex<Vec<DamageChunk>>>, OutputDamageCallback) {
    let chunks: Arc<Mutex<Vec<DamageChunk>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&chunks);
    let callback: OutputDamageCallback = Arc::new(move |data, generation, _stamp, ranges| {
        sink.lock()
            .push((data.to_vec(), generation, ranges.to_vec()));
    });
    (chunks, callback)
}

#[cfg(unix)]
/// Block until `ready` holds or the deadline passes (bounded like the
/// spawn-then-assert siblings above).
fn wait_for(what: &str, deadline: std::time::Instant, ready: impl Fn() -> bool) {
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what} never became true"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(unix)]
/// Ranges are valid viewport coordinates in ascending, non-overlapping
/// order; generations are monotonic. This is the API contract the
/// streaming layer forwards verbatim (card 01a19ca4 acceptance 2).
fn assert_damage_invariants(chunks: &[DamageChunk], rows: u32) {
    let mut last_generation = 0u64;
    for (data, generation, ranges) in chunks {
        assert!(
            *generation >= last_generation,
            "generation went backwards: {generation} after {last_generation} (chunk {:?})",
            String::from_utf8_lossy(data)
        );
        last_generation = *generation;
        let mut previous_end: Option<u32> = None;
        for &(start, end) in ranges {
            assert!(start <= end, "inverted range {start}-{end}");
            assert!(
                start < rows && end < rows,
                "range {start}-{end} out of {rows} rows"
            );
            if let Some(prev) = previous_end {
                assert!(
                    start > prev,
                    "ranges overlap or descend: {prev} then {start} ({ranges:?})"
                );
            }
            previous_end = Some(end);
        }
    }
}

/// Every chunk the reader dispatches carries in-bounds, ascending,
/// non-overlapping ranges under a monotonic generation, driven by a real
/// shell printing across several reads.
#[cfg(unix)]
#[test]
fn damage_ranges_are_in_bounds_ascending_and_generations_monotonic() {
    let mut session = new_test_session(80, 24, 1000);
    let (chunks, callback) = collect_damage_chunks();
    session.set_output_callback_with_damage(callback);
    session
        .spawn(
            "/bin/sh",
            &[
                "-c",
                "printf 'A%d\\n' $(seq 1 10); printf 'B%d\\n' $(seq 1 30); sleep 5",
            ],
        )
        .expect("spawn");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_for("the final marker chunk", deadline, || {
        chunks
            .lock()
            .iter()
            .any(|(data, _, _)| data.windows(3).any(|w| w == b"B30"))
    });

    let collected = chunks.lock().clone();
    assert!(!collected.is_empty(), "the reader dispatched no chunks");
    assert_damage_invariants(&collected, 24);
}

/// Wholesale changes — scroll, alternate-screen switch, RIS — mark the
/// whole viewport, so the chunk that performed each reports ranges
/// covering 0..rows-1: complete coverage or nothing, never a partial
/// stale hint (acceptance 3; snapshot restore rides the same
/// `invalidate_visible_screen` path as RIS).
#[cfg(unix)]
#[test]
fn wholesale_changes_report_the_whole_viewport() {
    let mut session = new_test_session(80, 24, 1000);
    let (chunks, callback) = collect_damage_chunks();
    session.set_output_callback_with_damage(callback);
    // One printf per scenario, separated by sleeps so each lands in its
    // own PTY read.
    session
        .spawn(
            "/bin/sh",
            &[
                "-c",
                "printf 'SCROLL-START\\n'; sleep 0.3; \
                 printf 'L%d\\n' $(seq 1 40); sleep 0.3; \
                 printf 'RIS-NEXT\\033c'; sleep 0.3; \
                 printf 'ALT-NEXT\\033[?1049h'; sleep 0.3; \
                 printf 'ALT-EXIT\\033[?1049l'; sleep 5",
            ],
        )
        .expect("spawn");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    wait_for("the alt-screen exit chunk", deadline, || {
        chunks
            .lock()
            .iter()
            .any(|(data, _, _)| data.windows(8).any(|w| w == b"ALT-EXIT"))
    });

    let collected = chunks.lock().clone();
    assert_damage_invariants(&collected, 24);

    // The 40-line printf overflows the 24-row viewport: the chunk that
    // completes it scrolled, and a scroll dirties every row. (The PTY's
    // ONLCR renders each line `L<n>\r\n`, so match the line body only.)
    let scrolled: Vec<&DamageChunk> = collected
        .iter()
        .filter(|(data, _, _)| data.windows(3).any(|w| w == b"L40"))
        .collect();
    assert!(
        !scrolled.is_empty(),
        "no chunk carried the scroll's end; chunks: {:?}",
        collected
            .iter()
            .map(|(d, g, r)| (String::from_utf8_lossy(d).to_string(), *g, r.clone()))
            .collect::<Vec<_>>()
    );
    for (data, _, ranges) in scrolled {
        assert!(
            ranges.contains(&(0, 23)),
            "the scrolling chunk must cover the whole viewport, got {ranges:?} ({:?})",
            String::from_utf8_lossy(data)
        );
    }

    // RIS (`ESC c`) invalidates the screen wholesale: the chunk carrying
    // the reset byte reports the whole viewport.
    let ris = collected
        .iter()
        .find(|(data, _, _)| data.windows(2).any(|w| w == b"\x1bc"))
        .expect("no chunk carried the RIS byte");
    assert!(
        ris.2.contains(&(0, 23)),
        "RIS must cover the whole viewport, got {:?} ({:?})",
        ris.2,
        String::from_utf8_lossy(&ris.0)
    );

    // Alternate-screen entry and exit each invalidate the screen.
    for marker in [b"1049h".as_slice(), b"1049l".as_slice()] {
        let hit = collected
            .iter()
            .find(|(data, _, ranges)| {
                data.windows(marker.len()).any(|w| w == marker) && !ranges.is_empty()
            })
            .unwrap_or_else(|| panic!("no chunk carried {}", String::from_utf8_lossy(marker)));
        assert!(
            hit.2.contains(&(0, 23)),
            "alt-screen switch must cover the whole viewport, got {:?}",
            hit.2
        );
    }
}

/// A resize marks every row; the first chunk after one reports the whole
/// viewport so a client never keeps pre-resize geometry hints.
#[cfg(unix)]
#[test]
fn resize_marks_the_whole_viewport_for_the_next_chunk() {
    let mut session = new_test_session(80, 24, 1000);
    let (chunks, callback) = collect_damage_chunks();
    session.set_output_callback_with_damage(callback);
    // Settle on a chunk the shell always prints, so the reader's damage
    // chain anchor predates the resize — a resize landing before the
    // reader even started folds into the anchor instead of the first
    // chunk's ranges (a benign race a client covers through the resize
    // event, but not what this test pins).
    session
        .spawn("/bin/sh", &["-c", "printf 'FIRST-MARK\\n'; sleep 5"])
        .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_for("the first chunk", deadline, || {
        chunks
            .lock()
            .iter()
            .any(|(data, _, _)| data.windows(5).any(|w| w == b"FIRST"))
    });
    chunks.lock().clear();

    session.resize(100, 30).expect("resize");
    session.write(b"RESIZED-MARK\n").expect("write");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_for("the post-resize chunk", deadline, || {
        chunks
            .lock()
            .iter()
            .any(|(data, _, _)| data.windows(7).any(|w| w == b"RESIZED"))
    });

    let collected = chunks.lock().clone();
    assert_damage_invariants(&collected, 30);
    let hit = collected
        .iter()
        .find(|(data, _, _)| data.windows(7).any(|w| w == b"RESIZED"))
        .expect("the post-resize chunk");
    assert!(
        hit.2.contains(&(0, 29)),
        "the first chunk after a resize must cover the whole 30-row viewport, got {:?}",
        hit.2
    );
}

/// The plain callback keeps its exact pre-damage shape when no damage
/// callback is installed: same bytes, no other change.
#[cfg(unix)]
#[test]
fn plain_output_callback_still_receives_the_bytes() {
    let mut session = new_test_session(80, 24, 1000);
    let collected: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&collected);
    session.set_output_callback(Arc::new(move |data: &[u8]| {
        sink.lock().extend_from_slice(data);
    }));
    session
        .spawn("/bin/sh", &["-c", "printf 'PLAIN-MARK\\n'; sleep 5"])
        .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_for("the plain callback bytes", deadline, || {
        String::from_utf8_lossy(&collected.lock()).contains("PLAIN-MARK")
    });
}

/// When both callbacks are installed, the damage-aware one wins and the
/// plain one stays silent (documented precedence).
#[cfg(unix)]
#[test]
fn damage_callback_takes_precedence_over_the_plain_one() {
    let mut session = new_test_session(80, 24, 1000);
    let (chunks, callback) = collect_damage_chunks();
    session.set_output_callback_with_damage(callback);
    let plain: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let plain_sink = Arc::clone(&plain);
    session.set_output_callback(Arc::new(move |data: &[u8]| {
        plain_sink.lock().extend_from_slice(data);
    }));
    session
        .spawn("/bin/sh", &["-c", "printf 'PRECEDENCE-MARK\\n'; sleep 5"])
        .expect("spawn");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    wait_for("the damage callback bytes", deadline, || {
        chunks
            .lock()
            .iter()
            .any(|(data, _, _)| data.windows(10).any(|w| w == b"PRECEDENCE"))
    });
    assert!(
        plain.lock().is_empty(),
        "the plain callback must not fire when the damage one is set"
    );
}

/// Card 01a1dd15: a failed `master.resize` (the ioctl half) must leave the
/// grid untouched — PTY-first ordering means nothing moves on failure, so
/// the grid can never run ahead of the child's kernel winsize.
#[cfg(unix)]
#[test]
fn resize_ioctl_failure_leaves_grid_at_old_size() {
    let mut session = new_test_session(80, 24, 1000);
    session
        .spawn("/bin/sh", &["-c", "sleep 30"])
        .expect("spawn");
    session.fail_next_resize_step.store(1, Ordering::Relaxed);
    let err = session
        .resize(100, 30)
        .expect_err("injected master.resize failure must surface");
    assert!(
        err.to_string().contains("injected"),
        "unexpected error: {err}"
    );
    assert_eq!(session.size(), (80, 24), "grid stays at the old size");
    {
        let term = session.terminal();
        assert_eq!(term.read().size(), (80, 24), "terminal grid untouched");
    }
    session.kill().expect("kill");
}

/// Card 01a1dd15: a SIGWINCH delivery failure after a successful ioctl
/// must surface as Err and skip the reflow, so the grid does not run
/// ahead of a child that was never notified. No delivery is attempted
/// while the injection is armed.
#[cfg(unix)]
#[test]
fn resize_sigwinch_failure_surfaces_and_skips_reflow() {
    let mut session = new_test_session(80, 24, 1000);
    session
        .spawn("/bin/sh", &["-c", "sleep 30"])
        .expect("spawn");
    let before = session.signals_sent.load(Ordering::SeqCst);
    session.fail_next_resize_step.store(2, Ordering::Relaxed);
    let err = session
        .resize(100, 30)
        .expect_err("injected SIGWINCH failure must surface");
    assert!(
        err.to_string().contains("SIGWINCH"),
        "unexpected error: {err}"
    );
    assert_eq!(
        session.size(),
        (80, 24),
        "reflow skipped on SIGWINCH failure"
    );
    assert_eq!(
        session.signals_sent.load(Ordering::SeqCst),
        before,
        "the injected failure fires before any delivery attempt"
    );
    session.fail_next_resize_step.store(0, Ordering::Relaxed);
    session.kill().expect("kill");
}

/// Sessions without a PTY (mirrors) resize the grid and skip the PTY half
/// silently — the PTY-first ordering must not turn a missing master into
/// an error.
#[test]
fn resize_without_a_pty_resizes_the_grid() {
    let mut session = new_test_session(80, 24, 1000);
    session.resize(120, 40).expect("resize");
    assert_eq!(session.size(), (120, 40));
    {
        let term = session.terminal();
        assert_eq!(term.read().size(), (120, 40));
    }
}

/// Card 01a218f2 criterion 2 probe: a recording-off write must not need the
/// exclusive Terminal lock. The test holds the Terminal write lock while
/// the write lands; the old code took `terminal.write()` before the tty
/// write and would have blocked until the holder released.
#[cfg(unix)]
#[test]
fn write_without_recording_needs_no_terminal_write_lock() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let mut session = new_test_session(80, 24, 100);
    session.spawn("cat", &[]).expect("spawn cat");

    let term = Arc::clone(&session.terminal);
    let holder = std::thread::spawn(move || {
        let _guard = term.write();
        std::thread::sleep(Duration::from_millis(400));
    });
    // Deterministic: wait until the holder actually owns the write lock
    // (try_write fails exactly then), so the write below always races a
    // held lock.
    let deadline = Instant::now() + Duration::from_secs(2);
    while session.terminal.try_write().is_some() {
        assert!(Instant::now() < deadline, "lock holder never acquired");
        std::thread::sleep(Duration::from_millis(2));
    }

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut session = session;
        let result = session.write(b"probe\n");
        tx.send(result).expect("probe channel");
    });
    let result = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("write blocked on the Terminal lock while recording was off");
    result.expect("write with held Terminal lock");
    holder.join().expect("holder");
}

/// Card 01a218f2 criterion 3, input half: recording stays byte-exact when
/// enabled — writes land in the recording as Input events with the exact
/// bytes, in write order, even though the write call only enqueues.
#[cfg(unix)]
#[test]
fn write_records_input_exactly_when_enabled() {
    let mut session = new_test_session(80, 24, 100);
    session.spawn("cat", &[]).expect("spawn cat");
    session.terminal_write().start_recording(Some("t".into()));

    session.write(b"echo one\r").expect("write 1");
    session.write(b"echo two\r").expect("write 2");

    let rec = session
        .terminal_write()
        .stop_recording()
        .expect("recording active");
    let inputs: Vec<&[u8]> = rec
        .events
        .iter()
        .filter(|e| e.event_type == crate::terminal::RecordingEventType::Input)
        .map(|e| e.data.as_slice())
        .collect();
    assert_eq!(
        inputs,
        vec![b"echo one\r".as_slice(), b"echo two\r".as_slice()]
    );
}

/// The recording flag the session captured stays THE terminal's flag:
/// start/stop via the Terminal flips the session's copy (the PTY input
/// gate reads this exact cell), and a RIS mid-recording must not orphan
/// the shared Arc (the old whole-struct swap would have).
#[test]
fn recording_flag_identity_survives_ris_and_start_stop() {
    let session = new_test_session(80, 24, 100);
    let captured = session.recording_flag.clone();

    session.terminal_write().start_recording(None);
    assert!(captured.load(Ordering::SeqCst), "flag parity on start");

    // RIS replaces the whole Terminal (`*self = fresh`); the swap must
    // preserve the flag Arc's identity.
    session.terminal_write().process(b"\x1bc");
    let after_ris = session.terminal.read().recording_flag();
    assert!(
        Arc::ptr_eq(&captured, &after_ris),
        "RIS orphaned the shared recording flag Arc"
    );
    assert!(
        session.terminal.read().is_recording(),
        "recording must survive RIS"
    );

    session.terminal_write().stop_recording();
    assert!(!captured.load(Ordering::SeqCst), "flag parity on stop");
}

/// Input reaches the child in FIFO enqueue order across chunk boundaries.
#[cfg(unix)]
#[test]
fn input_queue_delivers_chunks_in_fifo_order() {
    use std::time::{Duration, Instant};

    let mut session = new_test_session(80, 24, 100);
    session.spawn("cat", &[]).expect("spawn cat");

    let chunks: Vec<String> = (0..8).map(|i| format!("CHUNK{i:02}-END\n")).collect();
    for chunk in &chunks {
        session.write(chunk.as_bytes()).expect("enqueue");
    }
    // Drain time is bounded: 8 tiny chunks with echo on land in
    // milliseconds; poll the terminal content for the last chunk, then
    // verify full order.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = session.export_text();
        if text.contains("CHUNK07-END") {
            break;
        }
        assert!(Instant::now() < deadline, "chunks never reached the child");
        std::thread::sleep(Duration::from_millis(10));
    }
    let text = session.export_text();
    let mut search_from = 0;
    for chunk in &chunks {
        let at = text[search_from..]
            .find(chunk)
            .unwrap_or_else(|| panic!("chunk {chunk} out of order"));
        search_from += at + chunk.len();
    }
}

/// Two writers: a multi-part write is never split, and the recording holds
/// the chunks in the order the tty gets them.
#[test]
fn input_queue_keeps_parts_together_and_records_in_queue_order() {
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let session = new_test_session(80, 24, 100);
    session.terminal_write().start_recording(None);
    let sink = Sink::default();
    let queue = InputWriterQueue::start(
        Arc::new(Mutex::new(Box::new(sink.clone()))),
        Arc::clone(&session.terminal),
        Arc::clone(&session.recording_flag),
    )
    .expect("the drain thread starts");

    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..2000 {
                queue.write_parts(&[b"<", b"p", b">"]).expect("parts");
            }
        });
        scope.spawn(|| {
            for _ in 0..2000 {
                queue.write(b".").expect("single");
            }
        });
    });
    queue.shutdown(None);

    let written = sink.0.lock().clone();
    assert_eq!(written.len(), 8000);
    let text = String::from_utf8(written.clone()).expect("ascii");
    assert_eq!(text.matches("<p>").count(), 2000, "a write split the parts");
    let recording = session
        .terminal_write()
        .stop_recording()
        .expect("recording");
    let recorded: Vec<u8> = recording
        .events
        .iter()
        .flat_map(|event| event.data.clone())
        .collect();
    assert!(
        recorded == written,
        "recording order differs from tty order"
    );
}

/// Closing the queue releases a blocked sender while the drain thread is
/// still stuck in the tty write, whatever the platform does with a dead
/// child's tty.
#[test]
fn closing_the_input_queue_releases_a_sender_while_the_tty_is_stuck() {
    use std::sync::mpsc::{channel, Receiver};
    use std::time::{Duration, Instant};

    struct Stuck(Receiver<()>);
    impl Write for Stuck {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            // Returns once the test drops the sender.
            let _ = self.0.recv();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for abort in [true, false] {
        let session = new_test_session(80, 24, 100);
        let (release, stuck) = channel::<()>();
        let queue = Arc::new(
            InputWriterQueue::start(
                Arc::new(Mutex::new(Box::new(Stuck(stuck)))),
                Arc::clone(&session.terminal),
                Arc::clone(&session.recording_flag),
            )
            .expect("the drain thread starts"),
        );
        let (result, results) = channel();
        let writer = Arc::clone(&queue);
        std::thread::spawn(move || {
            for _ in 0..40 {
                let written = writer.write(b"x").is_ok();
                let _ = result.send(written);
                if !written {
                    return;
                }
            }
        });
        // One chunk in flight and a full queue behind it.
        while results.recv_timeout(Duration::from_millis(500)) == Ok(true) {}

        let started = Instant::now();
        if abort {
            queue.abort();
        } else {
            queue.shutdown(None);
        }
        assert!(started.elapsed() < Duration::from_secs(5), "abort={abort}");
        let blocked = results.recv_timeout(Duration::from_secs(5));
        drop(release);
        assert_eq!(
            blocked,
            Ok(false),
            "abort={abort}: the sender stayed blocked"
        );
    }
}

/// A tty write failure latches a sticky error: the enqueue-time call may
/// return `Ok` (the drain thread fails asynchronously), but the next write
/// reports the failure and the queue keeps consuming (no blocked senders).
/// `shutdown()` afterwards leaves the queue refusing writes.
#[test]
fn input_queue_latches_tty_errors_sticky() {
    struct AlwaysFail;
    impl Write for AlwaysFail {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("injected tty failure"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("injected tty failure"))
        }
    }
    let session = new_test_session(80, 24, 100);
    let queue = InputWriterQueue::start(
        Arc::new(Mutex::new(Box::new(AlwaysFail))),
        Arc::clone(&session.terminal),
        Arc::clone(&session.recording_flag),
    )
    .expect("the drain thread starts");

    let _ = queue.write(b"first");
    // One drain iteration later the latch is set for certain.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let err = queue
        .write(b"second")
        .expect_err("sticky latched failure expected");
    assert!(
        err.to_string().contains("injected tty failure"),
        "unexpected error: {err}"
    );

    queue.shutdown(None);
    assert!(
        queue.write(b"third").is_err(),
        "writes after shutdown must fail"
    );
}

/// A startup failure after the child exists must roll the session back to
/// its never-started shape and reap the child (no leaked process, no
/// half-installed workers), and the same session must spawn cleanly again.
#[cfg(unix)]
fn assert_rolled_back(session: &PtySession, label: &str) {
    assert!(!session.is_running(), "{label}: running must be false");
    assert!(session.child.is_none(), "{label}: child handle leaked");
    assert!(session.pty_master.is_none(), "{label}: master leaked");
    assert!(session.writer.is_none(), "{label}: writer leaked");
    assert!(session.input_queue.is_none(), "{label}: input queue leaked");
    assert!(
        session.reader_thread.is_none(),
        "{label}: reader thread leaked"
    );
    assert!(session.child_pid.is_none(), "{label}: pid retained");
    let pid = test_seam::last_child_pid().expect("a child was spawned before the failure");
    // SAFETY: signal 0 only probes for existence.
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    assert!(!alive, "{label}: child {pid} still exists after rollback");
}

#[cfg(unix)]
fn assert_respawn_works(session: &mut PtySession) {
    session
        .spawn("/usr/bin/true", &[])
        .expect("the session spawns again after a rolled-back failure");
    let _ = session.wait();
}

#[cfg(unix)]
#[test]
fn input_writer_thread_failure_fails_spawn_and_rolls_back() {
    let mut session = new_test_session(80, 24, 100);
    test_seam::fail_next("pty-input-writer");
    let err = session
        .spawn("/bin/sleep", &["30"])
        .expect_err("a dead input writer must fail spawn, not report Ok");
    assert!(
        err.to_string().contains("pty-input-writer"),
        "error names the failed worker: {err}"
    );
    assert_rolled_back(&session, "input writer");
    assert_respawn_works(&mut session);
}

#[cfg(unix)]
#[test]
fn reader_thread_failure_fails_spawn_and_rolls_back() {
    let mut session = new_test_session(80, 24, 100);
    test_seam::fail_next("pty-reader");
    let err = session
        .spawn("/bin/sleep", &["30"])
        .expect_err("a reader start failure must fail spawn, not panic");
    assert!(
        err.to_string().contains("pty-reader"),
        "error names the failed worker: {err}"
    );
    assert_rolled_back(&session, "reader");
    assert!(matches!(session.wait(), Err(PtyError::NotStartedError)));
    assert!(matches!(session.kill(), Err(PtyError::NotStartedError)));
    assert_respawn_works(&mut session);
}

/// r2-embed-08: the last child's status outlives a respawn whose reader
/// thread cannot start.
#[cfg(unix)]
#[test]
fn reader_thread_failure_keeps_the_last_exit_status() {
    let mut session = new_test_session(80, 24, 100);
    session.spawn("/bin/sh", &["-c", "exit 3"]).expect("spawn");
    assert_eq!(session.wait().expect("wait"), 3);
    test_seam::fail_next("pty-reader");
    session
        .spawn("/bin/sleep", &["30"])
        .expect_err("a reader start failure must fail spawn");
    assert_rolled_back(&session, "reader respawn");
    assert_eq!(session.try_wait().expect("try_wait"), Some(3));
    assert_eq!(session.wait().expect("wait"), 3);
    session
        .kill()
        .expect("kill after an observed exit is a no-op");
    assert_respawn_works(&mut session);
}

#[cfg(unix)]
#[test]
fn writer_handle_failure_reaps_the_spawned_child() {
    let mut session = new_test_session(80, 24, 100);
    test_seam::fail_next("take-writer");
    session
        .spawn("/bin/sleep", &["30"])
        .expect_err("a writer handle failure must fail spawn");
    assert_rolled_back(&session, "take_writer");
    assert_respawn_works(&mut session);
}

/// The exit callback is how a consumer that reaps on a schedule reaps at
/// once: it fires when the PTY reader reaches EOF, the first and usual
/// sign that the child is gone. A consumer without one is unaffected (every
/// other test in this file runs without it).
#[cfg(unix)]
#[test]
fn the_exit_callback_fires_when_the_reader_sees_eof() {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut session = new_test_session(80, 24, 1000);
    session.set_exit_callback(Arc::new(move || {
        let _ = tx.send(());
    }));
    session.spawn("/bin/echo", &["bye"]).expect("spawn");

    rx.recv_timeout(std::time::Duration::from_secs(10))
        .expect("the reader's EOF ran the exit callback");
}

/// The ConPTY reader never sees EOF after an exit, so there the callback
/// fires when a liveness poll is what observes it (`try_wait`, `wait` and
/// `kill` share that path). The poll is the only thing this test asks of
/// the session, so the callback it sees came from it or from the reader.
#[test]
fn the_exit_callback_fires_when_the_exit_is_observed() {
    let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut session = new_test_session(80, 24, 1000);
    let counter = Arc::clone(&fired);
    session.set_exit_callback(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    #[cfg(unix)]
    session.spawn("/bin/echo", &["bye"]).expect("spawn");
    #[cfg(windows)]
    session
        .spawn("cmd.exe", &["/C", "echo bye"])
        .expect("spawn");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while session.poll_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the child never exited"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    assert!(
        fired.load(Ordering::SeqCst) >= 1,
        "observing the exit ran the exit callback"
    );
    session.kill().expect("kill after the exit is a no-op");
    assert!(
        fired.load(Ordering::SeqCst) >= 2,
        "a kill that also observes the exit runs the callback again"
    );
}

/// The reader's EOF flag alone does not call a child dead at once. The
/// child's exit status can lag its last closed descriptor by a moment, and
/// a reaper woken by the exit callback asks at once: recording the death
/// then loses the code for good. While the OS still has no status and the
/// grace has not passed, the pane is alive, and a reaper that keeps asking
/// finds the status within that grace. A child that closed its tty and
/// lives is dead to its pane once the grace has passed, as it was on the
/// next pass of a periodic reaper.
#[cfg(unix)]
#[test]
fn a_fresh_eof_flag_does_not_call_a_live_child_dead_until_the_grace_passes() {
    let mut session = new_test_session(80, 24, 1000);
    session.spawn("/bin/sleep", &["30"]).expect("spawn");
    // What the reader does at EOF, in its order, while the child is still
    // tearing down.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    session.exit_seen_at.store(now_ms, Ordering::SeqCst);
    session.running.store(false, Ordering::SeqCst);

    assert!(
        session.exit_status_pending(),
        "the end of the output is seen and the status is not there to read yet"
    );
    assert!(
        session.poll_running(),
        "not dead while the OS has no status to record"
    );

    std::thread::sleep(EXIT_STATUS_GRACE + std::time::Duration::from_millis(100));

    assert!(
        !session.exit_status_pending(),
        "the grace has passed: no longer a pending exit"
    );
    assert!(
        !session.poll_running(),
        "a child whose output ended this long ago is dead to its pane"
    );
    let _ = session.kill();
}

/// Card 01a25824: the PTY_SPAWN line must not print secret-shaped
/// `NAME=value` assignment values — the daemon log is world-readable and
/// worker spawn commands carry tokens as env assignments. Spawns through
/// the real PTY path and reads the emitted line from the debug facade
/// capture (the same `log` sink the daemon log drains): the value must be
/// gone, the name must survive redacted (greppable), and non-secret
/// argv and assignment values must print exactly as before.
#[cfg(unix)]
#[test]
fn pty_spawn_log_redacts_secret_env_values() {
    use crate::debug::test_support::{install_facade_capture, lock_facade};

    let _facade = lock_facade();
    let capture = install_facade_capture();
    capture.lock().clear();

    let mut session = new_test_session(80, 24, 100);
    let result = session.spawn(
        "env",
        &[
            "PAR_MUX_TEST_SECRET_TOKEN=super-secret-value-7f3a",
            "HOME=/tmp",
            "/bin/echo",
            "hi",
        ],
    );
    assert!(result.is_ok(), "spawn failed: {:?}", result.err());
    let _ = session.kill();

    // The daemon's own shape: `<shell> -c "<command>"` with the spawner's
    // shell-quoted `'env' 'NAME=value'` words inside the -c payload.
    let mut quoted = new_test_session(80, 24, 100);
    let result = quoted.spawn(
        "/bin/sh",
        &[
            "-c",
            "'env' 'PAR_MUX_TEST_RTDB_TOKEN=quoted-secret-9c1d' 'true'",
        ],
    );
    assert!(result.is_ok(), "quoted spawn failed: {:?}", result.err());
    let _ = quoted.kill();

    let buffer = capture.lock();
    let spawn_lines: Vec<String> = buffer
        .iter()
        .filter(|(msg, category)| category == "PTY_SPAWN" && msg.contains("Spawning process"))
        .map(|(msg, _)| msg.clone())
        .collect();
    let line = spawn_lines
        .iter()
        .find(|msg| msg.contains("PAR_MUX_TEST_SECRET_TOKEN"))
        .cloned()
        .expect("a PTY_SPAWN Spawning-process line reached the facade");
    let quoted_line = spawn_lines
        .iter()
        .find(|msg| msg.contains("PAR_MUX_TEST_RTDB_TOKEN"))
        .cloned()
        .expect("the quoted -c spawn logged a PTY_SPAWN line");
    assert!(
        quoted_line.contains("'PAR_MUX_TEST_RTDB_TOKEN=<redacted>'")
            && !quoted_line.contains("quoted-secret-9c1d"),
        "a shell-quoted assignment redacts with its quotes kept: {quoted_line}"
    );
    assert!(
        quoted_line.contains(r#"Spawning process: /bin/sh ["-c", "#),
        "shell and argv shape unchanged: {quoted_line}"
    );

    assert!(
        line.contains("PAR_MUX_TEST_SECRET_TOKEN=<redacted>"),
        "name must survive redacted: {line}"
    );
    assert!(
        !line.contains("super-secret-value-7f3a"),
        "secret value must not print: {line}"
    );
    assert!(
        line.contains(r#""/bin/echo""#) && line.contains(r#""hi""#),
        "non-secret argv unchanged: {line}"
    );
    assert!(
        line.contains("HOME=/tmp"),
        "non-secret assignment value survives: {line}"
    );
}

/// Unit coverage for the redaction helper behind the PTY_SPAWN line.
#[test]
fn redact_secret_assignments_unit_cases() {
    use super::lifecycle::redact_secret_assignments;
    use std::borrow::Cow;

    // Secret-shaped assignments redact; the name stays, the value goes.
    assert_eq!(
        redact_secret_assignments("env PD_RTDB_TOKEN=abc123 serve"),
        "env PD_RTDB_TOKEN=<redacted> serve"
    );
    // Case-insensitive name match, substring words (KEY inside MY_KEY).
    assert_eq!(redact_secret_assignments("MY_KEY=v"), "MY_KEY=<redacted>");
    assert_eq!(
        redact_secret_assignments("githubtoken=abcdef"),
        "githubtoken=<redacted>"
    );
    // First '=' splits: the whole value including further '=' goes.
    assert_eq!(redact_secret_assignments("TOKEN=a=b"), "TOKEN=<redacted>");
    // Dash/dot names count as env-shaped.
    assert_eq!(
        redact_secret_assignments("MY-KEY.SUFFIX=v"),
        "MY-KEY.SUFFIX=<redacted>"
    );
    // Non-secret assignments keep their values.
    assert_eq!(
        redact_secret_assignments("PATH=/usr/bin HOME=/tmp"),
        "PATH=/usr/bin HOME=/tmp"
    );
    // A string with nothing to redact is returned borrowed: the printed
    // line stays byte-identical.
    let unchanged = "sh -c 'echo --opt=x'";
    assert!(matches!(
        redact_secret_assignments(unchanged),
        Cow::Borrowed(_)
    ));
    // Non-name tokens with '=' keep their values.
    assert_eq!(
        redact_secret_assignments("--opt=x url=no-secret"),
        "--opt=x url=no-secret"
    );
    // Whitespace between tokens is preserved verbatim.
    assert_eq!(
        redact_secret_assignments("env  TOKEN=a   b"),
        "env  TOKEN=<redacted>   b"
    );
    // The shell-quoted spawner shape seen in the macdaddy daemon log:
    // every word single-quoted. The quotes stay; the value goes.
    assert_eq!(
        redact_secret_assignments("'env' 'PD_TASK_ID=t1' 'PD_RTDB_TOKEN_X=s3cr3t' 'claude'"),
        "'env' 'PD_TASK_ID=t1' 'PD_RTDB_TOKEN_X=<redacted>' 'claude'"
    );
    assert_eq!(
        redact_secret_assignments(r#""AUTH_KEY=v" next"#),
        r#""AUTH_KEY=<redacted>" next"#
    );
    // An assignment inside a quoted `bash -c` payload, first word included.
    assert_eq!(
        redact_secret_assignments("bash -c 'MY_TOKEN=x make dev'"),
        "bash -c 'MY_TOKEN=<redacted> make dev'"
    );
    // An assignment that is itself the value of an option (BINDINGS-15).
    for (input, expected) in [
        ("x --env=API_KEY=v y", "x --env=API_KEY=<redacted> y"),
        (
            "--build-arg=NPM_TOKEN=abc .",
            "--build-arg=NPM_TOKEN=<redacted> .",
        ),
        (
            r#"--env="API_KEY=v w" y"#,
            r#"--env="API_KEY=<redacted>" y"#,
        ),
        ("--env='API_KEY=v' y", "--env='API_KEY=<redacted>' y"),
        (
            "sh -c 'd run --env=API_KEY=v i'",
            "sh -c 'd run --env=API_KEY=<redacted> i'",
        ),
        ("--set=--env=API_KEY=v", "--set=--env=API_KEY=<redacted>"),
    ] {
        assert_eq!(redact_secret_assignments(input), expected);
    }
    assert_eq!(
        super::lifecycle::redact_args(&["run", "--env=API_KEY=a b", "--env=PATH=/bin"]),
        ["run", "--env=API_KEY=<redacted>", "--env=PATH=/bin"]
    );
    // The whole quoted value goes, spaces included (RC-135).
    for (input, expected) in [
        ("env MY_TOKEN='one two' x", "env MY_TOKEN=<redacted> x"),
        ("MY_TOKEN=\"a b\"c d", "MY_TOKEN=<redacted> d"),
        ("MY_TOKEN=a\\ b c", "MY_TOKEN=<redacted> c"),
        ("MY_TOKEN='never closed x", "MY_TOKEN=<redacted>"),
        ("true;MY_TOKEN=v sleep", "true;MY_TOKEN=<redacted> sleep"),
        ("(MY_TOKEN=v sleep 2)", "(MY_TOKEN=<redacted> sleep 2)"),
        ("a&&MY_TOKEN=v;b", "a&&MY_TOKEN=<redacted>;b"),
        ("$(MY_TOKEN=v)", "$(MY_TOKEN=<redacted>)"),
        ("MY_TOKEN+=v x", "MY_TOKEN+=<redacted> x"),
        ("cmd --token v x", "cmd --token <redacted> x"),
        ("cmd --api-key='a b' x", "cmd --api-key=<redacted> x"),
        ("cmd --token --verbose", "cmd --token --verbose"),
        ("'env' 'MY_TOKEN=a b' x", "'env' 'MY_TOKEN=<redacted>' x"),
        ("sh -c 'MY_TOKEN=a b'", "sh -c 'MY_TOKEN=<redacted> b'"),
    ] {
        assert_eq!(redact_secret_assignments(input), expected, "{input}");
    }
    assert_eq!(
        super::lifecycle::redact_args(&["MY_TOKEN=a b", "--password", "c d", "e"]),
        ["MY_TOKEN=<redacted>", "--password", "<redacted>", "e"]
    );
    // Empty and separator-only strings pass through.
    assert!(matches!(redact_secret_assignments(""), Cow::Borrowed(_)));
    assert!(matches!(redact_secret_assignments("  "), Cow::Borrowed(_)));
}

/// RC-015: the reader recorded each chunk that `process_deferred` had already
/// recorded.
#[cfg(unix)]
#[test]
fn pty_recording_holds_each_output_chunk_once() {
    let mut session = PtySession::new(80, 24, 100);
    session.terminal().write().start_recording(None);
    session.spawn("/bin/sh", &["-c", "echo ONE"]).unwrap();
    // Before wait(): reaping marks the session stopped, and wait_until then
    // gives up on output the reader has not applied yet.
    assert!(
        session
            .update_waiter()
            .wait_until(std::time::Duration::from_secs(5), |t| {
                // The line and its end can arrive in two reads.
                t.content().contains("ONE") && t.cursor().row == 1
            }),
        "no output"
    );
    session.wait().unwrap();
    let recording = session.terminal().write().stop_recording().unwrap();
    let output: Vec<u8> = recording
        .events
        .iter()
        .filter(|e| e.event_type == crate::terminal::RecordingEventType::Output)
        .flat_map(|e| e.data.clone())
        .collect();
    assert_eq!(String::from_utf8_lossy(&output), "ONE\r\n");
}

/// RC-098: portable-pty silently runs the child in `$HOME` instead.
#[cfg(unix)]
#[test]
fn spawn_rejects_a_cwd_that_is_not_a_directory() {
    for bad in ["/nonexistent-par-term-dir", "/etc/hosts"] {
        let mut session = PtySession::new(80, 24, 100);
        session.set_cwd(std::path::Path::new(bad));
        let err = session.spawn("/bin/sh", &["-c", "pwd"]).unwrap_err();
        assert!(err.to_string().contains(bad), "{err}");
        assert!(!session.is_running());
    }
}

/// RC-103: a forked child dropping its copy must not touch the parent's
/// process or write to the shared tty.
#[cfg(unix)]
#[test]
fn drop_in_a_forked_child_leaves_the_parents_process_running() {
    let mut session = PtySession::new(80, 24, 100);
    session.spawn("/bin/cat", &[]).unwrap();

    // SAFETY: the child only drops the session and calls `_exit`; the parent
    // bounds its lifetime below, so a hang after fork cannot outlive the test.
    let forked = unsafe { libc::fork() };
    assert!(forked >= 0, "fork failed");
    if forked == 0 {
        drop(session);
        // SAFETY: terminates the forked child without running test teardown.
        unsafe { libc::_exit(0) };
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut status = 0;
    // SAFETY: `forked` is this test's own child and `status` is a live local.
    while unsafe { libc::waitpid(forked, &mut status, libc::WNOHANG) } == 0 {
        if std::time::Instant::now() >= deadline {
            // SAFETY: as above; the child is still unreaped.
            unsafe { libc::kill(forked, libc::SIGKILL) };
            panic!("the forked child hung in drop");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(
        session.try_wait().unwrap(),
        None,
        "the parent lost its child"
    );
}

/// RC-162: a signal death must not read as `exit 1`.
#[cfg(unix)]
#[test]
fn a_child_killed_by_a_signal_reports_the_negated_signal() {
    for (script, expected) in [
        ("kill -9 $$", -libc::SIGKILL),
        ("kill -SEGV $$", -libc::SIGSEGV),
        ("exit 1", 1),
    ] {
        let mut session = PtySession::new(80, 24, 100);
        session.spawn("/bin/sh", &["-c", script]).unwrap();
        assert_eq!(session.wait().unwrap(), expected, "{script}");
    }
}

/// RC-076: a second consumer subscribes instead of replacing the first.
#[cfg(unix)]
#[test]
fn output_listeners_add_to_the_callback_instead_of_replacing_it() {
    let mut session = PtySession::new(80, 24, 100);
    let seen: [Arc<Mutex<Vec<u8>>>; 3] = Default::default();
    let sink = |buffer: &Arc<Mutex<Vec<u8>>>| -> OutputCallback {
        let buffer = Arc::clone(buffer);
        Arc::new(move |data: &[u8]| buffer.lock().extend_from_slice(data))
    };
    session.set_output_callback(sink(&seen[0]));
    let first = session.add_output_listener(sink(&seen[1]));
    session.add_output_listener(sink(&seen[2]));

    session.fire_output_callback(b"a");
    assert!(session.remove_output_listener(first));
    assert!(!session.remove_output_listener(first));
    session.spawn("/bin/sh", &["-c", "printf b"]).unwrap();
    session.wait().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while seen[2].lock().len() < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert_eq!(*seen[0].lock(), b"ab");
    assert_eq!(*seen[1].lock(), b"a");
    assert_eq!(*seen[2].lock(), b"ab");
}

/// RC-135: a substitution is part of the value it appears in.
#[test]
fn redaction_covers_substitution_spans_in_a_value() {
    use super::lifecycle::redact_secret_assignments;

    for (input, expected) in [
        ("KEY=$(echo secret); ls", "KEY=<redacted>; ls"),
        ("KEY=ab$(x)cd; ls", "KEY=<redacted>; ls"),
        ("KEY=`echo secret`; ls", "KEY=<redacted>; ls"),
        ("KEY=ab`x y`cd ls", "KEY=<redacted> ls"),
        ("KEY=$(a $(b c) d); ls", "KEY=<redacted>; ls"),
        ("KEY=$(echo ')' \")\" s); ls", "KEY=<redacted>; ls"),
        ("KEY=\"$(echo \")\" s)\"; ls", "KEY=<redacted>; ls"),
        ("KEY=\"`echo \"a b\"`\"; ls", "KEY=<redacted>; ls"),
        ("KEY=${X:-a b}cd; ls", "KEY=<redacted>; ls"),
        ("KEY=$((1 + (2))); ls", "KEY=<redacted>; ls"),
        ("KEY=(one two); ls", "KEY=<redacted>; ls"),
        ("KEY=<(echo secret); ls", "KEY=<redacted>; ls"),
        ("KEY=$(echo secret", "KEY=<redacted>"),
        ("KEY=`echo secret; ls", "KEY=<redacted>"),
        ("sh -c 'KEY=$(echo s) ls'", "sh -c 'KEY=<redacted> ls'"),
        ("x --token $(echo s); ls", "x --token <redacted>; ls"),
        ("x --token `echo s`; ls", "x --token <redacted>; ls"),
        ("(KEY=v)", "(KEY=<redacted>)"),
        ("echo `KEY=v`; ls", "echo `KEY=<redacted>`; ls"),
        ("KEY=ab;cd ls", "KEY=<redacted> ls"),
        ("'KEY=ab'cd ls", "'KEY=<redacted> ls"),
        ("KEY=a;B_TOKEN=$(x y) ls", "KEY=<redacted> ls"),
        ("x --token KEY=a<b ls", "x --token <redacted> ls"),
        ("a=$(KEY=v)", "a=$(KEY=<redacted>)"),
    ] {
        assert_eq!(redact_secret_assignments(input), expected, "{input}");
    }
    assert!(matches!(
        redact_secret_assignments("echo $(date) ${HOME} `id`; A=$(b)"),
        std::borrow::Cow::Borrowed(_)
    ));
}

/// RC-036: a panic while processing one chunk, or in a host callback, must
/// not end the reader thread.
#[cfg(unix)]
#[test]
fn a_panic_while_handling_output_leaves_the_reader_running() {
    let mut session = PtySession::new(80, 24, 100);
    session.panic_on_output = Some("BOOM");
    let exited = Arc::new(AtomicBool::new(false));
    let exit_flag = Arc::clone(&exited);
    session.set_exit_callback(Arc::new(move || {
        exit_flag.store(true, Ordering::SeqCst);
        panic!("injected exit callback panic");
    }));
    session.set_output_callback(Arc::new(|_| panic!("injected output callback panic")));
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    session.add_output_listener(Arc::new(|_| panic!("injected listener panic")));
    session.add_output_listener(Arc::new(move |data: &[u8]| {
        sink.lock().extend_from_slice(data)
    }));
    session
        .spawn(
            "/bin/sh",
            &["-c", "echo BOOM; sleep 0.5; echo AFTER; exit 3"],
        )
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !exited.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        exited.load(Ordering::SeqCst),
        "the reader never saw the exit"
    );
    assert!(!session.is_running());
    assert!(session.content().contains("AFTER"), "{}", session.content());
    assert!(String::from_utf8_lossy(&heard.lock()).contains("AFTER"));
    assert_eq!(session.wait().unwrap(), 3);
}

/// Input backpressure at the time of a teardown. The shell's background
/// child ignores the hangup and keeps the tty open without reading it.
/// Whether that leaves the drain thread blocked is up to the platform; the
/// queue's own test covers a tty that stays stuck.
#[cfg(unix)]
mod blocked_input {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{channel, Receiver};
    use std::time::{Duration, Instant};

    const HELD_TTY: &str = "stty raw -echo; trap '' HUP; sleep 40 & printf ready; wait";
    /// The bound of the queue in `pty_session/io.rs`.
    const INPUT_QUEUE_CHUNKS: usize = 16;

    /// A session whose input queue is full, and the thread blocked on it.
    fn blocked_session() -> (PtySession, u32, Receiver<usize>, usize) {
        blocked_session_of(HELD_TTY)
    }

    /// [`blocked_session`] over a shell script that prints `ready` and then
    /// reads nothing.
    fn blocked_session_of(script: &str) -> (PtySession, u32, Receiver<usize>, usize) {
        let mut session = new_test_session(80, 24, 100);
        session.spawn("/bin/sh", &["-c", script]).expect("spawn sh");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !session.content().contains("ready") {
            assert!(Instant::now() < deadline, "the child never became ready");
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = session.child_pid().expect("pid");
        let input = session.input_handle().expect("input handle");
        let sent = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&sent);
        let (failed, failure) = channel();
        std::thread::spawn(move || {
            for _ in 0..200 {
                if input.write(&[b'x'; 65536]).is_err() {
                    let _ = failed.send(counter.load(Ordering::SeqCst));
                    return;
                }
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
        // A starved thread also holds the count still, so it counts only once
        // the queue is full and the writer holds one chunk more.
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut seen = sent.load(Ordering::SeqCst);
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let now = sent.load(Ordering::SeqCst);
            if now == seen && now > INPUT_QUEUE_CHUNKS {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the input queue did not fill and block: {now} writes accepted"
            );
            seen = now;
        }
        assert!(seen < 200, "the write never blocked");
        (session, pid, failure, seen)
    }

    /// The child is a session leader, so its pid names the whole group.
    fn kill_group(pid: u32) {
        let _ = std::process::Command::new("/bin/kill")
            .args(["-9", "--", &format!("-{pid}")])
            .status();
    }

    fn assert_writer_fails(pid: u32, failure: &Receiver<usize>, blocked_at: usize) {
        let result = failure.recv_timeout(Duration::from_secs(5));
        kill_group(pid);
        assert_eq!(
            result.expect("the blocked write never returned"),
            blocked_at,
            "the blocked write itself reported success"
        );
    }

    /// Run `teardown` on its own thread so that a hang fails the test.
    fn assert_returns(pid: u32, teardown: impl FnOnce() + Send + 'static) {
        let (done, finished) = channel();
        std::thread::spawn(move || {
            teardown();
            let _ = done.send(());
        });
        let result = finished.recv_timeout(Duration::from_secs(8));
        if result.is_err() {
            kill_group(pid);
        }
        result.expect("teardown hung behind the blocked write");
    }

    #[test]
    fn kill_releases_a_blocked_write() {
        let (mut session, pid, failure, blocked_at) = blocked_session();
        session.kill().expect("kill");
        assert_writer_fails(pid, &failure, blocked_at);
        assert!(matches!(
            session.write(b"after"),
            Err(PtyError::NotStartedError)
        ));
        assert_returns(pid, move || drop(session));
    }

    #[test]
    fn an_exit_nobody_asked_for_releases_a_blocked_write() {
        let (session, pid, failure, _) =
            blocked_session_of("stty raw -echo; printf ready; exec sleep 10");
        let result = failure.recv_timeout(Duration::from_secs(15));
        kill_group(pid);
        result.expect("the blocked write never returned");
        assert!(!session.is_running());
        assert_returns(pid, move || drop(session));
    }

    #[test]
    fn drop_releases_a_blocked_write() {
        let (session, pid, failure, blocked_at) = blocked_session();
        assert_returns(pid, move || drop(session));
        assert_writer_fails(pid, &failure, blocked_at);
    }

    #[test]
    fn respawn_releases_a_blocked_write() {
        let (mut session, pid, failure, blocked_at) = blocked_session();
        assert_returns(pid, move || {
            session.kill().expect("kill");
            session
                .spawn("/bin/sh", &["-c", "exit 0"])
                .expect("respawn");
        });
        assert_writer_fails(pid, &failure, blocked_at);
    }
}

/// The applied-output hook sees each chunk with the terminal still
/// write-locked, then the end of output with no lock held.
#[cfg(unix)]
#[test]
fn applied_output_hook_runs_under_the_terminal_lock_then_marks_the_end() {
    let mut session = PtySession::new(80, 24, 100);
    let terminal = session.terminal();
    let (tx, rx) = std::sync::mpsc::channel();
    session.set_applied_output_callback(std::sync::Arc::new(move |data, size| {
        let locked = terminal.try_read().is_none();
        let _ = tx.send((data.map(<[u8]>::to_vec), locked, size));
    }));
    session
        .spawn("/bin/sh", &["-c", "printf hello"])
        .expect("spawn");
    let mut seen = Vec::new();
    loop {
        let (data, locked, size) = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("end of output");
        assert_eq!(size, (80, 24));
        match data {
            Some(data) => {
                assert!(locked, "applied output reported without the lock");
                seen.extend(data);
            }
            None => {
                assert!(!locked, "the end was reported under the lock");
                break;
            }
        }
    }
    assert_eq!(seen, b"hello");
}

/// BINDINGS-03: a child that never reads its replies does not stop the
/// reader, so its later output still reaches the screen.
#[cfg(unix)]
#[test]
fn a_flood_of_queries_a_child_never_reads_does_not_stop_output() {
    let mut session = new_test_session(80, 24, 100);
    session
        .spawn(
            "/bin/sh",
            &[
                "-c",
                "stty raw -echo; awk 'BEGIN{for(i=0;i<20000;i++)printf \"\\033[c\"}'; printf DONE; sleep 20",
            ],
        )
        .expect("spawn");
    let content = wait_for_text(&session, "DONE");
    let dropping = std::time::Instant::now();
    drop(session);
    let dropped_in = dropping.elapsed();
    assert!(content.contains("DONE"), "the reader stopped: {content:?}");
    assert!(
        dropped_in < std::time::Duration::from_millis(1500),
        "drop took {dropped_in:?}"
    );
}

/// Host input its child never read does not hold up the drop either, and the
/// writer thread ends with the session.
#[cfg(unix)]
#[test]
fn unread_host_input_does_not_delay_the_drop() {
    let mut session = new_test_session(80, 24, 100);
    session
        .spawn(
            "/bin/sh",
            &["-c", "stty raw -echo; printf ready; exec sleep 20"],
        )
        .expect("spawn");
    assert!(wait_for_text(&session, "ready").contains("ready"));
    session.write(&vec![b'y'; 400_000]).expect("write");
    let queue = Arc::downgrade(session.input_queue.as_ref().expect("queue"));
    let dropping = std::time::Instant::now();
    drop(session);
    let dropped_in = dropping.elapsed();
    assert!(
        dropped_in < std::time::Duration::from_millis(1500),
        "drop took {dropped_in:?}"
    );
    assert!(
        queue.upgrade().is_none(),
        "the input queue outlived the drop"
    );
}

/// BINDINGS-03: a reply waiting behind blocked host input does not stop the
/// reader, so a child that reads afterwards still finishes.
#[cfg(unix)]
#[test]
fn a_query_behind_blocked_host_input_does_not_stop_output() {
    let mut session = new_test_session(80, 24, 100);
    session
        .spawn(
            "/bin/sh",
            &[
                "-c",
                "stty raw -echo; printf ready; sleep 1; printf '\\033[c'; \
                 dd if=/dev/zero bs=1000 count=100 2>/dev/null | tr '\\0' x; \
                 head -c 200000 >/dev/null; printf ALLREAD; sleep 20",
            ],
        )
        .expect("spawn");
    assert!(wait_for_text(&session, "ready").contains("ready"));
    session.write(&vec![b'y'; 200_000]).expect("write");
    let content = wait_for_text_within(&session, "ALLREAD", std::time::Duration::from_secs(20));
    assert!(content.contains("ALLREAD"), "the child never finished");
}

/// BINDINGS-01: dropping a session reaps a child that exited by itself.
#[cfg(unix)]
#[test]
fn drop_reaps_a_child_that_exited_by_itself() {
    let mut session = new_test_session(80, 24, 100);
    session.spawn("/usr/bin/true", &[]).expect("spawn");
    let pid = session.child_pid().expect("pid") as libc::pid_t;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while session.is_running() {
        assert!(std::time::Instant::now() < deadline, "no end of output");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drop(session);
    let mut status = 0;
    // SAFETY: `status` outlives the call.
    let waited = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    let error = std::io::Error::last_os_error().raw_os_error();
    assert_eq!(
        (waited, error),
        (-1, Some(libc::ECHILD)),
        "the child was left for this process to reap"
    );
}

/// R3-035: each repeated search finds what a search of the whole export would.
#[test]
fn a_repeated_history_search_agrees_with_the_export() {
    let mut term = crate::terminal::Terminal::with_scrollback(10, 3, 20);
    let needles = [
        "abcdefghijklmnopqrstuvwxyz",
        "one\ntwo",
        "tail\n\nhead",
        "wide \u{65e5}\u{672c}",
    ];
    let mut searches: Vec<HistorySearch> = needles
        .iter()
        .map(|needle| HistorySearch::new(needle.to_string()))
        .collect();
    let mut hits = [false; 4];
    let chunks = [
        "one\r\n",
        "two\r\nabcdefghij",
        "klmnopqrst",
        "uvwxyz\r\ntail\r\n",
        "\r\nhead\r\n",
        "wide \u{65e5}\u{672c}\r\n",
        "x\r\nx\r\nx\r\nx\r\n",
    ];
    for chunk in chunks {
        term.process(chunk.as_bytes());
        for (i, search) in searches.iter_mut().enumerate() {
            // A wait ends at its first match.
            if hits[i] {
                continue;
            }
            let expected = term.export_text().contains(needles[i]);
            assert_eq!(
                search.found_in(&term),
                expected,
                "{:?} {chunk:?}",
                needles[i]
            );
            hits[i] |= expected;
        }
    }
    assert_eq!(hits, [true; 4]);
}

/// R3-070: an assignment that follows a comma is examined like any other.
#[test]
fn redaction_covers_assignments_after_a_comma() {
    use super::lifecycle::{redact_args, redact_secret_assignments};
    for (input, expected) in [
        (
            "username=u,password=FAKE //h/s",
            "username=u,password=<redacted> //h/s",
        ),
        (
            "-o username=u,password=FA,KE //h/s",
            "-o username=u,password=<redacted> //h/s",
        ),
        (
            "mount -o ro,password=FAKE //h/s",
            "mount -o ro,password=<redacted> //h/s",
        ),
        (
            "--opt=user=u,password=FAKE",
            "--opt=user=u,password=<redacted>",
        ),
        (
            "--set a=1,db.password=FAKE",
            "--set a=1,db.password=<redacted>",
        ),
        (
            "-o 'username=u,password=FA KE' h",
            "-o 'username=u,password=<redacted>' h",
        ),
        (
            "-o user=\"u\",password=FAKE h",
            "-o user=\"u\",password=<redacted> h",
        ),
        ("o=\"a,password=FA KE\" h", "o=\"a,password=<redacted>\" h"),
        (
            "-o user=\"u,\",password=\"FA KE\" h",
            "-o user=\"u,\",password=<redacted> h",
        ),
        ("--password ,FAKE", "--password <redacted>"),
    ] {
        assert_eq!(redact_secret_assignments(input), expected, "{input}");
    }
    for unchanged in [
        "a=1,b=2",
        "-o ro,uid=1000 //h/s",
        "--mount type=bind,src=/a,dst=/b",
    ] {
        assert!(
            matches!(
                redact_secret_assignments(unchanged),
                std::borrow::Cow::Borrowed(_)
            ),
            "{unchanged}"
        );
    }
    assert_eq!(
        redact_args(&["-o", "username=u,password=two words", "a=1,b=2"]),
        ["-o", "username=u,password=<redacted>", "a=1,b=2"]
    );
    assert_eq!(
        redact_args(&["domain=my corp,password=two words"]),
        ["domain=my corp,password=<redacted>"]
    );
}

/// R3-037: a sequence a dead child left open does not take the next child's
/// output.
#[cfg(unix)]
#[test]
fn a_respawn_ends_the_sequence_the_old_child_left_open() {
    use std::time::Duration;
    for tail in [
        "\\033]0;half",
        "\\033Pq#0",
        "\\033_Gf=24;",
        "\\033[?2026h\\033]0;x",
        "\\033[?2026hHELD\\033_Gf=24;",
        "\\033[3",
        "\\342",
    ] {
        let mut session = PtySession::new(40, 8, 100);
        let script = format!("printf 'GO{tail}'; exec sleep 30");
        session.spawn("/bin/sh", &["-c", &script]).expect("spawn");
        assert!(
            session.wait_until(Duration::from_secs(10), |t| t.content().contains("GO")),
            "{tail}: no output"
        );
        session.kill().expect("kill");
        session
            .spawn("/bin/sh", &["-c", "printf '\\rNEW'; exec sleep 30"])
            .expect("respawn");
        assert!(
            session.wait_until(Duration::from_secs(10), |t| t.content().contains("NEW")),
            "{tail}: {:?}",
            session.content()
        );
        session.kill().expect("kill");
    }
}

/// A copy fed the applied output is told what the respawn ended, and shows
/// what the terminal shows.
#[cfg(unix)]
#[test]
fn a_respawn_ends_the_open_input_of_applied_output_copies_too() {
    use std::time::Duration;
    for tail in [
        "\\303",
        "\\033[3",
        "\\033]0;ti",
        "\\033_Gf=24;",
        "\\033[?2026h",
        "\\033[?2026hHELD\\033_Gf=24;",
    ] {
        let mut session = PtySession::new(40, 8, 100);
        let copy = std::sync::Arc::new(parking_lot::Mutex::new(crate::terminal::Terminal::new(
            40, 8,
        )));
        let fed = std::sync::Arc::clone(&copy);
        let pending = parking_lot::Mutex::new(Vec::new());
        let ended = std::sync::Arc::new(AtomicBool::new(false));
        let end = std::sync::Arc::clone(&ended);
        session.set_applied_output_callback(std::sync::Arc::new(move |data, _| {
            // As a text viewer is fed: whole characters, the rest dropped at
            // the end of output.
            let mut pending = pending.lock();
            let Some(data) = data else {
                pending.clear();
                end.store(true, Ordering::SeqCst);
                return;
            };
            pending.extend_from_slice(data);
            let whole = match std::str::from_utf8(&pending) {
                Err(err) if err.error_len().is_none() => err.valid_up_to(),
                _ => pending.len(),
            };
            fed.lock().process(&pending[..whole]);
            pending.drain(..whole);
        }));
        let script = format!("printf 'ab{tail}'");
        session.spawn("/bin/sh", &["-c", &script]).expect("spawn");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        wait_for(tail, deadline, || ended.load(Ordering::SeqCst));
        session
            .spawn("/bin/sh", &["-c", "printf XY; exec sleep 30"])
            .expect("respawn");
        assert!(
            session.wait_until(Duration::from_secs(10), |t| t.content().contains("XY")),
            "{tail}: {:?}",
            session.content()
        );
        let want = session.terminal().read().content();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        wait_for(tail, deadline, || copy.lock().content() == want);
        session.kill().expect("kill");
    }
}

/// The end reaches the output callback and listeners too, without waiting for
/// the new program to print.
#[cfg(unix)]
#[test]
fn a_respawn_tells_output_consumers_before_the_new_program_prints() {
    use std::sync::{Arc, Mutex as StdMutex};
    use std::time::Duration;
    let mut session = PtySession::new(40, 8, 100);
    let ended = Arc::new(AtomicBool::new(false));
    let end = Arc::clone(&ended);
    session.set_applied_output_callback(Arc::new(move |data, _| {
        if data.is_none() {
            end.store(true, Ordering::SeqCst);
        }
    }));
    session
        .spawn("/bin/sh", &["-c", "printf 'ab\\033]0;ti'"])
        .expect("spawn");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    wait_for("the end of output", deadline, || {
        ended.load(Ordering::SeqCst)
    });
    let called = Arc::new(StdMutex::new(Vec::new()));
    let heard = Arc::new(StdMutex::new(Vec::new()));
    let sink = Arc::clone(&called);
    session.set_output_callback(Arc::new(move |data| {
        sink.lock().unwrap().extend_from_slice(data);
    }));
    let sink = Arc::clone(&heard);
    session.add_output_listener(Arc::new(move |data| {
        sink.lock().unwrap().extend_from_slice(data);
    }));
    session
        .spawn("/bin/sh", &["-c", "exec sleep 30"])
        .expect("respawn");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    wait_for("the end of the old input", deadline, || {
        *called.lock().unwrap() == b"\x18\x1b\\" && *heard.lock().unwrap() == b"\x18\x1b\\"
    });
    session.kill().expect("kill");
}

/// R3-110: a child somebody else reaped is gone: `kill`, `try_wait` and
/// `wait` succeed, and nothing is signalled.
#[cfg(unix)]
#[test]
fn a_child_reaped_elsewhere_counts_as_exited() {
    fn reaped_elsewhere() -> PtySession {
        let mut session = PtySession::new(40, 8, 100);
        session
            .spawn("/bin/sh", &["-c", "exec sleep 30"])
            .expect("spawn");
        let pid = session.child_pid().expect("pid") as libc::pid_t;
        let mut status = 0;
        // SAFETY: the session's own child, not yet reaped.
        unsafe {
            assert_eq!(libc::kill(pid, libc::SIGKILL), 0);
            assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
        }
        session
    }

    let mut session = reaped_elsewhere();
    session.kill().expect("kill");
    assert!(!session.is_running());
    assert_eq!(session.wait().expect("wait"), 0);
    assert_eq!(session.child_pid(), None);

    assert_eq!(reaped_elsewhere().try_wait().expect("try_wait"), Some(0));
    assert_eq!(reaped_elsewhere().wait().expect("wait"), 0);

    let mut session = reaped_elsewhere();
    session.resize(50, 10).expect("resize");
    assert_eq!(session.signals_sent.load(Ordering::SeqCst), 0);
    // Nothing on the session observed this exit, so `spawn()` accepts a new
    // child only once the reader has seen the end of the output.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while session.is_running() {
        assert!(
            std::time::Instant::now() < deadline,
            "the reader did not see the end of the output"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    session
        .spawn("/bin/sh", &["-c", "exec sleep 30"])
        .expect("respawn");
    assert_eq!(session.signals_sent.load(Ordering::SeqCst), 0);
    session.kill().expect("kill");
}

/// R3-036: what `exec` would refuse is an error from `spawn()`, not a child
/// that aborts; what `exec` would run is not refused.
#[cfg(unix)]
#[test]
fn spawn_reports_an_exec_that_cannot_succeed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let file = |name: &str, text: &str, mode: u32| -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, text).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path.to_str().expect("utf-8").to_string()
    };
    let plain = file("plain", "", 0o644);
    let missing = file("missing", "#!/nonexistent/interpreter\necho hi\n", 0o755);
    let crlf = file("crlf", "#!/bin/sh\r\necho hi\r\n", 0o755);
    let not_executable = file("noexec", &format!("#! {plain} -x\n"), 0o755);
    let directory = file("directory", "#!/\n", 0o755);
    let huge = "x".repeat(8 * 1024 * 1024);
    let refused: [(&str, &[&str], &str); 5] = [
        (&missing, &[], "/nonexistent/interpreter"),
        (&crlf, &[], "/bin/sh\\r"),
        (&not_executable, &[], "Permission denied"),
        (&directory, &[], "Permission denied"),
        ("/bin/echo", &[&huge], "Argument list too long"),
    ];
    for (command, args, cause) in refused {
        let mut session = PtySession::new(80, 24, 100);
        let error = session.spawn(command, args).expect_err(cause).to_string();
        assert!(error.contains(cause), "{command}: {error}");
        assert!(!session.is_running());
    }

    let large = "x".repeat(64 * 1024);
    for (name, text) in [
        ("env", "#!/usr/bin/env no-such-program\n"),
        ("options", "#!/bin/sh -e\r\n"),
        ("bare", "echo hi\n"),
        ("unterminated", "#!/bin/sh"),
    ] {
        let script = file(name, text, 0o755);
        let mut session = PtySession::new(80, 24, 100);
        session.spawn(&script, &[&large]).expect(name);
    }
}

/// R3-036: Linux follows a `#!` chain and returns a missing interpreter deeper
/// down to the caller. macOS does not follow it: `ENOEXEC`, then `/bin/sh`.
#[cfg(unix)]
#[test]
fn spawn_follows_the_interpreter_chain_as_exec_does() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let file = |name: &str, text: String| -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, text).expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path.to_str().expect("utf-8").to_string()
    };
    let inner = file("inner", "#!/nonexistent/interpreter\n".to_string());
    let outer = file("outer", format!("#!{inner}\nexit 0\n"));
    let mut session = PtySession::new(80, 24, 100);
    let spawned = session.spawn(&outer, &[]);
    if cfg!(target_os = "linux") {
        let error = spawned.expect_err("refused").to_string();
        assert!(error.contains("/nonexistent/interpreter"), "{error}");
        assert!(!session.is_running());
    } else {
        spawned.expect("run by /bin/sh");
        assert_eq!(session.wait().expect("wait"), 0);
    }

    // A chain past the kernel's depth is left to exec.
    let mut last = "/bin/sh".to_string();
    for level in 0..8 {
        last = file(&format!("level{level}"), format!("#!{last}\n"));
    }
    let mut session = PtySession::new(80, 24, 100);
    assert!(super::preflight::exec_error(&portable_pty::CommandBuilder::new(&last)).is_none());
    drop(session.spawn(&last, &[]));
}

/// R3-110: a forked copy of the host cannot wait for the parent's child. That
/// is not an exit.
#[cfg(unix)]
#[test]
fn a_forked_process_does_not_report_a_live_child_as_exited() {
    let mut session = PtySession::new(80, 24, 100);
    session
        .spawn("/bin/sh", &["-c", "exec sleep 30"])
        .expect("spawn");

    // SAFETY: the child only polls the session and calls `_exit`; the parent
    // bounds its lifetime below.
    let forked = unsafe { libc::fork() };
    assert!(forked >= 0, "fork failed");
    if forked == 0 {
        let claimed = session.try_wait().is_ok();
        // SAFETY: terminates the forked child without running test teardown.
        unsafe { libc::_exit(i32::from(claimed)) };
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut status = 0;
    // SAFETY: `forked` is this test's own child and `status` is a live local.
    while unsafe { libc::waitpid(forked, &mut status, libc::WNOHANG) } == 0 {
        if std::time::Instant::now() >= deadline {
            // SAFETY: as above; the child is still unreaped.
            unsafe { libc::kill(forked, libc::SIGKILL) };
            panic!("the forked child hung");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(libc::WEXITSTATUS(status), 0, "the fork reported an exit");
    assert_eq!(session.try_wait().expect("try_wait"), None);
}

/// A default screenshot copies no history while it holds the terminal lock.
#[cfg(feature = "screenshot")]
#[test]
fn a_screenshot_copies_history_only_when_it_draws_it() {
    use crate::screenshot::{ScreenshotConfig, CAPTURED_HISTORY};

    let session = PtySession::new(20, 4, 100);
    session
        .terminal()
        .write()
        .process("line\r\n".repeat(50).as_bytes());
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shot.png");
    let render = |include_scrollback: bool| {
        let config = ScreenshotConfig {
            include_scrollback,
            ..ScreenshotConfig::default()
        };
        CAPTURED_HISTORY.set(usize::MAX);
        let bytes = session.screenshot(config.clone(), 0).expect("screenshot");
        let copied = CAPTURED_HISTORY.replace(usize::MAX);
        session
            .screenshot_to_file(&path, config, 0)
            .expect("screenshot_to_file");
        assert_eq!(CAPTURED_HISTORY.get(), copied);
        // The height of a PNG is bytes 20..24.
        (
            copied,
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
        )
    };

    let (copied, screen_height) = render(false);
    assert_eq!(copied, 0);
    let (copied, full_height) = render(true);
    assert_eq!(copied, session.terminal().read().grid().scrollback_len());
    assert!(full_height > screen_height * 5);
}

/// The retry over the macOS `openpty` race.
mod openpty_retry {
    use crate::pty_session::lifecycle::openpty_retrying;

    /// What portable-pty reports for `errno`.
    fn failure(errno: i32) -> String {
        let error = std::io::Error::from_raw_os_error(errno);
        format!("failed to openpty: {error:?}")
    }

    /// Open with `errors` ahead of a success; the result and the calls made.
    fn open(errors: &[i32]) -> (Result<(), String>, usize) {
        let mut calls = 0;
        let result = openpty_retrying(|| {
            calls += 1;
            match errors.get(calls - 1) {
                Some(errno) => Err(failure(*errno)),
                None => Ok(()),
            }
        });
        (result, calls)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_race_is_retried_until_it_passes() {
        assert_eq!(open(&[-6, -6]), (Ok(()), 3));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_race_error_is_returned_after_the_last_try() {
        assert_eq!(open(&[-6; 20]), (Err(failure(-6)), 10));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn nothing_is_retried_off_macos() {
        assert_eq!(open(&[-6]), (Err(failure(-6)), 1));
    }

    #[test]
    fn another_error_is_returned_at_once() {
        for errno in [6, -60, 24] {
            assert_eq!(open(&[errno, errno]), (Err(failure(errno)), 1));
        }
    }
}

/// A script at `dir/name` that prints `marker`.
#[cfg(unix)]
fn write_script(dir: &std::path::Path, name: &str, text: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, text).expect("write");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// A relative command with a slash is a pathname, as for `execvp`: it is
/// found from the child's directory and never searched in `PATH`.
#[cfg(unix)]
#[test]
fn a_command_with_a_slash_is_a_path_not_a_path_lookup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = "#!/bin/sh\necho RAN-$1\n";
    write_script(dir.path(), "sub/tool", script);
    write_script(dir.path(), ".hidden/tool", script);
    write_script(dir.path(), "plain", script);
    let cwd = dir.path().to_str().expect("utf-8");
    let env = HashMap::from([("PATH".to_string(), format!("{cwd}:/usr"))]);
    for command in ["sub/tool", ".hidden/tool", "plain"] {
        let mut session = new_test_session(80, 24, 100);
        session
            .spawn_with_env(command, &["ok"], Some(&env), Some(cwd))
            .unwrap_or_else(|e| panic!("{command}: {e}"));
        assert!(wait_for_text(&session, "RAN-ok").contains("RAN-ok"));
    }
    // Without a cwd the child starts in its HOME.
    let home = HashMap::from([("HOME".to_string(), cwd.to_string())]);
    let mut session = new_test_session(80, 24, 100);
    session
        .spawn_with_env("sub/tool", &["home"], Some(&home), None)
        .expect("from HOME");
    assert!(wait_for_text(&session, "RAN-home").contains("RAN-home"));
    // A relative cwd is relative to this process's directory, once.
    let here = std::env::current_dir().expect("cwd");
    let under = tempfile::tempdir_in(&here).expect("tempdir");
    write_script(under.path(), "sub/tool", script);
    let relative = under.path().strip_prefix(&here).unwrap_or(under.path());
    for command in ["sub/tool", "./sub/tool"] {
        let mut session = new_test_session(80, 24, 100);
        session
            .spawn_with_env(command, &["rel"], None, relative.to_str())
            .unwrap_or_else(|e| panic!("{command} in {relative:?}: {e}"));
        assert!(wait_for_text(&session, "RAN-rel").contains("RAN-rel"));
    }
    // /usr/bin/env exists and ./bin/env does not.
    let mut session = new_test_session(80, 24, 100);
    let error = session
        .spawn_with_env("bin/env", &[], Some(&env), Some(cwd))
        .expect_err("another program ran");
    assert!(error.to_string().contains("bin/env"), "{error}");
}

/// A relative interpreter is looked up in the directory the child starts in.
/// What `exec` can run must not be refused.
#[cfg(unix)]
#[test]
fn spawn_accepts_an_interpreter_that_exec_can_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_str().expect("utf-8");
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("mysh")).expect("symlink");
    let relative = write_script(dir.path(), "relative", "#!mysh\necho RAN-$0\n");
    let script = relative.to_str().expect("utf-8");
    let mut session = new_test_session(200, 24, 100);
    session
        .spawn_with_env(script, &[], None, Some(cwd))
        .expect("interpreter in cwd");
    assert!(wait_for_text(&session, "RAN-").contains("RAN-"));
    let home = HashMap::from([("HOME".to_string(), cwd.to_string())]);
    let mut session = new_test_session(200, 24, 100);
    session
        .spawn_with_env(script, &[], Some(&home), None)
        .expect("interpreter in HOME");
    assert!(wait_for_text(&session, "RAN-").contains("RAN-"));
    if cfg!(target_os = "linux") {
        std::os::unix::fs::symlink("/bin/sh", dir.path().join("sh#x")).expect("symlink");
        let hash = write_script(
            dir.path(),
            "hash",
            &format!("#!{cwd}/sh#x\necho RAN-hash\n"),
        );
        let mut session = new_test_session(200, 24, 100);
        session
            .spawn(hash.to_str().expect("utf-8"), &[])
            .expect("a name with #");
        assert!(wait_for_text(&session, "RAN-hash").contains("RAN-hash"));
    }
}

#[cfg(unix)]
#[test]
fn spawn_refuses_a_missing_relative_interpreter_and_a_special_file() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let cwd = dir.path().to_str().expect("utf-8");
    let fifo = dir.path().join("fifo");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("no NUL");
    // SAFETY: `name` is a NUL-terminated string.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o755) }, 0);
    let fifo = fifo.to_str().expect("utf-8").to_string();
    let script = |name: &str, text: String| {
        let path = write_script(dir.path(), name, &text);
        path.to_str().expect("utf-8").to_string()
    };
    let mut refused = vec![
        (script("bare", "#!python3\n".into()), "python3"),
        (script("nested", "#!bin/nope\n".into()), "bin/nope"),
        (fifo.clone(), "Permission denied"),
        (
            script("on_fifo", format!("#!{fifo}\n")),
            "Permission denied",
        ),
    ];
    if cfg!(target_os = "linux") {
        refused.push((script("hash", "#!/bin/sh#x\n".into()), "/bin/sh#x"));
    }
    for (command, cause) in refused {
        let mut session = new_test_session(80, 24, 100);
        let error = session
            .spawn_with_env(&command, &[], None, Some(cwd))
            .expect_err(&command)
            .to_string();
        assert!(error.contains(cause), "{command}: {error}");
    }
}

/// The line that holds the cursor keeps its cells up to the cursor, so a
/// prompt that ends in a space is found on the screen and with the history.
#[test]
fn a_search_finds_a_prompt_that_ends_in_a_space() {
    let found = |cols: usize, output: &str, needle: &str| {
        let mut term = crate::terminal::Terminal::with_scrollback(cols, 5, 20);
        term.process(output.as_bytes());
        let screen = HistorySearch::new(needle.to_string()).on_screen(&term);
        let history = HistorySearch::new(needle.to_string()).found_in(&term);
        assert_eq!(screen, history, "{output:?} {needle:?}");
        screen
    };
    assert!(found(40, "login: ", "login: "));
    assert!(found(40, "one\r\n$ ", "$ "));
    assert!(found(40, "\x1b[?1049hlogin: ", "login: "));
    assert!(found(40, "\u{65e5}: ", "\u{65e5}: "));
    // The cursor sits right after the x, so no space is there to find.
    assert!(!found(40, "x", "x "));
    assert!(!found(40, "x \x1b[1D", "x "));
    // A wrap is pending: the row is full and its last cell counts.
    assert!(found(4, "ab: ", "ab: "));
    // A wrapped prompt, and one whose space starts the next row.
    assert!(found(6, "password: ", "password: "));
    assert!(found(4, "abc: ", "abc: "));
    // Text right of the cursor stays.
    assert!(found(40, "a  b\r\x1b[2C", "a  b"));
    // Other lines are still trimmed.
    assert!(!found(40, "up: \r\ndown", "up: \n"));
}

/// A spawn that fails leaves the status of the last child readable.
#[cfg(unix)]
#[test]
fn a_failed_respawn_keeps_the_last_exit_status() {
    let script_dir = tempfile::tempdir().expect("tempdir");
    let bad = write_script(script_dir.path(), "bad", "#!/nonexistent/interpreter\n");
    for command in ["/nope", bad.to_str().expect("utf-8")] {
        let mut session = spawn_and_reap_exit_3();
        session.spawn(command, &[]).expect_err(command);
        assert_eq!(session.try_wait().expect("try_wait"), Some(3), "{command}");
        assert_eq!(session.wait().expect("wait"), 3);
        session.kill().expect("kill");
        assert_eq!(session.child_pid(), None);
        assert!(session.write(b"x").is_err());
    }
    let mut session = new_test_session(80, 24, 100);
    session.spawn("/nope", &[]).expect_err("no program");
    assert!(matches!(session.wait(), Err(PtyError::NotStartedError)));
    assert!(matches!(session.kill(), Err(PtyError::NotStartedError)));
}

/// Without a cwd the child starts in its `HOME`. One that is not a directory
/// cannot be entered, and the error names it.
#[cfg(unix)]
#[test]
fn a_home_that_is_not_a_directory_is_named_in_the_error() {
    let env = HashMap::from([("HOME".to_string(), "/nonexistent/home".to_string())]);
    let mut session = new_test_session(80, 24, 100);
    let error = session
        .spawn_with_env("/bin/sh", &["-c", "exit 0"], Some(&env), None)
        .expect_err("no such directory")
        .to_string();
    assert!(error.contains("/nonexistent/home"), "{error}");
    session
        .spawn_with_env("/bin/sh", &["-c", "exit 0"], Some(&env), Some("/"))
        .expect("an explicit cwd does not need HOME");
}

/// Searching the screen never cuts into the history text in front of it,
/// here a wrapped history line that ends in spaces above a blank row.
#[test]
fn a_history_search_leaves_the_history_text_whole() {
    let mut term = crate::terminal::Terminal::with_scrollback(10, 3, 20);
    let text = format!("abc{}\r\nx\u{65e5}\u{672c}\r\nz", " ".repeat(12));
    term.process(text.as_bytes());
    assert!(!HistorySearch::new("absent".into()).found_in(&term));
}
