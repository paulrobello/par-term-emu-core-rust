// Shell integration tests
use crate::terminal::*;

#[test]
fn test_shell_integration() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Prompt start
    term.process(b"\x1b]133;A\x07");
    assert!(term.shell_integration().in_prompt());

    // Command start
    term.process(b"\x1b]133;B\x07");
    assert!(term.shell_integration().in_command_input());

    // Command executed
    term.process(b"\x1b]133;C\x07");
    assert!(term.shell_integration().in_command_output());

    // Set CWD (OSC 7 with file:// URL format)
    term.process(b"\x1b]7;file://hostname/home/user\x07");
    assert_eq!(term.shell_integration().cwd(), Some("/home/user"));
}

#[test]
fn test_zone_command_text_is_bounded() {
    let longest = |term: &Terminal| {
        term.get_zones()
            .iter()
            .filter_map(|z| z.command.as_ref())
            .map(String::len)
            .max()
    };
    let mark = |text: &str| format!("\x1b]133;C;{text}\x07");

    let mut term = Terminal::new(80, 24);
    term.process(mark(&"a".repeat(900_000)).as_bytes());
    term.process(&b"\x1b]133;A\x07\x1b]133;B\x07\r\n".repeat(1000));
    assert_eq!(longest(&term), Some(4096));

    for i in 0..1000 {
        term.process(mark(&format!("{i} {}", "b".repeat(10_000))).as_bytes());
        term.process(b"\r\n");
    }
    assert_eq!(longest(&term), Some(4096));

    // Cut after decoding, at a character boundary.
    for text in [
        format!("cmdline=a{}", "\u{e9}".repeat(4000)),
        format!("cmdline_url=a{}", "%C3%A9".repeat(4000)),
    ] {
        term.process(mark(&text).as_bytes());
        let command = term.shell_integration().command().unwrap();
        assert_eq!(command.len(), 4095);
        assert!(command.ends_with('\u{e9}'));
    }

    term.process(mark(&"c".repeat(4096)).as_bytes());
    assert_eq!(term.shell_integration().command().unwrap().len(), 4096);

    term.shell_integration_mut().set_command("d".repeat(5000));
    assert_eq!(term.shell_integration().command().unwrap().len(), 4096);

    // A state file is untrusted.
    let mut snap = term.capture_snapshot();
    for zone in &mut snap.grid.zones {
        zone.command = Some("e".repeat(100_000));
    }
    assert!(snap.estimate_size() > snap.grid.zones.len() * 100_000);
    term.restore_from_snapshot(snap);
    assert_eq!(longest(&term), Some(4096));
}
