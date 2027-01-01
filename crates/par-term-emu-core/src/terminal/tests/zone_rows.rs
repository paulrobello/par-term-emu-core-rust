//! Zones, command outputs and joined text stay with their lines as the history
//! fills, erases and resizes move them.

use crate::terminal::{Terminal, TerminalEvent};

fn cycle(t: &mut Terminal, i: usize) {
    t.process(format!("\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}").as_bytes());
    t.start_command_execution(format!("cmd{i}"));
    t.process(format!("\r\n\x1b]133;C;cmd{i}\x07out{i}\r\n").as_bytes());
    t.process(b"\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
}

fn output(t: &Terminal, index: usize) -> Option<String> {
    t.get_command_output(index).map(|o| o.output)
}

/// The newest command's output, by history and by its zone.
fn assert_newest(t: &Terminal, i: usize, what: &str) {
    let want = format!("out{i}");
    assert_eq!(output(t, 0).as_deref(), Some(want.as_str()), "{what}");
    let zone = t
        .get_zones()
        .iter()
        .rfind(|z| z.zone_type == crate::zone::ZoneType::Output)
        .unwrap_or_else(|| panic!("no output zone: {what}"));
    let text = t.get_zone_text(zone.abs_row_start).unwrap_or_default();
    assert_eq!(text.trim_end(), want, "{what}");
}

#[test]
fn zones_and_outputs_survive_a_full_history() {
    let mut t = Terminal::with_scrollback(40, 6, 20);
    for i in 0..60 {
        cycle(&mut t, i);
    }
    assert_newest(&t, 59, "full history");
    assert_eq!(output(&t, 1).as_deref(), Some("out58"));
}

#[test]
fn zones_and_outputs_survive_a_capped_snapshot_and_a_capacity_change() {
    let mut t = Terminal::with_scrollback(40, 6, 100);
    for i in 0..30 {
        cycle(&mut t, i);
    }
    let snap = t.try_capture_snapshot_capped(40 * 4).unwrap();
    let mut restored = Terminal::with_scrollback(40, 6, 100);
    restored.restore_from_snapshot(snap);
    cycle(&mut restored, 30);
    assert_newest(&restored, 30, "restored capped snapshot");

    t.set_max_scrollback(8);
    cycle(&mut t, 30);
    assert_newest(&t, 30, "lowered capacity");
    assert_eq!(output(&t, 20), None, "an evicted command has no output");
    t.set_max_scrollback(200);
    for i in 31..40 {
        cycle(&mut t, i);
    }
    assert_newest(&t, 39, "raised capacity");
    assert_eq!(output(&t, 20), None, "lines dropped earlier stay gone");
}

#[test]
fn shell_event_cursor_line_is_a_buffer_line_with_a_full_history() {
    let mut t = Terminal::with_scrollback(40, 6, 4);
    for i in 0..20 {
        cycle(&mut t, i);
    }
    t.poll_events();
    t.process(b"\x1b]133;A\x07");
    let want = t.grid().scrollback_len() + t.cursor().row;
    let lines: Vec<Option<usize>> = t
        .poll_events()
        .iter()
        .filter_map(|e| match e {
            TerminalEvent::ShellIntegrationEvent { cursor_line, .. } => Some(*cursor_line),
            _ => None,
        })
        .collect();
    assert_eq!(lines, [Some(want)]);
}

/// No command may report another command's text.
fn assert_own_outputs(t: &Terminal, what: &str) {
    for o in t.get_command_outputs() {
        let want = o.command.replace("cmd", "out");
        assert!(
            o.output.is_empty() || o.output == want,
            "{what}: {} reports {:?}",
            o.command,
            o.output
        );
    }
}

#[test]
fn an_erased_command_output_is_forgotten() {
    for seq in [
        "\x1b[H\x1b[2J\x1b[3J",
        "\x1b[H\x1b[2J",
        "\x1b[H\x1b[J",
        "\x1b[H\x1b[?J",
        "\x1b[H\x1b[?2J",
    ] {
        let mut t = Terminal::with_scrollback(40, 6, 1000);
        for i in 0..3 {
            cycle(&mut t, i);
        }
        t.process(seq.as_bytes());
        for i in 3..6 {
            cycle(&mut t, i);
        }
        assert_own_outputs(&t, &seq.escape_debug().to_string());
        assert_eq!(output(&t, 0).as_deref(), Some("out5"));
    }
}

#[test]
fn an_erase_of_the_screen_keeps_outputs_it_did_not_touch() {
    let mut t = Terminal::with_scrollback(40, 6, 1000);
    for i in 0..10 {
        cycle(&mut t, i);
    }
    t.process(b"\x1b[H\x1b[2J");
    assert_eq!(output(&t, 9).as_deref(), Some("out0"), "history stays");
    // The alternate screen's erases are not the primary's.
    let mut t = Terminal::with_scrollback(40, 6, 1000);
    cycle(&mut t, 0);
    t.process(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[3J\x1b[H\x1b[J\x1b[?1049l");
    assert_eq!(output(&t, 0).as_deref(), Some("out0"));
}

#[test]
fn an_erase_below_the_prompt_mark_keeps_a_running_command() {
    let mut t = Terminal::with_scrollback(40, 6, 1000);
    t.start_command_execution("cmd0".to_string());
    t.process(b"\x1b]133;C;cmd0\x07\x1b[H\x1b[Jout0\r\n");
    t.end_command_execution(Some(0));
    assert_eq!(output(&t, 0).as_deref(), Some("out0"));
}

#[test]
fn a_restore_forgets_the_output_rows_and_ed3_restarts_the_count() {
    let mut t = Terminal::with_scrollback(40, 6, 1000);
    for i in 0..5 {
        cycle(&mut t, i);
    }
    let snap = Terminal::with_scrollback(40, 6, 1000).capture_snapshot();
    t.restore_from_snapshot(snap);
    assert_eq!(output(&t, 0), None);

    for i in 5..10 {
        cycle(&mut t, i);
    }
    t.process(b"\x1b[3J");
    assert_eq!(t.grid().total_lines_scrolled(), 0);
    assert_own_outputs(&t, "after ED 3");
    assert_eq!(output(&t, 4), None, "cmd5 left with the history");
}

/// The text of every zone, without the line breaks a wrap adds nothing to.
fn zone_texts(t: &Terminal) -> Vec<String> {
    t.get_zones()
        .iter()
        .map(|z| {
            let text = t.get_zone_text(z.abs_row_start).unwrap_or_default();
            text.trim_end().to_string()
        })
        .collect()
}

const PROMPT: &[u8] =
    b"\x1b]133;A\x07user@host:~/dir$ \x1b]133;B\x07ls\r\n\x1b]133;C;ls\x07file\r\n\x1b]133;D;0\x07";

#[test]
fn an_xterm_resize_keeps_the_last_row_of_a_zone() {
    for history in [100, 2] {
        let mut t = Terminal::with_scrollback(20, 6, history);
        t.set_xterm_resize(true);
        t.process(PROMPT);
        let before = zone_texts(&t);
        t.resize(10, 6);
        assert_eq!(zone_texts(&t), before, "narrowed, history {history}");
        t.resize(20, 6);
        assert_eq!(zone_texts(&t), before, "widened again, history {history}");
    }
}

#[test]
fn an_xterm_resize_trims_a_zone_with_the_lines_it_trims() {
    let mut t = Terminal::with_scrollback(20, 3, 1);
    t.set_xterm_resize(true);
    t.process(PROMPT);
    t.resize(4, 3);
    for z in t.get_zones() {
        let text = t.get_zone_text(z.abs_row_start).unwrap();
        assert!(
            z.abs_row_end >= z.abs_row_start && !text.trim().is_empty(),
            "{z:?}"
        );
    }
    let last = t.get_zones().last().unwrap();
    assert_eq!(
        t.get_zone_text(last.abs_row_start).unwrap().trim_end(),
        "file"
    );
}

#[test]
fn an_xterm_resize_keeps_a_prompt_and_command_of_one_wrapped_line_apart() {
    let mut t = Terminal::with_scrollback(10, 6, 100);
    t.set_xterm_resize(true);
    // The command starts on the wrapped line's second row.
    t.process(b"\x1b]133;A\x07prompt----- \x1b]133;B\x07command\r\n\x1b]133;C;c\x07");
    t.resize(5, 6);
    let zones = t.get_zones();
    assert!(zones[0].abs_row_end < zones[1].abs_row_start, "{zones:?}");
    assert_eq!(
        zones[1].abs_row_end + 1,
        zones[2].abs_row_start,
        "{zones:?}"
    );
}

#[test]
fn an_xterm_resize_drops_the_zones_trimmed_whole() {
    let mut t = Terminal::with_scrollback(20, 3, 3);
    t.set_xterm_resize(true);
    // One zone a line: the long one is cut inside its wrapped rows.
    for name in ["aaaa", "bbbb", "abcdefghijklmnopqr", "dddd"] {
        t.process(format!("\x1b]133;C;c\x07{name}\x1b]133;D;0\x07\r\n").as_bytes());
    }
    t.resize(4, 3);
    assert_eq!(zone_texts(&t), ["efghijklmnopqr", "dddd"]);
}

/// What each command and zone reads as, wrapped rows joined.
fn rows_text(t: &Terminal) -> (Vec<String>, Vec<String>) {
    let outputs = t
        .get_command_outputs()
        .into_iter()
        .map(|o| o.output)
        .collect();
    (outputs, zone_texts(t))
}

fn resized(history: usize, xterm: bool) -> Terminal {
    let mut t = Terminal::with_scrollback(40, 12, history);
    t.set_xterm_resize(xterm);
    t.process(("x".repeat(38) + "\r\n").as_bytes());
    cycle(&mut t, 1);
    cycle(&mut t, 2);
    // An output line that wraps at the narrower width.
    t.start_command_execution("long".to_string());
    t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07long\r\n\x1b]133;C;long\x07");
    t.process(("y".repeat(30) + "\r\n\x1b]133;D;0\x07").as_bytes());
    t.end_command_execution(Some(0));
    t
}

#[test]
fn zones_and_outputs_follow_a_width_change() {
    for xterm in [false, true] {
        for history in [100, 3] {
            let mut t = resized(history, xterm);
            let before = rows_text(&t);
            assert_eq!(before.0[0], "y".repeat(30));
            for cols in [20, 40] {
                t.resize(cols, 12);
                assert_eq!(
                    rows_text(&t),
                    before,
                    "xterm {xterm} history {history} cols {cols}"
                );
            }
        }
    }
}

#[test]
fn zones_and_outputs_follow_a_width_change_without_a_scrollback() {
    let mut t = resized(0, false);
    let before = rows_text(&t);
    t.resize(20, 12);
    assert_eq!(rows_text(&t), before);
    // What the reflow pushes off the screen is gone, not misnumbered.
    t.resize(20, 3);
    t.resize(10, 3);
    for o in t.get_command_outputs() {
        assert!(
            o.output.is_empty() || "y".repeat(30).ends_with(&o.output),
            "{o:?}"
        );
    }
}

#[test]
fn a_command_that_printed_nothing_still_has_after_a_width_change() {
    for xterm in [false, true] {
        let mut t = resized(100, xterm);
        t.start_command_execution("true".to_string());
        t.process(b"\x1b]133;C;true\x07\x1b]133;D;0\x07");
        t.end_command_execution(Some(0));
        t.resize(20, 12);
        assert_eq!(output(&t, 0).as_deref(), Some(""), "xterm {xterm}");
    }
}

#[test]
fn a_space_at_a_soft_wrap_is_kept_by_every_joined_reader() {
    let want = "hello world and more";
    for (cols, rows) in [(6, 6), (6, 3), (5, 8), (40, 6)] {
        let mut t = Terminal::with_scrollback(cols, rows, 50);
        t.set_compact_scrollback(true);
        t.start_command_execution("e".to_string());
        t.process(format!("\x1b]133;C;e\x07{want}\r\n\x1b]133;D;0\x07").as_bytes());
        t.end_command_execution(Some(0));
        let what = format!("{cols}x{rows}");
        let output = t.get_command_output(0).unwrap().output;
        assert_eq!(output.trim_end(), want, "command output {what}");
        let zone = t.get_zones()[0].abs_row_start;
        assert_eq!(
            t.get_zone_text(zone).unwrap().trim_end(),
            want,
            "zone {what}"
        );
        assert_eq!(t.export_text().trim_end(), want, "export_text {what}");
        let buffer = t.grid().export_text_buffer();
        assert_eq!(buffer.trim_end(), want, "export_text_buffer {what}");
        // The screen readers see the whole line only while it is on screen.
        if rows * cols > want.len() + cols {
            assert_eq!(t.content().trim_end(), want, "content {what}");
            assert_eq!(t.get_line_unwrapped(0).unwrap().trim_end(), want, "{what}");
        }
    }
}

#[test]
fn a_wide_character_at_the_wrap_adds_no_space_to_joined_text() {
    let mut t = Terminal::with_scrollback(6, 2, 50);
    t.process("abcde\u{4e2d}fghij\r\n\r\n".as_bytes());
    assert_eq!(
        t.grid().export_text_buffer().trim_end(),
        "abcde\u{4e2d}fghij"
    );
    let mut t = Terminal::new(6, 3);
    t.process("abcde\u{4e2d}f".as_bytes());
    assert_eq!(t.get_logical_lines()[0], "abcde\u{4e2d}f");
}

#[test]
fn a_selection_over_a_soft_wrap_is_one_line() {
    use crate::terminal::SelectionMode::{Block, Character, Line};
    let select = |t: &mut Terminal, start, end, mode| {
        t.set_selection(start, end, mode);
        t.get_selected_text().unwrap()
    };
    let mut t = Terminal::new(10, 4);
    t.process(b"https://example.org/a\r\nnext");
    assert_eq!(
        select(&mut t, (0, 0), (1, 2), Character),
        "https://example.org/a"
    );
    assert_eq!(select(&mut t, (8, 0), (4, 1), Character), "exampl");
    assert_eq!(
        select(&mut t, (0, 2), (4, 3), Character),
        "a         \nnext"
    );
    assert_eq!(
        select(&mut t, (0, 0), (10, 2), Line),
        "https://example.org/a         "
    );
    assert_eq!(select(&mut t, (0, 0), (3, 1), Block), "htt\namp");

    // A space printed at the wrap stays; the room a wide character left does not.
    let mut t = Terminal::new(6, 4);
    t.process(b"hello world");
    assert_eq!(select(&mut t, (0, 0), (5, 1), Character), "hello world");
    let mut t = Terminal::new(6, 4);
    t.process("abcde\u{4e2d}f".as_bytes());
    assert_eq!(select(&mut t, (0, 0), (3, 1), Character), "abcde\u{4e2d}f");
}

#[test]
fn a_wrap_is_not_pending_on_a_row_the_reflow_pushed_off() {
    for (first, cols, save) in [
        ("bc", 2, false),
        ("bc", 2, true),
        ("b", 1, false),
        ("b", 1, true),
    ] {
        let mut t = Terminal::new(10, 3);
        t.process(format!("{first}\r\nabcdefghij\r\nABCDEFGHIJ").as_bytes());
        t.process(format!("\x1b[1;{}H", first.len() + 1).as_bytes());
        if save {
            t.process(b"\x1b7\x1b[3;1H");
        }
        t.resize(cols, 3);
        if save {
            t.process(b"\x1b8");
        }
        t.process(b"X");
        let row0 = t.content();
        assert!(row0.starts_with('X'), "{first:?} saved {save}: {row0:?}");
    }
}

/// v-17: a grid that keeps no history does not count its scrolls, so the rows
/// of zones and commands move up with the text instead.
#[test]
fn zones_and_outputs_follow_scrolls_without_a_history() {
    for region in ["", "\x1b[1;5r"] {
        let mut t = Terminal::with_scrollback(40, 6, 0);
        t.process(region.as_bytes());
        for i in 0..10 {
            cycle(&mut t, i);
        }
        assert_newest(&t, 9, &format!("no history {region:?}"));
        assert_own_outputs(&t, "no history");
    }
}

/// v-17: the rows stay right through a resize and a snapshot, and the count
/// of scrollback entries stays at none.
#[test]
fn zones_and_outputs_without_a_history_follow_resizes() {
    for xterm in [false, true] {
        let mut t = Terminal::with_scrollback(40, 6, 0);
        t.set_xterm_resize(xterm);
        for i in 0..10 {
            cycle(&mut t, i);
        }
        for (cols, rows) in [(40, 4), (3, 4), (40, 6)] {
            t.resize(cols, rows);
            assert_own_outputs(&t, &format!("xterm {xterm} {cols}x{rows}"));
        }
        cycle(&mut t, 10);
        assert_newest(&t, 10, &format!("resized, xterm {xterm}"));
        if !xterm {
            assert_eq!(t.grid().total_lines_scrolled(), 0);
        }
        let mut restored = Terminal::with_scrollback(40, 6, 0);
        restored.restore_from_snapshot(t.capture_snapshot());
        assert_eq!(zone_texts(&restored), zone_texts(&t), "xterm {xterm}");
    }
}

/// r2-embed-04: redraws of a waiting prompt keep its two zones.
#[test]
fn redraws_of_a_waiting_prompt_add_no_zones() {
    use crate::zone::ZoneType;
    let mut t = Terminal::new(80, 24);
    for i in 0..3 {
        cycle(&mut t, i);
    }
    let count = |t: &Terminal, kind| t.get_zones().iter().filter(|z| z.zone_type == kind).count();
    t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07");
    let outputs = zone_texts(&t);
    let ids: Vec<usize> = t.get_zones().iter().map(|z| z.id).collect();
    t.poll_events();
    for _ in 0..5_500 {
        t.process(b"\r\x1b]133;A\x07$ \x1b]133;B\x07");
    }
    assert_eq!(t.get_zones().iter().map(|z| z.id).collect::<Vec<_>>(), ids);
    assert_eq!(count(&t, ZoneType::Output), 3);
    assert!(!t.poll_events().iter().any(|e| matches!(
        e,
        TerminalEvent::ZoneOpened { .. } | TerminalEvent::ZoneClosed { .. }
    )));

    let mut t2 = Terminal::new(80, 24);
    t2.restore_from_snapshot(t.capture_snapshot());
    t2.process(b"\r\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(t2.get_zones().iter().map(|z| z.id).collect::<Vec<_>>(), ids);
    assert_eq!(zone_texts(&t2), outputs);

    cycle_at_prompt(&mut t2, 3);
    assert_eq!(count(&t2, ZoneType::Output), 4);
    assert_own_outputs(&t2, "after redraws");
}

/// Run a command at the prompt that is already up.
fn cycle_at_prompt(t: &mut Terminal, i: usize) {
    t.process(format!("cmd{i}").as_bytes());
    t.start_command_execution(format!("cmd{i}"));
    t.process(format!("\r\n\x1b]133;C;cmd{i}\x07out{i}\r\n").as_bytes());
    t.process(b"\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
}

/// r2-embed-04: a redraw that grows the prompt moves the command's start.
#[test]
fn a_redraw_moves_the_end_of_a_prompt() {
    let rows = |t: &Terminal| -> Vec<(usize, usize)> {
        let zones = t.get_zones().iter();
        zones.map(|z| (z.abs_row_start, z.abs_row_end)).collect()
    };
    let mut t = Terminal::new(80, 24);
    t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07");
    t.process(b"\r\x1b]133;A\x07info\r\n$ \x1b]133;B\x07");
    assert_eq!(rows(&t), [(0, 0), (1, 1)]);
    t.process(b"\x1b[A\r\x1b[J\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(rows(&t), [(0, 0), (0, 0)]);
}

/// r2-embed-04: a sub-shell's prompt and the prompt after `D` open zones.
#[test]
fn prompts_after_c_and_d_open_zones_on_the_same_row() {
    let mut t = Terminal::new(80, 24);
    t.process(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;A\x07");
    assert_eq!(t.get_zones().len(), 4);
    let mut t = Terminal::new(80, 24);
    t.process(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07");
    assert_eq!(t.get_zones().len(), 4);
}

#[test]
fn the_open_zone_ends_at_the_primary_cursor_until_its_close() {
    let mut t = Terminal::with_scrollback(20, 4, 10);
    assert_eq!(t.open_zone(), None);
    t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne");
    let open = t.open_zone().expect("output zone");
    assert_eq!(open.zone_type, crate::zone::ZoneType::Output);
    let cursor = t.grid.screen_top_row() + t.cursor.row;
    assert_eq!(open.abs_row_end, cursor);
    assert!(cursor > t.cursor.row, "the screen has scrolled");
    // The alternate screen's cursor is not the zone's.
    t.process(b"\x1b[?1049h\x1b[H");
    assert_eq!(t.open_zone().map(|z| z.abs_row_end), Some(cursor));
    t.process(b"\x1b[?1049l\x1b]133;D;0\x07");
    assert_eq!(t.open_zone(), None);
}

/// The output zone's rows, and the row the `D` mark's event reported.
fn finished_output(bytes: &[u8]) -> ((usize, usize), Option<usize>) {
    let mut t = Terminal::with_scrollback(20, 6, 100);
    t.process(bytes);
    let closed = t.poll_events().iter().rev().find_map(|e| match e {
        TerminalEvent::ZoneClosed {
            zone_type: crate::zone::ZoneType::Output,
            abs_row_end,
            ..
        } => Some(*abs_row_end),
        _ => None,
    });
    let zone = t.get_zones().last().unwrap();
    ((zone.abs_row_start, zone.abs_row_end), closed)
}

/// r7-core-02: at column 0 the cursor's row is the next prompt's.
#[test]
fn an_output_zone_ends_above_the_next_prompt() {
    let run = b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07one\r\ntwo\r\n\x1b]133;D;0\x07";
    assert_eq!(finished_output(run), ((1, 2), Some(2)));

    let mut t = Terminal::with_scrollback(20, 6, 100);
    t.process(run);
    t.process(b"\x1b]133;A\x07user@host$ \x1b]133;B\x07typed");
    assert_eq!(t.get_zone_text(1).as_deref(), Some("one\ntwo"));
    assert_eq!(t.get_zone_text(3).as_deref(), Some("user@host$ typed"));
}

#[test]
fn output_without_a_last_newline_keeps_its_row() {
    let run = b"\x1b]133;C\x07one\r\ntwo\x1b]133;D;0\x07";
    assert_eq!(finished_output(run), ((0, 1), Some(1)));
}

/// A zone never ends before it starts, so this one shares the prompt's row.
#[test]
fn an_empty_output_zone_stays_on_its_row() {
    let run = b"$ true\r\n\x1b]133;C\x07\x1b]133;D;0\x07";
    assert_eq!(finished_output(run), ((1, 1), Some(1)));
}

#[test]
fn the_open_output_zone_ends_above_a_cursor_at_column_0() {
    let mut t = Terminal::new(20, 6);
    t.process(b"$ run\r\n\x1b]133;C\x07");
    assert_eq!(t.open_zone().map(|z| z.abs_row_end), Some(1), "empty");
    t.process(b"one\r\ntwo\r\n");
    assert_eq!(t.open_zone().map(|z| z.abs_row_end), Some(2));
    t.process(b"th");
    assert_eq!(t.open_zone().map(|z| z.abs_row_end), Some(3));
}

/// Rows `head` and `keep`, one finished command printing `one` and `two` on
/// screen rows 2 and 3, then `tail`.
fn marked(scrollback: usize) -> Terminal {
    let mut t = Terminal::with_scrollback(20, 8, scrollback);
    t.process(b"head\r\nkeep\r\n");
    t.start_command_execution("run".to_string());
    t.process(b"\x1b]133;C;run\x07one\r\ntwo\r\n\x1b]133;D;0\x07");
    t.end_command_execution(Some(0));
    t.process(b"tail");
    t
}

fn zone_and_output(t: &Terminal) -> (Option<String>, Option<String>) {
    let zone = t.get_zones().first();
    let text = zone.and_then(|z| t.get_zone_text(z.abs_row_start));
    (text, output(t, 0))
}

/// r7-core-10: lines a program moves take their zone and output along.
#[test]
fn zones_and_outputs_follow_row_operations() {
    let want = Some("one\ntwo".to_string());
    for history in [100, 0] {
        for seq in [
            "\x1b[1;1H\x1b[L",
            "\x1b[1;1H\x1b[M",
            "\x1b[1;1H\x1bM",
            "\x1b[2T",
            "\x1b[S",
            "\x1b[2S",
            "\x1b[8;1H\n\n",
            // Regions with top 0, then top above 0.
            "\x1b[1;6r\x1b[S",
            "\x1b[1;6r\x1b[6;1H\n\n",
            "\x1b[1;6r\x1b[T",
            "\x1b[2;7r\x1b[S",
            "\x1b[2;7r\x1b[7;1H\n",
            "\x1b[2;7r\x1b[T",
        ] {
            let mut t = marked(history);
            t.process(seq.as_bytes());
            let what = format!("history {history} {}", seq.escape_debug());
            assert_eq!(zone_and_output(&t), (want.clone(), want.clone()), "{what}");
        }
    }
}

#[test]
fn a_partly_deleted_zone_keeps_the_lines_left() {
    for (seq, left) in [
        // The first line, then the last one, of the output.
        ("\x1b[3;1H\x1b[M", "two"),
        ("\x1b[4;1H\x1b[M", "one"),
        ("\x1b[1;4r\x1b[4;1H\x1b[L", "one"),
        ("\x1b[1;4r\x1b[T", "one"),
        ("\x1b[3;8r\x1b[S", "two"),
    ] {
        let mut t = marked(100);
        t.process(b"\x1b]133;A\x07");
        t.process(seq.as_bytes());
        let left = Some(left.to_string());
        let what = seq.escape_debug().to_string();
        assert_eq!(zone_and_output(&t), (left.clone(), left), "{what}");
    }
}

#[test]
fn a_deleted_zone_and_output_are_forgotten() {
    let mut t = marked(100);
    t.process(b"\x1b]133;A\x07");
    t.poll_events();
    t.process(b"\x1b[3;1H\x1b[2M");
    assert_eq!(t.get_zones().len(), 1, "{:?}", t.get_zones());
    assert_eq!(output(&t, 0), None);
    assert!(t.poll_events().iter().any(|e| matches!(
        e,
        TerminalEvent::ZoneScrolledOut {
            zone_type: crate::zone::ZoneType::Output,
            ..
        }
    )));
}

/// The next mark closes the newest zone, so it must still be the open one.
#[test]
fn the_open_zone_and_running_command_survive_their_line_leaving() {
    for seq in [
        "\x1b[2;1H\x1b[M",
        "\x1b[2;8r\x1b[S",
        "\x1b[1;2r\x1b[2;1H\x1b[L",
    ] {
        let mut t = Terminal::with_scrollback(20, 8, 100);
        t.process(b"$ run\r\n");
        t.start_command_execution("run".to_string());
        t.process(b"\x1b]133;C;run\x07one");
        let id = t.get_zones().last().unwrap().id;
        t.process(seq.as_bytes());
        let what = seq.escape_debug().to_string();
        assert_eq!(t.get_zones().last().map(|z| z.id), Some(id), "{what}");
        t.process(b"\x1b[r\x1b[5;1Hmore\r\n\x1b]133;D;0\x07");
        t.end_command_execution(Some(0));
        assert!(output(&t, 0).is_some_and(|o| o.ends_with("more")), "{what}");
        let zone = t.get_zones().last().unwrap();
        assert_eq!((zone.id, zone.abs_row_end), (id, 4), "{what}");
    }
}

#[test]
fn margin_columns_and_the_alternate_screen_move_no_zone() {
    let rows = |t: &Terminal| -> Vec<(usize, usize)> {
        let zones = t.get_zones().iter();
        zones.map(|z| (z.abs_row_start, z.abs_row_end)).collect()
    };
    for seq in [
        "\x1b[?69h\x1b[2;10s\x1b[1;2H\x1b[L",
        "\x1b[?1049h\x1b[1;1H\x1b[L\x1b[2S\x1b[?1049l",
    ] {
        let mut t = marked(100);
        let before = rows(&t);
        t.process(seq.as_bytes());
        assert_eq!(rows(&t), before, "{}", seq.escape_debug());
    }
}

/// A program may clear by deleting every line of the region and draw again from
/// its top: the open zone and the running command start there.
#[test]
fn the_open_zone_and_running_command_restart_at_the_top_of_a_cleared_region() {
    for (region, clear, top) in [
        ("", "\x1b[H\x1b[24M", 0),
        ("", "\x1b[H\x1b[24L", 0),
        ("\x1b[3;10r", "\x1b[8S", 2),
        ("\x1b[3;10r", "\x1b[8T", 2),
    ] {
        let mut t = Terminal::with_scrollback(20, 24, 100);
        t.process(format!("{region}\x1b[4;1H").as_bytes());
        t.start_command_execution("run".to_string());
        t.process(b"\x1b]133;C;run\x07old\r\nolder");
        t.process(clear.as_bytes());
        t.process(format!("\x1b[{};1Hn1\r\nn2\r\nn3\r\nn4\r\nn5\r\n", top + 1).as_bytes());
        t.process(b"\x1b]133;D;0\x07");
        t.end_command_execution(Some(0));
        let want = Some("n1\nn2\nn3\nn4\nn5".to_string());
        let what = format!("{region:?} {clear:?}");
        assert_eq!(zone_and_output(&t), (want.clone(), want), "{what}");
    }
}

/// Every zone as `(type, text)`, read through the retained-index origin.
fn retained_rows(t: &Terminal) -> Vec<(usize, usize)> {
    let oldest = t.grid().oldest_row();
    t.get_zones()
        .iter()
        .map(|z| (z.abs_row_start - oldest, z.abs_row_end - oldest))
        .collect()
}

/// The text of the retained line at `index`: the history first, then the screen.
fn retained_line(t: &Terminal, index: usize) -> String {
    let grid = t.grid();
    let cells = match index.checked_sub(grid.scrollback_len()) {
        None => grid.scrollback_line(index),
        Some(row) => grid.row(row),
    };
    crate::text_utils::cells_to_plain_text(cells.unwrap())
        .trim_end()
        .to_string()
}

#[test]
fn oldest_row_maps_zone_rows_to_retained_lines_after_a_trim() {
    let mut t = Terminal::with_scrollback(20, 4, 3);
    t.process(b"0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n\x1b]133;C\x07mark");
    assert_eq!(t.grid().oldest_row(), 3, "9 lines, 3 + 4 retained");
    let (start, _) = retained_rows(&t)[0];
    assert_eq!(retained_line(&t, start), "mark");
}

#[test]
fn oldest_row_counts_lines_scrolled_without_history() {
    let mut t = Terminal::with_scrollback(20, 4, 0);
    t.process(b"0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n\x1b]133;C\x07mark");
    assert_eq!(t.grid().total_lines_scrolled(), 0);
    assert_eq!(t.grid().oldest_row(), 3);
    let (start, _) = retained_rows(&t)[0];
    assert_eq!(retained_line(&t, start), "mark");
}

#[test]
fn ed2_erases_screen_zones_and_keeps_history_zones() {
    use crate::zone::ZoneType;
    let mut t = Terminal::with_scrollback(20, 4, 100);
    cycle(&mut t, 0);
    // An output that starts in the history and is still running.
    t.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\nf");
    let top = t.grid().scrollback_len();
    let before = t.get_zones().to_vec();
    t.process(b"\x1b[H\x1b[2J");

    let after = t.get_zones().to_vec();
    assert_eq!(after.len(), before.len());
    assert_eq!(after[..3], before[..3], "closed history zones");
    assert_eq!(after[3].abs_row_end, top - 1, "cut at the screen's top");
    assert_eq!(t.get_zone_text(after[3].abs_row_start).unwrap(), "a\nb");
    assert_eq!(t.open_zone().unwrap().abs_row_end, top - 1);

    // A zone wholly on the screen goes.
    t.process(b"x\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(t.get_zones().len(), 6);
    assert_eq!(t.get_zones()[3].abs_row_end, top - 1, "prompt mark");
    t.process(b"\x1b[2J");
    assert_eq!(t.get_zones().len(), 4);
    assert_eq!(t.get_zones()[3].zone_type, ZoneType::Output);

    // No later mark closes the history zone again.
    t.process(b"\r\n\r\n\x1b]133;D;7\x07\x1b]133;A\x07");
    assert_eq!(t.get_zones()[3].abs_row_end, top - 1);
    assert_eq!(t.get_zones()[3].exit_code, None);
    assert_eq!(t.get_zones().len(), 5);
}

#[test]
fn ed2_keeps_the_exit_code_of_a_cut_output_zone() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\nf");
    t.process(b"\x1b[H\x1b[2J");
    let end = t.get_zones()[0].abs_row_end;
    t.poll_events();
    t.process(b"g\r\nh\x1b]133;D;3\x07");
    assert_eq!(t.get_zones()[0].exit_code, Some(3));
    assert_eq!(t.get_zones()[0].abs_row_end, end);
    let closed = t.poll_events().into_iter().find_map(|e| match e {
        TerminalEvent::ZoneClosed { abs_row_end, .. } => Some(abs_row_end),
        _ => None,
    });
    assert_eq!(closed, Some(end));
}

#[test]
fn d_without_c_records_the_exit_code_on_the_command_zone() {
    let mut t = Terminal::with_scrollback(20, 6, 10);
    t.process(b"\x1b]133;A\x07$ \x1b]133;B\x07oops\r\n\x1b]133;D;2\x07");
    assert_eq!(t.get_zones()[1].exit_code, Some(2));
    assert_eq!(t.get_zones()[0].exit_code, None);
    let done = t.get_zones().to_vec();

    // A duplicate completion leaves the completed zone alone.
    t.poll_events();
    t.process(b"\r\n\x1b]133;D;9\x07");
    assert_eq!(t.get_zones(), done);
    // One that arrives on a new prompt leaves the prompt open.
    t.process(b"\x1b]133;A\x07$ ");
    let prompt = t.get_zones().to_vec();
    t.process(b"\r\n\x1b]133;D;9\x07");
    assert_eq!(t.get_zones(), prompt);
    assert!(t.open_zone().is_some());
    let closes = t
        .poll_events()
        .into_iter()
        .filter(|e| matches!(e, TerminalEvent::ZoneClosed { .. }))
        .count();
    assert_eq!(closes, 0);
}

#[test]
fn ed2_leaves_the_zone_before_a_dropped_one_closed() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    // An output ended by the next prompt, with no `D`.
    t.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\n\x1b]133;A\x07$ \x1b[2J");
    let kept = t.get_zones().to_vec();
    assert_eq!(kept.len(), 1);
    assert!(t.open_zone().is_none());
    t.poll_events();
    t.process(b"\x1b]133;D;5\x07\x1b]133;B\x07");
    assert_eq!(t.get_zones()[0], kept[0]);
    assert_eq!(t.get_zones().len(), 2);
    let closed = t
        .poll_events()
        .into_iter()
        .any(|e| matches!(e, TerminalEvent::ZoneClosed { .. }));
    assert!(!closed);
}

#[test]
fn a_command_redraw_after_ed2_leaves_the_cut_prompt_alone() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b]133;A\x07a\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[2J");
    let prompt = t.get_zones()[0].clone();
    t.process(b"\x1b]133;B\x07\x1b]133;B\x07");
    assert_eq!(t.get_zones().len(), 2);
    assert_eq!(t.get_zones()[0], prompt);
}

/// A fresh terminal holding `t`'s snapshot, capped to `cells` when given.
fn restored(t: &Terminal, cells: Option<usize>) -> Terminal {
    let snap = match cells {
        Some(cells) => t.try_capture_snapshot_capped(cells).unwrap(),
        None => t.capture_snapshot(),
    };
    let mut fresh = Terminal::with_scrollback(20, 4, 100);
    fresh.restore_from_snapshot(snap);
    fresh
}

#[test]
fn a_zone_cut_by_ed2_stays_cut_after_a_restore() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[H\x1b[2J");
    let cut = t.get_zones()[0].clone();
    for cells in [None, Some(20)] {
        let mut r = restored(&t, cells);
        let cut = r.get_zones()[0].clone();
        assert_eq!(r.open_zone().unwrap().abs_row_end, cut.abs_row_end);
        r.process(b"g\r\nh\r\n\x1b]133;A\x07");
        assert_eq!(r.get_zones()[0], cut, "{cells:?}");
        assert_ne!(r.get_zones()[1].id, cut.id, "{cells:?}");
    }
    // Still running, so it takes its result after the restore.
    let mut r = restored(&t, None);
    r.process(b"g\r\n\x1b]133;D;3\x07");
    assert_eq!(r.get_zones()[0].exit_code, Some(3));
    assert_eq!(r.get_zones()[0].abs_row_end, cut.abs_row_end);
    // A cap that keeps no history keeps no zone and no cut.
    let mut r = restored(&t, Some(0));
    assert!(r.get_zones().is_empty());
    r.process(b"\x1b]133;C\x07x\r\ny\x1b]133;D;1\x07");
    assert_eq!(r.get_zones()[0].exit_code, Some(1));
    assert!(r.get_zones()[0].abs_row_end > r.get_zones()[0].abs_row_start);
}

#[test]
fn a_finished_zone_cut_by_ed2_takes_no_result_after_a_restore() {
    let mut done_by_d = Terminal::with_scrollback(20, 4, 100);
    done_by_d.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[H\x1b[2J\x1b]133;D\x07");
    let mut replaced = Terminal::with_scrollback(20, 4, 100);
    replaced.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\n\x1b]133;A\x07$ \x1b[2J");
    for t in [done_by_d, replaced] {
        let mut r = restored(&t, None);
        let cut = r.get_zones()[0].clone();
        r.poll_events();
        assert!(r.open_zone().is_none());
        r.process(b"\x1b]133;D;5\x07");
        assert_eq!(r.get_zones(), std::slice::from_ref(&cut));
    }
}

#[test]
fn a_redraw_after_a_restore_leaves_the_cut_prompt_alone() {
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b]133;A\x07a\r\nb\r\nc\r\nd\r\ne\r\nf\x1b[2J\x1b]133;B\x07");
    let mut r = restored(&t, None);
    let prompt = r.get_zones()[0].clone();
    r.process(b"\r\n\r\n\r\n\x1b]133;A\x07\x1b]133;B\x07\x1b]133;B\x07");
    assert_eq!(r.get_zones()[0], prompt);
}

#[cfg(feature = "serde")]
#[test]
fn the_cut_is_saved_and_older_snapshots_still_decode() {
    use crate::terminal::replay_snapshot::TerminalSnapshot;
    let mut t = Terminal::with_scrollback(20, 4, 100);
    t.process(b"\x1b]133;C\x07a\r\nb\r\nc\r\nd\r\ne\r\nf");
    let mut plain = serde_json::to_value(t.capture_snapshot()).unwrap();
    assert!(plain.get("sealed_zone").is_none());

    t.process(b"\x1b[H\x1b[2J");
    let mut value = serde_json::to_value(t.capture_snapshot()).unwrap();
    let read = |value: &serde_json::Value| {
        serde_json::from_value::<TerminalSnapshot>(value.clone()).unwrap()
    };
    assert_eq!(read(&value).sealed_zone, t.capture_snapshot().sealed_zone);
    assert!(read(&value).sealed_zone.is_some());

    // A file without the field, and one that names no retained zone.
    value.as_object_mut().unwrap().remove("sealed_zone");
    assert_eq!(read(&value).sealed_zone, None);
    plain["sealed_zone"] = serde_json::json!({"id": 99, "finished": true});
    let mut r = Terminal::with_scrollback(20, 4, 100);
    r.restore_from_snapshot(read(&plain));
    assert_eq!(r.capture_snapshot().sealed_zone, None);
    r.process(b"\x1b]133;D;4\x07");
    assert_eq!(r.get_zones()[0].exit_code, Some(4));
}
