//! The restart arc (Phase 3, Task 3.6): what one daemon saved, the next
//! daemon on the same socket serves back — layout, pane ids, screen content
//! and scrollback survive, and the processes behind the panes are new.
//!
//! Unix-only: the stop is a SIGTERM, and the process-identity probe asks the
//! shells themselves (`$$`), which is only meaningful on Unix.

#![cfg(all(feature = "mux", unix))]

// ARC-106: cargo sets CARGO_BIN_EXE_par-mux even when the bin's
// required-features are unmet, so a plain-`mux` build would silently exec a
// stale target/debug/par-mux. Fail loudly instead.
#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{
    command, pane_ids, sigterm_clean, spawn_daemon, wait_for, wait_for_pid, wait_listening,
    MuxFixture,
};
use interprocess::TryClone as _;
use par_mux::mux::connect_local_stream;
use std::io::BufReader;

/// Pane titles survive a restart: the save carries the user title, and the
/// next daemon on the same socket reports it through the `pane-title`
/// query without waiting for a change to push.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_restores_pane_titles() {
    let fixture = MuxFixture::new("title");
    let path = fixture.socket();

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s titled");
        let pane = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
            .first()
            .expect("new-session created a pane")
            .clone();
        command(
            &mut writer,
            &mut reader,
            &format!("select-pane -t {pane} -T 'survives restarts'"),
        );
        let before = command(&mut writer, &mut reader, &format!("pane-title -t {pane}")).join("");
        assert!(
            before.lines().any(|l| l.trim() == "survives restarts"),
            "title set before the restart: {before}"
        );
    }
    sigterm_clean(&mut first);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let listed = command(&mut writer, &mut reader, "list-panes").join("");
        let pane = pane_ids(&listed)
            .first()
            .expect("the pane survived the restart")
            .clone();
        let after = command(&mut writer, &mut reader, &format!("pane-title -t {pane}")).join("");
        assert!(
            after.lines().any(|l| l.trim() == "survives restarts"),
            "the user title survives the restart: {after}"
        );
    }
    sigterm_clean(&mut second);
}

/// Card 01a2583bde9f: a pane's own border color (`select-pane -b`) is
/// every client's to read and survives a restart. The set is broadcast, a
/// client connecting later reads it back (`list-panes -F` and the
/// `client-snapshot` row the render client seeds from), and the next
/// daemon on the same socket restores it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_border_color_is_broadcast_read_back_and_restored() {
    let fixture = MuxFixture::new("panecolor");
    let path = fixture.socket();

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s colored");
        let pane = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
            .first()
            .expect("new-session created a pane")
            .clone();
        // A second connection is the "attached client" that must hear the
        // change: it joins the broadcast set with its first command, then
        // the set lands. It polls a benign command and scans everything it
        // reads for the broadcast, so a missing one fails at the deadline
        // instead of hanging.
        let observer = connect_local_stream(path).expect("observer connects");
        let mut seen_writer = observer.try_clone().expect("clone");
        let mut observed = BufReader::new(observer);
        command(&mut seen_writer, &mut observed, "list-panes");
        command(
            &mut writer,
            &mut reader,
            &format!("select-pane -t {pane} -b '#FF8800'"),
        );
        let set_line = format!("%pane-border-color {pane} #ff8800");
        let mut seen = String::new();
        let deadline = std::time::Instant::now() + common::CEILING;
        loop {
            seen.push_str(&command(&mut seen_writer, &mut observed, "list-panes").join(""));
            if seen.lines().any(|l| l == set_line) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the observer never saw {set_line:?}; read so far: {seen}"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        // A client arriving after the set reads it back two ways.
        let colors = command(
            &mut writer,
            &mut reader,
            &format!("list-panes -t {pane} -F '#{{pane_id}}=#{{pane_border_color}}'"),
        )
        .join("");
        assert!(
            colors.contains(&format!("{pane}=#ff8800")),
            "list-panes -F reports the color: {colors}"
        );
        let snapshot = command(&mut writer, &mut reader, "client-snapshot -t @0").join("");
        assert!(
            snapshot.contains(&format!("panecolor {pane} #ff8800")),
            "the client snapshot carries the pane's color: {snapshot}"
        );
    }
    sigterm_clean(&mut first);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let listed = command(&mut writer, &mut reader, "list-panes").join("");
        let pane = pane_ids(&listed)
            .first()
            .expect("the pane survived the restart")
            .clone();
        let after = command(
            &mut writer,
            &mut reader,
            &format!("list-panes -t {pane} -F '#{{pane_border_color}}'"),
        )
        .join("");
        assert!(
            after.lines().any(|l| l.trim() == "#ff8800"),
            "the pane's own border color survives the restart: {after}"
        );
    }
    sigterm_clean(&mut second);
}

