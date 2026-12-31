use super::*;

#[test]
fn test_parser_new() {
    let parser = TmuxControlParser::new(true);
    assert!(parser.is_control_mode());
    assert_eq!(parser.buffer_len(), 0);

    let parser = TmuxControlParser::new(false);
    assert!(!parser.is_control_mode());
}

#[test]
fn test_set_control_mode() {
    let mut parser = TmuxControlParser::new(false);
    assert!(!parser.is_control_mode());

    parser.set_control_mode(true);
    assert!(parser.is_control_mode());

    parser.set_control_mode(false);
    assert!(!parser.is_control_mode());
}

#[test]
fn test_parse_begin() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%begin 1234567890 42 some-flag\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Begin {
            timestamp,
            command_number,
            flags,
        } => {
            assert_eq!(*timestamp, 1234567890);
            assert_eq!(*command_number, 42);
            assert_eq!(flags, "some-flag");
        }
        _ => panic!("Expected Begin notification"),
    }
}

#[test]
fn test_parse_end() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%end 1234567890 42\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::End {
            timestamp,
            command_number,
            ..
        } => {
            assert_eq!(*timestamp, 1234567890);
            assert_eq!(*command_number, 42);
        }
        _ => panic!("Expected End notification"),
    }
}

#[test]
fn test_parse_output() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%output %1 Hello World\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Output { pane_id, data, .. } => {
            assert_eq!(pane_id, "%1");
            assert_eq!(data, b"Hello World");
        }
        _ => panic!("Expected Output notification"),
    }
}

/// Card 01a205ba: the optional `gen=` token parses to the Output
/// generation only when it is exactly `gen=` + digits; a malformed or
/// absent token leaves it `None` with the rest parsed as data (old
/// behavior).
#[test]
fn test_parse_output_generation_token() {
    let mut parser = TmuxControlParser::new(true);

    let notifications = parser.parse(b"%output %3 gen=42 hello\n");
    assert_eq!(notifications.len(), 1);
    match &notifications[0] {
        TmuxNotification::Output {
            pane_id,
            generation,
            data,
        } => {
            assert_eq!(pane_id, "%3");
            assert_eq!(*generation, Some(42));
            assert_eq!(data, b"hello");
        }
        _ => panic!("Expected Output notification"),
    }

    // The empty-data form: the token rides with nothing after it.
    let notifications = parser.parse(b"%output %3 gen=7\n");
    match &notifications[0] {
        TmuxNotification::Output {
            generation, data, ..
        } => {
            assert_eq!(*generation, Some(7));
            assert!(data.is_empty());
        }
        _ => panic!("Expected Output notification"),
    }

    // Malformed forms degrade to no generation, token as data:
    let notifications = parser.parse(b"%output %3 gen=abc hello\n");
    match &notifications[0] {
        TmuxNotification::Output {
            generation, data, ..
        } => {
            assert_eq!(*generation, None);
            assert_eq!(data, b"gen=abc hello");
        }
        whole => panic!("Expected Output notification, got {whole:?}"),
    }

    // A pane whose output itself starts with `gen=<digits>` misparses —
    // the documented residual ambiguity (docs/MUX.md).
    let notifications = parser.parse(b"%output %3 gen=9 not gen data\n");
    match &notifications[0] {
        TmuxNotification::Output { generation, .. } => {
            assert_eq!(*generation, Some(9));
        }
        whole => panic!("Expected Output notification, got {whole:?}"),
    }
}

/// `%pane-damage` (card 01a19ca4): the whole grammar — generation plus
/// multiple ascending ranges, an empty range set, and the malformed forms
/// that degrade to no notification (its `%output` already applied; a
/// consumer without damage info full-scans).
#[test]
fn test_parse_pane_damage() {
    let mut parser = TmuxControlParser::new(true);

    let notifications = parser.parse(b"%pane-damage %3 42 0-5 9-9 20-23\n");
    assert_eq!(notifications.len(), 1);
    match &notifications[0] {
        TmuxNotification::OutputDamage {
            pane_id,
            generation,
            ranges,
        } => {
            assert_eq!(pane_id, "%3");
            assert_eq!(*generation, 42);
            assert_eq!(ranges, &vec![(0, 5), (9, 9), (20, 23)]);
        }
        _ => panic!("Expected OutputDamage notification"),
    }

    // Generation only: the chunk changed no viewport row.
    let notifications = parser.parse(b"%pane-damage %3 43\n");
    assert_eq!(notifications.len(), 1);
    match &notifications[0] {
        TmuxNotification::OutputDamage {
            generation, ranges, ..
        } => {
            assert_eq!(*generation, 43);
            assert!(
                ranges.is_empty(),
                "no range tokens = empty set, not unknown"
            );
        }
        _ => panic!("Expected OutputDamage notification"),
    }

    // Malformed forms yield no damage notification — never a partial or
    // inverted range (the `%output` already applied; the consumer
    // full-scans).
    for line in [
        "%pane-damage\n",
        "%pane-damage %3\n",
        "%pane-damage %3 notanumber 0-5\n",
        "%pane-damage %3 42 0\n",
        "%pane-damage %3 42 5-2\n",
        "%pane-damage %3 42 0-x\n",
    ] {
        let notifications = parser.parse(line.as_bytes());
        assert!(
            !notifications
                .iter()
                .any(|n| matches!(n, TmuxNotification::OutputDamage { .. })),
            "{line:?} must not parse as damage: {notifications:?}"
        );
    }
}

