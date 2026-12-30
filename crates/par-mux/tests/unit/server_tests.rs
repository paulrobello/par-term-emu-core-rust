//! Unit tests for `crate::mux::server`.
//!
//! Physically outside the src tree (ARC-008: 3.7k lines of test code were
//! inflating the src tree) but still a `#[cfg(test)]` unit module of the
//! library, included via `#[path]` include from `src/mux/server/mod.rs` — not
//! a cargo integration target, because `tests/unit/` is not auto-discovered.
//! Run with `cargo test -p par-mux --lib mux::server::tests`.
use super::*;
use crate::mux::ids::WorkspaceId;

/// A fresh `TempDir` for a test's socket or state file: the directory
/// name carries OS-provided randomness, so no other test run can name the
/// same path (a `process::id()`-derived name repeats once the OS recycles
/// the pid, and an orphaned listener on it answers as a live server), and
/// its `Drop` removes everything inside even when the test panics.
fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("par-mux-server-")
        .tempdir()
        .expect("create test temp dir")
}

#[test]
fn startup_config_sets_the_shared_reader_limit() {
    use crate::mux::config::{resolve, ConfigFile, Overrides};

    let dir = temp_dir();
    let mut server = MuxServer::bind(&dir.path().join("reader-limit.sock")).expect("bind");
    for (text, limited) in [
        ("[daemon]", false),
        ("[daemon]\nmax-active-readers = 1", true),
        ("[daemon]\nmax-active-readers = 0", false),
    ] {
        let file: ConfigFile = toml::from_str(text).expect("valid startup config");
        let config = resolve(&file, &Overrides::default());
        server.set_config(Arc::new(Mutex::new(config)));
        let first = server.reader_admission.wrap(|| {}).expect("first slot");
        assert_eq!(server.reader_admission.wrap(|| {}).is_none(), limited);
        first();
    }
    assert!(toml::from_str::<ConfigFile>("[daemon]\nmax-active-readers = -1").is_err());
}

#[test]
fn reply_is_error_detects_the_error_terminator() {
    assert!(reply_is_error(
        "%begin 1 2 1\ncan't find pane\n%error 1 2 1\n"
    ));
    assert!(!reply_is_error("%begin 1 2 1\n%end 1 2 1\n"));
    // Notifications pushed between commands are not replies.
    assert!(!reply_is_error("%output %1 61"));
}

/// ENH-037: the registration replay covers a held pane and a zoomed
/// window — pane exits first, then layout changes, both id-sorted — and
/// a tree with neither replays nothing.
#[test]
fn held_state_replay_reports_held_panes_and_zoomed_windows() {
    use crate::mux::dispatch::{dispatch_command, Ctx};

    // Process-free panes: a PTY spawn that fails under descriptor
    // pressure (a loaded full-gate run) once left the tree empty here.
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        crate::mux::dispatch::tests::DeadPaneFactory,
    ))));
    let clients = Arc::new(Mutex::new(Vec::new()));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &__output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 1,
        shutdown: None,
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let run = |line: &str| {
        dispatch_command(
            crate::mux::command::parse_command(line).unwrap(),
            &ctx,
            None,
            None,
        )
    };
    let created = run("new-session -s main");
    assert!(!reply_is_error(&created), "new-session failed: {created}");
    let pane = {
        let guard = tree.lock();
        let session = guard.sessions()[0];
        let window = guard.session(session).unwrap().windows[0];
        guard.window(window).unwrap().panes()[0]
    };
    run(&format!("resize-pane -t %{} -Z", pane.0));
    tree.lock().pane_mut(pane).unwrap().mark_dead();

    let lines = {
        let guard = tree.lock();
        held_state_replay_lines(&guard)
    };
    assert_eq!(lines.len(), 2, "lines: {lines:?}");
    assert!(
        lines[0].starts_with(&format!("%pane-exited %{}", pane.0)),
        "lines: {lines:?}"
    );
    assert!(lines[1].starts_with("%layout-change @"), "lines: {lines:?}");
    assert!(
        lines[1].trim_end().ends_with("Z"),
        "zoom must carry raw flags Z: {:?}",
        lines[1]
    );
}

/// ENH-037: a fresh tree holds nothing, so registration replays nothing.
#[test]
fn a_fresh_tree_replays_nothing() {
    use crate::mux::pane::ShellPaneFactory;

    let tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    assert!(held_state_replay_lines(&tree).is_empty());
}

/// Card 01a0ef3b: a client whose first command arrives after a pane's
/// death sees the death, not a live pane — `Registration::ensure`
/// queues the held-state `%pane-exited` on the client's own channel,
/// exactly once across repeat registrations, and joins the broadcast
/// set so later deaths arrive as ordinary pushes.
#[test]
fn registration_after_a_death_delivers_the_held_exit_once() {
    use crate::mux::dispatch::{dispatch_command, Ctx};
    use crate::mux::ipc::ConnectionAbort;

    // Process-free panes, as in the held-state replay test above.
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        crate::mux::dispatch::tests::DeadPaneFactory,
    ))));
    let clients = Arc::new(Mutex::new(Vec::new()));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &__output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 1,
        shutdown: None,
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let created = dispatch_command(
        crate::mux::command::parse_command("new-session -s main").unwrap(),
        &ctx,
        None,
        None,
    );
    assert!(!reply_is_error(&created), "new-session failed: {created}");
    let pane = {
        let guard = tree.lock();
        let session = guard.sessions()[0];
        let window = guard.session(session).unwrap().windows[0];
        guard.window(window).unwrap().panes()[0]
    };
    tree.lock().pane_mut(pane).unwrap().mark_dead();

    let (tx, rx) = client_channel();
    let evicted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut registration = Registration {
        done: false,
        announced: false,
        abort: Some(ConnectionAbort::none()),
        live_pane_output: true,
    };
    registration.ensure(&tree, &clients, 7, &tx, &queued, &evicted);
    registration.ensure(&tree, &clients, 7, &tx, &queued, &evicted);

    let mut lines = Vec::new();
    while let Ok(line) = rx.try_recv() {
        lines.push(line);
    }
    assert_eq!(lines.len(), 1, "one held exit, delivered once: {lines:?}");
    assert!(
        lines[0].starts_with(&format!("%pane-exited %{}", pane.0)),
        "lines: {lines:?}"
    );
    assert!(
        clients.lock().iter().any(|(id, ..)| *id == 7),
        "the registering client joined the broadcast set"
    );
    let _ = tree.lock().pane_mut(pane).unwrap().kill();
}

#[test]
fn summarize_line_keeps_short_lines_and_cut_points_whole() {
    assert_eq!(
        summarize_line("capture-pane -t %1 -S -"),
        "capture-pane -t %1 -S -"
    );
    let long = "capture-pane -t %1 -S - ".to_string() + &"-e ".repeat(200);
    let summary = summarize_line(&long);
    assert!(summary.starts_with("capture-pane -t %1 -S - -e "));
    assert!(summary.contains(&format!("{} bytes total", long.len())));
    // The cut must not split a multi-byte char.
    let multibyte = "é".repeat(200);
    let cut = summarize_line(&multibyte);
    assert!(cut.contains(&format!("{} bytes total", multibyte.len())));
    assert!(cut.ends_with("bytes total)"));
    assert!(cut.is_char_boundary(cut.find("...").expect("ellipsis marker")));
}

/// SEC-133: a stuck thread is detached at the bound, not awaited.
#[test]
fn join_bounded_detaches_a_stuck_thread() {
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stuck = std::thread::spawn(move || {
        let _ = held.recv_timeout(crate::mux::test_wait::CEILING);
    });
    // Held until released, so a join that waited it out reports true.
    assert!(!join_bounded(stuck, Duration::from_millis(200)));

    drop(release);
    let quick = std::thread::spawn(|| {});
    assert!(join_bounded(quick, Duration::from_secs(1)));
}

/// SEC-132: typed input and clipboard content never reach the debug log.
#[test]
fn summarize_line_redacts_payload_commands() {
    let literal = summarize_line("send-keys -t %1 -l hunter2");
    assert!(!literal.contains("hunter2"), "payload leaked: {literal}");
    assert!(
        literal.contains("send-keys") && literal.contains("-t %1") && literal.contains("bytes"),
        "name, target and size survive: {literal}"
    );

    let hex = summarize_line("send-keys -t %1 -H 68 75 6e");
    assert!(!hex.contains("68 75"), "hex payload leaked: {hex}");

    let buffer = summarize_line("set-buffer topsecret");
    assert!(!buffer.contains("topsecret"), "buffer leaked: {buffer}");
    assert!(buffer.contains("set-buffer"), "name survives: {buffer}");

    // The target comes only from a leading -t: a -t inside the payload
    // must not smuggle a payload token into the log.
    let smuggled = summarize_line("send-keys -l 'x -t secret' -t %1");
    assert!(!smuggled.contains("secret"), "payload leaked: {smuggled}");

    // Unparseable shapes are redacted too (they are logged at level 1).
    let no_target = summarize_line("  send-keys hunter2");
    assert!(
        !no_target.contains("hunter2"),
        "payload leaked: {no_target}"
    );

    assert_eq!(summarize_line("list-panes"), "list-panes");
}

/// SEC-006: environment values never reach the log; variable names do.
#[test]
fn summarize_line_redacts_environment_values() {
    let set = summarize_line("set-environment -t $0 API_TOKEN 'sk live 123'");
    assert!(
        !set.contains("sk") && !set.contains("123"),
        "value leaked: {set}"
    );
    assert!(
        set.starts_with("set-environment -t $0 API_TOKEN [redacted]"),
        "name and target survive: {set}"
    );

    // A value that looks like a flag is still the value (flags lead).
    let flaglike = summarize_line("set-environment -t $0 K -hunter2");
    assert!(!flaglike.contains("hunter2"), "value leaked: {flaglike}");

    // After `--` the next word is the name even when it starts with `-`.
    let dashed = summarize_line("set-environment -t $0 -- -X secret");
    assert!(!dashed.contains("secret"), "value leaked: {dashed}");
    assert!(dashed.contains("-- -X [redacted]"), "{dashed}");

    // A redacted line is still cut to the head like any other line.
    let long = format!("new-session -e K=v {}", "x".repeat(500));
    let cut = summarize_line(&long);
    assert!(
        cut.len() < 200,
        "redacted line not truncated: {} bytes",
        cut.len()
    );
    assert!(
        cut.contains(&format!("{} bytes total", long.len())),
        "{cut}"
    );

    // Unset carries no value; the name stays visible.
    assert!(summarize_line("set-environment -u -t $0 DISPLAY").contains("DISPLAY"));

    // A rejected extra word is redacted too.
    let extra = summarize_line("set-environment -t $0 K v1 v2");
    assert!(
        !extra.contains("v1") && !extra.contains("v2"),
        "value leaked: {extra}"
    );

    let new = summarize_line("new-session -s work -e TOKEN=hunter2 -e 'PASS=a b c' -e bare");
    assert!(
        !new.contains("hunter2") && !new.contains("a b c") && !new.contains("bare"),
        "value leaked: {new}"
    );
    assert!(
        new.contains("-s work")
            && new.contains("-e TOKEN=[redacted]")
            && new.contains("-e PASS=[redacted]"),
        "names survive: {new}"
    );
}

/// SEC-006: the `-e` parse error does not echo the rejected word.
#[test]
fn new_session_bad_env_error_does_not_echo_the_word() {
    let err = crate::mux::command::parse_command("new-session -e hunter2").unwrap_err();
    assert!(!err.contains("hunter2"), "error leaked the word: {err}");
}

/// A reader that serves a fixed script of chunks and errors, one per
/// `fill_buf`, so the bounded fill can be driven through poll wakes.
struct ScriptedReader {
    script: std::collections::VecDeque<std::io::Result<Vec<u8>>>,
    current: Vec<u8>,
    pos: usize,
}

impl ScriptedReader {
    fn new(script: Vec<std::io::Result<Vec<u8>>>) -> Self {
        Self {
            script: script.into(),
            current: Vec::new(),
            pos: 0,
        }
    }
}

impl std::io::Read for ScriptedReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ScriptedReader {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.pos >= self.current.len() {
            match self.script.pop_front() {
                Some(Ok(chunk)) => {
                    self.current = chunk;
                    self.pos = 0;
                }
                Some(Err(err)) => return Err(err),
                None => return Ok(&[]),
            }
        }
        Ok(&self.current[self.pos..])
    }

    fn consume(&mut self, amount: usize) {
        self.pos += amount;
    }
}

#[test]
fn fill_line_bounded_trips_the_budget_without_a_newline() {
    let chunks = (0..4).map(|_| Ok(vec![b'x'; 64 * 1024])).collect();
    let mut reader = ScriptedReader::new(chunks);
    let mut buf = Vec::new();
    let fill = fill_line_bounded(&mut reader, &mut buf, 100_000).expect("no I/O error");
    assert_eq!(fill, LineFill::Oversize);
    assert_eq!(buf.len(), 100_001, "nothing past max + 1 is copied");
}

#[test]
fn fill_line_bounded_keeps_a_split_utf8_char_across_a_wake() {
    let mut reader = ScriptedReader::new(vec![
        Ok(b"set-buffer caf\xc3".to_vec()),
        Err(std::io::Error::from(std::io::ErrorKind::TimedOut)),
        Ok(b"\xa9\n".to_vec()),
    ]);
    let mut buf = Vec::new();
    let wake = fill_line_bounded(&mut reader, &mut buf, MAX_CONTROL_LINE_BYTES)
        .expect_err("the wake propagates");
    assert_eq!(wake.kind(), std::io::ErrorKind::TimedOut);
    let fill = fill_line_bounded(&mut reader, &mut buf, MAX_CONTROL_LINE_BYTES)
        .expect("the line completes");
    assert_eq!(fill, LineFill::Complete);
    assert_eq!(
        String::from_utf8(buf).expect("valid UTF-8 once whole"),
        "set-buffer café\n"
    );
}

#[test]
fn fill_line_bounded_reports_eof_with_a_partial() {
    let mut reader = ScriptedReader::new(vec![Ok(b"version".to_vec())]);
    let mut buf = Vec::new();
    let fill =
        fill_line_bounded(&mut reader, &mut buf, MAX_CONTROL_LINE_BYTES).expect("no I/O error");
    assert_eq!(fill, LineFill::Eof);
    assert_eq!(buf, b"version");
}

#[test]
fn fill_line_bounded_stops_at_the_first_newline() {
    let mut reader = ScriptedReader::new(vec![Ok(b"version\nlist-panes\n".to_vec())]);
    let mut buf = Vec::new();
    let fill =
        fill_line_bounded(&mut reader, &mut buf, MAX_CONTROL_LINE_BYTES).expect("no I/O error");
    assert_eq!(fill, LineFill::Complete);
    assert_eq!(buf, b"version\n");
    buf.clear();
    let fill =
        fill_line_bounded(&mut reader, &mut buf, MAX_CONTROL_LINE_BYTES).expect("no I/O error");
    assert_eq!(fill, LineFill::Complete);
    assert_eq!(buf, b"list-panes\n", "the second line stays buffered");
}

/// QA-199: complete lines, then the unterminated final line before EOF,
/// then Closed.
#[test]
fn read_control_line_classifies_lines() {
    let evicted = AtomicBool::new(false);
    let mut reader = std::io::Cursor::new(b"a\nb".to_vec());
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Line("a\n".to_string())
    );
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Line("b".to_string())
    );
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Closed
    );
}

/// QA-199: an unterminated stream past the budget is Oversize.
#[test]
fn read_control_line_rejects_oversize() {
    let evicted = AtomicBool::new(false);
    let mut reader = std::io::Cursor::new(vec![b'x'; MAX_CONTROL_LINE_BYTES + 10]);
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Oversize
    );
}

/// QA-199: a non-UTF-8 line is flagged with its length, and framing
/// survives — the next line still reads.
#[test]
fn read_control_line_flags_invalid_utf8() {
    let evicted = AtomicBool::new(false);
    let mut reader = std::io::Cursor::new(b"\xff\nok\n".to_vec());
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Undecodable(2, Some(b'\xff'))
    );
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Line("ok\n".to_string())
    );
}

/// QA-199: a poll wake keeps the partial line; eviction observed at a
/// wake closes instead.
#[test]
fn read_control_line_survives_a_wake_and_stops_when_evicted() {
    let wake = || Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    let evicted = AtomicBool::new(false);
    let mut reader = ScriptedReader::new(vec![Ok(b"vers".to_vec()), wake(), Ok(b"ion\n".to_vec())]);
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Line("version\n".to_string())
    );
    evicted.store(true, Ordering::Relaxed);
    let mut reader = ScriptedReader::new(vec![Ok(b"vers".to_vec()), wake()]);
    assert_eq!(
        read_control_line(&mut reader, &evicted),
        ControlLine::Closed
    );
}

/// A line left partly received with no new bytes is closed once the stall
/// bound passes, while one that keeps growing between poll wakes is not.
#[test]
fn read_control_line_closes_a_stalled_partial_line_but_not_a_trickle() {
    let wake = || Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    let evicted = AtomicBool::new(false);
    let mut reader = ScriptedReader::new(vec![
        Ok(b"ab".to_vec()),
        wake(),
        Ok(b"c".to_vec()),
        wake(),
        Ok(b"d\n".to_vec()),
    ]);
    assert_eq!(
        read_control_line_within(&mut reader, &evicted, Duration::ZERO),
        ControlLine::Line("abcd\n".to_string()),
        "a line that grows between wakes is not stalled"
    );
    let mut reader = ScriptedReader::new(vec![
        Ok(b"vers".to_vec()),
        wake(),
        wake(),
        Ok(b"ion\n".to_vec()),
    ]);
    assert_eq!(
        read_control_line_within(&mut reader, &evicted, Duration::ZERO),
        ControlLine::Closed,
        "a partial line with no new bytes past the bound closes"
    );
    let mut idle = ScriptedReader::new(vec![wake(), wake(), Ok(b"ok\n".to_vec())]);
    assert_eq!(
        read_control_line_within(&mut idle, &evicted, Duration::ZERO),
        ControlLine::Line("ok\n".to_string()),
        "an idle connection with nothing buffered is never closed"
    );
}

#[cfg(unix)]
#[cfg(unix)]
#[test]
fn graceful_shutdown_pushes_exit_to_clients_before_closing() {
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let path = dir.path().join("exit.sock");
    let server = MuxServer::bind(&path).expect("bind");
    let shutdown = server.shutdown_handle();
    std::thread::spawn(move || server.run());

    let stream = connect_local_stream(&path).expect("connect");
    // Reading happens on a thread with channel deadlines (the
    // interprocess stream exposes no set_read_timeout). Registration
    // must be PROVEN before requesting shutdown: a command round-trip
    // means handle_client has registered this connection's sender, so
    // the shutdown broadcast has someone to reach.
    let (tx, rx) = channel();
    let (reply_seen_tx, reply_seen_rx) = channel();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let mut writer = stream.try_clone().expect("clone stream");
        writeln!(writer, "list-sessions").expect("write command");
        writer.flush().expect("flush");
        let mut reader = BufReader::new(stream);
        let mut in_reply_block = false;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if line.starts_with("%begin") {
                in_reply_block = true;
            } else if line.starts_with("%end") || line.starts_with("%error") {
                in_reply_block = false;
                let _ = reply_seen_tx.send(());
            } else if !in_reply_block {
                let _ = tx.send(line);
            }
        }
    });
    reply_seen_rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("command reply arrives first");
    shutdown.store(true, Ordering::Relaxed);

    let line = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("%exit arrives before the socket closes");
    assert_eq!(line, "%exit\n", "graceful shutdown pushes %exit first");
}

/// Card 01a0d9b47b26, exit-when-empty: a persisting daemon holding zero
/// sessions (no client attached here) exits through the ordinary shutdown path,
/// and its final save is deliberate — an existing last-good snapshot is
/// cleared, so the next start is fresh rather than a resurrection.
#[cfg(unix)]
#[test]
fn an_empty_persisting_server_exits_and_clears_the_snapshot() {
    use crate::mux::persist::{load_or_quarantine, Loaded};

    let dir = temp_dir();
    let path = dir.path().join("exit-empty.sock");
    let state_path = dir.path().join("state.json");
    // Content is irrelevant to this test: only the file's removal is
    // asserted (the origin routing is what decides fresh-vs-resurrect;
    // the snapshot-content matrix is persist.rs's suite).
    let lastgood = dir.path().join("state.json.lastgood");
    std::fs::write(&lastgood, b"seed").expect("seed the snapshot");

    let server = MuxServer::bind(&path).expect("bind");
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        server.run_persisting(state_path);
        let _ = done_tx.send(());
    });

    // 30 s starvation bound, not a timing assertion: unloaded the exit
    // lands within the 300 ms test grace, but the daemon thread and
    // the final save can be starved well past 5 s under full-suite
    // gate load (same class as the generation-test deadlines, 44d4212).
    done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the empty daemon exits without anyone asking");
    match load_or_quarantine(&dir.path().join("state.json")) {
        Loaded::State(state) => assert!(
            state.sessions.is_empty(),
            "the final save holds the honest empty state"
        ),
        other => panic!("a readable state file loaded as {other:?}"),
    }
    assert!(
        !lastgood.exists(),
        "the empty exit is deliberate — the snapshot is cleared"
    );
}

/// tmux exit-empty semantics: a connected client does NOT hold an
/// empty daemon. The last session dying under an attached client ends
/// the server after the grace, and the client receives the %exit every
/// shutdown broadcasts. (`daemon.exit-empty = false` is what holds it;
/// see the test below.)
#[cfg(unix)]
#[test]
fn a_connected_client_receives_exit_when_the_tree_empties() {
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let path = dir.path().join("empty-under-client.sock");
    let state_path = dir.path().join("state.json");
    let server = MuxServer::bind(&path).expect("bind");
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        server.run_persisting(state_path);
        let _ = done_tx.send(());
    });

    let mut reader = BufReader::new(connect_local_stream(&path).expect("connect"));
    // One reader per client for the whole test: a reader dropped after each
    // reply takes any %exit it had already buffered with it.
    let round_trip = |reader: &mut BufReader<LocalStream>, command: &str| -> String {
        writeln!(reader.get_mut(), "{command}").expect("write");
        reader.get_mut().flush().expect("flush");
        let mut block = String::new();
        // One full reply block: %begin … %end, in bounded time.
        for _ in 0..16 {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            block.push_str(&line);
            if line.starts_with("%end") || line.starts_with("%error") {
                break;
            }
        }
        block
    };

    // Registration proof: a completed round trip means the client's
    // sender is in the registry, so the shutdown reaches it.
    let reply = round_trip(&mut reader, "list-sessions");
    assert!(reply.contains("%end"), "first reply arrives: {reply}");

    // The daemon exits under the client: one idle tick plus the grace
    // (300 ms test value). 30 s starvation bound, not a timing
    // assertion — the exit path can be starved past 5 s under
    // full-suite gate load (observed 2026-09-27, 1/2243; 44d4212).
    done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the empty daemon exits even though a client is attached");

    // And the client learns through the broadcast %exit (ordering per
    // the graceful-shutdown contract: the notification precedes the
    // socket close).
    let mut saw_exit = false;
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while std::time::Instant::now() < deadline {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.starts_with("%exit") => {
                saw_exit = true;
                break;
            }
            Ok(_) => continue,
        }
    }
    assert!(saw_exit, "the attached client receives %exit");
}

/// The command client's liveness probe (`LIVENESS_LINE` in the binary's
/// `runners.rs`) is answered while another thread holds the tree, which is
/// what tells a slow daemon from a hung one.
#[cfg(unix)]
#[test]
fn the_liveness_line_is_answered_while_the_tree_is_locked() {
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let path = dir.path().join("liveness.sock");
    let server = MuxServer::bind(&path).expect("bind");
    let tree = Arc::clone(&server.tree);
    std::thread::spawn(move || server.run());

    let ask = || {
        let (tx, rx) = channel();
        let path = path.clone();
        std::thread::spawn(move || {
            let mut stream = BufReader::new(connect_local_stream(&path).expect("connects"));
            writeln!(stream.get_mut(), "{{\"id\":\"liveness\"}}").expect("write");
            let mut line = String::new();
            let _ = stream.read_line(&mut line);
            let _ = tx.send(line);
        });
        rx.recv_timeout(crate::mux::test_wait::CEILING)
    };
    // The daemon takes the tree lock once as it starts to serve.
    ask().expect("the daemon serves");

    let held = tree.lock();
    let reply = ask();
    drop(held);
    assert!(
        reply.as_ref().is_ok_and(|r| r.contains("error")),
        "{reply:?}"
    );
}

