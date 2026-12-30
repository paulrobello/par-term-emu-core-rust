//! The daemon requirement: panes outlive their clients, and two starts race safely.

#![cfg(feature = "mux")]

// ARC-106: cargo sets CARGO_BIN_EXE_par-mux even when the bin's
// required-features are unmet, so a plain-`mux` build would silently exec a
// stale target/debug/par-mux. Fail loudly instead.
#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

#[cfg(unix)]
use base64::Engine as _;
use common::{command, pane_ids, spawn_daemon, wait_for, wait_listening, MuxFixture};
#[cfg(unix)]
use common::{rerun_isolated, REEXEC_MARKER};
use interprocess::TryClone as _;
use par_mux::mux::{connect_local_stream, prepare_socket_path, MuxClient, MuxServer};
use std::io::BufReader;
use std::time::{Duration, Instant};

/// The card's probe 2 (kanban 01a1699e), end to end: a fully quoted start
/// tail used to ride its quotes into `sh -c` and fuse into one unrunnable
/// word — the pane died instantly and auto-remove could cascade the tree
/// empty. The parser now strips that one level, so the quoted tail runs
/// as a shell line, exactly like tmux's shell-split argv, and the pane
/// stays alive on its trailing `sleep`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn quoted_split_start_tail_runs_as_a_shell_line() {
    let fixture = MuxFixture::new("skgt");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream = connect_local_stream(path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s skgt");

    let reply = command(
        &mut writer,
        &mut reader,
        "split-window -t %0 'echo QG-MARK; sleep 60'",
    );
    let pane = pane_ids(&reply.join(""))
        .into_iter()
        .next()
        .expect("split-window names the new pane");
    let screen = wait_for(
        &mut writer,
        &mut reader,
        &format!("capture-pane -t {pane}"),
        "QG-MARK",
    );
    assert!(
        screen.contains("QG-MARK"),
        "the quoted tail must run as a shell line in pane {pane}: {screen}"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn panes_survive_every_client_disconnecting() {
    let fixture = MuxFixture::new("survive");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let handle = std::thread::spawn(move || server.run());

    // First client: create a session, then disconnect entirely.
    let pane_line = {
        let stream = connect_local_stream(path).expect("first connect");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s survive");
        let listed = command(&mut writer, &mut reader, "list-panes");
        listed.join("")
        // Both ends drop here — the client is gone.
    };
    assert!(pane_line.contains('%'), "a pane was created: {pane_line}");

    // The requirement is that the server is STILL listening after its last
    // client left. Poll the socket (bounded) instead of sleeping a guessed
    // 300ms: if the server wrongly exited on the disconnect, the connect
    // below fails and the test fails, on fast and slow machines alike.
    wait_listening(path);

    // Second client: the session must still be there.
    let stream = connect_local_stream(path).expect(
        "server must still be listening after its last client left — this is the \
         whole requirement: par-term restarting must not kill sessions",
    );
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let listed = command(&mut writer, &mut reader, "list-panes").join("");
    assert!(
        listed.contains('%'),
        "the pane created by the first client must still exist: {listed}"
    );

    drop(writer);
    let _ = handle;
}

/// Card 01a257fc96e2 criterion 3: a client that goes away before the
/// reply leaves one live window whose pane answers, and the daemon log
/// names that request exactly once. The naming line is what the incident
/// lacked: two spawns were on record with nothing saying whether one
/// request had run twice or two requests had arrived (it was two — the
/// command-line client had re-sent its command; see `run_command`).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_client_gone_before_the_reply_leaves_one_window_the_log_names_once() {
    use common::{send, wait_daemon, DaemonGuard, CEILING};
    use std::io::{Read, Write};
    use std::process::Stdio;

    let fixture = MuxFixture::new("gonelog");
    let path = fixture.socket().to_path_buf();
    std::fs::write(fixture.config_path(), "[daemon]\nremain-on-exit = false\n")
        .expect("write the fixture config");
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(&path)
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        // The daemon log is this process's stderr.
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .env("PAR_MUX_CONFIG", fixture.config_path())
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("daemon binary spawns");
    let mut daemon = DaemonGuard::wrap(child);
    let mut log = daemon.stderr.take().expect("piped stderr");
    wait_listening(&path);

    let mut client = MuxClient::connect(&path).expect("connect");
    let created = send(&mut client, "new-session -s gonelog").expect("new-session");
    let session = created
        .first()
        .map(String::as_str)
        .filter(|line| line.starts_with('$'))
        .expect("new-session answers with the session id")
        .to_string();

    // The request, then the client is gone without reading a byte of reply.
    {
        let stream = connect_local_stream(&path).expect("connect");
        let mut writer = stream.try_clone().expect("clone");
        writeln!(
            writer,
            "new-window -t {session} -n once -- sh -c 'echo GONE-LOG-ALIVE; exec sleep 30'"
        )
        .expect("write");
        writer.flush().expect("flush");
    }

    let windows = wait_daemon(
        &path,
        &format!("list-windows -t {session} -F '#{{window_name}} #{{window_id}}'"),
        |reply| reply.contains("once @"),
        CEILING,
        "the requested window",
    );
    let mut named = windows.lines().filter(|line| line.starts_with("once @"));
    let window = named
        .next()
        .and_then(|line| line.trim_end().strip_prefix("once "))
        .expect("the window id after its name");
    assert!(
        named.next().is_none(),
        "one window for the one request: {windows}"
    );
    let panes = wait_daemon(
        &path,
        &format!("list-panes -t {window} -F '#{{pane_id}}'"),
        |reply| reply.lines().any(|line| line.starts_with('%')),
        CEILING,
        "the window's pane",
    );
    // The reply's framing lines start with `%` too: a pane id is `%`
    // and a digit.
    let pane = panes
        .lines()
        .map(str::trim)
        .find(|line| {
            line.strip_prefix('%')
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .expect("the pane id")
        .to_string();
    let screen = wait_daemon(
        &path,
        &format!("capture-pane -t {pane}"),
        |reply| reply.contains("GONE-LOG-ALIVE"),
        CEILING,
        "the pane's answer",
    );
    assert!(
        screen.contains("GONE-LOG-ALIVE"),
        "the pane answers: {screen}"
    );
    drop(client);

    // The log can be read to its end once the daemon has exited.
    let _ = daemon.kill();
    let _ = daemon.wait();
    let mut text = String::new();
    log.read_to_string(&mut text).expect("read the daemon log");
    let naming: Vec<&str> = text
        .lines()
        .filter(|line| line.ends_with(&format!("spawning pane {pane}")))
        .collect();
    assert_eq!(
        naming.len(),
        1,
        "the daemon log names the request exactly once; log:\n{text}"
    );
    assert!(
        naming[0].contains("command #") && naming[0].contains(" from client "),
        "the line names the request's command number and client: {}",
        naming[0]
    );
}

/// A program opens a synchronized update, writes and goes silent: the text
/// is shown, and a client's copy of the pane is told to show it too.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_unclosed_synchronized_update_is_shown() {
    use par_term_emu_core::tmux_control::TmuxNotification;

    let fixture = MuxFixture::new("synchold");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());
    wait_listening(path);

    let mut client = MuxClient::connect(path).expect("connect");
    client.send("new-session -s synchold").expect("new-session");
    let go = fixture.dir().join("go");
    let script = fixture.dir().join("hold.sh");
    std::fs::write(
        &script,
        format!(
            "while [ ! -e {} ]; do sleep 0.02; done\n\
             printf '\\033[?2026h%sHELD' SYNC-\nsleep 60\n",
            go.display()
        ),
    )
    .expect("write the pane script");
    let pane = client
        .send(&format!("new-window -t $0 -- sh {}", script.display()))
        .expect("new-window")
        .join("");
    let windows = client.send("list-panes -a").expect("list-panes");
    let pane = windows
        .iter()
        .filter_map(|l| l.split_whitespace().find(|w| w.starts_with('%')))
        .map(|w| w.trim_end_matches(':').to_string())
        .max_by_key(|w| w[1..].parse::<u32>().unwrap_or(0))
        .unwrap_or_else(|| panic!("no pane in {windows:?} after {pane:?}"));

    std::fs::write(&go, b"").expect("go");
    let started = Instant::now();
    let mut copy = par_term_emu_core::terminal::Terminal::new(80, 24);
    let mut daemon_after = None;
    let mut copy_after = None;
    // A client that attaches while the update is open gets the held bytes as
    // its seed's tail, and has to be told to show them too.
    let mut late: Option<(MuxClient, par_term_emu_core::terminal::Terminal)> = None;
    let mut late_saw = false;
    while started.elapsed() < common::CEILING
        && (daemon_after.is_none() || copy_after.is_none() || !late_saw)
    {
        // The pane's copy has the bytes, so the update is open in the daemon.
        if late.is_none() && !copy.synchronized_update_buffer().is_empty() {
            let mut client = MuxClient::connect(path).expect("late client");
            client
                .send(&format!("observe-pane -t {pane}"))
                .expect("observe-pane");
            late = Some((client, par_term_emu_core::terminal::Terminal::new(80, 24)));
        }
        if let Some((client, copy)) = &mut late {
            while let Ok(note) = client.notifications().try_recv() {
                if let TmuxNotification::Output { data, .. } = note {
                    copy.process(&data);
                }
            }
            late_saw |= copy.content().contains("SYNC-HELD");
        }
        while let Ok(note) = client.notifications().try_recv() {
            if let TmuxNotification::Output { pane_id, data, .. } = note {
                if pane_id == pane {
                    assert!(!data.is_empty(), "an empty %output line");
                    copy.process(&data);
                }
            }
        }
        if copy_after.is_none() && copy.content().contains("SYNC-HELD") {
            copy_after = Some(started.elapsed());
        }
        let screen = client
            .send(&format!("capture-pane -p -t {pane}"))
            .expect("capture-pane")
            .join("\n");
        if daemon_after.is_none() && screen.contains("SYNC-HELD") {
            daemon_after = Some(started.elapsed());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("capture-pane after {daemon_after:?}, client copy after {copy_after:?}");
    assert!(daemon_after.is_some(), "capture-pane never showed the text");
    assert!(
        copy_after.is_some(),
        "the client's copy never showed the text"
    );
    assert!(
        late_saw,
        "a client attached mid-update never showed the text"
    );
}

/// Pane titles: `select-pane -T` sets a user title, every connected client
/// is told via `%pane-title-changed`, a client that attaches AFTER the set
/// reads it back through the `pane-title` query, and `-T ''` clears with
/// the same broadcast.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn pane_titles_broadcast_query_and_clear() {
    let fixture = MuxFixture::new("titles");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let handle = std::thread::spawn(move || server.run());
    wait_listening(path);

    // Client A creates the session; client B attaches BEFORE any title
    // change (a push is never replayed to a late client — that is what
    // the query below is for); then A sets a quoted, spaced title.
    let stream_a = connect_local_stream(path).expect("client A connects");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s titles");
    let pane = pane_ids(&command(&mut writer_a, &mut reader_a, "list-panes").join(""))
        .first()
        .expect("a pane exists")
        .clone();

    let stream_b = connect_local_stream(path).expect("client B connects");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    // A connection joins the broadcast set on its FIRST control command
    // (the registration model in handle_client), so B establishes itself
    // before the change it must observe.
    command(&mut writer_b, &mut reader_b, "list-panes");

    command(
        &mut writer_a,
        &mut reader_a,
        &format!("select-pane -t {pane} -T 'My build pane'"),
    );

    // Client B polls a benign command and scans everything it reads for
    // the broadcast: pushed lines sit in the socket buffer and drain ahead
    // of the next reply block, so a poll loop with no sleep-ordering
    // assumption is the honest shape.
    let set_line = format!("%pane-title-changed {pane} My build pane");
    let mut seen = String::new();
    let deadline = Instant::now() + common::CEILING;
    loop {
        seen.push_str(&command(&mut writer_b, &mut reader_b, "list-panes").join(""));
        if seen.lines().any(|l| l == set_line) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client B never saw {set_line:?}; read so far: {seen}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    // A client attaching AFTER the set reads the title through the query.
    let stream_c = connect_local_stream(path).expect("client C connects");
    let mut writer_c = stream_c.try_clone().expect("clone");
    let mut reader_c = BufReader::new(stream_c);
    let queried = command(
        &mut writer_c,
        &mut reader_c,
        &format!("pane-title -t {pane}"),
    )
    .join("");
    assert!(
        queried.lines().any(|l| l.trim() == "My build pane"),
        "the query returns the user title: {queried}"
    );

    // Clearing broadcasts the empty-title form of the same line.
    command(
        &mut writer_a,
        &mut reader_a,
        &format!("select-pane -t {pane} -T ''"),
    );
    let clear_line = format!("%pane-title-changed {pane}");
    let mut seen = String::new();
    let deadline = Instant::now() + common::CEILING;
    loop {
        seen.push_str(&command(&mut writer_b, &mut reader_b, "list-panes").join(""));
        if seen.lines().any(|l| l == clear_line) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client B never saw the clear line {clear_line:?}; read: {seen}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let after = command(
        &mut writer_c,
        &mut reader_c,
        &format!("pane-title -t {pane}"),
    )
    .join("");
    assert!(
        !after.contains("My build pane"),
        "the cleared title no longer reports: {after}"
    );

    drop(writer_a);
    drop(writer_b);
    drop(writer_c);
    let _ = handle;
}

#[test]
fn prepare_socket_path_makes_auto_spawn_race_safe() {
    let fixture = MuxFixture::new("race");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("first bind wins");
    let _handle = std::thread::spawn(move || server.run());

    // Wait for the listener to be reachable.
    wait_listening(path);

    // A second would-be daemon must refuse rather than steal the path.
    let err =
        prepare_socket_path(path).expect_err("a second daemon must not reclaim a live socket");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

/// D3.5, Task 3.4: a server bound to a restored tree serves the prior pane
/// ids and the prior screen + scrollback, with a fresh process behind them.
/// The content pane runs `sleep` on both sides of the save/restore, so the
/// only bytes in its terminal are the ones the test fed directly.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restored_tree_serves_its_prior_ids_and_content() {
    use par_mux::mux::pane::ShellPaneFactory;
    use par_mux::mux::persist::{load_or_quarantine, save_to, Loaded};
    use par_mux::mux::tree::MuxTree;

    let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    tree.new_session("main", 80, 24).expect("session creates");
    let window = tree.sessions()[0];
    let window = tree.session(window).unwrap().windows[0];
    let first = tree.window(window).unwrap().panes()[0];
    let quiet = tree
        .split_pane(
            first,
            par_mux::mux::SplitDirection::Vertical,
            0.5,
            Some("sleep 60"),
        )
        .expect("quiet pane splits");
    {
        let terminal = tree.pane(quiet).unwrap().terminal();
        let mut guard = terminal.write();
        for i in 0..40 {
            guard.process(format!("scroll line {i:02}\r\n").as_bytes());
        }
        guard.process(b"ZQX-RESTORED-SCREEN");
    }

    // Save → load → rebuild is the daemon restart, minus the process
    // boundary; bind_with_tree is what startup does with the result.
    let state_dir = tempfile::Builder::new()
        .prefix("par-mux-")
        .tempdir()
        .expect("create state temp dir");
    let target = state_dir.path().join("restore.state.json");
    save_to(&tree, &target).expect("save");
    let state = match load_or_quarantine(&target) {
        Loaded::State(state) => state,
        other => panic!("expected a readable state file, got {other:?}"),
    };
    let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("state rebuilds");

    let fixture = MuxFixture::new("restore");
    let path = fixture.socket();
    let server = MuxServer::bind_with_tree(path, restored).expect("bind");
    std::thread::spawn(move || server.run());

    let stream = connect_local_stream(path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);

    let listed = command(&mut writer, &mut reader, "list-panes").join("");
    assert!(
        listed.contains(&quiet.to_string()),
        "the restored pane keeps its id {}: {listed}",
        quiet
    );

    let screen = command(
        &mut writer,
        &mut reader,
        &format!("refresh-client -t {quiet}"),
    )
    .join("");
    assert!(
        screen.contains("ZQX-RESTORED-SCREEN"),
        "the restored pane shows its prior screen: {screen}"
    );

    let history = command(
        &mut writer,
        &mut reader,
        &format!("capture-pane -t {quiet} -S -40"),
    )
    .join("");
    assert!(
        history.contains("scroll line 05"),
        "the restored pane keeps its scrollback: {history}"
    );
}

/// A client can connect as soon as the socket is bound, so SIGTERM takes the
/// clean path from then on. The registry entry is a FIFO here, which holds the
/// daemon between the bind and its accept loop.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn sigterm_before_the_accept_loop_still_exits_cleanly() {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

    let fixture = MuxFixture::new("sigearly");
    let path = fixture.socket();
    let servers = fixture.state_dir().join("servers");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&servers)
        .expect("registry dir");
    let entry = servers
        .join(path.file_name().expect("socket name"))
        .with_extension("json");
    let name = std::ffi::CString::new(entry.as_os_str().as_bytes()).expect("path");
    // SAFETY: `name` is a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");

    let mut child = common::spawn_daemon(&fixture);
    wait_listening(path);
    // Opens for writing only once the daemon has it open for reading.
    let deadline = Instant::now() + common::CEILING;
    let held = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&entry)
        {
            Ok(file) => break file,
            Err(err) => assert!(
                Instant::now() < deadline,
                "daemon never read its registry entry: {err}"
            ),
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    signal::kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM delivered");
    drop(held);
    // The signal can interrupt the daemon's open of the FIFO, and the retried
    // open waits for another writer.
    let status = common::test_wait::until(
        "the daemon to exit after SIGTERM",
        common::CEILING,
        || {
            // ENXIO and ENOENT are expected: no reader, or no entry any more.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&entry);
            child.try_wait().expect("daemon status")
        },
        || "still running".to_string(),
    );
    assert!(
        status.success(),
        "a SIGTERM before the accept loop exits 0, got {status:?}"
    );
    assert!(!path.exists(), "the socket is removed");
    assert!(!entry.exists(), "the registry entry is removed");
    assert!(fixture.state_path().exists(), "the final save ran");
}

/// Task 3.5: a clean SIGTERM stops the daemon with a final save — the state
/// file reflects every completed mutation, so the next start restores from
/// it rather than starting empty.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn sigterm_saves_state_on_the_way_out() {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;
    use par_mux::mux::persist::{load_or_quarantine, Loaded};

    let fixture = MuxFixture::new("sigterm");
    let path = fixture.socket();
    let state_path = fixture.state_path();

    let mut child = common::spawn_daemon(&fixture);

    // Wait for the listener, then drive two structural mutations.
    wait_listening(path);
    let stream = connect_local_stream(path).expect("daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s sig");
    let listed = command(&mut writer, &mut reader, "list-panes").join("");
    // Body lines sit between %begin/%end; a pane id is '%' followed by a digit.
    let pane = listed
        .lines()
        .find(|l| {
            l.trim_start()
                .strip_prefix('%')
                .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
        .expect("a pane was created")
        .trim()
        .to_string();
    command(
        &mut writer,
        &mut reader,
        &format!("split-window -t {pane} -h"),
    );

    // Content AFTER the last structural mutation: send-keys does not trigger
    // a per-mutation save, so only the shutdown save can capture it.
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {pane} 'echo ZQX-SHUTDOWN-MARKER' Enter"),
    );
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = command(
            &mut writer,
            &mut reader,
            &format!("refresh-client -t {pane}"),
        )
        .join("");
        if screen.contains("ZQX-SHUTDOWN-MARKER") || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    drop((writer, reader));

    signal::kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM delivered");
    let status = child.wait().expect("daemon exits");
    assert!(
        status.success(),
        "a clean SIGTERM exits 0 after saving, got {status:?}"
    );

    match load_or_quarantine(&state_path) {
        Loaded::State(state) => {
            assert_eq!(state.sessions.len(), 1, "the session survived");
            assert_eq!(
                state.sessions[0].windows[0].panes.len(),
                2,
                "the split survived"
            );
            // The marker was typed after the split's per-mutation save, so
            // its presence proves the SHUTDOWN save ran. Cells serialize as
            // per-character objects, so the text must be reassembled from
            // the JSON value rather than searched for as a substring.
            let value = serde_json::to_value(&state).expect("state serializes");
            let screen_text: String = value["sessions"][0]["windows"][0]["panes"][0]["terminal"]
                ["grid"]["cells"]
                .as_array()
                .expect("cells are an array")
                .iter()
                .filter_map(|cell| cell["c"].as_str())
                .collect();
            assert!(
                screen_text.contains("ZQX-SHUTDOWN-MARKER"),
                "the shutdown save captured content typed after the last structural save; screen: {screen_text:?}"
            );
        }
        other => panic!("expected the shutdown save, got {other:?}"),
    }
}

/// A workspace whose exit action is `shell` (`set-exit-action`) respawns
/// a dead pane into a fresh shell in place — `%pane-respawned` on the
/// same pane id, the new shell taking input — where the default
/// (`remove`) would have cascaded the pane away.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn exit_action_shell_respawns_the_dead_pane_into_a_shell() {
    let fixture = MuxFixture::new("exitshell");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s shell").expect("new-session");
    let set = client
        .send("set-exit-action -t +0 shell")
        .expect("set-exit-action")
        .join("\n");
    assert_eq!(set, "shell", "the verb stores and replies the value");

    // Exit the shell: instead of the kill cascade the pane respawns a
    // shell on the same id. The reaper's crash-loop guard holds a pane
    // that dies within its first second, so the shell is given an age
    // before the exit. One labeled wait loop — the timeout dump names
    // the stage that stalled (exit7 / respawn / exit9) and the pane
    // listing, separating "the child never died" from "the reaper never
    // respawned".
    std::thread::sleep(Duration::from_millis(1500));
    client.send("send-keys -t %0 'exit 7' Enter").expect("exit");
    use par_term_emu_core::tmux_control::TmuxNotification;
    let deadline = Instant::now() + common::CEILING;
    let (mut saw_exit_7, mut saw_respawn, mut saw_exit_9) = (false, false, false);
    let mut exit9_sent = false;
    while !(saw_exit_7 && saw_respawn && saw_exit_9) {
        if Instant::now() > deadline {
            let listed = client.send("list-panes").expect("list").join("\n");
            let info = client
                .send("pane-info -t %0")
                .expect("pane-info")
                .join("\n");
            panic!(
                "stuck at exit7={saw_exit_7} respawn={saw_respawn} exit9={saw_exit_9}; panes: {listed}; info: {info}"
            );
        }
        if saw_exit_7 && saw_respawn && !exit9_sent {
            // The respawned shell is live: it exits on request with the
            // code we hand it (an interactive shell waits for input, so
            // only a real shell satisfies this).
            exit9_sent = true;
            client
                .send("send-keys -t %0 'exit 9' Enter")
                .expect("exit 9");
        }
        if let Ok(note) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            saw_exit_7 |= matches!(
                &note,
                TmuxNotification::PaneExited { pane_id, exit_code: Some(7) }
                    if pane_id == "%0"
            );
            saw_respawn |= matches!(
                &note,
                TmuxNotification::PaneRespawned { pane_id } if pane_id == "%0"
            );
            saw_exit_9 |= matches!(
                &note,
                TmuxNotification::PaneExited { pane_id, exit_code: Some(9) }
                    if pane_id == "%0"
            );
        }
    }
}

