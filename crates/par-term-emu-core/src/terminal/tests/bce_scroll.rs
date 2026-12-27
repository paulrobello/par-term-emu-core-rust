//! R3-106: the blanks a scroll, an inserted line or character, or a deletion
//! creates take the current background, as erases do.

use crate::cell::Cell;
use crate::color::{Color, NamedColor};
use crate::terminal::Terminal;

const TEXT: &str = "aaaaaaaa\r\nbbbbbbbb\r\ncccccccc\r\ndddddddd";
const BLUE: Color = Color::Named(NamedColor::Blue);

fn term_after(seq: &str) -> Terminal {
    let mut term = Terminal::with_scrollback(8, 4, 20);
    term.process(format!("{TEXT}{seq}").as_bytes());
    term
}

/// The `(row, column)` of every cell on a blue background.
fn blue_cells(term: &Terminal) -> Vec<(usize, usize)> {
    let grid = term.active_grid();
    let mut blue = Vec::new();
    for row in 0..grid.rows() {
        for col in 0..grid.cols() {
            if grid.get(col, row).unwrap().bg() == BLUE {
                blue.push((row, col));
            }
        }
    }
    blue
}

fn span(row: usize, cols: std::ops::Range<usize>) -> Vec<(usize, usize)> {
    cols.map(|col| (row, col)).collect()
}

/// `move_to` places the cursor, `op` is the sequence under test and `blanks`
/// the cells it creates.
fn check_coloured(move_to: &str, op: &str, blanks: &[(usize, usize)]) {
    let term = term_after(&format!("{move_to}\x1b[44m{op}"));
    assert_eq!(blue_cells(&term), blanks);
    // Only the background carries over.
    let term = term_after(&format!("{move_to}\x1b[1;4;7;8;31;44m{op}"));
    for &(row, col) in blanks {
        let want = Cell {
            bg: crate::cell::PackedColor::pack(BLUE),
            ..Cell::default()
        };
        assert_eq!(term.active_grid().get(col, row), Some(&want));
    }
}

/// With the default background the new cells are plain default cells, a
/// host-configured default background included.
fn check_default(move_to: &str, op: &str, blanks: &[(usize, usize)]) {
    for host_bg in [None, Some(Color::Rgb(1, 2, 3))] {
        let mut term = Terminal::with_scrollback(8, 4, 20);
        if let Some(bg) = host_bg {
            term.set_default_bg(bg);
        }
        term.process(format!("{TEXT}{move_to}\x1b[44m\x1b[49m{op}").as_bytes());
        for &(row, col) in blanks {
            assert_eq!(term.active_grid().get(col, row), Some(&Cell::default()));
        }
    }
}

macro_rules! sequence {
    ($name:ident, $move_to:expr, $op:expr, $blanks:expr) => {
        mod $name {
            use super::*;

            #[test]
            fn takes_the_current_background() {
                check_coloured($move_to, $op, &$blanks);
            }

            #[test]
            fn default_background_is_unchanged() {
                check_default($move_to, $op, &$blanks);
            }
        }
    };
}

sequence!(lf, "\x1b[4;1H", "\n", span(3, 0..8));
sequence!(ind, "\x1b[4;1H", "\x1bD", span(3, 0..8));
sequence!(nel, "\x1b[4;1H", "\x1bE", span(3, 0..8));
sequence!(ri, "\x1b[1;1H", "\x1bM", span(0, 0..8));
sequence!(su, "", "\x1b[S", span(3, 0..8));
sequence!(sd, "", "\x1b[T", span(0, 0..8));
sequence!(il, "\x1b[2;1H", "\x1b[L", span(1, 0..8));
sequence!(dl, "\x1b[2;1H", "\x1b[M", span(3, 0..8));
sequence!(ich, "\x1b[2;3H", "\x1b[2@", span(1, 2..4));
sequence!(dch, "\x1b[2;3H", "\x1b[2P", span(1, 6..8));

#[test]
fn autowrap_scroll_takes_the_current_background() {
    let term = term_after("\x1b[4;8H\x1b[44mxy");
    let mut want = span(2, 7..8);
    want.extend(span(3, 0..8));
    assert_eq!(blue_cells(&term), want);
}

#[test]
fn margin_operations_take_the_current_background() {
    let margins = "\x1b[?69h\x1b[2;5s\x1b[2;3H\x1b[44m";
    for (op, blanks) in [
        ("\x1b[S", span(3, 1..5)),
        ("\x1b[T", span(0, 1..5)),
        ("\x1b[L", span(1, 1..5)),
        ("\x1b[M", span(3, 1..5)),
        ("\x1b[@", span(1, 2..3)),
        ("\x1b[P", span(1, 4..5)),
    ] {
        assert_eq!(
            blue_cells(&term_after(&format!("{margins}{op}"))),
            blanks,
            "{op:?}"
        );
    }
}

/// A wide character an insertion or deletion splits is blanked like the rest.
#[test]
fn a_split_wide_character_takes_the_current_background() {
    // The pair is in columns 1 and 2; the edit starts on the second.
    for (op, blanked) in [("\x1b[@", 1..3), ("\x1b[P", 1..2)] {
        let mut term = Terminal::new(8, 2);
        term.process(format!("a\u{4e16}\x1b[1;3H\x1b[44m{op}").as_bytes());
        for col in blanked {
            assert_eq!(term.grid().get(col, 0).unwrap().bg(), BLUE, "{op:?} {col}");
        }
    }
}