/// Card 01a1764da374: a client that stops draining its socket must not
/// freeze the background cadence. The slow client registers, then never
/// reads again while a pane floods `%output` at it — its writer wedges in
/// the full socket buffer, the connection stays held — and the cadence
/// still runs to completion: control commands keep answering on a second
/// client, and the exit-when-empty tick (the one cadence duty with an
/// externally visible verdict) still ends the daemon, whose %exit the
/// healthy client receives.
#[cfg(unix)]
#[test]
fn cadence_advances_while_a_slow_client_holds_its_connection() {
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let path = dir.path().join("cadence-slow-client.sock");
    let state_path = dir.path().join("state.json");
    // A bounded flood: ~256 KiB through the PTY — enough to wedge a
    // non-reading client's writer in the socket buffer, well under the
    // 4096-line eviction depth, so the slow client stays held, not evicted.
    let flood = dir.path().join("flood.sh");
    std::fs::write(&flood, "#!/bin/sh\nyes flood-line | head -c 262144\n").expect("write flood");
    let server = MuxServer::bind(&path).expect("bind");
    // Holds the daemon until the flood pane exists: an empty one exits after
    // 300 ms, which a loaded host can spend between the two connects.
    server
        .tree
        .lock()
        .new_session("keepalive", 80, 24)
        .expect("keepalive session");
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        server.run_persisting(state_path);
        let _ = done_tx.send(());
    });

    // One reader per client for the whole test: a reader dropped after each
    // reply takes any %exit it had already buffered with it.
    let round_trip = |reader: &mut BufReader<LocalStream>, command: &str| -> String {
        writeln!(reader.get_mut(), "{command}").expect("write");
        reader.get_mut().flush().expect("flush");
        // Broadcast lines (%window-add, the flood's %output) interleave
        // with the reply block, so drain until %end rather than counting
        // lines; the deadline bounds a wedged daemon.
        let mut block = String::new();
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        while std::time::Instant::now() < deadline && block.len() < (1 << 20) {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            block.push_str(&line);
            if line.starts_with("%end") || line.starts_with("%error") {
                break;
            }
        }
        block
    };

    // The slow client: registers once (broadcast membership), then reads
    // and writes nothing more.
    let mut slow = BufReader::new(connect_local_stream(&path).expect("slow client connects"));
    assert!(
        round_trip(&mut slow, "list-sessions").contains("%end"),
        "slow client registered"
    );

    // The healthy client: registered, and the one whose round trips prove
    // control traffic stays instant through the stall.
    let mut healthy = BufReader::new(connect_local_stream(&path).expect("healthy client connects"));
    assert!(
        round_trip(&mut healthy, "list-sessions").contains("%end"),
        "healthy client registered"
    );

    // The flood pane: its %output fan-out is what the slow client stops
    // draining.
    let flood_path = flood.display().to_string();
    let reply = round_trip(
        &mut healthy,
        &format!("new-session -s flood sh {flood_path}"),
    );
    assert!(reply.contains("%end"), "flood pane spawned: {reply}");

    // The flood lands and wedges the slow client's writer before the next
    // assertion (the pane itself finishes on its own: `head` closes the
    // pipe, `yes` dies on SIGPIPE).
    std::thread::sleep(std::time::Duration::from_millis(700));

    let reply = round_trip(&mut healthy, "list-sessions");
    assert!(
        reply.contains("%end"),
        "control round trip stays instant through the stall: {reply}"
    );

    // Empty the tree; the cadence's exit-when-empty duty then ends the
    // daemon within the test grace while the slow client stays held.
    let reply = round_trip(&mut healthy, "kill-session -t keepalive");
    assert!(reply.contains("%end"), "keepalive killed: {reply}");
    let reply = round_trip(&mut healthy, "kill-session -t flood");
    assert!(reply.contains("%end"), "session killed: {reply}");

    // 30 s starvation bound, not a timing assertion (44d4212 class): the
    // cadence grace is 300 ms under test, but the exit path can be starved
    // past 5 s under full-suite gate load.
    done_rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the cadence still exits the emptied daemon");

    // And the healthy client learns through the broadcast %exit.
    let mut saw_exit = false;
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while std::time::Instant::now() < deadline {
        let mut line = String::new();
        match healthy.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line.starts_with("%exit") => {
                saw_exit = true;
                break;
            }
            Ok(_) => continue,
        }
    }
    assert!(saw_exit, "the healthy client receives %exit");
    let _ = slow;
}

/// `daemon.exit-empty = false` (the live applied config) holds an empty
/// persisting daemon past the grace — WITH a connected client, the
/// shape the default-config flip test above now covers from the other
/// side: clients do not hold an empty daemon, only the knob does. It
/// must not exit where the default does (the exit test above runs the
/// same shape without a published config).
#[cfg(unix)]
#[test]
fn exit_empty_false_keeps_an_empty_persisting_server_alive() {
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let path = dir.path().join("exit-empty-off.sock");
    let state_path = dir.path().join("state.json");
    let mut server = MuxServer::bind(&path).expect("bind");
    let config = EffectiveConfig {
        exit_empty: false,
        ..EffectiveConfig::default()
    };
    server.set_config(Arc::new(Mutex::new(config)));
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        server.run_persisting(state_path);
        let _ = done_tx.send(());
    });

    // A registered client — under the old policy this was what held an
    // empty daemon; now only the knob does.
    let stream = connect_local_stream(&path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    writeln!(writer, "list-sessions").expect("write");
    writer.flush().expect("flush");
    let mut reader = BufReader::new(writer.try_clone().expect("clone"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("first reply line");
    assert!(
        line.starts_with("%begin"),
        "registration round trip: {line}"
    );

    // Triple the grace (test value: 300 ms): a default-config daemon
    // exits within it even with the client attached, so the knob is
    // what holds this one up.
    done_rx
        .recv_timeout(std::time::Duration::from_millis(900))
        .expect_err("exit-empty=false holds the empty daemon past the grace");
}

/// Card 01a0d9b2fd2c: an inherited 256-descriptor soft limit must not
/// cap the daemon at ~60 panes. The soft limit is lowered to 256 the
/// way an inherited daemon limit looks, binding a server raises it
/// toward the hard limit, and 70 sessions open. At roughly four
/// descriptors per pane, 70 panes need more than 256 descriptors, so
/// the raise is what lets them all live; without it the spawns die with
/// EMFILE around the 55th. The guard restores the inherited limit while
/// the test unwinds, and the panes' own Drop kills their children.
#[cfg(unix)]
#[test]
fn more_than_60_panes_open_under_a_256_descriptor_soft_limit() {
    struct NofileGuard(libc::rlim_t, libc::rlim_t);
    impl Drop for NofileGuard {
        fn drop(&mut self) {
            let limit = libc::rlimit {
                rlim_cur: self.0,
                rlim_max: self.1,
            };
            // SAFETY: the values came from getrlimit at test start.
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
        }
    }
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid rlimit out-pointer.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
        0,
        "read the inherited limit"
    );
    let _guard = NofileGuard(limit.rlim_cur, limit.rlim_max);
    let inherited_hard = limit.rlim_max;
    limit.rlim_cur = 256;
    // SAFETY: 256 is below the inherited hard limit, and only rlim_cur
    // changes.
    assert_eq!(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) },
        0,
        "lower the soft limit the way an inherited daemon limit looks"
    );

    let dir = temp_dir();
    let path = dir.path().join("nofile.sock");
    let server = MuxServer::bind(&path).expect("bind raises the soft limit");

    // The raise must have actually happened: 256 is below any sane
    // hard limit, so the soft limit after bind is strictly higher.
    let mut raised = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: valid rlimit out-pointer.
    assert_eq!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut raised) },
        0,
        "read the limit after bind"
    );
    assert!(
        raised.rlim_cur > 256 || inherited_hard <= 256,
        "bind raised the soft limit above 256 (now {}, hard {inherited_hard})",
        raised.rlim_cur
    );

    let tree = Arc::clone(&server.tree);
    for pane in 1..=70u32 {
        let session = tree
            .lock()
            .new_session(&format!("nofile-{pane}"), 80, 24)
            .unwrap_or_else(|err| panic!("pane {pane} of 70 opened: {err}"));
        let _ = session;
    }
    assert_eq!(
        tree.lock().sessions.len(),
        70,
        "all 70 panes live under a 256-inherited soft limit"
    );
}

/// A listener fault must not silently discard unsaved work (card
/// 01a0d9b47393: EMFILE killed the daemon with no final save). The fault
/// is injected by dup2'ing /dev/null over the listener's fd — accept
/// then fails with a non-transient error (ENOTSOCK), and the listener's
/// own Drop still closes a valid fd, so the test cannot double-close a
/// recycled descriptor.
#[cfg(unix)]
#[test]
fn a_listener_fault_still_performs_the_final_save() {
    use crate::mux::persist::{load_or_quarantine, state_file_in, Loaded};
    use std::os::fd::{AsFd as _, AsRawFd as _};

    let dir = temp_dir();
    let path = dir.path().join("fault.sock");
    let state_path = state_file_in(&dir.path().join("state"), &path);
    let server = MuxServer::bind(&path).expect("bind");
    let signal = server.shutdown_signal();

    // The fd is captured before the move into the serving thread; the
    // mutation rides the wire first so the accept loop is provably live
    // before anything breaks. The enum wraps the ud-socket listener,
    // whose AsFd is the one fd access interprocess exposes.
    let listener_fd = match server.listener.as_ref() {
        interprocess::local_socket::Listener::UdSocket(inner) => inner.as_fd().as_raw_fd(),
    };
    let fault_save_path = state_path.clone();
    let serving = std::thread::spawn(move || server.run_persisting(fault_save_path));
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");
    client
        .send_checked("new-session -s kept")
        .expect("mutation lands");
    // Disconnect before the fault so this test exercises the plain
    // save-on-fault path; the silent-client variant
    // (`a_listener_fault_exits_even_with_a_silent_connected_client`)
    // covers the join staying bounded with a connected client.
    drop(client);
    std::thread::sleep(std::time::Duration::from_millis(100));

    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
    assert!(
        null >= 0,
        "open /dev/null: {}",
        std::io::Error::last_os_error()
    );
    assert_eq!(
        unsafe { libc::dup2(null, listener_fd) },
        listener_fd,
        "replace the listener fd: {}",
        std::io::Error::last_os_error()
    );
    unsafe { libc::close(null) };

    // The accept loop parks until something wakes it, and a descriptor
    // replaced under a parked poll(2) wakes nothing: the loop looks when
    // something next happens, a connection or a wake. The wake is sent for
    // it here; with the flag unset it asks nothing, so the next accept is
    // what finds the listener bad.
    signal.poke();

    // The accept loop sees a non-socket and breaks; the fault exit must
    // still save. Bounded like the silent-client sibling below: a
    // regression that wedges the exit fails here instead of hanging.
    let (exited_tx, exited_rx) = channel();
    let mut serving = Some(serving);
    std::thread::spawn(move || {
        if let Some(handle) = serving.take() {
            let _ = handle.join();
        }
        let _ = exited_tx.send(());
    });
    let deadline = crate::mux::test_wait::CEILING;
    assert!(
        exited_rx.recv_timeout(deadline).is_ok(),
        "the fault-exit path is held open past {deadline:?}"
    );
    match load_or_quarantine(&state_path) {
        Loaded::State(state) => assert_eq!(
            state.sessions.len(),
            1,
            "the fault-exit save captured the session"
        ),
        Loaded::Fresh | Loaded::Quarantined { .. } | Loaded::Unmovable { .. } => panic!(
            "no state was saved on the listener fault at {}",
            state_path.display()
        ),
    }
}

/// A listener fault must not wait on connected clients (card
/// 01a0da711dfb7cf397fa99ceaba76ae1): every handler thread holds a
/// persist clone, and a silent one — connected, sends nothing, socket
/// open — never drops it, so the fault-exit join could only complete by
/// the worker observing the shutdown flag, not by the channel closing.
/// The join is bounded: a completion channel fires within the deadline
/// or the test fails.
#[cfg(unix)]
#[test]
fn a_listener_fault_exits_even_with_a_silent_connected_client() {
    use crate::mux::persist::{load_or_quarantine, state_file_in, Loaded};
    use std::os::fd::{AsFd as _, AsRawFd as _};

    let dir = temp_dir();
    let path = dir.path().join("fault-silent.sock");
    let state_path = state_file_in(&dir.path().join("state"), &path);
    let server = MuxServer::bind(&path).expect("bind");
    let signal = server.shutdown_signal();

    let listener_fd = match server.listener.as_ref() {
        interprocess::local_socket::Listener::UdSocket(inner) => inner.as_fd().as_raw_fd(),
    };
    let fault_save_path = state_path.clone();
    let serving = std::thread::spawn(move || server.run_persisting(fault_save_path));
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");
    client
        .send_checked("new-session -s kept")
        .expect("mutation lands");
    // The silent client: connected, registered no command, sends
    // nothing, and stays alive past the fault. Its handler thread must
    // not hold the fault-exit join open.
    let silent = crate::mux::MuxClient::connect(&path).expect("silent client connects");
    std::thread::sleep(std::time::Duration::from_millis(100));

    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY) };
    assert!(
        null >= 0,
        "open /dev/null: {}",
        std::io::Error::last_os_error()
    );
    assert_eq!(
        unsafe { libc::dup2(null, listener_fd) },
        listener_fd,
        "replace the listener fd: {}",
        std::io::Error::last_os_error()
    );
    unsafe { libc::close(null) };

    // The accept loop parks until something wakes it, and a descriptor
    // replaced under a parked poll(2) wakes nothing: the loop looks when
    // something next happens, a connection or a wake. The wake is sent for
    // it here; with the flag unset it asks nothing, so the next accept is
    // what finds the listener bad.
    signal.poke();

    let (exited_tx, exited_rx) = std::sync::mpsc::channel();
    let mut serving = Some(serving);
    std::thread::spawn(move || {
        if let Some(handle) = serving.take() {
            let _ = handle.join();
        }
        let _ = exited_tx.send(());
    });
    let deadline = crate::mux::test_wait::CEILING;
    assert!(
        exited_rx.recv_timeout(deadline).is_ok(),
        "the fault exit is held open past {deadline:?} — a silent client's \
         persist clone is pinning the persist worker's channel open"
    );
    match load_or_quarantine(&state_path) {
        Loaded::State(state) => assert_eq!(
            state.sessions.len(),
            1,
            "the fault-exit save captured the session"
        ),
        Loaded::Fresh | Loaded::Quarantined { .. } | Loaded::Unmovable { .. } => panic!(
            "no state was saved on the listener fault at {}",
            state_path.display()
        ),
    }
    drop(silent);
}

/// The requested-shutdown side of card 01a0da711dfb7cf397fa99ceaba76ae1:
/// SIGTERM and `kill-server` raise the same flag this test raises, and
/// the flag — not the persist channel's sender count — must bound the
/// exit join when a silent client's handler holds a sender clone.
#[cfg(unix)]
#[test]
fn a_requested_shutdown_exits_even_with_a_silent_connected_client() {
    use crate::mux::persist::{load_or_quarantine, state_file_in, Loaded};

    let dir = temp_dir();
    let path = dir.path().join("shutdown-silent.sock");
    let state_path = state_file_in(&dir.path().join("state"), &path);
    let server = MuxServer::bind(&path).expect("bind");
    let shutdown = server.shutdown_handle();
    let save_path = state_path.clone();
    let serving = std::thread::spawn(move || server.run_persisting(save_path));

    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");
    client
        .send_checked("new-session -s kept")
        .expect("mutation lands");
    // Silent: connected, never sends, outlives the shutdown.
    let silent = crate::mux::MuxClient::connect(&path).expect("silent client connects");
    std::thread::sleep(std::time::Duration::from_millis(100));
    shutdown.store(true, Ordering::Relaxed);

    let (exited_tx, exited_rx) = channel();
    let mut serving = Some(serving);
    std::thread::spawn(move || {
        if let Some(handle) = serving.take() {
            let _ = handle.join();
        }
        let _ = exited_tx.send(());
    });
    let deadline = crate::mux::test_wait::CEILING;
    assert!(
        exited_rx.recv_timeout(deadline).is_ok(),
        "the requested-shutdown exit is held open past {deadline:?} — a silent \
         client's persist clone is pinning the persist worker's channel open"
    );
    match load_or_quarantine(&state_path) {
        Loaded::State(state) => assert_eq!(
            state.sessions.len(),
            1,
            "the shutdown save captured the session"
        ),
        Loaded::Fresh | Loaded::Quarantined { .. } | Loaded::Unmovable { .. } => panic!(
            "no state was saved on the requested shutdown at {}",
            state_path.display()
        ),
    }
    drop(silent);
}

/// A shutdown removes the socket file: `--stop` reporting success
/// while the file stays behind makes `ls par-mux-*.sock` useless for
/// spotting live daemons. SIGTERM and `kill-server` raise the same
/// flag this test raises.
#[test]
fn a_shutdown_removes_the_socket_file() {
    let dir = temp_dir();
    let path = dir.path().join("stop-unlink.sock");
    let server = MuxServer::bind(&path).expect("bind");
    assert!(path.exists(), "the socket file exists while serving");
    let shutdown = server.shutdown_handle();
    let serving = std::thread::spawn(move || server.run());
    shutdown.store(true, Ordering::Relaxed);
    // Bounded like the silent-client siblings: a shutdown that never
    // finishes fails here instead of hanging the suite.
    let (exited_tx, exited_rx) = channel();
    let mut serving = Some(serving);
    std::thread::spawn(move || {
        if let Some(handle) = serving.take() {
            let _ = handle.join();
        }
        let _ = exited_tx.send(());
    });
    let deadline = crate::mux::test_wait::CEILING;
    assert!(
        exited_rx.recv_timeout(deadline).is_ok(),
        "the shutdown exit is held open past {deadline:?}"
    );
    assert!(!path.exists(), "the socket file is removed after shutdown");
}

/// A socket file its listener abandoned — what a daemon killed with
/// SIGKILL leaves — is reclaimed and rebound owner-only. The standard
/// library's listener does not unlink on drop, so it plants exactly that.
#[cfg(unix)]
#[test]
fn bind_replaces_a_stale_socket_file_and_sets_mode_0600() {
    let dir = temp_dir();
    let path = dir.path().join("stale.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).expect("plant a stale socket file"));

    let server = MuxServer::bind(&path).expect("bind replaces a stale socket file");
    assert_eq!(server.path(), path.as_path());

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&path)
        .expect("socket file exists")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "socket must be owner-only");

    drop(server);
}

/// Only a socket is this daemon's own leftover. A regular file at the
/// socket path belongs to someone else — a swapped `--socket` argument
/// once cost the file it named — so bind refuses and leaves it as it was.
#[cfg(unix)]
#[test]
fn bind_refuses_to_remove_a_regular_file_at_the_socket_path() {
    let dir = temp_dir();
    let path = dir.path().join("occupied.sock");
    std::fs::write(&path, b"user data").expect("write the file");

    let err = match MuxServer::bind(&path) {
        Err(err) => err,
        Ok(_) => panic!("bind must refuse a regular file at the socket path"),
    };
    assert!(
        err.to_string().contains("refusing to remove it"),
        "the refusal names the reason: {err}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"user data");
}

fn harness() -> (Arc<Mutex<MuxTree>>, Clients) {
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        ShellPaneFactory::default(),
    ))));
    let clients = Arc::new(Mutex::new(Vec::new()));
    (tree, clients)
}

/// A factory whose panes stay silent, so a capture-range test sees only
/// the bytes it fed the terminal itself — no shell-prompt races.
struct SilentPaneFactory;

impl crate::mux::pane::PaneFactory for SilentPaneFactory {
    fn create_pane(
        &self,
        id: crate::mux::ids::PaneId,
        cols: u16,
        rows: u16,
        _command: Option<&str>,
        context: &crate::mux::pane::SpawnContext<'_>,
    ) -> Result<crate::mux::pane::MuxPane, crate::mux::pane::MuxError> {
        ShellPaneFactory::default().create_pane(id, cols, rows, Some("sleep 30"), context)
    }

    fn create_dead_pane(
        &self,
        id: crate::mux::ids::PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<crate::mux::pane::MuxPane, crate::mux::pane::MuxError> {
        ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
    }
}

fn quiet_harness() -> (Arc<Mutex<MuxTree>>, Clients) {
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(SilentPaneFactory))));
    let clients = Arc::new(Mutex::new(Vec::new()));
    (tree, clients)
}

#[test]
fn pane_info_reports_the_window_and_the_pane_grid_size() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s info", 1, &tree, &clients, None);
    dispatch("refresh-client -t %0 -C 100x30", 2, &tree, &clients, None);
    let body = |reply: &str| -> Vec<String> {
        reply
            .lines()
            .filter(|l| !l.starts_with("%begin") && !l.starts_with("%end"))
            .map(str::to_string)
            .collect()
    };
    let reply = dispatch("pane-info -t %0", 3, &tree, &clients, None);
    // The fixed prefix must stay parseable by older clients: everything
    // after the grid size is additive whitespace-free `key=value` tokens
    // (`cmd=` where a foreground resolves, `constraint_*`/`viewer*`/
    // `cpu_ms=` where the daemon knows), never prose.
    let line = body(&reply).join("");
    let tail = line.strip_prefix("%0 @0 100x30").map(str::trim_start);
    let tokens_parse = match tail {
        // The bare prefix, or the prefix followed only by whitespace-free
        // `key=value` tokens — anything else broke older-client parsing.
        Some(t) => t.is_empty() || t.split(' ').all(|tok| tok.contains('=') && !tok.is_empty()),
        None => false,
    };
    assert!(tokens_parse, "pane-info keeps its fixed prefix: {reply}");

    let split = dispatch("split-window -h -t %0", 4, &tree, &clients, None);
    assert!(!split.contains("%error"), "{split}");
    let reply = dispatch("pane-info -t %0", 5, &tree, &clients, None);
    let line = body(&reply).join("");
    assert!(
        line.starts_with("%0 @0 ") && !line.ends_with(" 100x30"),
        "a split re-fits the pane: {reply}"
    );

    let reply = dispatch("pane-info -t %99", 6, &tree, &clients, None);
    assert!(reply.contains("%error"), "{reply}");
}

#[test]
fn bare_new_window_targets_the_newest_session_and_errors_without_one() {
    let (tree, clients) = harness();
    // No sessions yet: bare new-window is an error, like tmux's
    // "no current client" refusal.
    let reply = dispatch("new-window", 1, &tree, &clients, None);
    assert!(reply.contains("%error"), "no sessions: {reply}");

    dispatch("new-session -s first", 2, &tree, &clients, None);
    dispatch("new-session -s second", 3, &tree, &clients, None);
    let second = tree.lock().sessions()[1];
    let first = tree.lock().sessions()[0];

    let reply = dispatch("new-window -n bare", 4, &tree, &clients, None);
    assert!(reply.contains("%end"), "bare new-window succeeds: {reply}");
    // The window landed in the most-recently-created session, not the
    // first one.
    assert_eq!(tree.lock().session(second).unwrap().windows.len(), 2);
    assert_eq!(tree.lock().session(first).unwrap().windows.len(), 1);
}

