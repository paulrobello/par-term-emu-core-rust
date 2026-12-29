//! Where the cursor lands after a resize in the default mode (`Terminal::resize` with
//! `Terminal::set_xterm_resize` off): a width change reflows the visible screen, and the cursor
//! stays on its own text.

use crate::grid::Grid;
use crate::terminal::search::DetectedItem;
use crate::terminal::Terminal;

fn screen(grid: &Grid) -> Vec<String> {
    (0..grid.rows())
        .map(|row| grid.row_text(row).trim_end().to_string())
        .collect()
}

fn cursor(term: &Terminal) -> (usize, usize) {
    (term.cursor().col, term.cursor().row)
}

#[test]
fn a_narrowing_moves_the_prompt_cursor_down_onto_its_line() {
    let mut term = Terminal::with_scrollback(40, 23, 100);
    for bytes in [
        &b"sh-3.2$ echo; echo GEO-M\"\"ARK-42\r\n"[..],
        b"\r\n",
        b"GEO-MARK-42\r\n",
        b"sh-3.2$ ",
    ] {
        term.process(bytes);
    }
    assert_eq!(cursor(&term), (8, 3));

    // The typed line wraps, so every line below it moves down one row.
    term.resize(30, 23);
    assert_eq!(
        screen(term.grid())[..5],
        [
            "sh-3.2$ echo; echo GEO-M\"\"ARK-",
            "42",
            "",
            "GEO-MARK-42",
            "sh-3.2$"
        ]
    );
    assert_eq!(cursor(&term), (8, 4));

    // What bash writes on SIGWINCH: the prompt's row is rewritten in place, and
    // no other row changes.
    let before = screen(term.grid());
    term.process(b"\r\x1b[Ksh-3.2$ ");
    assert_eq!(screen(term.grid()), before);
    assert_eq!(cursor(&term), (8, 4));
}

#[test]
fn a_narrowing_maps_the_cursor_onto_its_rewrapped_line() {
    // Narrow characters: the line is cut at the new width.
    let mut term = Terminal::with_scrollback(20, 5, 100);
    term.process(b"$ abcdefghijklmnopqrstuvwx");
    assert_eq!(screen(term.grid())[..2], ["$ abcdefghijklmnopqr", "stuvwx"]);
    assert_eq!(cursor(&term), (6, 1));
    term.resize(12, 5);
    assert_eq!(
        screen(term.grid())[..3],
        ["$ abcdefghij", "klmnopqrstuv", "wx"]
    );
    assert_eq!(cursor(&term), (2, 2));

    // Wide characters: the cursor keeps its distance from the line's start, across the
    // padding a wide character leaves at a row's end.
    for cols in [6, 7] {
        let mut term = Terminal::with_scrollback(10, 5, 100);
        term.process("$ 日本語x".as_bytes());
        assert_eq!(cursor(&term), (9, 0));
        term.resize(cols, 5);
        assert_eq!(screen(term.grid())[..2], ["$ 日本", "語x"]);
        assert_eq!(cursor(&term), (3, 1));
    }
}

#[test]
fn a_narrowing_keeps_the_cursor_on_the_wide_character_it_stood_on() {
    // On the left half.
    let mut term = Terminal::with_scrollback(20, 3, 100);
    term.process("日本語abc\x1b[1;5H".as_bytes());
    assert_eq!(cursor(&term), (4, 0));
    term.resize(5, 3);
    assert_eq!(screen(term.grid())[..2], ["日本", "語abc"]);
    assert_eq!(cursor(&term), (0, 1));

    // On the right half.
    let mut term = Terminal::with_scrollback(20, 3, 100);
    term.process("日本語abc\x1b[1;6H".as_bytes());
    term.resize(5, 3);
    assert_eq!(screen(term.grid())[..2], ["日本", "語abc"]);
    assert_eq!(cursor(&term), (1, 1));
}

