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

#[test]
fn a_resize_under_the_alternate_screen_leaves_the_shared_cursor() {
    for mode in [47, 1047] {
        let mut term = Terminal::new(16, 4);
        term.process(format!("0123456789\x1b[?{mode}h\x1b[2;3H").as_bytes());
        term.resize(10, 4);
        assert_eq!(cursor(&term), (2, 1), "{mode}");
        assert!(!term.pending_wrap, "{mode}");
        term.process(format!("\x1b[?{mode}lX").as_bytes());
        assert_eq!(cursor(&term), (3, 1), "{mode}");
        assert_eq!(term.export_text().trim_end(), "0123456789\n  X", "{mode}");
    }
    // 1049 brings the reflowed main cursor back, wrap included.
    let mut term = Terminal::new(16, 4);
    term.process(b"0123456789\x1b[?1049h\x1b[2;3H");
    term.resize(10, 4);
    term.process(b"\x1b[?1049lX");
    assert_eq!(term.export_text().trim_end(), "0123456789X");
}

#[test]
fn mode_1049_entry_leaves_the_cursor_where_it_is() {
    let mut term = Terminal::new(20, 6);
    term.process(b"\x1b[2;3H\x1b[?1049h");
    assert_eq!(cursor(&term), (2, 1), "first entry");
    term.process(b"\x1b[5;9H\x1b[?1049l\x1b[3;4H\x1b[?1049h");
    assert_eq!(cursor(&term), (3, 2), "second entry");
    term.process(b"\x1b[?1049l");
    assert_eq!(cursor(&term), (3, 2), "leave");
}