#[test]
fn new_window_dispatch_creates_a_window_and_wires_its_pane() {
    let (tree, clients) = harness();
    let session_reply = dispatch("new-session -s main", 1, &tree, &clients, None);
    assert!(session_reply.contains("%end"), "new-session succeeds");

    let session_id = tree.lock().sessions()[0];
    let reply = dispatch(
        &format!("new-window -t {session_id}"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "new-window succeeds: {reply}");

    let session = tree.lock().session(session_id).unwrap().windows.clone();
    assert_eq!(session.len(), 2, "session now has two windows");
}

#[test]
fn window_lifecycle_dispatch_round_trips() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    dispatch(
        &format!("new-window -t {session_id}"),
        2,
        &tree,
        &clients,
        None,
    );
    let window_id = tree.lock().session(session_id).unwrap().windows[1];

    let select = dispatch(
        &format!("select-window -t {window_id}"),
        3,
        &tree,
        &clients,
        None,
    );
    assert!(select.contains("%end"), "select-window succeeds");
    assert_eq!(tree.lock().session(session_id).unwrap().active, 1);

    let rename = dispatch(
        &format!("rename-window -t {window_id} scratch"),
        4,
        &tree,
        &clients,
        None,
    );
    assert!(rename.contains("%end"), "rename-window succeeds");
    assert_eq!(tree.lock().window(window_id).unwrap().name, "scratch");

    let list_windows = dispatch("list-windows", 5, &tree, &clients, None);
    assert!(list_windows.contains("scratch"));

    let list_sessions = dispatch("list-sessions", 6, &tree, &clients, None);
    assert!(list_sessions.contains("main"));

    let kill = dispatch(
        &format!("kill-window -t {window_id}"),
        7,
        &tree,
        &clients,
        None,
    );
    assert!(kill.contains("%end"), "kill-window succeeds");
    assert!(tree.lock().window(window_id).is_none());
}

/// Collect every broadcast a non-issuing client receives within a bounded
/// window after a dispatch, so lifecycle-notification assertions see the
/// push lines rather than the command's own reply block.
fn drain_broadcasts(rx: &crate::mux::server::ClientRx) -> Vec<String> {
    let mut lines = Vec::new();
    while let Ok(line) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
        lines.push(line);
    }
    lines
}

/// Card 01a0d9e6f012, criterion 1: a client's cell pixel report rides
/// `refresh-client -p` through the control protocol, lands daemon-wide,
/// and reaches the pane terminal's pixel state — what `CSI 14 t`/`16 t`
/// in the pane answer from. A `-C` grid resize afterwards keeps the
/// reported cells (every re-fit re-derives the totals).
#[test]
fn refresh_client_pixel_report_reaches_the_pane_terminal() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane = tree.lock().window(window_id).unwrap().panes()[0];

    dispatch(
        &format!("refresh-client -t {pane} -p 10x20"),
        2,
        &tree,
        &clients,
        None,
    );
    {
        let term = tree.lock().pane(pane).unwrap().terminal();
        let term = term.read();
        assert_eq!(
            term.pixel_size(),
            (800, 480),
            "an 80x24 pane at 10x20 px cells"
        );
        assert_eq!(
            term.cell_dimensions(),
            (10, 20),
            "image cell-span math uses the reported cell size"
        );
    }

    // A later grid resize re-derives the pixel totals from the kept
    // cell report — the attach-and-resize flow par-term runs.
    dispatch(
        &format!("refresh-client -t {pane} -C 120x40 -p 10x20"),
        3,
        &tree,
        &clients,
        None,
    );
    let term = tree.lock().pane(pane).unwrap().terminal();
    let term = term.read();
    assert_eq!(
        term.pixel_size(),
        (1200, 800),
        "a 120x40 grid at the kept 10x20 px cells"
    );
}

#[test]
fn mutating_dispatches_broadcast_lifecycle_notifications_to_other_clients() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let first = tree.lock().window(window_id).unwrap().panes()[0];
    // A second, non-issuing client: everything it sees is a broadcast.
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    // new-window broadcasts %window-add naming the new window.
    dispatch(
        &format!("new-window -t {session_id} -n logs"),
        2,
        &tree,
        &clients,
        None,
    );
    let second_window = tree.lock().session(session_id).unwrap().windows[1];
    let lines = drain_broadcasts(&rx);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("%window-add") && l.contains(&second_window.to_string())),
        "new-window must broadcast %window-add naming it: {lines:?}"
    );

    // rename-window broadcasts %window-renamed with the new name.
    dispatch(
        &format!("rename-window -t {window_id} scratch"),
        3,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%window-renamed")
            && l.contains(&window_id.to_string())
            && l.contains("scratch")),
        "rename-window must broadcast %window-renamed: {lines:?}"
    );

    // split-window focuses the new pane; select-pane moves focus back.
    dispatch(
        &format!("split-window -t {first} -h"),
        4,
        &tree,
        &clients,
        None,
    );
    let _ = drain_broadcasts(&rx);
    dispatch(&format!("select-pane -t {first}"), 5, &tree, &clients, None);
    let lines = drain_broadcasts(&rx);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("%window-pane-changed") && l.contains(&first.to_string())),
        "select-pane must broadcast %window-pane-changed: {lines:?}"
    );

    // kill-pane changes geometry (and focus, since the active pane died).
    let second_pane = tree.lock().window(window_id).unwrap().panes()[1];
    dispatch(
        &format!("kill-pane -t {second_pane}"),
        6,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%layout-change")),
        "kill-pane must broadcast %layout-change: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("%window-pane-changed")),
        "kill-pane of the active pane must broadcast %window-pane-changed: {lines:?}"
    );

    // kill-window broadcasts %window-close naming the window.
    dispatch(
        &format!("kill-window -t {second_window}"),
        7,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("%window-close") && l.contains(&second_window.to_string())),
        "kill-window must broadcast %window-close naming it: {lines:?}"
    );
    // The session survives (its first window remains), so the set of
    // sessions did NOT change — the kill above must not have sent
    // %sessions-changed either.
    assert!(
        !lines.iter().any(|l| l.starts_with("%sessions-changed")),
        "a surviving session is not a session-set change: {lines:?}"
    );
}

/// Card 01a0d9b47b26: a client must learn its session is gone through a
/// defined line, not infer it from an empty tab set. tmux's cue is the
/// argument-less `%sessions-changed`, on both the create and destroy
/// sides of the session set.
#[test]
fn session_set_changes_broadcast_sessions_changed() {
    let (tree, clients) = quiet_harness();

    // An observer client: everything it sees is a broadcast.
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    // Create side: new-session lands in the observer's channel.
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%sessions-changed")),
        "new-session must broadcast %sessions-changed: {lines:?}"
    );

    // Destroy side: kill-window of the session's last window cascades to
    // the session, and the client learns it after the window-close line.
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    dispatch(
        &format!("kill-window -t {window_id}"),
        2,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    let close = lines
        .iter()
        .position(|l| l.starts_with("%window-close"))
        .expect("%window-close precedes the session cue");
    let changed = lines
        .iter()
        .position(|l| l.starts_with("%sessions-changed"))
        .expect("the emptied session must broadcast %sessions-changed");
    assert!(
        close < changed,
        "%window-close names the window first, %sessions-changed follows: {lines:?}"
    );
}

/// `show-notification` replies empty and broadcasts one `%notification`
/// line every client receives, the title and body base64-encoded.
#[test]
fn show_notification_broadcasts_to_every_client() {
    let (tree, clients) = quiet_harness();
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));
    let reply = dispatch(
        "show-notification -b 'see the log' build failed",
        1,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end 1"), "{reply}");
    let lines = drain_broadcasts(&rx);
    assert_eq!(
        lines,
        vec!["%notification YnVpbGQgZmFpbGVk body=c2VlIHRoZSBsb2c=\n".to_string()]
    );
}

/// The kill-pane cascade sends the same cue: a session emptied through
/// its last pane is still a session-set change.
#[test]
fn a_kill_pane_that_empties_the_session_broadcasts_sessions_changed() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));
    dispatch(&format!("kill-pane -t {pane_id}"), 2, &tree, &clients, None);
    let lines = drain_broadcasts(&rx);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("%window-close") && l.contains(&window_id.to_string())),
        "the emptied window closes first: {lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("%sessions-changed")),
        "kill-pane's cascade to the session must broadcast %sessions-changed: {lines:?}"
    );
    assert!(tree.lock().session(session_id).is_none());
}

/// rename-session and kill-session (card 01a0ea74ec2e): the rename
/// broadcasts %session-renamed with the new name; the kill closes every
/// window in the session before the %sessions-changed cue.
#[test]
fn rename_and_kill_session_broadcast_their_notifications() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    dispatch(
        &format!("new-window -t {session_id} -n logs"),
        2,
        &tree,
        &clients,
        None,
    );
    let windows = tree.lock().session(session_id).unwrap().windows.clone();

    // An observer client registered before the mutations: everything it
    // sees is a broadcast.
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    dispatch(
        &format!("rename-session -t {session_id} 'Renamed Main'"),
        3,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%session-renamed")
            && l.contains(&session_id.to_string())
            && l.contains("Renamed Main")),
        "rename-session must broadcast %session-renamed with the new name: {lines:?}"
    );
    assert_eq!(
        tree.lock().session(session_id).unwrap().name,
        "Renamed Main",
        "the tree keeps the new name for future spawns"
    );

    dispatch(
        &format!("kill-session -t {session_id}"),
        4,
        &tree,
        &clients,
        None,
    );
    let lines = drain_broadcasts(&rx);
    for window in &windows {
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("%window-close") && l.contains(&window.to_string())),
            "kill-session must broadcast %window-close for {window}: {lines:?}"
        );
    }
    let close = lines
        .iter()
        .position(|l| l.starts_with("%window-close"))
        .expect("the killed windows close first");
    let changed = lines
        .iter()
        .position(|l| l.starts_with("%sessions-changed"))
        .expect("kill-session must broadcast %sessions-changed");
    assert!(
        close < changed,
        "%window-close lines precede %sessions-changed: {lines:?}"
    );
    assert!(
        tree.lock().session(session_id).is_none(),
        "the session is gone from the tree"
    );
    assert!(
        tree.lock().sessions().is_empty(),
        "kill-session leaves no orphaned windows or sessions behind"
    );
}

#[test]
fn new_session_broadcasts_window_add_and_notifies_the_issuer() {
    let (tree, clients) = harness();
    // The issuing client is NOT in the broadcast set: its channel receives
    // only what dispatch directs to it specifically.
    let (issuer_tx, issuer_rx) = client_channel();
    dispatch_issued(
        "new-session -s main",
        1,
        &tree,
        &clients,
        None,
        Some(&issuer_tx),
    );
    let lines = drain_broadcasts(&issuer_rx);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("%session-changed") && l.contains("main")),
        "the issuing client must be told %session-changed: {lines:?}"
    );
    // The broadcast set (no other clients here) separately receives
    // %window-add for the session's initial window; that half is covered
    // by mutating_dispatches_broadcast_lifecycle_notifications_to_other_clients.
}

#[test]
fn window_commands_report_an_error_block_for_an_unknown_target() {
    let (tree, clients) = harness();
    let reply = dispatch("select-window -t @999", 1, &tree, &clients, None);
    assert!(
        reply.contains("%error"),
        "unknown window is an error: {reply}"
    );
}

#[test]
fn split_window_dispatch_splits_and_broadcasts_a_layout_change() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    // A second client observes the broadcast.
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    let reply = dispatch(
        &format!("split-window -t {pane_id} -h -p 25"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "split-window succeeds: {reply}");

    // The pane behind new-session is an interactive shell (harness uses
    // ShellPaneFactory, not SilentPaneFactory), so its banner can
    // broadcast a %output before the %layout-change lands — poll for the
    // layout change instead of asserting the FIRST notification is it
    // (single-shot recv raced cmd.exe's banner on Windows, run 36051903299).
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut notification = String::from("<no notification>");
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(msg) if msg.contains("%layout-change") => {
                notification = msg;
                break;
            }
            Ok(msg) => notification = msg,
            Err(_) => break,
        }
    }
    assert!(
        notification.contains("%layout-change"),
        "notification: {notification}"
    );
    assert!(
        notification.contains(&window_id.to_string()),
        "names the mutated window: {notification}"
    );

    // The split geometry is real: -p 25 gives the new pane 20 of 80 cols.
    let geo = {
        let guard = tree.lock();
        let window = guard.window(window_id).unwrap();
        window
            .layout
            .geometry(0, 0, window.cols as usize, window.rows as usize)
    };
    let widths: Vec<_> = geo.iter().map(|g| (g.pane, g.width)).collect();
    assert!(
        widths.contains(&(pane_id, 60)),
        "target keeps 60 cols: {widths:?}"
    );
    assert!(
        widths.iter().any(|&(_, width)| width == 20),
        "new pane gets 20 cols: {widths:?}"
    );
}

#[test]
fn pane_commands_dispatch_through_the_tree() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let first = tree.lock().window(window_id).unwrap().panes()[0];

    // Side by side, so the -R resize below moves the shared divider.
    let split = dispatch(
        &format!("split-window -t {first} -h"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(split.contains("%end"), "split-window succeeds: {split}");
    // The reply body carries the new pane id — a client needs it to
    // address the pane it just created.
    let second = tree.lock().window(window_id).unwrap().panes()[1];
    assert!(
        split.contains(&second.to_string()),
        "reply names the new pane: {split}"
    );

    let select = dispatch(&format!("select-pane -t {first}"), 3, &tree, &clients, None);
    assert!(select.contains("%end"), "select-pane succeeds: {select}");
    assert_eq!(tree.lock().window(window_id).unwrap().active, first);

    let resize = dispatch(
        &format!("resize-pane -t {first} -R 10"),
        4,
        &tree,
        &clients,
        None,
    );
    assert!(resize.contains("%end"), "resize-pane succeeds: {resize}");

    let swap = dispatch(
        &format!("swap-pane -t {first} -s {second}"),
        5,
        &tree,
        &clients,
        None,
    );
    assert!(swap.contains("%end"), "swap-pane succeeds: {swap}");
    assert_eq!(
        tree.lock().window(window_id).unwrap().panes(),
        vec![second, first],
        "the panes traded positions"
    );
}

#[test]
fn pane_commands_report_an_error_block_for_unknown_panes() {
    let (tree, clients) = harness();
    for command in [
        "split-window -t %999",
        "select-pane -t %999",
        "resize-pane -t %999 -R",
        "resize-pane -t %999 -x 40",
        "swap-pane -t %999 -s %998",
    ] {
        let reply = dispatch(command, 1, &tree, &clients, None);
        assert!(reply.contains("%error"), "{command} is an error: {reply}");
    }
}

#[test]
fn resize_pane_absolute_dispatches_and_tracks_the_terminals() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let first = tree.lock().window(window_id).unwrap().panes()[0];
    let split = dispatch(
        &format!("split-window -t {first} -h"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(split.contains("%end"));
    let second = tree.lock().window(window_id).unwrap().panes()[1];

    // A second client observes the size-driven re-layout.
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    let reply = dispatch(
        &format!("resize-pane -t {first} -x 25"),
        3,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "absolute resize succeeds: {reply}");

    // A resized pane's shell gets SIGWINCH and (bash under ConPTY)
    // emits a DECXCPR query whose %output can beat the %layout-change
    // to this observer — poll for the layout change instead of
    // asserting the FIRST notification is it (QA-143; same shape the
    // split-window test at the banner race hit, run 36051903299).
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut notification = String::from("<no notification>");
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(msg) if msg.contains("%layout-change") => {
                notification = msg;
                break;
            }
            Ok(msg) => notification = msg,
            Err(_) => break,
        }
    }
    assert!(
        notification.contains("%layout-change"),
        "notification: {notification}"
    );

    let size_of = |pane| tree.lock().pane(pane).unwrap().terminal().read().size();
    assert_eq!(size_of(first), (25, 24));
    assert_eq!(
        size_of(second),
        (55, 24),
        "the sibling absorbs the difference on the wire too"
    );
}

#[test]
fn refresh_client_size_report_resizes_the_window_and_broadcasts() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    let reply = dispatch(
        &format!("refresh-client -t {pane_id} -C 120x40"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "-C report succeeds: {reply}");

    // Same drain as the resize test: the re-fitted pane's shell can
    // race a %output past the %layout-change after its SIGWINCH.
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut notification = String::from("<no notification>");
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
            Ok(msg) if msg.contains("%layout-change") => {
                notification = msg;
                break;
            }
            Ok(msg) => notification = msg,
            Err(_) => break,
        }
    }
    assert!(
        notification.contains("%layout-change") && notification.contains("120x40"),
        "the broadcast carries the new geometry: {notification}"
    );

    let guard = tree.lock();
    let window = guard.window(window_id).unwrap();
    assert_eq!((window.cols, window.rows), (120, 40));
    assert_eq!(
        guard.pane(pane_id).unwrap().terminal().read().size(),
        (120, 40),
        "the pane terminal was re-fitted"
    );
}

#[test]
fn refresh_client_size_report_rejects_an_unknown_pane() {
    let (tree, clients) = harness();
    let reply = dispatch("refresh-client -t %999 -C 120x40", 1, &tree, &clients, None);
    assert!(reply.contains("%error"));
}

#[test]
fn capture_pane_reports_the_pane_screen() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    // A freshly spawned pane's screen is empty until the shell writes a
    // prompt; assert the reply is well-formed rather than racing that.
    let reply = dispatch(
        &format!("capture-pane -t {pane_id} -p"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "capture-pane succeeds: {reply}");
}

#[test]
fn capture_pane_rejects_an_unknown_pane() {
    let (tree, clients) = harness();
    let reply = dispatch("capture-pane -t %999 -p", 1, &tree, &clients, None);
    assert!(reply.contains("%error"));
}

#[test]
fn capture_range_slices_history_with_tmux_negative_offsets() {
    // export_scrollback emits newest-first: h1 is the oldest history
    // line, h3 the newest (the line directly above a two-line screen).
    let out = capture_range("h3\nh2\nh1\n", "s1\ns2", Some(-2), Some(-1));
    assert_eq!(out, "h2\nh3");
}

#[test]
fn capture_range_positive_offsets_address_screen_lines() {
    let out = capture_range("h3\nh2\nh1\n", "s1\ns2", Some(0), Some(1));
    assert_eq!(out, "s1\ns2");
}

#[test]
fn capture_range_start_only_defaults_end_to_the_screen_bottom() {
    let out = capture_range("h3\nh2\nh1\n", "s1\ns2", Some(-3), None);
    assert_eq!(out, "h1\nh2\nh3\ns1\ns2");
}

#[test]
fn capture_range_end_only_defaults_start_to_the_first_screen_line() {
    let out = capture_range("h3\nh2\nh1\n", "s1\ns2", None, Some(0));
    assert_eq!(out, "s1");
}

#[test]
fn capture_range_clamps_offsets_beyond_the_buffer() {
    let out = capture_range("h1\n", "s1\ns2", Some(-99), Some(99));
    assert_eq!(out, "h1\ns1\ns2");
}

/// PM-037: the `-S -` / `-E -` spellings parse to the extreme offsets,
/// which must span all of history through the end of the screen.
#[test]
fn capture_range_extreme_offsets_span_history_and_screen() {
    let out = capture_range("h2\nh1\n", "s1\ns2", Some(i64::MIN), Some(i64::MAX));
    assert_eq!(out, "h1\nh2\ns1\ns2");
}

#[test]
fn capture_range_returns_empty_for_a_reversed_range() {
    let out = capture_range("h2\nh1\n", "s1", Some(1), Some(-1));
    assert_eq!(out, "");
}

