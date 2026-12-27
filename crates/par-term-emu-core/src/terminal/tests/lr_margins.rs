//! Left/right margins (DECLRMM + DECSLRM), RC-115.

use crate::terminal::Terminal;

/// Four rows of ten letters with margins at columns 3 to 6 (1-based).
fn framed() -> Terminal {
    let mut term = Terminal::with_scrollback(10, 4, 20);
    term.process(b"abcdefghij\r\nABCDEFGHIJ\r\nklmnopqrst\r\nKLMNOPQRST");
    term.process(b"\x1b[?69h\x1b[3;6s");
    term
}

fn rows(term: &Terminal) -> Vec<String> {
    (0..term.size().1)
        .map(|r| crate::text_utils::cells_to_plain_text(term.active_grid().row(r).unwrap()))
        .collect()
}

/// Run `seq` on the framed screen and compare the rows.
#[track_caller]
fn check(seq: &str, expected: [&str; 4]) {
    let mut term = framed();
    term.process(seq.as_bytes());
    assert_eq!(rows(&term), expected, "{seq:?}");
    assert_eq!(term.grid().scrollback_len(), 0, "{seq:?}");
}

const ORIGINAL: [&str; 4] = ["abcdefghij", "ABCDEFGHIJ", "klmnopqrst", "KLMNOPQRST"];
const UP: [&str; 4] = ["abCDEFghij", "ABmnopGHIJ", "klMNOPqrst", "KL    QRST"];
const DOWN: [&str; 4] = ["ab    ghij", "ABcdefGHIJ", "klCDEFqrst", "KLmnopQRST"];

#[test]
fn character_edits_stop_at_the_margins() {
    check(
        "\x1b[2;4H\x1b[@",
        ["abcdefghij", "ABC DEGHIJ", ORIGINAL[2], ORIGINAL[3]],
    );
    check(
        "\x1b[2;4H\x1b[P",
        ["abcdefghij", "ABCEF GHIJ", ORIGINAL[2], ORIGINAL[3]],
    );
    check(
        "\x1b[2;4H\x1b[99@",
        ["abcdefghij", "ABC   GHIJ", ORIGINAL[2], ORIGINAL[3]],
    );
    // Outside the margins they do nothing.
    check("\x1b[2;9H\x1b[@\x1b[P", ORIGINAL);
}

#[test]
fn line_edits_and_scrolls_move_only_the_margin_columns() {
    check(
        "\x1b[2;4H\x1b[L",
        ["abcdefghij", "AB    GHIJ", "klCDEFqrst", "KLmnopQRST"],
    );
    check(
        "\x1b[2;4H\x1b[M",
        ["abcdefghij", "ABmnopGHIJ", "klMNOPqrst", "KL    QRST"],
    );
    check("\x1b[S", UP);
    check("\x1b[T", DOWN);
    check("\x1b[4;4H\n", UP);
    check("\x1b[4;4H\x1bD", UP);
    check("\x1b[4;4H\x1bE", UP);
    check("\x1b[1;4H\x1bM", DOWN);
    check("\x1b[2;9H\x1b[L\x1b[M", ORIGINAL);
    check("\x1b[4;9H\n", ORIGINAL);
    check("\x1b[1;9H\x1bM", ORIGINAL);
}

#[test]
fn text_wraps_and_scrolls_inside_the_margins() {
    check(
        "\x1b[1;3H123456",
        ["ab1234ghij", "AB56EFGHIJ", ORIGINAL[2], ORIGINAL[3]],
    );
    check(
        "\x1b[4;3H12345",
        ["abCDEFghij", "ABmnopGHIJ", "kl1234qrst", "KL5   QRST"],
    );
    // Right of the margin, text still runs to the last column.
    check(
        "\x1b[1;8H12345",
        ["abcdefg123", "AB45EFGHIJ", ORIGINAL[2], ORIGINAL[3]],
    );
}

