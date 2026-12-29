//! The styled ANSI exporters carry cell borders out of a terminal (card 5).
//! Replayed into a fresh terminal with the protocol enabled, every cell's
//! border set comes back on screen and in the scrollback; a terminal without
//! borders exports the bytes the border-free grid functions produce; and no
//! export leaves a pen behind for later output.

use crate::cell::Cell;
use crate::cell_borders::{BorderJoints, BorderOutside, BorderSegments, BorderSet, BorderStroke};
use crate::terminal::{ExportFormat, Terminal};

/// `ESC P 1 + b cell-border;`: where every border DCS starts.
fn opener() -> String {
    format!("{}P1+bcell-border;", 0x1b as char)
}

/// One border DCS, framed, from character codes so the fixture does not
/// depend on the encoder's constants.
fn dcs(payload: &str) -> String {
    format!("{}{payload}{}{}", opener(), 0x1b as char, 0x5c as char)
}

/// `ESC [ <params> <final>`: an SGR run or a cursor address.
fn esc_seq(params: &str, final_byte: char) -> String {
    format!("{}[{params}{final_byte}", 0x1b as char)
}

fn enabled(cols: usize, rows: usize, scrollback: usize) -> Terminal {
    let mut term = Terminal::with_scrollback(cols, rows, scrollback);
    term.set_cell_borders(true);
    term
}

fn screen_cell(t: &Terminal, col: usize, row: usize) -> &Cell {
    t.active_grid().get(col, row).expect("on screen")
}

fn borders_at(t: &Terminal, col: usize, row: usize) -> BorderSet {
    t.border_store().get(screen_cell(t, col, row).border_id())
}

fn scrollback_cell(t: &Terminal, col: usize, line: usize) -> &Cell {
    &t.grid().scrollback_line(line).expect("in scrollback")[col]
}

/// Every shape the exporters must carry, on a 20x5 screen with three lines
/// of scrollback: a pen-printed line that scrolled off, a styled line under
/// two pens, bordered blanks from a rectangle under the empty pen, a rounded
/// joint with an outside colour and a radius, a radius followed by the
/// default radius (the lossy transition), and wide characters printed with
/// the whole outline.
fn bordered_terminal() -> Terminal {
    let mut t = enabled(20, 5, 100);
    let (top, mid, hot) = (
        dcs("pen;3;16;ff0010;1;1"),
        dcs("pen;768;8;p2;0;0"),
        dcs("pen;3;16;ff0010;1;1;priority=1"),
    );
    let clear = dcs("pen-clear;4095");
    t.process(format!("{top}history{clear} tail\r\n").as_bytes());
    t.process(
        format!(
            "{}{mid}styled{clear}{hot}prio{}\r\n",
            esc_seq("0;1;31", 'm'),
            esc_seq("0", 'm')
        )
        .as_bytes(),
    );
    t.process(b"plain\r\n");
    // Rows 0-2 scroll off; the cursor stays on the bottom row.
    t.process(format!("{}\n\n\n", esc_seq("5;1", 'H')).as_bytes());
    // Bordered blanks: a right edge on a 2x4 rectangle under the empty pen,
    // its first cell rounded over an outside colour with a radius.
    t.process(esc_seq("1;1", 'H').as_bytes());
    t.process(dcs("set;12;4;p3;0;1;2;4").as_bytes());
    t.process(dcs("round;15;1;1;outside=1a2b3c;radius=96").as_bytes());
    // The lossy pair: a top edge on (0,2) and (1,2), rounded with a radius
    // on the first and with the default radius on the second.
    t.process(esc_seq("3;1", 'H').as_bytes());
    t.process(dcs("set;3;16;fg;1;0;1;2").as_bytes());
    t.process(dcs("round;1;1;1;radius=96").as_bytes());
    t.process(esc_seq("3;2", 'H').as_bytes());
    t.process(dcs("round;1;1;1").as_bytes());
    // Two wide characters printed with the whole outline, every corner
    // rounded, then plain text under the empty pen.
    t.process(esc_seq("4;1", 'H').as_bytes());
    t.process(dcs("pen;255;16;fg;1;1").as_bytes());
    t.process(dcs("pen-round;15").as_bytes());
    t.process("日本".as_bytes());
    t.process(clear.as_bytes());
    t.process(dcs("pen-square;255").as_bytes());
    t.process(b"after");
    t
}

