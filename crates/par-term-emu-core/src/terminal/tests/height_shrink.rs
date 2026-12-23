//! A height-only shrink keeps the cursor's line: rows below the cursor go
//! first, then rows leave from the top, as in xterm (`screen.c`,
//! `Reallocate` and `ScreenResize`) and xterm.js (`Buffer.resize`).

use crate::terminal::{Terminal, TriggerEngine};

fn lines(term: &Terminal) -> Vec<String> {
    let grid = term.active_grid();
    (0..grid.rows())
        .map(|r| text(grid.row(r).unwrap()))
        .collect()
}

fn history(term: &Terminal) -> Vec<String> {
    let grid = term.grid();
    (0..grid.scrollback_len())
        .map(|r| text(grid.scrollback_line(r).unwrap()))
        .collect()
}

fn text(cells: &[crate::cell::Cell]) -> String {
    cells
        .iter()
        .map(|c| c.c)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// `count` numbered lines and a prompt on the row after them.
fn prompted(rows: usize, scrollback: usize, count: usize) -> Terminal {
    let mut term = Terminal::with_scrollback(20, rows, scrollback);
    for i in 1..=count {
        term.process(format!("LINE-{i:02}\r\n").as_bytes());
    }
    term.process(b"$ ");
    term
}

fn cursor(term: &Terminal) -> (usize, usize) {
    (term.cursor().col, term.cursor().row)
}

#[test]
fn the_prompt_row_stays_and_the_top_row_enters_scrollback() {
    let mut term = prompted(24, 1000, 23);
    term.resize(20, 23);
    assert_eq!(history(&term), ["LINE-01"]);
    assert_eq!(lines(&term)[0], "LINE-02");
    assert_eq!(lines(&term)[22], "$");
    assert_eq!(cursor(&term), (2, 22));
}

#[test]
fn blank_rows_below_the_cursor_go_first() {
    let mut term = prompted(10, 100, 2);
    term.resize(20, 4);
    assert!(history(&term).is_empty());
    assert_eq!(cursor(&term), (2, 2));
    // Then the top, for what the blanks did not cover.
    term.resize(20, 2);
    assert_eq!(history(&term), ["LINE-01"]);
    assert_eq!(lines(&term), ["LINE-02", "$"]);
}

#[test]
fn rows_below_the_cursor_are_dropped_even_when_written() {
    let mut term = prompted(5, 100, 4);
    term.process(b"\x1b[3;1H");
    term.resize(20, 3);
    assert!(history(&term).is_empty());
    assert_eq!(lines(&term), ["LINE-01", "LINE-02", "LINE-03"]);
}

#[test]
fn the_alternate_screen_keeps_its_cursor_row_without_scrollback() {
    let mut term = prompted(5, 100, 2);
    term.process(b"\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne\x1b7");
    term.resize(20, 3);
    assert_eq!(lines(&term), ["c", "d", "e"]);
    assert_eq!(cursor(&term), (1, 2));
    assert_eq!(term.alt_grid.scrollback_len(), 0);
    term.process(b"\x1b[H\x1b8");
    assert_eq!(cursor(&term), (1, 2));
}

#[test]
fn a_hidden_primary_screen_keeps_its_prompt() {
    let mut term = prompted(5, 100, 4);
    term.process(b"\x1b[?1049happ");
    term.resize(20, 3);
    term.process(b"\x1b[?1049l");
    assert_eq!(history(&term), ["LINE-01", "LINE-02"]);
    assert_eq!(lines(&term), ["LINE-03", "LINE-04", "$"]);
    assert_eq!(cursor(&term), (2, 2));
}

#[test]
fn a_hidden_alternate_screen_keeps_its_cursor_row() {
    let mut term = prompted(5, 100, 0);
    term.process(b"\x1b[?47h\x1b[5;1Hz\x1b[?47l");
    term.resize(20, 3);
    term.process(b"\x1b[?47h");
    assert_eq!(lines(&term)[2], "z");
}

#[test]
fn without_scrollback_the_top_rows_are_dropped() {
    let mut term = prompted(5, 0, 4);
    term.resize(20, 3);
    assert!(history(&term).is_empty());
    assert_eq!(lines(&term), ["LINE-03", "LINE-04", "$"]);
    assert_eq!(cursor(&term), (2, 2));
}

#[test]
fn a_full_scrollback_drops_its_oldest_lines() {
    let mut term = prompted(5, 3, 7);
    term.resize(20, 3);
    assert_eq!(history(&term), ["LINE-03", "LINE-04", "LINE-05"]);
    assert_eq!(lines(&term), ["LINE-06", "LINE-07", "$"]);
}

#[test]
fn the_saved_cursor_moves_with_its_line_and_keeps_its_wrap() {
    // Saved on row 3 with a wrap pending, then on to the last row.
    let mut term = prompted(5, 100, 0);
    term.process(b"\x1b[3;1Habcdefghijklmnopqrst\x1b7\x1b[5;1H");
    term.resize(20, 3);
    term.process(b"\x1b8X");
    assert_eq!(lines(&term), ["abcdefghijklmnopqrst", "X", ""]);

    // A save in a row that left goes to the top.
    let mut term = prompted(5, 100, 4);
    term.process(b"\x1b[1;4H\x1b7\x1b[5;3H");
    term.resize(20, 3);
    term.process(b"\x1b8");
    assert_eq!(cursor(&term), (3, 0));
}

#[test]
fn zones_wrap_flags_and_the_scroll_count_follow() {
    let mut term = Terminal::with_scrollback(5, 4, 100);
    term.process(b"abcdefg\r\n\x1b]133;A\x07$ \r\nz");
    let prompt_row = |term: &Terminal| {
        let zone = term.grid().zones().last().unwrap();
        zone.abs_row_start - (term.grid().total_lines_scrolled() - term.grid().scrollback_len())
    };
    assert_eq!(prompt_row(&term), 2);
    term.resize(5, 2);
    assert_eq!(term.grid().total_lines_scrolled(), 2);
    assert!(term.grid().is_scrollback_wrapped(0));
    // The same line, now counted from the start of the scrollback.
    assert_eq!(prompt_row(&term), 2);
    assert_eq!(lines(&term), ["$", "z"]);
}

#[test]
fn growing_pulls_nothing_back_and_a_second_shrink_pushes_nothing() {
    let mut term = prompted(5, 100, 4);
    term.resize(20, 3);
    term.resize(20, 5);
    assert_eq!(history(&term).len(), 2);
    assert_eq!(lines(&term), ["LINE-03", "LINE-04", "$", "", ""]);
    term.resize(20, 3);
    assert_eq!(history(&term).len(), 2);
}

fn kitty_image(term: &mut Terminal, row: usize) {
    term.process(
        format!("\x1b[{row};1H\x1b_Ga=T,q=2,C=1,i={row},f=32,s=1,v=1;/////w==\x1b\\").as_bytes(),
    );
}

#[test]
fn images_follow_their_screen() {
    let mut term = prompted(5, 100, 4);
    kitty_image(&mut term, 4);
    term.process(b"\x1b[5;3H\x1b[?1049h");
    kitty_image(&mut term, 2);
    term.process(b"\x1b[H");
    term.resize(20, 3);
    let mut rows: Vec<_> = term
        .graphics
        .graphics_store
        .placements_of_both_screens()
        .iter()
        .map(|g| (g.kitty_image_id, g.position.1))
        .collect();
    rows.sort();
    // The primary image moved up two rows with its line. The alternate
    // cursor was at the top, so nothing moved there.
    assert_eq!(rows, [(Some(2), 1), (Some(4), 1)]);
}

#[test]
fn an_image_that_leaves_with_its_line_enters_scrollback() {
    let mut term = prompted(5, 100, 4);
    kitty_image(&mut term, 1);
    term.process(b"\x1b[5;3H");
    term.resize(20, 3);
    let store = &term.graphics.graphics_store;
    assert!(store.all_graphics().is_empty());
    assert_eq!(store.all_scrollback_graphics()[0].scrollback_row, Some(0));
}

#[test]
fn a_width_change_with_it_still_rewraps_from_the_top() {
    let mut term = prompted(5, 100, 4);
    term.resize(30, 3);
    assert_eq!(lines(&term), ["LINE-03", "LINE-04", "$"]);
}

#[test]
fn the_xterm_resize_path_already_keeps_the_prompt() {
    let mut term = prompted(5, 100, 4);
    term.set_xterm_resize(true);
    term.resize(20, 3);
    assert_eq!(history(&term), ["LINE-01", "LINE-02"]);
    assert_eq!(lines(&term), ["LINE-03", "LINE-04", "$"]);
}

#[test]
fn alternate_images_follow_only_the_alternate_screen() {
    let mut term = prompted(5, 100, 4);
    term.process(b"\x1b[1;1H\x1b[?1049h");
    kitty_image(&mut term, 1);
    kitty_image(&mut term, 4);
    term.process(b"\x1b[5;1H");
    term.resize(20, 3);
    let store = &term.graphics.graphics_store;
    let rows: Vec<_> = store
        .placements_of_both_screens()
        .iter()
        .map(|g| (g.kitty_image_id, g.position.1))
        .collect();
    assert_eq!(rows, [(Some(4), 1)]);
    // The one that left is gone: the alternate screen has no history.
    assert!(store.all_scrollback_graphics().is_empty());
}

#[test]
fn a_trigger_row_waiting_for_its_scan_is_scanned_before_it_moves() {
    let mut term = Terminal::with_scrollback(20, 5, 100);
    TriggerEngine::add_trigger(&mut term, "t".into(), "needle".into(), vec![]).unwrap();
    term.process(b"needle\r\n\r\n\r\n\r\n$ ");
    term.resize(20, 3);
    let matches = TriggerEngine::poll_trigger_matches(&mut term);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].row, 0);
}

