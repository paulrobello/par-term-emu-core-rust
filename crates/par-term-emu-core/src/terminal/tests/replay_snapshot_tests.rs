// Unit tests for Terminal capture_snapshot / restore_from_snapshot
use crate::terminal::*;

#[test]
fn test_capture_basic_snapshot() {
    let mut term = Terminal::new(80, 24);
    term.process(b"Hello, world!");

    let snap = term.capture_snapshot();
    assert_eq!(snap.cols, 80);
    assert_eq!(snap.rows, 24);
    assert!(snap.timestamp > 0);
    assert!(snap.estimated_size_bytes > 0);
    assert!(!snap.alt_screen_active);

    // Check the grid captured the text
    assert_eq!(snap.grid.cells[0].c, 'H');
    assert_eq!(snap.grid.cells[1].c, 'e');
    assert_eq!(snap.grid.cells[4].c, 'o');
}

#[test]
fn test_roundtrip_restore_cells() {
    let mut term = Terminal::new(20, 5);
    term.process(b"ABCDE");

    let snap = term.capture_snapshot();

    // Verify initial state
    assert_eq!(term.grid().get(0, 0).unwrap().c, 'A');
    assert_eq!(term.grid().get(4, 0).unwrap().c, 'E');

    // Overwrite the terminal content
    term.process(b"\x1b[H"); // Move cursor to home
    term.process(b"ZZZZZ");

    assert_eq!(term.grid().get(0, 0).unwrap().c, 'Z');

    // Restore from snapshot
    term.restore_from_snapshot(snap.clone());

    assert_eq!(term.grid().get(0, 0).unwrap().c, 'A');
    assert_eq!(term.grid().get(1, 0).unwrap().c, 'B');
    assert_eq!(term.grid().get(2, 0).unwrap().c, 'C');
    assert_eq!(term.grid().get(3, 0).unwrap().c, 'D');
    assert_eq!(term.grid().get(4, 0).unwrap().c, 'E');
}

#[test]
fn test_snapshot_color_preservation() {
    let mut term = Terminal::new(40, 10);

    // Write red text: SGR 31 sets foreground red
    term.process(b"\x1b[31mRed\x1b[0m");
    // Write with RGB color: SGR 38;2;0;255;0 sets foreground green RGB
    term.process(b"\x1b[38;2;0;255;0mGrn\x1b[0m");

    let snap = term.capture_snapshot();

    // 'R' should have Named(Red) foreground
    assert_eq!(snap.grid.cells[0].c, 'R');
    assert_eq!(snap.grid.cells[0].fg(), Color::Named(NamedColor::Red));

    // 'G' should have RGB(0,255,0) foreground
    assert_eq!(snap.grid.cells[3].c, 'G');
    assert_eq!(snap.grid.cells[3].fg(), Color::Rgb(0, 255, 0));

    // Overwrite and restore
    term.process(b"\x1b[H\x1b[0mXXXXXX");
    term.restore_from_snapshot(snap.clone());

    assert_eq!(term.grid().get(0, 0).unwrap().c, 'R');
    assert_eq!(
        term.grid().get(0, 0).unwrap().fg(),
        Color::Named(NamedColor::Red)
    );
    assert_eq!(term.grid().get(3, 0).unwrap().c, 'G');
    assert_eq!(term.grid().get(3, 0).unwrap().fg(), Color::Rgb(0, 255, 0));
}

#[test]
fn test_snapshot_scrollback() {
    let mut term = Terminal::with_scrollback(20, 5, 100);

    // Fill more than 5 lines to push content into scrollback
    for i in 0..10 {
        term.process(format!("Line {}\r\n", i).as_bytes());
    }

    let sb_before = term.grid().scrollback_len();
    assert!(sb_before > 0, "should have scrollback");

    let snap = term.capture_snapshot();

    // Write more to change scrollback
    for i in 10..20 {
        term.process(format!("Extra {}\r\n", i).as_bytes());
    }

    let sb_after = term.grid().scrollback_len();
    assert!(sb_after > sb_before, "scrollback should have grown");

    // Restore
    term.restore_from_snapshot(snap.clone());
    assert_eq!(
        term.grid().scrollback_len(),
        sb_before,
        "scrollback should be restored"
    );
}

#[test]
fn test_snapshot_alt_screen() {
    let mut term = Terminal::new(20, 5);
    term.process(b"Primary");

    // Switch to alt screen
    term.process(b"\x1b[?1049h");
    assert!(term.alt_screen_active);
    term.process(b"\x1b[HAlt");

    let snap = term.capture_snapshot();
    assert!(snap.alt_screen_active);

    // self.grid is always the primary grid, self.alt_grid is always the alt grid
    assert_eq!(snap.grid.cells[0].c, 'P'); // primary grid preserved
    assert_eq!(snap.alt_grid.cells[0].c, 'A'); // alt grid has 'Alt'

    // Switch back to primary and overwrite
    term.process(b"\x1b[?1049l");
    term.process(b"\x1b[HXXXXX");

    assert!(!term.alt_screen_active);

    // Restore snapshot (which was in alt screen mode)
    term.restore_from_snapshot(snap.clone());

    assert!(term.alt_screen_active);
    // Primary grid (self.grid) should have 'P'
    assert_eq!(term.grid().get(0, 0).unwrap().c, 'P');
    // Alt grid (self.alt_grid) should have 'A', accessed via active_grid()
    assert_eq!(term.active_grid().get(0, 0).unwrap().c, 'A');
    assert_eq!(term.alt_grid().get(0, 0).unwrap().c, 'A');
}