/// The fixture shows every shape it claims to.
#[test]
fn the_fixture_carries_every_shape() {
    let t = bordered_terminal();
    assert_eq!(t.grid().scrollback_len(), 3);
    let first = scrollback_cell(&t, 0, 0);
    assert_eq!(first.c(), 'h');
    assert!(!t.border_store().get(first.border_id()).is_empty());
    assert_eq!(
        t.border_store().get(scrollback_cell(&t, 8, 0).border_id()),
        BorderSet::EMPTY
    );
    let styled = scrollback_cell(&t, 0, 1);
    assert!(styled.flags().bold());
    assert!(!t.border_store().get(styled.border_id()).is_empty());
    assert!(!t
        .border_store()
        .get(scrollback_cell(&t, 6, 1).border_id())
        .is_empty());

    let corner = borders_at(&t, 0, 0);
    assert_eq!(corner.joints, BorderJoints::CORNERS);
    assert_eq!(corner.outside, BorderOutside::Rgb(0x1a_2b3c));
    assert_eq!(corner.radius, 96);
    assert_eq!(borders_at(&t, 0, 2).radius, 96);
    assert_eq!(borders_at(&t, 1, 2).radius, 0);
    assert_eq!(borders_at(&t, 1, 2).joints, BorderJoints::CORNER_TOP_LEFT);

    assert_eq!(screen_cell(&t, 0, 3).c(), '日');
    assert!(screen_cell(&t, 0, 3).flags().wide_char());
    assert!(screen_cell(&t, 1, 3).flags().wide_char_spacer());
    let base = borders_at(&t, 0, 3);
    let spacer = borders_at(&t, 1, 3);
    assert!(base.stroke(BorderSegments::LEFT_TOP).width > 0);
    assert!(base.stroke(BorderSegments::RIGHT_TOP).width == 0);
    assert!(spacer.stroke(BorderSegments::RIGHT_TOP).width > 0);
    assert!(spacer.stroke(BorderSegments::LEFT_TOP).width == 0);
    assert_eq!(borders_at(&t, 4, 3), BorderSet::EMPTY);
    assert_eq!(screen_cell(&t, 4, 3).c(), 'a');
}

fn assert_same_screen_borders(source: &Terminal, replayed: &Terminal) {
    let (cols, rows) = source.size();
    assert_eq!(replayed.size(), (cols, rows));
    let mut bordered = 0;
    for row in 0..rows {
        for col in 0..cols {
            let (s, r) = (
                screen_cell(source, col, row),
                screen_cell(replayed, col, row),
            );
            assert_eq!(s.c(), r.c(), "({col},{row}) character");
            let (sb, rb) = (borders_at(source, col, row), borders_at(replayed, col, row));
            assert_eq!(sb, rb, "({col},{row}) borders");
            bordered += usize::from(!sb.is_empty());
        }
    }
    assert!(bordered > 0, "the source shows borders");
}

fn assert_same_scrollback_borders(source: &Terminal, replayed: &Terminal) {
    let cols = source.size().0;
    let history = source.grid().scrollback_len();
    assert_eq!(replayed.grid().scrollback_len(), history);
    for line in 0..history {
        for col in 0..cols {
            let (s, r) = (
                scrollback_cell(source, col, line),
                scrollback_cell(replayed, col, line),
            );
            assert_eq!(s.c(), r.c(), "scrollback {line} col {col} character");
            assert_eq!(
                source.border_store().get(s.border_id()),
                replayed.border_store().get(r.border_id()),
                "scrollback {line} col {col} borders"
            );
        }
    }
}

/// The pen is clear at the end of `bytes`: the last SGR 0 comes after the
/// last border DCS, so whatever pen that DCS left (an outside colour and a
/// radius included, which no DCS clears) is gone, and the export ends on it.
fn assert_ends_with_a_clear_pen(bytes: &str) {
    let last_dcs = bytes.rfind(&opener()).expect("a border DCS");
    let reset = esc_seq("0", 'm');
    let last_reset = bytes.rfind(&reset).expect("a trailing SGR 0");
    assert!(last_reset > last_dcs, "{bytes:?}");
    assert!(bytes.ends_with(&reset), "{bytes:?}");
}