/// Coloured blank rows reach the history, keep their colour through a width
/// change and leave the text and the wraps as default ones do.
#[test]
fn coloured_blank_lines_scroll_and_reflow_like_default_ones() {
    for compact in [false, true] {
        let run = |sgr: &str| {
            let mut term = Terminal::with_scrollback(8, 4, 50);
            term.active_grid_mut().set_compact_scrollback(compact);
            term.process(format!("0123456789\r\nab\r\ncd{sgr}\r\n\n\n\n\n\nz").as_bytes());
            term
        };
        let (mut blue, mut plain) = (run("\x1b[44m"), run(""));
        for cols in [8, 5, 13, 8] {
            blue.resize(cols, 4);
            plain.resize(cols, 4);
            assert_eq!(blue.export_text(), plain.export_text(), "{compact} {cols}");
            let wraps = |term: &Terminal| {
                let grid = term.grid();
                let history: Vec<_> = (0..grid.scrollback_len())
                    .map(|i| grid.is_scrollback_wrapped(i))
                    .collect();
                let screen: Vec<_> = (0..4).map(|row| grid.is_line_wrapped(row)).collect();
                (history, screen)
            };
            assert_eq!(wraps(&blue), wraps(&plain), "{compact} {cols}");
        }
        let grid = blue.grid();
        assert!((0..grid.scrollback_len()).any(|i| grid
            .scrollback_line(i)
            .unwrap()
            .first()
            .map(Cell::bg)
            == Some(BLUE)));
    }
}

#[test]
fn coloured_blanks_are_damage_and_survive_a_snapshot() {
    let mut term = term_after("\x1b[1;1H\x1b[44m");
    let gen = term.damage_generation();
    term.process(b"\x1bM");
    assert!(term.dirty_rows_since(gen).any(|row| row == 0));
    let snapshot = term.grid().capture_snapshot();
    let mut restored = Terminal::new(8, 4);
    restored.active_grid_mut().restore_from_snapshot(&snapshot);
    assert_eq!(blue_cells(&restored), span(0, 0..8));
}

/// The cell a wide character leaves free on a coloured row adds no space to
/// the text, on the screen or in the history.
#[test]
fn a_coloured_wrap_pad_adds_no_space_to_the_text() {
    let text = "abcdefg\u{4e16}\u{754c}";
    let mut term = Terminal::with_scrollback(8, 4, 20);
    term.process(format!("\x1b[44m\x1b[4;1H\n{text}").as_bytes());
    assert_eq!(term.export_text().trim(), text);
    term.process(b"\r\n\n\n\n\n");
    assert_eq!(term.export_text().trim(), text);
}

/// A space printed there on a background reads like the free cell of a
/// coloured row and leaves the text with it, as a width change drops it.
#[test]
fn a_coloured_space_ahead_of_a_wrapping_wide_character_reads_as_free() {
    let mut term = Terminal::with_scrollback(8, 4, 20);
    term.process("\x1b[44mabcdefg \u{4e16}".as_bytes());
    assert_eq!(term.export_text().trim(), "abcdefg\u{4e16}");
}

/// Every insert-mode shift, the second one a cluster takes when it widens
/// included, pushes half of the wide character at the right edge off the row.
#[test]
fn insert_mode_takes_the_current_background() {
    for (before, typed) in [
        ("abcdef\u{4e16}", "x"),
        ("abcde\u{4e16}", "\u{754c}"),
        ("abcde\u{4e16}", "\u{26a0}\u{fe0f}"),
        ("abcde\u{4e16}", "\u{1f1fa}\u{1f1f8}"),
        ("abcdef\u{4e16}", "\u{1f1fa}"),
    ] {
        let mut term = Terminal::new(8, 2);
        term.process(format!("{before}\r\x1b[4h\x1b[44m{typed}").as_bytes());
        let last = term.grid().get(7, 0).unwrap();
        assert_eq!((last.c, last.bg()), (' ', BLUE), "{typed:?}");
    }
}

#[test]
fn coloured_blanks_survive_a_restore_replay() {
    let mut term = Terminal::with_scrollback(8, 4, 20);
    term.process(b"0123456789\x1b[44m\r\nab\x1b[49m\x1b[K\x1b[44m\n\n\n\n\n\x1b[49mz");
    let mut joiner = Terminal::with_scrollback(8, 4, 20);
    joiner.process(term.export_screen_restore_sequence().as_bytes());
    let backgrounds = |term: &Terminal| {
        let grid = term.grid();
        let history = (0..grid.scrollback_len()).map(|i| grid.scrollback_line(i).unwrap());
        let screen = (0..4).map(|row| grid.row(row).unwrap());
        history
            .chain(screen)
            .map(|line| line.iter().map(Cell::bg).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    assert!(backgrounds(&term).concat().contains(&BLUE));
    assert_eq!(backgrounds(&joiner), backgrounds(&term));
}