#[test]
fn test_snapshot_mode_flags() {
    let mut term = Terminal::new(20, 5);

    // Set various modes
    term.process(b"\x1b[?7l"); // Disable auto-wrap (DECAWM)
    term.process(b"\x1b[?6h"); // Enable origin mode (DECOM)
    term.process(b"\x1b[4h"); // Enable insert mode (IRM)
    term.process(b"\x1b[?2004h"); // Enable bracketed paste
    term.process(b"\x1b[?1004h"); // Enable focus tracking
    term.process(b"\x1b[?1h"); // Enable application cursor keys

    let snap = term.capture_snapshot();
    assert!(!snap.auto_wrap);
    assert!(snap.origin_mode);
    assert!(snap.insert_mode);
    assert!(snap.bracketed_paste);
    assert!(snap.focus_tracking);
    assert!(snap.application_cursor);

    // Reset all modes
    term.process(b"\x1b[?7h"); // Re-enable auto-wrap
    term.process(b"\x1b[?6l"); // Disable origin mode
    term.process(b"\x1b[4l"); // Disable insert mode
    term.process(b"\x1b[?2004l"); // Disable bracketed paste
    term.process(b"\x1b[?1004l"); // Disable focus tracking
    term.process(b"\x1b[?1l"); // Disable application cursor keys

    assert!(term.modes.auto_wrap);
    assert!(!term.modes.origin_mode);
    assert!(!term.modes.insert_mode);
    assert!(!term.modes.bracketed_paste);
    assert!(!term.modes.focus_tracking);
    assert!(!term.modes.application_cursor);

    // Restore from snapshot
    term.restore_from_snapshot(snap.clone());

    assert!(!term.modes.auto_wrap);
    assert!(term.modes.origin_mode);
    assert!(term.modes.insert_mode);
    assert!(term.modes.bracketed_paste);
    assert!(term.modes.focus_tracking);
    assert!(term.modes.application_cursor);
}

#[test]
fn test_snapshot_cursor_state() {
    let mut term = Terminal::new(40, 10);
    term.process(b"\x1b[5;10H"); // Move cursor to row 5, col 10 (1-indexed)

    let snap = term.capture_snapshot();
    assert_eq!(snap.cursor.row, 4); // 0-indexed
    assert_eq!(snap.cursor.col, 9); // 0-indexed

    // Move cursor elsewhere
    term.process(b"\x1b[1;1H");
    assert_eq!(term.cursor.row, 0);
    assert_eq!(term.cursor.col, 0);

    // Restore
    term.restore_from_snapshot(snap.clone());
    assert_eq!(term.cursor.row, 4);
    assert_eq!(term.cursor.col, 9);
}

#[test]
fn test_snapshot_title() {
    let mut term = Terminal::new(40, 10);
    term.process(b"\x1b]0;My Title\x07"); // OSC 0: set title

    let snap = term.capture_snapshot();
    assert_eq!(snap.title, "My Title");

    // Change title
    term.process(b"\x1b]0;Changed\x07");
    assert_eq!(term.title_state.title, "Changed");

    // Restore
    term.restore_from_snapshot(snap.clone());
    assert_eq!(term.title_state.title, "My Title");
}

// ARC-092: a restore onto a live terminal reports every visible row dirty
// against a generation captured before it, whichever grid the snapshot
// leaves visible.

fn alt_screen_snapshot() -> crate::terminal::replay_snapshot::TerminalSnapshot {
    let mut source = Terminal::new(80, 24);
    source.process(b"\x1b[?1049hALT");
    assert!(source.is_alt_screen_active());
    source.capture_snapshot()
}

fn live_terminal_with_high_generation() -> (Terminal, u64) {
    let mut live = Terminal::new(80, 24);
    for i in 0..300 {
        live.process(format!("line {i}\r\n").as_bytes());
    }
    let gen = live.damage_generation();
    (live, gen)
}

#[test]
fn restore_onto_live_terminal_reports_every_row_dirty() {
    let snap = alt_screen_snapshot();
    let (mut live, gen) = live_terminal_with_high_generation();

    live.restore_from_snapshot(snap);

    assert!(live.is_alt_screen_active());
    assert_eq!(live.dirty_rows_since(gen).count(), 24);
}

#[test]
fn restore_for_new_process_reports_every_row_dirty() {
    let snap = alt_screen_snapshot();
    let (mut live, gen) = live_terminal_with_high_generation();

    live.restore_for_new_process(snap);

    assert!(!live.is_alt_screen_active());
    assert_eq!(live.dirty_rows_since(gen).count(), 24);
}

