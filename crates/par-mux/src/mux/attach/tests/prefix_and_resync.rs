//! Prefix routing, dead panes, resync, and status-line cursor tracking.

use super::*;

/// Prefix routing: d detaches; a plain byte goes to the pane as hex;
/// prefix prefix sends the prefix byte itself.
#[test]
fn prefix_router_detaches_forwards_and_sends_literal_prefix() {
    let mut session = Session {
        conn: test_dead_conn("router"),
        socket_path: PathBuf::from("/nonexistent"),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: None,
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    // Plain bytes forward when the pane is live.
    assert!(!session.route_bytes(b"hello"));
    assert!(session.route_bytes(&[0x02, b'd']), "prefix d detaches");
    assert!(
        !session.route_bytes(&[0x02, 0x02]),
        "prefix prefix consumes without detaching"
    );
}

/// A held-dead focused pane takes no bytes: with `exited` set, plain
/// stdin bytes are dropped, so the daemon's NotStartedError `%error`
/// reply to a dead-pane send-keys never has a chance to (a) hit the
/// wire at all or (b) the bytes themselves never echo into the pane's
/// frozen screen. Prefix chords still route.
#[test]
fn dead_pane_takes_no_stdin_bytes_but_prefix_keys_still_route() {
    let mut session = Session {
        conn: test_dead_conn("deadpane-stdin"),
        socket_path: PathBuf::from("/nonexistent"),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: Some(Some(0)),
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    assert!(
        !session.route_bytes(b"typed while dead"),
        "typing into a dead pane never detaches"
    );
    // Prefix keys still route on a dead pane.
    assert!(
        session.route_bytes(&[0x02, b'd']),
        "prefix d still detaches"
    );
    assert!(
        !session.route_bytes(&[0x02, 0x02]),
        "prefix prefix still consumes"
    );
}

/// The status line carries the respawn hint beside the exit code —
/// the cue that tells a user why their typing does nothing.
#[test]
fn status_line_names_the_respawn_chord_when_the_pane_is_dead() {
    let mut session = Session {
        conn: test_dead_conn("deadpane-status"),
        socket_path: PathBuf::from("/nonexistent"),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: "work".to_string(),
        workspaces: vec![
            ("+0".to_string(), "main".to_string()),
            ("+1".to_string(), "lab".to_string()),
        ],
        active_workspace: Some("+0".to_string()),
        session_workspace: Some("+0".to_string()),
        pane_title: "bash".to_string(),
        agents: 0,
        exited: Some(Some(7)),
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    let line = session.status_line();
    assert!(
        line.contains("(exited 7 — C-b r respawns)"),
        "the held-dead cue names the respawn chord: {line}"
    );
    session.exited = Some(None);
    assert!(
        session
            .status_line()
            .contains("(exited ? — C-b r respawns)"),
        "the unknown-code form carries the hint too"
    );
    session.exited = None;
    assert!(
        !session.status_line().contains("respawns"),
        "a live pane's line has no exited cue"
    );
}

/// The status draw's cursor placement tracks the shadow emulator: feed
/// it a replay that parks the cursor at a known cell, then a %output
/// The resync seeds the shadow with the daemon's screen-restore byte
/// stream VERBATIM: the stream ends with the pane's real cursor CUP,
/// so the shadow's tracked cursor is the pane's truth. A trailing
/// newline appended after that CUP parks the shadow — and with it
/// every status draw's absolute placement — one row below the prompt,
/// and only the shell's next repaint papers over it (the manual-pass
/// cursor bug).
#[test]
fn resync_feeds_the_shadow_the_restore_stream_verbatim() {
    let (_daemon, path) = FakeDaemon::bind("resync-cursor");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: None,
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    session.resync_at_grid((80, 24));
    let cursor = session.emulator.terminal().cursor();
    assert_eq!(
        (cursor.col, cursor.row),
        (8, 1),
        "the shadow cursor must sit exactly where the restore stream's final CUP put it \
         (right after `prompt> `), not one row below"
    );
}

/// Every pane-show re-fits the target window BEFORE the replay: the
/// handshake's target-less -C sizes only the newest session's active
/// window, so a window restored at another size never resized and its
/// child ran at the stale height (the manual-pass htop report; render
/// mode's switch path has always reported). The report precedes the
/// replay — the replay must encode the post-resize screen. Unix-only:
/// the assert pins `terminal_grid`'s non-tty (80, 24) fallback (an
/// interactive Windows console session reports its real grid —
/// measured on the Windows VM, 2026-10-04).
#[cfg(unix)]
#[test]
fn resync_size_reports_the_target_window_before_the_replay() {
    let (_daemon, path) = FakeDaemon::bind("resync-size");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: None,
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    session.resync_at_grid((80, 24));
    // The connect-time handshake sends its own target-less size report
    // (refresh-client -C WxH -p); the resync's targeted report is the
    // first refresh-client naming the pane.
    let report = loop {
        match _daemon
            .received
            .recv_timeout(crate::mux::test_wait::CEILING)
        {
            Ok((name, line)) if name == "refresh-client" && line.contains("-t %0") => {
                break line;
            }
            Ok(_) => continue,
            Err(_) => panic!("no targeted size report arrived"),
        }
    };
    assert!(
        report.contains("-C 80x23"),
        "the size report names the pane at the content region: {report}"
    );
    let second = wait_for_line(&_daemon.received, "refresh-client");
    assert!(
        second.contains("-t %0") && !second.contains("-C"),
        "the replay follows without a size: {second}"
    );
}

/// The shown pane is selected daemon-side before the window-wide size
/// report on EVERY resync — an explicit `-t %N` attach and the reconnect
/// included, not only in-session switches — so the daemon's seen rule
/// (the reported window's active pane) views the pane passthrough shows
/// and not a sibling.
#[test]
fn resync_selects_the_shown_pane_before_the_size_report() {
    let (_daemon, path) = FakeDaemon::bind("resync-select");
    let mut session = passthrough_session(
        conn::AttachConn::connect(&path).expect("connect"),
        "@0",
        "%3",
    );
    session.resync_at_grid((80, 24));
    let mut sent = Vec::new();
    while let Ok((name, line)) = _daemon
        .received
        .recv_timeout(crate::mux::test_wait::CEILING)
    {
        if name == "select-pane" || (name == "refresh-client" && line.contains("-t %3")) {
            sent.push(line);
        }
        if sent.len() == 2 {
            break;
        }
    }
    assert_eq!(sent.len(), 2, "select and a targeted refresh: {sent:?}");
    assert_eq!(
        sent[0], "select-pane -t %3",
        "the select comes first: {sent:?}"
    );
}

/// Against a daemon that advertises `refresh-client tui`, the resync's
/// targeted size report declares the connection the attach TUI (`-T`), so
/// `pane-info` can name the pane passthrough shows.
#[test]
fn resync_declares_the_attach_tui_when_the_daemon_knows_the_flag() {
    let (_daemon, path) = FakeDaemon::bind_with_commands(
        "resync-tui",
        "list-commands\nrefresh-client cell-pixels chrome tui\nfeatures replay-held-state\n",
    );
    let mut session = passthrough_session(
        conn::AttachConn::connect(&path).expect("connect"),
        "@0",
        "%3",
    );
    session.resync_at_grid((80, 24));
    // The connect-time handshake sends its own target-less size report
    // (refresh-client -C WxH -p); the resync's targeted report is the
    // first refresh-client naming the pane.
    let report = loop {
        match _daemon
            .received
            .recv_timeout(crate::mux::test_wait::CEILING)
        {
            Ok((name, line)) if name == "refresh-client" && line.contains("-t %3 -C") => {
                break line;
            }
            Ok(_) => continue,
            Err(_) => panic!("no size report arrived"),
        }
    };
    assert_eq!(report, "refresh-client -t %3 -C 80x23 -T");
}

/// chunk containing a CUP and a line feed; the bytes `draw_status`
/// emits must end with an absolute CUP at the EMULATOR's tracked cell,
/// not a bare ESC8 restore. A pane scroll landing between the draw and
/// the placement cannot make a fresh absolute position wrong — that is
/// the manual-pass race this kills (ESC7..ESC8 alone restored a
/// position one line off after a scroll).
#[test]
fn status_draw_places_the_cursor_at_the_tracked_cell() {
    let (_daemon, path) = FakeDaemon::bind("tracked-cursor");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: None,
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };

    // Replay that parks the cursor (CUP row 3 col 8), then a %output
    // chunk that homes, writes "line", and line feeds: the emulator
    // must end at col 4, row 1 (LF moves down, column preserved).
    session.emulator.feed(b"\x1b[3;8H");
    session.emulator.feed(b"\x1b[1;1Hline\n");
    let cursor = session.emulator.terminal().cursor();
    assert_eq!(
        (cursor.col, cursor.row),
        (4, 1),
        "the emulator's tracked cursor must follow the scripted stream"
    );

    // The draw's emission: the placement CUP is the LAST sequence in
    // the draw and names the tracked cell.
    let bytes = session.status_draw_bytes(24, 80);
    let expected = b"\x1b[2;5H"; // row+1 ; col+1, 1-indexed
    let pos = bytes
        .windows(expected.len())
        .rposition(|w| w == expected)
        .unwrap_or_else(|| {
            panic!(
                "the draw must end with an absolute CUP at the tracked cell \
                 (row 4, col 8): {:?}",
                String::from_utf8_lossy(&bytes)
            )
        });
    // It is the draw's LAST sequence: everything after it is nothing.
    assert_eq!(
        pos + expected.len(),
        bytes.len(),
        "the tracked-cell CUP must close the draw: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    // The DECSTBM reserve semantics are unchanged.
    assert!(
        bytes.windows(7).any(|w| w == b"\x1b[1;23r"),
        "the draw still reserves the content region (rows 1..23): {:?}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Card 01a11d62 (passthrough "drops" the rich demo's paragraphs): the
/// pane's PTY is the host grid minus the status row, so a pane scrolling
/// at its bottom keeps its cursor on content row 23 (1-based). The shadow
/// emulator must share that geometry: a full-grid shadow tracked the
/// cursor one row lower — on the status row, OUTSIDE the `1;23` scroll
/// region — and every draw parked the host cursor there, where line feeds
/// never scroll, so all later output overwrote one line and never reached
/// the host's scrollback.
#[test]
fn status_draw_keeps_the_cursor_inside_the_content_region_after_a_scroll() {
    let (_daemon, path) = FakeDaemon::bind("tracked-scroll");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: None,
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    // First draw fits the shadow to the host grid's pane geometry.
    let _ = session.status_draw_bytes(24, 80);
    // The pane scrolls: far more line feeds than it has rows.
    session.emulator.feed(&b"line\r\n".repeat(60));
    let bytes = session.status_draw_bytes(24, 80);
    assert!(
        bytes.ends_with(b"\x1b[23;1H"),
        "a scrolled pane's cursor sits on its last row — content row 23, \
         inside the 1;23 scroll region, never the status row 24: {:?}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Dead pane: the tracked cell is the frozen screen's cell — feeding
/// the emulator the frozen stream is what `resync` does, so the same
/// shape holds with `exited` set; the placement does not move to a
/// default position when the pane dies.
#[test]
fn status_draw_tracks_the_frozen_cell_when_the_pane_is_dead() {
    let (_daemon, path) = FakeDaemon::bind("dead-tracked");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: Some(Some(0)),
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    session.emulator.feed(b"\x1b[5;3H");
    let bytes = session.status_draw_bytes(24, 80);
    let expected = b"\x1b[5;3H";
    let pos = bytes
        .windows(expected.len())
        .rposition(|w| w == expected)
        .unwrap_or_else(|| {
            panic!(
                "the dead pane's placement CUP names the frozen cell: {:?}",
                String::from_utf8_lossy(&bytes)
            )
        });
    assert_eq!(
        pos + expected.len(),
        bytes.len(),
        "the frozen-cell CUP closes the draw: {:?}",
        String::from_utf8_lossy(&bytes)
    );
}

/// Prefix r on a held-dead pane respawns it daemon-side and resumes
/// forwarding; the plain bytes typed afterwards go to the pane.
#[test]
fn respawn_chord_resumes_forwarding_after_revival() {
    let (daemon, path) = FakeDaemon::bind("respawn");
    let mut session = Session {
        conn: conn::AttachConn::connect(&path).expect("connect"),
        socket_path: path.clone(),
        pane: "%0".to_string(),
        emulator: render::PaneEmulator::new(80, 24),
        window: String::new(),
        session_id: None,
        session_name: String::new(),
        workspaces: Vec::new(),
        active_workspace: None,
        session_workspace: None,
        pane_title: String::new(),
        agents: 0,
        exited: Some(Some(0)),
        drawn_size: None,
        pane_size: None,
        layout_changed: false,
        settling: false,
        prefix: 0x02,
        prefix_pending: false,
        prefix_utf8: None,
        reload_key: 0x12,
        management: crate::mux::config::Management::default(),
        resize_step: 1,
        resize_mode: false,
        flash: None,
        paste: PasteTracker::default(),
        keys: Default::default(),
        reporting: Default::default(),
        output_fence: None,
        history_shown: Default::default(),
        dead_reset: false,
        border_queries: Default::default(),
    };
    // The fake daemon answers every unknown command with an ok empty
    // block, so respawn-pane succeeds and clears the dead flag.
    assert!(
        !session.route_bytes(&[0x02, b'r']),
        "prefix r never detaches"
    );
    assert!(session.exited.is_none(), "a successful respawn clears it");
    // Forwarding resumed: the next plain byte is on the wire.
    assert!(!session.route_bytes(b"x"));
    // Handshake lines first (version, list-commands,
    // refresh-client -C), then the chord and the forwarded byte: the replay
    // waits for `%pane-respawned`.
    let lines = recorded(&daemon.received, 4);
    assert_eq!(lines[3].0, "respawn-pane", "the chord respawned: {lines:?}");
    // Status queries lie between; the line is there or this panics.
    wait_for_line(&daemon.received, "send-keys");
}

/// A Session for routing tests only: its connection is a closed
/// channel pair, so sends fail silently (routing logic does not care).
pub(super) fn test_dead_conn(tag: &str) -> conn::AttachConn {
    let path = test_socket(&format!("deadconn-{tag}"));
    let _ = std::fs::remove_file(&path);
    // connect() fails without a listener, which is exactly the "dead"
    // connection a routing test wants — but Session needs a value.
    // Build one over a listener the test immediately drops: every
    // send fails, which is the behavior route_bytes tolerates.
    match conn::AttachConn::connect(&path) {
        Ok(conn) => conn,
        Err(_) => {
            // Fall back: bind-accept-drop. One bound listener that
            // answers nothing, then closes.
            let listener = crate::mux::bind_local_listener(&path).expect("bind");
            std::thread::spawn(move || {
                // The Listener trait supplies `.accept()` on unix only;
                // the Windows named-pipe listener accepts inherently.
                #[cfg(unix)]
                use interprocess::local_socket::traits::Listener as _;
                let _ = listener.accept();
            });
            conn::AttachConn::connect(&path).expect("connect to the accepting listener")
        }
    }
}

/// The status draw leaves the pane's scroll region, margins and origin mode
/// on the host as the pane set them, so both screens scroll alike.
#[test]
fn the_status_draw_keeps_the_panes_margins() {
    use par_term_emu_core::terminal::Terminal;
    let lines: String = (1..=23)
        .map(|n| format!("\x1b[{n};1Hline {n:02}"))
        .collect();
    for (tag, setup) in [
        ("region", "\x1b[3;10r\x1b[10;1H"),
        ("origin", "\x1b[3;10r\x1b[?6h\x1b[8;4H"),
        ("margins", "\x1b[3;10r\x1b[?69h\x1b[3;30s\x1b[10;5H"),
        ("reset", "\x1b[r\x1b[23;1H"),
        // A region reaching the status row is held to the pane's rows.
        ("tall", "\x1b[1;24r\x1b[23;1H"),
    ] {
        let (_rx, mut session) = scripted_passthrough(&format!("pt-margins-{tag}"), &[]);
        session.emulator = render::PaneEmulator::new(40, 23);
        let mut pane = Terminal::new(40, 23);
        let mut host = Terminal::new(40, 24);
        let stream = format!("{lines}{setup}");
        session.emulator.feed(stream.as_bytes());
        pane.process(stream.as_bytes());
        // The host starts with the row reserved, as a replay leaves it.
        host.process(b"\x1b[1;23r\x1b[H");
        host.process(stream.as_bytes());
        if tag == "tall" {
            host.process(b"\x1b[1;24r\x1b[23;1H");
        }

        host.process(&session.status_draw_bytes(24, 40));
        for terminal in [&mut pane, &mut host] {
            terminal.process(b"\nA\r\nB");
        }
        let rows = |terminal: &Terminal| {
            terminal
                .content()
                .lines()
                .take(23)
                .map(|line| line.trim_end().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(&host), rows(&pane), "{tag}");
    }
}

/// The status draw leaves the cursor the pane saved, and its pen, as they
/// were.
#[test]
fn the_status_draw_keeps_the_panes_saved_cursor() {
    use par_term_emu_core::terminal::Terminal;
    let (_rx, mut session) = scripted_passthrough("pt-saved", &[]);
    session.emulator = render::PaneEmulator::new(40, 23);
    let mut pane = Terminal::new(40, 23);
    let mut host = Terminal::new(40, 24);
    // Save at one place with one pen, then move and change the pen.
    let stream = "\x1b[5;7H\x1b[1;34m\x1b7\x1b[12;2H\
        \x1b[0;3;4:3;38;5;200;48;2;1;2;3;58;5;9m";
    session.emulator.feed(stream.as_bytes());
    pane.process(stream.as_bytes());
    host.process(b"\x1b[1;23r\x1b[H");
    host.process(stream.as_bytes());

    host.process(&session.status_draw_bytes(24, 40));
    for terminal in [&mut pane, &mut host] {
        terminal.process(b"now\x1b8then");
    }
    for row in 0..23 {
        let cells = |terminal: &Terminal| terminal.active_grid().row(row).map(<[_]>::to_vec);
        assert_eq!(cells(&host), cells(&pane), "row {row}");
    }
}

/// A restore the pane never saved for goes to the pane's default position:
/// the status draw must not give the host a saved cursor the pane lacks.
#[test]
fn the_status_draw_adds_no_saved_cursor() {
    use par_term_emu_core::terminal::Terminal;
    for (tag, setup, restore) in [
        ("decrc", "\x1b[5;5H", "\x1b8Z"),
        ("1049l", "ab", "\x1b[?1049lZ"),
        ("charsets", "\x1b(0\x1b)0\x0e\x1b[1;34m\x1b[7;3H", "qx\x0fq"),
    ] {
        let (_rx, mut session) = scripted_passthrough(&format!("pt-unsaved-{tag}"), &[]);
        session.emulator = render::PaneEmulator::new(40, 23);
        let mut pane = Terminal::new(40, 23);
        let mut host = Terminal::new(40, 24);
        session.emulator.feed(setup.as_bytes());
        pane.process(setup.as_bytes());
        host.process(b"\x1b[1;23r\x1b[H");
        host.process(setup.as_bytes());

        let draw = session.status_draw_bytes(24, 40);
        assert!(
            !draw.windows(2).any(|w| w == b"\x1b7" || w == b"\x1b8"),
            "{tag}: {:?}",
            String::from_utf8_lossy(&draw)
        );
        host.process(&draw);
        for terminal in [&mut pane, &mut host] {
            terminal.process(restore.as_bytes());
        }
        for row in 0..23 {
            let cells = |terminal: &Terminal| terminal.active_grid().row(row).map(<[_]>::to_vec);
            assert_eq!(cells(&host), cells(&pane), "{tag} row {row}");
        }
    }
}

/// A pane's replay leaves no earlier pane's saved cursor on the host.
#[test]
fn a_replay_leaves_no_earlier_panes_saved_cursor_on_the_host() {
    use par_term_emu_core::terminal::Terminal;
    for screen in ["", "\x1b[?47h"] {
        let mut host = Terminal::new(40, 24);
        host.process(screen.as_bytes());
        host.process(b"\x1b[9;9H\x1b7");
        host.process(b"\x1b[?47l");
        host.process(&passthrough_replay(&[String::new()], 40, 23, false));
        host.process(screen.as_bytes());
        host.process(b"\x1b8Z");
        assert!(
            host.content().starts_with('Z'),
            "{screen:?}: {:?}",
            host.content()
        );
    }
}

fn pane_output(session: &mut Session, data: &[u8]) {
    let event = TmuxNotification::Output {
        pane_id: "%0".to_string(),
        data: data.to_vec(),
        generation: None,
    };
    assert!(session.handle_event(&event, &mut StatusDirty::dirty()));
}

fn host_bytes() -> Vec<u8> {
    HOST_BYTES.with_borrow(|host| host.clone())
}

fn status_rows_in(bytes: &[u8]) -> usize {
    bytes.windows(4).filter(|w| *w == b"\x1b[7m").count()
}

/// The status row waits for the pane's sequence to end: drawn inside one,
/// it aborts it on the host and the rest prints as text.
#[test]
fn the_status_row_is_not_drawn_inside_an_unfinished_sequence() {
    for (tag, head, rest) in [
        ("csi", &b"\x1b[3"[..], &b"1mRED"[..]),
        ("osc", b"\x1b]0;half", b" title\x07"),
        ("sixel", b"\x1bPq#0;2;100;0;0#0~~", b"~~\x1b\\"),
        ("kitty", b"\x1b_Ga=q,i=1,s=1,v=1,f=24;AA", b"AA\x1b\\"),
        ("utf8", b"\xc3", b"\xa9"),
        ("sync", b"\x1b[?2026h\x1b[31", b"mRED\x1b[?2026l"),
    ] {
        let (_rx, mut session) = scripted_passthrough(&format!("pt-mid-{tag}"), &[]);
        session.emulator = render::PaneEmulator::new(80, 23);
        HOST_BYTES.with_borrow_mut(Vec::clear);
        pane_output(&mut session, head);
        session.draw_status();
        assert_eq!(status_rows_in(&host_bytes()), 0, "{tag}: drawn inside");
        pane_output(&mut session, rest);
        let written = host_bytes();
        assert_eq!(status_rows_in(&written), 1, "{tag}: owed row not drawn");
        assert!(
            written.starts_with(&[head, rest].concat()),
            "{tag}: {:?}",
            String::from_utf8_lossy(&written)
        );
    }
}

/// A sequence that never ends does not take the status row for good.
#[test]
fn an_unterminated_sequence_is_aborted_after_a_quiet_time() {
    let (_rx, mut session) = scripted_passthrough("pt-stuck", &[]);
    session.emulator = render::PaneEmulator::new(80, 23);
    HOST_BYTES.with_borrow_mut(Vec::clear);
    pane_output(&mut session, b"\x1b]0;never ends");
    let start = std::time::Instant::now();
    session.draw_status_at(start);
    session.draw_status_at(start + std::time::Duration::from_secs(2));
    assert_eq!(status_rows_in(&host_bytes()), 0);
    session.draw_status_at(start + std::time::Duration::from_secs(6));
    assert_eq!(status_rows_in(&host_bytes()), 1);
    assert!(session.emulator.terminal().unfinished_sequence().is_empty());
}

/// Text after a full line starts on the next row, with the draw between.
#[test]
fn the_status_draw_keeps_a_pending_wrap() {
    use par_term_emu_core::terminal::Terminal;
    let full = "x".repeat(40);
    for (tag, setup) in [
        ("plain", full.clone()),
        ("styled", format!("{}\x1b[1;31mZ\x1b[0;32m", "x".repeat(39))),
        ("wide", format!("{}日", "x".repeat(38))),
        ("drawing", format!("{}\x1b(0q", "x".repeat(39))),
        ("insert", format!("\x1b[4h{full}")),
        (
            "link",
            format!("{}\x1b]8;;http://a/\x1b\\Z\x1b]8;;\x1b\\", "x".repeat(39)),
        ),
    ] {
        let (_rx, mut session) = scripted_passthrough(&format!("pt-wrap-{tag}"), &[]);
        session.emulator = render::PaneEmulator::new(40, 23);
        let mut pane = Terminal::new(40, 23);
        let mut host = Terminal::new(40, 24);
        session.emulator.feed(setup.as_bytes());
        pane.process(setup.as_bytes());
        host.process(b"\x1b[1;23r\x1b[H");
        host.process(setup.as_bytes());

        host.process(&session.status_draw_bytes(24, 40));
        for terminal in [&mut pane, &mut host] {
            terminal.process(b"qYZ");
        }
        for row in 0..23 {
            let cells = |terminal: &Terminal| terminal.active_grid().row(row).map(<[_]>::to_vec);
            assert_eq!(cells(&host), cells(&pane), "{tag} row {row}");
        }
    }
}

/// A session whose pane replay reply names `colors` as the program's colours,
/// and the host terminal it writes to.
fn colored_session(tag: &str, colors: &str) -> (Session, par_term_emu_core::terminal::Terminal) {
    use base64::Engine as _;
    let token = base64::engine::general_purpose::STANDARD.encode(colors);
    let reply = format!("\x1b[1;1Hred\0colors={token}");
    let (_rx, session) = scripted_passthrough(tag, &[("refresh-client -t %0", reply.as_str())]);
    let _ = HOST_BYTES.take();
    (session, par_term_emu_core::terminal::Terminal::new(80, 24))
}

/// Entry 1, entry 200, foreground and background of `term`.
fn colors_of(term: &par_term_emu_core::terminal::Terminal) -> [par_term_emu_core::color::Color; 4] {
    let entry = |n| term.get_ansi_color(n).unwrap_or_else(|| term.default_fg());
    [entry(1), entry(200), term.default_fg(), term.default_bg()]
}

const PROGRAM_COLORS: &str = "\x1b]4;1;#00ff00\x07\x1b]4;200;#0000ff\x07\
                              \x1b]10;#ffff00\x07\x1b]11;#301010\x07";

/// A client that attaches after the program set its colours takes them from
/// the replay's `colors=`, and gives the host its own back at detach.
#[test]
fn a_first_attach_shows_the_colors_the_program_set_and_detach_takes_them_back() {
    let (mut session, mut host) = colored_session("colors-first", PROGRAM_COLORS);
    let own = colors_of(&host);
    let mut pane = par_term_emu_core::terminal::Terminal::new(80, 24);
    pane.process(PROGRAM_COLORS.as_bytes());

    session.resync_at_grid((80, 24));
    host.process(&HOST_BYTES.take());
    assert_eq!(colors_of(&host), colors_of(&pane), "the host");
    assert_eq!(
        colors_of(session.emulator.terminal()),
        colors_of(&pane),
        "the shadow"
    );

    session.restore_region();
    host.process(&HOST_BYTES.take());
    assert_eq!(colors_of(&host), own, "after detach");
}

/// An empty `colors=` says the program reset its colours while this client did
/// not see it, so those the host still holds go.
#[test]
fn an_empty_colors_token_clears_the_colors_the_client_still_holds() {
    let (mut session, mut host) = colored_session("colors-empty", "");
    let own = colors_of(&host);
    pane_output(&mut session, PROGRAM_COLORS.as_bytes());
    host.process(&HOST_BYTES.take());
    assert_ne!(colors_of(&host), own, "the program set them");

    session.redraw_at_grid((80, 24), false);
    host.process(&HOST_BYTES.take());
    let now = colors_of(&host);
    assert_eq!(
        [now[0], now[2], now[3]],
        [own[0], own[2], own[3]],
        "the host"
    );
    assert_eq!(colors_of(session.emulator.terminal()), own, "the shadow");
}

/// Two redraws of a pane on its alternate screen, then the program leaves it
/// and pops: what the host and the shadow hold on the way. `seen` is pane
/// output this client read before the first redraw.
fn keyboard_across_redraws(tag: &str, flags: &str, seen: &[u8]) {
    let reply = format!("\x1b[H\x1b[?1049h\x1b[Hfull\0{flags}");
    let (_rx, mut session) = scripted_passthrough(tag, &[("refresh-client -t %0", reply.as_str())]);
    let _ = HOST_BYTES.take();
    let mut host = par_term_emu_core::terminal::Terminal::new(80, 24);
    pane_output(&mut session, seen);
    for _ in 0..2 {
        session.redraw_at_grid((80, 24), true);
    }
    host.process(&HOST_BYTES.take());
    pane_output(&mut session, b"\x1b[?1049l");
    host.process(&HOST_BYTES.take());
    for term in [&host, session.emulator.terminal()] {
        assert_eq!(term.keyboard_flags(), 5, "the main screen's flags");
        assert_eq!(term.keyboard_stack(), [0], "one push");
    }
    pane_output(&mut session, b"\x1b[<u");
    host.process(&HOST_BYTES.take());
    assert_eq!(host.keyboard_flags(), 0, "the program's pop");
}

/// Two redraws of a pane whose closing line names a flag stack: the host and
/// the shadow hold it once, and the program's pop leaves the entry beneath.
#[test]
fn a_redraw_gives_the_host_the_named_keyboard_stack_once() {
    for (tag, line, stack, flags) in [
        ("kbd-stack", "kbdstack=0,1 kbd=5 mok=0", &[0u16, 1][..], 5),
        ("kbd-stack0", "kbdstack=1 kbd=0 mok=0", &[1][..], 0),
    ] {
        let reply = format!("screen\0{line}");
        let (_rx, mut session) =
            scripted_passthrough(tag, &[("refresh-client -t %0", reply.as_str())]);
        let _ = HOST_BYTES.take();
        let mut host = par_term_emu_core::terminal::Terminal::new(80, 24);
        for _ in 0..2 {
            session.redraw_at_grid((80, 24), true);
        }
        host.process(&HOST_BYTES.take());
        for term in [&host, session.emulator.terminal()] {
            assert_eq!(term.keyboard_flags(), flags, "{line}");
            assert_eq!(term.keyboard_stack(), stack, "{line}: pushed once");
        }
        pane_output(&mut session, b"\x1b[<u");
        host.process(&HOST_BYTES.take());
        for term in [&host, session.emulator.terminal()] {
            assert_eq!(term.keyboard_flags(), 1, "{line}: the entry beneath");
        }
    }
}

#[test]
fn a_redraw_gives_the_host_the_main_screens_keyboard_state_once() {
    keyboard_across_redraws("kbd-first", "kbd=0 mok=0 kbdmain=0,5", b"");
}

/// A client that saw the program push and then take the alternate screen
/// keeps what it has when the replay names no pair.
#[test]
fn a_redraw_without_the_token_keeps_the_main_screens_keyboard_state() {
    keyboard_across_redraws("kbd-kept", "kbd=0 mok=0", b"\x1b[>5u\x1b[?1049h");
}
