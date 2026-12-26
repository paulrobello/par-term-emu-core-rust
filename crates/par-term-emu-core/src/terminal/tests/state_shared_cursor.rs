//! Modes 47 and 1047 share one cursor between the screens; 1049 saves it.

use crate::terminal::Terminal;

fn cursor(term: &Terminal) -> (usize, usize) {
    (term.cursor().col, term.cursor().row)
}

#[test]
fn modes_47_and_1047_leave_the_cursor_where_the_program_put_it() {
    for mode in [47, 1047] {
        let mut term = Terminal::new(20, 6);
        term.process(format!("ab\x1b[?{mode}h").as_bytes());
        assert_eq!(cursor(&term), (2, 0), "{mode} entry");
        term.process(format!("\x1b[3;7H\x1b[?{mode}l").as_bytes());
        assert_eq!(cursor(&term), (6, 2), "{mode} leave");
        term.process(format!("\x1b[5;3H\x1b[?{mode}h").as_bytes());
        assert_eq!(cursor(&term), (2, 4), "{mode} second entry");
    }
}

#[test]
fn mode_1049_and_the_screen_api_still_bring_the_main_cursor_back() {
    let mut term = Terminal::new(20, 6);
    term.process(b"ab\x1b[?1049h\x1b[3;7H\x1b[?1049l");
    assert_eq!(cursor(&term), (2, 0));
    // Leaving a screen that is not shown moves nothing.
    term.process(b"\x1b[4;4H");
    term.use_primary_screen();
    assert_eq!(cursor(&term), (3, 3));
    term.use_alt_screen();
    term.process(b"\x1b[6;9H");
    term.use_primary_screen();
    assert_eq!(cursor(&term), (3, 3));
}