/// A pane whose child exits is HELD (remain-on-exit), not removed: the
/// reaper announces `%pane-exited` with the exit code, the pane keeps its
/// id, window, and frozen screen, and `respawn-pane` restarts the
/// process in place — refusing a live pane without `-k`, restarting it
/// with `-k`, and restarting a dead pane with no flag at all.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_dead_pane_is_held_announced_and_respawnable() {
    let fixture = MuxFixture::new("reap");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s reap").expect("new-session");

    // A live pane refuses the restart without -k.
    let refused = client.send("respawn-pane -t %0").expect("refuse").join("");
    assert!(
        refused.contains("still running"),
        "a live pane must refuse respawn-pane without -k: {refused}"
    );
    // With -k it restarts in place — the respawned cue arrives.
    client.send("respawn-pane -t %0 -k").expect("restart");
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneRespawned { pane_id }
                if pane_id == "%0"
        )
    });
    // Flush the restarted shell's own output before the death wait.
    while client
        .notifications()
        .recv_timeout(Duration::from_millis(200))
        .is_ok()
    {}

    // Exit the shell with a code: the pane is HELD and announced.
    client.send("send-keys -t %0 'exit 7' Enter").expect("exit");
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneExited {
                pane_id,
                exit_code: Some(7),
            } if pane_id == "%0"
        )
    });
    let listed = client.send("list-panes").expect("list").join("\n");
    assert!(
        listed.contains("%0"),
        "the dead pane stays in the tree for respawn: {listed}"
    );

    // A dead pane restarts with no flag; the new shell answers.
    client.send("respawn-pane -t %0").expect("respawn");
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneRespawned { pane_id }
                if pane_id == "%0"
        )
    });
    // Case-folded marker: the typed command's echo carries the uppercase
    // form only, so only real output satisfies the wait.
    client
        .send("send-keys -t %0 'echo RESPAWNED-OUT | tr A-Z a-z' Enter")
        .expect("send-keys");
    let deadline = Instant::now() + common::CEILING;
    let mut saw = false;
    while Instant::now() < deadline && !saw {
        if let Ok(par_term_emu_core::tmux_control::TmuxNotification::Output {
            pane_id, data, ..
        }) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            saw = pane_id == "%0" && String::from_utf8_lossy(&data).contains("respawned-out");
        }
    }
    assert!(
        saw,
        "the restarted pane's process must produce output again"
    );
}

/// Poll `list-panes` until `pane` is gone, panicking with `what` past 10 s.
fn wait_pane_gone(client: &mut MuxClient, pane: &str, what: &str) {
    let deadline = Instant::now() + common::CEILING;
    loop {
        let listed = client.send("list-panes").expect("list-panes").join("\n");
        if !pane_ids(&listed).iter().any(|p| p == pane) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {listed}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Poll `pane-info -t <pane>` until it reports `exited=<code>`.
fn wait_pane_exited(client: &mut MuxClient, pane: &str, code: i32) -> String {
    let deadline = Instant::now() + common::CEILING;
    loop {
        let info = client
            .send(&format!("pane-info -t {pane}"))
            .unwrap_or_default()
            .join("\n");
        if info.contains(&format!(" exited={code}")) {
            return info;
        }
        assert!(
            Instant::now() < deadline,
            "{pane} was never held with exited={code}: {info}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The `list-sessions` reply body as one string.
fn session_names(client: &mut MuxClient) -> String {
    client
        .send("list-sessions")
        .expect("list-sessions")
        .join("\n")
}

/// remain-on-exit off (the daemon config default), keep-one-tab: a pane
/// whose child exits while it is NOT its workspace's last pane is
/// auto-REMOVED through the kill-pane contract — the pane leaves
/// `list-panes`, its emptied window and session cascade, and
/// `respawn-pane` answers "no such pane" (gone, not held). A sibling
/// session keeps the workspace, so the removal never empties it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_auto_remove_default_deletes_a_dead_pane() {
    let fixture = MuxFixture::new("autoremove");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let stream = connect_local_stream(fixture.socket()).expect("connect");
    let mut writer = stream.try_clone().expect("clone for writing");
    let mut reader = BufReader::new(stream);

    command(&mut writer, &mut reader, "new-session -s auto");
    command(&mut writer, &mut reader, "new-session -s keep");
    // The deterministic death: `-k` replaces the shell with `exit 3`, which
    // is gone before the next reap pass.
    command(&mut writer, &mut reader, "respawn-pane -t %0 -k exit 3");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let listed = command(&mut writer, &mut reader, "list-panes").join("");
        if !pane_ids(&listed).iter().any(|p| p == "%0") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the dead pane was never auto-removed: {listed}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // The cascade: the window went with the pane, and the emptied session
    // with it; the sibling keeps the workspace.
    let sessions = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(
        !sessions.contains("auto") && sessions.contains("keep"),
        "the emptied session cascaded away, its sibling stays: {sessions}"
    );
    // The pane is gone, not held: respawn answers no-such-pane.
    let respawn = command(&mut writer, &mut reader, "respawn-pane -t %0").join("");
    assert!(
        respawn.contains("no such pane"),
        "a removed pane is gone, not held: {respawn}"
    );
}

/// remain-on-exit is the one LIVE daemon setting: a daemon started with the
/// hold on honors it, a `reload-config` after the config flips to
/// auto-remove applies the change at once (the `applied:` report line),
/// and the NEXT death is auto-removed with no restart.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn reload_config_flips_remain_on_exit_live() {
    let fixture = MuxFixture::new("relivereap");
    let _daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let stream = connect_local_stream(fixture.socket()).expect("connect");
    let mut writer = stream.try_clone().expect("clone for writing");
    let mut reader = BufReader::new(stream);

    command(&mut writer, &mut reader, "new-session -s live");
    // A sibling session: the post-flip death below is not the workspace's
    // last pane, so auto-remove removes it without emptying anything.
    command(&mut writer, &mut reader, "new-session -s sibling");
    command(&mut writer, &mut reader, "respawn-pane -t %0 -k exit 3");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let info = command(&mut writer, &mut reader, "pane-info -t %0").join("");
        if info.contains(" exited=3") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the death was never recorded as held: {info}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Flip the config to auto-remove and reload: the report names the
    // live apply.
    std::fs::write(fixture.config_path(), "[daemon]\nremain-on-exit = false\n")
        .expect("rewrite fixture config");
    let report = command(&mut writer, &mut reader, "reload-config").join("");
    assert!(
        report.contains("applied: daemon.remain-on-exit"),
        "the flip applies live: {report}"
    );

    // The next death is auto-removed with no restart.
    command(&mut writer, &mut reader, "respawn-pane -t %0");
    command(&mut writer, &mut reader, "respawn-pane -t %0 -k exit 4");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let listed = command(&mut writer, &mut reader, "list-panes").join("");
        if !listed.contains("%0") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the post-reload death was never auto-removed: {listed}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Paul's rule (2026-10-18), the default: a pane whose child exits under
/// auto-remove runs the full kill-pane cascade — including a workspace's
/// LAST pane, whose removal empties the workspace and cascades it closed.
/// The broadcast tail is the same lines an explicit kill-pane produces
/// (`%pane-exited`, `%window-close`, `%sessions-changed`,
/// `%workspaces-changed`), nothing is held, and `respawn-pane` answers
/// "no such pane" (gone, not held). The keep-one-tab hold survives only
/// as the `set-workspace-respawn` opt-in.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn auto_remove_cascades_a_workspaces_last_pane_on_app_exit() {
    use par_term_emu_core::tmux_control::TmuxNotification;
    let fixture = MuxFixture::new("keeplast");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s only").expect("new-session");
    while client.notifications().try_recv().is_ok() {}
    client
        .send("respawn-pane -t %0 -k exit 3")
        .expect("respawn -k");

    // The broadcast tail: the death, then the removal geometry — the same
    // lines an explicit kill-pane of the pane produces.
    let deadline = Instant::now() + common::CEILING;
    let (mut close, mut sessions, mut workspaces) = (false, false, false);
    while !(close && sessions && workspaces) {
        assert!(Instant::now() < deadline, "the cascade never completed");
        match client
            .notifications()
            .recv_timeout(Duration::from_millis(200))
        {
            Ok(TmuxNotification::PaneExited { pane_id, exit_code }) => {
                assert_eq!((pane_id.as_str(), exit_code), ("%0", Some(3)));
            }
            Ok(TmuxNotification::WindowClose { .. }) => close = true,
            Ok(TmuxNotification::SessionsChanged) => sessions = true,
            Ok(TmuxNotification::WorkspacesChanged) => workspaces = true,
            _ => {}
        }
    }

    // Gone, not held: no pane, no session, respawn answers no-such-pane.
    let listed = client.send("list-panes").expect("list-panes").join("\n");
    assert!(
        !pane_ids(&listed).contains(&"%0".to_string()),
        "the pane was never removed: {listed}"
    );
    assert!(
        client
            .send("list-sessions")
            .expect("list-sessions")
            .is_empty(),
        "the emptied session cascaded away"
    );
    let respawn = client.send("respawn-pane -t %0").expect("respawn").join("");
    assert!(
        respawn.contains("no such pane"),
        "a removed pane is gone, not held: {respawn}"
    );
}

/// Wait for a `%pane-respawned` for `pane` on the client's notification
/// stream, failing on the deadline. Returns whether a `%pane-exited` for
/// it arrived first.
fn wait_pane_respawned(client: &mut MuxClient, pane: &str) -> bool {
    use par_term_emu_core::tmux_control::TmuxNotification;
    let mut exited_first = false;
    let deadline = Instant::now() + common::CEILING;
    loop {
        assert!(
            Instant::now() < deadline,
            "{pane} was never respawned (exited seen: {exited_first})"
        );
        match client
            .notifications()
            .recv_timeout(Duration::from_millis(100))
        {
            Ok(TmuxNotification::PaneExited { pane_id, .. }) if pane_id == pane => {
                exited_first = true;
            }
            Ok(TmuxNotification::PaneRespawned { pane_id }) if pane_id == pane => {
                return exited_first;
            }
            Ok(
                event @ (TmuxNotification::WindowClose { .. }
                | TmuxNotification::SessionsChanged
                | TmuxNotification::WorkspacesChanged),
            ) => panic!("a respawned last pane emits no removal notification: {event:?}"),
            _ => {}
        }
    }
}

/// Exit the shell in `pane` once it is older than the respawn guard's
/// minimum age (a fresh pane's quick exit is held, by design).
fn exit_shell_after_guard(client: &mut MuxClient, pane: &str, code: i32) {
    // fixed wait: the crash-loop guard keys on the pane's age, not on a
    // condition this test can observe
    std::thread::sleep(Duration::from_millis(1300));
    client
        .send(&format!("send-keys -t {pane} 'exit {code}' Enter"))
        .expect("send-keys exit");
}

/// Keep-one-tab respawn (card 01a13d03 criterion 4): with the
/// workspace's `set-workspace-respawn` on, the last pane's exit restarts
/// it in place — `%pane-exited` then `%pane-respawned` on the same id,
/// no removal notification, window/session/workspace untouched — under
/// the product default (auto-remove). Off, the same exit holds it dead.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn workspace_respawn_restarts_the_last_pane_in_place() {
    let fixture = MuxFixture::new("respawnlast");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s only").expect("new-session");
    assert_eq!(
        client.send("set-workspace-respawn -t main").expect("query"),
        vec!["off".to_string()],
        "off by default"
    );
    assert_eq!(
        client
            .send("set-workspace-respawn -t main on")
            .expect("set on"),
        vec!["on".to_string()]
    );
    let windows_before = client.send("list-windows -t $0").expect("list-windows");
    while client.notifications().try_recv().is_ok() {}

    exit_shell_after_guard(&mut client, "%0", 5);
    assert!(
        wait_pane_respawned(&mut client, "%0"),
        "the death is announced before the respawn"
    );
    let info = client
        .send("pane-info -t %0")
        .expect("pane-info")
        .join("\n");
    assert!(
        info.starts_with("%0 ") && !info.contains("exited="),
        "the same pane id is live again: {info}"
    );
    assert_eq!(
        client.send("list-windows -t $0").expect("list-windows"),
        windows_before,
        "the window survives untouched"
    );
    assert!(session_names(&mut client).contains("only"));
    assert_eq!(
        client
            .send("list-workspaces")
            .expect("list-workspaces")
            .len(),
        1
    );

    // The fresh shell is a working shell: it takes input.
    client
        .send("send-keys -t %0 'echo RESPAWN-LIVE | tr A-Z a-z' Enter")
        .expect("send-keys");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = client
            .send("capture-pane -p -t %0")
            .unwrap_or_default()
            .join("\n");
        if screen.contains("respawn-live") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the respawned shell never ran: {screen}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Off again: the plain default — the next exit removes the pane and
    // cascades the emptied tree away.
    assert_eq!(
        client
            .send("set-workspace-respawn -t main off")
            .expect("set off"),
        vec!["off".to_string()]
    );
    exit_shell_after_guard(&mut client, "%0", 6);
    wait_pane_gone(&mut client, "%0", "the off-phase exit removes the pane");
}

/// The crash-loop guard: a respawn-on workspace's last pane that dies
/// within a second of its spawn is HELD dead (an rc that exits at once
/// would otherwise respawn on every reap tick).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn workspace_respawn_holds_a_pane_that_dies_at_once() {
    let fixture = MuxFixture::new("respawnloop");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    client.send("new-session -s loop").expect("new-session");
    client
        .send("set-workspace-respawn -t main on")
        .expect("set on");
    client
        .send("respawn-pane -t %0 -k exit 9")
        .expect("respawn -k");
    wait_pane_exited(&mut client, "%0", 9);
    // negative check: nothing positive to wait on, so the window is fixed
    std::thread::sleep(Duration::from_millis(1500));
    let info = client
        .send("pane-info -t %0")
        .expect("pane-info")
        .join("\n");
    assert!(
        info.contains(" exited=9"),
        "still held, not respawned: {info}"
    );
}

/// The option persists: a daemon restart restores the flag, and the
/// restored workspace still respawns its last pane.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn workspace_respawn_survives_a_daemon_restart() {
    let fixture = MuxFixture::new("respawnpersist");
    {
        let _daemon = common::spawn_daemon_auto_remove(&fixture);
        wait_listening(fixture.socket());
        let mut client = MuxClient::connect(fixture.socket()).expect("connect");
        client.send("new-session -s keep").expect("new-session");
        client
            .send("set-workspace-respawn -t main on")
            .expect("set on");
        let _ = client.send("kill-server");
        let deadline = Instant::now() + common::CEILING;
        while MuxClient::connect(fixture.socket()).is_ok() {
            assert!(Instant::now() < deadline, "the daemon never stopped");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("reconnect");
    assert_eq!(
        client.send("set-workspace-respawn -t main").expect("query"),
        vec!["on".to_string()],
        "the flag survived the restart"
    );
    let pane = client
        .send("list-panes")
        .expect("list-panes")
        .first()
        .expect("a restored pane")
        .trim()
        .to_string();
    while client.notifications().try_recv().is_ok() {}
    exit_shell_after_guard(&mut client, &pane, 2);
    wait_pane_respawned(&mut client, &pane);
}

/// Keep-one-tab, two panes in one workspace (different windows of one
/// session): the first exit removes normally (its window closes, the
/// workspace keeps the other window), and the second — now the
/// workspace's last pane — runs the full cascade too, so the emptied
/// session and workspace go with it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn auto_remove_removes_down_to_the_workspaces_last_pane() {
    let fixture = MuxFixture::new("keeptwo");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s two").expect("new-session");
    let second_window = client
        .send("new-window -t $0")
        .expect("new-window")
        .first()
        .expect("window id")
        .trim()
        .to_string();
    let second_pane = client
        .send(&format!("list-panes -t {second_window}"))
        .expect("list-panes")
        .iter()
        .filter_map(|l| l.split_whitespace().next())
        .find(|t| t.starts_with('%'))
        .expect("the second window's pane")
        .to_string();

    client
        .send("respawn-pane -t %0 -k exit 3")
        .expect("respawn -k");
    wait_pane_gone(&mut client, "%0", "the first exit must remove normally");
    let windows = client.send("list-windows -t $0").expect("list-windows");
    assert_eq!(
        windows.len(),
        1,
        "the first pane's window closed: {windows:?}"
    );
    assert!(
        windows[0].starts_with(&second_window),
        "the other window stays: {windows:?}"
    );

    client
        .send(&format!("respawn-pane -t {second_pane} -k exit 4"))
        .expect("respawn -k");
    wait_pane_gone(
        &mut client,
        &second_pane,
        "the last pane's exit removes too",
    );
    assert!(
        !session_names(&mut client).contains("two"),
        "the emptied session cascaded away"
    );
    let workspaces = client.send("list-workspaces").expect("list-workspaces");
    assert!(
        workspaces.is_empty(),
        "the emptied workspace cascaded away: {workspaces:?}"
    );
}

/// remain-on-exit on: unchanged — every exit is held, the workspace's last
/// pane or not.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn remain_on_exit_holds_every_exit_unchanged() {
    let fixture = MuxFixture::new("holdall");
    let _daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s hold").expect("new-session");
    client.send("new-session -s also").expect("new-session");
    client
        .send("respawn-pane -t %0 -k exit 3")
        .expect("respawn -k");
    wait_pane_exited(&mut client, "%0", 3);
    let sessions = session_names(&mut client);
    assert!(
        sessions.contains("hold") && sessions.contains("also"),
        "a held pane's session stays even with a sibling: {sessions}"
    );
}

