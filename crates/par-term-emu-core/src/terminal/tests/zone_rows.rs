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