#[test]
fn horizontal_motion_stops_at_the_margins() {
    for (seq, col) in [
        ("\x1b[1;4H\x1b[99C", 5),
        ("\x1b[1;4H\x1b[99D", 2),
        ("\x1b[1;8H\x1b[99C", 9),
        ("\x1b[1;2H\x1b[99D", 0),
        ("\x1b[1;3H\x08", 2),
        ("\x1b[1;4H\t", 5),
    ] {
        let mut term = framed();
        term.process(seq.as_bytes());
        assert_eq!(term.cursor.col, col, "{seq:?}");
    }
}

#[test]
fn setting_margins_homes_and_origin_mode_counts_from_them() {
    let mut term = framed();
    term.process(b"\x1b[3;5H\x1b[3;6s");
    assert_eq!((term.cursor.col, term.cursor.row), (0, 0));
    term.process(b"\x1b[?6h\x1b[2;3r\x1b[3;6s");
    assert_eq!((term.cursor.col, term.cursor.row), (2, 1));
    term.process(b"\x1b[2;2H\x1b[6n");
    assert_eq!((term.cursor.col, term.cursor.row), (3, 2));
    assert_eq!(term.drain_responses(), b"\x1b[2;2R");
    // Turning the mode off forgets the margins.
    term.process(b"\x1b[?69l\x1b[?69h");
    assert_eq!(term.left_right_margins(), (0, 9));
}

#[test]
fn wide_characters_cut_by_a_margin_are_blanked() {
    let mut term = Terminal::new(10, 3);
    // Pairs straddle both margins on every row.
    term.process("a\u{4E00}cd\u{4E8C}ghij\r\n".repeat(2).as_bytes());
    term.process(b"\x1b[?69h\x1b[3;6s\x1b[S");
    for row in 0..3 {
        let cells = term.active_grid().row(row).unwrap();
        for (col, cell) in cells.iter().enumerate() {
            if cell.flags.wide_char() {
                assert!(
                    cells[col + 1].flags.wide_char_spacer(),
                    "row {row} col {col}"
                );
            }
            if cell.flags.wide_char_spacer() {
                assert!(cells[col - 1].flags.wide_char(), "row {row} col {col}");
            }
        }
    }
    // A wide character with no room before the right margin wraps.
    let mut term = Terminal::new(10, 3);
    term.process("\x1b[?69h\x1b[3;6s\x1b[1;6H\u{4E00}".as_bytes());
    assert_eq!(term.active_grid().get(2, 1).unwrap().c, '\u{4E00}');
}

#[test]
fn margin_scrolls_damage_their_rows() {
    let mut term = framed();
    let seen = term.damage_generation();
    term.process(b"\x1b[S");
    assert_eq!(term.dirty_rows_since(seen).count(), 4);
}

#[test]
fn line_start_and_tab_motion_respect_the_margins() {
    // Left of the left margin, CR and friends go to column 1.
    for (seq, col) in [
        ("\x1b[2;2H\r", 0),
        ("\x1b[2;5H\r", 2),
        ("\x1b[2;9H\r", 2),
        ("\x1b[2;5H\x1b[E", 2),
        ("\x1b[2;2H\x1b[F", 0),
        ("\x1b[2;2H\x1bE", 0),
        ("\x1b[2;4H\x1b[I", 5),
    ] {
        let mut term = framed();
        term.process(seq.as_bytes());
        assert_eq!(term.cursor.col, col, "{seq:?}");
    }
    // NEL right of the right margin moves down without scrolling.
    check("\x1b[4;9H\x1bE", ORIGINAL);
}

#[test]
fn emoji_writes_stay_inside_the_margins() {
    // A second flag pair wraps at the right margin.
    let mut term = framed();
    term.process("\x1b[1;5H\u{1F1FA}\u{1F1F8}\u{1F1EB}\u{1F1F7}".as_bytes());
    assert_eq!(term.active_grid().get(2, 1).unwrap().c, '\u{1F1EB}');
    // A variation selector does not widen a cell across the margin.
    let mut term = framed();
    term.process("\x1b[1;6H\u{263A}\u{FE0F}".as_bytes());
    assert_eq!(term.active_grid().get(6, 0).unwrap().c, 'g');
}