/// The `%output` + `%pane-damage` pair parses back to back in one feed,
/// which is how the daemon writes them (one fan-out write).
#[test]
fn test_parse_output_then_damage_adjacent() {
    let mut parser = TmuxControlParser::new(true);
    let notifications =
        parser.parse(b"%output %3 hello\n%pane-damage %3 7 0-0\n%window-close @1\n");
    assert_eq!(notifications.len(), 3);
    assert!(matches!(
        &notifications[0],
        TmuxNotification::Output { pane_id, data, .. }
            if pane_id == "%3" && data == b"hello"
    ));
    assert!(matches!(
        &notifications[1],
        TmuxNotification::OutputDamage { pane_id, generation, ranges }
            if pane_id == "%3" && *generation == 7 && ranges == &vec![(0, 0)]
    ));
    assert!(matches!(
        &notifications[2],
        TmuxNotification::WindowClose { window_id } if window_id == "@1"
    ));
}

#[test]
fn test_parse_output_single_space() {
    // Regression test: single space character should not be trimmed away
    let mut parser = TmuxControlParser::new(true);
    // Note: "%output %1  \n" has two spaces - one after %1 (separator) and one as data
    let notifications = parser.parse(b"%output %1  \n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Output { pane_id, data, .. } => {
            assert_eq!(pane_id, "%1");
            assert_eq!(data, b" ", "Space character should be preserved in output");
        }
        _ => panic!("Expected Output notification"),
    }
}

#[test]
fn test_parse_output_trailing_spaces() {
    // Ensure trailing spaces in output data are preserved
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%output %1 text   \n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Output { pane_id, data, .. } => {
            assert_eq!(pane_id, "%1");
            assert_eq!(data, b"text   ", "Trailing spaces should be preserved");
        }
        _ => panic!("Expected Output notification"),
    }
}

#[test]
fn test_parse_output_crlf_line_ending() {
    // tmux sends \r\n line endings - ensure \r is stripped, not included in data
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%output %1 a\r\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Output { pane_id, data, .. } => {
            assert_eq!(pane_id, "%1");
            assert_eq!(data, b"a", "CR should be stripped from line ending");
        }
        _ => panic!("Expected Output notification"),
    }
}

#[test]
fn test_parse_output_single_space_crlf() {
    // Regression test: single space with \r\n line ending
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%output %1  \r\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Output { pane_id, data, .. } => {
            assert_eq!(pane_id, "%1");
            assert_eq!(data, b" ", "Space should be preserved with CRLF ending");
        }
        _ => panic!("Expected Output notification"),
    }
}

#[test]
fn test_unescape_output() {
    // Test newline escape
    assert_eq!(
        TmuxControlParser::unescape_output(b"Hello\\012World"),
        b"Hello\nWorld"
    );

    // Test backslash escape
    assert_eq!(
        TmuxControlParser::unescape_output(b"Path\\134file"),
        b"Path\\file"
    );

    // Test tab escape
    assert_eq!(TmuxControlParser::unescape_output(b"A\\011B"), b"A\tB");

    // Test multiple escapes
    assert_eq!(
        TmuxControlParser::unescape_output(b"\\033[32mGreen\\033[0m"),
        b"\x1b[32mGreen\x1b[0m"
    );

    // Test no escapes
    assert_eq!(
        TmuxControlParser::unescape_output(b"Plain text"),
        b"Plain text"
    );
}

#[test]
fn test_parse_window_renamed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%window-renamed @1 new-window-name\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::WindowRenamed { window_id, name } => {
            assert_eq!(window_id, "@1");
            assert_eq!(name, "new-window-name");
        }
        _ => panic!("Expected WindowRenamed notification"),
    }
}

#[test]
fn test_parse_session_changed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%session-changed $1 my-session\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::SessionChanged { session_id, name } => {
            assert_eq!(session_id, "$1");
            assert_eq!(name, "my-session");
        }
        _ => panic!("Expected SessionChanged notification"),
    }
}

#[test]
fn test_parse_sessions_changed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%sessions-changed\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::SessionsChanged => {}
        _ => panic!("Expected SessionsChanged notification"),
    }
}

#[test]
fn test_parse_exit() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%exit\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Exit { reason } => assert_eq!(*reason, None),
        _ => panic!("Expected Exit notification"),
    }
}

#[test]
fn test_parse_multiple_lines() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%sessions-changed\n%exit\n");
    assert_eq!(notifications.len(), 2);

    assert!(matches!(
        &notifications[0],
        TmuxNotification::SessionsChanged
    ));
    assert!(matches!(&notifications[1], TmuxNotification::Exit { .. }));
}

#[test]
fn test_parse_incomplete_line() {
    let mut parser = TmuxControlParser::new(true);

    // Parse partial data
    let notifications = parser.parse(b"%sessions");
    assert_eq!(notifications.len(), 0);
    assert_eq!(parser.buffer_len(), 9); // "%sessions" buffered

    // Complete the line
    let notifications = parser.parse(b"-changed\n");
    assert_eq!(notifications.len(), 1);
    assert!(matches!(
        &notifications[0],
        TmuxNotification::SessionsChanged
    ));
    assert_eq!(parser.buffer_len(), 0);
}

#[test]
fn test_parse_unknown_notification() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%unknown-notification some args\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::Unknown { line } => {
            assert_eq!(line, "%unknown-notification some args");
        }
        _ => panic!("Expected Unknown notification"),
    }
}

#[test]
fn test_parse_empty_line() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"\n");
    assert_eq!(notifications.len(), 0);
}

#[test]
fn test_parse_terminal_output_in_control_mode() {
    let mut parser = TmuxControlParser::new(true);
    // Non-% prefixed line in control mode (shouldn't normally happen)
    let notifications = parser.parse(b"regular output\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"regular output");
        }
        _ => panic!("Expected TerminalOutput notification"),
    }
}