#[test]
fn capture_pane_s_and_e_return_the_requested_line_range() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    // Thirty lines on a 24-row pane: L01..L06 scroll into history and
    // L07..L30 stay visible. No trailing newline, so L30 holds the last
    // row and nothing scrolls past it.
    let payload = (1..=30)
        .map(|n| format!("L{n:02}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    tree.lock()
        .pane_mut(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(payload.as_bytes());

    let reply = dispatch(
        &format!("capture-pane -t {pane_id} -p -S -2 -E -1"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "capture succeeds: {reply}");
    assert!(
        reply.contains("L05"),
        "second-to-last history line: {reply}"
    );
    assert!(reply.contains("L06"), "last history line: {reply}");
    assert!(
        !reply.contains("L04"),
        "-S -2 starts at the second history line back: {reply}"
    );
    assert!(
        !reply.contains("L07"),
        "-E -1 ends above the visible screen: {reply}"
    );
}

#[test]
fn capture_pane_e_returns_sgr_rows_and_plain_stays_plain() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(window_id).unwrap().panes()[0];

    // Styled content at a known position: a bold, blue-background tag
    // on row 2 and plain text on row 4.
    let payload = b"\x1b[2;3H\x1b[1;44mTAG\x1b[0m\x1b[4;1Hplain";
    tree.lock()
        .pane_mut(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(payload);

    let plain = dispatch(
        &format!("capture-pane -t {pane_id} -p"),
        2,
        &tree,
        &clients,
        None,
    );
    let escaped = dispatch(
        &format!("capture-pane -t {pane_id} -p -e"),
        3,
        &tree,
        &clients,
        None,
    );
    assert!(plain.contains("%end"), "plain capture succeeds: {plain}");
    assert!(escaped.contains("%end"), "-e capture succeeds: {escaped}");

    // Without -e the reply stays the pre--e capture: the pane's
    // logical lines, no ESC byte.
    let expected = tree
        .lock()
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .content();
    assert!(
        plain.contains("TAG") && plain.contains("plain"),
        "plain capture carries the text: {plain}"
    );
    assert!(
        plain.contains(&expected),
        "plain capture is content(): {plain:?} vs {expected:?}"
    );
    assert!(
        !plain.contains('\x1b'),
        "plain capture carries no ESC byte: {plain:?}"
    );

    // With -e the styled row carries its SGR run inline (reset, fg —
    // default White omitted — bg, per push_sgr_style's fixed order)
    // and a reset before the line break; the unstyled row stays
    // plain text.
    assert!(
        escaped.contains("\x1b[0;44;1") && escaped.contains("TAG\x1b[0m\n"),
        "-e capture carries the styled run inline, reset before the \
         line break: {escaped:?}"
    );
    assert!(
        escaped.contains("plain\n"),
        "-e capture keeps the unstyled row plain: {escaped:?}"
    );
}

#[test]
fn buffer_round_trips_through_set_and_show() {
    let (tree, clients) = harness();
    let empty = dispatch("show-buffer", 1, &tree, &clients, None);
    assert!(empty.contains("%error"), "no buffer yet: {empty}");

    let set = dispatch("set-buffer hello world", 2, &tree, &clients, None);
    assert!(set.contains("%end"), "set-buffer succeeds");

    let show = dispatch("show-buffer", 3, &tree, &clients, None);
    assert!(show.contains("hello world"), "show-buffer: {show}");
}

#[test]
fn set_buffer_quoted_payload_round_trips() {
    let (tree, clients) = harness();
    let set = dispatch(
        "set-buffer 'it'\\''s \"doubly\" quoted'",
        1,
        &tree,
        &clients,
        None,
    );
    assert!(set.contains("%end"), "quoted set-buffer succeeds: {set}");

    let show = dispatch("show-buffer", 2, &tree, &clients, None);
    assert!(
        show.contains("it's \"doubly\" quoted"),
        "quotes stripped, not stored: {show}"
    );
}

#[test]
fn set_buffer_hex_payload_is_byte_exact() {
    let (tree, clients) = harness();
    // "a\nb\n" — the trailing newline is exactly what the reply-block
    // format cannot express, so assert on the STORED content through
    // the tree rather than show-buffer.
    let set = dispatch("set-buffer -H 61 0a 62 0a", 1, &tree, &clients, None);
    assert!(set.contains("%end"), "hex set-buffer succeeds: {set}");

    let stored = tree.lock().get_buffer("default").map(str::to_string);
    assert_eq!(stored.as_deref(), Some("a\nb\n"), "stored byte-exact");
}

#[test]
fn set_buffer_hex_payload_rejects_garbage() {
    let (tree, clients) = harness();
    let bad = dispatch("set-buffer -H zz", 1, &tree, &clients, None);
    assert!(bad.contains("%error"), "invalid hex is an error: {bad}");
    let none = dispatch("set-buffer -H", 1, &tree, &clients, None);
    assert!(
        none.contains("%error"),
        "missing payload is an error: {none}"
    );
}

#[test]
fn paste_buffer_writes_the_buffer_to_the_target_pane() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let pane_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(pane_id).unwrap().panes()[0];

    dispatch("set-buffer echo par-mux-paste", 2, &tree, &clients, None);
    let reply = dispatch(
        &format!("paste-buffer -t {pane_id}"),
        3,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%end"), "paste-buffer succeeds: {reply}");
}

#[test]
fn paste_buffer_rejects_an_unknown_pane() {
    let (tree, clients) = harness();
    dispatch("set-buffer hi", 1, &tree, &clients, None);
    let reply = dispatch("paste-buffer -t %999", 2, &tree, &clients, None);
    assert!(reply.contains("%error"));
}

#[test]
fn paste_buffer_with_no_stored_buffer_is_an_error() {
    let (tree, clients) = harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let pane_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane_id = tree.lock().window(pane_id).unwrap().panes()[0];

    let reply = dispatch(
        &format!("paste-buffer -t {pane_id}"),
        2,
        &tree,
        &clients,
        None,
    );
    assert!(reply.contains("%error"), "no buffer set: {reply}");
}

#[test]
fn mutating_dispatch_saves_state_and_read_only_dispatch_does_not() {
    let (tree, clients) = quiet_harness();
    let dir = temp_dir();
    let target = dir.path().join("state.json");

    let (tx, exit, worker) =
        spawn_persist_worker(target.clone(), Default::default()).expect("worker");

    dispatch("list-sessions", 1, &tree, &clients, Some(&tx));
    assert!(
        !target.exists(),
        "a read-only dispatch must not touch the state file"
    );

    let created = dispatch("new-session -s main", 2, &tree, &clients, Some(&tx));
    assert!(!reply_is_error(&created), "new-session failed: {created}");
    // The worker writes off the dispatch path, so poll for the landing
    // rather than asserting synchronously (the wait_until shape). The
    // ceiling only catches a worker that never writes.
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while !target.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        target.exists(),
        "a mutating dispatch saves the state file within {:?}",
        crate::mux::test_wait::CEILING
    );

    match crate::mux::persist::load_or_quarantine(&target) {
        crate::mux::persist::Loaded::State(state) => {
            assert_eq!(state.format_version, crate::mux::persist::FORMAT_VERSION);
            assert_eq!(state.sessions.len(), 1);
            assert_eq!(state.sessions[0].name, "main");
        }
        other => panic!("expected a readable state file, got {other:?}"),
    }

    // The exit signal is the worker's exit while senders are still held.
    let _ = exit.send(());
    let _ = worker.join();
}

/// A burst of queued states must coalesce: fewer writes than states,
/// and the last state written is the newest one sent.
#[test]
fn persist_worker_coalesces_a_burst_to_the_newest_state() {
    let (tx, rx) = crossbeam_channel::unbounded::<(u64, SaveOrigin, PersistState)>();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let last_seen = Arc::new(Mutex::new(None::<u64>));

    let write_count = Arc::clone(&writes);
    let seen = Arc::clone(&last_seen);
    let worker = std::thread::spawn(move || {
        persist_worker_loop(
            rx,
            exit_rx,
            Path::new("/nonexistent-par-mux-coalescing-test"),
            |_origin: SaveOrigin, state: PersistState, _path| {
                write_count.fetch_add(1, Ordering::Relaxed);
                *seen.lock() = Some(state.saved_at_unix_ms);
                Ok(())
            },
            || {},
        )
    });

    // Hand-constructed states with distinct capture stamps; the worker
    // cannot keep up with 50 in-flight sends, so writes < sends.
    let burst: u64 = 50;
    for stamp in 1..=burst {
        let state = PersistState {
            workspaces: Vec::new(),
            active_workspace: None,
            format_version: crate::mux::persist::FORMAT_VERSION,
            saved_at_unix_ms: stamp,
            next_ids: (0, 0, 0, 0),
            sessions: Vec::new(),
            buffers: std::collections::HashMap::new(),
            persist_nonce: None,
        };
        tx.send((stamp, SaveOrigin::Command, state))
            .expect("worker owns the receiver");
    }
    drop(tx);
    drop(exit_tx);
    worker.join().expect("worker exits when the channel closes");
    assert!(
        (writes.load(Ordering::Relaxed) as u64) < burst,
        "a burst of {burst} states coalesced to {} writes",
        writes.load(Ordering::Relaxed)
    );
    assert_eq!(
        last_seen.lock().as_ref().copied(),
        Some(burst),
        "the newest state is the one written"
    );
}

/// Every written state is released once the write is over. A large state is
/// the biggest thing the daemon holds between saves, and its pages only go
/// back to the system when the worker hands them over after dropping it.
#[test]
fn persist_worker_releases_each_state_after_its_write() {
    let (tx, rx) = crossbeam_channel::unbounded::<(u64, SaveOrigin, PersistState)>();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let write_count = Arc::clone(&writes);
    let release_count = Arc::clone(&releases);
    let worker = std::thread::spawn(move || {
        persist_worker_loop(
            rx,
            exit_rx,
            Path::new("/nonexistent-par-mux-release-test"),
            |_origin: SaveOrigin, _state: PersistState, _path| {
                write_count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            || {
                release_count.fetch_add(1, Ordering::Relaxed);
            },
        )
    });

    for stamp in 1..=3 {
        let state = PersistState {
            workspaces: Vec::new(),
            active_workspace: None,
            format_version: crate::mux::persist::FORMAT_VERSION,
            saved_at_unix_ms: stamp,
            next_ids: (0, 0, 0, 0),
            sessions: Vec::new(),
            buffers: std::collections::HashMap::new(),
            persist_nonce: None,
        };
        tx.send((stamp, SaveOrigin::Command, state))
            .expect("worker owns the receiver");
        // The worker merges states that queue behind each other, so the next
        // one goes out only after this one was written.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while writes.load(Ordering::Relaxed) < stamp as usize {
            assert!(
                std::time::Instant::now() < deadline,
                "state {stamp} is written"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    drop(tx);
    drop(exit_tx);
    worker.join().expect("worker exits when the channel closes");
    let writes = writes.load(Ordering::Relaxed);
    assert_eq!(writes, 3, "one write per spaced state");
    assert_eq!(releases.load(Ordering::Relaxed), writes);
}

/// Criterion 5 (card 01a17f4438, the load-tolerance rule): a failed save
/// never stops the worker — it logs and keeps receiving, so the next
/// mutation's save lands. A daemon under heavy host load must not die
/// because one save hit a stall.
#[test]
fn persist_worker_survives_a_failed_write_and_completes_the_next() {
    let (tx, rx) = crossbeam_channel::unbounded::<(u64, SaveOrigin, PersistState)>();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ok_writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let attempts_cell = Arc::clone(&attempts);
    let ok_cell = Arc::clone(&ok_writes);
    let worker = std::thread::spawn(move || {
        persist_worker_loop(
            rx,
            exit_rx,
            Path::new("/nonexistent-par-mux-worker-test"),
            move |_origin: SaveOrigin, state: PersistState, _path| {
                let attempt = attempts_cell.fetch_add(1, Ordering::Relaxed);
                if attempt == 0 {
                    return Err(crate::mux::persist::PersistError::Io(
                        std::io::Error::other("the load-stall save that failed once"),
                    ));
                }
                ok_cell.fetch_add(1, Ordering::Relaxed);
                assert_eq!(state.saved_at_unix_ms, 2, "the retried save is the newest");
                Ok(())
            },
            || {},
        )
    });

    // The sends must land in SEPARATE coalescing windows: a burst would
    // collapse to the newest state and never exercise the failure arm.
    let state = |stamp: u64| PersistState {
        workspaces: Vec::new(),
        active_workspace: None,
        format_version: crate::mux::persist::FORMAT_VERSION,
        saved_at_unix_ms: stamp,
        next_ids: (0, 0, 0, 0),
        sessions: Vec::new(),
        buffers: std::collections::HashMap::new(),
        persist_nonce: None,
    };
    tx.send((1, SaveOrigin::Command, state(1)))
        .expect("worker owns the receiver");
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while attempts.load(Ordering::Relaxed) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        attempts.load(Ordering::Relaxed),
        1,
        "the first (failing) save ran before the second send"
    );
    tx.send((2, SaveOrigin::Command, state(2)))
        .expect("worker owns the receiver");
    drop(tx);
    drop(exit_tx);
    worker.join().expect("the worker outlives the failed write");
    assert_eq!(attempts.load(Ordering::Relaxed), 2, "both saves attempted");
    assert_eq!(ok_writes.load(Ordering::Relaxed), 1, "the second landed");
}

/// Criterion 5 (card 01a17f4438, load tolerance): the exit-when-empty
/// clock cannot run while its read is stalled. The tree mutex is held
/// past the whole grace while a session exists — a load-starved tick
/// cannot even read the tree — and when the stall lifts, the verdict
/// still requires the FULL grace of CONTINUED emptiness. A stalled read
/// alone never hands the loop an Empty verdict.
#[test]
fn exit_when_empty_clock_does_not_run_under_a_stalled_read() {
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        crate::mux::pane::ShellPaneFactory::default(),
    ))));
    let session = tree.lock().new_session("keepalive", 80, 24).unwrap();
    let exit_request: Arc<Mutex<Option<LoopExit>>> = Arc::new(Mutex::new(None));
    let shutdown = ShutdownSignal::new().expect("a wake pipe");
    let handles = CadenceHandles {
        tree: Arc::clone(&tree),
        clients: Arc::new(Mutex::new(Vec::new())),
        engine: crate::mux::scrape::ScrapeEngine::bundled(),
        shutdown: shutdown.clone(),
        config: Some(Arc::new(Mutex::new(
            crate::mux::config::EffectiveConfig::default(),
        ))),
        persist_tx: None,
        output_epoch: Arc::default(),
        exit_request: Arc::clone(&exit_request),
        persisting: true,
        reap_interval: REAP_INTERVAL,
        scrape_backstop: SCRAPE_BACKSTOP,
        clock: crate::mux::background::clock(),
        idle: Arc::default(),
    };
    let worker = std::thread::spawn(move || run_cadence_loop(&handles));

    // The stall: hold the tree mutex past the whole grace while the tree
    // is NON-empty — the cadence tick cannot read, so it cannot observe
    // emptiness at all, let alone hold a verdict open.
    {
        let _held = tree.lock();
        std::thread::sleep(2 * EXIT_EMPTY_GRACE);
    }
    assert!(
        exit_request.lock().is_none(),
        "a stalled read must not record an empty_since, let alone a verdict"
    );
    assert!(!worker.is_finished(), "the cadence loop survives the stall");

    // The control: real, CONTINUED emptiness still fires the verdict —
    // after the grace, not because of the stall.
    tree.lock().kill_session(session).unwrap();
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while exit_request.lock().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        *exit_request.lock(),
        Some(LoopExit::Empty),
        "genuine continued emptiness fires the verdict after the grace"
    );

    shutdown.request();
    worker.join().expect("the loop exits on the request");
}

/// The queue allocates lazily, so the item bound is policed by length: a
/// client holding `CLIENT_QUEUE_MAX_ITEMS` undelivered items is evicted even
/// when each item is far too small for the byte budget to bind. Also pins
/// that an idle client's queue costs nothing up front (a bounded std
/// channel of this size reserved 16 MiB per connection).
#[test]
fn a_client_at_the_item_bound_is_evicted_by_length() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let (tx, _rx) = client_channel();
    let evicted = Arc::new(AtomicBool::new(false));
    clients.lock().push((
        1,
        tx.clone(),
        Arc::new(AtomicUsize::new(0)),
        Arc::clone(&evicted),
        ConnectionAbort::none(),
        true,
    ));
    for _ in 0..CLIENT_QUEUE_MAX_ITEMS {
        tx.send(String::new()).expect("queue accepts");
    }
    assert_eq!(clients.lock().len(), 1, "at the bound but not past it");
    push_to_clients(&clients, "x".to_string());
    assert!(clients.lock().is_empty(), "the full queue was evicted");
    assert!(evicted.load(Ordering::Relaxed));
}

/// ARC-011, byte-budgeted: a client whose queue exceeds the byte budget
/// (it stopped reading the socket) is evicted from the broadcast set,
/// while a draining sibling still receives every line pushed past the
/// eviction.
#[test]
fn a_stalled_client_is_evicted_and_a_draining_sibling_keeps_every_line() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));

    // The stalled client: registered, never drained. ~8 KiB lines, so the
    // byte budget crosses on the ~CLIENT_QUEUE_BYTES / 8 KiB-th push.
    let (stalled_tx, _stalled_rx) = client_channel();
    let stalled_flag = Arc::new(AtomicBool::new(false));
    clients.lock().push((
        1,
        stalled_tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::clone(&stalled_flag),
        ConnectionAbort::none(),
        true,
    ));
    // The sibling: drains as lines arrive, like a healthy reader thread.
    // The counter here is the writer's half in production, so the drain
    // subtracts the line's bytes the way spawn_writer would (clamped,
    // since replies are uncounted).
    let (sibling_tx, sibling_rx) = client_channel();
    let sibling_queued = Arc::new(AtomicUsize::new(0));
    clients.lock().push((
        2,
        sibling_tx,
        Arc::clone(&sibling_queued),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    let mut pushed = 0usize;
    let mut received = Vec::new();
    while clients.lock().iter().any(|(id, ..)| *id == 1) {
        push_to_clients(&clients, format!("line-{pushed}-{}", "x".repeat(8 * 1024)));
        pushed += 1;
        while let Ok(line) = sibling_rx.try_recv() {
            let drained = line.len();
            received.push(line);
            let current = sibling_queued.load(Ordering::Relaxed);
            if current > 0 {
                if drained >= current {
                    sibling_queued.store(0, Ordering::Relaxed);
                } else {
                    sibling_queued.fetch_sub(drained, Ordering::Relaxed);
                }
            }
        }
    }

    assert!(
        pushed >= CLIENT_QUEUE_BYTES / (8 * 1024 + 16),
        "{pushed} pushes of ~8 KiB lines crossed the budget"
    );
    assert_eq!(
        clients.lock().len(),
        1,
        "the stalled client was evicted; the draining sibling remains"
    );
    assert!(
        stalled_flag.load(Ordering::Relaxed),
        "eviction raised the flag the connection threads tear down on"
    );
    while let Ok(line) = sibling_rx.try_recv() {
        received.push(line);
    }
    assert_eq!(
        received.len(),
        pushed,
        "the sibling saw every line, including the one that evicted the stalled client"
    );
    assert!(
        received.first().is_some_and(|l| l.starts_with("line-0-")),
        "the first pushed line arrived first"
    );
    let last = format!("line-{}-", pushed - 1);
    assert!(
        received.last().is_some_and(|l| l.starts_with(&last)),
        "the last received line is the evicting push"
    );
}

/// Card 01a0d9b47dae7751a6c7e5a4a900be6e: eviction is by queue budget
/// only — intended (ARC-011's memory bound; see MUX.md's broadcast
/// eviction paragraph), and deliberately unlike tmux, which evicts a
/// control client by output age (300 s) while buffering without bound.
/// This pins the consequence of the budget policy: a client draining
/// continuously but slower than the producer — healthy, just slow — is
/// evicted once its backlog's BYTES pass the budget, losing the queued
/// tail. An age-based policy replaces this test with a
/// drains-slowly-survives one.
#[test]
fn a_slow_draining_client_is_evicted_once_its_backlog_passes_the_cap() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = client_channel();
    let flag = Arc::new(AtomicBool::new(false));
    clients.lock().push((
        7,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::clone(&flag),
        ConnectionAbort::none(),
        true,
    ));

    // Drains exactly one line per two pushes — continuously, but at
    // half the producer's rate, so the backlog grows ~0.5 lines per
    // push and its bytes pass the budget mid-burst. 1 KiB lines keep
    // the push count sane: with half the pushes retained, the backlog
    // grows ~512 B per push and crosses CLIENT_QUEUE_BYTES about two
    // burst-thirds in.
    let filler = "x".repeat(1024);
    let burst = CLIENT_QUEUE_BYTES / 1024 * 4;
    let mut drained = 0;
    for n in 0..burst {
        push_to_clients(&clients, format!("line-{n}-{filler}"));
        if n % 2 == 0 && rx.try_recv().is_ok() {
            drained += 1;
        }
    }
    // After eviction the sender is gone; the queue's remaining backlog
    // still drains, so `drained` settles just past the eviction point.
    while rx.try_recv().is_ok() {
        drained += 1;
    }

    assert!(
        flag.load(Ordering::Relaxed),
        "the slow drainer was evicted once its backlog passed the cap"
    );
    assert!(
        clients.lock().is_empty(),
        "the evicted client is no longer registered"
    );
    assert!(
        drained > CLIENT_QUEUE_BYTES / 2048 && drained < burst,
        "drained {drained} of {burst} — continuous but half-rate, evicted mid-burst"
    );
}

/// ARC-008: once the summed queue byte counters cross the aggregate
/// bound, the push evicts the client holding the deepest queue — the
/// stalled one — while its live siblings keep every line, including the
/// evicting push.
#[test]
fn the_aggregate_cap_evicts_the_deepest_queue() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let mut channels = Vec::new();
    let mib = 1024 * 1024;
    let counts = [(1u64, 7 * mib), (2, 6 * mib), (3, 4 * mib)];
    let mut flags = Vec::new();
    let mut counters = Vec::new();
    for (id, queued) in counts {
        let (tx, rx) = client_channel();
        let flag = Arc::new(AtomicBool::new(false));
        let counter = Arc::new(AtomicUsize::new(queued));
        clients.lock().push((
            id,
            tx,
            Arc::clone(&counter),
            Arc::clone(&flag),
            ConnectionAbort::none(),
            true,
        ));
        channels.push((id, rx));
        flags.push((id, flag));
        counters.push((id, counter));
    }

    let line = "the-evicting-line".to_string();
    push_to_clients(&clients, line.clone());

    assert_eq!(
        clients.lock().len(),
        2,
        "the deepest queue (client 1) was evicted; its siblings remain"
    );
    let evicted_flag = flags.iter().find(|(id, _)| *id == 1).unwrap().1.clone();
    assert!(
        evicted_flag.load(Ordering::Relaxed),
        "eviction raised the flag the connection threads tear down on"
    );
    for (id, rx) in &channels {
        let got = rx.try_recv().ok();
        if *id == 1 {
            assert!(got.is_none(), "the evicted client got nothing more");
        } else {
            assert_eq!(
                got.as_deref(),
                Some(line.as_str()),
                "client {id} received the evicting push"
            );
        }
    }
    for (id, counter) in &counters {
        if *id == 1 {
            continue;
        }
        let expected = counts.iter().find(|(cid, _)| cid == id).unwrap().1 + line.len();
        assert_eq!(
            counter.load(Ordering::Relaxed),
            expected,
            "client {id}'s counter tracked the delivered push's bytes"
        );
    }
}

/// ARC-008's spill rule: an aggregate above the cap composed of queues
/// each under a quarter of the per-client budget is a healthy crowd, not
/// a stall — nobody is evicted and every client keeps its line.
#[test]
fn the_aggregate_cap_spares_shallow_queues() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let mut receivers = Vec::new();
    // Ten shallow queues, each above a tenth of the aggregate cap (so the
    // sum crosses it) but under the quarter-budget victim line.
    let shallow = CLIENT_QUEUE_AGGREGATE_BYTES / 10 + 100_000;
    const {
        assert!(
            (CLIENT_QUEUE_AGGREGATE_BYTES / 10 + 100_000) * 10 >= CLIENT_QUEUE_AGGREGATE_BYTES,
            "the fixture's aggregate must cross the cap"
        );
    }
    const {
        assert!(
            CLIENT_QUEUE_AGGREGATE_BYTES / 10 + 100_000 < CLIENT_QUEUE_BYTES / 4,
            "the fixture's queues must stay under the victim line"
        );
    }
    for id in 0..10u64 {
        let (tx, rx) = client_channel();
        clients.lock().push((
            id,
            tx,
            Arc::new(AtomicUsize::new(shallow)),
            Arc::new(AtomicBool::new(false)),
            ConnectionAbort::none(),
            true,
        ));
        receivers.push(rx);
    }

    push_to_clients(&clients, "kept".to_string());

    assert_eq!(
        clients.lock().len(),
        10,
        "no shallow queue was evicted despite the aggregate crossing the cap"
    );
    for rx in &receivers {
        let line = rx.try_recv().ok();
        assert_eq!(line.as_deref(), Some("kept"));
    }
}

