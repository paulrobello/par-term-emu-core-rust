//! A resize and the output around it reach a client in either order, and
//! the two orders end differently, so a resized pane is replayed.

use super::*;
use par_term_emu_core::terminal::Terminal;
use par_term_emu_core::tmux_control::TmuxNotification;

/// The crossing chunk's stamp; the replay covers it.
const CROSSING: u64 = 10;

/// Where the crossing chunk lands relative to the layout change and the
/// replay.
#[derive(Debug, Clone, Copy)]
enum Arrives {
    BeforeLayout,
    BeforeInstall,
    AfterReplay,
}

fn numbered(rows: usize) -> Vec<u8> {
    let lines: Vec<String> = (0..rows).map(|row| format!("row {row:02}")).collect();
    format!("\x1b[?1049h\x1b[H{}", lines.join("\r\n")).into_bytes()
}

fn layout_event(cols: u16, rows: u16) -> TmuxNotification {
    let line = two_pane_layout_line(cols, rows);
    let layout = line.split(' ').nth(2).expect("layout word").to_string();
    TmuxNotification::LayoutChange {
        window_id: "@0".to_string(),
        window_layout: layout.clone(),
        window_visible_layout: layout,
        window_raw_flags: "*".to_string(),
    }
}

fn output(data: &[u8], generation: u64) -> TmuxNotification {
    TmuxNotification::Output {
        pane_id: "%1".to_string(),
        data: data.to_vec(),
        generation: Some(generation),
    }
}

fn screen(term: &Terminal) -> (String, (usize, usize)) {
    (term.content(), (term.cursor().col, term.cursor().row))
}

/// The daemon resizes pane %1 to `cols` x `rows` of the window and then
/// applies `chunk`; the client gets the chunk at `arrives`.
fn crossing(tag: &str, cols: u16, rows: u16, chunk: &[u8], arrives: Arrives) {
    let seed = numbered(24);
    let mut daemon = Terminal::new(40, 24);
    daemon.process(&seed);
    daemon.resize(usize::from(cols / 2), usize::from(rows));
    daemon.process(chunk);
    let mut gen_replies = std::collections::HashMap::new();
    gen_replies.insert(
        "refresh-client -t %1".to_string(),
        (daemon.export_screen_restore_sequence(), CROSSING),
    );
    let (_rx, mut conn, mut session) = two_pane_session(
        tag,
        FakeScript {
            gen_replies,
            ..FakeScript::default()
        },
    );
    session.renderer.feed_output(1, &seed);
    let sink = &mut RecordingSink::default();

    if let Arrives::BeforeLayout = arrives {
        session.handle_event(output(chunk, CROSSING));
    }
    session.handle_event(layout_event(cols, rows));
    if let Arrives::BeforeInstall = arrives {
        session.handle_event(output(chunk, CROSSING));
    }
    session.apply_pending(&mut conn, sink).expect("apply");
    if let Arrives::AfterReplay = arrives {
        session.handle_event(output(chunk, CROSSING));
    }
    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(screen(mirror), screen(&daemon), "{arrives:?}");

    daemon.process(b"\x1b[2;3Hlater");
    session.handle_event(output(b"\x1b[2;3Hlater", CROSSING + 1));
    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(screen(mirror), screen(&daemon), "{arrives:?}, then more");
}

fn every_order(tag: &str, cols: u16, rows: u16, chunk: &[u8]) {
    for (at, arrives) in [
        Arrives::BeforeLayout,
        Arrives::BeforeInstall,
        Arrives::AfterReplay,
    ]
    .into_iter()
    .enumerate()
    {
        crossing(&format!("{tag}{at}"), cols, rows, chunk, arrives);
    }
}

#[test]
fn a_height_shrink_matches_the_daemon_whenever_the_output_arrives() {
    every_order("shrink", 80, 20, b"\x1b[HX");
}

#[test]
fn a_height_grow_matches_the_daemon_whenever_the_output_arrives() {
    every_order("grow", 80, 28, b"\x1b[999;1H\nZ");
}

#[test]
fn a_narrower_pane_matches_the_daemon_whenever_the_output_arrives() {
    every_order("narrow", 60, 24, b"\x1b[1;35HW");
}

