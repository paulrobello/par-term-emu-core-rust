//! What DECSC saves and DECRC brings back (VT510 DECSC/DECRC; xterm
//! `cursor.c` for the pending wrap).

use crate::terminal::Terminal;

fn run(term: &mut Terminal, bytes: &str) {
    term.process(bytes.as_bytes());
}

fn term_after(bytes: &str) -> Terminal {
    let mut term = Terminal::new(10, 6);
    run(&mut term, bytes);
    term
}

fn row(term: &Terminal, row: usize) -> String {
    term.active_grid()
        .row(row)
        .unwrap()
        .iter()
        .map(|c| c.c)
        .collect::<String>()
        .trim_end()
        .to_string()
}

#[test]
fn designated_and_invoked_charsets_are_saved() {
    let term = term_after("\x1b)0\x0e\x1b7\x0f\x1b)B\x1b8q");
    assert_eq!(row(&term, 0), "─");
    let term = term_after("\x1b(0\x1b7\x1b(B\x1b8q");
    assert_eq!(row(&term, 0), "─");
}

#[test]
fn a_pending_wrap_is_saved() {
    let term = term_after("abcdefghij\x1b7\x1b[H\x1b8X");
    assert_eq!(row(&term, 0), "abcdefghij");
    assert_eq!(row(&term, 1), "X");
}

#[test]
fn autowrap_itself_is_not_saved() {
    let term = term_after("\x1b7\x1b[?7l\x1b8abcdefghijk");
    assert_eq!(row(&term, 1), "");
}

#[test]
fn origin_mode_is_saved_and_the_position_is_not_offset_twice() {
    let mut term = term_after("\x1b[2;5r\x1b[?6h\x1b[2;3H\x1b7\x1b[?6l\x1b[H\x1b8");
    assert!(term.origin_mode());
    assert_eq!((term.cursor().col, term.cursor().row), (2, 2));
    run(&mut term, "\x1b[HX");
    assert_eq!(row(&term, 1), "X");
    // Margins moved up since the save: the bottom one bounds the position.
    let term = term_after("\x1b[?6h\x1b[6;1H\x1b7\x1b[1;3r\x1b8");
    assert_eq!(term.cursor().row, 2);
}

#[test]
fn the_selective_erase_attribute_is_saved() {
    let term = term_after("\x1b[1\"q\x1b7\x1b[0\"q\x1b8P\x1b[H\x1b[?2J");
    assert_eq!(row(&term, 0), "P");
}

#[test]
fn mode_1049_brings_the_state_back() {
    let term = term_after("\x1b)0\x0e\x1b[1\"q\x1b[?1049h\x1b[0\"q\x0f\x1b)B\x1b[?1049lq\x1b[?2J");
    assert_eq!(row(&term, 0), "─");
}

#[test]
fn a_save_on_the_alternate_screen_does_not_reach_the_primary() {
    let mut term = term_after("\x1b[2;3H\x1b[31m\x1b[?1049h");
    run(&mut term, "\x1b[32m\x1b(0\x1b[?6h\x1b[4;5H\x1b7\x1b[?1049l");
    assert_eq!((term.cursor().col, term.cursor().row), (2, 1));
    assert!(!term.origin_mode());
    run(&mut term, "q");
    assert_eq!(row(&term, 1), "  q");
    assert_eq!(
        term.active_grid().get(2, 1).unwrap().fg,
        term_after("\x1b[31mq").active_grid().get(0, 0).unwrap().fg
    );
}