/// Task 3.6: one daemon builds a session with a split, screen content and
/// scrollback; a SIGTERM stops it; a second daemon on the SAME socket must
/// serve the saved tree back — same session, same pane ids, same screen and
/// history — while the processes behind the panes are new (D3.5's scope
/// honesty, asserted by asking the shells for their pids).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_serves_the_saved_tree_with_new_processes() {
    let fixture = MuxFixture::new("arc");
    let path = fixture.socket();

    // First daemon: a split layout with real content in both panes.
    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    let stream = connect_local_stream(path).expect("first daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s restart");
    let first_pane = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
        .first()
        .expect("new-session created a pane")
        .clone();
    let second_pane = pane_ids(
        &command(
            &mut writer,
            &mut reader,
            &format!("split-window -t {first_pane} -h"),
        )
        .join(""),
    )
    .first()
    .expect("split-window replies with the new pane id")
    .clone();

    // 30 output lines on a 24-row pane: the early lines land in history, the
    // pid line stays on screen. `$$` is the shell's own pid — POSIX-portable,
    // and printf pads the counter so `ZQX-HIST-03` cannot substring-match
    // `ZQX-HIST-30`.
    command(
        &mut writer,
        &mut reader,
        &format!(
            "send-keys -t {first_pane} 'for i in $(seq 1 30); do printf \"ZQX-HIST-%02d\\n\" $i; done' Enter"
        ),
    );
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {first_pane} 'echo ZQX-FIRST-PID $$' Enter"),
    );
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {second_pane} 'echo ZQX-RIGHT-PANE' Enter"),
    );

    let old_pid = wait_for_pid(&mut writer, &mut reader, &first_pane, "ZQX-FIRST-PID");
    // Ground the scrollback BEFORE the stop: ZQX-HIST-03 must already be off
    // the screen and inside the capture range, or the post-restart
    // assertion would prove nothing about the restart. The visible-screen
    // check reads the reply BODY — interleaved %output pushes replay the
    // pane's whole byte stream and would trivially contain the marker. It
    // uses capture-pane's default range (the visible screen): the
    // refresh-client reseed also replays the scrollback.
    wait_for(
        &mut writer,
        &mut reader,
        &format!("capture-pane -t {first_pane} -p -S -30"),
        "ZQX-HIST-03",
    );
    let visible = command(
        &mut writer,
        &mut reader,
        &format!("capture-pane -t {first_pane} -p"),
    )
    .join("")
    .lines()
    .filter(|l| !l.starts_with("%output"))
    .collect::<Vec<_>>()
    .join("\n");
    assert!(
        !visible.contains("ZQX-HIST-03"),
        "the history marker starts off-screen: {visible}"
    );
    wait_for(
        &mut writer,
        &mut reader,
        &format!("refresh-client -t {second_pane}"),
        "ZQX-RIGHT-PANE",
    );
    drop((writer, reader));

    // Clean stop: the SIGTERM save is the only one that captured the
    // send-keys content (content commands do not save per-dispatch, D3.3).
    sigterm_clean(&mut first);

    // Second daemon on the same socket.
    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let stream = connect_local_stream(path).expect("second daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);

    // Layout and ids survived.
    let sessions = command(&mut writer, &mut reader, "list-sessions").join("");
    assert!(
        sessions.contains("restart"),
        "the session survived: {sessions}"
    );
    let panes = command(&mut writer, &mut reader, "list-panes").join("");
    assert!(
        panes.contains(&first_pane),
        "pane {first_pane} kept its id: {panes}"
    );
    assert!(panes.contains(&second_pane), "the split survived: {panes}");

    // Screen content and scrollback survived.
    let screen = command(
        &mut writer,
        &mut reader,
        &format!("refresh-client -t {first_pane}"),
    )
    .join("");
    assert!(
        screen.contains("ZQX-FIRST-PID"),
        "the saved screen came back: {screen}"
    );
    let history = command(
        &mut writer,
        &mut reader,
        &format!("capture-pane -t {first_pane} -p -S -30"),
    )
    .join("");
    assert!(
        history.contains("ZQX-HIST-03"),
        "the saved scrollback came back: {history}"
    );
    let right = command(
        &mut writer,
        &mut reader,
        &format!("refresh-client -t {second_pane}"),
    )
    .join("");
    assert!(
        right.contains("ZQX-RIGHT-PANE"),
        "the second pane's content came back: {right}"
    );

    // Processes are new: the restored pane runs a fresh shell, whose pid
    // must differ from the one the pre-restart shell printed.
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {first_pane} 'echo ZQX-SECOND-PID $$' Enter"),
    );
    let screen = wait_for_pid(&mut writer, &mut reader, &first_pane, "ZQX-SECOND-PID");
    assert_ne!(
        old_pid, screen,
        "the pane's process is new, not the pre-restart shell"
    );

    // Ids also survive the allocator: the NEXT pane is %2, above the
    // restored %0/%1 — restored identities and new ones cannot collide
    // (D3.5).
    let resplit = command(
        &mut writer,
        &mut reader,
        &format!("split-window -t {first_pane} -v"),
    )
    .join("");
    let next = pane_ids(&resplit)
        .first()
        .expect("split replies with the new id")
        .clone();
    assert_eq!(
        next, "%2",
        "the allocator resumed above the restored ids: {resplit}"
    );

    drop((writer, reader));
    sigterm_clean(&mut second);
}

