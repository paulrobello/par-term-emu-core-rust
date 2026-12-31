//! State a `TerminalSnapshot` carries into another terminal (CORE-17..19).

use crate::terminal::Terminal;

/// The URI `term` holds at `(col, row)` of its active screen.
fn link_at(term: &Terminal, col: usize, row: usize) -> Option<String> {
    let id = term.active_grid().get(col, row)?.flags().hyperlink_id?;
    term.get_hyperlink_url(id.get())
}

const BANK: &[u8] = b"\x1b]8;;https://bank.example\x1b\\Bank\x1b]8;;\x1b\\\r\n";
const OTHER: &[u8] = b"\x1b]8;;https://evil.example\x1b\\other\x1b]8;;\x1b\\";

#[test]
fn a_restored_link_keeps_its_url_when_a_new_link_is_printed() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut new = Terminal::new(20, 4);
    new.restore_for_new_process(old.capture_snapshot());
    new.process(OTHER);
    assert_eq!(link_at(&new, 0, 0).as_deref(), Some("https://bank.example"));
    assert_eq!(link_at(&new, 0, 1).as_deref(), Some("https://evil.example"));
}

/// A file without a link table, as older versions wrote it, leaves its link
/// ids naming nothing, not whatever the target gave the same number.
#[test]
fn a_link_the_snapshot_does_not_name_is_cleared() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut snapshot = old.capture_snapshot();
    snapshot.hyperlinks.clear();
    let mut new = Terminal::new(20, 4);
    new.process(OTHER);
    new.restore_from_snapshot(snapshot);
    new.process(b"\r\x1b[3;1H");
    new.process(OTHER);
    assert_eq!(link_at(&new, 0, 0), None);
}

/// A link left open at capture is still open in the replay.
#[test]
fn an_open_link_stays_open() {
    let mut old = Terminal::new(20, 4);
    old.process(b"\x1b]8;;https://bank.example\x1b\\Ba");
    let mut new = Terminal::new(20, 4);
    new.restore_from_snapshot(old.capture_snapshot());
    new.process(b"nk");
    assert_eq!(link_at(&new, 3, 0).as_deref(), Some("https://bank.example"));
}

#[cfg(feature = "serde")]
#[test]
fn the_link_table_is_optional_in_a_snapshot_file() {
    let mut old = Terminal::new(20, 4);
    old.process(BANK);
    let mut file = serde_json::to_value(old.capture_snapshot()).unwrap();
    file.as_object_mut().unwrap().remove("hyperlinks").unwrap();
    let mut new = Terminal::new(20, 4);
    new.process(OTHER);
    new.restore_from_snapshot(serde_json::from_value(file).unwrap());
    assert_eq!(new.content().lines().next(), old.content().lines().next());
    assert_eq!(link_at(&new, 0, 0), None);
}

/// Replay from a snapshot taken between `before` and `after` shows what the
/// live terminal shows.
#[track_caller]
fn replays_like_live(before: &[u8], after: &[u8]) {
    let mut live = Terminal::new(20, 4);
    live.process(before);
    let snapshot = live.capture_snapshot();
    let mut replay = Terminal::new(20, 4);
    replay.restore_from_snapshot(snapshot);
    live.process(after);
    replay.process(after);
    let name = String::from_utf8_lossy(before).into_owned();
    assert_eq!(replay.content(), live.content(), "{name:?}");
    assert_eq!(replay.attrs.fg, live.attrs.fg, "{name:?}");
}

#[test]
fn replay_keeps_the_character_sets() {
    replays_like_live(b"\x1b(0", b"qqx");
    replays_like_live(b"\x1b)0\x0e", b"qqx\x0fq");
}

#[test]
fn replay_finishes_the_input_in_progress() {
    replays_like_live(b"\x1b[3", b"1mX");
    replays_like_live(b"a\x1b", b"[31mX");
    replays_like_live(b"\x1b]0;ti", b"tle\x07X");
    replays_like_live(b"\x1bP$", b"qm\x1b\\X");
    replays_like_live(b"a\x1b_", b"Gi=1,a=q;AAAA\x1b\\X");
    replays_like_live(b"a\x1b_Gi=1,a=q;AA", b"AA\x1b\\X");
    replays_like_live(b"a\x1b_Gi=1,a=q;AAAA\x1b", b"\\X");
    replays_like_live(&"é漢".as_bytes()[..3], &"é漢".as_bytes()[3..]);
    replays_like_live(b"\x1b]0;\xc3", b"\xa9\x07X");
}

/// The bytes are file input: only a sequence still open is fed back.
#[test]
fn replay_runs_no_complete_sequence_from_a_snapshot() {
    for hostile in [
        &b"EVIL"[..],
        b"\x1b[2JEVIL",
        b"\x1b]0;x\x07EVIL",
        b"\x1b[3\r\nEVIL",
        b"\x1b_Ga=q,i=1;AAAA\x1b\\",
        b"\x1b_Ga=q\x1b\x1b\\EVIL",
        b"\x1bP$qm\x1b\\",
        b"\x1b[6n",
    ] {
        let mut snapshot = Terminal::new(20, 4).capture_snapshot();
        snapshot.unfinished_input = hostile.to_vec();
        let mut replay = Terminal::new(20, 4);
        replay.restore_from_snapshot(snapshot);
        let name = String::from_utf8_lossy(hostile).into_owned();
        assert_eq!(replay.content().trim(), "", "{name:?}");
        assert!(replay.drain_responses().is_empty(), "{name:?}");
        replay.process(b"ok");
        assert_eq!(replay.content().trim(), "ok", "{name:?}");
    }
}