#[test]
fn a_wider_pane_matches_the_daemon_whenever_the_output_arrives() {
    every_order("widen", 100, 24, b"\x1b[1;999HW");
}

#[test]
fn only_the_pane_that_changed_size_is_replayed() {
    let (rx, mut conn, mut session) = two_pane_session("refit-one", FakeScript::default());
    session.pending.layout =
        Some(parse_layout("0000,80x24,0,0{40x20,0,0,1,40x24,40,0,2}").expect("parses"));
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    assert_eq!(replay_lines(&drained(&rx)), ["refresh-client -t %1"]);
}

#[test]
fn a_burst_of_layout_changes_replays_each_pane_once() {
    let (rx, mut conn, mut session) = two_pane_session("refit-burst", FakeScript::default());
    for rows in [23, 22, 21, 20] {
        session.handle_event(layout_event(80, rows));
    }
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    assert_eq!(
        replay_lines(&drained(&rx)),
        ["refresh-client -t %1", "refresh-client -t %2"]
    );
}

/// The layout is back where it started, but output in between was produced
/// for the smaller pane.
#[test]
fn a_layout_left_again_within_one_burst_still_replays() {
    let (rx, mut conn, mut session) = two_pane_session("refit-aba", FakeScript::default());
    session.handle_event(layout_event(80, 20));
    session.handle_event(layout_event(80, 24));
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    assert_eq!(
        replay_lines(&drained(&rx)),
        ["refresh-client -t %1", "refresh-client -t %2"]
    );
    assert_eq!(
        session.renderer.emulators[&1].terminal().size(),
        (40, 24),
        "the newest layout is the one installed"
    );
}