/// Output does not commute with a shrink that moves rows: a mirror has to
/// apply the resize at the same point in the stream as the daemon.
#[test]
fn a_shrink_that_moves_rows_does_not_commute_with_later_output() {
    let seed = b"\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne";
    let mut daemon = Terminal::new(10, 5);
    daemon.process(seed);
    daemon.resize(10, 3);
    daemon.process(b"\x1b[HX");
    let mut late_mirror = Terminal::new(10, 5);
    late_mirror.process(seed);
    late_mirror.process(b"\x1b[HX");
    late_mirror.resize(10, 3);
    assert_eq!(lines(&daemon), ["X", "d", "e"]);
    assert_eq!(lines(&late_mirror), ["X", "b", "c"]);
}

#[test]
fn an_alternate_save_whose_row_left_loses_its_wrap() {
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b[?1049h\x1b[1;1Habcdefghijklmnopqrst\x1b7\x1b[5;1H");
    term.resize(20, 3);
    term.process(b"\x1b8X");
    assert_eq!(cursor(&term).1, 0);
    assert_eq!(lines(&term)[1], "");
}

#[test]
fn a_width_and_height_change_keeps_the_alternate_cursor_row_too() {
    let mut term = Terminal::new(10, 5);
    term.process(b"\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne");
    term.resize(12, 3);
    assert_eq!(lines(&term), ["c", "d", "e"]);
}