/// docs/MUX.md: the new process inherits a bare terminal.
#[test]
fn a_new_process_gets_none_of_the_old_ones_modes() {
    let mut old = Terminal::new(10, 4);
    old.process(b"\x1b[?7l\x1b[20h\x1b[1\"q\x1b[4;31;44;58;5;9m\x1b7\x1b[3g");
    old.process(b"\x1b(0\x1b)0\x0e\x1b[?2004h\x1b[?5h\x1b[4 q\x1b[3");
    let mut new = Terminal::new(10, 4);
    new.restore_for_new_process(old.capture_snapshot());

    let fresh = Terminal::new(10, 4);
    assert!(new.auto_wrap_mode());
    assert!(!new.line_feed_new_line_mode());
    assert!(!new.modes.char_protected);
    assert!(!new.modes.bracketed_paste);
    assert!(!new.modes.reverse_video);
    assert_eq!(new.cursor.style, fresh.cursor.style);
    assert_eq!(new.tab_stops, fresh.tab_stops);
    assert_eq!(new.attrs.fg, fresh.attrs.fg);
    assert_eq!(new.attrs.bg, fresh.attrs.bg);
    assert_eq!(new.attrs.underline_color, None);
    assert_eq!(new.attrs.flags, fresh.attrs.flags);
    assert_eq!(new.charset_state.active_g, 0);
    new.process(b"qqq");
    assert!(new.content().starts_with("qqq"));
    new.process(b"\x1b8x");
    assert_eq!(new.attrs.fg, fresh.attrs.fg, "the old save is gone");
    assert_eq!((new.cursor.col, new.cursor.row), (1, 0));
}

/// v2-06: the new program prints behind a line that filled its row.
#[test]
fn a_new_process_prints_behind_a_full_row() {
    let mut old = Terminal::new(10, 4);
    old.process(b"line\r\nxxxxxxxxxZ");
    let mut new = Terminal::new(10, 4);
    new.restore_for_new_process(old.capture_snapshot());
    new.process(b"$");
    assert_eq!(new.content(), {
        old.process(b"$");
        old.content()
    });
}

/// v2-06: the alternate screen's pending wrap is not the main screen's.
#[test]
fn a_new_process_gets_no_pending_wrap_from_the_alternate_screen() {
    let mut old = Terminal::new(10, 4);
    old.process(b"abc\x1b[?1049h\x1b[Hxxxxxxxxxx");
    assert!(old.pending_wrap);
    let mut new = Terminal::new(10, 4);
    new.restore_for_new_process(old.capture_snapshot());
    assert!(!new.pending_wrap);
}

/// r5-core-02: the Sixel display mode, the attribute change extent, drop-target
/// reporting and the title stack reach the replica.
#[test]
fn modes_and_the_title_stack_survive_a_snapshot() {
    let mut old = Terminal::new(20, 4);
    old.process(b"\x1b[?80h\x1b[1*x\x1b[?2032h");
    old.process(b"\x1b]0;first\x07\x1b[22t\x1b]0;second\x07");
    let mut new = Terminal::new(20, 4);
    new.restore_from_snapshot(old.capture_snapshot());
    assert!(new.sixel_display_mode());
    assert!(new.attribute_change_extent_is_stream());
    assert!(new.drop_target_reporting());
    new.process(b"\x1b[23t");
    assert_eq!(new.title(), "first");
}

#[test]
fn a_new_process_starts_without_the_old_ones_modes_and_titles() {
    let mut old = Terminal::new(20, 4);
    old.process(b"\x1b[?80h\x1b[1*x\x1b[?2032h\x1b]0;first\x07\x1b[22t");
    let mut new = Terminal::new(20, 4);
    new.process(b"\x1b[?80h\x1b[1*x\x1b[?2032h\x1b]0;own\x07\x1b[22t");
    new.restore_for_new_process(old.capture_snapshot());
    assert!(!new.sixel_display_mode());
    assert!(!new.attribute_change_extent_is_stream());
    assert!(!new.drop_target_reporting());
    assert!(new.title_state.title_stack.is_empty());
}

#[test]
fn the_title_stack_is_counted_and_bounded() {
    let mut old = Terminal::new(20, 4);
    let plain = old.capture_snapshot().estimated_size_bytes;
    old.process(format!("\x1b]0;{}\x07\x1b[22t\x1b]0;\x07", "t".repeat(5000)).as_bytes());
    let mut snapshot = old.capture_snapshot();
    assert!(snapshot.estimated_size_bytes >= plain + 5000);
    snapshot.title_stack = (0..25).map(|i| i.to_string()).collect();
    let mut new = Terminal::new(20, 4);
    new.restore_from_snapshot(snapshot);
    let kept = &new.title_state.title_stack;
    assert_eq!(kept.len(), 10);
    assert_eq!((kept[0].as_str(), kept[9].as_str()), ("15", "24"));
}

#[test]
fn the_insecure_filter_leaves_no_hyperlink_open() {
    let link =
        |term: &Terminal, col: usize| term.active_grid().get(col, 0).unwrap().flags.hyperlink_id;
    let mut source = Terminal::new(20, 2);
    source.process(b"\x1b]8;;http://example.invalid/\x1b\\AB");
    let snapshot = source.capture_snapshot();

    source.set_disable_insecure_sequences(true);
    source.process(b"CD");
    assert!(link(&source, 1).is_some());
    assert!(link(&source, 2).is_none());

    let mut restored = Terminal::new(20, 2);
    restored.set_disable_insecure_sequences(true);
    restored.restore_from_snapshot(snapshot);
    restored.process(b"CD");
    assert!(
        link(&restored, 1).is_some(),
        "written cells keep their link"
    );
    assert!(link(&restored, 2).is_none());
}