#[test]
fn a_widening_moves_the_cursor_up_with_its_line() {
    // Rows above the cursor join.
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abcdefghijklmn\r\n$ ");
    assert_eq!(cursor(&term), (2, 2));
    term.resize(20, 5);
    assert_eq!(screen(term.grid())[..3], ["abcdefghijklmn", "$", ""]);
    assert_eq!(cursor(&term), (2, 1));

    // The cursor's own rows join.
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abcdefghijklmn");
    assert_eq!(cursor(&term), (4, 1));
    term.resize(20, 5);
    assert_eq!(screen(term.grid())[..1], ["abcdefghijklmn"]);
    assert_eq!(cursor(&term), (14, 0));

    // The cursor's own rows join over wide characters.
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process("日本語日本語ab".as_bytes());
    assert_eq!(screen(term.grid())[..2], ["日本語日本", "語ab"]);
    assert_eq!(cursor(&term), (4, 1));
    term.resize(20, 5);
    assert_eq!(screen(term.grid())[..1], ["日本語日本語ab"]);
    assert_eq!(cursor(&term), (14, 0));
}

#[test]
fn a_widening_leaves_the_cursor_on_the_content_not_below_it() {
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"aaaaaaaaaab\r\ncccccccccc\r\ndddddddddd\r\n$ ");
    assert_eq!(cursor(&term), (2, 4));
    term.resize(20, 5);
    assert_eq!(
        screen(term.grid()),
        ["aaaaaaaaaab", "cccccccccc", "dddddddddd", "$", ""]
    );
    assert_eq!(cursor(&term), (2, 3));
}

#[test]
fn a_cursor_past_its_line_keeps_its_distance_from_the_text() {
    let mut term = Terminal::with_scrollback(40, 5, 100);
    term.process(b"abc\x1b[1;39H");
    assert_eq!(cursor(&term), (38, 0));

    // The text still fits one row: the cursor stays as far past it as the row has room.
    term.resize(30, 5);
    assert_eq!(screen(term.grid())[..1], ["abc"]);
    assert_eq!(cursor(&term), (29, 0));

    let mut term = Terminal::with_scrollback(40, 5, 100);
    term.process(b"abcdefghijklmnopqrstuvwxyzabcdefgh\x1b[1;39H");
    term.resize(30, 5);
    assert_eq!(
        screen(term.grid())[..2],
        ["abcdefghijklmnopqrstuvwxyzabcd", "efgh"]
    );
    assert_eq!(cursor(&term), (8, 1));
}

#[test]
fn a_cursor_on_a_blank_row_stays_on_that_row() {
    let mut term = Terminal::with_scrollback(40, 6, 100);
    term.process(b"one\r\n\r\n\r\nfour\x1b[2;21H");
    assert_eq!(cursor(&term), (20, 1));
    term.resize(30, 6);
    assert_eq!(screen(term.grid())[..4], ["one", "", "", "four"]);
    assert_eq!(cursor(&term), (20, 1));
}

#[test]
fn a_cursor_whose_line_scrolled_partly_away_lands_on_the_visible_part() {
    // The cursor's text is still on the screen.
    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(b"aaaaaaaaaabbbbbbbbbbcccccccccc");
    assert_eq!(cursor(&term), (9, 2));
    term.resize(5, 3);
    assert_eq!(screen(term.grid()), ["bbbbb", "ccccc", "ccccc"]);
    assert_eq!(cursor(&term), (4, 2));

    // The cursor's own row went into the scrollback.
    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(b"aaaaaaaaaabbbbbbbbbbcccccccccc\x1b[1;4H");
    assert_eq!(cursor(&term), (3, 0));
    term.resize(5, 3);
    assert_eq!(screen(term.grid()), ["bbbbb", "ccccc", "ccccc"]);
    assert_eq!(cursor(&term), (0, 0));
}

#[test]
fn a_pending_wrap_survives_only_in_the_last_column() {
    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(b"0123456789");
    term.resize(12, 3);
    assert_eq!(cursor(&term), (10, 0));
    term.process(b"X");
    assert_eq!(screen(term.grid())[..2], ["0123456789X", ""]);

    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(b"0123456789");
    term.resize(8, 3);
    assert_eq!(cursor(&term), (2, 1));
    term.process(b"X");
    assert_eq!(screen(term.grid())[..3], ["01234567", "89X", ""]);

    let mut term = Terminal::with_scrollback(10, 3, 100);
    term.process(b"0123456789");
    term.resize(5, 3);
    assert_eq!(cursor(&term), (4, 1));
    term.process(b"X");
    assert_eq!(screen(term.grid())[..3], ["01234", "56789", "X"]);
}