/// Explicit `kill-pane` is deliberate destruction: keep-one-tab is the
/// reap path's rule only, so killing a workspace's last LIVE pane still
/// cascades its window, session, and workspace away.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn kill_pane_of_a_workspaces_last_pane_still_cascades() {
    let fixture = MuxFixture::new("killlast");
    let _daemon = common::spawn_daemon_auto_remove(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s doomed").expect("new-session");
    // A second workspace keeps the daemon non-empty for the assertions.
    let other = client
        .send("new-workspace -n other")
        .expect("new-workspace")
        .first()
        .expect("workspace id")
        .trim()
        .to_string();
    let killed = client.send_checked("kill-pane -t %0").expect("kill-pane");
    assert!(killed.ok, "kill-pane succeeds: {:?}", killed.body);
    assert!(
        !session_names(&mut client).contains("doomed"),
        "the killed pane's session cascaded away"
    );
    let workspaces = client.send("list-workspaces").expect("list-workspaces");
    assert_eq!(
        workspaces.len(),
        1,
        "the emptied workspace cascaded away: {workspaces:?}"
    );
    assert!(workspaces[0].starts_with(&other), "{workspaces:?}");
}

/// SEC-126: `respawn-pane` flags stop at the first command word, so a
/// `-k` or `-c` inside the command neither kills a live pane nor becomes
/// the start directory.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn respawn_pane_ignores_flags_inside_the_command() {
    let fixture = MuxFixture::new("flags");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s flags").expect("new-session");

    // `sort -k` is the command's own flag: the live pane must be refused.
    let refused = client
        .send("respawn-pane -t %0 sh -c 'echo X; sort -k 1 /dev/null; sleep 600'")
        .expect("refuse")
        .join("");
    assert!(
        refused.contains("still running"),
        "a -k inside the command must not kill a live pane: {refused}"
    );

    // With a leading -k the restart runs the WHOLE command: `sh -c` keeps
    // its script instead of the inner `-c` being taken as a start dir.
    client
        .send("respawn-pane -t %0 -k sh -c 'echo RESP-$((6*7))'")
        .expect("restart");
    let deadline = Instant::now() + common::CEILING;
    let (mut respawned, mut output) = (false, false);
    while Instant::now() < deadline && !(respawned && output) {
        match client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            Ok(par_term_emu_core::tmux_control::TmuxNotification::PaneRespawned { pane_id })
                if pane_id == "%0" =>
            {
                respawned = true
            }
            Ok(par_term_emu_core::tmux_control::TmuxNotification::Output {
                pane_id, data, ..
            }) if pane_id == "%0" && String::from_utf8_lossy(&data).contains("RESP-42") => {
                output = true
            }
            _ => {}
        }
    }
    assert!(respawned, "the -k restart must be announced");
    assert!(output, "the respawned pane must run the whole sh -c script");
}

/// `kill-server` stops the daemon through the same path SIGTERM takes: the
/// reply block answers first, the accept loop exits, and the final state
/// save captures the tree — which is what `par-mux --stop` / `--restart`
/// rely on (restart restores exactly what the stop saved).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn kill_server_stops_the_daemon_after_a_final_save() {
    let fixture = MuxFixture::new("killsrv");
    let path = fixture.socket().to_path_buf();
    let state_dir = tempfile::Builder::new()
        .prefix("par-mux-killsrv-")
        .tempdir()
        .expect("state dir");
    let state_path = par_mux::mux::persist::state_file_in(state_dir.path(), &path);
    let server = MuxServer::bind(&path).expect("bind");
    let run_state = state_path.clone();
    let handle = std::thread::spawn(move || server.run_persisting(run_state));

    let stream = connect_local_stream(&path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s killsrv");
    command(&mut writer, &mut reader, "split-window -h -t %0");
    let reply = command(&mut writer, &mut reader, "kill-server").join(" ");
    assert!(
        !reply.contains("%error"),
        "kill-server must succeed on a running server: {reply}"
    );

    let deadline = Instant::now() + common::CEILING;
    while !handle.is_finished() {
        assert!(Instant::now() < deadline, "the server never stopped");
        std::thread::sleep(Duration::from_millis(50));
    }
    handle.join().expect("server thread");

    let saved = std::fs::read_to_string(&state_path).expect("final save written");
    let state: serde_json::Value = serde_json::from_str(&saved).expect("valid state json");
    let panes: usize = state["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .flat_map(|s| s["windows"].as_array().cloned().unwrap_or_default())
        .map(|w| w["panes"].as_array().map_or(0, Vec::len))
        .sum();
    assert_eq!(panes, 2, "the final save captured both panes: {saved:.200}");
}

/// A split's new pane must push `%output` like every other pane. The
/// split handler once created the pane without wiring its output sink: the
/// daemon grid filled (capture-pane showed it) but no `%output` line ever
/// left, so every client rendered the new split pane blank.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_split_pane_pushes_its_output_to_clients() {
    let fixture = MuxFixture::new("splitout");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s splitout").expect("new-session");
    let reply = client
        .send("split-window -h -t %0")
        .expect("split")
        .join("");
    let new_pane = reply.trim().to_string();
    assert!(
        new_pane.starts_with('%'),
        "split replies the new pane id: {reply}"
    );

    // Case-folded marker: the typed command's echo carries the uppercase
    // form only, so only real output satisfies the wait. cmd.exe has no tr;
    // powershell lowercases instead.
    #[cfg(unix)]
    let marker_cmd = "echo SPLIT-OUT | tr A-Z a-z".to_string();
    #[cfg(windows)]
    let marker_cmd =
        r#"powershell -NoProfile -Command "'SPLIT-OUT'.ToLower()"#.replace('\'', r"'\''");
    client
        .send(&format!("send-keys -t {new_pane} '{marker_cmd}' Enter"))
        .expect("send-keys");
    let deadline = Instant::now() + common::CEILING;
    let mut saw = false;
    while Instant::now() < deadline && !saw {
        if let Ok(par_term_emu_core::tmux_control::TmuxNotification::Output {
            pane_id, data, ..
        }) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            saw = pane_id == new_pane && String::from_utf8_lossy(&data).contains("split-out");
        }
    }
    assert!(
        saw,
        "the split's new pane {new_pane} must push its output as %output"
    );
}

/// Await the next `%layout-change` whose raw flags are `want_flags` and
/// whose layout tree is (`true`) or is not (`false`) a split — a split
/// renders with a `{…}` group (side-by-side) or a `[…]` group
/// (stacked). The filter picks a window shape out of the stream: the
/// split's two-pane frame over new-session's single-pane one, the zoom
/// frame (whose `window_layout` stays the true tree), and so on.
/// Returns `(window_layout, window_visible_layout)`.
fn next_layout_change(
    client: &mut par_mux::mux::MuxClient,
    want_flags: &str,
    want_split: bool,
) -> (String, String) {
    let deadline = Instant::now() + common::CEILING;
    while Instant::now() < deadline {
        if let Ok(par_term_emu_core::tmux_control::TmuxNotification::LayoutChange {
            window_layout,
            window_visible_layout,
            window_raw_flags,
            ..
        }) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            let split = window_layout.contains('{') || window_layout.contains('[');
            if window_raw_flags == want_flags && split == want_split {
                return (window_layout, window_visible_layout);
            }
        }
    }
    panic!("no %layout-change with flags {want_flags:?} (split={want_split}) arrived within 15s");
}

/// `resize-pane -Z` over the wire: the zoom's `%layout-change` keeps the
/// true tree in `window_layout` — that is what makes unzoom restore
/// exact — and marks the zoom in the other two fields instead: the
/// visible layout is the zoomed pane alone at the window's full extent,
/// and the raw flags carry tmux's `Z`. Unzooming pushes the tree back
/// into both layout fields with empty flags.
#[test]
fn a_zoom_marks_layout_change_and_unzoom_restores_it() {
    let fixture = MuxFixture::new("zoomwire");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s zoomwire").expect("new-session");
    client.send("split-window -h -t %0").expect("split");
    let (tree, visible) = next_layout_change(&mut client, "", true);
    assert_eq!(visible, tree, "unzoomed frames show the tree as-is");
    let extent = tree.split(',').nth(1).expect("window extent field");

    client.send("resize-pane -t %0 -Z").expect("zoom");
    let (zoom_tree, zoom_visible) = next_layout_change(&mut client, "Z", true);
    assert_eq!(zoom_tree, tree, "the zoom never edits the layout tree");
    assert!(
        !zoom_visible.contains('{'),
        "the visible layout is the zoomed pane alone: {zoom_visible}"
    );
    assert_eq!(
        zoom_visible.split(',').nth(1),
        Some(extent),
        "the zoomed pane renders at the window's full extent: {zoom_visible}"
    );
    assert!(
        zoom_visible.ends_with(",0"),
        "the visible pane is the zoom target %0: {zoom_visible}"
    );

    client.send("resize-pane -t %0 -Z").expect("unzoom");
    let (tree_again, visible_again) = next_layout_change(&mut client, "", true);
    assert_eq!(tree_again, tree, "unzoom restores the exact prior layout");
    assert_eq!(
        visible_again, tree,
        "unzoom restores the visible layout too"
    );
}

/// Await the next notification matching `pred`, skipping unrelated ones —
/// the interleaved `%output`/`%layout-change` frames a busy daemon pushes
/// must not satisfy a lifecycle wait.
fn next_notification(
    client: &mut par_mux::mux::MuxClient,
    mut pred: impl FnMut(&par_term_emu_core::tmux_control::TmuxNotification) -> bool,
) -> par_term_emu_core::tmux_control::TmuxNotification {
    let deadline = Instant::now() + common::CEILING;
    while Instant::now() < deadline {
        if let Ok(note) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            if pred(&note) {
                return note;
            }
        }
    }
    panic!("no matching notification arrived within 15s");
}

