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