#[test]
fn a_height_change_alone_and_a_shorter_screen_clamp_as_before() {
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abc\x1b[5;5H");
    assert_eq!(cursor(&term), (4, 4));
    term.resize(10, 3);
    assert_eq!(cursor(&term), (4, 2));
    // The top two rows went to the scrollback, so the cursor kept its line.
    assert_eq!(term.grid().scrollback_len(), 2);
    term.resize(10, 6);
    assert_eq!(cursor(&term), (4, 2));

    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abc\x1b[5;5H");
    term.resize(20, 3);
    assert_eq!(cursor(&term), (4, 2));
}

#[test]
fn the_cursor_of_the_hidden_primary_screen_follows_its_line() {
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abcdefghijklmn\r\n$ ");
    term.process(b"\x1b[?1049h\x1b[Hxy");
    assert_eq!(cursor(&term), (2, 0));
    assert_eq!(screen(term.active_grid())[0], "xy");

    term.resize(20, 5);
    // The alternate screen does not reflow, so its cursor stays where it is.
    assert_eq!(cursor(&term), (2, 0));
    term.process(b"\x1b[?1049l");
    assert_eq!(screen(term.grid())[..2], ["abcdefghijklmn", "$"]);
    assert_eq!(cursor(&term), (2, 1));
}

#[test]
fn the_saved_cursor_follows_its_line_too() {
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abcdefghijklmn\r\n$ \x1b7\r\nmore");
    assert_eq!(cursor(&term), (4, 3));
    term.resize(20, 5);
    assert_eq!(screen(term.grid())[..3], ["abcdefghijklmn", "$", "more"]);
    term.process(b"\x1b8X");
    assert_eq!(cursor(&term), (3, 1));
    assert_eq!(screen(term.grid())[..3], ["abcdefghijklmn", "$ X", "more"]);
}

#[test]
fn a_cursor_saved_on_the_alternate_screen_stays_where_it_was_saved() {
    let mut term = Terminal::with_scrollback(10, 5, 100);
    term.process(b"abcdefghijklmn\r\n$ ");
    term.process(b"\x1b[?1047h\x1b[Hxy\x1b[5;4H\x1b7");
    term.resize(20, 5);
    term.process(b"\x1b8Z");
    assert_eq!(screen(term.active_grid()), ["xy", "", "", "", "   Z"]);
}

/// v2-04: blanks that carry only a colour are not what was written.
#[test]
fn an_exact_fit_on_a_coloured_row_keeps_the_last_character() {
    let coloured = "\x1b[42m\x1b[2K";
    for text in ["abcdefghij", "abcdefgh\u{4e16}"] {
        for save in ["", "\x1b7\r\n\x1b8"] {
            for cols in 8..=14 {
                let run = |pre: &str| {
                    let mut term = Terminal::with_scrollback(20, 5, 100);
                    term.process(format!("{pre}{text}{save}").as_bytes());
                    term.resize(cols, 5);
                    if !save.is_empty() {
                        term.process(b"\x1b8");
                    }
                    term.process(b"Q");
                    term.grid().export_text_buffer().trim_end().to_string()
                };
                assert_eq!(
                    run(coloured),
                    run(""),
                    "{text:?} {cols} columns, save {save:?}"
                );
            }
        }
    }
}

/// v2-04: a cursor moved past the text of a coloured row waits for no wrap.
#[test]
fn a_cursor_right_of_the_text_on_a_coloured_row_gets_no_pending_wrap() {
    let mut term = Terminal::with_scrollback(20, 5, 100);
    term.process(b"\x1b[42m\x1b[2Kabcdefgh\x1b[11G");
    term.resize(11, 5);
    assert!(!term.pending_wrap);
    term.process(b"Q");
    assert_eq!(screen(term.grid())[0], "abcdefgh  Q");
}

#[test]
fn text_on_a_row_a_reflow_added_reads_back_unchanged() {
    let text = format!("{}日本", "x".repeat(99));
    let url = format!("https://e.example/{}日本/end", "x".repeat(81));
    for printed in [&text, &url] {
        let mut term = Terminal::with_scrollback(80, 24, 100);
        term.resize(100, 30);
        term.process("\r\n".repeat(24).as_bytes());
        term.process(printed.as_bytes());
        assert_eq!(term.content().trim(), printed);
        if printed == &url {
            let found: Vec<_> = term
                .detect_urls()
                .into_iter()
                .map(|item| match item {
                    DetectedItem::Url(url, ..) => url,
                    other => panic!("{other:?}"),
                })
                .collect();
            assert_eq!(found, std::slice::from_ref(&url));
        }
        term.resize(200, 30);
        assert_eq!(term.content().trim(), printed, "widened");
    }
}

/// Every line of the screen plus history, joined for `contains` checks.
fn everything(term: &Terminal) -> String {
    term.export_text().trim_end().to_string()
}

#[test]
fn a_narrowing_keeps_the_cursor_below_the_output() {
    for (cols, rows, new_cols, new_rows) in [(80, 24, 60, 24), (120, 40, 80, 40), (80, 24, 60, 30)]
    {
        for cap in [100, 0] {
            for alternate in [false, true] {
                let case = format!("{cols}x{rows} to {new_cols}x{new_rows} cap {cap} {alternate}");
                let mut term = Terminal::with_scrollback(cols, rows, cap);
                let lines: Vec<String> = (0..rows + 5)
                    .map(|i| format!("line{i:02} {}", "abcdefghij".repeat(20)))
                    .map(|line| line[..cols - 10].to_string())
                    .collect();
                for line in &lines {
                    term.process(format!("{line}\r\n").as_bytes());
                }
                if alternate {
                    term.process(b"\x1b[?1049h");
                }
                term.resize(new_cols, new_rows);
                if alternate {
                    term.process(b"\x1b[?1049l");
                }
                term.process(b"NEXT");
                let row = cursor(&term).1;
                assert_eq!(screen(term.grid())[row], "NEXT", "{case}");
                // Without history the rows that leave the top are gone.
                let kept = everything(&term);
                let from = if cap > 0 { 0 } else { lines.len() - 3 };
                for line in &lines[from..] {
                    assert!(kept.contains(line.as_str()), "{case}: {line}");
                }
            }
        }
    }
}

#[test]
fn a_narrowing_keeps_a_prompt_on_the_last_row() {
    let mut term = Terminal::with_scrollback(40, 4, 100);
    term.process(format!("{}\r\nb\r\nc\r\n$ ", "a".repeat(30)).as_bytes());
    term.resize(20, 4);
    assert_eq!(screen(term.grid()), ["aaaaaaaaaa", "b", "c", "$"]);
    assert_eq!(cursor(&term), (2, 3));
}

/// At one column a wide character takes one row, without a spacer.
#[test]
fn a_round_trip_through_one_column_keeps_wide_lines_whole() {
    for text in ["a日b", "ab日cd", "日本語", "a 日"] {
        for (cap, rows) in [(100, 20), (100, 2), (0, 20)] {
            let case = format!("{text:?} cap {cap} rows {rows}");
            let mut term = Terminal::with_scrollback(10, 20, cap);
            term.process(text.as_bytes());
            let end = cursor(&term);
            term.resize(1, 20);
            let narrow = everything(&term);
            assert_eq!(narrow, text, "{case} at one column");
            term.resize(10, rows);
            assert_eq!(everything(&term), text, "{case}");
            assert_eq!(cursor(&term), (end.0, 0), "{case}");
        }
    }
}

/// A cursor on a character behind wide ones comes back to it, and an image
/// under a wide line stays under it.
#[test]
fn a_round_trip_through_one_column_keeps_cursor_and_image_places() {
    let mut term = Terminal::with_scrollback(10, 20, 100);
    term.process("日本語x\r\n".as_bytes());
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,q=2,C=1;/wAA/w==\x1b\\");
    term.process(b"\x1b[1;7H");
    term.resize(1, 20);
    assert_eq!(cursor(&term), (0, 3));
    assert_eq!(term.all_graphics()[0].position, (0, 4));
    term.resize(10, 20);
    assert_eq!(screen(term.grid())[0], "日本語x");
    assert_eq!(cursor(&term), (6, 0));
    assert_eq!(term.all_graphics()[0].position, (0, 1));
}
