//! Pane resize reflow in lockstep with the daemon (ENH-045, card
//! 01a22d75).
//!
//! A daemon started with `xterm-resize-reflow` reflows its pane grids the
//! xterm.js way and says so on the pane's replay reply (`reflow=1`). The
//! TUI's emulator must resize the same way. The refits here keep the width
//! and change the row count, which is what a chrome row appearing or going
//! away does to every pane. A refit's replay corrects the screen, but the
//! emulator is re-fit first and keeps that result if the replay is refused,
//! and copy mode counts the rows the re-fit moved.

use super::*;

/// A full-screen frame the way a bottom-anchored TUI leaves it: every row
/// labelled, the cursor left on the last row.
fn full_frame(rows: usize) -> String {
    (1..=rows)
        .map(|row| format!("\x1b[{row};1HL{row:02}"))
        .collect()
}

/// The visible rows of a terminal, right-trimmed.
fn screen(term: &Terminal) -> Vec<String> {
    let grid = term.grid();
    (0..grid.rows())
        .map(|row| grid.row_text(row).trim_end().to_string())
        .collect()
}

fn labels(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
    range.map(|row| format!("L{row:02}")).collect()
}

/// The daemon's pane terminal after the frame and the same resizes: it
/// reflows the xterm.js way when the pane runs that mode, and the default
/// way otherwise. This is the grid `capture-pane` reads.
fn daemon_grid(
    content: &str,
    from: (usize, usize),
    resizes: &[(usize, usize)],
    reflow: bool,
) -> Vec<String> {
    let mut term = Terminal::with_scrollback(from.0, from.1, 100);
    term.set_xterm_resize(reflow);
    term.process(content.as_bytes());
    for &(cols, rows) in resizes {
        term.resize(cols, rows);
    }
    screen(&term)
}

/// The fake daemon's reply to the `%1` replay: the 24-row frame, closed
/// with the given flag space beside the `gen=` fence.
fn replay_reply(flags: &str) -> FakeScript {
    FakeScript {
        flag_replies: [(
            "refresh-client -t %1".to_string(),
            (full_frame(24), format!("1 gen=7 {flags}")),
        )]
        .into_iter()
        .collect(),
        ..FakeScript::default()
    }
}

/// Re-fit the panes to a window `rows` high, as a layout install does
/// ahead of the replays it owes.
fn refit(session: &mut WindowSession, rows: u16) {
    let line = two_pane_layout_line(80, rows);
    let layout = line.split(' ').nth(2).expect("layout word");
    session
        .renderer
        .apply_layout(parse_layout(layout).expect("parses"));
}

/// After a replay whose reply carries `reflow=1`, a refit that shrinks
/// the pane reflows its emulator the way the daemon's pane reflowed: the cursor's row stays and the top line leaves.
#[test]
fn a_reflow_pane_keeps_the_daemon_base_across_an_in_place_shrink() {
    let script = replay_reply("reflow=1");
    let (_rx, mut conn, mut session) = two_pane_session("reflow-shrink", script);
    assert!(session.replay_panes(&mut conn, &[1]), "the replay succeeds");
    assert_eq!(
        screen(session.renderer.emulators[&1].terminal()),
        labels(1..=24)
    );

    refit(&mut session, 23);
    let emulator = session.renderer.emulators[&1].terminal();
    assert_eq!(
        screen(emulator),
        labels(2..=24),
        "the emulator keeps the row the cursor is on"
    );
    assert_eq!(
        screen(emulator),
        daemon_grid(&full_frame(24), (40, 24), &[(40, 23)], true),
        "the emulator sits on the daemon grid's base"
    );
}

