//! A short sequence may not buy work far out of proportion to the screen.

use crate::terminal::Terminal;

#[test]
fn rep_repeats_at_most_one_screen() {
    for ch in ["a", "\u{65e5}"] {
        let mut term = Terminal::new(10, 4);
        term.process(format!("{ch}\x1b[65535b").as_bytes());
        // 40 repeats after the original: at most 9 rows of wide characters.
        let scrolled = term.grid.scrollback_len();
        assert!(scrolled <= 6, "{ch:?}: {scrolled} rows scrolled off");
    }
}

#[test]
fn rep_up_to_one_screen_is_unchanged() {
    let mut term = Terminal::new(10, 4);
    term.process(b"a\x1b[39b");
    assert_eq!(term.content(), "a".repeat(40));
}