#[test]
fn rep_and_the_keyboard_stack_survive_a_snapshot() {
    let cases: [(&[u8], &[u8]); 2] = [(b"ab", b"\x1b[3b"), (b"\x1b[>5u\x1b[>1u", b"\x1b[<u")];
    for (before, after) in cases {
        let mut live = crate::terminal::Terminal::new(10, 3);
        live.process(before);
        let snap = live.capture_snapshot();
        let mut used = crate::terminal::Terminal::new(10, 3);
        used.process(b"z\x1b[>7u\x1b[>7u\x1b[>7u");
        used.restore_from_snapshot(snap);
        live.process(after);
        used.process(after);
        assert_eq!(used.export_text(), live.export_text());
        assert_eq!(used.keyboard_flags(), live.keyboard_flags());
        live.process(b"\x1b[<u");
        used.process(b"\x1b[<u");
        assert_eq!(used.keyboard_flags(), live.keyboard_flags());
    }
}

#[test]
fn a_snapshot_cut_through_a_wide_character_leaves_no_half() {
    let mut term = crate::terminal::Terminal::with_scrollback(8, 2, 10);
    term.process("abc\u{4e2d}d\r\n\r\n\r\n".as_bytes());
    term.resize(4, 2);
    let full = term.capture_snapshot();
    let capped = term.try_capture_snapshot_capped(1000).unwrap();
    for snap in [full, capped] {
        let cells = &snap.grid.scrollback_cells;
        assert_eq!(cells[0].c, 'a');
        for row in cells.chunks(4) {
            assert!(!row[3].flags.wide_char(), "{row:?}");
        }
    }
}

/// A snapshot is read from disk, so its line counts are not to be trusted.
#[test]
fn a_restore_bounds_the_line_counts_to_the_stored_lines() {
    let mut source = Terminal::with_scrollback(10, 4, 50);
    source.process(b"\x1b]133;A\x07one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix");
    let good = source.capture_snapshot();
    let stored = good.grid.scrollback_lines;
    assert!(stored > 0);
    for (lines, total) in [
        (usize::MAX, usize::MAX),
        (0, 0),
        (stored + 1, good.grid.total_lines_scrolled),
        (stored, usize::MAX),
    ] {
        for xterm in [false, true] {
            let case = format!("{lines} {total} {xterm}");
            let mut snap = good.clone();
            snap.grid.scrollback_lines = lines;
            snap.grid.total_lines_scrolled = total;
            snap.grid.scrollback_wrapped.clear();
            for zone in &mut snap.grid.zones {
                zone.abs_row_start = total;
                zone.abs_row_end = usize::MAX;
            }
            let mut term = Terminal::with_scrollback(10, 4, 50);
            term.restore_from_snapshot(snap.clone());
            assert_eq!(term.grid().scrollback_len(), stored, "{case}");
            assert!(term.grid().total_lines_scrolled() >= stored, "{case}");
            assert!(
                term.grid().total_lines_scrolled() <= usize::MAX / 2,
                "{case}"
            );
            term.set_xterm_resize(xterm);
            assert!(term.export_text().contains("one"), "{case}");
            term.export_screen_restore_sequence();
            term.process(b"\r\nseven\r\neight");
            term.resize(7, 3);
            term.resize(12, 6);
            assert!(term.export_text().contains("eight"), "{case}");
            term.export_screen_restore_sequence();
        }
    }
}

/// The counts of a valid snapshot restore as they were.
#[test]
fn a_restore_keeps_the_line_counts_of_a_valid_snapshot() {
    let mut source = Terminal::with_scrollback(10, 4, 3);
    source.process("a\r\n".repeat(20).as_bytes());
    let snap = source.capture_snapshot();
    let mut term = Terminal::new(10, 4);
    term.restore_from_snapshot(snap.clone());
    let again = term.capture_snapshot().grid;
    assert_eq!(again.scrollback_lines, snap.grid.scrollback_lines);
    assert_eq!(again.scrollback_wrapped, snap.grid.scrollback_wrapped);
    assert_eq!(again.total_lines_scrolled, snap.grid.total_lines_scrolled);
    assert_eq!(again.zones, snap.grid.zones);
}

#[test]
fn a_snapshot_on_the_alternate_screen_keeps_the_main_keyboard_state() {
    let mut live = crate::terminal::Terminal::new(10, 3);
    live.process(b"\x1b[=1u\x1b[>2u\x1b[?1049h\x1b[>5u");
    let snap = live.capture_snapshot();

    let mut used = crate::terminal::Terminal::new(10, 3);
    used.restore_from_snapshot(snap.clone());
    assert_eq!(used.keyboard_flags(), 5);
    used.process(b"\x1b[?1049l");
    assert_eq!(used.keyboard_flags(), 2);
    assert_eq!(used.keyboard_stack(), [1]);

    // A new process gets none of the old one's flags.
    let mut new = crate::terminal::Terminal::new(10, 3);
    new.restore_for_new_process(snap);
    assert_eq!(new.keyboard_flags(), 0);
    assert!(new.keyboard_stack().is_empty());
    new.process(b"\x1b[?1049h\x1b[?1049l");
    assert_eq!(new.keyboard_flags(), 0);
}