/// The shutdown race: a burst of pane exits (children exiting with code 1,
/// the shape a SIGHUP'd shell presents — not a signal the daemon could
/// attribute), persisted by the reaper, with the daemon's SIGTERM landing
/// after. The next daemon must serve the PRE-EXIT layout, restored from the
/// last-good snapshot that reap saves never touch — not the raced
/// emptiness the old final save would have locked in.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_shutdown_race_restores_the_pre_exit_layout() {
    let fixture = MuxFixture::new("race");
    let path = fixture.socket();

    // Two panes — the structural saves put the 2-pane layout in the
    // last-good snapshot.
    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    let stream = connect_local_stream(path).expect("first daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s raced");
    let left = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
        .first()
        .expect("new-session created a pane")
        .clone();
    let right = pane_ids(
        &command(
            &mut writer,
            &mut reader,
            &format!("split-window -t {left} -h"),
        )
        .join(""),
    )
    .first()
    .expect("split-window replies with the new pane id")
    .clone();

    // Both shells exit with code 1 — a non-signal exit.
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {left} 'exit 1' Enter"),
    );
    command(
        &mut writer,
        &mut reader,
        &format!("send-keys -t {right} 'exit 1' Enter"),
    );

    // The race's losing branch: SIGTERM racing the reaper's death persist.
    // Dead panes are HELD now (remain-on-exit) — the tree never empties
    // on its own, so every interleaving of this race restores both panes.
    // Wait out the reaper by observation, not a fixed sleep: pane-info
    // flags a held-dead pane ` exited=`, and flagging happens in the very
    // reap pass that enqueues the death persist — so once BOTH panes show
    // it, a save issued afterwards is a post-death save, and the exercised
    // interleaving is the one where the deaths ARE persisted first.
    {
        let deadline = std::time::Instant::now() + common::CEILING;
        loop {
            let left_info =
                command(&mut writer, &mut reader, &format!("pane-info -t {left}")).join("");
            let right_info =
                command(&mut writer, &mut reader, &format!("pane-info -t {right}")).join("");
            if left_info.contains(" exited=") && right_info.contains(" exited=") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the reaper never flagged both panes dead: {left_info}{right_info}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    {
        let state = fixture.state_path();
        let deadline = std::time::Instant::now() + common::CEILING;
        // A structural command enqueues a save whose capture happens NOW —
        // strictly after both panes were flagged dead — so its write is a
        // post-death save by construction, whatever the reaper's own save
        // (same pass as the flag) already wrote before the flag was seen.
        command(&mut writer, &mut reader, "set-buffer reaped");
        loop {
            // The buffer in the file is the signal, not the file's mtime:
            // Linux stamps a write with a coarse clock, so a save that lands
            // in the same tick as an earlier `SystemTime::now()` never reads
            // as newer and this wait runs out its ceiling.
            let written =
                std::fs::read_to_string(&state).is_ok_and(|saved| saved.contains("reaped"));
            if written {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the death persist never landed in {}",
                state.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    drop((writer, reader));

    // The raced stop: SIGTERM after the burst. Its final save is empty and
    // must leave the last-good snapshot alone.
    sigterm_clean(&mut first);

    // The next daemon restores the pre-exit layout, both pane ids intact.
    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let panes = command(&mut writer, &mut reader, "list-panes").join("");
        assert!(
            panes.contains(&left) && panes.contains(&right),
            "the pre-exit layout survived the raced shutdown: {panes}"
        );
    }
    sigterm_clean(&mut second);
}

// ---------------------------------------------------------------------------
// ARC-114: a pane held dead at save time comes back held dead.
// ---------------------------------------------------------------------------

use par_mux::mux::MuxClient;
use par_term_emu_core::tmux_control::TmuxNotification;
use std::time::{Duration, Instant};

/// Run a first daemon whose only pane prints a marker and exits with code 3,
/// wait until the reaper has flagged it held (`pane-info ... exited=3`) and
/// the marker is on the frozen screen, then SIGTERM it with a client still
/// connected so the final save carries the dead pane. Returns after the
/// daemon has exited; the fixture's state dir holds the save.
fn stop_a_daemon_holding_a_dead_pane(fixture: &MuxFixture) {
    let path = fixture.socket();
    let mut first = spawn_daemon(fixture);
    wait_listening(path);
    let stream = connect_local_stream(path).expect("first daemon accepts");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    command(&mut writer, &mut reader, "new-session -s held");
    // The sentinel makes a re-run distinguishable: a daemon that respawned
    // this pane on restore would run the command a second time and exit 9.
    let ran = fixture.state_dir().with_file_name("ran-once");
    command(
        &mut writer,
        &mut reader,
        &format!(
            "respawn-pane -t %0 -k [ -e {0} ] && exit 9; : > {0}; printf FROZEN-MARK; exit 3",
            ran.display()
        ),
    );
    common::wait_until(
        &mut writer,
        &mut reader,
        "pane-info -t %0",
        |info| info.contains(" exited=3"),
        "the reaper flagging %0 dead with code 3",
    );
    wait_for(
        &mut writer,
        &mut reader,
        "capture-pane -t %0 -p",
        "FROZEN-MARK",
    );
    // The client stays connected: with nobody connected, a daemon whose
    // every pane is dead collects itself before the SIGTERM can land.
    sigterm_clean(&mut first);
    drop((writer, reader));
}

/// The next notification matching `pred` within `wait`, if any.
fn next_matching(
    client: &MuxClient,
    wait: Duration,
    mut pred: impl FnMut(&TmuxNotification) -> bool,
) -> Option<TmuxNotification> {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Ok(note) = client
            .notifications()
            .recv_timeout(Duration::from_millis(100))
        {
            if pred(&note) {
                return Some(note);
            }
        }
    }
    None
}

fn is_pane_exited_0_code_3(note: &TmuxNotification) -> bool {
    matches!(
        note,
        TmuxNotification::PaneExited { pane_id, exit_code: Some(3) } if pane_id == "%0"
    )
}

/// The restored dead pane is dead on the query side (`pane-info exited=3`),
/// keeps its frozen screen, and has no process behind it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_restores_a_dead_pane_held_with_its_exit_code_and_screen() {
    let fixture = MuxFixture::new("deadinfo");
    let path = fixture.socket();
    stop_a_daemon_holding_a_dead_pane(&fixture);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut client = MuxClient::connect(path).expect("second daemon accepts");
    let info = client.send("pane-info -t %0").expect("info").join("");
    assert!(
        info.split_whitespace().any(|token| token == "exited=3"),
        "the restored pane reports its persisted exit code: {info:?}"
    );
    assert!(
        !info.contains("cmd="),
        "a restored dead pane has no foreground process: {info:?}"
    );
    let screen = client
        .send("capture-pane -t %0 -p")
        .expect("capture")
        .join("");
    assert!(
        screen.contains("FROZEN-MARK"),
        "the frozen screen came back: {screen:?}"
    );
    sigterm_clean(&mut second);
}

/// Registration replay delivers the restored dead pane's `%pane-exited`
/// with its code, and the reaper never announces it again: it skips an
/// already-dead pane, so a born-dead pane is not polled or re-broadcast.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restored_dead_pane_replays_its_exit_once_and_is_never_re_announced() {
    let fixture = MuxFixture::new("deadreplay");
    let path = fixture.socket();
    stop_a_daemon_holding_a_dead_pane(&fixture);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let client = {
        let mut client = MuxClient::connect(path).expect("second daemon accepts");
        // The first command registers the client; the replay rides ahead
        // of its reply.
        client.send("list-panes").expect("register");
        client
    };
    assert!(
        next_matching(&client, common::CEILING, is_pane_exited_0_code_3).is_some(),
        "registration replays %pane-exited %0 3 for the restored dead pane"
    );
    // Many reap passes (250 ms each) pass; a reaper that re-observed the
    // born-dead pane would broadcast its death again.
    assert!(
        next_matching(&client, Duration::from_millis(1500), |note| {
            matches!(note, TmuxNotification::PaneExited { .. })
        })
        .is_none(),
        "the reaper must not re-announce an already-dead restored pane"
    );
    sigterm_clean(&mut second);
}