/// `break-pane`, `join-pane`, and window reorder over the wire:
/// break-pane replies the new window's id and announces it with
/// `%window-add` plus a `%layout-change` for the source; join-pane moves
/// the pane back and closes the emptied window (`%window-close`), with
/// layout changes for both windows; `swap-window` reorders, and
/// `list-windows` reflects the new order.
#[test]
fn panes_break_join_and_windows_reorder_over_the_wire() {
    let fixture = MuxFixture::new("bjr");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s bjr").expect("new-session");
    let moved = client
        .send("split-window -h -t %0")
        .expect("split")
        .join("")
        .trim()
        .to_string();
    let window_two = client
        .send("new-window -n two")
        .expect("new-window")
        .join("")
        .trim()
        .to_string();
    assert!(moved.starts_with('%'), "split replies the pane id: {moved}");
    assert!(
        window_two.starts_with('@'),
        "new-window replies the window id: {window_two}"
    );
    // Flush the setup's own notifications so every wait below matches
    // only the operation it follows.
    while client
        .notifications()
        .recv_timeout(Duration::from_millis(200))
        .is_ok()
    {}

    // break-pane: the pane leaves @0 (its layout drops to one pane) and
    // its new window is announced.
    let broken = client
        .send(&format!("break-pane -s {moved} -n promoted"))
        .expect("break")
        .join("")
        .trim()
        .to_string();
    assert!(
        broken.starts_with('@'),
        "break replies the window id: {broken}"
    );
    let (layout, _) = next_layout_change(&mut client, "", false);
    assert!(
        !(layout.contains('{') || layout.contains('[')),
        "the source window's layout dropped to one pane: {layout}"
    );
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::WindowAdd { window_id, .. }
                if window_id == &broken
        )
    });

    // join-pane: the pane lands back beside %0 (two panes again) and the
    // emptied break window closes.
    let join_reply = client
        .send(&format!("join-pane -s {moved} -t %0"))
        .expect("join")
        .join("");
    assert!(
        !join_reply.contains("error:"),
        "join-pane must succeed: {join_reply}"
    );
    let (layout, _) = next_layout_change(&mut client, "", true);
    assert!(
        layout.contains('{') || layout.contains('['),
        "the destination window holds both panes again: {layout}"
    );
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::WindowClose { window_id }
                if window_id == &broken
        )
    });

    // swap-window: the reorder cue lands and list-windows reflects it.
    client
        .send(&format!("swap-window -s @0 -t {window_two}"))
        .expect("swap");
    next_notification(&mut client, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::SessionsChanged
        )
    });
    let listing = client.send("list-windows").expect("list").join("\n");
    let two_at = listing
        .lines()
        .position(|l| l.starts_with(&window_two))
        .expect("window two is listed");
    let zero_at = listing
        .lines()
        .position(|l| l.starts_with("@0"))
        .expect("window zero is listed");
    assert!(
        two_at < zero_at,
        "the swap moved window two first: {listing}"
    );
}

/// The `version` command: a daemon answers with its build stamp — one line,
/// exactly `mux::build_stamp()`, with no session state involved — so a
/// client can compare the daemon's core build against its own and surface a
/// stale daemon instead of silently missing daemon-side fixes.
#[test]
fn version_reports_the_daemon_build_stamp() {
    let fixture = MuxFixture::new("version");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let handle = std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream = connect_local_stream(path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let reply = command(&mut writer, &mut reader, "version").join("");

    let expected = par_mux::mux::build_stamp();
    assert!(
        reply.contains(expected),
        "the daemon must answer `version` with its build stamp {expected:?}: {reply}"
    );
    // One body line, not a block of diagnostics — clients parse it as the
    // whole identity.
    let body = reply
        .lines()
        .filter(|l| !l.starts_with("%begin") && !l.starts_with("%end"))
        .count();
    assert_eq!(body, 1, "the stamp is exactly one line: {reply}");

    drop(writer);
    let _ = handle;
}

/// The auto-spawned daemon must leave the spawner's session (the gap audit
/// behind card 01a0d9b2f53e killed real daemons this way: a SIGHUP to the
/// spawner's process group took the daemon and every pane with it, no
/// save). `setsid` in `spawn_daemon` puts it in a fresh session with no
/// controlling tty, so terminal-generated signals can never reach it —
/// asserted here as: the daemon leads its own session, that session is not
/// the test's, and it still serves.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_auto_spawned_daemon_runs_in_its_own_session() {
    use nix::unistd::{getpgid, getpgrp, getsid, Pid};
    use par_mux::mux::MuxClient;

    let fixture = MuxFixture::new("setsid");
    // The auto-spawn runs from THIS process: inside a par-mux pane the
    // inherited PAR_MUX_ENV trips the nested-daemon refusal before the
    // spawn is even attempted. The pane marker is cleared in an isolated
    // re-run of this test, never in this process (QA-196).
    if std::env::var_os(REEXEC_MARKER).is_none() {
        assert!(
            rerun_isolated(
                "the_auto_spawned_daemon_runs_in_its_own_session",
                &[],
                &["PAR_MUX_ENV"],
            ),
            "the isolated re-run passes"
        );
        return;
    }
    let mut client =
        MuxClient::connect_or_spawn_at(fixture.socket()).expect("the daemon spawns and serves");
    let daemon = client
        .spawned_daemon_pid()
        .expect("this client started its daemon");
    let daemon = Pid::from_raw(daemon as i32);

    let session = getsid(Some(daemon)).expect("the daemon's session");
    let group = getpgid(Some(daemon)).expect("the daemon's process group");
    assert_eq!(
        session.as_raw(),
        daemon.as_raw(),
        "setsid ran: the daemon leads its own session"
    );
    assert_ne!(
        session.as_raw(),
        getsid(None).expect("the test's own session").as_raw(),
        "the daemon left the spawner's session"
    );
    assert_ne!(
        group.as_raw(),
        getpgrp().as_raw(),
        "the daemon left the spawner's process group"
    );

    let reply = client
        .send_checked("list-sessions")
        .expect("the detached daemon still serves");
    assert!(reply.ok, "list-sessions succeeds: {:?}", reply.body);

    client.kill_spawned_daemon().expect("teardown kill");
}

/// Terminal-generated signals must not stop a serving daemon (tmux ignores
/// the same set on its server): SIGHUP from a closing terminal, SIGINT and
/// SIGQUIT from Ctrl-C / Ctrl-\, SIGTSTP from Ctrl-Z, SIGPIPE from a client
/// socket closing mid-write. SIGTERM stays the clean shutdown path, re-proven
/// by the teardown.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn terminal_signals_leave_the_daemon_serving() {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;

    let fixture = MuxFixture::new("sigignore");
    let mut child = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let stream = connect_local_stream(fixture.socket()).expect("daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s live");

    let daemon = Pid::from_raw(child.id() as i32);
    for sig in [
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
        Signal::SIGTSTP,
        Signal::SIGPIPE,
    ] {
        signal::kill(daemon, sig).unwrap_or_else(|e| panic!("{sig:?} delivered: {e}"));
        // A daemon that died sees EOF (command's own assert) or stops
        // answering (the read blocks); either way this line is the failure.
        let reply = command(&mut writer, &mut reader, "list-sessions").join("");
        assert!(
            reply.contains("live"),
            "the daemon still serves after {sig:?}: {reply}"
        );
    }
    drop((writer, reader));

    common::sigterm_clean(&mut child);
}

