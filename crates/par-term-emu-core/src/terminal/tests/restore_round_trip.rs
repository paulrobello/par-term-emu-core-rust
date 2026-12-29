//! A terminal fed the restore sequence behaves like the one it came from
//! (sb-03).

use crate::terminal::Terminal;

fn state(term: &Terminal) -> impl PartialEq + std::fmt::Debug {
    let grid = term.active_grid();
    (
        (0..term.size().1)
            .map(|r| grid.row(r).unwrap().to_vec())
            .collect::<Vec<_>>(),
        (term.cursor.col, term.cursor.row, term.cursor.visible),
        term.pending_wrap,
        term.alt_screen_active,
        (
            term.modes.auto_wrap,
            term.modes.insert_mode,
            term.modes.origin_mode,
            term.modes.line_feed_new_line_mode,
            term.modes.char_protected,
        ),
        (
            term.margins.scroll_region_top,
            term.margins.scroll_region_bottom,
            term.margins.use_lr_margins,
            term.left_right_margins(),
        ),
        term.tab_stops.clone(),
        (term.attrs.fg, term.attrs.bg, term.attrs.flags),
    )
}

#[track_caller]
fn round_trip(before: &[u8], after: &[u8]) {
    let mut live = Terminal::with_scrollback(20, 6, 50);
    live.process(before);
    let restore = live.export_screen_restore_sequence();
    let mut joiner = Terminal::with_scrollback(20, 6, 50);
    joiner.process(restore.as_bytes());
    let name = String::from_utf8_lossy(before).into_owned();
    assert_eq!(state(&joiner), state(&live), "{name:?} at the join");
    live.process(after);
    joiner.process(after);
    assert_eq!(state(&joiner), state(&live), "{name:?} after more output");
}

#[test]
fn the_main_screen_cursor_under_the_alternate_screen() {
    let shell = b"$ ls\r\na b c\r\n$ vim\r\n\x1b[?1049h\x1b[2J\x1b[HVIM";
    round_trip(shell, b"\x1b[?1049l$ ");
    // Entered without saving, and with nothing saved.
    round_trip(b"one\r\ntwo\x1b[?47h\x1b[HX", b"\x1b[?47l$ ");
    round_trip(b"one\r\ntwo\x1b[?1047h\x1b[HX", b"\x1b[?1047l$ ");
    // A save on the main screen that is not where the cursor was left.
    round_trip(
        b"\x1b[2;4H\x1b7\x1b[5;2H\x1b[?47h\x1b[HX",
        b"\x1b[?47l\x1b8Y",
    );
    // A DECSC inside the alternate screen is that screen's own.
    round_trip(b"ab\x1b[?1049h\x1b[3;3H\x1b7\x1b[1;1H", b"\x1b[?1049lZ");
    // The position the alternate screen keeps for its next visit.
    round_trip(b"\x1b[?47h\x1b[4;7H\x1b[?47l\x1b[2;2H", b"\x1b[?47hQ");
}

#[test]
fn margins_saved_cursor_charsets_and_modes() {
    round_trip(
        b"\x1b[?69h\x1b[5;12s\x1b[3;7Hmid",
        b"\r\nNEXT and some more",
    );
    round_trip(
        b"\x1b[31;1m\x1b[4;9H\x1b7\x1b[0m\x1b[1;1Htop",
        b"\x1b8RESTORED",
    );
    round_trip(b"\x1b(0lqqqk\r\n", b"x   x");
    round_trip(b"\x1b)0\x0eab\r\n", b"qq\x0fqq");
    round_trip(b"\x1b[?7l", b"wwwwwwwwwwwwwwwwwwwwwwwwww");
    round_trip(b"abcdef\x1b[4h\x1b[1;2H", b"XYZ");
    round_trip(b"\x1b[20h", b"a\nb");
    round_trip(b"\x1b[3g\x1b[1;5H\x1bH\r", b"a\tb");
    round_trip(b"\x1b[31m", b"red");
    round_trip(b"\x1b[1\"q", b"kept\x1b[1;1H\x1b[?2J");
    round_trip(
        b"\x1b[2;5r\x1b[?69h\x1b[4;15s\x1b[?6h\x1b[2;3H",
        b"here\r\nthere",
    );
}