/// `respawn-pane` on a restored dead pane works without `-k` (there is no
/// process to refuse over) and clears the dead state.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn respawn_pane_restarts_a_restored_dead_pane_without_k() {
    let fixture = MuxFixture::new("deadrespawn");
    let path = fixture.socket();
    stop_a_daemon_holding_a_dead_pane(&fixture);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut client = MuxClient::connect(path).expect("second daemon accepts");
    let reply = client
        .send_checked("respawn-pane -t %0 sleep 30")
        .expect("respawn");
    assert!(reply.ok, "respawn without -k succeeds: {:?}", reply.body);
    let info = client.send("pane-info -t %0").expect("info").join("");
    assert!(
        !info.contains("exited="),
        "the respawn cleared the held-dead state: {info:?}"
    );
    sigterm_clean(&mut second);
}

/// SEC-128 across a restart: a dead pane whose last OSC 7 report named a
/// REMOTE host (an SSH session) must not respawn in that remote path just
/// because the same path exists locally. The persisted host rides with the
/// cwd, so `respawn-pane` (no `-c`) falls through to the daemon default.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn respawn_of_a_restored_dead_pane_ignores_its_remote_osc7_cwd() {
    let fixture = MuxFixture::new("remoteosc7");
    let path = fixture.socket();
    // A directory that exists locally and that the remote report names.
    let remote_dir = fixture.state_dir().with_file_name("remote-cwd");
    std::fs::create_dir_all(&remote_dir).expect("create the remote-named dir");
    let recorded = fixture.state_dir().with_file_name("respawn-pwd");

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s remote");
        command(
            &mut writer,
            &mut reader,
            &format!(
                "respawn-pane -t %0 -k printf 'REMOTE-MARK\\033]7;file://remote-host%s\\033\\\\' {}; exit 3",
                remote_dir.display()
            ),
        );
        common::wait_until(
            &mut writer,
            &mut reader,
            "pane-info -t %0",
            |info| info.contains(" exited=3"),
            "the reaper flagging %0 dead with code 3",
        );
        wait_for(
            &mut writer,
            &mut reader,
            "capture-pane -t %0 -p",
            "REMOTE-MARK",
        );
        // The client stays connected so the final save carries the dead pane.
        sigterm_clean(&mut first);
    }

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut client = MuxClient::connect(path).expect("second daemon accepts");
    let reply = client
        .send_checked(&format!(
            "respawn-pane -t %0 pwd > {}; sleep 30",
            recorded.display()
        ))
        .expect("respawn");
    assert!(reply.ok, "respawn succeeds: {:?}", reply.body);
    let deadline = Instant::now() + common::CEILING;
    let landed = loop {
        let text = std::fs::read_to_string(&recorded).unwrap_or_default();
        if text.ends_with('\n') || Instant::now() >= deadline {
            break text.trim().to_string();
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!landed.is_empty(), "the respawned command recorded its pwd");
    assert_ne!(
        std::fs::canonicalize(&landed).unwrap(),
        std::fs::canonicalize(&remote_dir).unwrap(),
        "a remote OSC 7 cwd must not pick the respawn directory"
    );
    sigterm_clean(&mut second);
}