/// `--restart` must leave a daemon that survives the terminal it was typed
/// into: it detaches before serving (fork + setsid + stdio to /dev/null,
/// tmux's daemon(1,0) shape), so the invocation itself returns immediately
/// and the serving process leads its own session. Unfixed, `--restart &`
/// stays in the shell's job and closing that terminal kills every pane.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn restart_detaches_before_serving() {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("restart-detach");

    // The parent half: must exit promptly and successfully.
    let mut restart = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--restart")
        .env_remove("PAR_MUX_ENV")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("--restart spawns");
    // Bounded: unfixed, --restart serves in this process forever, and a bare
    // wait() would hang the suite instead of reporting the failure.
    let deadline = Instant::now() + common::CEILING;
    let exited = loop {
        match restart.try_wait().expect("--restart is waitable") {
            Some(status) => break status,
            None if Instant::now() > deadline => {
                let _ = restart.kill();
                panic!("--restart never returned; it must detach instead of serving in-process")
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    assert!(
        exited.success(),
        "--restart reports success from its parent half: {exited:?}"
    );

    // The serving half: a detached grandchild owns the socket.
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(fixture.socket()).is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let stream = connect_local_stream(fixture.socket()).expect("the detached daemon serves");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let reply = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(!reply.contains("%error"), "fresh daemon serves: {reply}");
    // A live session pins the daemon open for the detach proof below.
    // exit-when-empty gives an EMPTY persisting daemon a ~5 s lifetime
    // and attached clients do NOT hold it (server/mod.rs's exit-empty
    // rule), so the proof's ps-scrape raced the grace under load — the
    // 2026-10-09 flake: the daemon demonstrably served, then the scrape
    // found nothing (card 01a1249b19c1). The session makes the tree
    // non-empty and the proof load-tolerant; the --stop teardown below
    // still reaps the daemon.
    let reply = command(&mut writer, &mut reader, "new-session -s keepalive").join("");
    assert!(!reply.contains("%error"), "keepalive session: {reply}");

    // Detach proof: find the serving process by its unique socket path (ps
    // only locates the pid — macOS `ps -o sess` reports 0 for every process,
    // so the session facts come from the getsid/getpgid syscalls instead),
    // then assert it leads its own session and is neither the exited
    // parent's pid nor the test's session.
    let mut daemon_pid = None;
    let deadline = Instant::now() + common::CEILING;
    while daemon_pid.is_none() && Instant::now() < deadline {
        let ps = Command::new("ps")
            .args(["-ww", "-axo", "pid=,args="])
            .output()
            .expect("ps runs");
        let needle = fixture.socket().to_string_lossy().to_string();
        for line in String::from_utf8_lossy(&ps.stdout).lines() {
            let Some(pid) = line.split_whitespace().next() else {
                continue;
            };
            if !line.contains("par-mux") || !line.contains(&needle) {
                continue;
            }
            let pid: i32 = pid.parse().unwrap();
            assert_ne!(
                pid,
                restart.id() as i32,
                "the server is not the exited --restart parent"
            );
            daemon_pid = Some(pid);
            break;
        }
        if daemon_pid.is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let Some(daemon_pid) = daemon_pid else {
        panic!(
            "no serving par-mux process found for {}",
            fixture.socket().display()
        );
    };
    let daemon_pid = Pid::from_raw(daemon_pid);
    let session = nix::unistd::getsid(Some(daemon_pid)).expect("the serving process's session");
    assert_eq!(
        session.as_raw(),
        daemon_pid.as_raw(),
        "setsid ran: the serving process leads its own session"
    );
    assert_ne!(
        session.as_raw(),
        nix::unistd::getsid(None)
            .expect("the test's session")
            .as_raw(),
        "the serving process left the invoker's session"
    );
    assert_ne!(
        nix::unistd::getpgid(Some(daemon_pid))
            .expect("the serving process's group")
            .as_raw(),
        nix::unistd::getpgrp().as_raw(),
        "the serving process left the invoker's process group"
    );
    drop((writer, reader));

    // Teardown: the documented stop path, which also waits for the exit.
    let status = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--stop")
        .env_remove("PAR_MUX_ENV")
        .status()
        .expect("--stop runs");
    assert!(
        status.success(),
        "--stop reaps the detached daemon: {status:?}"
    );
    // The stopped pid must be gone (bounded probe; init reaps the orphan).
    let deadline = Instant::now() + common::CEILING;
    while Instant::now() < deadline {
        if signal::kill(daemon_pid, Some(Signal::SIGCONT)).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// EMFILE on accept must not kill the daemon (card 01a0d9b47393: unfixed, a
/// `ulimit -n 48` daemon plus 40 raw connections ended it — no log, no
/// final save, stale socket left). tmux's server pauses accepting on
/// ENFILE/EMFILE and retries; here the daemon runs with a 48-descriptor
/// table, silent raw connections exhaust it, and the daemon must keep
/// answering an already-accepted client.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn accept_emfile_keeps_the_daemon_serving() {
    use par_mux::mux::MuxClient;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("emfile");
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        // The guard (and the exhaustion assert) reads this child: it must
        // BE the daemon, not the launching half of a detached start.
        .arg("--foreground")
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The audit's live shape: enough descriptors to boot and serve, few
    // enough that a burst of silent clients exhausts the table.
    unsafe {
        command.pre_exec(|| {
            let mut limit: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_cur = limit.rlim_max.min(48);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = common::DaemonGuard::wrap(command.spawn().expect("low-limit daemon spawns"));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("daemon accepts");
    client
        .send_checked("new-session -s emfile")
        .expect("session created");

    // Exhaust: each silent connection is accepted and holds its descriptor
    // (a handler thread blocks reading it forever). Client-side failures
    // (backlog full once the daemon stops accepting) are simply skipped.
    let mut held = Vec::new();
    for _ in 0..80 {
        if let Ok(stream) = connect_local_stream(fixture.socket()) {
            held.push(stream);
        }
    }
    assert!(!held.is_empty(), "the exhaustion connections started");

    // Settle: the daemon must drain the backlog into accepts before the
    // limit bites. Pre-fix, EMFILE breaks the accept loop and the daemon
    // exits within this window (observed via BrokenPipe on the established
    // client); post-fix it backs off and the deadline simply expires.
    // timing: observation window.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if child.try_wait().expect("daemon is waitable").is_some() {
            panic!("the daemon died under descriptor exhaustion; accept must back off on EMFILE");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let reply = client
        .send_checked("list-sessions")
        .expect("the daemon still answers with a full descriptor table");
    assert!(reply.ok, "list-sessions succeeds: {:?}", reply.body);
    assert!(
        reply.body.iter().any(|line| line.contains("emfile")),
        "the session is listed: {:?}",
        reply.body
    );

    drop(held);
    drop(client);
    common::sigterm_clean(&mut child);
}

/// PT-020: under a hard-capped descriptor table the daemon refuses NEW
/// panes with the named contract once the fd reserve is spent — and the
/// accept loop survives, so control clients (including `--stop`) keep
/// working. Pre-fix the daemon spent its last descriptors on panes and
/// refused every control client.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_low_fd_daemon_refuses_new_panes_and_keeps_serving() {
    // A client takes four descriptors, so four caps in a row include one where
    // a client meets a table with none free.
    for cap in 64..68 {
        low_fd_daemon_keeps_serving(cap);
    }
}

#[cfg(unix)]
fn low_fd_daemon_keeps_serving(cap: libc::rlim_t) {
    use par_mux::mux::MuxClient;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("fdgate");
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .env_remove("PAR_MUX_ENV")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Cap the table HARD, so the daemon's own soft-limit raise cannot undo
    // the scarcity.
    unsafe {
        command.pre_exec(move || {
            let mut limit: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_max = cap;
            limit.rlim_cur = cap;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = common::DaemonGuard::wrap(command.spawn().expect("low-limit daemon spawns"));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("daemon accepts");
    let reply = client
        .send_checked("new-session -s fdgate")
        .expect("the daemon answers the first new-session");
    assert!(
        reply.ok,
        "the first pane spawns under the {cap}-descriptor cap: {:?}",
        reply.body
    );

    // Split panes until the gate refuses (or the cap runs out of
    // attempts): each pane spends PTY descriptors against the reserve.
    let mut refused = false;
    for _ in 0..40 {
        let reply = client
            .send_checked("split-window -h -t fdgate -d 'sleep 60'")
            .expect("the daemon answers every split");
        if !reply.ok {
            assert!(
                reply
                    .body
                    .iter()
                    .any(|line| line.contains("file descriptor limit")),
                "the refusal names the contract: {:?}",
                reply.body
            );
            refused = true;
            break;
        }
    }
    assert!(refused, "a {cap}-descriptor daemon must reach the gate");

    // The point of the reserve: the accept loop still works — a control
    // client gets served, and `--stop` reaps the daemon.
    let reply = client
        .send_checked("list-sessions")
        .expect("the daemon still answers with a spent reserve");
    assert!(reply.ok, "list-sessions succeeds: {:?}", reply.body);

    // Idle clients take what the panes left; the reserve is theirs to use,
    // so a --stop behind them is still served.
    let idle: Vec<MuxClient> = (0..6)
        .filter_map(|_| {
            let mut idle = MuxClient::connect(fixture.socket()).ok()?;
            idle.send_checked("version").ok()?;
            Some(idle)
        })
        .collect();
    assert_eq!(idle.len(), 6, "every idle client is served at cap {cap}");

    drop(client);
    let status = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--stop")
        .env_remove("PAR_MUX_ENV")
        .status()
        .expect("--stop runs");
    assert!(status.success(), "--stop reaches the daemon: {status:?}");
    let deadline = Instant::now() + common::CEILING;
    while child.try_wait().expect("daemon is waitable").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// SEC-104: a control line over the 1 MiB budget is answered with one
/// `%error` block and the connection is closed — and the daemon keeps
/// serving other clients afterwards. This is the complete-line case; the
/// unterminated stream is `an_unterminated_stream_over_budget_closes_the_connection`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn oversized_control_line_gets_error_and_close() {
    use std::io::{BufRead, Write as _};

    let fixture = MuxFixture::new("sec104");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let handle = std::thread::spawn(move || server.run());
    wait_listening(path);

    {
        let stream = connect_local_stream(path).expect("connect");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);

        let oversized = format!("send-keys -l {}\n", "x".repeat(1024 * 1024 + 64));
        // The daemon stops reading once the budget trips, so the tail of the
        // write may hit a closed socket — that teardown is expected, and the
        // reply below is the assertion that matters.
        let _ = writer.write_all(oversized.as_bytes());
        let _ = writer.flush();

        let mut reply = String::new();
        let deadline = Instant::now() + common::CEILING;
        while Instant::now() < deadline {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    reply.push_str(&line);
                    if line.starts_with("%error") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        assert!(
            reply.contains("%error"),
            "an over-budget line must be answered with an %error block: {reply}"
        );
        assert!(
            reply.contains("1 MiB"),
            "the error must name the budget: {reply}"
        );
    }

    // The daemon is unharmed: a fresh client gets a normal reply.
    wait_listening(path);
    let stream = connect_local_stream(path).expect("second connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let listed = command(&mut writer, &mut reader, "list-panes").join("");
    assert!(
        listed.contains('%'),
        "the daemon must keep serving other clients: {listed}"
    );

    drop(writer);
    drop(reader);
    let _ = handle;
    drop(fixture);
}

/// SEC-127: a client streaming bytes with no newline at all is cut off near
/// the 1 MiB budget. The old loop only checked the budget after `read_line`
/// returned, and `read_line` never returns without a newline, so the daemon
/// kept consuming (measured: 256 MiB in, RSS 12 → 279 MiB) and never
/// answered.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_unterminated_stream_over_budget_closes_the_connection() {
    #[cfg(unix)]
    use interprocess::local_socket::traits::Stream as _;
    use std::io::{BufRead, Write as _};

    const TOTAL: usize = 8 * 1024 * 1024;
    const CHUNK: usize = 64 * 1024;

    let fixture = MuxFixture::new("sec127");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let handle = std::thread::spawn(move || server.run());
    wait_listening(path);

    {
        let stream = connect_local_stream(path).expect("connect");
        // Unix only (named pipes reject I/O timeouts): keeps a daemon that
        // never answers from parking this test in `read_line` forever.
        let _ = stream.set_recv_timeout(Some(Duration::from_millis(250)));
        let mut writer = stream.try_clone().expect("clone");
        let _ = writer.set_send_timeout(Some(common::CEILING));
        let mut reader = BufReader::new(stream);

        let pushed = std::thread::spawn(move || {
            let mut total = 0usize;
            if writer.write_all(b"send-keys -l ").is_err() {
                return total;
            }
            let chunk = vec![b'x'; CHUNK];
            while total < TOTAL {
                if writer.write_all(&chunk).is_err() {
                    break;
                }
                total += CHUNK;
            }
            total
        });

        let mut reply = String::new();
        let mut closed = false;
        // Outside the loop: a recv-timeout wake mid-line leaves the partial
        // in `line` for the next read to finish.
        let mut line = String::new();
        let deadline = Instant::now() + common::CEILING;
        while Instant::now() < deadline {
            match reader.read_line(&mut line) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(_) => {
                    reply.push_str(&line);
                    line.clear();
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                // A reset after the %error block is the close, too.
                Err(_) => {
                    closed = true;
                    break;
                }
            }
        }
        assert!(
            reply.contains("%error") && reply.contains("1 MiB"),
            "an unterminated over-budget stream must be answered with the budget %error: {reply:?}"
        );
        assert!(closed, "the connection must close after the %error block");
        let total = pushed.join().expect("writer thread");
        assert!(
            total < 4 * 1024 * 1024,
            "the daemon must stop consuming near the budget, but it took {total} bytes"
        );
    }

    wait_listening(path);
    let stream = connect_local_stream(path).expect("second connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let listed = command(&mut writer, &mut reader, "list-panes").join("");
    assert!(
        listed.contains("%end"),
        "the daemon must keep serving other clients: {listed}"
    );

    drop(writer);
    drop(reader);
    let _ = handle;
    drop(fixture);
}

/// `split-window -b` (card 01a0ea74): the new pane is placed BEFORE the
/// target — left of it under `-h`, above it in the default direction.
/// `list-panes` walks the layout's leaf order, so its line order is the
/// on-screen left-to-right / top-to-bottom order.
#[test]
fn split_window_b_places_the_new_pane_before_its_target() {
    let fixture = MuxFixture::new("splitb");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s splitb").expect("new-session");

    // Side by side, new pane LEFT of the target.
    let first = client
        .send("split-window -b -h -t %0")
        .expect("split")
        .join("")
        .trim()
        .to_string();
    assert_eq!(first, "%1", "the reply is the new pane id");
    let listed = client.send("list-panes").expect("list").join("\n");
    let order: Vec<&str> = listed.lines().map(str::trim).collect();
    assert_eq!(
        order,
        vec!["%1", "%0"],
        "-b -h puts the new pane left: {listed}"
    );

    // Default direction, new pane ABOVE its target.
    let second = client
        .send("split-window -b -t %1")
        .expect("split")
        .join("")
        .trim()
        .to_string();
    assert_eq!(second, "%2");
    let listed = client.send("list-panes").expect("list").join("\n");
    let order: Vec<&str> = listed.lines().map(str::trim).collect();
    assert_eq!(
        order,
        vec!["%2", "%1", "%0"],
        "-b stacks the second new pane above: {listed}"
    );
}

/// The `cmd=` token of a `pane-info` reply (card 01a0ea74): the pane's
/// foreground command — the deepest descendant of its child process, so a
/// pane running a job under the shell reports the job while an idle pane
/// reports the shell itself.
///
/// Unix-only: the process table snapshot is `None` on Windows, so the
/// token is legitimately absent there and the poll below could only fail.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn pane_info_reports_the_panes_foreground_command() {
    use base64::Engine as _;

    fn cmd_token(reply: &str) -> Option<String> {
        let token = reply.split_whitespace().find(|t| t.starts_with("cmd="))?;
        let encoded = token.strip_prefix("cmd=")?;
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    }

    let fixture = MuxFixture::new("fgcmd");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s fgcmd").expect("new-session");

    // Idle: the token names the pane's own shell. The shell may take a
    // moment to appear in the process table, so poll for a non-empty name.
    let deadline = Instant::now() + common::CEILING;
    let idle_name = loop {
        let reply = client.send("pane-info -t %0").expect("info").join("");
        if let Some(name) = cmd_token(&reply).filter(|n| !n.is_empty()) {
            break name;
        }
        assert!(
            Instant::now() < deadline,
            "an idle pane must name its shell: last reply {reply}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_ne!(
        idle_name, "sleep",
        "the idle pane is not running the job yet"
    );

    // A child process takes the foreground: sleep runs under the shell.
    client
        .send("send-keys -t %0 'sleep 15' Enter")
        .expect("send");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let reply = client.send("pane-info -t %0").expect("info").join("");
        if cmd_token(&reply).as_deref() == Some("sleep") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cmd= must report the running job: last reply {reply}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// ARC-095: a held-dead pane's exit is a query, not only a push. A client
/// that connects after `%pane-exited` reads the code from `pane-info`'s
/// `exited=` token.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn pane_info_reports_exit_for_held_pane() {
    let fixture = MuxFixture::new("paneexit");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut first = par_mux::mux::MuxClient::connect(path).expect("connect");
    first.send("new-session -s paneexit").expect("new-session");
    first
        .send("respawn-pane -t %0 -k exit 3")
        .expect("respawn into exit 3");
    next_notification(&mut first, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneExited {
                pane_id,
                exit_code: Some(3),
            } if pane_id == "%0"
        )
    });

    // A client that missed the push.
    let mut late = par_mux::mux::MuxClient::connect(path).expect("connect late");
    let reply = late.send("pane-info -t %0").expect("info").join("");
    assert!(
        reply.split_whitespace().any(|token| token == "exited=3"),
        "a held pane's pane-info carries its exit code: {reply:?}"
    );
    assert!(
        !reply.contains("cmd="),
        "a reaped child has no foreground command: {reply:?}"
    );
}

/// ARC-095: a live pane's `pane-info` carries no `exited=` token.
#[test]
fn pane_info_live_pane_has_no_exited_token() {
    let fixture = MuxFixture::new("panelive");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s panelive").expect("new-session");
    let reply = client.send("pane-info -t %0").expect("info").join("");
    assert!(
        reply.starts_with("%0 @0 "),
        "pane-info answers for the live pane: {reply:?}"
    );
    assert!(
        !reply.contains("exited="),
        "a live pane has no exited= token: {reply:?}"
    );
}

/// QA-230 (ENH-037): a registering client's held-state replay is queued
/// ahead of its first command's reply — on the raw wire, `%pane-exited` for
/// the held pane and the zoomed window's `%layout-change` (raw flags `Z`)
/// are the only lines before the `%begin` of the reply, and that reply is
/// the first command's (number 1).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn held_state_replay_precedes_the_first_commands_reply() {
    use std::io::{BufRead, Write as _};

    let fixture = MuxFixture::new("replayord");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    // Client A builds the state a late client must replay: pane %1 held
    // with exit 7 and window @0 zoomed. Both waits prove the daemon has
    // settled that state before B ever registers.
    let mut a = par_mux::mux::MuxClient::connect(path).expect("connect");
    a.send("new-session -s replayord").expect("new-session");
    a.send("split-window -h -t %0").expect("split");
    a.send("respawn-pane -t %1 -k exit 7").expect("hold %1");
    next_notification(&mut a, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneExited {
                pane_id,
                exit_code: Some(7),
            } if pane_id == "%1"
        )
    });
    a.send("resize-pane -t %0 -Z").expect("zoom");
    next_layout_change(&mut a, "Z", true);

    // Client B registers by sending its first command; every line before
    // the reply's %begin must be held-state replay.
    let stream = connect_local_stream(path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    writeln!(writer, "list-panes").expect("write first command");
    writer.flush().expect("flush");

    let (mut saw_exit, mut saw_zoom) = (false, false);
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read wire");
        assert!(n > 0, "server closed before the reply's %begin");
        if line.starts_with("%begin") {
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.starts_with("%pane-exited %1 7") {
            saw_exit = true;
        } else if trimmed.starts_with("%layout-change") && trimmed.ends_with(" Z") {
            saw_zoom = true;
        } else {
            panic!("a line before the reply's %begin is not held-state replay: {trimmed:?}");
        }
    }
    assert!(
        saw_exit,
        "the held pane's %pane-exited must precede the reply"
    );
    assert!(
        saw_zoom,
        "the zoomed window's %layout-change must precede the reply"
    );

    // Drain the reply block so teardown never races a full socket buffer.
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read wire");
        assert!(n > 0, "server closed before %end");
        if line.starts_with("%end") || line.starts_with("%error") {
            break;
        }
    }
}

/// QA-230 (ENH-037): on a fresh control connection the replay also precedes
/// the `%begin` framing itself — the bare replay lines are wrapped in
/// nothing, and the first `%begin` on the wire opens the first command's
/// block. The first line here is an unknown command, so registration runs
/// on the error-reply path and the numbered `%error` block is what the
/// replay precedes.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn replay_precedes_begin_framing_on_a_fresh_control_connection() {
    use std::io::{BufRead, Write as _};

    let fixture = MuxFixture::new("replayfrm");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut a = par_mux::mux::MuxClient::connect(path).expect("connect");
    a.send("new-session -s replayfrm").expect("new-session");
    a.send("respawn-pane -t %0 -k exit 3").expect("hold %0");
    next_notification(&mut a, |note| {
        matches!(
            note,
            par_term_emu_core::tmux_control::TmuxNotification::PaneExited {
                pane_id,
                exit_code: Some(3),
            } if pane_id == "%0"
        )
    });

    // A fresh connection whose first line is an unknown command.
    let stream = connect_local_stream(path).expect("connect");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    writeln!(writer, "no-such-command").expect("write unknown command");
    writer.flush().expect("flush");

    let mut saw_exit = false;
    let begin;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read wire");
        assert!(n > 0, "server closed before any %begin");
        if line.starts_with("%begin") {
            begin = line.clone();
            break;
        }
        let trimmed = line.trim_end();
        if trimmed.starts_with("%pane-exited %0 3") {
            saw_exit = true;
        } else {
            panic!("a line before the first %begin is not held-state replay: {trimmed:?}");
        }
    }
    assert!(
        saw_exit,
        "the held pane's %pane-exited must precede the framing"
    );
    let mut block = begin;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read wire");
        assert!(n > 0, "server closed before the block closed");
        block.push_str(&line);
        if line.starts_with("%end") || line.starts_with("%error") {
            break;
        }
    }
    assert!(
        block.contains("%error"),
        "the unknown command is rejected with an error block: {block:?}"
    );
}

/// ENH-042: `pane-exited-replay` pushes the held panes' `%pane-exited` lines
/// to the issuing client's stream only, with an empty reply block; the
/// other connected clients receive nothing new.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn pane_exited_replay_reaches_only_the_issuing_client() {
    use par_term_emu_core::tmux_control::TmuxNotification;

    let fixture = MuxFixture::new("exitreplay");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut a = par_mux::mux::MuxClient::connect(path).expect("connect a");
    a.send("new-session -s exitreplay").expect("new-session");
    a.send("split-window -h -t %0").expect("split");
    a.send("respawn-pane -t %1 -k exit 7").expect("hold %1");
    let held = |note: &TmuxNotification| {
        matches!(
            note,
            TmuxNotification::PaneExited { pane_id, exit_code: Some(7) } if pane_id == "%1"
        )
    };
    next_notification(&mut a, held);

    // B and C register on their first command; registration replay delivers
    // the held exit once to each. Consume it so the on-demand replay is the
    // next one B sees.
    let mut b = par_mux::mux::MuxClient::connect(path).expect("connect b");
    b.send("list-panes").expect("register b");
    next_notification(&mut b, held);
    let mut c = par_mux::mux::MuxClient::connect(path).expect("connect c");
    c.send("list-panes").expect("register c");
    next_notification(&mut c, held);

    let reply = b.send_checked("pane-exited-replay").expect("replay");
    assert!(reply.ok, "pane-exited-replay succeeds: {:?}", reply.body);
    assert!(
        reply.body.iter().all(|line| line.is_empty()),
        "the reply body is empty, the pushed lines are the payload: {:?}",
        reply.body
    );
    next_notification(&mut b, held);

    // Give any wrongly broadcast copy time to land, then check the other
    // clients saw no exit line.
    std::thread::sleep(Duration::from_millis(500));
    for (name, client) in [("a", &a), ("c", &c)] {
        while let Ok(note) = client.notifications().try_recv() {
            assert!(
                !matches!(note, TmuxNotification::PaneExited { .. }),
                "client {name} must not receive another client's replay: {note:?}"
            );
        }
    }
}

/// ENH-042: with no held panes `pane-exited-replay` succeeds with an empty
/// reply and pushes no `%pane-exited` line.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn pane_exited_replay_with_no_held_panes_is_empty() {
    use par_term_emu_core::tmux_control::TmuxNotification;

    let fixture = MuxFixture::new("exitnone");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client.send("new-session -s exitnone").expect("new-session");
    let reply = client.send_checked("pane-exited-replay").expect("replay");
    assert!(reply.ok, "succeeds with nothing held: {:?}", reply.body);
    assert!(
        reply.body.iter().all(|line| line.is_empty()),
        "empty reply: {:?}",
        reply.body
    );
    std::thread::sleep(Duration::from_millis(300));
    while let Ok(note) = client.notifications().try_recv() {
        assert!(
            !matches!(note, TmuxNotification::PaneExited { .. }),
            "no held pane, no %pane-exited: {note:?}"
        );
    }
}

/// Card 01a1981a: the loss window-add-replay exists to close. A created
/// session's `%window-add` is recorded in the ring, but 1024 recorded
/// events later the ring has evicted it — `events --since 0` can no
/// longer hand it to a first-attaching client, which is the permanent
/// loss par-term's adoption starves on. `window-add-replay -t` rebuilds
/// the same line from the live tree instead, so adoption is deterministic
/// under eviction.
/// rename-window's name is raw rest-of-line: an ordinary apostrophe is
/// data, not a quote error (the 0.100.0 PM-034 gap par-term's pin bump
/// found). The daemon round-trips the raw name — the attach rename modal
/// sends raw too.
#[test]
fn a_window_rename_keeps_an_apostrophe_in_the_raw_name() {
    let fixture = MuxFixture::new("apostrophe");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client
        .send_checked("new-session -s apostrophe")
        .expect("new-session");
    let reply = client
        .send_checked("list-windows -t apostrophe")
        .expect("list-windows");
    let win = reply.body[0]
        .split_whitespace()
        .next()
        .expect("window id")
        .to_string();
    client
        .send_checked(&format!("rename-window -t {win} it's docs"))
        .expect("rename with apostrophe");
    let reply = client
        .send_checked("list-windows -t apostrophe")
        .expect("list-windows");
    assert!(
        reply.body.iter().any(|l| l.contains("it's docs")),
        "the raw name with its apostrophe round-trips: {:?}",
        reply.body
    );
}

