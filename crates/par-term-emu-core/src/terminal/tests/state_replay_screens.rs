//! A replay carries both screens, whichever one is shown.

use crate::terminal::Terminal;

fn state(term: &Terminal) -> impl PartialEq + std::fmt::Debug {
    let rows = |grid: &crate::grid::Grid| {
        (0..term.size().1)
            .map(|r| grid.row(r).unwrap().to_vec())
            .collect::<Vec<_>>()
    };
    let saves = [0, 1].map(|screen| {
        let slot = &term.saved_state[screen];
        (
            slot.saved_cursor.map(|c| (c.col, c.row)),
            slot.saved_dec.pending_wrap,
        )
    });
    (
        rows(&term.grid),
        rows(&term.alt_grid),
        (term.cursor.col, term.cursor.row),
        term.pending_wrap,
        term.alt_screen_active,
        saves,
    )
}

#[track_caller]
fn round_trip(before: &str) {
    for after in [
        "Q",
        "\x1b[?47hQ",
        "\x1b[?47lQ",
        "\x1b[?47h\x1b8Q",
        "\x1b[?47l\x1b8Q",
        "\x1b[?1049lQ",
        "\x1b[?1049hQ\x1b[?1049lR",
    ] {
        let mut live = Terminal::with_scrollback(20, 6, 50);
        live.process(before.as_bytes());
        let mut joiner = Terminal::with_scrollback(20, 6, 50);
        joiner.process(live.export_screen_restore_sequence().as_bytes());
        assert_eq!(state(&joiner), state(&live), "{before:?} at the join");
        live.process(after.as_bytes());
        joiner.process(after.as_bytes());
        assert_eq!(state(&joiner), state(&live), "{before:?} then {after:?}");
    }
}

#[test]
fn the_hidden_alternate_screen_is_replayed() {
    round_trip("main\x1b[?47h\x1b[3;1H\x1b[41mKEPT\x1b[0m\x1b[?47l");
    // Its own save, and the position it was left at.
    round_trip("main\x1b[?47h\x1b[2;2HA\x1b7\x1b[5;5HB\x1b[?47l\x1b[1;3H");
    // Text at the home position only, and a full-screen app that has quit.
    round_trip("\x1b[?47hHOME\x1b[H\x1b[?47l");
    round_trip("sh\r\n\x1b[?1049h\x1b[2;1Hvim\x1b[?1049l$ ");
    // A wrap saved on the hidden screen, and one pending on the shown one.
    round_trip("\x1b[?47habcdefghijklmnopqrst\x1b7\x1b[?47l\x1b[3;1Habcdefghijklmnopqrst");
}

#[test]
fn hidden_rows_with_wide_and_narrow_emoji_are_replayed() {
    // A wide character wrapped off the last column, and emoji whose width
    // the table and the cell can disagree on.
    round_trip("\x1b[?47habcdefghijklmnopqrs\u{65e5}x\x1b[?47l");
    round_trip("\x1b[?47h\u{2764}\u{fe0f}a \u{263a}b \u{1f600}c\x1b[?47l");
}

#[test]
fn the_hidden_main_screen_is_replayed() {
    round_trip("one\r\ntwo\x1b[?47h\x1b[4;4HALT");
    round_trip("one\r\ntwo\x1b[?1049h\x1b[4;4HALT");
    // A main save away from the main cursor, and a saved and a live wrap.
    round_trip("\x1b[2;4H\x1b7\x1b[5;2H\x1b[?47h\x1b[HX");
    round_trip("abcdefghijklmnopqrst\x1b7\x1b[?47h\x1b[2;1Habcdefghijklmnopqrst");
}

#[test]
fn a_saved_wrap_on_a_screen_without_columns_exports_without_panicking() {
    let mut term = Terminal::new(0, 2);
    term.saved_state[0].saved_cursor = Some(crate::cursor::Cursor::new());
    term.saved_state[0].saved_dec.pending_wrap = true;
    term.export_screen_restore_sequence();
}

#[test]
fn hidden_rows_replace_what_a_used_target_held() {
    let mut live = Terminal::new(20, 6);
    live.process(b"\x1b[?47h\x1b[3;1HNEW\x1b[?47l");
    let mut used = Terminal::new(20, 6);
    used.process(b"\x1b[?47h\x1b[5;1HSTALE\x1b[?47l");
    used.process(live.export_screen_restore_sequence().as_bytes());
    assert_eq!(used.alt_grid.row_text(4).trim_end(), "");
    assert_eq!(used.alt_grid.row_text(2).trim_end(), "NEW");
}