/// A daemon restored with only dead panes and no client collects itself
/// after the exit-when-empty grace, the same as one that saw them die.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_all_dead_restore_with_no_client_exits_after_the_grace() {
    let fixture = MuxFixture::new("deadexit");
    stop_a_daemon_holding_a_dead_pane(&fixture);

    let mut second = spawn_daemon(&fixture);
    // Production grace is 5 s; the bound is a starvation guard, not a
    // timing assertion.
    let deadline = Instant::now() + common::CEILING;
    let status = loop {
        if let Some(status) = second.try_wait().expect("daemon waitable") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "an all-dead restored daemon with no client never exited"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success(), "exit-when-empty exits 0: {status:?}");
    // The final save still holds the pane dead with its original code: a
    // respawned pane would have re-run the sentinel command and saved 9.
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.state_path()).expect("state file"))
            .expect("state file parses");
    let pane = &saved["sessions"][0]["windows"][0]["panes"][0];
    assert_eq!(pane["dead"], true, "still held dead in the final save");
    assert_eq!(pane["exit_code"], 3, "the original exit code survives");
}

/// The exact send-keys error reply for a dead pane: the `%begin` block body
/// is the `NotStartedError` display string and the block closes with
/// `%error`, never `%end`.
fn assert_not_started_error_reply(reply: &str, kind: &str) {
    assert!(
        reply.contains("%begin "),
        "{kind}: the reply opens a block: {reply:?}"
    );
    assert!(
        reply.contains("PTY session has not been started"),
        "{kind}: the body names NotStartedError: {reply:?}"
    );
    assert!(
        reply.contains("%error "),
        "{kind}: the block closes with %error: {reply:?}"
    );
    assert!(
        !reply.contains("%end "),
        "{kind}: a failed block never also closes with %end: {reply:?}"
    );
}

/// `send-keys` to a born-dead pane — one restored held dead with no PTY
/// behind it — fails with the `NotStartedError` reply block.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn send_keys_to_a_born_dead_pane_errors_not_started() {
    let fixture = MuxFixture::new("deadkeys");
    let path = fixture.socket();
    stop_a_daemon_holding_a_dead_pane(&fixture);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let reply = command(&mut writer, &mut reader, "send-keys -t %0 -l hello").join("");
        assert_not_started_error_reply(&reply, "born-dead pane");
    }
    sigterm_clean(&mut second);
}

/// `send-keys` to a pane that died at RUNTIME (reaper-flagged, PTY closed)
/// produces the identical reply block: both dead-pane kinds funnel through
/// the shared `PtySession::write` liveness check, so they are
/// indistinguishable on the send-keys wire.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn send_keys_to_a_runtime_died_pane_errors_the_same() {
    let fixture = MuxFixture::new("rundeadkeys");
    let path = fixture.socket();
    let mut daemon = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s deadkeys");
        command(&mut writer, &mut reader, "respawn-pane -t %0 -k exit 3");
        common::wait_until(
            &mut writer,
            &mut reader,
            "pane-info -t %0",
            |info| info.contains(" exited=3"),
            "the reaper flagging %0 dead with code 3",
        );
        let reply = command(&mut writer, &mut reader, "send-keys -t %0 -l hello").join("");
        assert_not_started_error_reply(&reply, "runtime-died pane");
    }
    sigterm_clean(&mut daemon);
}

// The three tests below drive `par-mux --restart` itself — the CLI
// handoff: stop the old daemon, wait for its socket to stop accepting,
// fork the fresh daemon, restore. The handoff used to race: the old
// daemon unlinked the socket BEFORE its final state save, so the stop's
// wait could return while the save was still in flight, and the fresh
// daemon's restore read a missing or stale state file ("fresh daemon came
// up empty"). The socket now drops only after the save, and these tests
// hold that contract under repetition.

/// Run `par-mux --restart` on the fixture with both stdio streams
/// captured, so the pre-fork announcements are assertable.
fn run_restart_cli(fixture: &MuxFixture) -> std::process::Child {
    use std::process::{Command, Stdio};
    Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--restart")
        .env("PAR_MUX_CONFIG", fixture.config_path())
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("--restart spawns")
}