/// ENH-012: eviction must CLOSE the evicted client's connection, not
/// just stop queueing to it. Dropping the queue sender alone leaves the
/// client's writer thread blocked in a full socket buffer and its
/// `handle_client` thread parked in `lines()`, so the queued lines stay
/// pinned and the client never learns it was evicted (measured live:
/// daemon RSS held ~70 MiB and the stalled socket never EOF'd while the
/// flood continued; the moment it started reading, the writer resumed
/// feeding it the retained queue).
#[test]
fn an_evicted_clients_connection_closes() {
    use crate::mux::ipc::connect_local_stream;
    use std::io::{Read, Write};

    // A raw listener, not a MuxServer, so the shutdown-unlink never
    // runs for it — keep the socket inside a temp dir the harness
    // removes rather than littering the real $TMPDIR.
    let dir = temp_dir();
    let socket_path = dir.path().join("evict-close.sock");
    let listener = bind_local_listener(&socket_path).expect("binds the test listener");

    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::clone(&clients);
    let (tree, _) = harness();
    std::thread::spawn(
        move || match crate::mux::ipc::accept_connection(&listener) {
            Ok((stream, abort)) => handle_client(
                stream,
                tree,
                registry,
                None,
                None,
                abort,
                None,
                std::sync::Arc::default(),
                None,
                None,
            ),
            Err(err) => panic!("accept_connection failed: {err}"),
        },
    );

    let mut client = connect_local_stream(&socket_path).expect("connects");
    client
        .write_all(b"list-sessions\n")
        .expect("sends a command");

    // The first control command is what registers the client. The
    // deadline is load-tolerant (QA-228): it only bounds a FAILURE, so a
    // generous ceiling costs nothing on the fast path and stops a
    // parallel-load scheduler stall from failing the wait.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "client never registered"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Overflow the queue: pushes accumulate past the byte budget and the
    // crossing push evicts. Lines are ~1 KiB so the socket's own buffer
    // absorbs only a handful on macOS (measured 8 KiB both directions)
    // — but a larger kernel socket buffer (ubuntu CI runners) lets the
    // connection's writer drain past any fixed headroom, so push UNTIL
    // the eviction lands rather than a fixed count, bounded by a
    // deadline.
    let filler = "x".repeat(1000);
    let evicted_by = std::time::Instant::now() + Duration::from_secs(30);
    let mut n = 0usize;
    while !clients.lock().is_empty() {
        assert!(
            std::time::Instant::now() < evicted_by,
            "client never evicted after {n} flood lines"
        );
        push_to_clients(&clients, format!("flood-{n:05}-{filler}"));
        n += 1;
    }

    // The evicted client observes the connection closing: drain the
    // socket's residue, then EOF must arrive within the deadline. On
    // Unix the eviction poll (ENH-012) wakes this connection's
    // writer/reader on send/recv timeouts; on Windows eviction aborts
    // their blocked pipe I/O through the registry entry's
    // ConnectionAbort, and every server-side handle drops — including
    // the abort's and the re-canceller's — which is the EOF itself.
    {
        let (eof_tx, eof_rx) = channel::<()>();
        std::thread::spawn(move || {
            let mut byte = [0u8; 1];
            loop {
                match client.read(&mut byte) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            let _ = eof_tx.send(());
        });
        // Load-tolerant ceiling (QA-228): the wake-and-drain normally
        // finishes within a couple of EVICTION_POLLs; under parallel
        // load the writer thread's scheduling can stretch far past the
        // old 5 s wall, so bound at 30 s instead.
        assert!(
            eof_rx.recv_timeout(Duration::from_secs(30)).is_ok(),
            "the evicted client's socket closed within 30 s of eviction"
        );
    }
    let _ = std::fs::remove_file(&socket_path);
}

/// A pane stream's `%exit` ends the connection from the daemon side,
/// even while the client sits silent and never hangs up: the client reads
/// `%exit` and then EOF, and the connection leaves the registry (its
/// reader thread returned through teardown). On Unix the eviction flag's
/// recv-timeout poll wakes the reader; on Windows named pipes have no
/// timeout, so the reader stays parked in `ReadFile` — and the registry's
/// abort handle keeps the pipe open — until the writer's
/// `cancel_blocked_io` after `%exit` aborts it. Without that cancel this
/// test fails on Windows only.
#[test]
fn a_pane_streams_exit_closes_the_connection_while_the_client_stays_silent() {
    use crate::mux::dispatch::{dispatch_command, Ctx};
    use crate::mux::ipc::connect_local_stream;

    let dir = temp_dir();
    let socket_path = dir.path().join("stream-exit.sock");
    let listener = bind_local_listener(&socket_path).expect("binds the test listener");

    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        crate::mux::dispatch::tests::DeadPaneFactory,
    ))));
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let created = dispatch_command(
        parse_command("new-session -s s").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    assert!(!reply_is_error(&created), "new-session failed: {created}");

    let (server_tree, registry) = (Arc::clone(&tree), Arc::clone(&clients));
    std::thread::spawn(
        move || match crate::mux::ipc::accept_connection(&listener) {
            Ok((stream, abort)) => handle_client(
                stream,
                server_tree,
                registry,
                None,
                None,
                abort,
                None,
                std::sync::Arc::default(),
                None,
                None,
            ),
            Err(err) => panic!("accept_connection failed: {err}"),
        },
    );

    let started = std::time::Instant::now();
    let mut timeline: Vec<String> = Vec::new();
    let mut client = connect_local_stream(&socket_path).expect("connects");
    let reader_half = client.try_clone().expect("clones the client stream");
    client
        .write_all(b"observe-pane -t %0\n")
        .expect("sends observe-pane");
    // The client never writes again: on Windows the daemon's reader is
    // parked in ReadFile from here on.

    let (line_tx, line_rx) = channel::<Option<String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader_half);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = line_tx.send(None);
                    return;
                }
                Ok(_) => {
                    if line_tx.send(Some(line)).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let next = |timeline: &mut Vec<String>, what: &str| -> Option<String> {
        match line_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Some(line)) => {
                timeline.push(format!("{:?} read {line:?}", started.elapsed()));
                Some(line)
            }
            Ok(None) => {
                timeline.push(format!("{:?} EOF", started.elapsed()));
                None
            }
            Err(_) => panic!("no {what} within 30 s; timeline: {timeline:#?}"),
        }
    };

    loop {
        match next(&mut timeline, "observe-pane reply") {
            Some(line) if line.starts_with("%end") => break,
            Some(line) if line.starts_with("%error") => {
                panic!("observe-pane refused; timeline: {timeline:#?}")
            }
            Some(_) => {}
            None => panic!("EOF before the observe-pane reply; timeline: {timeline:#?}"),
        }
    }
    let client_id = clients
        .lock()
        .first()
        .map(|(id, ..)| *id)
        .expect("the stream registered");

    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let killed = dispatch_command(
        parse_command("kill-pane -t %0").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 2,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    timeline.push(format!("{:?} killed the pane", started.elapsed()));
    assert!(
        !reply_is_error(&killed),
        "kill-pane failed: {killed}; timeline: {timeline:#?}"
    );

    let mut saw_exit = false;
    loop {
        match next(&mut timeline, "%exit and EOF") {
            Some(line) if line == "%exit\n" => saw_exit = true,
            Some(_) => {}
            None => break,
        }
    }
    assert!(
        saw_exit,
        "%exit arrives before EOF; timeline: {timeline:#?}"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().iter().any(|(id, ..)| *id == client_id) {
        assert!(
            std::time::Instant::now() < deadline,
            "the ended stream's connection never left the registry (its reader \
             thread is still blocked); timeline: {timeline:#?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(client);
}

/// Linux only. The size (kB) of the stack mapping of every live thread of
/// this process whose `comm` is `name`. Thread stacks carry no name in
/// `maps`, so the stack pointer procfs reports for a parked thread picks
/// the mapping; a thread that is running, or exits between the two reads,
/// is skipped.
#[cfg(target_os = "linux")]
fn thread_stack_sizes(name: &str) -> Vec<u64> {
    let maps = std::fs::read_to_string("/proc/self/maps").expect("this process's maps");
    let ranges: Vec<(u64, u64)> = maps
        .lines()
        .filter_map(|line| {
            let (first, last) = line.split_once(' ')?.0.split_once('-')?;
            Some((
                u64::from_str_radix(first, 16).ok()?,
                u64::from_str_radix(last, 16).ok()? + 1,
            ))
        })
        .collect();
    let mut sizes = Vec::new();
    for entry in std::fs::read_dir("/proc/self/task").expect("this process's tasks") {
        let task = entry.expect("task entry").path();
        let Ok(comm) = std::fs::read_to_string(task.join("comm")) else {
            continue;
        };
        if comm.trim() != name {
            continue;
        }
        let Ok(syscall) = std::fs::read_to_string(task.join("syscall")) else {
            continue;
        };
        let mut fields = syscall.split_whitespace();
        let _pc = fields.next_back();
        let Some(sp) = fields
            .next_back()
            .and_then(|value| u64::from_str_radix(value.strip_prefix("0x")?, 16).ok())
        else {
            continue;
        };
        if let Some((first, last)) = ranges
            .iter()
            .find(|(first, last)| *first <= sp && sp < *last)
        {
            sizes.push((last - first) / 1024);
        }
    }
    sizes
}

/// How many live threads of this process carry `comm` `name` (Linux).
#[cfg(target_os = "linux")]
fn thread_count(name: &str) -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("this process's tasks")
        .flatten()
        .filter(|entry| {
            std::fs::read_to_string(entry.path().join("comm")).is_ok_and(|comm| comm.trim() == name)
        })
        .count()
}

/// One connection served by a raw accept loop on a process-free tree, so
/// the tests below can drive a client at `handle_client` with no daemon:
/// the tree, the registry, the socket path to connect to, and the
/// directory that holds the socket (dropped by the test when it ends).
fn one_connection_listener(
    tag: &str,
) -> (Arc<Mutex<MuxTree>>, Clients, PathBuf, tempfile::TempDir) {
    let dir = temp_dir();
    let socket_path = dir.path().join(format!("{tag}.sock"));
    let listener = bind_local_listener(&socket_path).expect("binds the test listener");
    let (tree, clients) = harness();
    let (serve_tree, registry) = (Arc::clone(&tree), Arc::clone(&clients));
    // The daemon's own reader-thread spawn, so the thread this hands
    // `handle_client` carries the production name and stack.
    spawn_client_reader(move || {
        if let Ok((stream, abort)) = crate::mux::ipc::accept_connection(&listener) {
            handle_client(
                stream,
                serve_tree,
                registry,
                None,
                None,
                abort,
                None,
                std::sync::Arc::default(),
                None,
                None,
            );
        }
    })
    .expect("spawns the test's reader thread");
    (tree, clients, socket_path, dir)
}

/// PM-036: a connection's reader and writer threads are the cost that grows
/// with every observer. A release daemon spawns both on small explicit
/// stacks; a debug build keeps the platform default (see
/// `CLIENT_READER_STACK`). Linux only: the sizes are read from procfs, so
/// this pins what was really mapped.
#[cfg(target_os = "linux")]
#[test]
fn a_connections_threads_run_on_the_profiles_stack_sizes() {
    use crate::mux::ipc::connect_local_stream;
    use std::io::Write;

    let (_tree, clients, socket_path, _dir) = one_connection_listener("thread-stacks");
    let mut client = connect_local_stream(&socket_path).expect("connects");
    client
        .write_all(b"list-sessions\n")
        .expect("sends a command");
    // Registration happens on the first command, after the writer spawned.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the connection never registered"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // procfs names a thread by its first 15 characters, which cuts the
    // writer's name one character short.
    for (thread, stack) in [
        ("par-mux-client", CLIENT_READER_STACK),
        ("par-mux-client-", CLIENT_WRITER_STACK),
    ] {
        let mut sizes = Vec::new();
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        while sizes.is_empty() && std::time::Instant::now() < deadline {
            sizes = thread_stack_sizes(thread);
            if sizes.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        assert!(!sizes.is_empty(), "no live {thread} thread to measure");
        for kb in sizes {
            match stack {
                Some(bytes) => assert!(
                    kb as usize <= bytes / 1024 + 64,
                    "{thread}: a {kb} kB stack exceeds its {} KiB budget",
                    bytes / 1024
                ),
                None => assert!(
                    kb >= 1024,
                    "{thread}: a {kb} kB stack is trimmed in a debug build, where a panic \
                     needs the platform default"
                ),
            }
        }
    }
}

/// PM-036: a raw pane stream costs its connection two threads, not three.
/// The stream's end check used to own one thread per observer, polling at
/// the eviction cadence; the connection's reader thread, which already
/// wakes at that cadence, now runs the check, and the stream still ends
/// with its pane. Linux only: threads are counted by name through procfs.
#[cfg(target_os = "linux")]
#[test]
fn a_pane_stream_adds_no_watch_thread() {
    use crate::mux::dispatch::{dispatch_command, Ctx};
    use crate::mux::ipc::connect_local_stream;

    let (tree, clients, socket_path, _dir) = one_connection_listener("stream-threads");
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let created = dispatch_command(
        parse_command("new-session -s s").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    assert!(!reply_is_error(&created), "new-session failed: {created}");

    let mut client = connect_local_stream(&socket_path).expect("connects");
    let reader_half = client.try_clone().expect("clones the client stream");
    client
        .write_all(b"observe-pane -t %0\n")
        .expect("sends observe-pane");
    let mut reader = BufReader::new(reader_half);
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line).expect("reads a line");
        if line.starts_with("%end") {
            break;
        }
        assert!(
            !line.starts_with("%error"),
            "observe-pane refused: {line:?}"
        );
    }
    // One poll interval is when the per-observer thread used to appear.
    let mut watchers = 0;
    // timing: observation window.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        watchers = watchers.max(thread_count("par-mux-stream-"));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        watchers, 0,
        "a raw pane stream spawned a watch thread per observer"
    );

    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let killed = dispatch_command(
        parse_command("kill-pane -t %0").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 2,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    assert!(!reply_is_error(&killed), "kill-pane failed: {killed}");
    let mut timeline = Vec::new();
    let mut saw_exit = false;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if line == "%exit\n" {
                    saw_exit = true;
                }
                timeline.push(line.clone());
            }
        }
    }
    assert!(
        saw_exit,
        "%exit still ends the stream; timeline: {timeline:#?}"
    );
}

