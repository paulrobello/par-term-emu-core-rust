//! Resizing the way xterm.js resizes its buffers (`Terminal::set_xterm_resize`):
//! the cursor, the saved cursor, the alternate screen, the viewport and images around
//! `Grid::resize_xterm`, and any stream followed by any resizes keeping the grid's invariants.

use crate::graphics::TerminalGraphic;
use crate::grid::Grid;
use crate::terminal::Terminal;
use proptest::prelude::*;

fn terminal(cols: usize, rows: usize, scrollback: usize) -> Terminal {
    let mut term = Terminal::with_scrollback(cols, rows, scrollback);
    term.set_compact_scrollback(true);
    term.set_xterm_resize(true);
    term
}

fn screen(grid: &Grid) -> Vec<String> {
    (0..grid.rows())
        .map(|row| grid.row_text(row).trim_end().to_string())
        .collect()
}

#[test]
fn a_pending_wrap_ends_with_the_cursor_past_the_text() {
    let mut term = terminal(10, 3, 100);
    term.process(b"0123456789");
    term.resize(12, 3);
    assert_eq!((term.cursor().col, term.cursor().row), (10, 0));
    term.process(b"X");
    assert_eq!(screen(term.grid())[..2], ["0123456789X", ""]);

    // Narrower, the line rewraps and the cursor stays behind its text.
    let mut term = terminal(10, 3, 100);
    term.process(b"0123456789");
    term.resize(8, 3);
    assert_eq!((term.cursor().col, term.cursor().row), (2, 1));
    term.process(b"X");
    assert_eq!(screen(term.grid())[..2], ["01234567", "89X"]);
}

#[test]
fn a_resize_to_the_same_size_changes_nothing() {
    let mut term = terminal(10, 3, 100);
    term.process(b"0123456789");
    term.resize(10, 3);
    term.process(b"X");
    assert_eq!(screen(term.grid())[..2], ["0123456789", "X"]);
}

#[test]
fn the_saved_cursor_follows_its_line() {
    let mut term = terminal(10, 5, 100);
    term.process(b"0123456789abcde\r\nx\x1b7\r\n$ ");
    assert_eq!(term.cursor().row, 3);
    term.resize(20, 5);
    assert_eq!((term.cursor().col, term.cursor().row), (2, 2));
    term.process(b"\x1b8Z");
    assert_eq!(screen(term.grid()), ["0123456789abcde", "xZ", "$", "", ""]);
}

#[test]
fn both_screens_keep_their_cursor_lines() {
    let mut term = terminal(10, 4, 100);
    term.process(b"0123456789abcdef\r\n$ ");
    term.process(b"\x1b[?1049h\x1b[4;1Hbottom");
    term.resize(20, 2);
    // The alternate screen drops its top rows to keep the cursor's line.
    assert_eq!(screen(term.alt_grid()), ["", "bottom"]);
    assert_eq!((term.cursor().col, term.cursor().row), (6, 1));
    // The primary screen reflowed underneath, its cursor with it.
    term.process(b"\x1b[?1049lls");
    assert_eq!(screen(term.grid()), ["0123456789abcdef", "$ ls"]);
}

#[test]
fn the_viewport_moves_by_xterms_rules() {
    let mut term = terminal(10, 3, 100);
    for line in 0..20 {
        term.process(format!("{line}\r\n").as_bytes());
    }
    assert_eq!(term.grid().scrollback_len(), 18);
    // A scrolled-back viewport moves up a line per row the screen gains.
    assert_eq!(term.resize_with_viewport(10, 5, 5), 3);
    assert_eq!(term.grid().scrollback_len(), 16);
    // A viewport at the bottom stays there.
    let bottom = term.grid().scrollback_len();
    assert_eq!(term.resize_with_viewport(10, 3, bottom), 18);
}

