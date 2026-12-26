//! A resize keeps the tab stops of the columns that stay.

use crate::terminal::Terminal;

fn with_one_stop(cols: usize) -> Terminal {
    let mut term = Terminal::new(cols, 6);
    term.process(b"\x1b[3g\x1b[5G\x1bH\r");
    term
}

#[test]
fn a_resize_keeps_the_stops_and_defaults_only_new_columns() {
    for xterm in [false, true] {
        for (size, expected) in [
            ((20, 6), vec![4]),
            ((20, 7), vec![4]),
            ((12, 6), vec![4]),
            // Width 20 is not a multiple of 8: the first new default is 24.
            ((34, 6), vec![4, 24, 32]),
        ] {
            let mut term = with_one_stop(20);
            term.set_xterm_resize(xterm);
            term.resize(size.0, size.1);
            assert_eq!(term.get_tab_stops(), expected, "xterm {xterm}, {size:?}");
        }
    }
    let mut cleared = Terminal::new(20, 6);
    cleared.process(b"\x1b[3g");
    cleared.resize(20, 7);
    assert_eq!(cleared.get_tab_stops(), Vec::<usize>::new());
}