#[test]
fn a_cursor_right_of_the_margin_does_not_scroll_the_margin_columns() {
    // LNM returns the carriage as part of the line feed.
    check("\x1b[20h\x1b[4;9H\n", ORIGINAL);
    // A wide character wrapping from outside the margins.
    let mut term = framed();
    term.process("\x1b[4;10H\u{4E00}".as_bytes());
    assert_eq!(rows(&term)[..3], ORIGINAL[..3]);
}

#[test]
fn margin_scrolls_do_not_fire_a_trigger_again() {
    use crate::terminal::trigger::TriggerEngine;
    let mut term = framed();
    TriggerEngine::add_trigger(&mut term, "t".into(), "MARK".into(), vec![]).unwrap();
    term.process(b"\x1b[1;7HMARK");
    for _ in 0..3 {
        term.process(b"\x1b[S");
        TriggerEngine::process_trigger_scans(&mut term);
    }
    let matches = term
        .poll_events()
        .into_iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::TriggerMatched(_)))
        .count();
    assert_eq!(matches, 1);
}

#[test]
fn leaving_the_mode_and_homing() {
    // Turning margins off drops a wrap waiting at the right margin.
    let mut term = framed();
    term.process(b"\x1b[1;3H1234\x1b[?69lX");
    assert_eq!((term.cursor.col, term.cursor.row), (6, 0));
    // Origin mode homes to the region's corner.
    let mut term = framed();
    term.process(b"\x1b[2;3r\x1b[?6h");
    assert_eq!((term.cursor.col, term.cursor.row), (2, 1));
    // A resize to the same size keeps the margins.
    let mut term = framed();
    term.resize(10, 4);
    assert_eq!(term.left_right_margins(), (2, 5));
}

#[test]
fn a_margin_scroll_matches_moving_the_region_cell_by_cell() {
    use crate::cell::Cell;
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for round in 0..600 {
        let (cols, rows) = (2 + next(12), 2 + next(7));
        let mut term = crate::terminal::Terminal::new(cols, rows);
        for row in 0..rows {
            for col in 0..cols {
                let c = (b'a' + next(26) as u8) as char;
                term.process(format!("\x1b[{};{}H{c}", row + 1, col + 1).as_bytes());
            }
        }
        let cells = |term: &crate::terminal::Terminal| -> Vec<Vec<Cell>> {
            (0..rows)
                .map(|r| term.active_grid().row(r).unwrap().to_vec())
                .collect()
        };
        let mut want = cells(&term);
        let left = next(cols - 1);
        let right = left + 1 + next(cols - 1 - left);
        let top = next(rows - 1);
        let bottom = top + 1 + next(rows - 1 - top);
        let (n, up) = (1 + next(rows), next(2) == 0);
        let moved = n.min(bottom - top + 1);
        let before = want.clone();
        for (row, line) in want.iter_mut().enumerate().take(bottom + 1).skip(top) {
            let from = if up {
                (row + moved <= bottom).then_some(row + moved)
            } else {
                (row >= top + moved).then(|| row - moved)
            };
            for col in left..=right {
                line[col] = from.map_or_else(Cell::default, |f| before[f][col].clone());
            }
        }
        let verb = if up { 'S' } else { 'T' };
        term.process(
            format!(
                "\x1b[?69h\x1b[{};{}s\x1b[{};{}r\x1b[{n}{verb}",
                left + 1,
                right + 1,
                top + 1,
                bottom + 1
            )
            .as_bytes(),
        );
        assert_eq!(
            cells(&term),
            want,
            "round {round}: {cols}x{rows} {left}..{right} {top}..{bottom} {n}{verb}"
        );
    }
}