#[test]
fn restore_sequence_round_trips_borders_on_screen_and_scrollback() {
    let source = bordered_terminal();
    let bytes = source.export_screen_restore_sequence();
    assert_ends_with_a_clear_pen(&bytes);
    let mut replayed = enabled(20, 5, 100);
    replayed.process(bytes.as_bytes());
    assert_same_screen_borders(&source, &replayed);
    assert_same_scrollback_borders(&source, &replayed);
    assert!(replayed.border_pen().is_empty());
}

fn replay_wide_borders(source: &Terminal) {
    let (cols, rows) = source.size();
    let mut replayed = enabled(cols, rows, 0);
    replayed.process(source.export_screen_restore_sequence().as_bytes());
    assert_same_screen_borders(source, &replayed);
    assert!(replayed.border_pen().is_empty());
}

/// The newline-framed export carries no row address, so the rectangles must
/// land on the right cells from whatever row the lines are replayed on, one
/// row below where a replay from the home row would put them.
fn replay_lines_borders(source: &Terminal) {
    let (cols, rows) = source.size();
    let mut replayed = enabled(cols, rows + 1, 0);
    replayed.process(b"lead\r\n");
    let exported = source.export_visible_screen_styled_lines();
    let lines: Vec<&str> = exported.lines().collect();
    for (row, line) in lines.iter().take(rows).enumerate() {
        replayed.process(line.as_bytes());
        if row + 1 < rows {
            replayed.process(b"\r\n");
        }
    }
    for row in 0..rows {
        for col in 0..cols {
            assert_eq!(
                borders_at(source, col, row),
                borders_at(&replayed, col, row + 1),
                "({col},{row}) borders one row down"
            );
            assert_eq!(
                screen_cell(source, col, row).c(),
                screen_cell(&replayed, col, row + 1).c(),
                "({col},{row}) character one row down"
            );
        }
    }
    assert!(replayed.border_pen().is_empty());
}

#[test]
fn restore_wide_spacer_only_top() {
    let mut source = enabled(8, 2, 0);
    source.process("A日B".as_bytes());
    source.process(esc_seq("1;3", 'H').as_bytes());
    source.process(dcs("set;3;16;ff0000;0;1;1;1").as_bytes());
    assert_eq!(borders_at(&source, 1, 0), BorderSet::EMPTY);
    assert_eq!(
        borders_at(&source, 2, 0)
            .stroke(BorderSegments::TOP_LEFT)
            .width,
        16
    );
    replay_wide_borders(&source);
    replay_lines_borders(&source);
}

#[test]
fn restore_wide_base_only_left_and_top() {
    let mut source = enabled(8, 2, 0);
    source.process("A日B".as_bytes());
    source.process(esc_seq("1;2", 'H').as_bytes());
    source.process(dcs("set;195;16;p2;0;1;1;1").as_bytes());
    assert_eq!(
        borders_at(&source, 1, 0)
            .stroke(BorderSegments::LEFT_TOP)
            .width,
        16
    );
    assert_eq!(borders_at(&source, 2, 0), BorderSet::EMPTY);
    replay_wide_borders(&source);
}

#[test]
fn restore_wide_halves_with_unrelated_sets() {
    let mut source = enabled(8, 2, 0);
    source.process(format!("{}A日", esc_seq("1;6", 'H')).as_bytes());
    source.process(esc_seq("1;7", 'H').as_bytes());
    source.process(dcs("set;15;16;ff0000;1;1;1;1;style=double;priority=9").as_bytes());
    source.process(dcs("round;2;1;1;outside=p4").as_bytes());
    source.process(esc_seq("1;8", 'H').as_bytes());
    source.process(dcs("set;195;8;0000ff;0;0;1;1;style=dotted").as_bytes());
    source.process(dcs("round;1;1;1;radius=96").as_bytes());
    source.process(b"\r\nnext");
    assert_eq!(
        borders_at(&source, 6, 0)
            .stroke(BorderSegments::RIGHT_TOP)
            .width,
        16
    );
    assert_eq!(
        borders_at(&source, 7, 0)
            .stroke(BorderSegments::LEFT_TOP)
            .width,
        8
    );
    replay_wide_borders(&source);
    replay_lines_borders(&source);
}