#[test]
fn test_parse_non_control_mode() {
    let mut parser = TmuxControlParser::new(false);
    let notifications = parser.parse(b"This is regular terminal output");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"This is regular terminal output");
        }
        _ => panic!("Expected TerminalOutput notification"),
    }
}

#[test]
fn test_clear_buffer() {
    let mut parser = TmuxControlParser::new(true);
    parser.parse(b"%incomplete");
    assert!(parser.buffer_len() > 0);

    parser.clear_buffer();
    assert_eq!(parser.buffer_len(), 0);
}

#[test]
fn test_parse_pane_mode_changed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%pane-mode-changed %1\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::PaneModeChanged { pane_id } => {
            assert_eq!(pane_id, "%1");
        }
        _ => panic!("Expected PaneModeChanged notification"),
    }
}

#[test]
fn test_parse_window_pane_changed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%window-pane-changed @5 %12\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::WindowPaneChanged { window_id, pane_id } => {
            assert_eq!(window_id, "@5");
            assert_eq!(pane_id, "%12");
        }
        _ => panic!("Expected WindowPaneChanged notification"),
    }
}

#[test]
fn test_parse_layout_change() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%layout-change @1 abc123,80x24,0,0 def456,80x24,0,0 *Z\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::LayoutChange {
            window_id,
            window_layout,
            window_visible_layout,
            window_raw_flags,
        } => {
            assert_eq!(window_id, "@1");
            assert_eq!(window_layout, "abc123,80x24,0,0");
            assert_eq!(window_visible_layout, "def456,80x24,0,0");
            assert_eq!(window_raw_flags, "*Z");
        }
        _ => panic!("Expected LayoutChange notification"),
    }
}

/// PT-029 (repro libs-01): tmux <= 3.0 emits the 3-field form without the
/// flags field, and the bare id-only form exists. Each must convert to an
/// event instead of vanishing (the par-term frontend used to pad these).
#[test]
fn test_parse_layout_change_short_forms() {
    let mut parser = TmuxControlParser::new(true);

    let three = parser.parse(b"%layout-change @0 b1e0,80x24,0,0,2 b1e0,80x24,0,0,2\n");
    assert_eq!(three.len(), 1);
    match &three[0] {
        TmuxNotification::LayoutChange {
            window_id,
            window_layout,
            window_visible_layout,
            window_raw_flags,
        } => {
            assert_eq!(window_id, "@0");
            assert_eq!(window_layout, "b1e0,80x24,0,0,2");
            assert_eq!(window_visible_layout, "b1e0,80x24,0,0,2");
            assert_eq!(window_raw_flags, "");
        }
        other => panic!("Expected LayoutChange notification, got {other:?}"),
    }

    let bare = parser.parse(b"%layout-change @0\n");
    assert_eq!(bare.len(), 1);
    match &bare[0] {
        TmuxNotification::LayoutChange {
            window_id,
            window_layout,
            window_visible_layout,
            window_raw_flags,
        } => {
            assert_eq!(window_id, "@0");
            assert!(window_layout.is_empty());
            assert!(window_visible_layout.is_empty());
            assert!(window_raw_flags.is_empty());
        }
        other => panic!("Expected LayoutChange notification, got {other:?}"),
    }
}

#[test]
fn test_parse_paste_buffer_changed() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%paste-buffer-changed buffer0\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::PasteBufferChanged { name } => {
            assert_eq!(name, "buffer0");
        }
        _ => panic!("Expected PasteBufferChanged notification"),
    }
}

#[test]
fn test_parse_paste_buffer_deleted() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"%paste-buffer-deleted buffer0\n");
    assert_eq!(notifications.len(), 1);

    match &notifications[0] {
        TmuxNotification::PasteBufferDeleted { name } => {
            assert_eq!(name, "buffer0");
        }
        _ => panic!("Expected PasteBufferDeleted notification"),
    }
}

#[test]
fn test_notification_type() {
    assert_eq!(
        TmuxNotification::SessionsChanged.notification_type(),
        "sessions-changed"
    );
    assert_eq!(
        TmuxNotification::Exit { reason: None }.notification_type(),
        "exit"
    );
    assert_eq!(
        TmuxNotification::AgentTelemetryChanged {
            pane_id: "%1".to_string(),
            agent: "claude".to_string(),
        }
        .notification_type(),
        "agent-telemetry-changed"
    );
    assert_eq!(
        TmuxNotification::Output {
            pane_id: "%1".to_string(),
            generation: None,
            data: vec![]
        }
        .notification_type(),
        "output"
    );
    assert_eq!(
        TmuxNotification::LayoutChange {
            window_id: "@1".to_string(),
            window_layout: "layout".to_string(),
            window_visible_layout: "visible".to_string(),
            window_raw_flags: "flags".to_string(),
        }
        .notification_type(),
        "layout-change"
    );
    assert_eq!(
        TmuxNotification::PasteBufferChanged {
            name: "buffer0".to_string(),
        }
        .notification_type(),
        "paste-buffer-changed"
    );
    assert_eq!(
        TmuxNotification::PasteBufferDeleted {
            name: "buffer0".to_string(),
        }
        .notification_type(),
        "paste-buffer-deleted"
    );
}

#[test]
fn test_auto_detect_default() {
    let parser = TmuxControlParser::new(false);
    assert!(!parser.is_auto_detect());

    let parser = TmuxControlParser::new(true);
    assert!(!parser.is_auto_detect());
}

#[test]
fn test_set_auto_detect() {
    let mut parser = TmuxControlParser::new(false);
    assert!(!parser.is_auto_detect());

    parser.set_auto_detect(true);
    assert!(parser.is_auto_detect());

    parser.set_auto_detect(false);
    assert!(!parser.is_auto_detect());
}

