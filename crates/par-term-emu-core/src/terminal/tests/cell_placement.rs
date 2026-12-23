//! Where a sequence or character lands: VPA under origin mode, protection of
//! wide pairs, and joins that stay within a row.

use crate::terminal::Terminal;

fn run(bytes: &str) -> Terminal {
    let mut term = Terminal::new(10, 4);
    term.process(bytes.as_bytes());
    term
}

#[test]
fn vpa_is_relative_to_the_scroll_region_under_origin_mode() {
    for (bytes, row) in [
        ("\x1b[2;4r\x1b[?6h\x1b[1dX", 1),
        ("\x1b[1;2r\x1b[?6h\x1b[4dX", 1),
        ("\x1b[2;4r\x1b[4dX", 3),
    ] {
        let term = run(bytes);
        assert_eq!(
            term.active_grid().get(0, row).unwrap().c(),
            'X',
            "{bytes:?}"
        );
    }
}

#[test]
fn selective_erase_leaves_a_protected_wide_character_whole() {
    for erase in ["\x1b[?2K", "\x1b[?2J", "\x1b[1;1;4;10${"] {
        let term = run(&format!(
            "\x1b[1\"q\u{65e5}\u{672c}\x1b[0\"qab\x1b[H{erase}"
        ));
        for col in [0, 2] {
            let base = term.active_grid().get(col, 0).unwrap();
            let spacer = term.active_grid().get(col + 1, 0).unwrap();
            assert!(base.flags.wide_char(), "{erase:?} at {col}");
            assert!(spacer.flags.wide_char_spacer(), "{erase:?} at {col}");
        }
        assert_eq!(term.active_grid().get(4, 0).unwrap().c(), ' ', "{erase:?}");
    }
}

/// The paths that widen a cell after it was written.
#[test]
fn a_widened_protected_character_keeps_a_protected_spacer() {
    for text in ["\u{2764}\u{FE0F}", "\u{1F1FA}\u{1F1F8}"] {
        let term = run(&format!("\x1b[1\"q{text}\x1b[H\x1b[?2K"));
        let spacer = term.active_grid().get(1, 0).unwrap();
        assert!(spacer.flags.wide_char_spacer(), "{text:?}");
    }
}

#[test]
fn regional_indicators_on_different_rows_do_not_pair() {
    let term = run("\x1b[1;10H\u{1F1FA}\r\n\u{1F1F8}");
    let first = term.active_grid().get(9, 0).unwrap();
    assert!(!first.flags.wide_char(), "{first:?}");
    assert_eq!(term.active_grid().get(0, 1).unwrap().c(), '\u{1F1F8}');
}

/// A mark after a line break has nothing on its own row to join.
#[test]
fn a_combining_mark_does_not_join_across_a_line_break() {
    for mark in ["\u{301}", "\u{FE0F}"] {
        let term = run(&format!("\x1b[1;10H\u{2764}\r\n{mark}"));
        let above = term.active_grid().get(9, 0).unwrap();
        assert!(above.combining.is_none(), "{mark:?}: {above:?}");
        assert!(!above.flags.wide_char(), "{mark:?}: {above:?}");
    }
}
