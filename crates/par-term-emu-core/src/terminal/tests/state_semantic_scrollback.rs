//! `scrollback_text` reads oldest line first with wrapped lines joined.

use crate::terminal::{SnapshotScope, Terminal};

#[test]
fn scrollback_text_runs_forward_and_joins_wrapped_lines() {
    let mut term = Terminal::with_scrollback(15, 3, 100);
    for i in 1..=3 {
        term.process(format!("L{i}\r\n").as_bytes());
    }
    term.process(b"0123456789abcdefghij\r\n\r\nend1\r\nend2\r\nend3");
    let text = term
        .get_semantic_snapshot(SnapshotScope::Full)
        .scrollback_text
        .unwrap();
    assert_eq!(text, "L1\nL2\nL3\n0123456789abcdefghij\n\n");
}

#[test]
fn a_line_that_continues_onto_the_screen_keeps_its_scrollback_half() {
    let mut term = Terminal::with_scrollback(5, 2, 100);
    term.process(b"abcdefghijkl");
    let snapshot = term.get_semantic_snapshot(SnapshotScope::Full);
    assert_eq!(snapshot.scrollback_text.as_deref(), Some("abcde\n"));
    let empty = Terminal::new(5, 2).get_semantic_snapshot(SnapshotScope::Full);
    assert_eq!(empty.scrollback_text.as_deref(), Some(""));
}

#[test]
fn the_free_column_of_a_wrapped_wide_character_is_not_text() {
    let mut term = Terminal::with_scrollback(5, 2, 100);
    term.process("abcd日ef\r\n\r\n\r\n".as_bytes());
    let text = term
        .get_semantic_snapshot(SnapshotScope::Full)
        .scrollback_text
        .unwrap();
    assert_eq!(text.lines().next(), Some("abcd日ef"));
    assert!(term.export_text().starts_with("abcd日ef\n"));
}