/// A wide character ending in the last column leaves the wrap pending, so
/// the print cursor rests on the spacer rather than past it: the rectangle
/// moves must start from there and leave it there.
#[test]
fn restore_wide_pair_at_the_right_edge() {
    let mut source = enabled(6, 2, 0);
    source.process(format!("{}日", esc_seq("1;5", 'H')).as_bytes());
    source.process(esc_seq("1;5", 'H').as_bytes());
    source.process(dcs("set;12;16;ff0000;0;1;1;1").as_bytes());
    source.process(esc_seq("1;6", 'H').as_bytes());
    source.process(dcs("set;192;8;0000ff;0;0;1;1").as_bytes());
    assert_eq!(
        borders_at(&source, 4, 0)
            .stroke(BorderSegments::RIGHT_TOP)
            .width,
        16
    );
    assert_eq!(
        borders_at(&source, 5, 0)
            .stroke(BorderSegments::LEFT_TOP)
            .width,
        8
    );
    replay_wide_borders(&source);
    replay_lines_borders(&source);
}

#[test]
fn restore_wide_pen_with_only_right_edge() {
    let mut source = enabled(8, 2, 0);
    source.process(dcs("pen;12;16;fg;1;1").as_bytes());
    source.process("日".as_bytes());
    source.process(dcs("pen-clear;4095").as_bytes());
    source.process(b"after");
    assert_eq!(borders_at(&source, 0, 0), BorderSet::EMPTY);
    assert_ne!(
        borders_at(&source, 1, 0).stroke(BorderSegments::RIGHT_TOP),
        BorderStroke::EMPTY
    );
    replay_wide_borders(&source);
}

#[test]
fn visible_screen_styled_round_trips_borders_and_clears_the_pen() {
    let source = bordered_terminal();
    let bytes = source.export_visible_screen_styled();
    assert_ends_with_a_clear_pen(&bytes);
    let mut replayed = enabled(20, 5, 0);
    replayed.process(bytes.as_bytes());
    assert_same_screen_borders(&source, &replayed);
    // Later output picks up no pen: a fresh write lands unbordered.
    replayed.process(format!("{}z", esc_seq("5;20", 'H')).as_bytes());
    assert_eq!(borders_at(&replayed, 19, 4), BorderSet::EMPTY);
    assert_eq!(screen_cell(&replayed, 19, 4).c(), 'z');
    assert!(replayed.border_pen().is_empty());
}

#[test]
fn styled_lines_and_ansi_scrollback_carry_borders() {
    let source = bordered_terminal();
    let lines: Vec<String> = source
        .export_visible_screen_styled_lines()
        .split('\n')
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 6, "five rows and the trailing empty split");
    let mut replayed = enabled(20, 5, 0);
    for (row, line) in lines.iter().take(5).enumerate() {
        replayed.process(line.as_bytes());
        if row < 4 {
            replayed.process(b"\r\n");
        }
    }
    assert_same_screen_borders(&source, &replayed);
    assert!(replayed.border_pen().is_empty());

    // The ANSI scrollback export is newest-first: replayed top-down it lands
    // the newest line on row 0.
    let scrollback: Vec<String> = source
        .export_scrollback(ExportFormat::Ansi, None)
        .split('\n')
        .map(str::to_string)
        .collect();
    assert_eq!(
        scrollback.len(),
        4,
        "three lines and the trailing empty split"
    );
    let mut replayed = enabled(20, 5, 0);
    for line in &scrollback[..3] {
        replayed.process(line.as_bytes());
        replayed.process(b"\r\n");
    }
    let history = source.grid().scrollback_len();
    for k in 0..history {
        for col in 0..20 {
            let s = scrollback_cell(&source, col, history - 1 - k);
            let r = screen_cell(&replayed, col, k);
            assert_eq!(s.c(), r.c(), "line {k} col {col} character");
            assert_eq!(
                source.border_store().get(s.border_id()),
                replayed.border_store().get(r.border_id()),
                "line {k} col {col} borders"
            );
        }
    }
    assert!(replayed.border_pen().is_empty());
}