/// Wait for the `--restart` parent half to exit (bounded — an unfixed
/// in-process serve would hang the suite here) and return its output.
/// Both piped streams DRAIN on reader threads while waiting: a pipe
/// fills at 64 KB and the writer blocks forever if nothing reads — the
/// parent's stderr announcements once stalled behind a stderr flood and
/// `try_wait`-only polling deadlocked the helper (the round-8 gate).
fn wait_exited(mut child: std::process::Child, what: &str) -> std::process::Output {
    use std::io::Read;
    use std::time::{Duration, Instant};
    let mut stdout = child.stdout.take().expect("--restart pipes stdout");
    let mut stderr = child.stderr.take().expect("--restart pipes stderr");
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + common::CEILING;
    loop {
        match child.try_wait().expect("--restart is waitable") {
            Some(status) => {
                let stdout = out_handle.join().expect("the stdout drain joins");
                let stderr = err_handle.join().expect("the stderr drain joins");
                return std::process::Output {
                    status,
                    stdout,
                    stderr,
                };
            }
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{what} never returned; --restart must detach, not serve in-process")
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// `par-mux --stop` on the fixture, then require the socket to go quiet —
/// the cleanup half of a test whose restarted daemon is a detached
/// grandchild no `Child` handle exists for.
fn stop_via_cli(fixture: &MuxFixture) {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let status = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--stop")
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("--stop runs");
    assert!(status.success(), "--stop exits 0: {status:?}");
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(fixture.socket()).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the daemon on {} did not stop within {:?}",
            fixture.socket().display(),
            common::CEILING
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// (a) The CLI handoff restores a populated tree — five trials, because the
/// race this pins was intermittent: the old daemon's final save (fsync +
/// rename of a possibly large JSON) now provably lands before the socket
/// unlinks, so the fresh daemon's restore always reads it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn cli_restart_restores_a_populated_tree_five_trials() {
    for trial in 0..5 {
        let fixture = MuxFixture::new("cli-restart");
        let path = fixture.socket();

        let mut first = spawn_daemon(&fixture);
        wait_listening(path);
        let marker = format!("RSTX-MARK-{trial}");
        {
            let stream = connect_local_stream(path).expect("first daemon accepts");
            let mut writer = stream.try_clone().expect("clone");
            let mut reader = BufReader::new(stream);
            command(&mut writer, &mut reader, "new-session -s demo");
            let pane = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
                .first()
                .expect("new-session created a pane")
                .clone();
            command(
                &mut writer,
                &mut reader,
                &format!("send-keys -t {pane} 'printf RSTX-MARK-{trial}' Enter"),
            );
            wait_for(
                &mut writer,
                &mut reader,
                &format!("capture-pane -t {pane}"),
                &marker,
            );
        } // the client drops; the live pane keeps the daemon serving

        let output = wait_exited(run_restart_cli(&fixture), "--restart's parent half");
        assert!(
            output.status.success(),
            "--restart's parent half exits 0: {:?}",
            output.status
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("stopped the daemon on"),
            "the restart stopped a live daemon: {stderr}"
        );
        assert!(
            !stderr.contains("saved an empty tree"),
            "a populated save must not be announced as empty: {stderr}"
        );

        wait_listening(path);
        {
            let stream = connect_local_stream(path).expect("fresh daemon accepts");
            let mut writer = stream.try_clone().expect("clone");
            let mut reader = BufReader::new(stream);
            let listed = command(&mut writer, &mut reader, "list-panes").join("");
            let pane = pane_ids(&listed)
                .first()
                .expect("the pane survived the CLI restart")
                .clone();
            wait_for(
                &mut writer,
                &mut reader,
                &format!("capture-pane -t {pane}"),
                &marker,
            );
        }

        stop_via_cli(&fixture);
        sigterm_clean(&mut first);
    }
}

/// (b) A restart after the tree was emptied is LOUD on both sides: the
/// pre-fork peek tells the caller the previous daemon saved an empty tree,
/// and the fresh daemon's log records that it restored nothing and is
/// exiting via exit-when-empty. The outcome matches the documented
/// behavior — the fresh daemon serves, finds nothing, and exits after the
/// grace.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn cli_restart_after_emptying_announces_the_empty_restore() {
    use std::time::{Duration, Instant};

    let fixture = MuxFixture::new("cli-empty");
    let path = fixture.socket();

    // The emptied daemon exits on its own (exit-when-empty); the guard is
    // the panic backstop that reaps it if the test fails first.
    // The emptied daemon exits on its own (exit-when-empty); the guard is
    // the panic backstop that reaps it if the test fails first.
    let _first = spawn_daemon(&fixture);
    wait_listening(path);
    // Build and empty the tree over one direct client, then drop it — no
    // client stays connected, so nothing holds the emptied daemon alive.
    // (--cmd cannot be used here: it conflicts with --state-dir.)
    {
        let stream = connect_local_stream(path).expect("daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s demo");
        command(&mut writer, &mut reader, "kill-session -t demo");
    }
    // Zero sessions and zero clients: after EXIT_EMPTY_GRACE the daemon
    // exits itself, and its final save lands as an empty tree (which also
    // clears the last-good snapshot, so the restart cannot resurrect).
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(path).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the emptied daemon never exited; exit-when-empty is broken"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let output = wait_exited(run_restart_cli(&fixture), "--restart's parent half");
    assert!(
        output.status.success(),
        "--restart's parent half exits 0: {:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("previous daemon saved an empty tree"),
        "the pre-fork peek announces the empty save: {stderr}"
    );

    // The fresh daemon comes up, then exits-when-empty per the docs.
    wait_listening(path);
    let deadline = Instant::now() + common::CEILING;
    while connect_local_stream(path).is_ok() {
        assert!(
            Instant::now() < deadline,
            "the empty-restored fresh daemon never exited"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // The restore side is recorded in the daemon log the fork points
    // stderr at (unreachable from the terminal once detached).
    let mut log_path = fixture.state_path().into_os_string();
    log_path.push(".log");
    let log = std::fs::read_to_string(std::path::PathBuf::from(log_path))
        .expect("the fresh daemon wrote its log");
    assert!(
        log.contains("restored tree is empty; daemon exiting (exit-when-empty)"),
        "the daemon log records the empty restore: {log}"
    );
}

/// (c) A fresh daemon whose serve fails AFTER the fork (here: the socket's
/// parent is a regular file, so the bind can never succeed on any platform
/// or uid; a path past the address limit no longer reaches the fork, PM-044)
/// leaves the failure visible in the daemon log beside the state
/// file — pre-fix, that stderr went to /dev/null and the restart failed
/// silently, which is exactly how the owner lost the daemon with no error
/// text.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn cli_restart_surfaces_a_fresh_daemon_startup_failure() {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let fixture = MuxFixture::new("cli-fail");
    let not_a_dir = fixture.socket().with_file_name("not-a-dir");
    std::fs::write(&not_a_dir, b"").expect("a regular file where a directory belongs");
    let socket = not_a_dir.join("serve.sock");

    let output = wait_exited(
        Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(&socket)
            .arg("--state-dir")
            .arg(fixture.state_dir())
            .arg("--restart")
            .env_remove("PAR_MUX_ENV")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("--restart spawns"),
        "--restart's parent half",
    );
    assert!(
        output.status.success(),
        "the parent half succeeds before the detached serve fails: {:?}",
        output.status
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no daemon running"),
        "the stop phase reports the absent daemon: {stderr}"
    );

    // Give the (doomed) fresh daemon its startup window, then confirm it
    // never bound.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        connect_local_stream(&socket).is_err(),
        "no daemon can bind under a path whose parent is a file"
    );

    // The failure is on disk where the caller can find it.
    let state = par_mux::mux::persist::state_file_in(&fixture.state_dir(), &socket);
    let mut log_path = state.into_os_string();
    log_path.push(".log");
    let log = std::fs::read_to_string(std::path::PathBuf::from(log_path))
        .expect("the fresh daemon wrote its log");
    assert!(
        log.contains("Error:"),
        "the bind failure reaches the daemon log: {log}"
    );
}

/// Workspaces survive a restart: roster, names, membership, and the active
/// pointers all come back from the saved state (FORMAT_VERSION 3).
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn workspaces_survive_a_restart() {
    let fixture = MuxFixture::new("wsrestart");
    let path = fixture.socket();

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        // The first session lazily creates the default `main` (+0); the
        // seed stays alive so workspace ids hold: `dev` is +1.
        command(&mut writer, &mut reader, "new-session -s seed");
        command(&mut writer, &mut reader, "new-workspace -n dev");
        command(&mut writer, &mut reader, "new-session -s in-dev");
        command(&mut writer, &mut reader, "select-workspace -t +0");
        command(&mut writer, &mut reader, "new-session -s in-main");
        command(&mut writer, &mut reader, "select-workspace -t dev");
    }
    sigterm_clean(&mut first);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let listed = command(&mut writer, &mut reader, "list-workspaces").join("");
        assert!(
            listed.contains("+0: main") && listed.contains("+1: dev"),
            "both workspaces survived: {listed}"
        );
        assert!(
            listed.contains("+1: dev active"),
            "the active pointer survived: {listed}"
        );
        let sessions = command(&mut writer, &mut reader, "list-sessions").join("");
        // new-workspace auto-spawns the workspace's first session, so the
        // restored roster carries it too (`+1: dev: $1: dev`); the pairing
        // assertions match workspace + session name, not bare ids (the
        // extra session shifts the id assignment).
        let pair = |ws: &str, name: &str| {
            sessions
                .lines()
                .any(|l| l.contains(&format!("{ws}:")) && l.contains(&format!(": {name}")))
        };
        assert!(
            pair("+0: main", "in-main"),
            "session restored into its workspace: {sessions}"
        );
        assert!(
            pair("+1: dev", "in-dev"),
            "session restored into its workspace: {sessions}"
        );
        assert!(
            pair("+1: dev", "dev"),
            "the auto-spawned first session survived the restart: {sessions}"
        );
        // A new session after the restart lands in the restored ACTIVE
        // workspace.
        command(&mut writer, &mut reader, "new-session -s fresh");
        let fresh_sessions = command(&mut writer, &mut reader, "list-sessions").join("");
        assert!(
            fresh_sessions
                .lines()
                .any(|l| l.contains("+1: dev:") && l.contains(": fresh")),
            "a post-restart session joins the restored active workspace: {fresh_sessions}"
        );
    }
    sigterm_clean(&mut second);
}