#[test]
fn images_keep_their_lines() {
    let mut term = terminal(10, 6, 100);
    term.process(b"0123456789abc\r\n");
    // A 2x2 kitty image on the third row.
    term.process(b"\x1b_Ga=T,f=32,s=2,v=2;/////////////////////w==\x1b\\");
    assert_eq!(term.all_graphics().len(), 1);
    assert_eq!(term.all_graphics()[0].position.1, 2);
    // Wider, the wrapped line above joins and the image moves up with its line.
    term.resize(20, 6);
    assert_eq!(term.all_graphics()[0].position.1, 1);
    assert_eq!(term.all_graphics()[0].scroll_offset_rows, 0);
}

/// The images of both screens, in the order they were placed.
fn both_screens(term: &Terminal) -> Vec<TerminalGraphic> {
    let mut images = term.graphics_store().placements_of_both_screens().to_vec();
    images.sort_by_key(|g| g.id);
    images
}

/// A 2x2 kitty image at the cursor.
fn place_image(term: &mut Terminal) {
    term.process(b"\x1b_Ga=T,f=32,s=2,v=2;/////////////////////w==\x1b\\");
}

/// A primary image and an alternate-screen image, each screen's cursor left
/// on its last row, so an 8→4 row resize moves the two buffers differently:
/// the primary pushes its top four lines into scrollback while the
/// alternate's (scrollback-less) top four lines drop away.
fn terminal_with_images_on_both_buffers() -> Terminal {
    let mut term = terminal(10, 8, 100);
    term.process(b"0123456789abc\r\n");
    // The primary image sits on row 2, below the wrapped pair; the primary
    // cursor moves to the last row.
    place_image(&mut term);
    term.process(b"\x1b[8;1H");
    term.process(b"\x1b[?1049h");
    // On the alternate screen: text and an image on the second-to-last row.
    term.process(b"\x1b[7;1Halt");
    place_image(&mut term);
    term
}

#[test]
fn placements_stamp_their_owning_buffer() {
    let mut term = terminal(10, 8, 100);
    place_image(&mut term);
    assert_eq!(
        both_screens(&term)[0].placement.buffer,
        crate::graphics::PlacementBuffer::Primary
    );
    term.process(b"\x1b[?1049h");
    place_image(&mut term);
    assert_eq!(
        both_screens(&term)[1].placement.buffer,
        crate::graphics::PlacementBuffer::Alternate
    );
    term.process(b"\x1b[?1049l");
    place_image(&mut term);
    assert_eq!(
        both_screens(&term)[2].placement.buffer,
        crate::graphics::PlacementBuffer::Primary
    );
}

#[test]
fn a_resize_while_the_alternate_screen_is_shown_moves_each_image_with_its_own_buffer() {
    let mut term = terminal_with_images_on_both_buffers();
    assert_eq!(both_screens(&term)[0].position.1, 2);
    assert_eq!(both_screens(&term)[1].position.1, 6);
    term.resize(10, 4);
    // The alternate screen dropped its top four lines (its text proves it);
    // its image followed them from row 6 to row 2.
    assert_eq!(screen(term.alt_grid())[2], "alt");
    assert_eq!(both_screens(&term)[0].position.1, 2);
    assert_eq!(both_screens(&term)[0].scroll_offset_rows, 0);
    // The primary screen pushed its top four lines into scrollback; its
    // image's top edge went with them even though the alternate screen is
    // shown (rows 0-1 held the wrapped pair).
    assert_eq!(term.grid().scrollback_len(), 4);
    assert_eq!(term.all_scrollback_graphics()[0].scrollback_row, Some(2));
}

#[test]
fn a_resize_while_the_primary_screen_is_shown_moves_each_image_with_its_own_buffer() {
    let mut term = terminal_with_images_on_both_buffers();
    term.process(b"\x1b[?1049l");
    term.resize(10, 4);
    // The alternate screen dropped its top four lines; its image followed.
    assert_eq!(screen(term.alt_grid())[2], "alt");
    assert_eq!(both_screens(&term)[0].position.1, 2);
    // The primary screen pushed its top four lines into scrollback; its
    // image's top edge went with them.
    assert_eq!(term.grid().scrollback_len(), 4);
    assert_eq!(term.all_scrollback_graphics()[0].scrollback_row, Some(2));
}

