//! DECSERA ends the soft wraps of the columns it covers, as selective ED does:
//! protected cells or not.

use crate::terminal::Terminal;

fn wrapped_after(erase: &str, protect: bool) -> [bool; 2] {
    let mut term = Terminal::new(5, 4);
    let guard = if protect { "\x1b[1\"q" } else { "" };
    term.process(format!("{guard}abcdefghijkl{erase}").as_bytes());
    [0, 1].map(|row| term.grid().is_line_wrapped(row))
}

#[test]
fn decsera_ends_the_wraps_it_takes_the_start_or_end_of() {
    for protect in [false, true] {
        // The whole of row 2: the wraps into and out of it end.
        assert_eq!(
            wrapped_after("\x1b[2;1;2;5${", protect),
            [false, false],
            "{protect}"
        );
        // Its start only, then its end only.
        assert_eq!(
            wrapped_after("\x1b[2;1;2;2${", protect),
            [false, true],
            "{protect}"
        );
        assert_eq!(
            wrapped_after("\x1b[2;4;2;5${", protect),
            [true, false],
            "{protect}"
        );
        // Neither edge.
        assert_eq!(
            wrapped_after("\x1b[2;2;2;4${", protect),
            [true, true],
            "{protect}"
        );
    }
}