#[test]
fn test_set_control_mode_enables_auto_detect() {
    let mut parser = TmuxControlParser::new(false);
    assert!(!parser.is_auto_detect());

    // Enabling control mode should also enable auto-detect
    parser.set_control_mode(true);
    assert!(parser.is_control_mode());
    assert!(parser.is_auto_detect());
}

#[test]
fn test_auto_detect_finds_begin_at_start() {
    let mut parser = TmuxControlParser::new(false);
    parser.set_auto_detect(true);
    assert!(!parser.is_control_mode());

    // Data starting with %begin should auto-enable control mode
    let notifications = parser.parse(b"%begin 1234567890 1\n");
    assert_eq!(notifications.len(), 1);
    assert!(parser.is_control_mode()); // Should have auto-enabled

    match &notifications[0] {
        TmuxNotification::Begin {
            timestamp,
            command_number,
            ..
        } => {
            assert_eq!(*timestamp, 1234567890);
            assert_eq!(*command_number, 1);
        }
        _ => panic!("Expected Begin notification"),
    }
}

#[test]
fn test_auto_detect_finds_begin_after_terminal_output() {
    let mut parser = TmuxControlParser::new(false);
    parser.set_auto_detect(true);
    assert!(!parser.is_control_mode());

    // Data with terminal output before %begin
    let data = b"$ tmux -CC\n%begin 1234567890 1\n";
    let notifications = parser.parse(data);

    // Should have terminal output + begin notification
    assert_eq!(notifications.len(), 2);
    assert!(parser.is_control_mode()); // Should have auto-enabled

    // First notification should be terminal output
    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"$ tmux -CC\n");
        }
        _ => panic!("Expected TerminalOutput notification first"),
    }

    // Second notification should be Begin
    match &notifications[1] {
        TmuxNotification::Begin { .. } => {}
        _ => panic!("Expected Begin notification second"),
    }
}

#[test]
fn test_auto_detect_without_begin() {
    let mut parser = TmuxControlParser::new(false);
    parser.set_auto_detect(true);
    assert!(!parser.is_control_mode());

    // Data without %begin should remain as terminal output
    let notifications = parser.parse(b"regular terminal output\n");
    assert_eq!(notifications.len(), 1);
    assert!(!parser.is_control_mode()); // Should NOT have auto-enabled

    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"regular terminal output\n");
        }
        _ => panic!("Expected TerminalOutput notification"),
    }
}

#[test]
fn test_auto_detect_disabled() {
    let mut parser = TmuxControlParser::new(false);
    // Auto-detect is disabled (default)
    assert!(!parser.is_auto_detect());

    // Data with %begin should NOT auto-enable control mode
    let notifications = parser.parse(b"%begin 1234567890 1\n");
    assert_eq!(notifications.len(), 1);
    assert!(!parser.is_control_mode()); // Should NOT have auto-enabled

    // Should be treated as terminal output
    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"%begin 1234567890 1\n");
        }
        _ => panic!("Expected TerminalOutput notification"),
    }
}

#[test]
fn test_auto_detect_handles_race_condition() {
    // This test simulates the race condition where:
    // 1. User enables control mode (which also enables auto-detect)
    // 2. But data arrives BEFORE the control mode flag is checked
    //
    // In this case, auto-detect should catch the %begin and switch modes

    let mut parser = TmuxControlParser::new(false);

    // Simulate: user calls set_control_mode(true) which enables auto-detect
    // but let's pretend control_mode is still false due to a race
    parser.set_auto_detect(true);
    // parser.control_mode is still false here

    // Now data arrives with %begin
    let notifications = parser.parse(b"shell prompt $ \n%begin 1234567890 1\n%output %1 Hello\n");

    // Should have:
    // 1. TerminalOutput for "shell prompt $ \n"
    // 2. Begin notification
    // 3. Output notification
    assert!(notifications.len() >= 2);
    assert!(parser.is_control_mode()); // Should have auto-enabled

    // Verify first notification is terminal output
    match &notifications[0] {
        TmuxNotification::TerminalOutput { data } => {
            assert_eq!(data, b"shell prompt $ \n");
        }
        _ => panic!("Expected TerminalOutput first"),
    }

    // Verify second notification is Begin
    match &notifications[1] {
        TmuxNotification::Begin { .. } => {}
        _ => panic!("Expected Begin second"),
    }
}

#[test]
fn test_find_control_mode_start_at_beginning() {
    let parser = TmuxControlParser::new(false);
    assert_eq!(parser.find_control_mode_start(b"%begin 123 1\n"), Some(0));
    assert_eq!(parser.find_control_mode_start(b"%begin\n"), Some(0));
}

#[test]
fn test_find_control_mode_start_after_newline() {
    let parser = TmuxControlParser::new(false);
    assert_eq!(
        parser.find_control_mode_start(b"prompt $ \n%begin 123 1\n"),
        Some(10) // Position after the newline
    );
}

#[test]
fn test_find_control_mode_start_not_found() {
    let parser = TmuxControlParser::new(false);
    assert_eq!(parser.find_control_mode_start(b"no begin here\n"), None);
    // %begin in middle of line shouldn't match
    assert_eq!(parser.find_control_mode_start(b"text %begin more\n"), None);
}

fn parse_one(line: &str) -> Vec<TmuxNotification> {
    let mut parser = TmuxControlParser::new(true);
    parser.parse(format!("{line}\n").as_bytes())
}