#[test]
fn window_add_replay_recovers_a_session_lost_to_ring_eviction() {
    use par_term_emu_core::tmux_control::TmuxNotification;

    let fixture = MuxFixture::new("winreplay");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client
        .send("new-session -s winreplay")
        .expect("new-session");

    // The created window's id, and the recorded `%window-add` in the ring.
    let reply = client
        .send_checked("list-windows -t winreplay")
        .expect("list-windows");
    let win = reply.body[0]
        .split_whitespace()
        .next()
        .expect("window id")
        .to_string();
    let events = client.send_checked("events --since 0").expect("events");
    let recorded = events
        .body
        .iter()
        .find(|line| line.contains("%window-add") && line.contains(&win))
        .expect("the %window-add was recorded with its layout triple")
        .clone();

    // Churn past the ring capacity: every rename records an event, so
    // the `%window-add` falls out the back of the 1024-entry ring.
    for i in 0..1100 {
        client
            .send_checked(&format!("rename-window -t {win} w{i}"))
            .expect("rename");
    }
    let events = client.send_checked("events --since 0").expect("events");
    assert!(
        !events
            .body
            .iter()
            .any(|line| line.contains("%window-add") && line.contains(&win)),
        "the %window-add is evicted from the ring — the loss the card demonstrates"
    );

    // The recovery: the replay rebuilds the same wire line from the tree.
    let reply = client
        .send_checked("window-add-replay -t winreplay")
        .expect("replay");
    assert!(reply.ok, "window-add-replay succeeds: {:?}", reply.body);
    let note = next_notification(
        &mut client,
        |n| matches!(n, TmuxNotification::WindowAdd { window_id, .. } if window_id == &win),
    );
    let TmuxNotification::WindowAdd {
        window_layout,
        window_visible_layout,
        window_raw_flags,
        ..
    } = note
    else {
        unreachable!("matched");
    };
    // The replayed form matches the recorded form's payload (the seq and
    // timestamp prefix aside) and carries the layout triple like a live
    // broadcast would.
    assert!(recorded.contains(&format!("%window-add {win}")));
    assert!(!window_layout.is_empty(), "layout triple present");
    assert!(window_visible_layout == window_layout);
    assert!(window_raw_flags.is_empty());
}