#[test]
fn a_width_change_moves_only_the_primary_images_while_the_alternate_screen_is_shown() {
    let mut term = terminal_with_images_on_both_buffers();
    term.resize(20, 8);
    // The primary screen rewraps: the wrapped pair above its image joins and
    // the image's line follows onto the joined pair.
    assert_eq!(screen(term.grid())[0], "0123456789abc");
    assert_eq!(both_screens(&term)[0].position.1, 1);
    // The alternate screen never rewraps: its lines stay put, its image
    // with them.
    assert_eq!(screen(term.alt_grid())[6], "alt");
    assert_eq!(both_screens(&term)[1].position.1, 6);
}

#[test]
fn a_legacy_resize_moves_placements_only_with_a_scrolled_screen() {
    let mut term = Terminal::with_scrollback(10, 8, 100);
    term.set_compact_scrollback(true);
    // At the same width the default resize mode reflows nothing: an image
    // moves only when its screen scrolls to keep that screen's cursor line.
    term.process(b"0123456789abc\r\n");
    place_image(&mut term);
    term.process(b"\x1b[?1049h");
    term.process(b"\x1b[6;1Halt");
    place_image(&mut term);
    term.process(b"\x1b[?1049l");
    term.resize(10, 4);
    assert_eq!(both_screens(&term)[0].position.1, 2);
    assert_eq!(both_screens(&term)[0].scroll_offset_rows, 0);
    // The alternate cursor was below the new height, so three rows left.
    assert_eq!(both_screens(&term)[1].position.1, 2);
    assert_eq!(both_screens(&term)[1].scroll_offset_rows, 0);
}

#[test]
fn the_switch_survives_a_reset() {
    let mut term = terminal(10, 3, 100);
    term.process(b"\x1bc0123456789abc\r\n$ ");
    term.resize(20, 3);
    assert_eq!(screen(term.grid())[..2], ["0123456789abc", "$"]);
}

/// Pieces of output that wrap, scroll, move the cursor and switch screens.
fn chunk() -> impl Strategy<Value = Vec<u8>> {
    let fixed: Vec<&'static [u8]> = vec![
        b"\r\n",
        b"\n",
        b"\r",
        b"\x1b[H",
        b"\x1b[5;3H",
        b"\x1b[2J",
        b"\x1b[K",
        b"\x1b7",
        b"\x1b8",
        b"\x1b[?1049h",
        b"\x1b[?1049l",
        b"\x1b[41m  \x1b[K\x1b[0m",
        "\u{6f22}\u{8a9e}".as_bytes(),
        "e\u{301}".as_bytes(),
    ];
    prop_oneof![
        proptest::sample::select(fixed).prop_map(|bytes| bytes.to_vec()),
        "[a-z0-9 ]{1,40}".prop_map(String::into_bytes),
    ]
}

/// What the rest of the engine relies on after a resize.
fn assert_invariants(term: &Terminal) {
    let (cols, rows) = term.size();
    for grid in [term.grid(), term.alt_grid()] {
        assert_eq!((grid.cols(), grid.rows()), (cols, rows));
        for row in 0..rows {
            assert_eq!(grid.row(row).unwrap().len(), cols);
        }
        assert!(grid.blank_past_written_part());
        assert!(grid.scrollback_len() <= grid.max_scrollback());
        for index in 0..grid.scrollback_len() {
            let line = grid.scrollback_line(index).unwrap();
            assert!(
                line.len() <= cols,
                "scrollback line {index} is wider than the screen"
            );
            if grid.is_scrollback_wrapped(index) {
                assert_eq!(line.len(), cols, "wrapped scrollback line {index}");
            }
        }
    }
    assert!(term.cursor().col < cols && term.cursor().row < rows);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn any_stream_and_resizes_keep_the_grid_whole(
        steps in proptest::collection::vec(
            (proptest::collection::vec(chunk(), 1..12), 2usize..30, 1usize..12),
            1..8,
        ),
    ) {
        let mut term = terminal(16, 6, 20);
        for (chunks, cols, rows) in steps {
            for chunk in chunks {
                term.process(&chunk);
            }
            term.resize(cols, rows);
            assert_invariants(&term);
            term.process(b"x\r\n");
        }
    }
}