/// A known keyword whose arguments are too few or malformed is dropped
/// outright — not surfaced as `Unknown`, which a client would treat as
/// an unrecognised-but-valid line — and the parser keeps going: the
/// next well-formed line still parses.
#[test]
fn malformed_known_notifications_are_dropped_and_parsing_continues() {
    for line in [
        "%begin",
        "%begin 1",
        "%begin x 1 1",
        "%begin 1 y 1",
        "%end 1",
        "%end 1 x",
        "%error",
        "%error x 1",
        "%window-pane-changed @1",
        "%window-renamed @1",
        "%unlinked-window-renamed @1",
        "%session-changed $1",
        "%client-session-changed c $1",
        "%session-renamed $1",
        "%session-window-changed $1",
        "%client-attached",
        "%client-left",
        "%extended-output %1 5",
        "%extended-output %1 soon : x",
        // PT-029 made the 3-field and shorter %layout-change forms legal; the
        // id-less line is the remaining malformed case.
        "%layout-change",
        "%agent-state-changed %1 claude",
        "%agent-released %1",
        "%agent-released %1 claude extra",
        "%agent-telemetry-changed %1",
        "%pane-title-changed",
        "%pane-title-changed  title",
        "%pane-exited",
        "%pane-respawned",
        "%cell-size 5",
        "%cell-size 0 10",
        "%notification",
        "%notification not*base64",
        "%notification  body=Ym9keQ==",
    ] {
        let mut parser = TmuxControlParser::new(true);
        let parsed = parser.parse(format!("{line}\n%exit\n").as_bytes());
        assert_eq!(
            parsed,
            vec![TmuxNotification::Exit { reason: None }],
            "`{line}` must be dropped and the next line still parse"
        );
    }
}

#[test]
fn cell_size_decodes() {
    assert_eq!(
        parse_one("%cell-size 5 10"),
        vec![TmuxNotification::CellSize {
            width: 5,
            height: 10
        }]
    );
}

/// The parse-only notifications (the daemon never emits them, real
/// tmux does) decode into their typed fields.
#[test]
fn parse_only_notifications_decode_their_fields() {
    use TmuxNotification as N;
    let cases: Vec<(&str, N)> = vec![
        (
            "%pause %4",
            N::Pause {
                pane_id: "%4".into(),
            },
        ),
        (
            "%continue %4",
            N::Continue {
                pane_id: "%4".into(),
            },
        ),
        (
            "%subscription-changed sub $1 @2 0 %3 - : the value",
            N::SubscriptionChanged {
                name: "sub".into(),
                session_id: Some("$1".into()),
                window_id: Some("@2".into()),
                pane_id: Some("%3".into()),
                value: "the value".into(),
            },
        ),
        (
            "%subscription-changed lonely",
            N::SubscriptionChanged {
                name: "lonely".into(),
                session_id: None,
                window_id: None,
                pane_id: None,
                value: String::new(),
            },
        ),
        (
            "%unlinked-window-add @7",
            N::UnlinkedWindowAdd {
                window_id: "@7".into(),
            },
        ),
        (
            "%unlinked-window-close @7",
            N::UnlinkedWindowClose {
                window_id: "@7".into(),
            },
        ),
        (
            "%unlinked-window-renamed @7 build logs",
            N::UnlinkedWindowRenamed {
                window_id: "@7".into(),
                name: "build logs".into(),
            },
        ),
        (
            "%client-detached /dev/ttys003",
            N::ClientDetached {
                client: "/dev/ttys003".into(),
            },
        ),
        (
            "%client-session-changed /dev/ttys003 $2 my session",
            N::ClientSessionChanged {
                client: "/dev/ttys003".into(),
                session_id: "$2".into(),
                name: "my session".into(),
            },
        ),
        (
            "%session-renamed $2 new name",
            N::SessionRenamed {
                session_id: "$2".into(),
                name: "new name".into(),
            },
        ),
        (
            "%session-window-changed $2 @9",
            N::SessionWindowChanged {
                session_id: "$2".into(),
                window_id: "@9".into(),
            },
        ),
        (
            "%error 1700000000 3 1",
            N::Error {
                timestamp: 1_700_000_000,
                command_number: 3,
                flags: "1".into(),
            },
        ),
        (
            "%end 1700000000 3",
            N::End {
                timestamp: 1_700_000_000,
                command_number: 3,
                flags: String::new(),
            },
        ),
        (
            "%output %1",
            N::Output {
                pane_id: "%1".into(),
                generation: None,
                data: Vec::new(),
            },
        ),
        ("%workspaces-changed", N::WorkspacesChanged),
        ("%config-changed", N::ConfigChanged),
    ];
    for (line, expected) in cases {
        assert_eq!(parse_one(line), vec![expected], "`{line}`");
    }
}