/// The same pane grown back by a row: the emulator pulls the line the
/// shrink pushed into history onto the top, as the daemon's pane does,
/// where the default resize adds a blank row at the bottom.
#[test]
fn a_reflow_pane_grows_back_onto_its_history_line() {
    let script = replay_reply("reflow=1");
    let (_rx, mut conn, mut session) = two_pane_session("reflow-grow", script);
    assert!(session.replay_panes(&mut conn, &[1]), "the replay succeeds");
    refit(&mut session, 23);

    refit(&mut session, 24);
    let emulator = session.renderer.emulators[&1].terminal();
    assert_eq!(
        screen(emulator),
        labels(1..=24),
        "the history line returns to the top"
    );
    assert_eq!(
        screen(emulator),
        daemon_grid(&full_frame(24), (40, 24), &[(40, 23), (40, 24)], true),
        "the emulator sits on the daemon grid's base"
    );
    assert_ne!(
        screen(emulator),
        daemon_grid(&full_frame(24), (40, 24), &[(40, 23), (40, 24)], false),
        "the default resize leaves a blank bottom row instead"
    );
}

/// A reply without the flag (a default-reflow pane, or a daemon older
/// than the flag) leaves the emulator resizing the default way; the
/// replay itself still lands and the fence still applies.
#[test]
fn an_unflagged_replay_leaves_the_emulator_in_the_default_mode() {
    let script = replay_reply("");
    let (_rx, mut conn, mut session) = two_pane_session("reflow-unflagged", script);
    assert!(
        session.replay_panes(&mut conn, &[1]),
        "the unflagged replay"
    );
    assert_eq!(
        screen(session.renderer.emulators[&1].terminal()),
        labels(1..=24)
    );
    assert!(
        !session.renderer.emulators[&1].terminal().xterm_resize(),
        "the emulator keeps the default mode"
    );
    assert!(
        !session.renderer.emulators[&2].terminal().xterm_resize(),
        "a pane never replayed stays default"
    );
    assert_eq!(session.output_fences[&1], 7, "the fence still applies");

    refit(&mut session, 23);
    assert_eq!(
        screen(session.renderer.emulators[&1].terminal()),
        labels(2..=24),
        "the default resize keeps the cursor's row too"
    );
}

/// The mode is the replay's to decide, per pane: a later unflagged reply
/// returns the emulator to the default mode, and panes are independent.
#[test]
fn each_replay_decides_its_panes_mode() {
    let (_rx, _conn, mut session) = two_pane_session("reflow-per-pane", FakeScript::default());
    session.renderer.set_pane_resize_reflow(1, true);
    session.renderer.set_pane_resize_reflow(2, true);
    assert!(session.renderer.emulators[&1].terminal().xterm_resize());
    assert!(session.renderer.emulators[&2].terminal().xterm_resize());
    session.renderer.set_pane_resize_reflow(2, false);
    assert!(session.renderer.emulators[&1].terminal().xterm_resize());
    assert!(!session.renderer.emulators[&2].terminal().xterm_resize());
}

/// A respawned pane keeps its mode: `reset_pane` hands it a fresh
/// emulator, and the next resize must still follow the daemon's.
#[test]
fn reset_pane_keeps_the_panes_reflow_mode() {
    let (rx, mut conn, mut session) = two_pane_session("reflow-reset", replay_reply("reflow=1"));
    assert!(session.replay_panes(&mut conn, &[1]), "the flagged replay");
    drained(&rx);
    session.renderer.reset_pane(1);
    assert!(
        session.renderer.emulators[&1].terminal().xterm_resize(),
        "the fresh emulator keeps the pane's mode"
    );
}

/// A replay rebuilds a mirror the client may never have had (a window
/// switch, a new attach): the reply's `kbd=`/`mok=` say what the pane asked
/// for.
#[test]
fn a_replay_takes_the_panes_keyboard_state_from_the_reply() {
    let script = replay_reply("kbd=1 mok=2");
    let (_rx, mut conn, mut session) = two_pane_session("replay-keys", script);
    assert!(session.replay_panes(&mut conn, &[1]), "the replay succeeds");
    let mirror = session.renderer.emulators[&1].terminal();
    assert_eq!(
        (mirror.keyboard_flags(), mirror.modify_other_keys_mode()),
        (1, 2)
    );
}