#[test]
fn lossy_radius_transition_replays_the_default_radius() {
    let source = bordered_terminal();
    // (0,2) has radius 96 and (1,2) is rounded with the default radius.
    assert_eq!(borders_at(&source, 0, 2).radius, 96);
    assert_eq!(borders_at(&source, 1, 2).radius, 0);
    let bytes = source.export_visible_screen_styled();
    // No DCS clears a radius: the second pen follows an SGR 0 that re-sends
    // the (default) style, and the transition is made from the empty set.
    let re_sent = format!("{}{}", esc_seq("0", 'm'), dcs("pen;3;16;fg;1;0"));
    assert!(bytes.contains(&re_sent), "{bytes:?}");
    let mut replayed = enabled(20, 5, 0);
    replayed.process(bytes.as_bytes());
    assert_eq!(borders_at(&replayed, 1, 2).radius, 0);
    assert_eq!(borders_at(&replayed, 1, 2), borders_at(&source, 1, 2));
    assert_eq!(borders_at(&replayed, 0, 2), borders_at(&source, 0, 2));
}

#[test]
fn a_row_whose_only_content_is_borders_survives() {
    let source = bordered_terminal();
    let row = source.active_grid().row(1).unwrap();
    assert!(row.iter().all(|cell| cell.c() == ' '));
    // The border-free export sends no pen: the row is spaces, since a
    // bordered blank counts as significant.
    assert_eq!(
        source.grid().export_row_styled(row),
        format!("    {}", esc_seq("0", 'm'))
    );
    // The border-aware one carries it.
    let exported = source
        .grid()
        .export_row_styled_with_borders(row, source.border_store());
    assert_eq!(
        exported,
        format!(
            "{}    {}{}",
            dcs("pen;12;4;p3;0;1"),
            dcs("pen-clear;4095"),
            esc_seq("0", 'm')
        )
    );
    let screen = source.export_visible_screen_styled();
    assert!(screen.contains(&esc_seq("2;1", 'H')), "{screen:?}");
    let lines = source.export_visible_screen_styled_lines();
    assert!(
        lines.lines().nth(1).unwrap().contains(&opener()),
        "{lines:?}"
    );

    let mut replayed = enabled(20, 5, 0);
    replayed.process(screen.as_bytes());
    assert_same_screen_borders(&source, &replayed);
}

/// A terminal with the protocol enabled but no borders anywhere exports the
/// bytes the border-free grid functions produce, and the restore sequence
/// keeps its exact shape.
#[test]
fn a_terminal_without_borders_exports_the_border_free_bytes() {
    let mut t = enabled(10, 2, 10);
    t.process(
        format!(
            "{}red{}\r\nplain\r\n{}x",
            esc_seq("31", 'm'),
            esc_seq("0", 'm'),
            esc_seq("2;1", 'H')
        )
        .as_bytes(),
    );
    assert_eq!(t.grid().scrollback_len(), 1);
    assert_eq!(
        t.export_visible_screen_styled(),
        t.grid().export_visible_screen_styled()
    );
    assert_eq!(
        t.export_visible_screen_styled_lines(),
        t.grid().export_visible_screen_styled_lines()
    );
    assert_eq!(
        t.export_scrollback(ExportFormat::Ansi, None),
        t.grid().export_scrollback_styled(None)
    );
    let (sgr, cup) = (
        |params: &str| esc_seq(params, 'm'),
        |params: &str| esc_seq(params, 'H'),
    );
    assert_eq!(
        t.export_screen_restore_sequence(),
        format!(
            "{}\r{}red{}\n{}\n{}{}{}plain{}{}x{}{}{}",
            cup(""),
            sgr("0;31"),
            sgr("0"),
            cup("2;1"),
            // The pushed-off history is erased before the screen is drawn.
            cup("") + &esc_seq("", 'J'),
            cup(""),
            cup("1;1"),
            sgr("0"),
            cup("2;1"),
            sgr("0"),
            cup("2;2"),
            sgr("0")
        )
    );
}

