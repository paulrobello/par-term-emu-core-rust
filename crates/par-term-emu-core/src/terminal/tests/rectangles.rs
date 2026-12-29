// Rectangle operations (DECFRA, DECCRA, etc.)
use crate::terminal::*;

#[test]
fn test_decfra_fill_rectangle() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[88;3;3;5;5$x");

    for row in 2..=4 {
        for col in 2..=4 {
            assert_eq!(term.grid().get(col, row).unwrap().c, 'X');
        }
    }
}

#[test]
fn deccara_and_decrara_underline_as_sgr_does() {
    let flags = |input: &str| {
        let mut term = crate::terminal::Terminal::new(8, 2);
        term.process(input.as_bytes());
        term.active_grid().get(0, 0).unwrap().flags
    };
    let plain = flags("A");
    let underlined = flags("\x1b[4mA");
    assert_eq!(flags("A\x1b[1;1;1;1;4$r"), underlined, "DECCARA 4");
    assert_eq!(flags("\x1b[4:3mA\x1b[1;1;1;1;0$r"), plain, "DECCARA 0");
    assert_eq!(flags("A\x1b[1;1;1;1;4$t"), underlined, "DECRARA 4");
    assert_eq!(flags("A\x1b[1;1;1;1;4$t\x1b[1;1;1;1;4$t"), plain);
    assert_eq!(flags("\x1b[4:3mA\x1b[1;1;1;1;4$t"), plain);
    assert_eq!(
        flags("\x1b[4:3mA\x1b[1;1;1;1;0$t\x1b[1;1;1;1;0$t").underline_style,
        underlined.underline_style
    );
}

/// The first screen row and the wrap flag of a 10x3 terminal showing
/// `text`, after `op`.
fn first_row_after(text: &str, op: impl FnOnce(&mut Terminal)) -> (Vec<crate::cell::Cell>, bool) {
    let mut term = Terminal::with_scrollback(10, 3, 50);
    term.process(text.as_bytes());
    op(&mut term);
    let grid = term.active_grid();
    (grid.row(0).unwrap().to_vec(), grid.is_line_wrapped(0))
}

#[test]
fn fill_and_erase_rectangle_do_what_decfra_and_decera_do() {
    for text in ["日本語", "abcdefghijkl", "\x1b[41mabcdefghijkl"] {
        for (left, right) in [(1, 2), (0, 9), (8, 20), (0, 0)] {
            let fill = format!("\x1b[88;1;{};1;{}$x", left + 1, right + 1);
            assert_eq!(
                first_row_after(text, |t| t.fill_rectangle(0, left, 0, right, 'X')),
                first_row_after(text, |t| t.process(fill.as_bytes())),
                "fill {left}..={right} of {text:?}"
            );
            let erase = format!("\x1b[1;{};1;{}$z", left + 1, right + 1);
            assert_eq!(
                first_row_after(text, |t| t.erase_rectangle(0, left, 0, right)),
                first_row_after(text, |t| t.process(erase.as_bytes())),
                "erase {left}..={right} of {text:?}"
            );
        }
    }
}

#[test]
fn fill_rectangle_takes_only_one_column_graphic_characters() {
    let before = first_row_after("ab", |_| {});
    for ch in ['日', '\x1b', '\n', '\u{9b}', '\u{301}'] {
        assert_eq!(
            first_row_after("ab", |t| t.fill_rectangle(0, 0, 0, 5, ch)),
            before,
            "{ch:?}"
        );
    }
    // Width follows the terminal's settings.
    let filled = first_row_after("", |t| t.fill_rectangle(0, 0, 0, 0, '±'));
    assert_eq!(filled.0[0].c, '±');
    let refused = first_row_after("", |t| {
        t.set_width_config(crate::unicode_width_config::WidthConfig::cjk());
        t.fill_rectangle(0, 0, 0, 0, '±');
    });
    assert_eq!(refused.0[0].c, ' ');
}

#[test]
fn rectangles_past_the_screen_are_harmless() {
    let mut term = Terminal::new(10, 3);
    term.fill_rectangle(5, 0, 9, 9, 'X');
    term.fill_rectangle(0, 20, 2, 30, 'X');
    term.fill_rectangle(2, 5, 0, 1, 'X');
    term.erase_rectangle(usize::MAX, usize::MAX, usize::MAX, usize::MAX);
    assert_eq!(term.content().trim(), "");
}