/// A raw observer that stops reading is evicted once its pane is gone. Its
/// `%exit` cannot be delivered, so the connection is flagged and torn down
/// after the stream-end grace (5 s) instead of pinning its queue for as
/// long as the client holds the socket. Not load-sensitive: every wait only bounds a
/// failure.
#[test]
fn a_wedged_observer_is_evicted_after_its_stream_ends() {
    use crate::mux::dispatch::{dispatch_command, Ctx};
    use crate::mux::ipc::connect_local_stream;
    use std::io::Write;

    let (tree, clients, socket_path, _dir) = one_connection_listener("stream-wedged");
    fn ctx<'a>(
        tree: &'a Arc<Mutex<MuxTree>>,
        clients: &'a Clients,
        output_epoch: &'a crate::mux::server::OutputEpoch,
        command_number: u32,
    ) -> Ctx<'a> {
        Ctx {
            layouts_dir: None,
            output_epoch,
            tree,
            clients,
            command_number,
            shutdown: None,
            config: None,
            client_id: None,

            in_flight: None,

            client_fd: None,
        }
    }
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let created = dispatch_command(
        parse_command("new-session -s s").expect("parses"),
        &ctx(&tree, &clients, &__output_epoch, 1),
        None,
        None,
    );
    assert!(!reply_is_error(&created), "new-session failed: {created}");

    // The client sends its one command and never reads again.
    let mut client = connect_local_stream(&socket_path).expect("connects");
    client
        .write_all(b"observe-pane -t %0\n")
        .expect("sends observe-pane");
    let registered = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().is_empty() {
        assert!(
            std::time::Instant::now() < registered,
            "the stream never registered"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Far more than the socket buffers hold, under the client's queue
    // budget (8 MiB): the writer drains what the buffers take and parks.
    for _ in 0..112 {
        push_to_clients(&clients, format!("%output %0 {}\n", "x".repeat(64 * 1024)));
    }
    std::thread::sleep(Duration::from_millis(500));
    let client_id = clients.lock()[0].0;
    // The flag outlives the registry entry: the teardown that follows the
    // eviction removes the entry at once, so reading the flag through the
    // registry could miss it.
    let evicted = clients
        .lock()
        .iter()
        .find(|(id, ..)| *id == client_id)
        .map(|(_, _, queued, evicted, ..)| (queued.load(Ordering::Relaxed), Arc::clone(evicted)))
        .expect("the observer stays registered");
    assert!(
        evicted.0 > 4 * 1024 * 1024,
        "the observer is not wedged: only {} bytes stayed queued",
        evicted.0
    );
    let evicted = evicted.1;

    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let killed = dispatch_command(
        parse_command("kill-pane -t %0").expect("parses"),
        &ctx(&tree, &clients, &__output_epoch, 2),
        None,
        None,
    );
    assert!(!reply_is_error(&killed), "kill-pane failed: {killed}");

    let flagged_by = std::time::Instant::now() + Duration::from_secs(30);
    while !evicted.load(Ordering::Relaxed) {
        assert!(
            std::time::Instant::now() < flagged_by,
            "the wedged observer was never flagged after its stream ended"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let gone_by = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().iter().any(|(id, ..)| *id == client_id) {
        assert!(
            std::time::Instant::now() < gone_by,
            "the wedged observer never left the registry"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Card 01a1a5c2's deterministic regression: the `%exit` teardown item can
/// sit in the client's queue while the writer is slow (here: held by the
/// test-only writer delay), and the connection's eviction flag must stay
/// DOWN until the writer has flushed it — the old code raised the flag at
/// queue time, so a load-delayed writer crossing a poll boundary abandoned
/// the queue and dropped the `%exit` (EOF with no `%exit`, seen once under
/// system load). Released, the writer must still deliver `%exit` before
/// EOF.
#[test]
fn exit_flush_survives_scripted_writer_delay() {
    use super::client::{test_writer_delay_arm, test_writer_delay_release};
    use crate::mux::dispatch::{dispatch_command, Ctx};
    use crate::mux::ipc::connect_local_stream;

    // The delay releases itself if its holder panics; the guard covers the
    // assertion paths in between.
    struct ReleaseGuard;
    impl Drop for ReleaseGuard {
        fn drop(&mut self) {
            test_writer_delay_release();
        }
    }

    let dir = temp_dir();
    let socket_path = dir.path().join("stream-exit-delay.sock");
    let listener = bind_local_listener(&socket_path).expect("binds the test listener");

    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        crate::mux::dispatch::tests::DeadPaneFactory,
    ))));
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let created = dispatch_command(
        parse_command("new-session -s s").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    assert!(!reply_is_error(&created), "new-session failed: {created}");

    let (server_tree, registry) = (Arc::clone(&tree), Arc::clone(&clients));
    std::thread::spawn(
        move || match crate::mux::ipc::accept_connection(&listener) {
            Ok((stream, abort)) => handle_client(
                stream,
                server_tree,
                registry,
                None,
                None,
                abort,
                None,
                std::sync::Arc::default(),
                None,
                None,
            ),
            Err(err) => panic!("accept_connection failed: {err}"),
        },
    );

    let mut client = connect_local_stream(&socket_path).expect("connects");
    let reader_half = client.try_clone().expect("clones the client stream");
    client
        .write_all(b"observe-pane -t %0\n")
        .expect("sends observe-pane");

    let (line_tx, line_rx) = channel::<Option<String>>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader_half);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    let _ = line_tx.send(None);
                    return;
                }
                Ok(_) => {
                    if line_tx.send(Some(line)).is_err() {
                        return;
                    }
                }
            }
        }
    });
    let next = |what: &str| -> Option<String> {
        match line_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(next) => next,
            Err(_) => panic!("no {what} within 30 s"),
        }
    };
    loop {
        match next("observe-pane reply") {
            Some(line) if line.starts_with("%end") => break,
            Some(line) if line.starts_with("%error") => {
                panic!("observe-pane refused: {line:?}")
            }
            Some(_) => {}
            None => panic!("EOF before the observe-pane reply"),
        }
    }
    let client_id = clients
        .lock()
        .first()
        .map(|(id, ..)| *id)
        .expect("the stream registered");
    let entry_state = || -> (usize, bool) {
        clients
            .lock()
            .iter()
            .find(|(id, ..)| *id == client_id)
            .map(|(_, _, queued, evicted, ..)| {
                (
                    queued.load(std::sync::atomic::Ordering::Relaxed),
                    evicted.load(std::sync::atomic::Ordering::Relaxed),
                )
            })
            .expect("the connection stays registered until its teardown")
    };
    // The reply is written and the queue empty before the delay arms, so
    // every later queue entry is teardown-related.
    let drained_by = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while entry_state().0 != 0 {
        assert!(
            std::time::Instant::now() < drained_by,
            "the observe-pane reply never drained from the queue"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let _serial = super::client::TEST_WRITER_DELAY_SERIAL.lock();
    test_writer_delay_arm();
    let _guard = ReleaseGuard;
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let killed = dispatch_command(
        parse_command("kill-pane -t %0").expect("parses"),
        &Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &tree,
            clients: &clients,
            command_number: 2,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        },
        None,
        None,
    );
    assert!(!reply_is_error(&killed), "kill-pane failed: {killed}");

    // With the writer held, the queued teardown items wait. The fixed
    // ordering keeps the eviction flag DOWN — and the connection
    // registered — for the whole window: the writer alone may raise the
    // flag, and it is parked. The old queue-time flag ended the connection
    // through the reader's poll within one EVICTION_POLL of the queueing,
    // so a window of a few poll periods discriminates the two behaviors
    // (the entry vanishing or the flag rising here means the %exit would
    // have been dropped at the writer's next poll boundary).
    // timing: observation window.
    let window_end = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < window_end {
        let (_, evicted_while_delayed) = entry_state();
        assert!(
            !evicted_while_delayed,
            "the eviction flag rose while the writer was still held — the \
             %exit would be dropped at the writer's next poll boundary"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    test_writer_delay_release();
    let mut saw_exit = false;
    loop {
        match next("%exit and EOF") {
            Some(line) if line == "%exit\n" => saw_exit = true,
            Some(_) => {}
            None => break,
        }
    }
    assert!(saw_exit, "%exit arrives before EOF");

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().iter().any(|(id, ..)| *id == client_id) {
        assert!(
            std::time::Instant::now() < deadline,
            "the ended stream's connection never left the registry"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(client);
}

/// QA-113: a panicking dispatcher is contained — the issuer gets an
/// error block, and the same "connection" answers the next command.
#[test]
fn a_panicking_command_yields_an_error_block_and_the_next_command_survives() {
    let (tree, clients) = harness();

    #[cfg(unix)]
    let _window = crate::mux::test_log::lock_window();
    #[cfg(unix)]
    crate::mux::test_log::clear();
    crate::mux::dispatch::PANIC_ON_COMMAND.with(|flag| flag.set(true));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &__output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 1,
        shutdown: None,
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let poisoned = parse_command("list-sessions").expect("parses");
    let reply = dispatch_contained(poisoned, &ctx, None, None);
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    assert!(
        reply.contains("%error") && reply.contains("internal error"),
        "a panicked command answers with an error block: {reply}"
    );
    crate::mux::dispatch::PANIC_ON_COMMAND.with(|flag| flag.set(false));
    // RC-036: a panic message can quote pane content, so the log names the
    // command only.
    #[cfg(unix)]
    {
        let lines = crate::mux::test_log::lines();
        assert!(
            lines.iter().any(|line| line.contains("command 1 panicked")),
            "{lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.contains("injected dispatcher panic")),
            "{lines:?}"
        );
    }

    // The tree lock unwound free; the next command on the same
    // connection dispatches normally.
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &__output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 2,
        shutdown: None,
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let healthy = parse_command("list-sessions").expect("parses");
    let reply = dispatch_contained(healthy, &ctx, None, None);
    assert!(
        reply.contains("%end"),
        "the connection survives the panic: {reply}"
    );
}

/// A kill-pane that empties a window must BROADCAST %window-close:
/// `tree.kill_pane` closes the window (and an emptied session), but
/// the dispatch only queued a layout push for the window — which
/// resolves to nothing once the window is gone — so clients kept a
/// tab for a window that no longer existed.
#[cfg(unix)]
#[test]
fn killing_a_windows_last_pane_broadcasts_window_close() {
    let dir = temp_dir();
    let path = dir.path().join("lastpane.sock");
    let server = MuxServer::bind(&path).expect("bind");
    std::thread::spawn(move || server.run());

    let mut client = crate::mux::MuxClient::connect(&path).expect("connect");
    // A failed spawn leaves no pane to kill and no window to close, so the
    // wait below could only time out: fail here, naming the cause.
    let created = client
        .send_checked_timeout("new-session -s t", crate::mux::test_wait::CEILING)
        .expect("new-session");
    assert!(created.ok, "new-session failed: {:?}", created.body);
    let killed = client
        .send_checked_timeout("kill-pane -t %0", crate::mux::test_wait::CEILING)
        .expect("kill-pane");
    assert!(killed.ok, "kill-pane failed: {:?}", killed.body);

    // Load-tolerant by design: the wait polls the notification channel
    // (no wall-clock sleep loop) and the ceiling only catches a wedged
    // server — the broadcast itself is signal-driven, so a starved host
    // delays the test without failing it. The old 5 s cap flaked at host
    // load >= 60 (twice on 2026-10-19, load 60-146, green in isolation).
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut seen = Vec::new();
    loop {
        match client
            .notifications()
            .recv_timeout(std::time::Duration::from_millis(100))
        {
            Ok(par_term_emu_core::tmux_control::TmuxNotification::WindowClose { window_id }) => {
                assert_eq!(window_id, "@0");
                return;
            }
            Ok(other) => seen.push(format!("{other:?}")),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "%window-close never arrived after kill-pane emptied the window; \
                     notifications seen: {seen:#?}"
                );
            }
            Err(_) => panic!("notification channel died before %window-close"),
        }
    }
}

// ---- ENH-039: per-pane hook-only endpoints ----

/// A pane tree with one pane (`%0`), built on the default factory.
fn pane_tree() -> Arc<Mutex<MuxTree>> {
    let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    tree.new_session("t", 80, 24)
        .expect("the test session spawns");
    Arc::new(Mutex::new(tree))
}

/// The endpoint contract: a control command is refused with the
/// hook-only error and the connection closes; a hook report that omits
/// `pane_id` is filed for the bound pane; a report naming another pane
/// is refused by the binding; dropping the endpoint unlinks its socket.
#[test]
fn a_pane_endpoint_answers_hooks_and_refuses_control_commands() {
    use crate::mux::ipc::connect_local_stream;
    use std::str::FromStr;

    let dir = temp_dir();
    let control = dir.path().join("panehook.sock");
    let pane_id = PaneId::from_str("%0").unwrap();
    let tree = pane_tree();
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = pane_endpoint_channel();
    let endpoint = PaneEndpoint::bind(&control, pane_id, tx).expect("binds");

    // One accepted connection at a time: drain the endpoint's channel
    // and serve the connection off this test thread's tree.
    let serve_next = |rx: &PaneEndpointRx, tree: &Arc<Mutex<MuxTree>>, clients: &Clients| {
        let (stream, _abort, bound) = rx
            .inner
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("forwards");
        let tree = Arc::clone(tree);
        let clients = Arc::clone(clients);
        std::thread::spawn(move || serve_pane_connection(stream, bound, &tree, &clients));
    };

    // Refused: a control command on a hook-only endpoint — one JSON
    // error line, then the connection closes.
    let mut client = connect_local_stream(&endpoint.socket_path).expect("connects");
    client
        .write_all(b"capture-pane -t %0\n")
        .expect("sends the control command");
    serve_next(&rx, &tree, &clients);
    let mut reader = BufReader::new(client);
    let mut line = String::new();
    reader.read_line(&mut line).expect("reads the refusal");
    assert!(
        line.contains("hook-only endpoint"),
        "the control command is refused: {line}"
    );
    assert_eq!(
        reader.read_line(&mut String::new()).expect("eof"),
        0,
        "the connection closes after the refusal"
    );

    // Accepted: a report that omits pane_id is filed for the bound pane.
    let mut client = connect_local_stream(&endpoint.socket_path).expect("connects");
    writeln!(
        client,
        r#"{{"id":1,"method":"pane.report_agent","params":{{"agent":"claude","seq":1,"state":"working"}}}}"#
    )
    .expect("sends the report");
    serve_next(&rx, &tree, &clients);
    let mut line = String::new();
    BufReader::new(client)
        .read_line(&mut line)
        .expect("reads the ok reply");
    assert!(line.contains("\"result\":\"ok\""), "{line}");
    assert_eq!(
        tree.lock()
            .pane(pane_id)
            .expect("pane")
            .metadata()
            .get("agent_state")
            .map(String::as_str),
        Some("working"),
        "the pane-less report landed on the bound pane"
    );

    // Refused by the binding: a report naming another pane.
    let mut client = connect_local_stream(&endpoint.socket_path).expect("connects");
    writeln!(
        client,
        r#"{{"id":2,"method":"pane.report_agent","params":{{"pane_id":"%9","agent":"claude","seq":2,"state":"idle"}}}}"#
    )
    .expect("sends the cross-pane report");
    serve_next(&rx, &tree, &clients);
    let mut line = String::new();
    BufReader::new(client)
        .read_line(&mut line)
        .expect("reads the binding refusal");
    assert!(
        line.contains("pane_id does not match this endpoint"),
        "{line}"
    );

    // Dropping the endpoint unlinks its socket file.
    let socket_path = endpoint.socket_path.clone();
    drop(endpoint);
    assert!(
        !socket_path.exists(),
        "the endpoint socket is unlinked on drop"
    );
}

/// The startup sweep reclaims a stale `*.pane-*.sock` remnant (a socket
/// file its daemon never unlinked), leaves a bound listener alone, and
/// never removes anything at such a name that is not a socket.
#[cfg(unix)]
#[test]
fn the_startup_sweep_removes_a_stale_pane_endpoint_remnant() {
    use std::str::FromStr;

    let dir = temp_dir();
    let control = dir.path().join("sweeptest.sock");
    let stale = pane_endpoint_path(&control, PaneId::from_str("%7").unwrap());
    drop(std::os::unix::net::UnixListener::bind(&stale).expect("plant the stale socket remnant"));
    let junk = pane_endpoint_path(&control, PaneId::from_str("%9").unwrap());
    std::fs::write(&junk, b"not a socket").expect("creates a non-socket file");
    let live_path = pane_endpoint_path(&control, PaneId::from_str("%8").unwrap());
    let live = bind_local_listener(&live_path).expect("binds the live endpoint");
    sweep_pane_endpoint_remnants(&control);
    assert!(!stale.exists(), "the stale remnant is reclaimed");
    assert_eq!(
        std::fs::read(&junk).unwrap(),
        b"not a socket",
        "a file that is not a socket is never removed"
    );
    assert!(live_path.exists(), "a bound endpoint is not touched");
    drop(live);
}

/// A pane endpoint beside a control socket whose sibling path exceeds
/// the platform socket-address limit fails the bind — the factory then
/// exports NO socket for the pane rather than falling back to the full
/// control socket.
#[cfg(unix)]
#[test]
fn an_over_long_pane_endpoint_path_fails_the_bind() {
    use std::str::FromStr;

    let dir = temp_dir();
    let long = dir.path().join(format!("{}.sock", "x".repeat(200)));
    let (tx, _rx) = pane_endpoint_channel();
    let result = PaneEndpoint::bind(&long, PaneId::from_str("%0").unwrap(), tx);
    assert!(
        result.is_err(),
        "an over-long pane socket path must fail the bind"
    );
}

/// Card 01a257fc96e2 criteria 2 and 3, daemon side: a client that goes
/// away before the reply — provably here, since the spawn is still
/// running when it disconnects — leaves one live window whose pane
/// answers, and the request started one pane process.
#[cfg(unix)]
#[test]
fn a_client_gone_before_the_reply_leaves_one_live_window() {
    use crate::mux::ipc::connect_local_stream;
    use crate::mux::pane::{MuxError, MuxPane, PaneFactory, SpawnContext};
    use crate::mux::test_wait::until;
    use std::io::Write as _;
    use std::sync::atomic::AtomicUsize;

    /// How long the requested window's spawn takes: the client is long
    /// gone by the time its reply exists.
    const SLOW_SPAWN: Duration = Duration::from_millis(750);

    /// Real panes; the requested window's own spawn is slow and counted.
    struct SlowWindowFactory {
        spawns: Arc<AtomicUsize>,
    }

    impl PaneFactory for SlowWindowFactory {
        fn create_pane(
            &self,
            id: crate::mux::ids::PaneId,
            cols: u16,
            rows: u16,
            command: Option<&str>,
            context: &SpawnContext<'_>,
        ) -> Result<MuxPane, MuxError> {
            if command.is_some_and(|command| command.contains("GONE-ALIVE")) {
                self.spawns.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(SLOW_SPAWN);
            }
            ShellPaneFactory::default().create_pane(id, cols, rows, command, context)
        }

        fn create_dead_pane(
            &self,
            id: crate::mux::ids::PaneId,
            cols: u16,
            rows: u16,
            command: Option<&str>,
            exit_code: Option<i32>,
        ) -> Result<MuxPane, MuxError> {
            ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
        }
    }

    let spawns = Arc::new(AtomicUsize::new(0));
    let dir = temp_dir();
    let path = dir.path().join("gone.sock");
    let server = MuxServer::bind_with_tree(
        &path,
        MuxTree::new(Box::new(SlowWindowFactory {
            spawns: Arc::clone(&spawns),
        })),
    )
    .expect("bind");
    let tree = Arc::clone(&server.tree);
    let clients = Arc::clone(&server.clients);
    let shutdown = server.shutdown_handle();
    std::thread::spawn(move || server.run());

    let created = dispatch("new-session -s gone", 1, &tree, &clients, None);
    assert!(!reply_is_error(&created), "new-session failed: {created}");

    // The request, then the client is gone without reading a byte of reply.
    {
        let stream = connect_local_stream(&path).expect("connect");
        let mut writer = stream.try_clone().expect("clone");
        writeln!(
            writer,
            "new-window -t $0 -n once -- sh -c 'echo GONE-ALIVE; exec sleep 30'"
        )
        .expect("write");
        writer.flush().expect("flush");
    }

    fn windows_of(tree: &Arc<Mutex<MuxTree>>, clients: &Clients) -> String {
        dispatch(
            "list-windows -t $0 -F '#{window_name} #{window_id}'",
            2,
            tree,
            clients,
            None,
        )
    }
    let listed = until(
        "the requested window",
        crate::mux::test_wait::CEILING,
        || {
            let listed = windows_of(&tree, &clients);
            listed
                .lines()
                .any(|line| line.starts_with("once @"))
                .then_some(listed)
        },
        || windows_of(&tree, &clients),
    );
    let mut named = listed.lines().filter(|line| line.starts_with("once @"));
    let window = named
        .next()
        .and_then(|line| line.trim_end().strip_prefix("once "))
        .expect("the requested window's id");
    assert!(
        named.next().is_none(),
        "one window for the one request: {listed}"
    );
    assert_eq!(
        spawns.load(Ordering::SeqCst),
        1,
        "one pane process for the request"
    );

    // That window's pane answers.
    let pane = dispatch(
        &format!("list-panes -t {window} -F '#{{pane_id}}'"),
        3,
        &tree,
        &clients,
        None,
    )
    .lines()
    .map(str::trim)
    // The reply's framing lines start with `%` too: a pane id is
    // `%` and a digit.
    .find(|line| {
        line.strip_prefix('%')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    })
    .expect("the window's pane")
    .to_string();
    fn screen_of(tree: &Arc<Mutex<MuxTree>>, clients: &Clients, pane: &str) -> String {
        dispatch(&format!("capture-pane -t {pane}"), 4, tree, clients, None)
    }
    until(
        "the pane's answer",
        crate::mux::test_wait::CEILING,
        || {
            screen_of(&tree, &clients, &pane)
                .contains("GONE-ALIVE")
                .then_some(())
        },
        || screen_of(&tree, &clients, &pane),
    );

    let closed = dispatch("kill-session -t $0", 5, &tree, &clients, None);
    assert!(!reply_is_error(&closed), "kill-session failed: {closed}");
    shutdown.store(true, Ordering::Relaxed);
}

// --- Workspaces (dispatch level) ---

#[test]
fn workspace_commands_dispatch_and_broadcast() {
    let (tree, clients) = quiet_harness();
    let (tx, rx) = client_channel();
    clients.lock().push((
        u64::MAX,
        tx,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        ConnectionAbort::none(),
        true,
    ));

    // new-workspace replies with the id, selects it, and cues the roster.
    let reply = dispatch("new-workspace -n dev", 1, &tree, &clients, None);
    assert!(reply.contains("+0"), "reply carries the id: {reply}");
    // Its auto-created first tab is named "1", not after the workspace;
    // the session keeps the workspace's name.
    {
        let guard = tree.lock();
        let session = guard.sessions()[0];
        assert_eq!(guard.session(session).unwrap().name, "dev");
        let window = guard.session(session).unwrap().windows[0];
        assert_eq!(guard.window(window).unwrap().name, "1");
    }
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%workspaces-changed")),
        "new-workspace must cue the roster: {lines:?}"
    );

    // Sessions land in the active workspace; list-sessions carries the
    // workspace prefix.
    dispatch("new-session -s svc", 2, &tree, &clients, None);
    let reply = dispatch("list-sessions", 3, &tree, &clients, None);
    let body = reply
        .lines()
        .find(|l| l.contains("svc") && !l.starts_with('%'))
        .expect("a session line");
    // new-workspace auto-spawns the workspace's first session ($0,
    // named after the workspace), so an explicit new-session lands as
    // $1.
    assert_eq!(body, "+0: dev: $1: svc", "the documented line shape");

    // The workspace filter restricts the listing; a wrong one errors.
    dispatch("new-workspace -n other", 4, &tree, &clients, None);
    dispatch("new-session -t other -s side", 5, &tree, &clients, None);
    let reply = dispatch("list-sessions -t +0", 6, &tree, &clients, None);
    assert!(reply.contains("+0: dev: $1: svc"));
    assert!(!reply.contains("side"), "filtered to workspace +0");
    let reply = dispatch("list-sessions -t other", 7, &tree, &clients, None);
    assert!(reply.contains("side"));

    // list-workspaces renders `+N: name` with the active marker.
    let reply = dispatch("list-workspaces", 8, &tree, &clients, None);
    assert!(
        reply.contains("+0: dev") && reply.contains("+1: other active"),
        "active marker rides the active workspace line: {reply}"
    );

    // select-workspace cues the roster (selection is daemon state).
    let reply = dispatch("select-workspace -t +0", 9, &tree, &clients, None);
    assert!(!reply.contains("%error"));
    assert_eq!(tree.lock().active_workspace(), Some(WorkspaceId(0)));
    assert!(drain_broadcasts(&rx)
        .iter()
        .any(|l| l.starts_with("%workspaces-changed")));

    // rename-workspace.
    dispatch("rename-workspace -t +0 prod", 10, &tree, &clients, None);
    assert_eq!(tree.lock().workspace(WorkspaceId(0)).unwrap().name, "prod");
    let _ = drain_broadcasts(&rx);

    // kill-workspace takes the sessions' windows with it and cues BOTH
    // rosters.
    dispatch("kill-workspace -t prod", 11, &tree, &clients, None);
    {
        let guard = tree.lock();
        assert!(guard.workspace(WorkspaceId(0)).is_none());
        // 'other' carries its auto-spawned first session plus 'side'.
        assert_eq!(guard.sessions().len(), 2, "only 'other' survives");
    }
    let lines = drain_broadcasts(&rx);
    let closes = lines
        .iter()
        .filter(|l| l.starts_with("%window-close"))
        .count();
    assert!(closes >= 1, "one per killed window: {lines:?}");
    let sessions = lines
        .iter()
        .position(|l| l.starts_with("%sessions-changed"))
        .expect("session roster cue");
    let workspaces = lines
        .iter()
        .position(|l| l.starts_with("%workspaces-changed"))
        .expect("workspace roster cue");
    assert!(sessions < workspaces, "session cue precedes workspace cue");

    // A workspace holding exactly one session — new-workspace's
    // auto-spawned first session — then killing that session via
    // kill-session removes the emptied workspace — and cues the
    // workspace roster.
    dispatch("new-workspace -n transient", 12, &tree, &clients, None);
    let _ = drain_broadcasts(&rx);
    dispatch("kill-session -t transient", 14, &tree, &clients, None);
    let lines = drain_broadcasts(&rx);
    assert!(
        lines.iter().any(|l| l.starts_with("%workspaces-changed")),
        "a session death that empties its workspace cues the workspace roster: {lines:?}"
    );
    {
        let guard = tree.lock();
        assert!(guard.workspace(WorkspaceId(2)).is_none());
        assert_eq!(guard.workspaces().len(), 1, "'other' survives");
    }
}

/// Card 01a19ca4: the pane output sink emits `%output` and, when the chunk
/// carries damage (non-empty ranges or an advanced generation), the
/// `%pane-damage` line rides the SAME fan-out push - one queue entry, so
/// every client queue and socket sees the pair atomically. A chunk with
/// empty ranges and an unchanged generation emits `%output` alone.
#[test]
fn pane_output_sink_emits_the_damage_line_adjacent_and_suppresses_when_unchanged() {
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let epoch: OutputEpoch = Arc::default();
    let sink = pane_output_sink(&clients, PaneId(3), &epoch);

    let (tx, rx) = client_channel();
    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let evicted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    clients.lock().push((
        7,
        tx,
        Arc::clone(&queued),
        Arc::clone(&evicted),
        ConnectionAbort::none(),
        true,
    ));

    // First chunk: generation advanced (never-forwarded sentinel), so the
    // pair rides one push. Chunks arrive as (bytes, damage generation,
    // apply stamp, ranges) since card 01a205ba; the %output stamp is the
    // apply value, the %pane-damage line keeps the damage generation.
    sink(b"hello", 5, 5, &[(0, 0)]);
    let line = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("first push");
    assert!(line.starts_with("%output %3 "), "output first: {line:?}");
    assert!(
        line.contains("\n%pane-damage %3 5 0-0\n"),
        "damage line follows in the same push: {line:?}"
    );
    assert!(
        line.ends_with('\n') && line.matches('\n').count() == 2,
        "exactly two lines, both newline-terminated: {line:?}"
    );

    // Second chunk: empty ranges, SAME generation (nothing changed) ->
    // suppressed.
    sink(b"", 5, 6, &[]);
    let line = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("second push");
    assert!(
        !line.contains("%pane-damage"),
        "unchanged generation suppresses the damage line: {line:?}"
    );

    // Third chunk: empty ranges, advanced generation (a positional-only
    // change, e.g. a cursor move) -> the generation-only form.
    sink(b"", 6, 7, &[]);
    let line = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("third push");
    assert!(
        line.contains("\n%pane-damage %3 6\n"),
        "advanced generation with no rows emits the generation-only form: {line:?}"
    );

    // Fourth chunk: non-empty ranges within one generation -> emitted.
    sink(b"x", 6, 8, &[(2, 2)]);
    let line = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("fourth push");
    assert!(
        line.contains("\n%pane-damage %3 6 2-2\n"),
        "non-empty ranges always emit: {line:?}"
    );
}

// ---- IMP-004: the idle loops park, and what wakes them ----

/// A server whose idle backstops are an hour away, serving on its own
/// thread. With nothing to end a wait early, a loop that still turns is
/// turning because something woke it: the shutdown signal, the idle
/// counters, the serving handle and the directory that holds the socket.
fn parked_server(
    tag: &str,
) -> (
    ShutdownSignal,
    Arc<IdleCounters>,
    std::thread::JoinHandle<()>,
    tempfile::TempDir,
) {
    let dir = temp_dir();
    let path = dir.path().join(format!("{tag}.sock"));
    let mut server = MuxServer::bind(&path).expect("bind");
    server.set_idle_backstops(Duration::from_secs(3600), Duration::from_secs(3600));
    let signal = server.shutdown_signal();
    let idle = server.idle_counts();
    let serving = std::thread::spawn(move || server.run());
    (signal, idle, serving, dir)
}

/// IMP-004: a shutdown request wakes an accept loop that is parked on its
/// listener. The loop used to sleep 10 ms between looks and notice the flag
/// on its own within one of them.
#[test]
fn a_shutdown_request_wakes_the_parked_accept_loop() {
    let (signal, _idle, serving, _dir) = parked_server("wake-accept");
    std::thread::sleep(Duration::from_millis(300));

    signal.request();

    assert!(
        join_bounded(serving, crate::mux::test_wait::CEILING),
        "the accept loop ended on the request, not on its hour-long backstop"
    );
}

/// IMP-004: the plain flag from `shutdown_handle` cannot wake anything, so
/// a server that handed one out keeps the accept loop's 10 ms poll.
#[test]
fn a_plain_shutdown_flag_still_ends_the_accept_loop() {
    let dir = temp_dir();
    let path = dir.path().join("legacy-flag.sock");
    let mut server = MuxServer::bind(&path).expect("bind");
    server.set_idle_backstops(Duration::from_secs(3600), Duration::from_secs(3600));
    let flag = server.shutdown_handle();
    let serving = std::thread::spawn(move || server.run());
    std::thread::sleep(Duration::from_millis(300));

    flag.store(true, Ordering::Relaxed);

    assert!(
        join_bounded(serving, crate::mux::test_wait::CEILING),
        "the legacy flag ends the loop through its poll"
    );
}

/// `kill-server` makes the same request over the wire: with no plain flag
/// handed out, the command's own wake is what ends a parked accept loop.
#[test]
fn kill_server_wakes_the_parked_accept_loop() {
    let dir = temp_dir();
    let path = dir.path().join("wake-kill-server.sock");
    let mut server = MuxServer::bind(&path).expect("bind");
    server.set_idle_backstops(Duration::from_secs(3600), Duration::from_secs(3600));
    let serving = std::thread::spawn(move || server.run());
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");

    client.send_ok("kill-server").expect("kill-server answers");

    assert!(
        join_bounded(serving, crate::mux::test_wait::CEILING),
        "the accept loop ended on the command's request"
    );
}

/// IMP-004: an idle accept loop is not woken by a timer. With no client and
/// its backstop an hour away, nothing ends its wait, so it never looks at
/// its listener again until something wakes it.
#[test]
fn an_idle_accept_loop_parks_until_something_wakes_it() {
    let (signal, idle, serving, _dir) = parked_server("idle-accept");
    std::thread::sleep(Duration::from_millis(1200));
    let listener_rechecks = idle.accept_rechecks.load(Ordering::Relaxed);

    signal.request();
    assert!(join_bounded(serving, crate::mux::test_wait::CEILING));

    assert_eq!(
        listener_rechecks, 0,
        "no connection and no wake: the accept loop never looked again"
    );
}

/// How many times the thread `tid` of this process has been switched in or
/// out, read from the kernel's process and thread table. Windows only: it
/// is what the two `ctxt_switches` counters of procfs are on Linux. `None`
/// when the table cannot be read or the thread is not in it.
#[cfg(windows)]
fn thread_context_switches(tid: u32) -> Option<u64> {
    use windows_sys::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation, SYSTEM_INFORMATION_CLASS,
    };

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }
    /// `SYSTEM_PROCESS_INFORMATION`. The thread records of a process
    /// follow its record directly.
    #[repr(C)]
    struct ProcessInfo {
        next_entry_offset: u32,
        number_of_threads: u32,
        working_set_private_size: i64,
        hard_fault_count: i64,
        number_of_threads_high_watermark: i64,
        create_time: i64,
        user_time: i64,
        kernel_time: i64,
        image_name: UnicodeString,
        base_priority: i32,
        _pad: u32,
        unique_process_id: usize,
        parent_process_id: usize,
        handle_count: u32,
        session_id: u32,
        page_directory_base: usize,
        peak_virtual_size: usize,
        virtual_size: usize,
        page_fault_count: u32,
        _pad2: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_paged_pool_usage: usize,
        quota_paged_pool_limit: usize,
        quota_non_paged_pool_usage: usize,
        quota_non_paged_pool_limit: usize,
        pagefile_usage: usize,
        pagefile_limit: usize,
        private_page_count: usize,
        read_operation_count: i64,
        write_operation_count: i64,
        other_operation_count: i64,
        read_transfer_count: i64,
        write_transfer_count: i64,
        other_transfer_count: i64,
    }
    #[repr(C)]
    struct ClientId {
        process: usize,
        thread: usize,
    }
    #[repr(C)]
    struct ThreadInfo {
        kernel_time: i64,
        user_time: i64,
        create_time: i64,
        wait_time: usize,
        start_address: *mut std::ffi::c_void,
        client_id: ClientId,
        priority: i32,
        base_priority: i32,
        context_switches: u32,
        thread_state: u32,
        wait_reason: u32,
        _pad: u32,
    }
    const _: () = assert!(std::mem::size_of::<ProcessInfo>() == 256);
    const _: () = assert!(std::mem::size_of::<ThreadInfo>() == 80);

    const LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    let class: SYSTEM_INFORMATION_CLASS = SystemProcessInformation;
    // Backed by u64 so the records are 8-aligned.
    let mut words: Vec<u64> = vec![0; 1 << 17];
    let read = 'buffer: {
        for _ in 0..8 {
            let mut returned = 0u32;
            // SAFETY: the buffer is as long as claimed, and 8-aligned.
            let status = unsafe {
                NtQuerySystemInformation(
                    class,
                    words.as_mut_ptr().cast(),
                    (words.len() * std::mem::size_of::<u64>()) as u32,
                    &mut returned,
                )
            };
            if status >= 0 {
                break 'buffer true;
            }
            if status != LENGTH_MISMATCH {
                break 'buffer false;
            }
            words.resize(words.len() * 2, 0);
        }
        false
    };
    if !read {
        return None;
    }

    let base = words.as_ptr().cast::<u8>();
    let mut offset = 0usize;
    loop {
        // SAFETY: each offset is a record start the kernel's own table
        // reports, inside the buffer that was just filled.
        let process = unsafe { &*(base.add(offset) as *const ProcessInfo) };
        let threads =
            unsafe { base.add(offset + std::mem::size_of::<ProcessInfo>()) as *const ThreadInfo };
        for index in 0..process.number_of_threads as usize {
            let thread = unsafe { &*threads.add(index) };
            if thread.client_id.thread == tid as usize {
                return Some(thread.context_switches as u64);
            }
        }
        if process.next_entry_offset == 0 {
            return None;
        }
        offset += process.next_entry_offset as usize;
    }
}

/// IMP-004 on Windows: a named-pipe listener has no descriptor to poll, so
/// the accept loop used to sleep 10 ms between looks at it, a hundred
/// wakeups a second with nothing connected. The loop now waits for the
/// listener's accept thread to hand it a connection, so the daemon's
/// serving thread is never scheduled in while nothing happens. Counted
/// with the kernel's per-thread context switches.
#[cfg(windows)]
#[test]
fn an_idle_accept_loop_on_windows_is_not_woken_by_a_timer() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;

    let dir = temp_dir();
    let path = dir.path().join("idle-accept-win.sock");
    let mut server = MuxServer::bind(&path).expect("bind");
    server.set_idle_backstops(Duration::from_secs(3600), Duration::from_secs(3600));
    let signal = server.shutdown_signal();
    let (id_tx, id_rx) = channel();
    let serving = std::thread::spawn(move || {
        // SAFETY: reads the calling thread's own id.
        id_tx
            .send(unsafe { GetCurrentThreadId() })
            .expect("the id reaches the test");
        server.run();
    });
    let tid = id_rx.recv().expect("the serving thread's id");

    // Let it settle into its wait before the first reading.
    std::thread::sleep(Duration::from_millis(500));
    let before = thread_context_switches(tid).expect("the serving thread is listed");
    std::thread::sleep(Duration::from_secs(10));
    let during = thread_context_switches(tid).expect("the serving thread is still listed");

    signal.request();
    assert!(join_bounded(serving, crate::mux::test_wait::CEILING));
    eprintln!(
        "an idle Windows accept loop was switched {} times in 10 s",
        during - before
    );
    assert!(
        during - before < 10,
        "an idle accept loop was switched {} times in 10 s",
        during - before
    );
}