/// v2-05: a wrap pending on a wide character is replayed by printing that
/// character again, so its border repaint starts from the pending-wrap column.
#[test]
fn a_pending_wrap_on_a_wide_character_replays_its_halves_in_place() {
    let paint = dcs("set;768;64;p3;1;1;1;1");
    // The border on the right half, on the left half, on both. DECSC and
    // DECRC carry the pending wrap over the move to the left half.
    let right = paint.clone();
    let left = format!("\x1b7\x1b[1;3H{paint}\x1b8");
    let both = format!("{right}{left}");
    for (cols, margins) in [(4, ""), (6, "\x1b[?69h\x1b[1;4s")] {
        for (borders, keeps_wrap) in [(&right, true), (&left, false), (&both, false)] {
            let mut source = enabled(cols, 3, 0);
            source.process(format!("{margins}世界{borders}").as_bytes());
            assert!(source.pending_wrap);
            let mut replayed = enabled(cols, 3, 0);
            replayed.process(source.export_screen_restore_sequence().as_bytes());
            assert_same_screen_borders(&source, &replayed);
            // A repaint of a bordered left half moves the cursor, which
            // ends the wrap.
            if keeps_wrap {
                assert!(replayed.pending_wrap, "{cols} columns");
            }
        }
    }
    // A saved cursor with a pending wrap goes through the same replay.
    for borders in [&right, &left, &both] {
        let mut source = enabled(4, 3, 0);
        source.process(format!("世界{borders}\x1b7\x1b[3;1H").as_bytes());
        let mut replayed = enabled(4, 3, 0);
        replayed.process(source.export_screen_restore_sequence().as_bytes());
        assert_same_screen_borders(&source, &replayed);
    }
}

/// r3-core-07: the replay restores the border pen of each saved cursor and
/// the live one, so later output draws with the same borders as the source.
#[test]
fn a_replay_restores_the_saved_and_the_live_border_pen() {
    let pen = dcs("pen;4095;1;p3;1;0");
    let cases = [
        // (before the replay, after it)
        (format!("{pen}\x1b7\x1b[0m"), "\x1b8X"),
        (format!("{pen}"), "X"),
        // Saved on the main screen, restored after leaving the alternate.
        (format!("{pen}\x1b[?1049h\x1b[0m"), "\x1b[?1049lX"),
        (format!("{pen}\x1b7\x1b[0m\x1b[?47h"), "\x1b[?47l\x1b8X"),
        // Saved on a hidden or shown alternate screen.
        (
            format!("\x1b[?47h{pen}\x1b7\x1b[0m\x1b[?47l"),
            "\x1b[?47h\x1b8X",
        ),
        (format!("\x1b[?47h{pen}\x1b7\x1b[0m"), "\x1b8X"),
        // A save with a wrap pending.
        (format!("abcdefghij{pen}\x1b7\x1b[0m\x1b[3;1H"), "\x1b8X"),
    ];
    for (first, later) in &cases {
        let mut source = enabled(10, 3, 50);
        source.process(first.as_bytes());
        let mut replayed = enabled(10, 3, 50);
        replayed.process(source.export_screen_restore_sequence().as_bytes());
        source.process(later.as_bytes());
        replayed.process(later.as_bytes());
        assert_same_screen_borders(&source, &replayed);
    }
}

/// r3-mirror-08: a limited export replays the newest rows of the full one,
/// under the same screen.
#[test]
fn a_history_limit_replays_only_the_newest_rows() {
    let text = |t: &Terminal, line: usize| -> String {
        let cells = t.grid().scrollback_line(line).expect("in scrollback");
        let text: String = cells.iter().map(|cell| cell.base_char()).collect();
        text.trim_end().to_string()
    };
    for alternate in ["", "\x1b[?1049happ"] {
        let mut source = enabled(10, 3, 50);
        for line in 0..20 {
            source.process(format!("line{line}\r\n").as_bytes());
        }
        source.process(alternate.as_bytes());
        let total = source.grid().scrollback_len();
        for limit in [0, 2, 7, total, total + 5] {
            let mut replayed = enabled(10, 3, 50);
            replayed.process(
                source
                    .export_screen_restore_sequence_with_history(Some(limit))
                    .as_bytes(),
            );
            let kept = limit.min(total);
            assert_eq!(replayed.grid().scrollback_len(), kept, "{limit}");
            for line in 0..kept {
                assert_eq!(text(&replayed, line), text(&source, total - kept + line));
            }
            assert_eq!(replayed.content(), source.content(), "{limit}");
        }
        assert_eq!(
            source.export_screen_restore_sequence_with_history(Some(total)),
            source.export_screen_restore_sequence()
        );
    }
}
