//! A short sequence may not buy work far out of proportion to the screen.

use crate::terminal::Terminal;

#[test]
fn rep_repeats_at_most_one_screen() {
    for ch in ["a", "\u{65e5}"] {
        let mut term = Terminal::new(10, 4);
        term.process(format!("{ch}\x1b[65535b").as_bytes());
        // 40 repeats after the original: at most 9 rows of wide characters.
        let scrolled = term.grid.scrollback_len();
        assert!(scrolled <= 6, "{ch:?}: {scrolled} rows scrolled off");
    }
}

#[test]
fn rep_up_to_one_screen_is_unchanged() {
    let mut term = Terminal::new(10, 4);
    term.process(b"a\x1b[39b");
    assert_eq!(term.content(), "a".repeat(40));
}

/// CSI n b reads like n prints: the column a wide character leaves free at a
/// wrap is no space, on screen, in history and after a width change.
#[test]
fn rep_reads_like_the_same_characters_printed() {
    let wide = "\u{65e5}";
    let line = "\u{2500}";
    // (what is printed before the repeat, the repeat count, what follows it)
    let cases = [
        (wide.to_string(), 23, String::new()),
        ("x".to_string() + wide, 30, "end".to_string()),
        (line.to_string(), 3, wide.repeat(12)),
        ("ab".to_string() + line, 1, wide.repeat(12)),
    ];
    for xterm in [false, true] {
        for cols in [14, 15] {
            for (head, count, tail) in &cases {
                let last = head.chars().next_back().unwrap().to_string();
                let printed = format!("{head}{}{tail}", last.repeat(*count));
                let run = |input: &str| {
                    let mut term = Terminal::with_scrollback(cols, 8, 50);
                    term.set_xterm_resize(xterm);
                    term.process(input.as_bytes());
                    term
                };
                let mut want = run(&printed);
                let mut got = run(&format!("{head}\x1b[{count}b{tail}"));
                for width in [cols, 60, 9, cols] {
                    want.resize(width, 8);
                    got.resize(width, 8);
                    let context = format!("{head:?}+{count} at {cols}->{width}, xterm {xterm}");
                    assert_eq!(got.export_text(), want.export_text(), "{context}");
                    for row in 0..8 {
                        assert_eq!(got.grid.row(row), want.grid.row(row), "{context}");
                    }
                }
            }
        }
    }
}
