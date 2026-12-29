// Editing sequences (VT220)
use crate::terminal::*;

#[test]
fn test_insert_lines() {
    let mut term = Terminal::new(80, 24);
    // Write some lines with \r\n to ensure proper line breaks
    term.process(b"Line 0\r\nLine 1\r\nLine 2\r\nLine 3\r\nLine 4");
    term.process(b"\x1b[2;1H"); // Move to row 2, col 1 (1-indexed)
    term.process(b"\x1b[2L"); // Insert 2 lines at current position

    let line1 = term.grid().row(1).unwrap();
    let line1_str: String = line1.iter().map(|c| c.c).collect();
    assert!(line1_str.trim().is_empty()); // Line 1 should now be blank

    // Check that content was pushed down
    let mut found_line1 = false;
    for i in 2..10 {
        if let Some(row) = term.grid().row(i) {
            let text: String = row.iter().map(|c| c.c).collect();
            if text.contains("Line 1") {
                found_line1 = true;
                break;
            }
        }
    }
    assert!(found_line1, "Line 1 should have been pushed down");
}

#[test]
fn test_delete_lines() {
    let mut term = Terminal::new(80, 24);
    // Write some lines with \r\n to ensure proper line breaks
    term.process(b"Line 0\r\nLine 1\r\nLine 2\r\nLine 3\r\nLine 4");
    term.process(b"\x1b[2;1H"); // Move to row 2, col 1 (1-indexed)
    term.process(b"\x1b[2M"); // Delete 2 lines at current position

    // Check that lines below moved up
    let mut found_line3 = false;
    for i in 0..5 {
        if let Some(row) = term.grid().row(i) {
            let text: String = row.iter().map(|c| c.c).collect();
            if text.contains("Line 3") {
                found_line3 = true;
                break;
            }
        }
    }
    assert!(found_line3, "Line 3 should have moved up");
}

#[test]
fn test_insert_characters() {
    let mut term = Terminal::new(80, 24);
    term.process(b"ABCDEFGH");
    term.process(b"\x1b[1;4H"); // Move to col 4 (after C)
    term.process(b"\x1b[3@"); // Insert 3 characters

    let line0 = term.grid().row(0).unwrap();
    let text: String = line0.iter().take(11).map(|c| c.c).collect();
    assert_eq!(text.trim(), "ABC   DEFGH");
}

#[test]
fn test_delete_characters() {
    let mut term = Terminal::new(80, 24);
    term.process(b"ABCDEFGH");
    term.process(b"\x1b[1;3H"); // Move to col 3 (C)
    term.process(b"\x1b[2P"); // Delete 2 characters

    let line0 = term.grid().row(0).unwrap();
    let text: String = line0.iter().take(6).map(|c| c.c).collect();
    assert_eq!(text.trim(), "ABEFGH");
}

#[test]
fn test_erase_characters() {
    let mut term = Terminal::new(80, 24);
    term.process(b"ABCDEFGH");
    term.process(b"\x1b[1;3H"); // Move to col 3 (C)
    term.process(b"\x1b[3X"); // Erase 3 characters

    let line0 = term.grid().row(0).unwrap();
    let text: String = line0.iter().take(8).map(|c| c.c).collect();
    assert!(text.starts_with("AB   FGH"));
}

#[test]
fn huge_il_and_dl_counts_do_not_panic() {
    // Regression for the ENH-014 fuzz crash: CSI <region+1> L at row 0
    // underflowed Grid::insert_lines' copy range (clamp used the unclamped
    // scroll_bottom). The whole region blanks instead.
    let mut term = Terminal::new(80, 24);
    term.process(b"ABCD");
    term.process(b"\x1b[65535L");
    term.process(b"\x1b[65535M");

    let line0 = term.grid().row(0).unwrap();
    let text: String = line0.iter().take(4).map(|c| c.c).collect();
    assert_eq!(text.trim(), "");
}

/// w-07: IL and DL move the cursor to the start of its line, as ECMA-48 and
/// xterm do, when they act.
#[test]
fn insert_and_delete_line_move_the_cursor_to_the_line_start() {
    for op in ['L', 'M'] {
        let after = |setup: &str| {
            let mut term = Terminal::new(10, 6);
            term.process(format!("{setup}\x1b[{op}").as_bytes());
            (term.cursor().col, term.cursor().row, term.pending_wrap)
        };
        assert_eq!(after("\x1b[2;5H"), (0, 1, false), "{op}");
        // A pending wrap ends.
        assert_eq!(after("\x1b[2;1Habcdefghij"), (0, 1, false), "{op}");
        // Inside left/right margins it is the left margin.
        assert_eq!(after("\x1b[?69h\x1b[3;8s\x1b[2;5H"), (2, 1, false), "{op}");
        // Outside the margins or the scroll region nothing happens.
        assert_eq!(after("\x1b[?69h\x1b[3;8s\x1b[2;10H"), (9, 1, false), "{op}");
        assert_eq!(after("\x1b[?69h\x1b[3;8s\x1b[2;2H"), (1, 1, false), "{op}");
        assert_eq!(after("\x1b[3;5r\x1b[2;5H"), (4, 1, false), "{op}");
        assert_eq!(after("\x1b[3;5r\x1b[6;5H"), (4, 5, false), "{op}");
    }
}

/// Cells an insert or a delete leaves in the free column of a wrapped row are
/// not printed spaces.
#[test]
fn an_insert_or_delete_leaves_the_wrap_column_free() {
    let text = format!("{}\u{65e5}end", "x".repeat(19));
    let read = |term: &Terminal| term.export_text().trim_end().to_string();

    let mut term = Terminal::new(20, 5);
    term.process(format!("\x1b[4h{text}").as_bytes());
    assert_eq!(read(&term), text, "insert mode");

    for edit in ["\x1b[@", "\x1b[P"] {
        let mut term = Terminal::new(20, 5);
        term.process(format!("xxx\x1b[1;1H{edit}\x1b[1;1H{text}").as_bytes());
        assert_eq!(read(&term), text, "{edit:?}");
    }
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(500))]

    #[test]
    fn inserts_and_deletes_keep_cells_past_the_written_part_blank(
        edits in proptest::collection::vec(
            (0usize..4, 0usize..12, 0usize..14, 0usize..14, proptest::prelude::any::<bool>(), 0u32..2),
            1..24,
        ),
    ) {
        use crate::color::{Color, NamedColor};
        let mut grid = crate::grid::Grid::new(12, 1, 0);
        for (op, col, n, end, coloured, border) in edits {
            let bg = Color::Named(if coloured { NamedColor::Red } else { NamedColor::Black });
            let printed = crate::cell::Cell { c: 'a', ..Default::default() };
            match op {
                0 => grid.set(col, 0, printed),
                1 => {
                    let mut wide = printed;
                    wide.c = '\u{65e5}';
                    wide.flags.set_wide_char(true);
                    let mut spacer = crate::cell::Cell::default();
                    spacer.flags.set_wide_char_spacer(true);
                    if col + 1 < 12 {
                        grid.set(col, 0, wide);
                        grid.set(col + 1, 0, spacer);
                    }
                }
                2 => grid.insert_chars_before(col, 0, n, end, bg, border),
                _ => grid.delete_chars_before(col, 0, n, end, bg, border),
            }
            proptest::prop_assert!(grid.blank_past_written_part());
        }
    }
}