#[test]
fn a_pending_wrap() {
    round_trip(b"\x1b[3;1Hwwwwwwwwwwwwwwwwwwww", b"next");
    round_trip(b"\x1b[6;1H\x1b[32mwwwwwwwwwwwwwwwwwwww\x1b[0m", b"next");
    round_trip("\x1b[3;19H\u{4E00}".as_bytes(), b"next");
    round_trip(b"\x1b[?69h\x1b[3;8s\x1b[2;3Hsixchr", b"next");
    round_trip(b"\x1b[4h\x1b[2;1Hwwwwwwwwwwwwwwwwwwwq", b"next");
}

#[test]
fn a_default_terminal_exports_what_it_did_before() {
    let term = Terminal::new(20, 6);
    assert_eq!(
        term.export_screen_restore_sequence(),
        "\x1b[H\x1b[1;1H\x1b[0m"
    );
}

#[test]
fn nothing_saved_stays_nothing_saved() {
    round_trip(b"one\r\ntwo\x1b[?47h\x1b[3;3H", b"\x1b[?47l\x1b[5;5H\x1b8Z");
}

#[test]
fn the_restore_sequence_suits_hosts_that_are_not_this_terminal() {
    // DECSLRM reads as "save cursor" where margins are not implemented.
    let mut term = Terminal::new(20, 6);
    term.process(b"\x1b[4;9H\x1b7\x1b[?69h\x1b[3;12s");
    let restore = term.export_screen_restore_sequence();
    assert!(restore.find("\x1b[3;12s").unwrap() < restore.find("\x1b7").unwrap());
    // Mode 47 does not clear the screen it shows.
    let mut term = Terminal::new(20, 6);
    term.process(b"main\x1b[?47h\x1b[HX");
    assert!(term
        .export_screen_restore_sequence()
        .contains("\x1b[?47h\x1b[2J"));
}

#[test]
fn a_save_made_on_the_alternate_screen_survives_leaving_it() {
    round_trip(
        b"\x1b[?47h\x1b[4;8H\x1b[33m\x1b7\x1b[0m\x1b[?47l\x1b[1;1H",
        b"\x1b8Z",
    );
}

#[test]
fn every_pen_attribute_survives() {
    for sgr in [
        "1",
        "2",
        "3",
        "4",
        "4:2",
        "4:3",
        "4:4",
        "4:5",
        "5",
        "7",
        "8",
        "9",
        "53",
        "4:3;58;2;10;20;30",
        "4;58;5;9",
        "38;2;1;2;3;48;5;200",
        "91;103",
    ] {
        let pen = format!("\x1b[{sgr}m");
        round_trip(pen.as_bytes(), b"text");
        // On a cell already on screen.
        round_trip(format!("{pen}ab").as_bytes(), b"cd");
    }
}

#[test]
fn the_alternate_screen_is_blank_whatever_pen_was_saved() {
    let mut term = Terminal::new(20, 6);
    term.process(b"\x1b[3;3H\x1b[44m\x1b7\x1b[0m\x1b[?47h\x1b[HX");
    assert!(term
        .export_screen_restore_sequence()
        .contains("\x1b[?1049h\x1b[0m\x1b[2J"));
}

#[test]
fn the_saved_state_survives() {
    let probe: &[u8] = b"\x1b8q\x1b[?2JX\x1b[Hq";
    for setup in [
        // charsets and SO in the slot, plain text on screen
        "plain\x1b[2;3H\x1b)0\x0e\x1b7\x0f\x1b)Btext",
        "\x1b(0\x1b7\x1b(Btext",
        "\x1b[1\"q\x1b7\x1b[0\"qtext",
        // a pending wrap in the slot
        "abcdefghijklmnopqrst\x1b7\x1b[3;3H",
        "\x1b[31mabcdefghijklmnopqrst\x1b7\x1b[0m",
        // origin mode in the slot, under a top margin
        "\x1b[2;5r\x1b[?6h\x1b[2;4H\x1b7\x1b[?6l\x1b[H",
        "\x1b[2;5r\x1b[?6h\x1b[2;4H\x1b7",
        // saved on the main screen, under the alternate one
        "\x1b)0\x0e\x1b[2;3H\x1b[?1049h\x0f\x1b)Bapp",
        "abcdefghijklmnopqrst\x1b[?1049h\x1b[Happ",
        "\x1b[?6h\x1b[3;3H\x1b7\x1b[?6l\x1b[H\x1b[?47happ",
    ] {
        round_trip(setup.as_bytes(), probe);
        round_trip(setup.as_bytes(), b"\x1b[?47l\x1b8q\x1b[?2JX");
    }
}