/// Where `text` ends at `cols`: the row below its first and the column behind
/// its last character, `cols` when it fills the row.
fn end_of(text: &str, cols: usize) -> (usize, usize) {
    let (mut row, mut col) = (0, 0);
    for c in text.chars() {
        let width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
        if col > 0 && col + width > cols {
            row += 1;
            col = 0;
        }
        col += width;
    }
    (row, col)
}

/// `history` numbered lines and then `text`, left with the cursor behind it,
/// on a screen of 6 rows.
fn typed(cols: usize, history: usize, text: &str) -> Terminal {
    let mut term = terminal(cols, 6, 100);
    for line in 0..history {
        term.process(format!("h{line}\r\n").as_bytes());
    }
    term.process(text.as_bytes());
    term
}

/// After `from` -> `to`, what is typed goes behind `text` and the spaces typed
/// after it. Where those reach the end of their last row, the cursor is on the
/// last column instead: a pending wrap ends on resize.
fn assert_typing_goes_behind(from: usize, to: usize, history: usize, text: &str) {
    let mut term = typed(from, history, text);
    term.resize(to, 6);
    // Spaces on an earlier row at `from` are part of the line; the ones typed
    // on its last row are free cells the cursor stands past.
    let (mut before, mut used) = (0, 0);
    for (index, c) in text.char_indices() {
        let width = unicode_width::UnicodeWidthChar::width(c).unwrap_or(1);
        if used > 0 && used + width > from {
            (before, used) = (index, 0);
        }
        used += width;
    }
    let written = &text[..text.trim_end_matches(' ').len().max(before)];
    let gap = text.len() - written.len();
    let col = end_of(written, to).1 + gap;
    let context = format!("{text:?} {from} -> {to}, {history} history lines");
    if col >= to {
        assert_eq!(term.cursor().col, to - 1, "{context}");
        return;
    }
    assert_eq!(term.cursor().col, col, "{context}");
    term.process(b"Q");
    let lines: String = (0..history).map(|line| format!("h{line}\n")).collect();
    assert_eq!(
        term.grid().export_text_buffer().trim_end(),
        format!("{lines}{text}Q"),
        "{context}"
    );
}

/// v2-01
#[test]
fn typing_after_a_width_change_goes_behind_the_wrapped_line() {
    for text in [
        "abcdefghijkl",
        "\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16}\u{754c}",
        "ab\u{4e16}cd\u{754c}efg\u{4e16}h",
        "abcdefghijkl ",
        "abcdefghi   ",
        "\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16} ",
    ] {
        for from in [7, 10] {
            for to in 4..=30 {
                for history in [0, 8] {
                    if from != to {
                        assert_typing_goes_behind(from, to, history, text);
                    }
                }
            }
        }
    }
}

/// v2-02
#[test]
fn a_narrowing_below_the_cursor_column_keeps_it_behind_the_line() {
    for to in 5..20 {
        if to == 6 || to == 12 {
            continue;
        }
        assert_typing_goes_behind(20, to, 0, "abcdefghijkl");
    }
    // The head of the cursor's line is trimmed off a full history.
    let mut term = terminal(10, 3, 1);
    term.process("abcdefghij".repeat(6).as_bytes());
    term.resize(4, 3);
    assert_invariants(&term);
}

/// v2-03
#[test]
fn a_resize_to_the_length_of_the_line_keeps_the_cursor_at_its_end() {
    for text in ["abcdefghijkl", "abcdefghij\u{4e16}"] {
        for from in [10, 20] {
            for to in [11, 12, 13] {
                let mut term = typed(from, 0, text);
                term.resize(to, 6);
                let (row, col) = end_of(text, to);
                assert_eq!(
                    (term.cursor().col, term.cursor().row),
                    (col.min(to - 1), row),
                    "{text:?} {from} -> {to}"
                );
            }
        }
    }
}

fn char_under_cursor(term: &Terminal) -> char {
    let cursor = term.cursor();
    term.grid()
        .get(cursor.col, cursor.row)
        .map_or('\0', |c| c.c)
}

