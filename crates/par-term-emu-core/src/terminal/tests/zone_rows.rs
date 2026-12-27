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
        "\x1b[H\x1b[?3J",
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
    assert!(t.get_command_outputs().is_empty());
}