#[test]
fn both_saved_slots_survive() {
    let primary = "\x1b)0\x0e\x1b[31m\x1b[2;4H\x1b7\x0f\x1b)B\x1b[0m\x1b[3;3H";
    let alternate = "\x1b(0\x1b[1\"q\x1b[?6h\x1b[4;6H\x1b7\x1b[?6l\x1b(B\x1b[0\"q";
    for setup in [
        // on the alternate screen, and back on the primary
        format!("{primary}\x1b[?47h{alternate}\x1b[Happ"),
        format!("{primary}\x1b[?47h{alternate}\x1b[?47lmain"),
        format!("{primary}\x1b[?1049h{alternate}"),
    ] {
        for after in [
            &b"\x1b8q\x1b[?2JX"[..],
            b"\x1b[?47l\x1b8q\x1b[?2JX",
            b"\x1b[?47h\x1b8q\x1b[?2JX",
            b"\x1b[?1049lq",
        ] {
            round_trip(setup.as_bytes(), after);
        }
    }
}

/// History lines keep their old width across a narrowing resize, so they
/// take more rows on the joiner than they are lines (CORE-06).
#[test]
fn history_wider_than_the_screen_leaves_the_visible_screen() {
    for (before, after) in [(20, 10), (20, 7), (40, 13), (10, 30), (21, 9), (20, 20)] {
        for (lines, wide) in [(26, false), (26, true), (7, false), (80, true)] {
            let case = format!("{before}->{after}, {lines} lines, wide {wide}");
            let mut live = Terminal::with_scrollback(before, 24, 1000);
            for n in 0..lines {
                let line = if wide {
                    format!("{n:02}{}", "漢".repeat((before - 2) / 2))
                } else {
                    format!("{n:02}{}", "a".repeat(before - 2))
                };
                live.process(line.as_bytes());
                live.process(b"\r\n");
            }
            live.process(b"\x1b[2J\x1b[H$ ");
            live.resize(after, 24);

            let restore = live.export_screen_restore_sequence();
            let mut joiner = Terminal::with_scrollback(after, 24, 1000);
            joiner.process(restore.as_bytes());

            for row in 0..24 {
                let cells = |t: &Terminal| t.active_grid().row(row).unwrap().to_vec();
                assert_eq!(cells(&joiner), cells(&live), "{case}: row {row}");
            }
            // Every history line arrives once, with no blank rows added.
            let text = |t: &Terminal| {
                let grid = t.active_grid();
                (0..grid.scrollback_len())
                    .flat_map(|i| grid.scrollback_line(i).unwrap().iter())
                    .filter(|c| !c.flags.wide_char_spacer() && c.c != ' ')
                    .map(|c| c.c)
                    .collect::<String>()
            };
            assert_eq!(text(&joiner), text(&live), "{case}: history");
            let grid = joiner.active_grid();
            for i in 0..grid.scrollback_len() {
                assert!(
                    grid.scrollback_line(i).unwrap().iter().any(|c| c.c != ' '),
                    "{case}: blank history row {i}"
                );
            }
        }
    }
}

#[test]
fn protected_cells_stay_protected() {
    let erase = b"\x1b[?2J";
    round_trip("\x1b[1\"qKE\u{4e16}P\x1b[0\"q gone".as_bytes(), erase);
    round_trip(
        b"\x1b[1\"qKEEP\x1b[0\"q gone\x1b[2;1Hab\x1b[1\"qcd",
        b"\x1b[?2K\x1b[?2J",
    );
    // Both screens.
    round_trip(
        b"\x1b[1\"qMAIN\x1b[0\"q x\x1b[?1049h\x1b[1\"qALT\x1b[0\"q y",
        b"\x1b[?2J\x1b[?1049l\x1b[?2J",
    );
    // A wrap left pending on a protected cell.
    round_trip(b"\x1b[1;17H\x1b[1\"qLAST\x1b[0\"q", b"\x1b[?2J+");

    let mut live = Terminal::with_scrollback(20, 6, 50);
    live.process(b"\x1b[1\"qKEEP\x1b[0\"q gone");
    live.process(&b"\r\n".repeat(8));
    let mut joiner = Terminal::with_scrollback(20, 6, 50);
    joiner.process(live.export_screen_restore_sequence().as_bytes());
    let guarded = |term: &Terminal| -> Vec<bool> {
        let line = term.active_grid().scrollback_line(0).unwrap();
        line.iter().take(9).map(|c| c.flags().guarded()).collect()
    };
    assert_eq!(guarded(&joiner), guarded(&live));
}