/// A chrome change re-fits the emulators ahead of the size report, and the
/// daemon may answer with no layout change.
#[test]
fn a_chrome_refit_replays_the_panes_it_resized() {
    let replies = std::collections::HashMap::from([(
        "list-commands".to_string(),
        "list-commands\nfeatures replay-held-state\nrefresh-client chrome\n".to_string(),
    )]);
    let (rx, mut conn, mut session) = two_pane_session(
        "refit-chrome",
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.renderer.set_reserved_chrome(true);
    session
        .resize_to(&mut conn, 80, 25, &mut RecordingSink::default())
        .expect("first report");
    drained(&rx);
    session.set_pane_gaps(1);
    session
        .resize_to(&mut conn, 80, 25, &mut RecordingSink::default())
        .expect("resize");
    assert_eq!(
        replay_lines(&drained(&rx)),
        ["refresh-client -t %1", "refresh-client -t %2"]
    );
}

#[test]
fn copy_mode_stays_on_its_line_across_a_shrink() {
    let mut daemon = Terminal::new(40, 24);
    let seed: Vec<u8> = (0..30)
        .flat_map(|row| format!("row {row:02}\r\n").into_bytes())
        .collect();
    daemon.process(&seed);
    let history = daemon.active_grid().scrollback_len();
    let before = daemon.cursor().row;
    daemon.resize(40, 20);
    let mut gen_replies = std::collections::HashMap::new();
    gen_replies.insert(
        "refresh-client -t %1".to_string(),
        (daemon.export_screen_restore_sequence(), CROSSING),
    );
    let (_rx, mut conn, mut session) = two_pane_session(
        "refit-copy",
        FakeScript {
            gen_replies,
            ..FakeScript::default()
        },
    );
    session.renderer.feed_output(1, &seed);
    session.enter_copy_mode();
    let line = |session: &mut WindowSession| {
        session
            .modals
            .with_copy_state(|s| (s.cursor_absolute_line, s.scrollback_len))
            .expect("copy mode")
    };
    assert_eq!(line(&mut session), (history + before, history));
    let under = session.copy_line_text(history + before);
    session.handle_event(layout_event(80, 20));
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    let pushed = daemon.active_grid().scrollback_len() - history;
    assert!(pushed > 0);
    assert_eq!(line(&mut session), (history + before, history));
    assert_eq!(session.copy_line_text(history + before), under);
}

/// A replay carries no images; the pane keeps the ones it was showing,
/// moved with the lines the shrink moved.
#[test]
fn an_image_survives_the_replay_a_resize_causes() {
    let mut content = vec![b'\n'; 23];
    content.extend_from_slice(b"\x1b[11;1H\x1bPq#0;2;100;0;0#0~~~~-~~~~\x1b\\\x1b[24;1H");
    let mut reference = Terminal::new(40, 24);
    reference.process(&content);
    let before = reference.all_graphics()[0].position;
    reference.resize(40, 20);
    let moved = reference.all_graphics()[0].position;
    assert_ne!(before, moved, "the shrink moves the image");

    let (_rx, mut conn, mut session) = two_pane_session("refit-image", FakeScript::default());
    session.renderer.feed_output(1, &content);
    session.handle_event(layout_event(80, 20));
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    let images: Vec<_> = session.renderer.emulators[&1]
        .terminal()
        .all_graphics()
        .iter()
        .map(|g| g.position)
        .collect();
    assert_eq!(images, [moved]);
}

/// The host-resize path, with the crossing chunk on each side of the
/// layout line its size report brings back.
#[test]
fn a_host_resize_matches_the_daemon_whichever_side_of_the_layout_the_output_is() {
    for (tag, before) in [("host-before", true), ("host-after", false)] {
        let seed = numbered(24);
        let mut daemon = Terminal::new(40, 24);
        daemon.process(&seed);
        daemon.resize(40, 20);
        daemon.process(b"\x1b[HX");
        let chunk = format!("%output %1 gen={CROSSING} \\033[HX");
        let layout = two_pane_layout_line(80, 20);
        let note = if before {
            format!("{chunk}\n{layout}")
        } else {
            format!("{layout}\n{chunk}")
        };
        let (_rx, mut conn, mut session) = two_pane_session(
            tag,
            FakeScript {
                notify: [("refresh-client -t %1 -C 80x20".to_string(), note)]
                    .into_iter()
                    .collect(),
                gen_replies: [(
                    "refresh-client -t %1".to_string(),
                    (daemon.export_screen_restore_sequence(), CROSSING),
                )]
                .into_iter()
                .collect(),
                ..FakeScript::default()
            },
        );
        session.renderer.feed_output(1, &seed);
        session
            .resize_to(&mut conn, 80, 20, &mut RecordingSink::default())
            .expect("resize");
        let mirror = session.renderer.emulators[&1].terminal();
        assert_eq!(screen(mirror), screen(&daemon), "{tag}");
    }
}

/// Two layout lines answer one size report: the second is the daemon's
/// geometry, and the first still resized the panes for a while.
#[test]
fn a_host_resize_installs_the_newest_layout_and_replays() {
    let note = format!(
        "{}\n{}",
        two_pane_layout_line(80, 20),
        two_pane_layout_line(80, 24)
    );
    let (rx, mut conn, mut session) = two_pane_session(
        "host-two-layouts",
        FakeScript {
            notify: [("refresh-client -t %1 -C 80x24".to_string(), note)]
                .into_iter()
                .collect(),
            ..FakeScript::default()
        },
    );
    session
        .resize_to(&mut conn, 80, 24, &mut RecordingSink::default())
        .expect("resize");
    assert_eq!(session.renderer.emulators[&1].terminal().size(), (40, 24));
    assert_eq!(
        replay_lines(&drained(&rx)),
        ["refresh-client -t %1", "refresh-client -t %2"]
    );
}

/// A replay carries no keyboard reporting, so the mirror of the same process
/// keeps what the pane asked for, and keys keep encoding the way it wants.
#[test]
fn the_panes_keyboard_reporting_survives_a_refit_replay() {
    use par_term_emu_core::keyboard::{encode_key, modifiers, TermKey, TermKeyEvent};
    let mut daemon = Terminal::new(20, 20);
    daemon.process(&numbered(20));
    let mut gen_replies = std::collections::HashMap::new();
    for pane in ["%1", "%2"] {
        gen_replies.insert(
            format!("refresh-client -t {pane}"),
            (daemon.export_screen_restore_sequence(), CROSSING),
        );
    }
    let (_rx, mut conn, mut session) = two_pane_session(
        "refit-keys",
        FakeScript {
            gen_replies,
            ..FakeScript::default()
        },
    );
    session.renderer.feed_output(1, &numbered(24));
    session.renderer.feed_output(1, b"\x1b[>1u\x1b[>4;2m");
    session.handle_event(layout_event(80, 20));
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");

    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(mirror.keyboard_flags(), 1);
    assert_eq!(mirror.modify_other_keys_mode(), 2);
    let shift_enter = TermKeyEvent::functional(TermKey::Enter, modifiers::SHIFT);
    assert_eq!(encode_key(&shift_enter, mirror), b"\x1b[13;2u");

    // The application's own pop still turns the flags off.
    session.handle_event(output(b"\x1b[<u", CROSSING + 1));
    assert_eq!(
        session.renderer.emulators[&1].terminal().keyboard_flags(),
        0
    );

    // A respawned pane starts with none.
    session.renderer.feed_output(1, b"\x1b[>1u\x1b[>4;2m");
    session.handle_event(TmuxNotification::PaneRespawned {
        pane_id: "%1".to_string(),
    });
    session
        .apply_pending(&mut conn, &mut RecordingSink::default())
        .expect("apply");
    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(mirror.keyboard_flags(), 0);
    assert_eq!(mirror.modify_other_keys_mode(), 0);
}

/// The stack a replay's closing line names reaches the pane's mirror, so the
/// program's pop leaves the entry beneath.
#[test]
fn a_tiled_panes_replay_keeps_the_keyboard_stack_it_names() {
    let mut script = FakeScript::default();
    script.flag_replies.insert(
        "refresh-client -t %1".to_string(),
        (
            "screen".to_string(),
            "1 gen=10 kbdstack=1 kbd=5 mok=0".to_string(),
        ),
    );
    let (_rx, mut conn, mut session) = two_pane_session("replay-stack", script);
    session.replay_panes(&mut conn, &[1]);
    session.handle_event(output(b"\x1b[<u", CROSSING + 1));
    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(mirror.keyboard_flags(), 1);
}

/// r3-mirror-08: a daemon that takes a history limit is asked for no more
/// lines than the pane's mirror keeps, on the size report and the re-seed.
#[test]
fn replay_requests_carry_the_mirrors_history_limit() {
    for (features, limit) in [("", ""), (" history", " -H 10000")] {
        let mut script = FakeScript::default();
        script.replies.insert(
            "list-commands".to_string(),
            format!("refresh-client{features}\nfeatures replay-held-state\n"),
        );
        let (rx, mut conn, mut session) = two_pane_session("replay-limit", script);
        session.replay_panes(&mut conn, &[1]);
        assert_eq!(
            wait_recorded(&rx, "refresh-client"),
            format!("refresh-client -t %1{limit}")
        );
        let report = session.size_report(&conn, "%1");
        assert!(report.ends_with(limit), "{report}");
        assert_eq!(report.contains(" -H "), !limit.is_empty(), "{report}");
    }
}

/// Sixty numbered lines, every other one wrapping in a 40-column pane.
fn wrapped_history() -> Vec<u8> {
    let lines: Vec<String> = (0..60)
        .map(|i| format!("L{i:03} {}", "x".repeat(if i % 2 == 1 { 50 } else { 5 })))
        .collect();
    lines.join("\r\n").into_bytes()
}

/// A session whose pane %1 holds [`wrapped_history`] and whose daemon
/// replays it at `cols / 2` columns.
fn rewidthed(tag: &str, cols: u16) -> (crate::mux::attach::conn::AttachConn, WindowSession) {
    let seed = wrapped_history();
    let mut daemon = Terminal::new(40, 24);
    daemon.process(&seed);
    daemon.resize(usize::from(cols / 2), 24);
    let mut gen_replies = std::collections::HashMap::new();
    gen_replies.insert(
        "refresh-client -t %1".to_string(),
        (daemon.export_screen_restore_sequence(), CROSSING),
    );
    let (_rx, conn, mut session) = two_pane_session(
        tag,
        FakeScript {
            gen_replies,
            ..FakeScript::default()
        },
    );
    session.renderer.feed_output(1, &seed);
    session.renderer.focus(1);
    (conn, session)
}

fn rewidth(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    cols: u16,
) {
    session.handle_event(layout_event(cols, 24));
    session
        .apply_pending(conn, &mut RecordingSink::default())
        .expect("apply");
    assert_eq!(
        session.renderer.pane_terminal(1).expect("pane").size().0,
        usize::from(cols / 2)
    );
}

/// The label of the logical line absolute line `line` belongs to.
fn label(session: &WindowSession, line: usize) -> String {
    (0..=line)
        .rev()
        .map(|l| session.copy_line_text(l))
        .find(|text| text.starts_with('L'))
        .map(|text| text[..4].to_string())
        .unwrap_or_default()
}

/// r6-attach-09: a width change rewraps the history, and the copy cursor,
/// the selection anchor, a mark and the search matches keep to their text.
#[test]
fn copy_positions_keep_their_text_across_a_width_change() {
    for cols in [40, 160] {
        let (mut conn, mut session) = rewidthed("cm-rewidth", cols);
        chord(&mut session, &mut conn, b'[');
        session.route_plain(b"/L01\r", &mut conn);
        // The mark on L020's second character, the anchor on L034's third,
        // the cursor three lines further down.
        session.route_plain(b"?L020\rlma", &mut conn);
        session.route_plain(b"/L034\rllv", &mut conn);
        session.route_plain(b"/L037\rl", &mut conn);
        session.route_plain(b"/L01\r", &mut conn);
        let cursor = session.copy_state().cursor_absolute_line;
        let before = label(&session, cursor);
        let matches = session.modals.scroll_matches.len();

        rewidth(&mut session, &mut conn, cols);

        let state = session.copy_state();
        let at = |line: usize, col: usize| {
            let text = session.copy_line_text(line);
            (label(&session, line), text.chars().nth(col))
        };
        assert_eq!(
            label(&session, state.cursor_absolute_line),
            before,
            "{cols}"
        );
        let (line, col) = state.selection_anchor.expect("anchor");
        assert_eq!(at(line, col), ("L034".to_string(), Some('3')), "{cols}");
        let mark = state.marks[&'a'];
        assert_eq!(
            at(mark.absolute_line, mark.col),
            ("L020".to_string(), Some('0')),
            "{cols}"
        );
        assert_eq!(session.modals.scroll_matches.len(), matches, "{cols}");
        for &(line, col) in &session.modals.scroll_matches {
            let text = session.copy_line_text(line);
            assert!(
                text.chars()
                    .skip(col)
                    .collect::<String>()
                    .starts_with("L01"),
                "{cols}"
            );
        }
    }
}

/// The label of the first row of pane %1 that starts a line: the top row may
/// continue one.
fn top_label(session: &mut WindowSession) -> String {
    session.renderer.render_frame();
    let rect = session.renderer.pane_rect(1).expect("pane 1");
    (rect.y..rect.y + rect.height)
        .map(|y| {
            (rect.x..rect.x + 4)
                .map(|x| session.renderer.frames.buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .find(|row| row.starts_with('L'))
        .expect("a labelled row")
}

/// r6-attach-09: a view held with the wheel keeps its top line.
#[test]
fn a_held_view_keeps_its_text_across_a_width_change() {
    for cols in [40, 160] {
        let (mut conn, mut session) = rewidthed("held-rewidth", cols);
        let rect = session.renderer.pane_rect(1).expect("pane 1");
        assert!(session.renderer.wheel_scroll(rect.x + 1, rect.y + 1, 30));
        let before = top_label(&mut session);

        rewidth(&mut session, &mut conn, cols);

        assert_eq!(top_label(&mut session), before, "{cols}");
    }
}

/// A session whose pane %1 holds [`wrapped_history`] and whose daemon
/// replays `daemon` after the pane narrows.
fn replaying(
    tag: &str,
    daemon: &Terminal,
) -> (crate::mux::attach::conn::AttachConn, WindowSession) {
    let mut gen_replies = std::collections::HashMap::new();
    gen_replies.insert(
        "refresh-client -t %1".to_string(),
        (daemon.export_screen_restore_sequence(), CROSSING),
    );
    let (_rx, conn, mut session) = two_pane_session(
        tag,
        FakeScript {
            gen_replies,
            ..FakeScript::default()
        },
    );
    session.renderer.feed_output(1, &wrapped_history());
    session.renderer.focus(1);
    (conn, session)
}

/// r6-attach-09: a wheel-held view keeps its top line when the width changes
/// while a program is on the alternate screen.
#[test]
fn a_held_view_survives_a_width_change_on_the_alternate_screen() {
    let mut daemon = Terminal::new(40, 24);
    daemon.process(&wrapped_history());
    daemon.process(b"\x1b[?1049h\x1b[Hfull screen");
    daemon.resize(20, 24);
    let (mut conn, mut session) = replaying("held-alt", &daemon);
    let rect = session.renderer.pane_rect(1).expect("pane 1");
    assert!(session.renderer.wheel_scroll(rect.x + 1, rect.y + 1, 30));
    let before = top_label(&mut session);
    session.feed_pane("%1", b"\x1b[?1049h\x1b[Hfull screen", None);

    rewidth(&mut session, &mut conn, 40);
    session.feed_pane("%1", b"\x1b[?1049l", None);

    assert_eq!(top_label(&mut session), before);
}

/// r6-attach-09: a replay that carries another history drops the selection,
/// the marks and the matches, and leaves the cursor in range.
#[test]
fn another_history_drops_the_selection_marks_and_matches() {
    let lines: Vec<String> = (0..30)
        .map(|i| format!("Q{i:03} {}", "y".repeat(5)))
        .collect();
    let mut daemon = Terminal::new(20, 24);
    daemon.process(lines.join("\r\n").as_bytes());
    let (mut conn, mut session) = replaying("cm-other", &daemon);
    chord(&mut session, &mut conn, b'[');
    session.route_plain(b"/L01\rmav", &mut conn);
    session.route_plain(b"j", &mut conn);
    assert!(!session.modals.scroll_matches.is_empty());

    rewidth(&mut session, &mut conn, 40);

    let state = session.copy_state();
    assert_eq!(state.visual_mode, super::copy_mode::VisualMode::None);
    assert_eq!(state.selection_anchor, None);
    assert!(state.marks.is_empty());
    assert!(state.cursor_absolute_line < state.total_lines());
    assert!(session.modals.scroll_matches.is_empty());
    assert_eq!(session.modals.scroll_match_ix, 0);
}

/// r7-attach-09: a history cleared along with a width change costs what was
/// in it, and nothing on the frozen screen.
#[test]
fn a_cleared_history_and_a_new_width_keep_the_screen_positions() {
    for anchor_saved in [false, true] {
        let mut daemon = Terminal::new(40, 24);
        daemon.process(&wrapped_history());
        daemon.process(b"\x1b[3J");
        daemon.resize(20, 24);
        let (mut conn, mut session) = replaying("cm-cleared-width", &daemon);
        chord(&mut session, &mut conn, b'[');
        session.modals.copy_mode_auto_exit = false;
        // Mark `a` in the saved lines, `b` and a match on the screen.
        session.route_plain(b"ggmaGkmb", &mut conn);
        if anchor_saved {
            session.route_plain(b"ggVG", &mut conn);
        } else {
            session.route_plain(b"V", &mut conn);
        }
        let before = session.copy_state();
        let entry = before.scrollback_len;
        let row = before.cursor_absolute_line - entry;
        let marked = before.marks[&'b'].absolute_line - entry;
        let word = before.live_rows[marked]
            .text()
            .split_whitespace()
            .next()
            .expect("a word on the marked row")
            .to_string();
        session.route_plain(format!("/{word}\r").as_bytes(), &mut conn);
        let saved = session
            .modals
            .scroll_matches
            .iter()
            .filter(|at| at.0 < entry)
            .count();
        let screen = session.modals.scroll_matches.len() - saved;
        assert!(screen > 0, "a match on the screen");

        rewidth(&mut session, &mut conn, 20);

        let state = session.copy_state();
        assert_eq!(state.scrollback_len, 0, "{anchor_saved}");
        assert!(!state.marks.contains_key(&'a'));
        assert_eq!(state.marks[&'b'].absolute_line, marked);
        assert_eq!(state.selection_anchor.is_none(), anchor_saved);
        assert_eq!(
            state.visual_mode == super::copy_mode::VisualMode::None,
            anchor_saved
        );
        if !anchor_saved {
            assert_eq!(state.selection_anchor.map(|at| at.0), Some(row));
        }
        assert_eq!(session.modals.scroll_matches.len(), screen);
    }
}
