//! RIS and `reset()` put the default tab stops back.

use crate::terminal::Terminal;

#[test]
fn ris_and_reset_restore_the_default_tab_stops() {
    let fresh = Terminal::new(20, 4).get_tab_stops();
    for programmatic in [false, true] {
        let mut term = Terminal::new(20, 4);
        term.process(b"\x1b[3g\x1b[5G\x1bH");
        if programmatic {
            term.reset();
        } else {
            term.process(b"\x1bc");
        }
        assert_eq!(term.get_tab_stops(), fresh, "programmatic {programmatic}");
    }
}