/// A listener fault still ends the daemon with its final save (Windows).
/// The accept thread reports the fault and the loop takes the fault path
/// from that report. A real fault cannot be made from outside a named
/// pipe, so the report is sent the way the thread sends it. Bounded like
/// the Unix sibling: a regression that wedges the exit fails here instead
/// of hanging.
#[cfg(windows)]
#[test]
fn an_accept_fault_on_windows_still_performs_the_final_save() {
    use crate::mux::persist::{load_or_quarantine, state_file_in, Loaded};

    let dir = temp_dir();
    let path = dir.path().join("fault-win.sock");
    let state_path = state_file_in(&dir.path().join("state"), &path);
    let server = MuxServer::bind(&path).expect("bind");
    let injector = server.accept_fault_injector();
    let fault_save_path = state_path.clone();
    let serving = std::thread::spawn(move || server.run_persisting(fault_save_path));
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");
    client
        .send_checked("new-session -s kept")
        .expect("mutation lands");
    drop(client);
    std::thread::sleep(Duration::from_millis(200));

    injector.inject(std::io::Error::other("injected listener fault"));

    let (exited_tx, exited_rx) = channel();
    let mut serving = Some(serving);
    std::thread::spawn(move || {
        if let Some(handle) = serving.take() {
            let _ = handle.join();
        }
        let _ = exited_tx.send(());
    });
    let deadline = crate::mux::test_wait::CEILING;
    assert!(
        exited_rx.recv_timeout(deadline).is_ok(),
        "the fault exit is held open past {deadline:?}"
    );
    match load_or_quarantine(&state_path) {
        Loaded::State(state) => assert_eq!(
            state.sessions.len(),
            1,
            "the fault-exit save captured the session"
        ),
        Loaded::Fresh | Loaded::Quarantined { .. } | Loaded::Unmovable { .. } => panic!(
            "no state was saved on the listener fault at {}",
            state_path.display()
        ),
    }
}

/// The cadence worker's handles for a test that drives the loop on a clock
/// of its own, so no other server's output or command reaches it. Both
/// backstops are an hour away: a loop that still reacts does so because
/// something woke it.
fn parked_cadence(
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    output_epoch: OutputEpoch,
    shutdown: ShutdownSignal,
    clock: crate::mux::background::Clock,
    idle: Arc<IdleCounters>,
) -> CadenceHandles {
    CadenceHandles {
        tree: Arc::clone(tree),
        clients: Arc::clone(clients),
        engine: crate::mux::scrape::ScrapeEngine::bundled(),
        shutdown,
        config: None,
        persist_tx: None,
        output_epoch,
        exit_request: Arc::default(),
        persisting: false,
        reap_interval: Duration::from_secs(3600),
        scrape_backstop: Duration::from_secs(3600),
        clock,
        idle,
    }
}

/// A tally on `clock`, so a pane's output wakes only a worker parked on
/// that clock.
#[cfg(unix)]
fn tally_on(clock: &crate::mux::background::Clock) -> OutputEpoch {
    Arc::new(crate::mux::server::broadcast::OutputTally::on(Arc::clone(
        clock,
    )))
}

/// Give `pane` the output sink a running server gives it, on `epoch`.
#[cfg(unix)]
fn wire_pane_output(
    tree: &Arc<Mutex<MuxTree>>,
    clients: &Clients,
    pane: PaneId,
    epoch: &OutputEpoch,
) {
    let sink = pane_output_sink(clients, pane, epoch);
    tree.lock()
        .pane_mut(pane)
        .expect("the pane")
        .on_output_sink(OutputSink(Arc::new(sink)));
}

/// IMP-004: with nothing to do, the cadence worker has no deadline at all.
/// It used to keep a one-second scrape tick and a five-second progress tick
/// whether or not anything had changed, and those were most of what an idle
/// daemon paid. One scrape runs at startup; after it, with no output and no
/// command, nothing ends its sleep.
#[test]
fn an_idle_cadence_worker_parks_until_something_wakes_it() {
    let (tree, clients) = quiet_harness();
    let clock = Arc::new(crate::mux::background::Signal::new());
    let shutdown = ShutdownSignal::new().expect("a wake pipe");
    let idle: Arc<IdleCounters> = Arc::default();
    let handles = parked_cadence(
        &tree,
        &clients,
        Arc::default(),
        shutdown.clone(),
        clock.clone(),
        Arc::clone(&idle),
    );
    let worker = std::thread::spawn(move || run_cadence_loop(&handles));

    std::thread::sleep(Duration::from_millis(2500));
    let deadlines = idle.cadence_deadlines.load(Ordering::Relaxed);
    let scrapes = idle.scrapes.load(Ordering::Relaxed);
    let progress = idle.progress_deadlines.load(Ordering::Relaxed);

    shutdown.request();
    clock.wake();
    assert!(join_bounded(worker, crate::mux::test_wait::CEILING));

    assert_eq!(
        deadlines, 0,
        "a deadline ended the worker's sleep with nothing to do"
    );
    assert_eq!(
        scrapes, 1,
        "one scrape at startup, then none without output or a command"
    );
    assert_eq!(
        progress, 0,
        "the progress interval was armed with no claimed pane running"
    );
}

/// Output is what the scrape pass reads. A pane that prints wakes the
/// cadence worker, which scrapes once the interval allows; before it prints
/// and after it stops, the worker is parked. The worker and the pane's
/// output share a clock of their own, so the output is the only thing that
/// reaches the worker.
#[cfg(unix)]
#[test]
fn pane_output_wakes_the_cadence_worker_for_a_scrape() {
    use std::str::FromStr as _;

    let (tree, clients) = harness();
    // The pane prints only once the test opens the gate. The pane's clock
    // starts at dispatch, the test's at the worker, and a spawn gap past
    // ~0.8 s used to deliver `hi` inside the 1.2 s startup window — under
    // the suite's concurrent pane storm that made `before` read two
    // scrapes and failed the first assert. A gate file makes "before the
    // pane printed" a state the fixture controls, not a wall-clock
    // coincidence.
    let print_flag = std::env::temp_dir().join(format!(
        "par-mux-cadence-print-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("the clock is set")
            .as_nanos()
    ));
    dispatch(
        &format!(
            "new-session -s s -x 80 -y 24 -- /bin/sh -c 'while [ ! -f \"$0\" ]; do sleep 0.05; done; echo hi; sleep 300' {}",
            print_flag.display()
        ),
        1,
        &tree,
        &clients,
        None,
    );
    let clock = Arc::new(crate::mux::background::Signal::new());
    let epoch = tally_on(&clock);
    wire_pane_output(
        &tree,
        &clients,
        PaneId::from_str("%0").expect("a pane id"),
        &epoch,
    );
    let shutdown = ShutdownSignal::new().expect("a wake pipe");
    let idle: Arc<IdleCounters> = Arc::default();
    let handles = parked_cadence(
        &tree,
        &clients,
        Arc::clone(&epoch),
        shutdown.clone(),
        clock.clone(),
        Arc::clone(&idle),
    );
    let worker = std::thread::spawn(move || run_cadence_loop(&handles));

    // The startup scrape has run, and the pane has printed nothing.
    std::thread::sleep(Duration::from_millis(1200));
    let before = idle.scrapes.load(Ordering::Relaxed);
    // Open the gate: the pane prints ~50 ms after this write, strictly
    // after the sample that must find it absent.
    std::fs::write(&print_flag, b"go").expect("the print gate opens");
    let deadline = Instant::now() + crate::mux::test_wait::CEILING;
    while idle.scrapes.load(Ordering::Relaxed) == before && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let at_print = idle.scrapes.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(1500));
    let after = idle.scrapes.load(Ordering::Relaxed);

    shutdown.request();
    clock.wake();
    assert!(join_bounded(worker, crate::mux::test_wait::CEILING));

    assert_eq!(
        before, 1,
        "the startup scrape, and no other before the pane printed"
    );
    assert_eq!(
        at_print, 2,
        "the pane's output woke the worker for one scrape"
    );
    assert_eq!(
        after, 2,
        "a pane that has stopped printing is not scraped again"
    );
    let _ = std::fs::remove_file(&print_flag);
}

/// A pane that floods costs the cadence worker one scrape per interval and
/// one pass per scrape. The output wake is coalesced: the first chunk after
/// a scrape wakes the worker and the rest only count, where one wake per
/// chunk would run a pass for each of them.
#[cfg(unix)]
#[test]
fn a_flooding_pane_costs_one_scrape_per_interval() {
    use std::str::FromStr as _;

    let (tree, clients) = harness();
    dispatch(
        "new-session -s s -x 80 -y 24 -- /bin/sh -c 'yes & sleep 4; kill $!'",
        1,
        &tree,
        &clients,
        None,
    );
    let clock = Arc::new(crate::mux::background::Signal::new());
    let epoch = tally_on(&clock);
    wire_pane_output(
        &tree,
        &clients,
        PaneId::from_str("%0").expect("a pane id"),
        &epoch,
    );
    let shutdown = ShutdownSignal::new().expect("a wake pipe");
    let idle: Arc<IdleCounters> = Arc::default();
    let handles = parked_cadence(
        &tree,
        &clients,
        Arc::clone(&epoch),
        shutdown.clone(),
        clock.clone(),
        Arc::clone(&idle),
    );
    let worker = std::thread::spawn(move || run_cadence_loop(&handles));

    // Four seconds of output, then a pane that has exited.
    std::thread::sleep(Duration::from_millis(4500));
    let scrapes = idle.scrapes.load(Ordering::Relaxed);
    let passes = idle.passes.load(Ordering::Relaxed);

    shutdown.request();
    clock.wake();
    assert!(join_bounded(worker, crate::mux::test_wait::CEILING));

    assert!(
        (3..=8).contains(&scrapes),
        "about one scrape per second of output, got {scrapes}"
    );
    assert!(
        passes <= scrapes * 3 + 8,
        "one pass per scrape under a flood, got {passes} passes for {scrapes} scrapes"
    );
}