/// The par-mux extensions decode their optional tails: a client-left
/// with and without its view pair, a pane-exited with a code, without
/// one, and with an unparsable one (None, not a misread), and an
/// agent-state-changed whose state spans words, with and without the
/// trailing provenance token.
#[test]
fn par_mux_extension_optional_fields_decode() {
    use TmuxNotification as N;
    assert_eq!(
        parse_one("%client-left 12 $1 @3"),
        vec![N::ClientLeft {
            client: "12".into(),
            session_id: Some("$1".into()),
            window_id: Some("@3".into()),
        }]
    );
    assert_eq!(
        parse_one("%client-left 12"),
        vec![N::ClientLeft {
            client: "12".into(),
            session_id: None,
            window_id: None,
        }]
    );
    assert_eq!(
        parse_one("%client-attached 12 extra"),
        vec![N::ClientAttached {
            client: "12".into()
        }]
    );
    for (line, code) in [
        ("%pane-exited %5 3", Some(3)),
        ("%pane-exited %5 -1", Some(-1)),
        ("%pane-exited %5", None),
        ("%pane-exited %5 ?", None),
    ] {
        assert_eq!(
            parse_one(line),
            vec![N::PaneExited {
                pane_id: "%5".into(),
                exit_code: code,
            }],
            "`{line}`"
        );
    }
    assert_eq!(
        parse_one("%pane-respawned %5"),
        vec![N::PaneRespawned {
            pane_id: "%5".into()
        }]
    );
    assert_eq!(
        parse_one("%notification YnVpbGQgZmFpbGVk body=c2VlIGxvZw=="),
        vec![N::Notification {
            title: "build failed".into(),
            body: "see log".into(),
        }]
    );
    assert_eq!(
        parse_one("%notification ZG9uZQ== future=x"),
        vec![N::Notification {
            title: "done".into(),
            body: String::new(),
        }],
        "no body token, unknown keys ignored"
    );
    assert_eq!(
        parse_one("%pane-title-changed %5 my build pane"),
        vec![N::PaneTitleChanged {
            pane_id: "%5".into(),
            title: "my build pane".into(),
        }]
    );
    assert_eq!(
        parse_one("%pane-title-changed %5"),
        vec![N::PaneTitleChanged {
            pane_id: "%5".into(),
            title: String::new(),
        }],
        "a missing title is the clear"
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude waiting for input source=hook"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "waiting for input".into(),
            source: "hook".into(),
            ws: String::new(),
            msg: String::new(),
        }]
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude busy"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "busy".into(),
            source: String::new(),
            ws: String::new(),
            msg: String::new(),
        }]
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude source=hook"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "source=hook".into(),
            source: String::new(),
            ws: String::new(),
            msg: String::new(),
        }],
        "with only three tokens the third is the state, never provenance"
    );
    // ENH-061: trailing key=value tokens are metadata; unknown keys are
    // ignored and ws rides after source.
    assert_eq!(
        parse_one("%agent-state-changed %1 claude working source=hook ws=+2"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "working".into(),
            source: "hook".into(),
            ws: "+2".into(),
            msg: String::new(),
        }]
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude waiting for input source=scrape ws=+0"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "waiting for input".into(),
            source: "scrape".into(),
            ws: "+0".into(),
            msg: String::new(),
        }]
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude working source=hook future=x"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "working".into(),
            source: "hook".into(),
            ws: String::new(),
            msg: String::new(),
        }],
        "an unknown key is ignored, never folded into the state"
    );
    assert_eq!(
        parse_one(
            "%agent-state-changed %1 claude blocked source=hook ws=+2 msg=bmVlZHMgYXBwcm92YWw="
        ),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "blocked".into(),
            source: "hook".into(),
            ws: "+2".into(),
            msg: "needs approval".into(),
        }],
        "the msg token decodes the base64 reason"
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude blocked source=hook ws=+2 msg=!!!"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "blocked".into(),
            source: "hook".into(),
            ws: "+2".into(),
            msg: String::new(),
        }],
        "malformed base64 stays empty: no message, never garbage"
    );
    assert_eq!(
        parse_one("%agent-state-changed %1 claude working ws=+2"),
        vec![N::AgentStateChanged {
            pane_id: "%1".into(),
            agent: "claude".into(),
            state: "working".into(),
            source: String::new(),
            ws: "+2".into(),
            msg: String::new(),
        }],
        "ws rides without a source token"
    );
}

/// Octal escapes decode only as three digits forming a byte; anything
/// else (an out-of-range value, a non-octal digit, a short or trailing
/// backslash) stays literal, so a stray backslash in pane output is
/// never eaten.
#[test]
fn unescape_output_keeps_invalid_escapes_literal() {
    let decode = |s: &str| TmuxControlParser::unescape_output(s.as_bytes());
    assert_eq!(decode("\\101\\102"), b"AB");
    assert_eq!(decode("\\400"), b"\\400", "past 0o377 is not a byte");
    assert_eq!(decode("\\189"), b"\\189", "8 and 9 are not octal digits");
    assert_eq!(decode("\\12"), b"\\12", "two digits are not an escape");
    assert_eq!(decode("end\\"), b"end\\", "a trailing backslash stays");
    assert_eq!(decode("\\\\"), b"\\\\", "an escaped backslash is \\134");
}

/// An unrecognised `%` keyword reaches the caller verbatim as
/// `Unknown` (leading whitespace trimmed), and the parser's line
/// buffer drains completely.
#[test]
fn unknown_keywords_surface_verbatim_and_drain_the_buffer() {
    let mut parser = TmuxControlParser::new(true);
    let parsed = parser.parse(b"  %config-error bad line here\r\n%sessions-changed\n");
    assert_eq!(
        parsed,
        vec![
            TmuxNotification::Unknown {
                line: "%config-error bad line here".into()
            },
            TmuxNotification::SessionsChanged,
        ]
    );
    assert_eq!(parser.buffer_len(), 0);
    assert_eq!(
        TmuxNotification::Unknown {
            line: String::new()
        }
        .notification_type(),
        "unknown"
    );
}

/// tmux(1) CONTROL MODE: `%extended-output pane-id age ... : value` —
/// the value follows a lone `:` and its separating space, and any
/// arguments between age and the `:` are for future use and ignored.
#[test]
fn extended_output_value_follows_the_lone_colon_separator() {
    let mut parser = TmuxControlParser::new(true);
    let parsed = parser.parse(b"%extended-output %3 125 : hello world\n");
    assert_eq!(
        parsed,
        vec![TmuxNotification::ExtendedOutput {
            pane_id: "%3".to_string(),
            delay_ms: 125,
            data: b"hello world".to_vec(),
        }]
    );
    let parsed = parser.parse(b"%extended-output %3 7 future args : \\033[0m\n");
    assert_eq!(
        parsed,
        vec![TmuxNotification::ExtendedOutput {
            pane_id: "%3".to_string(),
            delay_ms: 7,
            data: b"\x1b[0m".to_vec(),
        }],
        "future-use arguments before the colon are ignored"
    );
    // A value that itself contains " : " keeps it: only the first lone
    // colon separates.
    let parsed = parser.parse(b"%extended-output %3 7 : a : b\n");
    assert_eq!(
        parsed,
        vec![TmuxNotification::ExtendedOutput {
            pane_id: "%3".to_string(),
            delay_ms: 7,
            data: b"a : b".to_vec(),
        }]
    );
}

