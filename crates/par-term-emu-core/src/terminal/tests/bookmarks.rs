// Bookmark functionality tests
use crate::terminal::*;

#[test]
fn test_add_bookmark() {
    let mut term = Terminal::with_scrollback(80, 24, 100);
    term.process(b"Some content\r\n");

    let _id = term.add_bookmark(0, Some("Test Bookmark".to_string()));

    let bookmarks = term.get_bookmarks();
    assert!(!bookmarks.is_empty());
    assert_eq!(bookmarks[0].label, "Test Bookmark");
}

#[test]
fn test_add_bookmark_cap_evicts_oldest() {
    let mut term = Terminal::with_scrollback(80, 24, 100);

    for _ in 0..1200 {
        term.add_bookmark(0, None);
    }

    let bookmarks = term.get_bookmarks();
    assert_eq!(
        bookmarks.len(),
        1000,
        "bookmarks must be capped at MAX_BOOKMARKS"
    );
    // Oldest evicted: ids 0..199 are gone and the newest 1000 survive.
    assert_eq!(bookmarks[0].id, 200);
    assert_eq!(bookmarks[999].id, 1199);
}

fn marking_terminal(cols: usize, rows: usize, scrollback: usize) -> Terminal {
    let mut term = Terminal::with_scrollback(cols, rows, scrollback);
    TriggerEngine::add_trigger(
        &mut term,
        "e".to_string(),
        "ERROR".to_string(),
        vec![
            TriggerAction::Highlight {
                fg: None,
                bg: Some((255, 0, 0)),
                duration_ms: 0,
            },
            TriggerAction::MarkLine {
                label: None,
                color: None,
            },
        ],
    )
    .unwrap();
    term
}

fn feed(term: &mut Terminal, text: &str) {
    term.process(text.as_bytes());
    TriggerEngine::process_trigger_scans(term);
}

fn marks(term: &Terminal) -> (Vec<usize>, Vec<isize>) {
    (
        TriggerEngine::get_trigger_highlights(term)
            .iter()
            .map(|h| h.row)
            .collect(),
        term.get_bookmarks().iter().map(|b| b.row).collect(),
    )
}

#[test]
fn highlights_and_bookmarks_follow_their_line_into_the_history() {
    let mut term = marking_terminal(20, 4, 100);
    feed(&mut term, "a\r\nERROR 1\r\n");
    assert_eq!(marks(&term), (vec![1], vec![1]));
    feed(&mut term, "n0\r\nn1\r\n");
    assert_eq!(marks(&term), (vec![0], vec![0]));
    feed(&mut term, "n2\r\n");
    assert_eq!(marks(&term), (vec![], vec![-1]));
    feed(&mut term, "n3\r\n");
    assert_eq!(marks(&term), (vec![], vec![-2]));
}

#[test]
fn a_match_scanned_as_it_leaves_moves_with_its_line() {
    let mut term = marking_terminal(20, 2, 100);
    term.process(b"ERROR 1\r\nb\r\nc");
    assert_eq!(marks(&term), (vec![], vec![-1]));
}

#[test]
fn region_scrolls_and_line_edits_move_or_drop_marks() {
    let mut term = marking_terminal(20, 6, 100);
    feed(&mut term, "\x1b[4;1HERROR");
    term.add_bookmark(0, None);
    // A region below the top of the screen saves no lines.
    feed(&mut term, "\x1b[2;5r\x1b[5;1H\n");
    assert_eq!(marks(&term), (vec![2], vec![2, 0]));
    feed(&mut term, "\x1b[2;1H\x1b[L");
    assert_eq!(marks(&term), (vec![3], vec![3, 0]));
    feed(&mut term, "\x1b[5;1H\n\n\n");
    assert_eq!(marks(&term), (vec![], vec![0]));
}

#[test]
fn marks_stay_with_the_screen_they_were_made_on() {
    let mut term = marking_terminal(20, 3, 100);
    feed(&mut term, "ERROR");
    feed(&mut term, "\x1b[?1049h\x1b[2;1HERROR alt");
    // Highlights are the shown screen's, bookmarks those of both.
    assert_eq!(marks(&term), (vec![1], vec![0, 1]));
    // The alternate screen scrolls: only its own marks move.
    feed(&mut term, "\x1b[3;1H\n\n");
    assert_eq!(marks(&term), (vec![], vec![0]));
    feed(&mut term, "\x1b[?1049l");
    assert_eq!(marks(&term), (vec![0], vec![0]));
}

#[test]
fn test_bookmark_leaves_a_full_history_with_its_line() {
    let marked = || {
        let mut term = Terminal::with_scrollback(10, 3, 5);
        term.process(b"KEEP\r\n");
        term.add_bookmark(0, None);
        term.process(b"a\r\nb\r\nc\r\n");
        term
    };
    let rows =
        |term: &Terminal| -> Vec<isize> { term.get_bookmarks().iter().map(|b| b.row).collect() };

    let mut term = marked();
    // Up to the oldest stored line the bookmark stays.
    term.process(b"x\r\nx\r\nx\r\n");
    assert_eq!(term.grid().scrollback_len(), 5);
    assert_eq!(rows(&term), [-5]);
    term.process(b"x\r\n");
    assert!(rows(&term).is_empty());

    let mut term = marked();
    term.set_max_scrollback(1);
    assert!(rows(&term).is_empty());

    // A bookmark made on the alternate screen is not the history's.
    let mut term = marked();
    term.process(b"\x1b[?1049h");
    term.add_bookmark(-20, None);
    term.process(b"\x1b[?1049l");
    term.set_max_scrollback(0);
    assert_eq!(rows(&term), [-20]);
}
