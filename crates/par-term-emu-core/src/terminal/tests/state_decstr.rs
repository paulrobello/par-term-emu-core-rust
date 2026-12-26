//! DECSTR leaves the cursor where it is and homes only the saved cursor.

use crate::terminal::Terminal;

#[test]
fn decstr_leaves_the_cursor_and_homes_the_saved_one() {
    let mut term = Terminal::new(20, 6);
    term.process(b"line one\r\nline two\r\n\x1b[!p");
    assert_eq!((term.cursor().col, term.cursor().row), (0, 2));
    term.process(b"NEXT");
    assert_eq!(term.active_grid().row_text(0).trim_end(), "line one");
    assert_eq!(term.active_grid().row_text(2).trim_end(), "NEXT");
    term.process(b"\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (0, 0));
}