/// One hook report over its own one-line connection — the send-one-JSON,
/// read-one-reply, close shape the agent hooks use (`parse_line` routes a
/// `{` line from any connection to the hook layer).
fn hook_report(path: &std::path::Path, json: &str) -> String {
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;
    let mut stream = UnixStream::connect(path).expect("hook connection accepted");
    stream
        .set_read_timeout(Some(common::CEILING))
        .expect("timeout installs");
    writeln!(stream, "{json}").expect("write report");
    stream.flush().expect("flush");
    let mut reply = String::new();
    {
        use std::io::BufRead as _;
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut reply)
            .expect("one reply line");
    }
    reply
}

/// Poll a marker file until it holds `want` lines — a pane's start command
/// writes its evidence from inside the pane, so it lands asynchronously.
fn wait_marker_lines(path: &std::path::Path, want: usize, what: &str) -> Vec<String> {
    let deadline = std::time::Instant::now() + common::CEILING;
    loop {
        let lines: Vec<String> = std::fs::read_to_string(path)
            .map(|text| text.lines().map(str::to_string).collect())
            .unwrap_or_default();
        if lines.len() >= want {
            return lines;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never saw {want} line(s) in {} for {what}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A pane created with `--restore start-command` is restored by re-running
/// its start command — every flag — even after its agent reported a
/// session (the default would rebuild `claude --resume <id>` and lose the
/// wrapper's flags), and the reported session id reaches that command as
/// `PAR_MUX_RESUME_SESSION_ID` so the wrapper can pass `--resume` itself.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_reruns_a_flagged_panes_start_command_with_the_resume_session_id() {
    let fixture = MuxFixture::new("restore-cmd");
    let path = fixture.socket();
    let marker = fixture.dir().join("wrapper.log");

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let start_command = format!(
            // `exec -a claude`: the save-side resurrect gate persists the
            // hook claim only when the process table finds the claimed
            // agent in the pane's tree, and the restart below asserts the
            // identity reaches the wrapper.
            "printf 'wrapper resume=%s\\n' \"${{PAR_MUX_RESUME_SESSION_ID:-unset}}\" >> {}; exec /bin/bash -c 'exec -a claude sleep 300'",
            marker.display()
        );
        command(
            &mut writer,
            &mut reader,
            &format!("new-session -s agent --restore start-command {start_command}"),
        );
        let pane = pane_ids(&command(&mut writer, &mut reader, "list-panes").join(""))
            .first()
            .expect("new-session created a pane")
            .clone();
        wait_marker_lines(&marker, 1, "the wrapper's first run");

        // The agent reports its session through the hook layer, exactly as
        // claude's SessionStart does — identity enough for the DEFAULT
        // restore to rebuild `claude --resume <id>` instead.
        let reply = hook_report(
            path,
            &format!(
                r#"{{"id":1,"method":"pane.report_agent_session","params":{{"pane_id":"{pane}","agent":"claude","agent_session_id":"sess-restore-9","seq":1,"source":"par-mux:test"}}}}"#
            ),
        );
        assert!(
            reply.contains(r#""result":"ok""#),
            "report accepted: {reply}"
        );
    }
    sigterm_clean(&mut first);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    // The restore runs at daemon startup; the wrapper's run-2 evidence is
    // the file it appends to, not a daemon reply.
    let lines = wait_marker_lines(&marker, 2, "the restored wrapper's run");
    assert_eq!(
        lines.len(),
        2,
        "the start command ran once per daemon: {lines:?}"
    );
    assert!(
        lines[0].contains("wrapper resume=unset"),
        "run 1 predates any session id: {lines:?}"
    );
    assert!(
        lines[1].contains("wrapper resume=sess-restore-9"),
        "run 2 re-ran the start command carrying the reported session id: {lines:?}"
    );
    assert!(
        !lines[1].contains("--resume"),
        "the wrapper ran verbatim, not a rebuilt resume shape: {lines:?}"
    );
    sigterm_clean(&mut second);
}

/// A workspace's `none` restore policy disables restore of its panes
/// entirely: the session never rebuilds, the workspace itself comes back
/// (empty), and sibling sessions restore normally.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_workspace_none_policy_drops_its_panes_at_the_next_restore() {
    let fixture = MuxFixture::new("restore-none");
    let path = fixture.socket();

    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("first daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        for (line, what) in [
            ("new-session -s kept", "the kept session"),
            ("new-workspace -n drop", "the drop workspace"),
            ("new-session -s doomed", "the doomed session"),
        ] {
            let reply = command(&mut writer, &mut reader, line).join("");
            assert!(!reply.contains("%error"), "{what} failed: {reply}");
        }
        let workspaces = command(&mut writer, &mut reader, "list-workspaces").join("");
        assert!(
            workspaces.lines().any(|l| l.contains("drop")),
            "the drop workspace exists before the policy is set: {workspaces}"
        );
        let set = command(
            &mut writer,
            &mut reader,
            "set-workspace-restore-policy -t drop none",
        )
        .join("");
        assert!(
            set.lines().any(|l| l.trim() == "none"),
            "the set replies the resulting policy: {set}"
        );
        let query = command(
            &mut writer,
            &mut reader,
            "set-workspace-restore-policy -t drop",
        )
        .join("");
        assert!(
            query.lines().any(|l| l.trim() == "none"),
            "the bare form reads the stored policy: {query}"
        );
    }
    sigterm_clean(&mut first);

    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    {
        let stream = connect_local_stream(path).expect("second daemon accepts");
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let kept = command(&mut writer, &mut reader, "has-session -t kept").join("");
        assert!(
            !kept.contains("%error"),
            "the sibling session restored: {kept}"
        );
        let doomed = command(&mut writer, &mut reader, "has-session -t doomed").join("");
        assert!(
            doomed.contains("%error"),
            "the none workspace's session never restored: {doomed}"
        );
        let workspaces = command(&mut writer, &mut reader, "list-workspaces").join("");
        assert!(
            workspaces.lines().any(|l| l.contains("drop")),
            "the workspace itself survives, empty: {workspaces}"
        );
    }
    sigterm_clean(&mut second);
}