/// A claim whose agent is gone is cleared by the scrapes alone. The first
/// finds the agent absent; a second, one interval later, confirms it. That
/// second scrape is a deadline, because a dead agent sends no output and
/// no command, and the deadline stays armed only while a claim waits on
/// it. The progress interval is armed meanwhile: a claimed pane is running.
#[cfg(unix)]
#[test]
fn a_dead_agent_is_cleared_by_the_confirm_scrape_without_further_output() {
    use crate::mux::hooks::handle_report;
    use std::str::FromStr as _;

    let (tree, clients) = harness();
    dispatch(
        "new-session -s s -x 80 -y 24 -- /bin/sleep 60",
        1,
        &tree,
        &clients,
        None,
    );
    let pane_id = PaneId::from_str("%0").expect("a pane id");
    let report = r#"{"id":1,"method":"pane.report_agent","params":{"pane_id":"%0","agent":"kimi","state":"working","seq":1,"source":"par-mux:test"}}"#;
    let (reply, _) = handle_report(report, &tree);
    assert!(reply.contains("\"result\":\"ok\""), "{reply}");

    // Scrape 1 must not answer Unknown: a first scrape that cannot prove
    // anything (the sleep's argv unreadable mid-exec, the fresh-spawn
    // window) records no liveness miss, so no confirm deadline is armed
    // and the claim waits for the hour backstop — the mechanism the
    // unknown-first-scrape tick test pins, and the only way this test
    // can fail its first assert. Start the worker only once the real
    // table names the sleep, the wait
    // the_real_table_keeps_a_claim_for_a_process_in_the_pane_tree uses.
    let child = tree
        .lock()
        .pane(pane_id)
        .expect("pane exists")
        .child_pid()
        .expect("the pane spawned a child");
    let settled_by = Instant::now() + crate::mux::test_wait::CEILING;
    loop {
        match crate::mux::foreground::ProcessTable::snapshot()
            .map(|table| table.agent_alive(child, "sleep"))
        {
            Some(crate::mux::foreground::Liveness::Matches) => break,
            _ if Instant::now() >= settled_by => {
                panic!("the sleep stand-in never became visible to the real process table")
            }
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let clock = Arc::new(crate::mux::background::Signal::new());
    let shutdown = ShutdownSignal::new().expect("a wake pipe");
    let idle: Arc<IdleCounters> = Arc::default();
    let handles = parked_cadence(
        &tree,
        &clients,
        Arc::default(),
        shutdown.clone(),
        clock.clone(),
        Arc::clone(&idle),
    );
    let worker = std::thread::spawn(move || run_cadence_loop(&handles));

    let deadline = Instant::now() + crate::mux::test_wait::CEILING;
    let mut cleared = false;
    while Instant::now() < deadline {
        cleared = tree
            .lock()
            .pane(pane_id)
            .is_some_and(|pane| pane.agent_claim().is_none());
        if cleared {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The claim is cleared inside the scrape; the worker counts the scrape
    // once the pass is done.
    std::thread::sleep(Duration::from_millis(100));
    let progress = idle.progress_deadlines.load(Ordering::Relaxed);
    let scrapes = idle.scrapes.load(Ordering::Relaxed);

    shutdown.request();
    clock.wake();
    assert!(join_bounded(worker, crate::mux::test_wait::CEILING));

    assert!(
        cleared,
        "the claim outlived its agent: no second scrape confirmed the mismatch"
    );
    assert_eq!(
        scrapes, 2,
        "one scrape found the agent gone and one confirmed it"
    );
    assert!(
        progress >= 1,
        "the progress interval was not armed while a claimed pane was running"
    );
}

/// IMP-004: a pane whose process exits is reaped by the wake of its exit,
/// not found by the periodic pass, which is an hour away here. An embedded
/// server without a published config holds a dead pane, so what the wake
/// did is mark the pane dead. On Windows the wake is the threadpool wait
/// on the process handle: the ConPTY reader never reports the exit.
#[test]
fn a_pane_whose_process_exits_is_reaped_by_the_wake() {
    let dir = temp_dir();
    let path = dir.path().join("reap-wake.sock");
    let mut server = MuxServer::bind(&path).expect("bind");
    server.set_idle_backstops(Duration::from_secs(3600), Duration::from_secs(3600));
    let signal = server.shutdown_signal();
    let serving = std::thread::spawn(move || server.run());
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");
    // A process that leaves on its own: a shell nap on Unix, and two pings
    // on Windows, where cmd.exe has no sleep.
    #[cfg(unix)]
    let command = "/bin/sh -c 'sleep 0.2'";
    #[cfg(windows)]
    let command = "ping -n 2 127.0.0.1";
    client
        .send_ok(&format!("new-session -s s -x 80 -y 24 -- {command}"))
        .expect("new-session");

    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut reaped = false;
    while std::time::Instant::now() < deadline {
        let panes = client
            .send_ok("list-panes -a -F '#{pane_id} #{pane_dead}'")
            .expect("list-panes");
        if panes.is_empty() || panes.iter().any(|line| line.ends_with(" 1")) {
            reaped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    signal.request();
    assert!(join_bounded(serving, crate::mux::test_wait::CEILING));
    assert!(
        reaped,
        "the exited pane was not reaped within 10 s: the wake of its exit \
         never reached the cadence worker"
    );
}

/// IMP-004: the host-probe and badge workers sleep until their next sweep
/// on the background clock, so a shutdown wake is what ends them. The next
/// probe is 30 s away, well past the join bound the daemon allows it.
#[test]
fn a_background_wake_ends_the_host_probe_and_badge_workers() {
    let (tree, clients) = quiet_harness();
    let shutdown = Arc::new(AtomicBool::new(false));
    let probe = crate::mux::host_probe::spawn_host_probe_worker(
        Arc::clone(&tree),
        Arc::clone(&shutdown),
        Arc::clone(&clients),
    )
    .expect("the probe thread starts");
    let badges = crate::mux::git_status::spawn_badge_refresher(
        Arc::clone(&tree),
        Arc::clone(&shutdown),
        None,
    )
    .expect("the badge thread starts");
    std::thread::sleep(Duration::from_millis(300));

    shutdown.store(true, Ordering::Relaxed);
    crate::mux::background::wake();

    assert!(
        join_bounded(probe, PROBE_JOIN_BOUND),
        "the host-probe worker ended on the wake"
    );
    assert!(
        join_bounded(badges, BADGE_JOIN_BOUND),
        "the badge worker ended on the wake"
    );
}

/// IMP-004: the persist worker waits on its inbox and on its exit signal,
/// and on nothing else (it used to wake every 200 ms to look at the
/// shutdown flag). A connected client holds an inbox sender, so the inbox
/// never closes under it; the signal ends the wait while one is held.
#[test]
fn the_persist_worker_exits_on_its_signal_while_a_sender_is_held() {
    let (tx, rx) = crossbeam_channel::unbounded::<(u64, SaveOrigin, PersistState)>();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    let worker = std::thread::spawn(move || {
        persist_worker_loop(
            rx,
            exit_rx,
            Path::new("/nonexistent-par-mux-exit-signal-test"),
            move |_origin: SaveOrigin, _state: PersistState, _path| {
                counted.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            || {},
        )
    });
    let state = PersistState {
        workspaces: Vec::new(),
        active_workspace: None,
        format_version: crate::mux::persist::FORMAT_VERSION,
        saved_at_unix_ms: 1,
        next_ids: (0, 0, 0, 0),
        sessions: Vec::new(),
        buffers: std::collections::HashMap::new(),
        persist_nonce: None,
    };
    tx.send((1, SaveOrigin::Command, state))
        .expect("worker owns the receiver");

    exit_tx.send(()).expect("worker owns the exit receiver");

    assert!(
        join_bounded(worker, crate::mux::test_wait::CEILING),
        "the signal ended the worker while a sender was still held"
    );
    assert_eq!(
        writes.load(Ordering::Relaxed),
        1,
        "the queued save was written before the worker left"
    );
    drop(tx);
}

/// A pane reaped the moment its output ends still records its exit code.
/// A child's exit status can lag its last closed descriptor by a moment,
/// so a reaper that runs at once (the exit callback wakes it) can ask the
/// OS before the status exists. The code must not be lost: an exited pane
/// would otherwise be held as "code unknown" for good, and a client
/// showing "Process exited (code N)" would never learn N. The reaping
/// itself is not delayed by more than the old reaper's interval.
#[cfg(unix)]
#[test]
fn a_pane_reaped_at_its_exit_still_records_its_exit_code() {
    let dir = temp_dir();
    let path = dir.path().join("exit-code.sock");
    let server = MuxServer::bind(&path).expect("bind");
    let signal = server.shutdown_signal();
    let serving = std::thread::spawn(move || server.run());
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");

    const PANES: usize = 25;
    for round in 0..PANES {
        client
            .send_ok(&format!(
                "new-session -s s{round} -x 80 -y 24 -- /bin/sh -c 'exit 7'"
            ))
            .expect("new-session");
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let mut lines = Vec::new();
    while std::time::Instant::now() < deadline {
        lines = client
            .send_ok("list-panes -a -F '#{pane_id} #{pane_dead} #{pane_exit_code}'")
            .expect("list-panes");
        if lines.iter().all(|line| line.ends_with(" 1 7")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    signal.request();
    assert!(join_bounded(serving, crate::mux::test_wait::CEILING));
    assert_eq!(lines.len(), PANES, "every pane is held: {lines:?}");
    let lost: Vec<&String> = lines
        .iter()
        .filter(|line| !line.ends_with(" 1 7"))
        .collect();
    assert!(
        lost.is_empty(),
        "an exited pane without its exit code: {lost:?}"
    );
}

/// The same race in the shape that showed it: a pane respawned into a
/// command that exits at once. The exit callback wakes the reaper before
/// the child's status can be read, and the reaper used to record the pane
/// as exited with no code. Reproduced before the fix as 5 of 40 panes in
/// one run with no code; a clean run does not prove the fix by itself, the
/// core test on the grace does.
#[cfg(unix)]
#[test]
fn a_respawned_pane_reaped_at_its_exit_still_records_its_exit_code() {
    let dir = temp_dir();
    let path = dir.path().join("respawn-exit-code.sock");
    let server = MuxServer::bind(&path).expect("bind");
    let signal = server.shutdown_signal();
    let serving = std::thread::spawn(move || server.run());
    let mut client = crate::mux::MuxClient::connect(&path).expect("client connects");

    let mut without_code = Vec::new();
    for round in 0..40 {
        client
            .send_ok(&format!("new-session -s s{round}"))
            .expect("new-session");
        let pane = format!("%{round}");
        client
            .send_ok(&format!("respawn-pane -k -t {pane} sh -c 'exit 7'"))
            .expect("respawn");
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        let mut state = String::new();
        while std::time::Instant::now() < deadline {
            let rows = client
                .send_ok(&format!(
                    "list-panes -t {pane} -F '#{{pane_dead}} #{{pane_exit_code}}'"
                ))
                .expect("list-panes");
            state = rows.first().cloned().unwrap_or_default();
            if state.starts_with('1') {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if state.trim() != "1 7" {
            without_code.push((pane, state));
        }
    }

    signal.request();
    assert!(join_bounded(serving, crate::mux::test_wait::CEILING));
    assert!(
        without_code.is_empty(),
        "panes reaped at their exit without the exit code: {without_code:?}"
    );
}

// ---- Idle connections: wake on an event, never on a timer ----

/// How many times the process's thread named `comm` voluntarily gave up
/// the CPU (procfs). Linux only; `comm` is cut at 15 bytes.
#[cfg(target_os = "linux")]
fn voluntary_switches(comm: &str) -> Option<u64> {
    for entry in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
        let Ok(name) = std::fs::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if name.trim() != comm {
            continue;
        }
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let line = status
            .lines()
            .find(|line| line.starts_with("voluntary_ctxt_switches:"))?;
        return line.split(':').nth(1)?.trim().parse().ok();
    }
    None
}

/// A connection's writer sleeps until something is queued. It used to wake
/// every 200 ms to look at the eviction flag, which for an attached client
/// that sends nothing was five of its ten wakeups a second.
#[cfg(target_os = "linux")]
#[test]
fn an_idle_writer_thread_does_not_wake() {
    use crate::mux::ipc::{accept_connection, bind_local_listener, connect_local_stream};

    let dir = temp_dir();
    let path = dir.path().join("idle-writer.sock");
    let listener = bind_local_listener(&path).expect("binds the test listener");
    let _peer = connect_local_stream(&path).expect("connects");
    let (mut sink, _abort) = accept_connection(&listener).expect("accepts");
    let (tx, rx) = client_channel();
    let (_evict_tx, evict_rx) = crossbeam_channel::bounded(1);
    let evicted = Arc::new(AtomicBool::new(false));
    let writer = std::thread::Builder::new()
        .name("pm-idle-wprobe".into())
        .spawn(move || {
            write_client_queue(
                &mut sink,
                rx,
                evict_rx,
                Arc::default(),
                evicted,
                (Arc::default(), 0),
                Arc::default(),
            )
        })
        .expect("spawns the probe writer");

    // Let it park on its empty queue before the first reading.
    std::thread::sleep(Duration::from_millis(400));
    let before = voluntary_switches("pm-idle-wprobe").expect("the probe is listed");
    std::thread::sleep(Duration::from_secs(1));
    let during = voluntary_switches("pm-idle-wprobe").expect("the probe is still listed");

    // A final item ends it.
    let _ = tx.send(final_item(""));
    assert!(join_bounded(writer, crate::mux::test_wait::CEILING));
    assert!(
        during - before <= 2,
        "an idle writer gave up the CPU {} times in 1 s",
        during - before
    );
}

/// `wait_readable`'s outcome as the line reader reports it.
#[cfg(all(target_os = "linux", unix))]
impl From<Waited> for Polled {
    fn from(waited: Waited) -> Self {
        match waited {
            Waited::Readable => Polled::Readable,
            Waited::Woken => Polled::Woken,
            Waited::TimedOut => Polled::TimedOut,
        }
    }
}

/// A connection's reader parks on its socket and a wake pipe. It used to wake
/// every 200 ms on a recv timeout to look at the eviction flag.
#[cfg(all(target_os = "linux", unix))]
#[test]
fn an_idle_reader_thread_does_not_wake() {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixStream;

    let (mut daemon_side, _peer) = UnixStream::pair().expect("a socket pair");
    let evicted = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(crate::mux::server::wake::WakePipe::new().expect("a wake pipe"));
    let parked = Arc::clone(&evicted);
    let parked_wake = Arc::clone(&wake);
    let socket_fd = daemon_side.as_raw_fd();
    let reader = std::thread::Builder::new()
        .name("pm-idle-rprobe".into())
        .spawn(move || {
            let mut lines = PolledLines::new();
            let _ = lines.read_line(
                &mut daemon_side,
                &parked,
                PARTIAL_LINE_STALL,
                None,
                |timeout| {
                    wait_readable(
                        [socket_fd, parked_wake.read_raw_fd()],
                        timeout.unwrap_or(Duration::MAX),
                    )
                    .into()
                },
                || {},
            );
        })
        .expect("spawns the probe reader");

    // Let it park before the first reading.
    std::thread::sleep(Duration::from_millis(400));
    let before = voluntary_switches("pm-idle-rprobe").expect("the probe is listed");
    std::thread::sleep(Duration::from_secs(1));
    let during = voluntary_switches("pm-idle-rprobe").expect("the probe is still listed");

    // An eviction wakes it.
    evicted.store(true, Ordering::Relaxed);
    wake.wake();
    assert!(join_bounded(reader, crate::mux::test_wait::CEILING));
    assert!(
        during - before <= 2,
        "an idle reader gave up the CPU {} times in 1 s",
        during - before
    );
}

/// A pane endpoint's accept thread parks on its listener until a connection
/// comes. It used to sleep 100 ms between nonblocking accepts: ten wakeups a
/// second for every pane of a `--pane-endpoints` daemon, with nothing
/// connecting. The probe thread is the test's own and runs the endpoint's
/// loop with the wait the platform gives it.
#[cfg(target_os = "linux")]
#[test]
fn an_idle_pane_endpoint_accept_thread_does_not_wake() {
    use crate::mux::ipc::{bind_local_listener, connect_local_stream};
    use interprocess::local_socket::ListenerNonblockingMode;
    use std::str::FromStr as _;

    let dir = temp_dir();
    let path = dir.path().join("idle-endpoint.sock");
    let listener = bind_local_listener(&path).expect("binds the endpoint");
    listener
        .set_nonblocking(ListenerNonblockingMode::Accept)
        .expect("the listener was just bound");
    let (tx, rx) = pane_endpoint_channel();
    let closed = Arc::new(AtomicBool::new(false));
    let parked_closed = Arc::clone(&closed);
    let pane_id = PaneId::from_str("%0").expect("a pane id");
    let wait = endpoint_wait();
    let wake = match &wait {
        EndpointWait::Parked(pipe) => Some(Arc::clone(pipe)),
        EndpointWait::Poll => None,
    };
    let acceptor = std::thread::Builder::new()
        .name("pm-idle-eprobe".into())
        .spawn(move || accept_pane_connections(listener, pane_id, tx, parked_closed, wait))
        .expect("spawns the probe acceptor");

    // Let it park before the first reading.
    std::thread::sleep(Duration::from_millis(400));
    let before = voluntary_switches("pm-idle-eprobe").expect("the probe is listed");
    std::thread::sleep(Duration::from_secs(1));
    let during = voluntary_switches("pm-idle-eprobe").expect("the probe is still listed");

    // A connection still reaches the server half.
    let _client = connect_local_stream(&path).expect("connects");
    let (_, _, forwarded) = rx
        .inner
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("forwarded");
    assert_eq!(forwarded, PaneId::from_str("%0").expect("a pane id"));

    // A close request ends it, the way `PaneEndpoint`'s drop makes one.
    closed.store(true, Ordering::Relaxed);
    if let Some(pipe) = wake {
        pipe.wake();
    }
    assert!(join_bounded(acceptor, crate::mux::test_wait::CEILING));
    assert!(
        during - before <= 2,
        "an idle endpoint accept thread gave up the CPU {} times in 1 s",
        during - before
    );
}

/// Dropping a pane endpoint ends its accept thread: the drop sets the
/// closed flag, wakes a parked thread and joins it. A drop that could not
/// reach its parked thread shows here as a join that never returns.
#[cfg(unix)]
#[test]
fn dropping_a_pane_endpoint_ends_its_accept_thread() {
    use std::str::FromStr as _;

    let dir = temp_dir();
    let control = dir.path().join("endpoint-drop.sock");
    let (tx, _rx) = pane_endpoint_channel();
    let endpoints = (0..12)
        .map(|n| {
            let pane_id = PaneId::from_str(&format!("%{n}")).expect("a pane id");
            PaneEndpoint::bind(&control, pane_id, tx.clone())
        })
        .collect::<Result<Vec<_>, _>>()
        .expect("binds");
    let paths: Vec<_> = endpoints
        .iter()
        .map(|endpoint| endpoint.socket_path.clone())
        .collect();

    // Let every accept thread park before the drops.
    std::thread::sleep(Duration::from_millis(300));
    let dropping = std::thread::spawn(move || drop(endpoints));
    assert!(
        join_bounded(dropping, crate::mux::test_wait::CEILING),
        "dropping 12 endpoints returned: each parked accept thread was woken and joined"
    );
    assert!(
        paths.iter().all(|path| !path.exists()),
        "every endpoint socket is unlinked on drop"
    );
}

/// A helper for the polled reader over a socket pair: the daemon side is
/// read through [`PolledLines`] with a real wake pipe, the peer side is
/// returned to the test to write from.
#[cfg(all(target_os = "linux", unix))]
fn polled_pair() -> (
    std::os::unix::net::UnixStream,
    std::os::unix::net::UnixStream,
    Arc<AtomicBool>,
    Arc<crate::mux::server::wake::WakePipe>,
) {
    let (daemon_side, peer) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
    let evicted = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(crate::mux::server::wake::WakePipe::new().expect("a wake pipe"));
    (daemon_side, peer, evicted, wake)
}

/// One `PolledLines::read_line` on `socket`, parking on the socket and the
/// wake pipe with no tick.
#[cfg(all(target_os = "linux", unix))]
fn polled_read_line(
    socket: &mut std::os::unix::net::UnixStream,
    lines: &mut PolledLines,
    evicted: &AtomicBool,
    wake: &crate::mux::server::wake::WakePipe,
    stall: Duration,
) -> ControlLine {
    use std::os::fd::AsRawFd as _;

    let socket_fd = socket.as_raw_fd();
    lines.read_line(
        socket,
        evicted,
        stall,
        None,
        |timeout| {
            wait_readable(
                [socket_fd, wake.read_raw_fd()],
                timeout.unwrap_or(Duration::MAX),
            )
            .into()
        },
        || {},
    )
}

/// The polled reader keeps a line whose bytes arrive in pieces, as long as
/// each piece comes within the stall bound, and closes a line that stalls.
#[cfg(all(target_os = "linux", unix))]
#[test]
fn a_polled_reader_keeps_a_trickled_line_and_closes_a_stalled_one() {
    use std::io::Write as _;

    let stall = Duration::from_millis(400);
    let (mut socket, mut peer, evicted, wake) = polled_pair();
    let mut lines = PolledLines::new();
    let mut trickle_peer = peer.try_clone().expect("clones the peer");
    let trickle = std::thread::spawn(move || {
        for piece in ["list-", "ses", "sions", "\n"] {
            let peer = &mut trickle_peer;
            peer.write_all(piece.as_bytes()).expect("writes a piece");
            std::thread::sleep(stall / 3);
        }
    });
    let line = polled_read_line(&mut socket, &mut lines, &evicted, &wake, stall);
    assert_eq!(
        line,
        ControlLine::Line("list-sessions\n".into()),
        "{line:?}"
    );
    trickle.join().expect("the peer thread ends");

    // A line that stops arriving is closed at the stall bound, not before.
    peer.write_all(b"partial").expect("writes a partial line");
    let started = std::time::Instant::now();
    let line = polled_read_line(&mut socket, &mut lines, &evicted, &wake, stall);
    assert_eq!(line, ControlLine::Closed, "{line:?}");
    assert!(
        started.elapsed() >= stall,
        "closed before the stall bound: {:?}",
        started.elapsed()
    );
}

/// One socket read can carry several commands: the lines already read are
/// used before the reader waits again, or a pipelined client would wait on
/// itself.
#[cfg(all(target_os = "linux", unix))]
#[test]
fn a_polled_reader_uses_the_bytes_it_already_has_before_waiting() {
    use std::io::Write as _;

    let (mut socket, mut peer, evicted, wake) = polled_pair();
    peer.write_all(b"one\ntwo\nthree\n")
        .expect("writes three lines at once");
    let mut lines = PolledLines::new();
    // The first read happens once the socket is readable; every later wait
    // is a failure, since nothing more arrives.
    let mut waits = 0;
    {
        use std::os::fd::AsRawFd as _;
        let socket_fd = socket.as_raw_fd();
        let mut read = |lines: &mut PolledLines| {
            lines.read_line(
                &mut socket,
                &evicted,
                PARTIAL_LINE_STALL,
                None,
                |timeout| {
                    waits += 1;
                    assert!(waits == 1, "waited {waits} times for buffered lines");
                    wait_readable(
                        [socket_fd, wake.read_raw_fd()],
                        timeout.unwrap_or(Duration::MAX),
                    )
                    .into()
                },
                || {},
            )
        };
        for expected in ["one\n", "two\n", "three\n"] {
            assert_eq!(
                read(&mut lines),
                ControlLine::Line(expected.into()),
                "{expected:?}"
            );
        }
    }
    assert_eq!(waits, 1);
}

/// The end of the output with a line left unterminated still yields that
/// line, as the timeout-based reader does.
#[cfg(all(target_os = "linux", unix))]
#[test]
fn a_polled_reader_returns_an_unterminated_last_line_at_eof() {
    use std::io::Write as _;

    let (mut socket, mut peer, evicted, wake) = polled_pair();
    peer.write_all(b"tail")
        .expect("writes an unterminated line");
    drop(peer);
    let mut lines = PolledLines::new();
    assert_eq!(
        polled_read_line(&mut socket, &mut lines, &evicted, &wake, PARTIAL_LINE_STALL),
        ControlLine::Line("tail".into())
    );
    assert_eq!(
        polled_read_line(&mut socket, &mut lines, &evicted, &wake, PARTIAL_LINE_STALL),
        ControlLine::Closed
    );
}

/// The stall bound holds for the connection's own eviction wake too: an
/// eviction that lands while a line is partly received ends the connection
/// at once, without waiting for the stall.
#[cfg(all(target_os = "linux", unix))]
#[test]
fn an_eviction_ends_a_polled_reader_at_once() {
    use std::io::Write as _;

    let (mut socket, mut peer, evicted, wake) = polled_pair();
    peer.write_all(b"partial").expect("writes a partial line");
    let mut lines = PolledLines::new();
    let parked = Arc::clone(&evicted);
    let parked_wake = Arc::clone(&wake);
    let reader = std::thread::spawn(move || {
        polled_read_line(
            &mut socket,
            &mut lines,
            &parked,
            &parked_wake,
            Duration::from_secs(60),
        )
    });
    std::thread::sleep(Duration::from_millis(200));
    let evicted_at = std::time::Instant::now();
    evicted.store(true, Ordering::Relaxed);
    wake.wake();
    assert_eq!(
        reader.join().expect("the reader returns"),
        ControlLine::Closed
    );
    assert!(
        // timing: relative to the 60 s read timeout an unwoken reader waits out.
        evicted_at.elapsed() < Duration::from_secs(30),
        "the eviction took {:?} to reach the reader",
        evicted_at.elapsed()
    );
}

/// A registered client that reads nothing is evicted as soon as its queue
/// crosses the byte budget, and learns of it at once: the evictor wakes its
/// parked reader and writer instead of waiting for their polls.
#[cfg(unix)]
#[test]
fn an_idle_client_is_evicted_within_two_seconds_of_overflowing_its_queue() {
    use crate::mux::ipc::{bind_local_listener, connect_local_stream};
    use std::io::{BufRead, BufReader, Write};

    let dir = temp_dir();
    let path = dir.path().join("evict-at-once.sock");
    let listener = bind_local_listener(&path).expect("binds the test listener");
    let (tree, clients) = harness();
    let (tree, registry) = (Arc::clone(&tree), Arc::clone(&clients));
    std::thread::spawn(move || {
        if let Ok((stream, abort)) = crate::mux::ipc::accept_connection(&listener) {
            handle_client(
                stream,
                tree,
                registry,
                None,
                None,
                abort,
                None,
                std::sync::Arc::default(),
                None,
                None,
            );
        }
    });

    let mut client = connect_local_stream(&path).expect("connects");
    let reader_half = client.try_clone().expect("clones the client stream");
    client
        .write_all(b"list-sessions\n")
        .expect("sends a command");
    let (eof_tx, eof_rx) = channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(reader_half);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = eof_tx.send(std::time::Instant::now());
    });
    let registered = std::time::Instant::now() + Duration::from_secs(30);
    while clients.lock().is_empty() {
        assert!(
            std::time::Instant::now() < registered,
            "the client never registered"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Let its threads park on an empty queue and a silent socket.
    std::thread::sleep(Duration::from_millis(300));

    let overflowed_at = std::time::Instant::now();
    let line = "x".repeat(64 * 1024);
    while !clients.lock().is_empty() {
        assert!(
            overflowed_at.elapsed() < crate::mux::test_wait::CEILING,
            "the queue never crossed its budget"
        );
        push_to_clients(&clients, line.clone());
    }

    let eof = eof_rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("the evicted client's socket closes");
    assert!(
        // timing: relative to a close left to the hang ceiling.
        eof - overflowed_at < Duration::from_secs(30),
        "eviction to close took {:?}",
        eof - overflowed_at
    );
}

/// PM-013: once a shutdown is requested, a mutating command is refused
/// ("server shutting down") instead of executing after the shutdown save
/// snapshot — an acknowledged creation the save never captured.
#[test]
fn a_mutating_command_after_the_shutdown_is_refused() {
    let (tree, _clients) = harness();
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
    let shutdown = crate::mux::server::ShutdownSignal::new().expect("shutdown signal");
    shutdown.request();
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &__output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 1,
        shutdown: Some(&shutdown),
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let reply = dispatch_command(
        crate::mux::command::parse_command("new-session -d -s late").unwrap(),
        &ctx,
        None,
        None,
    );
    assert!(
        reply.contains("server shutting down"),
        "a mutating command during teardown is refused: {reply}"
    );
    // Read-only commands keep working during teardown.
    let reply = dispatch_command(
        crate::mux::command::parse_command("list-sessions").unwrap(),
        &ctx,
        None,
        None,
    );
    assert!(!reply.contains("server shutting down"), "{reply}");
}

/// A persist worker that cannot start is a startup error, not a panic, and
/// leaves no socket behind.
#[test]
fn a_persist_worker_that_cannot_start_releases_the_socket() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("noworker.sock");
    let mut server = MuxServer::bind(&socket).expect("binds");
    server.fail_worker_spawn = true;
    let err = server
        .try_run_persisting(dir.path().join("s.state.json"))
        .expect_err("the server cannot start");
    assert!(err.to_string().contains("persist worker"), "{err}");
    assert!(!socket.exists() || cfg!(windows), "the socket is released");
}

/// The badge and probe threads are extras: at the process limit the daemon
/// serves without them.
#[test]
fn a_server_without_its_badge_and_probe_threads_still_serves() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("noextras.sock");
    let mut server = MuxServer::bind(&socket).expect("binds");
    server.fail_optional_spawns = true;
    let state = dir.path().join("s.state.json");
    let shutdown = server.shutdown_handle();
    let serving = std::thread::spawn(move || server.try_run_persisting(state));
    let mut client = crate::mux::MuxClient::connect(&socket).expect("connect");
    client.send("new-session -s a").expect("served");
    shutdown.store(true, Ordering::Relaxed);
    serving.join().expect("no panic").expect("a clean stop");
}

/// Without the cadence thread no pane is reaped: the server says so and
/// leaves the saved tree as it was.
#[test]
fn a_cadence_thread_that_cannot_start_is_an_error_that_keeps_the_saved_tree() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("nocadence.sock");
    let state = dir.path().join("s.state.json");
    let mut server = MuxServer::bind(&socket).expect("binds");
    server.fail_cadence_spawn = true;
    std::fs::write(&state, "saved before").expect("write");
    let err = server
        .try_run_persisting(state.clone())
        .expect_err("the server cannot start");
    assert!(err.to_string().contains("cadence worker"), "{err}");
    assert!(!socket.exists() || cfg!(windows), "the socket is released");
    // An unreadable file is set aside at restore, never overwritten.
    let kept = std::fs::read_dir(dir.path())
        .expect("list")
        .filter_map(|entry| std::fs::read_to_string(entry.expect("entry").path()).ok())
        .any(|text| text == "saved before");
    assert!(kept, "the saved file is gone");
}

/// Two clients' captures finish off the tree lock and can reach the worker in
/// the reverse of their collection order. The older one is never written
/// over the newer, whether both are queued or the newer is already on disk.
#[test]
fn the_persist_worker_never_writes_an_older_capture_over_a_newer() {
    let (tx, rx) = crossbeam_channel::unbounded::<(u64, SaveOrigin, PersistState)>();
    let (exit_tx, exit_rx) = crossbeam_channel::unbounded();
    let (wrote_tx, wrote_rx) = crossbeam_channel::unbounded();
    let state = |stamp: u64| PersistState {
        workspaces: Vec::new(),
        active_workspace: None,
        format_version: crate::mux::persist::FORMAT_VERSION,
        saved_at_unix_ms: stamp,
        next_ids: (0, 0, 0, 0),
        sessions: Vec::new(),
        buffers: std::collections::HashMap::new(),
        persist_nonce: None,
    };
    let send = |number: u64| {
        tx.send((number, SaveOrigin::Command, state(number)))
            .expect("worker owns the receiver")
    };
    // Queued together before the worker starts.
    send(2);
    send(1);
    let worker = std::thread::spawn(move || {
        persist_worker_loop(
            rx,
            exit_rx,
            Path::new("/nonexistent-par-mux-save-order-test"),
            move |_origin: SaveOrigin, state: PersistState, _path| {
                let _ = wrote_tx.send(state.saved_at_unix_ms);
                Ok(())
            },
            || {},
        )
    });
    let next = || {
        wrote_rx
            .recv_timeout(crate::mux::test_wait::CEILING)
            .expect("a write")
    };
    assert_eq!(next(), 2, "of two queued captures, the later collected");
    // The older capture arrives after the newer one was written.
    send(4);
    assert_eq!(next(), 4);
    send(3);
    send(5);
    exit_tx.send(()).expect("worker owns the exit receiver");
    worker.join().expect("worker");
    assert_eq!(wrote_rx.try_iter().collect::<Vec<_>>(), vec![5]);
}

/// A persisting server whose client writers are held, and one client that
/// has sent `kill-server` to it.
#[cfg(unix)]
struct HeldReply {
    client: BufReader<LocalStream>,
    done: std::sync::mpsc::Receiver<()>,
    state_path: std::path::PathBuf,
    _dir: tempfile::TempDir,
    _serial: parking_lot::MutexGuard<'static, ()>,
}

#[cfg(unix)]
impl Drop for HeldReply {
    fn drop(&mut self) {
        super::client::test_writer_delay_release();
    }
}

#[cfg(unix)]
fn kill_server_with_the_writer_held() -> HeldReply {
    let serial = super::client::TEST_WRITER_DELAY_SERIAL.lock();
    let dir = temp_dir();
    let path = dir.path().join("held-reply.sock");
    let state_path = dir.path().join("state.json");
    let server = MuxServer::bind(&path).expect("bind");
    let shutdown = server.shutdown_signal();
    let (done_tx, done) = channel();
    let saved = state_path.clone();
    std::thread::spawn(move || {
        server.run_persisting(saved);
        let _ = done_tx.send(());
    });
    // Armed before the connection exists: a writer checks the delay before
    // it waits for its first item.
    super::client::test_writer_delay_arm();
    let mut stream = crate::mux::ipc::connect_local_stream(&path).expect("connect");
    writeln!(stream, "kill-server").expect("write");
    let asked = std::time::Instant::now();
    while !shutdown.requested() {
        assert!(
            asked.elapsed() < crate::mux::test_wait::CEILING,
            "never dispatched"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    HeldReply {
        client: BufReader::new(stream),
        done,
        state_path,
        _dir: dir,
        _serial: serial,
    }
}

/// The process exits when the server returns, so a return ahead of the
/// writer loses the `kill-server` reply.
#[cfg(unix)]
#[test]
fn shutdown_waits_for_the_kill_server_reply_to_be_written() {
    let mut held = kill_server_with_the_writer_held();
    assert!(
        held.done.recv_timeout(Duration::from_millis(600)).is_err(),
        "the server returned with the kill-server reply unwritten"
    );
    super::client::test_writer_delay_release();
    held.done
        .recv_timeout(Duration::from_secs(30))
        .expect("the server returns once the reply is written");
    let mut seen = String::new();
    while !seen.contains("%end") {
        assert_ne!(
            held.client.read_line(&mut seen).expect("read"),
            0,
            "closed before the reply: {seen:?}"
        );
    }
}

/// A reply that cannot be written holds the exit only for a bound.
#[cfg(unix)]
#[test]
fn an_unwritable_reply_does_not_hold_the_shutdown() {
    let held = kill_server_with_the_writer_held();
    // Under the writer delay's own 10 s release.
    held.done
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("the server returns with the reply still unwritten");
    assert!(held.state_path.exists(), "the final save ran");
}

/// r3-mirror-08: `-H` bounds the history a replay carries.
#[test]
fn refresh_client_history_limit_keeps_the_newest_lines() {
    let (tree, clients) = quiet_harness();
    dispatch("new-session -s main", 1, &tree, &clients, None);
    let session_id = tree.lock().sessions()[0];
    let window_id = tree.lock().session(session_id).unwrap().windows[0];
    let pane = tree.lock().window(window_id).unwrap().panes()[0];
    let terminal = tree.lock().pane(pane).unwrap().terminal();
    for line in 0..100 {
        terminal
            .write()
            .process(format!("line{line:03}\r\n").as_bytes());
    }
    let replay = |flags: &str| {
        dispatch(
            &format!("refresh-client -t {pane}{flags}"),
            2,
            &tree,
            &clients,
            None,
        )
    };
    let full = replay("");
    assert!(full.contains("line000"), "{full}");
    let limited = replay(" -H 5");
    assert!(!limited.contains("%error"), "{limited}");
    let oldest = terminal.read().grid().scrollback_len() - 5;
    assert!(limited.contains(&format!("line{oldest:03}")), "{limited}");
    assert!(
        !limited.contains(&format!("line{:03}", oldest - 1)),
        "{limited}"
    );
}

/// A tree whose one pane runs a program that ignores SIGHUP, and its pid.
#[cfg(unix)]
fn tree_with_a_stubborn_pane(dir: &std::path::Path) -> (MuxTree, i32) {
    let ready = dir.join("ready");
    let mut tree = MuxTree::new(Box::new(crate::mux::pane::ShellPaneFactory::default()));
    tree.new_session("s", 80, 24).expect("session");
    let pane = tree.panes.values_mut().next().expect("pane");
    let pid = pane.child_pid().expect("pid") as i32;
    let line = format!("trap '' HUP; : > {}; exec sleep 300\n", ready.display());
    pane.write(line.as_bytes()).expect("write");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !ready.exists() {
        assert!(std::time::Instant::now() < deadline, "the trap is not set");
        std::thread::yield_now();
    }
    (tree, pid)
}

/// r4-daemon-13: a start that fails after the restore takes the restored
/// panes' programs with it, or the next start runs each of them twice.
#[cfg(unix)]
#[test]
fn a_start_that_fails_after_the_restore_kills_the_restored_panes() {
    for failure in ["persist worker", "cadence worker", "bind"] {
        let dir = tempfile::tempdir().expect("temp dir");
        let (tree, pid) = tree_with_a_stubborn_pane(dir.path());
        let name = if failure == "bind" {
            "x".repeat(200)
        } else {
            "s.sock".to_string()
        };
        // Kept to the end: a drop only hangs up, which this pane ignores.
        let server = MuxServer::bind_with_tree(&dir.path().join(name), tree).map(|mut server| {
            server.fail_worker_spawn = failure == "persist worker";
            server.fail_cadence_spawn = failure == "cadence worker";
            let err = server
                .try_run_persisting_in_place(dir.path().join("s.state.json"))
                .expect_err("the server cannot start");
            assert!(err.to_string().contains(failure), "{err}");
            server
        });
        assert_eq!(server.is_err(), failure == "bind", "{failure}");
        // SAFETY: signal 0 only asks whether the process exists.
        let gone = unsafe { libc::kill(pid, 0) } != 0;
        if !gone {
            // SAFETY: the pid is the pane's own child, still running.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(gone, "{failure}: the pane's program still runs");
    }
}