/// v2-14
#[test]
fn a_cursor_inside_its_wrapped_line_stays_on_its_character() {
    let text = "abcdefghijklmnopqrstuvwxy";
    for history in [0, 8] {
        for (up, col) in [(2, 3), (1, 3), (0, 3), (2, 0)] {
            for to in [7, 14, 30] {
                let mut term = typed(10, history, text);
                if up > 0 {
                    term.process(format!("\x1b[{up}A").as_bytes());
                }
                term.process(format!("\x1b[{}G", col + 1).as_bytes());
                let under = char_under_cursor(&term);
                term.resize(to, 6);
                assert_eq!(
                    char_under_cursor(&term),
                    under,
                    "{up} up, column {col}, 10 -> {to}, {history} history lines"
                );
            }
        }
    }
}

#[test]
fn a_height_change_leaves_the_cursor_of_a_wrapped_line() {
    let mut term = typed(
        10,
        0,
        "\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16}\u{754c}\u{4e16}\x1b[3G",
    );
    let before = (term.cursor().col, term.cursor().row);
    term.resize(10, 8);
    assert_eq!((term.cursor().col, term.cursor().row), before);
}

#[test]
fn one_column_keeps_the_line_and_its_cursor() {
    for text in ["abcdefgh", "a\u{4e16}b\u{754c}c"] {
        let mut term = typed(6, 0, text);
        term.resize(1, 6);
        assert_invariants(&term);
        term.resize(20, 6);
        assert_eq!(term.grid().export_text_buffer().trim_end(), text);
        assert_eq!(char_under_cursor(&term), text.chars().last().unwrap());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    #[test]
    fn the_cursors_character_stays_under_it(
        wide in proptest::collection::vec(proptest::bool::ANY, 1..40),
        from in 2usize..20,
        to in 1usize..25,
        history in 0usize..8,
        scrollback in proptest::sample::select(vec![0usize, 3, 100]),
        pick in 0usize..40,
    ) {
        // Every character of the line is its own.
        let text: Vec<char> = wide
            .iter()
            .enumerate()
            .map(|(i, &wide)| {
                let base = if wide { 0x4e00 } else { 0x100 };
                char::from_u32(base + i as u32).unwrap()
            })
            .collect();
        let mut term = terminal(from, 6, scrollback);
        for line in 0..history {
            term.process(format!("{line}\r\n").as_bytes());
        }
        term.process(text.iter().collect::<String>().as_bytes());
        let find = |term: &Terminal, c: char| {
            (0..6).find_map(|row| {
                (0..term.size().0)
                    .find(|&col| term.grid().get(col, row).is_some_and(|cell| cell.c == c))
                    .map(|col| (col, row))
            })
        };
        let target = text[pick % text.len()];
        if let Some((col, row)) = find(&term, target) {
            term.process(format!("\x1b[{};{}H", row + 1, col + 1).as_bytes());
            term.resize(to, 6);
            assert_invariants(&term);
            let whole = term.grid().export_text_buffer().contains(text[0]);
            if let Some(at) = find(&term, target).filter(|_| whole) {
                prop_assert_eq!((term.cursor().col, term.cursor().row), at);
            }
        }
    }
}

#[test]
fn an_unlimited_history_keeps_its_lines_through_resizes() {
    let mut term = terminal(20, 5, usize::MAX);
    for line in 0..100 {
        term.process(format!("line {line:02} abcdefg\r\n").as_bytes());
    }
    for (cols, rows) in [(10, 5), (30, 5), (30, 8), (30, 3)] {
        term.resize(cols, rows);
        assert_eq!(
            term.export_text().matches("line ").count(),
            100,
            "at {cols}x{rows}"
        );
    }
}

#[test]
fn a_printed_space_before_a_wrapping_wide_character_survives() {
    let text = "hello \u{65e5}\u{672c} end";
    let mut term = terminal(20, 6, 100);
    term.process(text.as_bytes());
    for cols in [6, 20] {
        term.resize(cols, 6);
        assert_eq!(term.export_text().trim_end(), text, "at {cols} columns");
    }
}

#[test]
fn a_saved_wrap_ends_when_its_column_leaves_the_edge() {
    // (saved on the alternate screen, new size, the wrap is still pending)
    for alt in [false, true] {
        for (cols, rows, kept) in [(14, 4, false), (8, 4, false), (10, 6, true), (10, 3, true)] {
            let mut source = terminal(10, 4, 50);
            if alt {
                source.process(b"\x1b[?1049h\x1b[H");
            }
            source.process(b"0123456789\x1b7");
            source.resize(cols, rows);
            let mut replay = terminal(cols, rows, 50);
            replay.process(source.export_screen_restore_sequence().as_bytes());
            let what = format!("alt {alt}, {cols}x{rows}");
            for term in [&mut source, &mut replay] {
                term.process(b"\x1b8");
            }
            if (cols, rows) == (10, 6) || (cols, rows) == (10, 3) {
                assert_eq!(source.pending_wrap, kept, "{what}");
            }
            assert_eq!(source.pending_wrap, replay.pending_wrap, "{what}");
            for term in [&mut source, &mut replay] {
                term.process(b"X");
            }
            assert_eq!(
                (source.cursor().col, source.cursor().row),
                (replay.cursor().col, replay.cursor().row),
                "{what}"
            );
            assert_eq!(
                screen(source.active_grid()),
                screen(replay.active_grid()),
                "{what}"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// Width changes that lose no rows give the printed text back.
    #[test]
    fn printed_spaces_and_wide_characters_round_trip(
        text in "[a \u{65e5}]{0,40}z",
        widths in proptest::collection::vec(2usize..24, 1..6),
    ) {
        let mut term = terminal(20, 60, 100);
        term.process(text.as_bytes());
        for cols in widths.into_iter().chain([20]) {
            term.resize(cols, 60);
            let got = term.export_text();
            prop_assert_eq!(got.trim_end(), text.as_str(), "at {} columns", cols);
        }
    }
}

/// Every wide character on screen and in history has its right half.
fn assert_pairs(grid: &Grid, context: &str) {
    let history = (0..grid.scrollback_len()).map(|i| grid.scrollback_line(i).unwrap());
    let screen = (0..grid.rows()).map(|row| grid.row(row).unwrap());
    for (index, cells) in history.chain(screen).enumerate() {
        for (col, cell) in cells.iter().enumerate() {
            if cell.flags.wide_char() && grid.cols() > 1 {
                let spacer = cells.get(col + 1);
                assert!(
                    spacer.is_some_and(|s| s.flags.wide_char_spacer() && s.border_id() == 0),
                    "line {index} column {col} {context}"
                );
            }
        }
    }
}

#[test]
fn wide_characters_come_back_from_one_column_whole() {
    for text in [
        "\u{65e5}",
        "ab\u{65e5}",
        "\u{65e5}\u{672c}\u{8a9e}",
        "a \u{65e5}y",
    ] {
        let mut term = terminal(12, 8, 50);
        term.process(format!("{text}\r\nend").as_bytes());
        for cols in [1, 12, 1, 3, 1, 12] {
            term.resize(cols, 8);
            assert_pairs(term.grid(), &format!("of {text:?} at {cols}"));
        }
        assert_eq!(term.export_text().trim_end(), format!("{text}\nend"));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(600))]

    /// Width changes through one column lose no text and no half of a pair.
    #[test]
    fn lines_survive_trips_through_one_column(
        lines in proptest::collection::vec("[a \u{65e5}]{0,20}z", 1..5),
        widths in proptest::collection::vec(
            prop_oneof![Just(1usize), 2usize..24], 1..7),
        rows in proptest::sample::select(vec![3usize, 200]),
    ) {
        // A history line does not say that a space in its last column was
        // printed, at any width, so lines that reach history hold none.
        let lines: Vec<String> = lines
            .into_iter()
            .map(|line| if rows == 3 { line.replace(' ', "b") } else { line })
            .collect();
        let text = lines.join("\r\n");
        let mut term = terminal(20, rows, 1000);
        term.process(text.as_bytes());
        for cols in widths.into_iter().chain([1, 20]) {
            term.resize(cols, rows);
            assert_pairs(term.grid(), &format!("at {cols}"));
        }
        let got = term.export_text();
        prop_assert_eq!(got.trim_end(), lines.join("\n"));
    }
}
