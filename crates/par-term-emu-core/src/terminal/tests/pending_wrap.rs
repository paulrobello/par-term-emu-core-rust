//! Homing the cursor, changing screens and turning autowrap off end a
//! pending wrap, as in xterm.

use crate::terminal::Terminal;

/// After `sequence`, `X` lands where the cursor was reported and no row
/// becomes a continuation.
fn assert_x_lands_on_the_cursor(prefix: &str, sequence: &str) {
    let mut term = Terminal::new(10, 4);
    term.process(format!("{prefix}0123456789{sequence}").as_bytes());
    let at = (term.cursor().col, term.cursor().row);
    term.process(b"X");
    let cell = term.active_grid().get(at.0, at.1).expect("cell");
    assert_eq!(
        cell.c(),
        'X',
        "{sequence:?} from {at:?}: {:?}",
        term.content()
    );
    assert!(!term.active_grid().is_line_wrapped(0), "{sequence:?}");
}

#[test]
fn homing_screen_changes_autowrap_off_and_erase_end_the_wrap() {
    for sequence in [
        "\x1b[r",
        "\x1b[2;4r",
        "\x1b[?6h",
        "\x1b[?6l",
        "\x1b[?1049h",
        "\x1b[?47h",
        "\x1b[?1047h",
        "\x1b[?7l",
        "\x1b7\x1b[?7l\x1b8",
        "\x1b[J",
        "\x1b[2J",
        "\x1b[?J",
        "\x1b[?2J",
    ] {
        assert_x_lands_on_the_cursor("", sequence);
    }
}

#[test]
fn leaving_the_alternate_screen_ends_its_wrap() {
    for sequence in ["\x1b[?47l", "\x1b[?1047l"] {
        assert_x_lands_on_the_cursor("\x1b[?47h\x1b[H", sequence);
    }
    assert_x_lands_on_the_cursor("\x1b[?1049h\x1b[H", "\x1b[?1049h");
}

#[test]
fn leaving_1049_restores_the_saved_wrap() {
    let mut term = Terminal::new(10, 4);
    term.process(b"0123456789\x1b[?1049h\x1b[?1049lX");
    assert_eq!((term.cursor().col, term.cursor().row), (1, 1));
}

/// The restore sequence turns autowrap off after re-creating a wrap, so none
/// may be pending while it is off.
#[test]
fn decrc_restores_no_wrap_while_autowrap_is_off() {
    let mut term = Terminal::new(10, 4);
    term.process(b"0123456789\x1b7\x1b[?7l\x1b8");
    assert!(!term.pending_wrap);
}

/// Sequences that leave the cursor alone keep the wrap.
#[test]
fn a_rejected_region_and_left_part_erases_keep_the_wrap() {
    for sequence in ["\x1b[3;3r", "\x1b[1J", "\x1b[1K", "\x1b[?7h"] {
        let mut term = Terminal::new(10, 4);
        term.process(format!("0123456789{sequence}X").as_bytes());
        assert_eq!(
            (term.cursor().col, term.cursor().row),
            (1, 1),
            "{sequence:?}"
        );
    }
}

#[test]
fn a_width_change_on_the_alternate_screen_ends_the_wrap() {
    let mut term = Terminal::new(10, 4);
    term.process(b"\x1b[?1049h\x1b[H0123456789");
    term.resize(20, 4);
    term.process(b"X");
    assert_eq!(
        (term.cursor().col, term.cursor().row).1,
        0,
        "{:?}",
        term.content()
    );
}

/// A reflow that leaves the last column free puts the cursor on it, with no
/// wrap pending.
#[test]
fn a_reflow_into_a_free_last_column_ends_the_wrap() {
    for (text, cols, x_at) in [
        ("01234567", 9, (8, 0)),
        ("0123456 ", 9, (8, 0)),
        ("012345\u{65e5}", 9, (8, 0)),
        // Still a full row: the wrap stays.
        ("01234567", 4, (0, 2)),
        ("01234567", 2, (0, 4)),
    ] {
        let mut term = Terminal::new(8, 6);
        term.process(text.as_bytes());
        term.resize(cols, 6);
        term.process(b"X");
        let cell = term.active_grid().get(x_at.0, x_at.1).expect("cell");
        assert_eq!(cell.c(), 'X', "{text:?} at {cols}: {:?}", term.content());
    }
}

/// The column a flag's first half leaves for the next row is padding, not a
/// printed space.
#[test]
fn a_flag_that_wraps_leaves_no_space_in_the_text() {
    for pen in ["", "\x1b[31m", "\x1b[41m", "\x1b[51m", "\x1b[4h"] {
        for before in [8, 9, 10] {
            let case = format!("{pen:?} {before}");
            let text = format!("{}🇫🇷/end", "x".repeat(before));
            let mut term = crate::terminal::Terminal::with_scrollback(10, 5, 100);
            term.process(pen.as_bytes());
            term.process(text.as_bytes());
            assert_eq!(term.content().trim_end(), text, "{case}");
            term.resize(30, 5);
            assert_eq!(term.content().trim_end(), text, "{case} widened");
        }
    }
}
