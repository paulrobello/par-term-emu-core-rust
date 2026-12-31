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

fn badge_events(term: &mut Terminal) -> Vec<Option<String>> {
    term.poll_events()
        .into_iter()
        .filter_map(|event| match event {
            TerminalEvent::BadgeChanged(text) => Some(text),
            _ => None,
        })
        .collect()
}

/// `SetBadgeFormat` for `format`, with the event it raises already drained.
fn badged(format: &str) -> Terminal {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1b]1337;SetBadgeFormat={}\x07", STANDARD.encode(format)).as_bytes());
    badge_events(&mut term);
    term
}

/// `SetUserVar=v=dev`
const SET_V_DEV: &[u8] = b"\x1b]1337;SetUserVar=v=ZGV2\x07";

#[test]
fn several_badge_changes_in_one_chunk_make_one_event() {
    let mut term = badged(r"\(v)/\(hostname)/\(bellCount)");
    term.process(&[SET_V_DEV, b"\x1b]1337;RemoteHost=me@box\x07\x07"].concat());
    assert_eq!(badge_events(&mut term), [Some("dev/box/1".to_string())]);

    term.process(SET_V_DEV);
    assert!(
        badge_events(&mut term).is_empty(),
        "the text did not change"
    );
}

#[test]
fn an_unused_variable_does_not_announce_the_badge() {
    let mut term = badged(r"\(hostname)");
    term.process(&[SET_V_DEV, b"\x07"].concat());
    term.resize(100, 30);
    assert!(badge_events(&mut term).is_empty());
}

#[test]
fn a_resize_and_a_path_announce_the_badge() {
    let mut term = badged(r"\(columns) \(path)");
    term.resize(100, 24);
    assert_eq!(badge_events(&mut term), [Some("100 ".to_string())]);

    term.set_accept_osc7(true);
    term.process(b"\x1b]1337;CurrentDir=/tmp\x07");
    assert_eq!(badge_events(&mut term), [Some("100 /tmp".to_string())]);
}

#[test]
fn a_full_reset_announces_the_badge_its_dropped_variables_changed() {
    let mut term = badged(r"[\(v)]");
    term.process(SET_V_DEV);
    badge_events(&mut term);

    term.process(b"\x1bc");
    assert_eq!(badge_events(&mut term), [Some("[]".to_string())]);
    term.process(b"\x1bc");
    assert!(badge_events(&mut term).is_empty());
}

#[test]
fn what_the_host_sets_does_not_announce_the_badge() {
    let mut term = badged(r"\(v)");
    term.set_user_var("v".to_string(), "host".to_string());
    term.set_badge_format(Some(r"<\(v)>".to_string()));
    term.process(b"x\x07");
    assert!(badge_events(&mut term).is_empty());

    term.session_variables_mut().set_custom("v", "direct");
    term.process(b"\x07");
    assert!(badge_events(&mut term).is_empty());

    let snapshot = term.capture_snapshot();
    term.restore_from_snapshot(snapshot);
    term.process(b"\x07");
    assert!(badge_events(&mut term).is_empty());
}

#[test]
fn a_program_title_reaches_the_badge() {
    for set in ["\x1b]0;vim\x07", "\x1b]2;vim\x07"] {
        let mut term = badged(r"[\(title)]");
        term.process(set.as_bytes());
        assert_eq!(badge_events(&mut term), [Some("[vim]".to_string())]);
        assert_eq!(term.evaluate_badge().as_deref(), Some("[vim]"));
        assert_eq!(
            term.session_variables().get("title").as_deref(),
            Some("vim")
        );
    }
}

#[test]
fn a_title_push_pop_and_full_reset_reach_the_badge() {
    let mut term = badged(r"[\(title)]");
    term.process(b"\x1b]2;one\x07\x1b[22t\x1b]2;two\x07");
    assert_eq!(badge_events(&mut term), [Some("[two]".to_string())]);

    term.process(b"\x1b[23t");
    assert_eq!(badge_events(&mut term), [Some("[one]".to_string())]);

    term.process(b"\x1bc");
    assert_eq!(badge_events(&mut term), [Some("[]".to_string())]);
    assert_eq!(term.session_variables().title, None);
}

#[test]
fn a_title_and_a_format_in_one_chunk_show_the_title() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut term = Terminal::new(80, 24);
    let format = STANDARD.encode(r"[\(title)]");
    term.process(format!("\x1b]2;vim\x07\x1b]1337;SetBadgeFormat={format}\x07").as_bytes());
    assert_eq!(badge_events(&mut term), [Some("[vim]".to_string())]);
}