/// The unique-names rule over a live socket: a second `new-session` with
/// a taken name is answered `duplicate session: <name>`, renaming onto a
/// taken name refuses while keeping a session's own name succeeds, and
/// the nameless default walks past taken names.
#[test]
fn duplicate_session_names_refuse_over_the_wire() {
    let fixture = MuxFixture::new("dupnames");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _server = std::thread::spawn(move || server.run());
    wait_listening(path);
    let stream = connect_local_stream(path).expect("daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);

    command(&mut writer, &mut reader, "new-session -s par");
    let reply = command(&mut writer, &mut reader, "new-session -s par").join("");
    assert!(
        reply.contains("duplicate session: par"),
        "the taken name refuses: {reply}"
    );

    // rename-session onto the taken name refuses; keeping its own name
    // succeeds.
    command(&mut writer, &mut reader, "new-session -s other");
    let reply = command(&mut writer, &mut reader, "rename-session -t $1 par").join("");
    assert!(
        reply.contains("duplicate session: par"),
        "rename onto a taken name refuses: {reply}"
    );
    command(&mut writer, &mut reader, "rename-session -t $1 other");

    // The nameless default walks past taken names instead of failing.
    command(&mut writer, &mut reader, "new-session");
    let listed = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(
        listed.lines().any(|l| l.trim() == "+0: main: $2: 0"),
        "the nameless create took the lowest free numeric name: {listed}"
    );
}

/// The workspace commands over a live daemon socket: create, list, select,
/// rename, kill, the workspace-filtered list-sessions, and the
/// `%workspaces-changed` broadcast a second client receives.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn workspace_commands_over_the_wire() {
    let fixture = MuxFixture::new("wswire");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _server = std::thread::spawn(move || server.run());
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        // An observer client, connected before anything happens: everything
        // it sees is a broadcast. It joins the broadcast set on its first
        // control command.
        let mut observer = par_mux::mux::MuxClient::connect(path).expect("connect");
        let _ = observer.send("list-panes");

        let reply = command(&mut writer, &mut reader, "new-workspace -n dev").join("");
        assert!(
            reply.lines().any(|l| l.trim() == "+0"),
            "new-workspace replies with the id: {reply}"
        );

        let listed = command(&mut writer, &mut reader, "list-workspaces").join("");
        assert!(
            listed.lines().any(|l| l.trim() == "+0: dev active"),
            "the new workspace is active: {listed}"
        );

        // new-workspace spawns the workspace's FIRST session/window (the
        // manual-pass report: a created workspace highlighted in the side
        // panel while the view had nothing to land on), so the workspace
        // is landable the moment it exists; the session is named after
        // the workspace.
        let sessions = command(&mut writer, &mut reader, "list-sessions -t dev").join("");
        assert!(
            sessions.lines().any(|l| l.contains("$0: dev")),
            "the created workspace carries its first session: {sessions}"
        );

        // A further session lands in the active workspace; bare
        // list-sessions carries the workspace prefix.
        command(&mut writer, &mut reader, "new-session -s ws-svc");
        let sessions = command(&mut writer, &mut reader, "list-sessions").join("");
        assert!(
            sessions.lines().any(|l| l.trim() == "+0: dev: $1: ws-svc"),
            "the workspace prefix rides the session line: {sessions}"
        );

        // The filter form.
        let filtered = command(&mut writer, &mut reader, "list-sessions -t dev").join("");
        assert!(filtered.lines().any(|l| l.contains("ws-svc")));

        // select + rename across two workspaces.
        command(&mut writer, &mut reader, "new-workspace -n beta");
        command(&mut writer, &mut reader, "select-workspace -t +0");
        let listed = command(&mut writer, &mut reader, "list-workspaces").join("");
        assert!(listed.lines().any(|l| l.trim() == "+0: dev active"));
        command(&mut writer, &mut reader, "rename-workspace -t +0 prod");
        let listed = command(&mut writer, &mut reader, "list-workspaces").join("");
        // prod is the active workspace, so its line carries the marker.
        assert!(listed.lines().any(|l| l.trim() == "+0: prod active"));

        // kill-workspace takes the workspace's session with it.
        command(&mut writer, &mut reader, "kill-workspace -t prod");
        let sessions = command(&mut writer, &mut reader, "list-sessions").join("");
        assert!(
            !sessions.contains("ws-svc"),
            "the killed workspace's session went with it: {sessions}"
        );

        // The observer saw the %workspaces-changed broadcasts (new-workspace,
        // select, rename, and kill all cue the roster).
        let mut saw = 0;
        let deadline = Instant::now() + common::CEILING;
        while Instant::now() < deadline && saw < 2 {
            match observer
                .notifications()
                .recv_timeout(Duration::from_millis(200))
            {
                Ok(par_term_emu_core::tmux_control::TmuxNotification::WorkspacesChanged) => {
                    saw += 1;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw >= 1, "the observer received %workspaces-changed");
    }
}

// ---- Smallest-attached-client sizing + shared-selection sync ----
//
// Two real client connections against one daemon: A drives, B observes.

/// The last `%layout-change` line's window extent, parsed from the layout
/// triple's `0000,COLSxROWS,0,0,N` window header field.
fn last_layout_size(text: &str) -> Option<(u32, u32)> {
    text.lines()
        .rfind(|l| l.starts_with("%layout-change "))
        .and_then(|line| {
            // `%layout-change @N <layout> <visible> <flags>` — the extent
            // is the window header field `0000,COLSxROWS,0,0,N`.
            line.split_whitespace()
                .nth(2)
                .and_then(|triple| triple.split(',').nth(1))
                .and_then(|extent| {
                    let (cols, rows) = extent.split_once('x')?;
                    Some((cols.parse().ok()?, rows.parse().ok()?))
                })
        })
}

/// Probe with `probe` until `needle` appears in the accumulated stream
/// (pushes ride the probes as body noise), returning everything read.
fn poll_until(
    writer: &mut impl std::io::Write,
    reader: &mut impl std::io::BufRead,
    probe: &str,
    needle: &str,
) -> String {
    let mut seen = String::new();
    let deadline = Instant::now() + common::CEILING;
    while !seen.contains(needle) {
        seen.push_str(&command(writer, reader, probe).join(""));
        assert!(
            Instant::now() < deadline,
            "never saw {needle:?}; read so far: {seen}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    seen
}

/// Poll `probes` times and return the accumulated stream (assertions about
/// what must NOT appear run over the whole accumulation).
fn poll_times(
    writer: &mut impl std::io::Write,
    reader: &mut impl std::io::BufRead,
    probe: &str,
    probes: usize,
) -> String {
    let mut seen = String::new();
    for _ in 0..probes {
        seen.push_str(&command(writer, reader, probe).join(""));
        std::thread::sleep(Duration::from_millis(25));
    }
    seen
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn window_sizes_to_the_smallest_viewing_client_and_grows_on_disconnect() {
    let fixture = MuxFixture::new("minsize");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s min");
    let pane = pane_ids(&command(&mut writer_a, &mut reader_a, "list-panes").join("")).remove(0);

    // B registers and reports a smaller grid against the same window.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");
    let b_report = command(
        &mut writer_b,
        &mut reader_b,
        &format!("refresh-client -t {pane} -C 60x20"),
    );
    assert!(
        b_report.iter().any(|l| l.starts_with("%end")),
        "B's size report must succeed: {b_report:?}"
    );

    // A reports larger: the window takes the componentwise minimum (60x20).
    // The broadcast precedes the issuer's reply on the wire, so A's own
    // report read carries B's %layout-change line — the poll seeds from it.
    let report = command(
        &mut writer_a,
        &mut reader_a,
        &format!("refresh-client -t {pane} -C 100x30"),
    );
    assert!(
        report.iter().any(|l| l.starts_with("%end")),
        "A's size report must succeed: {report:?}"
    );
    let mut seen: Vec<String> = report;
    seen.extend(b_report);
    let deadline = Instant::now() + common::CEILING;
    while !seen.join("").contains("%layout-change @0 0000,60x20") {
        seen.extend(command(&mut writer_a, &mut reader_a, "list-panes"));
        assert!(
            Instant::now() < deadline,
            "never saw the 60x20 minimum; read so far: {:?}",
            seen.join("")
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    // Repeated identical reports from B never move the grid again, and a
    // report that moves nothing wakes no other client — the
    // no-feedback-loop property, observed live from A's stream.
    for _ in 0..3 {
        command(
            &mut writer_b,
            &mut reader_b,
            &format!("refresh-client -t {pane} -C 60x20"),
        );
    }
    let stable = poll_times(&mut writer_a, &mut reader_a, "list-panes", 4);
    assert_eq!(
        last_layout_size(&stable),
        None,
        "repeated reports must not re-broadcast the layout; stream: {}",
        stable.escape_debug()
    );

    // B disconnects: its contribution is dropped and the window grows to
    // A's report.
    drop(writer_b);
    drop(reader_b);
    poll_until(
        &mut writer_a,
        &mut reader_a,
        "list-panes",
        "%layout-change @0 0000,100x30",
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_tab_switch_broadcasts_the_session_window_change_to_the_other_client() {
    let fixture = MuxFixture::new("tabsync");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s tabs");
    command(&mut writer_a, &mut reader_a, "new-window");

    // B registers BEFORE the switch so it is in the broadcast set.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");

    command(&mut writer_a, &mut reader_a, "select-window -t @1");
    let seen = poll_until(
        &mut writer_b,
        &mut reader_b,
        "list-panes",
        "%session-window-changed $0 @1",
    );
    assert!(
        seen.contains("%session-window-changed $0 @1"),
        "client B learns the session's window moved: {seen}"
    );
}

/// Zoom truth is per-window and broadcast: A's `resize-pane -Z` reaches a
/// second client as a `Z`-flagged `%layout-change` for the window, and A's
/// select-away (which unzooms) reaches it as an unflagged one — the cue
/// every attached render client sets its ` Z ` status from.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_zoom_and_its_select_away_unzoom_reach_the_other_client() {
    let fixture = MuxFixture::new("zoomsync");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s zoom");
    command(&mut writer_a, &mut reader_a, "split-window -h -t %0");

    // B registers BEFORE the zoom so it is in the broadcast set.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");

    command(&mut writer_a, &mut reader_a, "resize-pane -t %0 -Z");
    let zoomed = poll_until(&mut writer_b, &mut reader_b, "list-panes", " Z\n");
    assert!(
        zoomed
            .lines()
            .any(|l| l.starts_with("%layout-change @0 ") && l.ends_with(" Z")),
        "B sees the window's zoom flag: {zoomed}"
    );

    command(&mut writer_a, &mut reader_a, "select-pane -t %1");
    let unzoomed = poll_until(
        &mut writer_b,
        &mut reader_b,
        "list-panes",
        "%window-pane-changed @0 %1",
    );
    let after_zoom = unzoomed
        .lines()
        .rfind(|l| l.starts_with("%layout-change @0 "))
        .expect("the select-away unzoom broadcasts a layout change");
    assert!(
        after_zoom.ends_with(' '),
        "the select-away unzoom clears the flag: {after_zoom:?}"
    );
}

/// Client lifecycle: a second client's registration (its first control
/// command) reaches the already-registered client as
/// `%client-attached <id>`, and its socket drop — the same teardown an
/// eviction ends in — as `%client-left <id> $S @W`, naming the window it
/// was displaying. The joining client never sees its own attach line.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn client_attach_and_drop_broadcast_lifecycle_lines() {
    let fixture = MuxFixture::new("clientlife");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    // A registers FIRST so it is in the broadcast set for B's lifecycle.
    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s life");
    let pane = pane_ids(&command(&mut writer_a, &mut reader_a, "list-panes").join("")).remove(0);

    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    let b_first = command(&mut writer_b, &mut reader_b, "list-panes").join("");
    assert!(
        !b_first.contains("%client-attached"),
        "the joining client is not told about itself: {b_first}"
    );
    // Registered but silent about its size: not announced yet.
    let before_size = poll_times(&mut writer_a, &mut reader_a, "list-panes", 6);
    assert!(
        !before_size.contains("%client-attached"),
        "a client that has not reported a size is not announced: {before_size}"
    );
    command(
        &mut writer_b,
        &mut reader_b,
        &format!("refresh-client -t {pane} -C 60x20"),
    );

    let attached = poll_until(
        &mut writer_a,
        &mut reader_a,
        "list-panes",
        "%client-attached ",
    );
    let id = attached
        .lines()
        .find_map(|l| l.strip_prefix("%client-attached "))
        .expect("the attach line")
        .trim()
        .to_string();
    assert!(
        !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
        "the attach line carries a numeric client id: {id:?}"
    );

    drop(writer_b);
    drop(reader_b);
    let left = poll_until(&mut writer_a, &mut reader_a, "list-panes", "%client-left ");
    let line = left
        .lines()
        .find(|l| l.starts_with("%client-left "))
        .expect("the left line");
    assert_eq!(
        line,
        format!("%client-left {id} $0 @0"),
        "the left line names the same client and the window it displayed"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_client_that_never_reports_a_size_causes_no_lifecycle_lines() {
    let fixture = MuxFixture::new("clientquiet");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s quiet");

    // A one-shot command client: registers, never reports a size, leaves.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");
    drop(writer_b);
    drop(reader_b);

    let seen = poll_times(&mut writer_a, &mut reader_a, "list-panes", 12);
    assert!(
        !seen.contains("%client-attached") && !seen.contains("%client-left"),
        "a client that never reported a size is neither announced nor missed: {seen}"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_workspace_switch_broadcasts_the_display_move_to_the_other_client() {
    let fixture = MuxFixture::new("wssync");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s first");
    // A second workspace with its auto-spawned first session; the daemon's
    // displayed view now sits in +1.
    command(&mut writer_a, &mut reader_a, "new-workspace -n alt");

    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");

    // Switching back to the first workspace moves the shared display; the
    // notification's `client` field carries the workspace (+0), the rest
    // names the session the display landed on.
    command(&mut writer_a, &mut reader_a, "select-workspace -t +0");
    let seen = poll_until(
        &mut writer_b,
        &mut reader_b,
        "list-panes",
        "%client-session-changed +0 ",
    );
    assert!(
        seen.contains("%client-session-changed +0 $0"),
        "client B learns the displayed session moved: {seen}"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_control_client_that_never_reports_a_size_never_constrains() {
    let fixture = MuxFixture::new("noconstrain");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s solo");

    // B registers (joins the broadcast set) but NEVER reports a size —
    // the plain control / roster-watcher shape.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");

    // Several polls: no %layout-change may appear from B's mere
    // registration.
    let quiet = poll_times(&mut writer_a, &mut reader_a, "list-panes", 4);
    assert!(
        !quiet.contains("%layout-change"),
        "an unreported control connection must not move any grid: {quiet}"
    );

    // A report still lands: the window takes A's own extent. The issuer's
    // own broadcast rides its report reply, so assert there.
    let pane = pane_ids(&command(&mut writer_a, &mut reader_a, "list-panes").join("")).remove(0);
    let report = command(
        &mut writer_a,
        &mut reader_a,
        &format!("refresh-client -t {pane} -C 90x26"),
    );
    assert!(
        report.join("").contains("%layout-change @0 0000,90x26"),
        "A's own report sizes the window to 90x26: {report:?}"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_following_client_reconstructs_the_switched_window_screen() {
    let fixture = MuxFixture::new("rescreen");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);

    let stream_a = connect_local_stream(path).expect("client A");
    let mut writer_a = stream_a.try_clone().expect("clone");
    let mut reader_a = BufReader::new(stream_a);
    command(&mut writer_a, &mut reader_a, "new-session -s rescreen");
    command(&mut writer_a, &mut reader_a, "new-window");
    let second_pane =
        pane_ids(&command(&mut writer_a, &mut reader_a, "list-panes -t @1").join("")).remove(0);
    // Distinctive output on the second window's pane.
    command(
        &mut writer_a,
        &mut reader_a,
        &format!("send-keys -t {second_pane} -l 'echo PARMUXSYNC_OK'"),
    );
    command(
        &mut writer_a,
        &mut reader_a,
        &format!("send-keys -t {second_pane} Enter"),
    );

    // B registers, then sees the shared selection land on @1.
    let stream_b = connect_local_stream(path).expect("client B");
    let mut writer_b = stream_b.try_clone().expect("clone");
    let mut reader_b = BufReader::new(stream_b);
    command(&mut writer_b, &mut reader_b, "list-panes");
    command(&mut writer_a, &mut reader_a, "select-window -t @1");
    poll_until(
        &mut writer_b,
        &mut reader_b,
        "list-panes",
        "%session-window-changed $0 @1",
    );

    // The pump's follow, spelled over the wire: a pane resync (no -C)
    // replays the pane's screen-restore stream, which a REAL terminal
    // emulator reconstructs into a screen — no raw needle matching against
    // escape soup.
    let deadline = Instant::now() + common::CEILING;
    let mut rendered_ok = false;
    while Instant::now() < deadline {
        let replay = command(
            &mut writer_b,
            &mut reader_b,
            &format!("refresh-client -t {second_pane}"),
        )
        .join("\n");
        let mut term = par_term_emu_core::terminal::Terminal::new(120, 40);
        term.process(replay.as_bytes());
        if term.grid().content_as_string().contains("PARMUXSYNC_OK") {
            rendered_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        rendered_ok,
        "the resync replay must render the switched window's screen in a real emulator"
    );
}

/// Criterion 1 (card 01a17f4438): a second daemon start on an occupied
/// state file refuses instead of racing the first's saves. The lock fires
/// before bind, so even a load-stalled first daemon — whose socket looks
/// dead to a prober — cannot gain a twin writer; the refusal names the
/// holder's pid and the first daemon keeps serving. The explicit `start`
/// shape is what stays loud: the bare autostart/app-launch shape exits 0
/// quietly (see `bare_headless_start_when_a_daemon_serves_exits_zero`).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn second_daemon_refuses_an_occupied_state_file() {
    let dir = tempfile::Builder::new()
        .prefix("par-mux-stlock-")
        .tempdir()
        .expect("tempdir");
    let socket = dir.path().join("stlock.sock");
    let state_dir = dir.path().join("state");
    let bin = env!("CARGO_BIN_EXE_par-mux");
    let stderr_path = dir.path().join("refusal.stderr");

    let serve = |args: &[&str], stderr_to: &std::path::Path| {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(args)
            .env_remove("PAR_MUX_ENV")
            .stderr(std::fs::File::create(stderr_to).expect("stderr file"))
            .stdout(std::process::Stdio::null());
        cmd.spawn().expect("the daemon spawns")
    };

    // The first daemon claims the state and serves.
    let mut first = serve(
        &[
            "--foreground",
            "--socket",
            socket.to_str().expect("utf8 socket"),
            "--state-dir",
            state_dir.to_str().expect("utf8 state"),
        ],
        &dir.path().join("first.stderr"),
    );
    wait_listening(&socket);
    let stream = connect_local_stream(&socket).expect("the first daemon serves");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let reply = command(&mut writer, &mut reader, "new-session -s keepalive").join("");
    assert!(!reply.contains("%error"), "keepalive session: {reply}");

    // The second explicit start on the same state refuses before binding
    // anything: an operator asking for a daemon by name gets the refusal.
    let mut second = serve(
        &[
            "start",
            "locked",
            "--foreground",
            "--socket",
            socket.to_str().expect("utf8 socket"),
            "--state-dir",
            state_dir.to_str().expect("utf8 state"),
        ],
        &stderr_path,
    );
    let refusal = second.wait().expect("the refused start exits").code();
    assert_eq!(refusal, Some(1), "the refusal exits non-zero: {refusal:?}");
    let refused = std::fs::read_to_string(&stderr_path).expect("refusal stderr");
    assert!(
        refused.contains("already served by another daemon"),
        "the refusal names the situation: {refused}"
    );

    // The first daemon never noticed: it still serves, and its state file
    // has had exactly one writer throughout.
    let reply = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(
        !reply.contains("%error") && reply.contains("keepalive"),
        "the first daemon keeps serving through the refusal: {reply}"
    );

    // Teardown: stop the first daemon through its control socket.
    let reply = command(&mut writer, &mut reader, "kill-server").join("");
    assert!(!reply.contains("%error"), "kill-server: {reply}");
    let _ = first.wait();
}

/// Card 01a1939a: the launchd autostart agent relaunches the bundle bare
/// (`--foreground`, no tty, KeepAlive only on nonzero exit). When a daemon
/// already serves, that start must exit 0 — a refusal relaunches the agent
/// and every cycle repeats the launcher's TCC probe (the 2026-10-31 prompt
/// storm). The quiet path proves the socket serves and leaves the first
/// daemon as the only writer.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn bare_headless_start_when_a_daemon_serves_exits_zero() {
    let dir = tempfile::Builder::new()
        .prefix("par-mux-autostart-")
        .tempdir()
        .expect("tempdir");
    let socket = dir.path().join("autostart.sock");
    let state_dir = dir.path().join("state");
    let bin = env!("CARGO_BIN_EXE_par-mux");
    let stderr_path = dir.path().join("noop.stderr");

    let serve = |stderr_to: &std::path::Path| {
        std::process::Command::new(bin)
            .args([
                "--foreground",
                "--socket",
                socket.to_str().expect("utf8 socket"),
                "--state-dir",
                state_dir.to_str().expect("utf8 state"),
            ])
            .env_remove("PAR_MUX_ENV")
            .stderr(std::fs::File::create(stderr_to).expect("stderr file"))
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("the daemon spawns")
    };

    // The first daemon claims the state and serves a session.
    let mut first = serve(&dir.path().join("first.stderr"));
    wait_listening(&socket);
    let stream = connect_local_stream(&socket).expect("the first daemon serves");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let reply = command(&mut writer, &mut reader, "new-session -s keepalive").join("");
    assert!(!reply.contains("%error"), "keepalive session: {reply}");

    // The bare autostart shape on the same state exits 0 quietly.
    let mut noop = serve(&stderr_path);
    let code = noop.wait().expect("the noop start exits").code();
    assert_eq!(code, Some(0), "the autostart noop exits zero: {code:?}");
    let noop_stderr = std::fs::read_to_string(&stderr_path).expect("noop stderr");
    assert!(
        noop_stderr.contains("already serving"),
        "the noop start says why it exited: {noop_stderr}"
    );

    // The first daemon never noticed: it still serves, one writer throughout.
    let reply = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(
        !reply.contains("%error") && reply.contains("keepalive"),
        "the first daemon keeps serving through the noop: {reply}"
    );

    // Teardown: stop the first daemon through its control socket.
    let reply = command(&mut writer, &mut reader, "kill-server").join("");
    assert!(!reply.contains("%error"), "kill-server: {reply}");
    let _ = first.wait();
}

/// Criterion 3 (card 01a17f4438): every daemon exit logs its reason, so a
/// death spiral like 2026-10-27's is a one-log-look diagnosis. A `--stop`
/// records `stop request`; an empty daemon's self-exit records
/// `exit-when-empty`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn daemon_exits_log_their_reason() {
    let dir = tempfile::Builder::new()
        .prefix("par-mux-exitlog-")
        .tempdir()
        .expect("tempdir");
    let bin = env!("CARGO_BIN_EXE_par-mux");

    let config = dir.path().join("config.toml");
    std::fs::write(&config, "").expect("empty daemon config");

    // `--stop`: the exit reason rides the daemon's stderr.
    let socket = dir.path().join("reasons.sock");
    let state_dir = dir.path().join("state");
    let stderr_path = dir.path().join("stop.stderr");
    let mut daemon = std::process::Command::new(bin)
        .args([
            "--foreground",
            "--socket",
            socket.to_str().expect("utf8 socket"),
            "--state-dir",
            state_dir.to_str().expect("utf8 state"),
        ])
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .stdout(std::process::Stdio::null())
        .env("PAR_MUX_CONFIG", &config)
        .env_remove("PAR_MUX_ENV")
        .spawn()
        .expect("the daemon spawns");
    wait_listening(&socket);
    let stop = std::process::Command::new(bin)
        .args(["--socket", socket.to_str().expect("utf8 socket"), "--stop"])
        .status()
        .expect("--stop runs");
    assert!(stop.success(), "--stop exits 0: {stop:?}");
    let deadline = Instant::now() + common::CEILING;
    while daemon.try_wait().expect("waitable").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let logged = std::fs::read_to_string(&stderr_path).expect("stderr");
    assert!(
        logged.contains("daemon exiting (stop request)"),
        "the stop reason is on the record: {logged}"
    );

    // exit-when-empty: a fresh daemon with no sessions self-exits after
    // the grace, and its reason lands the same way.
    let socket = dir.path().join("empty.sock");
    let state_dir = dir.path().join("empty-state");
    let stderr_path = dir.path().join("empty.stderr");
    let mut daemon = std::process::Command::new(bin)
        .args([
            "--foreground",
            "--socket",
            socket.to_str().expect("utf8 socket"),
            "--state-dir",
            state_dir.to_str().expect("utf8 state"),
        ])
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"))
        .stdout(std::process::Stdio::null())
        .env("PAR_MUX_CONFIG", &config)
        .env_remove("PAR_MUX_ENV")
        .spawn()
        .expect("the empty daemon spawns");
    wait_listening(&socket);
    let deadline = Instant::now() + common::CEILING;
    while daemon.try_wait().expect("waitable").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        daemon.try_wait().expect("waitable").is_some(),
        "an empty daemon self-exits after the grace"
    );
    let logged = std::fs::read_to_string(&stderr_path).expect("stderr");
    assert!(
        logged.contains("daemon exiting (exit-when-empty)"),
        "the empty-exit reason is on the record: {logged}"
    );
}

/// The named-layout verbs: a saved layout replaces a diverged live tree.
// Unix-only: pane-info's `cmd=` token reads the process-table snapshot,
// which is None on Windows; the layout store itself is platform-neutral
// (the daemon serves it beside the --state-dir the fixture passes).
#[cfg(unix)]
#[test]
fn save_load_layout_round_trip() {
    let fixture = MuxFixture::new("lay-rt");
    let (_daemon, _layouts) = common::spawn_daemon_with_private_layouts(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client
        .send("new-session -s s1 sleep 30")
        .expect("new-session s1");
    client.send("save-layout t1").expect("save-layout");
    client.send("new-session -s s2").expect("new-session s2");
    assert!(session_names(&mut client).contains("s2"));

    client.send("load-layout t1 -f").expect("load-layout");
    let sessions = session_names(&mut client);
    assert!(sessions.contains("s1"), "s1 is restored: {sessions}");
    assert!(!sessions.contains("s2"), "s2 is gone: {sessions}");
    let panes = client.send("list-panes").expect("list-panes").join("\n");
    let pane = pane_ids(&panes)
        .into_iter()
        .next()
        .expect("a restored pane");
    // pane-info reports the foreground command name base64-encoded, so a
    // restored `sleep 30` pane shows `sleep` once the respawned child runs.
    let expected = format!(
        "cmd={}",
        base64::engine::general_purpose::STANDARD.encode("sleep")
    );
    let deadline = Instant::now() + common::CEILING;
    loop {
        let info = client
            .send(&format!("pane-info -t {pane}"))
            .expect("pane-info")
            .join("\n");
        if info.contains(&expected) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the restored pane never ran its stored command: {info}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn load_layout_refuses_live_panes_without_force() {
    let fixture = MuxFixture::new("lay-live");
    let (_daemon, _layouts) = common::spawn_daemon_with_private_layouts(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s keep").expect("new-session");
    client.send("save-layout t1").expect("save-layout");
    client.send("new-session -s extra").expect("new-session");

    let reply = client
        .send_checked_timeout("load-layout t1", common::CEILING)
        .expect("reply");
    assert!(!reply.ok, "load without -f is refused: {:?}", reply.body);
    assert!(
        reply.body.join("\n").contains("-f"),
        "the refusal tells the client to pass -f: {:?}",
        reply.body
    );
    let sessions = session_names(&mut client);
    assert!(
        sessions.contains("keep") && sessions.contains("extra"),
        "the tree is unchanged: {sessions}"
    );
}

#[test]
fn load_layout_bad_file_errors_without_swap() {
    let fixture = MuxFixture::new("lay-bad");
    let (_daemon, layouts) = common::spawn_daemon_with_private_layouts(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s keep").expect("new-session");
    client.send("save-layout bad").expect("save-layout");
    std::fs::write(layouts.join("bad.json"), "{ not json").expect("corrupt the layout file");

    let reply = client
        .send_checked_timeout("load-layout bad -f", common::CEILING)
        .expect("reply");
    assert!(!reply.ok, "a corrupt layout is refused: {:?}", reply.body);
    assert!(
        reply.body.join("\n").contains("corrupt layout: bad"),
        "the refusal names the layout corrupt, not serde's text: {:?}",
        reply.body
    );
    assert!(session_names(&mut client).contains("keep"), "no swap");
    let listed = client.send("list-layouts").expect("daemon still answers");
    assert_eq!(listed.join("\n"), "bad");

    let missing = client
        .send_checked_timeout("load-layout nope -f", common::CEILING)
        .expect("reply");
    assert!(!missing.ok);
    assert!(
        missing.body.join("\n").contains("no such layout: nope"),
        "{:?}",
        missing.body
    );
}

#[test]
fn list_layouts_lists_and_kill_layout_removes() {
    let fixture = MuxFixture::new("lay-list");
    let (_daemon, _layouts) = common::spawn_daemon_with_private_layouts(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("new-session -s s1").expect("new-session");
    client.send("save-layout a").expect("save a");
    client.send("save-layout b").expect("save b");
    assert_eq!(
        client.send("list-layouts").expect("list").join("\n"),
        "a\nb"
    );
    client.send("kill-layout a").expect("kill a");
    assert_eq!(client.send("list-layouts").expect("list").join("\n"), "b");
}

/// Card 01a1792e655b752cbcccab2276134eca: a `--state-dir` daemon serves
/// its named layouts beside the state file, so test (and Windows) store
/// isolation rides the flag rather than HOME env games.
#[test]
fn save_layout_lands_beside_the_state_file() {
    let fixture = MuxFixture::new("lay-dir");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");

    client.send("save-layout d1").expect("save-layout");
    let stored = fixture
        .state_dir()
        .join("par-mux")
        .join("layouts")
        .join("d1.json");
    assert!(
        stored.exists(),
        "the layout sits beside the state file: {:?}",
        stored
    );
    let listed = client.send("list-layouts").expect("list").join("\n");
    assert_eq!(listed, "d1");
}

/// `select-layout tiled` over the control socket: the leaf order survives
/// and the broadcast layout is the tiled shape, a vertical stack whose
/// first row holds two panes side by side and whose second row holds one.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn select_layout_e2e_tiled_via_control_socket() {
    let fixture = MuxFixture::new("tiledwire");
    let path = fixture.socket();
    let server = MuxServer::bind(path).expect("bind");
    let _handle = std::thread::spawn(move || server.run());

    let mut client = par_mux::mux::MuxClient::connect(path).expect("connect");
    client
        .send("new-session -s tiledwire")
        .expect("new-session");
    client.send("split-window -h -t %0").expect("split");
    client.send("split-window -h -t %1").expect("split");
    let before = client.send("list-panes -t @0").expect("list").join("\n");
    assert_eq!(before.lines().count(), 3, "three panes: {before}");

    let reply = client
        .send("select-layout tiled -t @0")
        .expect("select-layout")
        .join("\n");
    assert!(!reply.contains("error"), "select-layout failed: {reply}");

    let after = client.send("list-panes -t @0").expect("list").join("\n");
    assert_eq!(after, before, "tiling never reorders the leaves");

    // Tiled for three panes is a top-level stack `[row{p,p},p]`, while the
    // earlier split frames are top-level `{...}`.
    let deadline = Instant::now() + common::CEILING;
    let mut tiled = None;
    while Instant::now() < deadline && tiled.is_none() {
        if let Ok(par_term_emu_core::tmux_control::TmuxNotification::LayoutChange {
            window_layout,
            ..
        }) = client
            .notifications()
            .recv_timeout(Duration::from_millis(250))
        {
            let body = window_layout.split_once(',').map_or("", |(_, rest)| rest);
            if body
                .find(['[', '{'])
                .is_some_and(|i| body.as_bytes()[i] == b'[')
            {
                tiled = Some(window_layout);
            }
        }
    }
    let layout = tiled.expect("a tiled %layout-change arrived within 15s");
    // Tiled at three panes: two share the top row (y=0, half width each)
    // and one sits below. main-horizontal at three panes keeps ONE pane
    // at y=0 (the full-width main pane above the pair), so the pane count
    // at y=0 discriminates. Pane entries in the layout string are spelled
    // `WxH,X,Y[,id]`.
    let bytes = layout.as_bytes();
    let mut panes: Vec<(u32, u32, u32)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // Token boundary: never start inside a number or right after the
        // WxH separator.
        let token_start = i == 0 || !(bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'x');
        let mut at = i;
        let mut fields: [Option<u32>; 4] = [None; 4];
        let mut ok = token_start;
        // `WxH,X,Y`: three separators, four numbers. Window and group
        // extents spell the same `WxH,X,Y` but close with '[' or '{';
        // a real pane is followed by ',', '}', ']', or its id.
        for (idx, sep) in b"x,,".iter().enumerate() {
            let start = at;
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            if at == start || at >= bytes.len() || bytes[at] != *sep {
                ok = false;
                break;
            }
            fields[idx] = std::str::from_utf8(&bytes[start..at])
                .ok()
                .and_then(|s| s.parse().ok());
            at += 1;
        }
        if ok {
            // The third leg consumed the comma after X, so the digits
            // here are Y; any further `,id` tail stays unread.
            let start = at;
            while at < bytes.len() && bytes[at].is_ascii_digit() {
                at += 1;
            }
            if at > start {
                fields[3] = std::str::from_utf8(&bytes[start..at])
                    .ok()
                    .and_then(|s| s.parse().ok());
            }
            if matches!(bytes.get(at), Some(b'[' | b'{')) {
                ok = false;
            }
        }
        if ok {
            if let [Some(w), Some(_h), Some(x), Some(y)] = fields {
                panes.push((x, y, w));
            }
        }
        i += 1;
    }
    assert_eq!(
        panes.len(),
        3,
        "every pane appears as WxH,X,Y in the layout: {layout}"
    );
    assert_eq!(
        panes.iter().filter(|&&(_, y, _)| y == 0).count(),
        2,
        "two panes share the top row: {layout}"
    );
    assert_eq!(
        panes.iter().filter(|&&(_, y, _)| y > 0).count(),
        1,
        "the third pane sits below: {layout}"
    );
    client.send("kill-server").expect("kill-server");
}

/// The headless-fleet-bootstrap shape (the detached-start card): `par-mux
/// start` DETACHED, over what plays the invoking ssh session, with
/// --keep-alive. The `sh -c exec` spawner becomes the par-mux parent,
/// which forks the detached daemon and exits after its "daemon running"
/// report — the spawner is gone exactly like a closed ssh session, and
/// the fresh state dir holds no sessions, so no client holds the daemon
/// either. Under --keep-alive (exit-when-empty off) the daemon must still
/// answer past the 5 s exit-when-empty grace — the window a start without
/// the flag self-exits inside.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_detached_keep_alive_start_survives_its_spawner_and_the_empty_grace() {
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("keep-alive");
    let sock = fixture.socket().to_path_buf();
    let bin = env!("CARGO_BIN_EXE_par-mux");
    // A crashed earlier run of this test must not hold the state lock
    // under this socket: a best-effort stop clears the path first.
    let _ = Command::new(bin)
        .arg("--stop")
        .arg("--socket")
        .arg(&sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let script = format!(
        "exec '{bin}' start --socket '{sock}' --state-dir '{state}' --no-attach --keep-alive",
        sock = sock.display(),
        bin = bin,
        state = fixture.state_dir().display(),
    );
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .env("PAR_MUX_CONFIG", fixture.config_path())
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_DIE_WITH_PARENT")
        .env_remove("PAR_MUX_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn the detached start");
    assert!(status.success(), "the detached start exits 0: {status}");
    wait_listening(&sock);

    // An exit-when-empty daemon self-exits ~5 s after going empty; the
    // keep-alive daemon must still accept across that whole window.
    // timing: observation window.
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        assert!(
            connect_local_stream(&sock).is_ok(),
            "the keep-alive daemon died inside the exit-when-empty grace window"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = Command::new(bin)
        .arg("--socket")
        .arg(&sock)
        .arg("--cmd")
        .arg("version")
        .stdin(Stdio::null())
        .output()
        .expect("run the version probe");
    assert!(out.status.success(), "--cmd version must exit 0: {out:?}");
    assert!(
        !out.stdout.is_empty(),
        "the empty keep-alive daemon answered version: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Cleanup, the same shape as the recipe's later-session stop.
    let stopped = Command::new(bin)
        .arg("--stop")
        .arg("--socket")
        .arg(&sock)
        .stdin(Stdio::null())
        .output()
        .expect("run the stop");
    assert!(stopped.status.success(), "--stop must exit 0: {stopped:?}");
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(&sock).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the daemon kept accepting after --stop"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The default pinned: the SAME detached start without --keep-alive
/// self-exits inside the exit-when-empty grace (a fresh state dir has no
/// sessions and no client), and the daemon log records why. Default
/// behavior must not change — this is the observed headless-start death,
/// reproduced and asserted.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_detached_start_without_keep_alive_exits_on_the_empty_grace() {
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("exit-empty");
    let sock = fixture.socket().to_path_buf();
    let bin = env!("CARGO_BIN_EXE_par-mux");
    let _ = Command::new(bin)
        .arg("--stop")
        .arg("--socket")
        .arg(&sock)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let script = format!(
        "exec '{bin}' start --socket '{sock}' --state-dir '{state}' --no-attach",
        sock = sock.display(),
        bin = bin,
        state = fixture.state_dir().display(),
    );
    let status = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .env("PAR_MUX_CONFIG", fixture.config_path())
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_DIE_WITH_PARENT")
        .env_remove("PAR_MUX_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn the detached start");
    assert!(status.success(), "the detached start exits 0: {status}");
    wait_listening(&sock);

    // The grace is 5 s from the cadence's first empty observation; a
    // generous bound keeps a loaded host honest without weakening the
    // assertion: the daemon DOES go away on its own.
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(&sock).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the unpinned daemon never exited; exit-when-empty must stay on by default"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The log beside the state file carries the verdict line.
    let mut log = par_mux::mux::persist::state_file_in(&fixture.state_dir(), fixture.socket());
    log.as_mut_os_string().push(".log");
    let verdict_deadline = Instant::now() + common::CEILING;
    let contents = loop {
        match std::fs::read_to_string(&log) {
            Ok(text) if text.contains("exit-when-empty") => break text,
            _ if Instant::now() < verdict_deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(text) => panic!("the daemon log never recorded the exit: {text}"),
            Err(err) => panic!("the daemon log {} is missing: {err}", log.display()),
        }
    };
    assert!(
        contents.contains("tree empty; daemon exiting (exit-when-empty)"),
        "the log must name the exit-when-empty verdict: {contents}"
    );
}

/// At start the daemon fixes glibc's mmap and trim threshold and caps its
/// arena count, so the request buffers and freed memory of disconnected
/// clients go back to the system. An operator who sets the variable for a
/// setting keeps that one.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_daemon_tunes_its_glibc_allocator_unless_the_operator_did() {
    use std::process::Stdio;

    fn start_and_read(fixture: &MuxFixture, extra_env: &[(&str, &str)]) -> String {
        let stderr = tempfile::NamedTempFile::new().expect("daemon stderr file");
        let stderr_path = stderr.path().to_path_buf();
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"));
        command
            .arg("--socket")
            .arg(fixture.socket())
            .arg("--state-dir")
            .arg(fixture.state_dir())
            .args(["--foreground", "--keep-alive"])
            .env("PAR_MUX_DIE_WITH_PARENT", "1")
            .env("PAR_MUX_CONFIG", fixture.dir().join("none.toml"))
            .env_remove("PAR_MUX_ENV");
        for name in [
            "MALLOC_MMAP_THRESHOLD_",
            "MALLOC_MMAP_THRESHOLD",
            "MALLOC_TRIM_THRESHOLD_",
            "MALLOC_TRIM_THRESHOLD",
            "MALLOC_ARENA_MAX_",
            "MALLOC_ARENA_MAX",
        ] {
            command.env_remove(name);
        }
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(
                stderr.reopen().expect("reopen the stderr file"),
            ));
        let mut daemon = command.spawn().expect("daemon binary spawns");
        // The allocator lines come before the listener's, so the listening
        // line means the log is complete.
        let needle = "par-mux listening on";
        let deadline = Instant::now() + common::CEILING;
        let log = loop {
            match std::fs::read_to_string(&stderr_path) {
                Ok(text) if text.contains(needle) => break text,
                _ if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(text) => {
                    let _ = daemon.kill();
                    let _ = daemon.wait();
                    panic!("the daemon log lacks {needle:?}: {text}");
                }
                Err(err) => {
                    let _ = daemon.kill();
                    let _ = daemon.wait();
                    panic!("cannot read the daemon log: {err}");
                }
            }
        };
        let _ = daemon.kill();
        let _ = daemon.wait();
        log
    }

    const THRESHOLDS_FIXED: &str = "glibc allocator thresholds fixed at 256 KiB";
    const THRESHOLDS_LEFT: &str = "allocator thresholds left to the operator";
    const ARENAS_CAPPED: &str = "glibc allocator arenas capped at 2";
    const ARENAS_LEFT: &str = "arena cap left to the operator";

    let own = MuxFixture::new("allocown");
    let log = start_and_read(&own, &[]);
    assert!(
        log.contains(THRESHOLDS_FIXED) && log.contains(ARENAS_CAPPED),
        "{log}"
    );
    assert!(!log.contains("left to the operator"), "{log}");

    // The spelling without the trailing underscore, which glibc also
    // reads, keeps the cap with the operator too.
    let arenas = MuxFixture::new("allocar");
    let log = start_and_read(&arenas, &[("MALLOC_ARENA_MAX", "8")]);
    assert!(
        log.contains(ARENAS_LEFT) && log.contains(THRESHOLDS_FIXED),
        "{log}"
    );
    assert!(!log.contains(ARENAS_CAPPED), "{log}");

    let trim = MuxFixture::new("alloctrim");
    let log = start_and_read(&trim, &[("MALLOC_TRIM_THRESHOLD_", "131072")]);
    assert!(
        log.contains(THRESHOLDS_LEFT) && log.contains(ARENAS_CAPPED),
        "{log}"
    );
    assert!(!log.contains(THRESHOLDS_FIXED), "{log}");
}

/// glibc keeps freed pages inside its arenas, so memory only comes back
/// when the daemon hands those pages to the system itself. It does that
/// once most of the panes that were open have closed, and says so.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn the_daemon_trims_its_allocator_once_most_panes_have_closed() {
    use std::process::Stdio;

    fn wait_for_log(stderr_path: &std::path::Path, needle: &str) -> String {
        let deadline = Instant::now() + common::CEILING;
        loop {
            match std::fs::read_to_string(stderr_path) {
                Ok(text) if text.contains(needle) => break text,
                _ if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(text) => panic!("the daemon log lacks {needle:?}: {text}"),
                Err(err) => panic!("cannot read the daemon log: {err}"),
            }
        }
    }

    let fixture = MuxFixture::new("alloctrim");
    let stderr = tempfile::NamedTempFile::new().expect("daemon stderr file");
    let stderr_path = stderr.path().to_path_buf();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .args(["--foreground", "--keep-alive"])
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .env("PAR_MUX_CONFIG", fixture.dir().join("none.toml"))
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            stderr.reopen().expect("reopen the stderr file"),
        ));
    let mut daemon = command.spawn().expect("daemon binary spawns");

    let log = wait_for_log(&stderr_path, "par-mux listening on");
    let client = |line: &str| {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(fixture.socket())
            .arg("--cmd")
            .arg(line)
            .output()
            .expect("the client runs");
        assert!(output.status.success(), "{line} failed: {output:?}");
        String::from_utf8(output.stdout).expect("utf-8 reply")
    };
    // Closing a workspace removes it, so the next batch gets a new id.
    let kill_every_workspace = || {
        for id in client("list-workspaces")
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(|first| first.trim_end_matches(':').to_string())
        {
            client(&format!("kill-workspace -t {id}"));
        }
    };
    // Fewer than eight panes never trigger a trim.
    for i in 1..=4 {
        client(&format!("new-session -s few{i} -- sleep 600"));
    }
    kill_every_workspace();
    std::thread::sleep(Duration::from_millis(600));
    let text = std::fs::read_to_string(&stderr_path).expect("reread the daemon log");
    assert!(!text.contains("trimmed the allocator"), "{text}");

    for i in 1..=9 {
        client(&format!("new-session -s many{i} -- sleep 600"));
    }
    // Each spawn wakes the worker, whose pass notes how many panes are
    // open. The hold keeps the nine open past the last of those passes
    // before the kills have the reaper judge the count; the reaper itself
    // runs on exits and otherwise only every five seconds, so it must not
    // be the only pass that reads it.
    std::thread::sleep(Duration::from_millis(1000));
    kill_every_workspace();
    let text = wait_for_log(&stderr_path, "trimmed the allocator");
    assert!(text.contains("9 panes were open, 0 remain"), "{text}");
    assert!(log.contains("par-mux listening on"));
    let _ = daemon.kill();
    let _ = daemon.wait();
}

/// A state save past `RLIMIT_FSIZE` fails like any other write error: the
/// daemon keeps serving instead of dying of SIGXFSZ with every pane.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_save_past_the_file_size_limit_does_not_kill_the_daemon() {
    use par_mux::mux::MuxClient;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let fixture = MuxFixture::new("fsize");
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only getrlimit/setrlimit run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 64 * 1024,
                rlim_max: 64 * 1024,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = common::DaemonGuard::wrap(command.spawn().expect("daemon spawns"));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("daemon accepts");
    client
        .send_ok("new-session -s keep")
        .expect("session created");
    client
        .send_ok(&format!("set-buffer {}", "x".repeat(90_000)))
        .expect("the buffer is stored");

    // timing: observation window.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert!(
            child.try_wait().expect("daemon is waitable").is_none(),
            "the daemon died on a save past the file-size limit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    client.send_ok("list-sessions").expect("still serving");
    drop(client);
    common::sigterm_clean(&mut child);
}

/// Restore spawns every saved pane, so the descriptor limit is raised before
/// it: a daemon started under a small soft limit (launchd, the Dock) with a
/// roomy hard one restores the whole tree alive.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restore_under_a_low_soft_fd_limit_leaves_no_pane_dead() {
    use par_mux::mux::MuxClient;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    const PANES: usize = 30;
    let fixture = MuxFixture::new("fdrest");
    let mut first = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    {
        let mut client = MuxClient::connect(fixture.socket()).expect("daemon accepts");
        let reply = client
            .send_checked("new-session -s fdrest")
            .expect("new-session replies");
        assert!(reply.ok, "{:?}", reply.body);
        for _ in 1..PANES {
            let reply = client
                .send_checked("new-window -t fdrest")
                .expect("new-window replies");
            assert!(reply.ok, "{:?}", reply.body);
        }
    }
    common::sigterm_clean(&mut first);

    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .env("PAR_MUX_CONFIG", fixture.config_path())
        .env_remove("PAR_MUX_ENV")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Only the soft limit, which the daemon may raise back.
    // SAFETY: only getrlimit/setrlimit run between fork and exec.
    unsafe {
        command.pre_exec(|| {
            let mut limit: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_cur = 64;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _second = common::DaemonGuard::wrap(command.spawn().expect("low-limit daemon spawns"));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("daemon accepts");
    let reply = client
        .send_checked("list-panes -a")
        .expect("list-panes replies");
    assert!(reply.ok, "{:?}", reply.body);
    let listed = reply.body.join("\n");
    let panes = pane_ids(&listed);
    assert_eq!(panes.len(), PANES, "{listed}");
    let dead: Vec<String> = panes
        .iter()
        .filter_map(|pane| {
            let info = client
                .send_checked(&format!("pane-info -t {pane}"))
                .expect("pane-info replies")
                .body
                .join(" ");
            info.contains(" exited=").then_some(info)
        })
        .collect();
    assert!(
        dead.is_empty(),
        "{} restored panes are dead, first: {}",
        dead.len(),
        dead[0]
    );
}