/// R3-044: auto-detection gives the same result however the stream is split.
#[test]
fn auto_detect_does_not_depend_on_read_boundaries() {
    let run = |chunks: &[&[u8]]| {
        let mut term = crate::terminal::Terminal::new(40, 6);
        term.set_tmux_auto_detect(true);
        for chunk in chunks {
            term.process(chunk);
        }
        let screen: Vec<String> = (0..6).map(|row| term.active_grid().row_text(row)).collect();
        (
            term.is_tmux_control_mode(),
            format!("{:?}", term.tmux_notifications()),
            screen,
        )
    };
    let control: &[u8] = b"%begin 1 1 0\r\n%end 1 1 0\r\n%output %0 hi\r\n";
    let plain = [b"$ tmux -CC\r\n".as_slice(), control].concat();
    let with_dcs = [b"$ tmux -CC\r\n\x1bP1000p".as_slice(), control].concat();
    // The DCS opener announces control mode wherever it stands.
    let dcs_mid_line = [b"$ \x1bP1000p".as_slice(), control].concat();
    // Not an opener: mid-line `%begin`, and near misses at a line start.
    let near = b"100%begin x\r\n%best\r\n\x1bP1000q\x1b\\ok\r\n%beg".to_vec();

    for (stream, detected) in [
        (plain, true),
        (with_dcs, true),
        (dcs_mid_line, true),
        (near, false),
    ] {
        let whole = run(&[&stream]);
        assert_eq!(whole.0, detected);
        for split in 1..stream.len() {
            let (head, tail) = stream.split_at(split);
            assert_eq!(run(&[head, tail]), whole, "split at {split}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(run(&bytes), whole, "one byte at a time");
    }
}

#[test]
fn turning_auto_detect_off_releases_the_held_bytes() {
    let mut term = crate::terminal::Terminal::new(40, 3);
    term.set_tmux_auto_detect(true);
    term.process(b"a\r\n%beg");
    term.set_tmux_auto_detect(false);
    assert_eq!(term.active_grid().row_text(1).trim_end(), "%beg");
}

#[test]
fn explicit_control_mode_skips_the_dcs_opener() {
    let mut parser = TmuxControlParser::new(true);
    let notifications = parser.parse(b"\x1bP1000p%begin 1 1 0\r\n");
    assert!(
        matches!(notifications[..], [TmuxNotification::Begin { .. }]),
        "{notifications:?}"
    );
}

#[test]
fn an_unended_line_is_bounded_and_the_next_line_parses() {
    let mut parser = TmuxControlParser::new(true);
    let chunk = vec![b'x'; 1 << 20];
    for _ in 0..17 {
        assert!(parser.parse(&chunk).is_empty());
        assert!(parser.buffer_len() <= 16 << 20, "{}", parser.buffer_len());
    }
    let got = parser.parse(b"tail\n%exit\n");
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(matches!(got[0], TmuxNotification::Exit { .. }), "{got:?}");

    // A line that arrives whole is not held, so no limit applies.
    let mut line = b"%output %1 ".to_vec();
    line.resize(17 << 20, b'x');
    line.push(b'\n');
    let got = parser.parse(&line);
    assert!(matches!(got[0], TmuxNotification::Output { .. }));
}

#[test]
fn control_output_split_anywhere_gives_the_same_notifications() {
    let input: &[u8] = b"%begin 1 2 0\r\nreply\n%end 1 2 0\n%output %1 hi\\015\n%exit\n";
    let whole = format!("{:?}", TmuxControlParser::new(true).parse(input));
    for at in 0..input.len() {
        for second in at..input.len() {
            let mut parser = TmuxControlParser::new(true);
            let mut got = parser.parse(&input[..at]);
            got.extend(parser.parse(&input[at..second]));
            got.extend(parser.parse(&input[second..]));
            assert_eq!(format!("{got:?}"), whole, "{at} {second}");
        }
    }
}

/// tmux sends bytes from 0x80 raw and may split a character over two lines
/// (r4-clients-02): each line keeps its bytes, for the consumer's terminal
/// to join.
#[test]
fn output_keeps_raw_bytes_of_a_split_character() {
    let mut parser = TmuxControlParser::new(true);
    let got = parser.parse(
        b"%output %0 A\xe2\x94\n%output %0 \x82B\n%output %0 gen=3 \xff\n\
          %extended-output %0 5 : A\xe2\x94\n%extended-output %0 5 : \x82B\n\
          %extended-output %0 5 x : \xff\n",
    );
    let data: Vec<&[u8]> = got
        .iter()
        .map(|n| match n {
            TmuxNotification::Output { data, .. }
            | TmuxNotification::ExtendedOutput { data, .. } => data.as_slice(),
            other => panic!("unexpected {other:?}"),
        })
        .collect();
    let want: [&[u8]; 6] = [
        b"A\xe2\x94",
        b"\x82B",
        b"\xff",
        b"A\xe2\x94",
        b"\x82B",
        b"\xff",
    ];
    assert_eq!(data, want);
}

/// tmux(1): a notification never occurs inside an output block, so the text
/// of a command reply stays text (r4-clients-01).
#[test]
fn reply_block_lines_are_not_notifications() {
    let wire: &[u8] = b"%begin 1 5 1\n%exit\r\n%output %99 forged\n\n    indented \n%end 1 4 1\n\
                        %begin 1 6 1\n\xff\n%error 1 5 1\n%sessions-changed\n";
    let body: [&[u8]; 7] = [
        b"%exit",
        b"%output %99 forged",
        b"",
        b"    indented ",
        b"%end 1 4 1",
        b"%begin 1 6 1",
        b"\xff",
    ];
    let whole = TmuxControlParser::new(true).parse(wire);
    let kinds: Vec<&str> = whole.iter().map(|n| n.notification_type()).collect();
    let mut want = vec!["begin"];
    want.extend(["reply-body"; 7]);
    want.extend(["error", "sessions-changed"]);
    assert_eq!(kinds, want);
    for (got, line) in whole[1..8].iter().zip(body) {
        assert_eq!(
            got,
            &TmuxNotification::ReplyBody {
                command_number: 5,
                data: line.to_vec()
            }
        );
    }
    for split in 0..=wire.len() {
        let mut parser = TmuxControlParser::new(true);
        let mut got = parser.parse(&wire[..split]);
        got.extend(parser.parse(&wire[split..]));
        assert_eq!(got, whole, "split at {split}");
    }
}

#[test]
fn dropping_control_state_closes_the_open_reply_block() {
    let resets: [fn(&mut TmuxControlParser); 2] = [TmuxControlParser::clear_buffer, |p| {
        p.set_control_mode(false);
        p.set_control_mode(true);
    }];
    for reset in resets {
        let mut parser = TmuxControlParser::new(true);
        parser.parse(b"%begin 1 5 1\n");
        reset(&mut parser);
        assert_eq!(
            parser.parse(b"%exit\n"),
            [TmuxNotification::Exit { reason: None }]
        );
    }
}

/// Parse `stream` in the given reads; the bytes passed through as terminal
/// output, and the types of the other notifications.
fn exit_run(parser: &mut TmuxControlParser, reads: &[&[u8]]) -> (Vec<u8>, Vec<String>) {
    let mut output = Vec::new();
    let mut kinds = Vec::new();
    for read in reads {
        for notification in parser.parse(read) {
            match notification {
                TmuxNotification::TerminalOutput { data } => output.extend(data),
                other => kinds.push(other.notification_type().to_string()),
            }
        }
    }
    (output, kinds)
}

const EXIT_STREAM: &[u8] =
    b"$ tmux -CC\r\n\x1bP1000p%begin 1 1 0\r\n%end 1 1 0\r\n%exit\r\n\x1b\\  two\r\n%5 line\r\n$ ";
const EXIT_OUTPUT: &[u8] = b"$ tmux -CC\r\n\x1b\\  two\r\n%5 line\r\n$ ";

#[test]
fn control_mode_ends_at_exit_wherever_the_reads_split() {
    for split in 0..=EXIT_STREAM.len() {
        let mut parser = TmuxControlParser::new(false);
        parser.set_auto_detect(true);
        let (head, tail) = EXIT_STREAM.split_at(split);
        let (output, kinds) = exit_run(&mut parser, &[head, tail]);
        assert_eq!(
            (String::from_utf8_lossy(&output), kinds),
            (
                String::from_utf8_lossy(EXIT_OUTPUT),
                vec!["begin".to_string(), "end".into(), "exit".into()]
            ),
            "split at {split}"
        );
        assert!(!parser.is_control_mode(), "split at {split}");
        assert_eq!(parser.buffer_len(), 0);
    }
}

#[test]
fn a_second_control_mode_is_detected_after_exit() {
    let mut parser = TmuxControlParser::new(false);
    parser.set_control_mode(true);
    let (output, kinds) = exit_run(
        &mut parser,
        &[b"%exit\n\x1b\\$ tmux -CC\n\x1bP1000p%begin 2 7 0\n"],
    );
    assert_eq!(output, b"\x1b\\$ tmux -CC\n");
    assert_eq!(kinds, ["exit", "begin"]);
    assert!(parser.is_control_mode());
}

#[test]
fn exit_inside_a_reply_block_is_output_of_the_command() {
    let mut parser = TmuxControlParser::new(false);
    parser.set_auto_detect(true);
    let (output, kinds) = exit_run(&mut parser, &[b"%begin 1 3 0\n%exit\n%end 1 3 0\n"]);
    assert!(output.is_empty());
    assert_eq!(kinds, ["begin", "reply-body", "end"]);
    assert!(parser.is_control_mode());
}

#[test]
fn many_control_sessions_in_one_read() {
    const PAIRS: usize = 20_000;
    let stream = b"\x1bP1000p%begin 1 1 0\n%end 1 1 0\n%exit\n\x1b\\".repeat(PAIRS);
    let mut parser = TmuxControlParser::new(false);
    parser.set_auto_detect(true);
    let (output, kinds) = exit_run(&mut parser, &[&stream]);
    assert_eq!(output, b"\x1b\\".repeat(PAIRS));
    assert_eq!(kinds.len(), 3 * PAIRS);
    assert!(!parser.is_control_mode());
}

#[test]
fn a_parser_without_auto_detect_stays_in_control_mode_after_exit() {
    let mut parser = TmuxControlParser::new(true);
    let (output, kinds) = exit_run(&mut parser, &[b"%exit\n%sessions-changed\n"]);
    assert!(output.is_empty());
    assert_eq!(kinds, ["exit", "sessions-changed"]);
    assert!(parser.is_control_mode());
}
