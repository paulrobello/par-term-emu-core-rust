//! Cursor visibility and style belong to the terminal, not to a save slot or
//! a screen (sb-07).

use crate::cursor::CursorStyle;
use crate::terminal::Terminal;

#[test]
fn restoring_a_cursor_keeps_visibility_and_style() {
    for (enter, leave) in [
        ("\x1b7", "\x1b8"),
        ("\x1b[s", "\x1b[u"),
        ("\x1b[?1048h", "\x1b[?1048l"),
        ("\x1b[?1049h", "\x1b[?1049l"),
        ("\x1b[?1047h", "\x1b[?1047l"),
        ("\x1b[?47h", "\x1b[?47l"),
    ] {
        for hidden_first in [true, false] {
            let mut term = Terminal::new(20, 5);
            let (before, after) = if hidden_first {
                ("\x1b[?25l\x1b[2 q", "\x1b[?25h\x1b[6 q")
            } else {
                ("\x1b[?25h\x1b[6 q", "\x1b[?25l\x1b[2 q")
            };
            term.process(format!("{before}{enter}").as_bytes());
            let carried = (term.cursor.visible, term.cursor.style);
            term.process(after.as_bytes());
            assert_ne!(carried, (term.cursor.visible, term.cursor.style));
            let expected = (term.cursor.visible, term.cursor.style);
            term.process(leave.as_bytes());
            assert_eq!(
                (term.cursor.visible, term.cursor.style),
                expected,
                "{enter:?} hidden_first={hidden_first}"
            );
        }
    }
    // Entering the alternate screen keeps them too.
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b[?25l\x1b[4 q\x1b[?1049h");
    assert!(!term.cursor.visible);
    assert_eq!(term.cursor.style, CursorStyle::SteadyUnderline);
}
