//! Damage stays visible after a resize moved the alternate grid's clock ahead.

use crate::terminal::Terminal;

#[test]
fn an_edit_after_a_shrink_following_a_full_screen_program_is_reported() {
    for xterm in [false, true] {
        let mut term = Terminal::with_scrollback(80, 24, 1000);
        term.set_xterm_resize(xterm);
        term.process(b"$ vim\r\n\x1b[?1049h");
        for row in 1..=24 {
            term.process(format!("\x1b[{row};1Hrow {row}").as_bytes());
        }
        term.process(b"\x1b[?1049l");
        term.resize(80, 23);
        for bytes in ["\r\x1b[K", "$", " ", "m"] {
            let generation = term.damage_generation();
            term.process(bytes.as_bytes());
            assert!(
                term.dirty_rows_since(generation).next().is_some(),
                "xterm {xterm}: {bytes:?} reported no damage"
            );
        }
    }
}

#[test]
fn resizing_there_and_back_keeps_the_pixel_size() {
    let mut term = Terminal::new(80, 24);
    term.set_pixel_size(1000, 600);
    for _ in 0..3 {
        for (cols, rows) in [(61, 24), (80, 24), (80, 7), (80, 24), (33, 11), (80, 24)] {
            term.resize(cols, rows);
        }
        assert_eq!(term.pixel_size(), (1000, 600));
    }
    // A size set after a resize is the one that scales from then on.
    term.resize(60, 24);
    term.set_pixel_size(601, 601);
    term.resize(59, 23);
    term.resize(120, 48);
    assert_eq!(term.pixel_size(), (1202, 1202));
    term.resize(60, 24);
    assert_eq!(term.pixel_size(), (601, 601));
}

#[test]
fn test_resize_to_the_same_size_keeps_the_scroll_region() {
    for xterm in [false, true] {
        let mut term = Terminal::new(80, 24);
        term.set_xterm_resize(xterm);
        term.process(b"\x1b[3;10r");
        term.resize(80, 24);
        assert_eq!(term.scroll_region(), (2, 9), "xterm resize {xterm}");
        term.resize(80, 25);
        assert_eq!(term.scroll_region(), (0, 24), "xterm resize {xterm}");
        term.process(b"\x1b[3;10r");
        term.resize(81, 25);
        assert_eq!(term.scroll_region(), (0, 24), "xterm resize {xterm}");
    }
}