#[test]
fn each_screen_keeps_its_own_save() {
    let mut term = term_after("\x1b[2;3H\x1b7\x1b[?47h\x1b[4;5H\x1b7\x1b[?47l");
    run(&mut term, "\x1b[H\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (2, 1));
    run(&mut term, "\x1b[?47h\x1b[H\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (4, 3));
    // DECSTR empties the slot of the screen in use only.
    run(&mut term, "\x1b[!p\x1b[?47l\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (2, 1));
}

#[test]
fn a_second_1049_entry_clears_the_alternate_screen_again() {
    let mut term = term_after("main\x1b[?1049h\x1b[Hfirst\x1b[?1049h");
    assert_eq!(row(&term, 0), "");
    run(&mut term, "\x1b[?1049l");
    assert_eq!(row(&term, 0), "main");
}

/// Both saves at 10x6, then a resize to `size` with `showing` in front.
fn resized_with_both_saves(xterm: bool, showing: &str, size: (usize, usize)) -> Terminal {
    let mut term = Terminal::new(10, 6);
    term.set_xterm_resize(xterm);
    run(&mut term, "\x1b[2;3H\x1b7\x1b[?47h\x1b[5;9H\x1b7");
    // Keep the cursors low enough that rows are not dropped above them.
    run(&mut term, "\x1b[H\x1b[?47l\x1b[H");
    run(&mut term, showing);
    term.resize(size.0, size.1);
    term
}

fn saved_positions(term: &mut Terminal) -> [(usize, usize); 2] {
    ["\x1b[?47l\x1b8", "\x1b[?47h\x1b8"].map(|restore| {
        run(term, restore);
        (term.cursor().col, term.cursor().row)
    })
}

#[test]
fn each_save_survives_a_resize_under_the_other_screen() {
    for xterm in [false, true] {
        for showing in ["", "\x1b[?47h"] {
            let mut grown = resized_with_both_saves(xterm, showing, (14, 9));
            assert_eq!(
                saved_positions(&mut grown),
                [(2, 1), (8, 4)],
                "grow, xterm {xterm}, showing {showing:?}"
            );
            // Restoring holds a save that no longer fits inside the grid.
            let mut shrunk = resized_with_both_saves(xterm, showing, (6, 4));
            let [primary, alternate] = saved_positions(&mut shrunk);
            assert_eq!(primary.0, 2, "shrink, xterm {xterm}, showing {showing:?}");
            assert!(primary.1 < 4 && alternate.0 == 5 && alternate.1 < 4);

            // The restore sequence of the resized terminal says the same.
            let source = resized_with_both_saves(xterm, showing, (6, 4));
            let mut joiner = Terminal::new(6, 4);
            run(&mut joiner, &source.export_screen_restore_sequence());
            assert_eq!(
                saved_positions(&mut joiner),
                [primary, alternate],
                "replay, xterm {xterm}, showing {showing:?}"
            );
        }
    }
}

#[test]
fn restoring_with_nothing_saved_gives_home_and_defaults() {
    for restore in ["\x1b8", "\x1b[u", "\x1b[?1048l"] {
        let mut term = term_after("\x1b[3;4H\x1b[1m\x1b(0\x1b[?6h\x1b[1\"q\x1b[3;4H");
        run(&mut term, restore);
        assert_eq!(
            (term.cursor().col, term.cursor().row),
            (0, 0),
            "{restore:?}"
        );
        assert!(!term.origin_mode(), "{restore:?}");
        run(&mut term, "q\x1b[?2J");
        assert_eq!(row(&term, 0), "", "{restore:?}");
    }
}

#[test]
fn resets_leave_a_default_slot() {
    for reset in ["\x1bc", "\x1b[!p"] {
        let mut term = term_after("\x1b(0\x1b[3;4H\x1b7");
        run(&mut term, reset);
        run(&mut term, "\x1b[2J\x1b[3;3H\x1b(0\x1b8q");
        assert_eq!(row(&term, 0), "q", "{reset:?}");
    }
}

#[cfg(feature = "serde")]
#[test]
fn a_snapshot_keeps_the_saved_state_and_old_ones_still_load() {
    use crate::terminal::replay_snapshot::TerminalSnapshot;

    let snapshot = term_after("\x1b(0\x1b7\x1b(B").capture_snapshot();
    let mut json = serde_json::to_value(&snapshot).unwrap();
    let mut term = Terminal::new(10, 6);
    term.restore_from_snapshot(serde_json::from_value(json.clone()).unwrap());
    run(&mut term, "\x1b8q");
    assert_eq!(row(&term, 0), "─");

    assert!(json.as_object_mut().unwrap().remove("saved_dec").is_some());
    let old: TerminalSnapshot = serde_json::from_value(json).unwrap();
    term.restore_from_snapshot(old);
    run(&mut term, "\x1b[H\x1b8q");
    assert_eq!(row(&term, 0), "q");
}

#[cfg(feature = "serde")]
#[test]
fn a_one_slot_snapshot_loads_into_the_primary_slot() {
    let both = term_after("\x1b[2;3H\x1b7\x1b[?47h\x1b[4;5H\x1b7");
    let mut json = serde_json::to_value(both.capture_snapshot()).unwrap();
    let mut term = Terminal::new(10, 6);
    term.restore_from_snapshot(serde_json::from_value(json.clone()).unwrap());
    run(&mut term, "\x1b[H\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (4, 3));

    assert!(json
        .as_object_mut()
        .unwrap()
        .remove("alternate_saved")
        .is_some());
    term.restore_from_snapshot(serde_json::from_value(json).unwrap());
    run(&mut term, "\x1b[H\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (0, 0));
    run(&mut term, "\x1b[?47l\x1b8");
    assert_eq!((term.cursor().col, term.cursor().row), (2, 1));
}
