use crate::shell_integration::ShellIntegrationMarker;
use crate::terminal::Terminal;
use base64::Engine;

#[test]
fn test_parse_color_spec_rgb_format() {
    // Valid rgb: format
    assert_eq!(
        Terminal::parse_color_spec("rgb:FF/00/AA"),
        Some((255, 0, 170))
    );
    assert_eq!(
        Terminal::parse_color_spec("rgb:ff/00/aa"),
        Some((255, 0, 170))
    );
    assert_eq!(
        Terminal::parse_color_spec("rgb:12/34/56"),
        Some((18, 52, 86))
    );

    // One digit is scaled, as in X11: f is full intensity.
    assert_eq!(Terminal::parse_color_spec("rgb:F/0/A"), Some((255, 0, 170)));
    // Two to four digits give their first two.
    assert_eq!(
        Terminal::parse_color_spec("rgb:12f/1200/abcd"),
        Some((18, 18, 171))
    );
    for bad in [
        "rgb:12345/00/00",
        "rgb://00",
        "rgb:00//00",
        "rgb:00/00/",
        "rgb:+f/00/00",
        "rgb:-0/00/00",
        "rgb:00/+1/00",
        "rgb:1g/00/00",
        "#+f0000",
        "#00+f00",
        "#0000-0",
    ] {
        assert_eq!(Terminal::parse_color_spec(bad), None, "{bad}");
    }
}

#[test]
fn test_parse_color_spec_hex_format() {
    // Valid #RRGGBB format
    assert_eq!(Terminal::parse_color_spec("#FF00AA"), Some((255, 0, 170)));
    assert_eq!(Terminal::parse_color_spec("#ff00aa"), Some((255, 0, 170)));
    assert_eq!(Terminal::parse_color_spec("#123456"), Some((18, 52, 86)));
}

#[test]
fn test_parse_color_spec_invalid() {
    // Invalid formats
    assert_eq!(Terminal::parse_color_spec(""), None);
    assert_eq!(Terminal::parse_color_spec("  "), None);
    assert_eq!(Terminal::parse_color_spec("rgb:FF/00"), None); // Missing component
    assert_eq!(Terminal::parse_color_spec("rgb:GG/00/00"), None); // Invalid hex
    assert_eq!(Terminal::parse_color_spec("#FFF"), None); // Too short
    assert_eq!(Terminal::parse_color_spec("#FF00AA00"), None); // Too long
    assert_eq!(Terminal::parse_color_spec("invalid"), None);
    // Seven bytes, but byte 3 is inside the joiner (fuzz crash-0c4f7b26).
    assert_eq!(Terminal::parse_color_spec("#\u{200d}]10"), None);
    assert_eq!(Terminal::parse_color_spec("rgb:\u{200d}/00/00"), None);
}

#[test]
fn test_set_window_title() {
    let mut term = Terminal::new(80, 24);

    // OSC 0 - Set icon name and window title
    term.process(b"\x1b]0;Test Title\x1b\\");
    assert_eq!(term.title(), "Test Title");

    // OSC 2 - Set window title
    term.process(b"\x1b]2;Another Title\x1b\\");
    assert_eq!(term.title(), "Another Title");
}

#[test]
fn test_title_stack() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]0;Original Title\x1b\\");

    // OSC 21 - Push title (no parameter pushes current title)
    term.process(b"\x1b]21\x1b\\");

    // Change title
    term.process(b"\x1b]0;New Title\x1b\\");
    assert_eq!(term.title(), "New Title");

    // OSC 23 - Pop title. OSC 22 moved to the pointer shape
    // (kitty/ghostty/iTerm2 meaning); the pop stays on 23 only.
    term.process(b"\x1b]23\x1b\\");
    assert_eq!(term.title(), "Original Title");
}

#[test]
fn test_osc22_pointer_shape() {
    let mut term = Terminal::new(80, 24);

    // OSC 22 ; shape - adopt the named pointer shape.
    term.process(b"\x1b]22;ew-resize\x1b\\");
    assert_eq!(term.pointer_shape(), Some("ew-resize"));

    // Re-setting the same shape is idempotent state-wise.
    term.process(b"\x1b]22;ew-resize\x1b\\");
    assert_eq!(term.pointer_shape(), Some("ew-resize"));

    // The empty shape resets to the terminal's own pointer.
    term.process(b"\x1b]22;\x1b\\");
    assert_eq!(term.pointer_shape(), None);
}

#[test]
fn test_shell_integration_markers() {
    let mut term = Terminal::new(80, 24);

    // OSC 133 A - Prompt start
    term.process(b"\x1b]133;A\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.marker(),
        Some(ShellIntegrationMarker::PromptStart)
    );

    // OSC 133 B - Command start
    term.process(b"\x1b]133;B\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.marker(),
        Some(ShellIntegrationMarker::CommandStart)
    );

    // OSC 133 C - Command executed
    term.process(b"\x1b]133;C\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.marker(),
        Some(ShellIntegrationMarker::CommandExecuted)
    );

    // OSC 133 D - Command finished
    term.process(b"\x1b]133;D\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.marker(),
        Some(ShellIntegrationMarker::CommandFinished)
    );
}

// Note: Exit code parsing in OSC 133 appears to expect a different format
// than standard OSC parameter separation allows. Skipping this test for now.
// The shell integration marker tests cover the main functionality.

#[test]
fn test_hyperlinks() {
    let mut term = Terminal::new(80, 24);

    // Start hyperlink
    term.process(b"\x1b]8;;https://example.com\x1b\\");
    assert!(term.hyperlink_state.current_hyperlink_id.is_some());
    let id1 = term.hyperlink_state.current_hyperlink_id.unwrap();

    // End hyperlink (empty URL)
    term.process(b"\x1b]8;;\x1b\\");
    assert!(term.hyperlink_state.current_hyperlink_id.is_none());

    // Start another hyperlink
    term.process(b"\x1b]8;;https://example.org\x1b\\");
    assert!(term.hyperlink_state.current_hyperlink_id.is_some());
    let id2 = term.hyperlink_state.current_hyperlink_id.unwrap();

    // IDs should be different
    assert_ne!(id1, id2);

    // Reuse existing URL (deduplication)
    term.process(b"\x1b]8;;https://example.com\x1b\\");
    assert_eq!(term.hyperlink_state.current_hyperlink_id, Some(id1));
}

#[test]
fn test_hyperlink_uri_keeps_its_semicolons() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]8;id=x;https://h/p;a=1;b=2\x1b\\link\x1b]8;;\x1b\\");
    let id = term
        .active_grid()
        .get(0, 0)
        .unwrap()
        .flags
        .hyperlink_id
        .expect("the text is a hyperlink");
    assert_eq!(
        term.get_hyperlink_url(id.get()).as_deref(),
        Some("https://h/p;a=1;b=2")
    );
    assert!(term.hyperlink_state.current_hyperlink_id.is_none());
}

#[test]
fn test_osc7_ignored_by_default() {
    // audit SEC-005: directory tracking is opt-in. A fresh terminal must
    // ignore OSC 7 entirely until set_accept_osc7(true) opts in.
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    assert!(!term.accept_osc7());
    assert_eq!(term.shell_state.shell_integration.cwd(), None);
    assert!(term.get_cwd_changes().is_empty());

    term.set_accept_osc7(true);
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/project")
    );
}

#[test]
fn test_osc7_set_directory() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // OSC 7 with file:// URL (localhost)
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/project")
    );
    assert_eq!(
        term.session_variables().path,
        Some("/home/user/project".to_string())
    );

    // OSC 7 with hostname
    term.process(b"\x1b]7;file://hostname/home/user/test\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/test")
    );
    assert_eq!(
        term.session_variables().hostname,
        Some("hostname".to_string())
    );
}

#[test]
fn test_osc7_hostname_extraction() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // file:///path - localhost implicit, hostname should be None
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/project")
    );
    assert!(term.shell_state.shell_integration.hostname().is_none());

    // file://hostname/path - hostname should be extracted
    term.process(b"\x1b]7;file://myserver/home/user/test\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/test")
    );
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("myserver")
    );

    // file://localhost/path - localhost should be treated as None
    term.process(b"\x1b]7;file://localhost/var/log\x1b\\");
    assert_eq!(term.shell_state.shell_integration.cwd(), Some("/var/log"));
    assert!(term.shell_state.shell_integration.hostname().is_none());

    // file://LOCALHOST/path - case insensitive localhost check
    term.process(b"\x1b]7;file://LOCALHOST/tmp\x1b\\");
    assert_eq!(term.shell_state.shell_integration.cwd(), Some("/tmp"));
    assert!(term.shell_state.shell_integration.hostname().is_none());

    // Remote host with full path
    term.process(b"\x1b]7;file://remote.server.com/home/alice/work\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/alice/work")
    );
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("remote.server.com")
    );
}

#[test]
fn test_osc7_username_and_port_and_decoding() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Username and port should be parsed, port stripped from hostname
    term.process(b"\x1b]7;file://alice@example.com:2222/home/alice/Work%20Dir\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/alice/Work Dir")
    );
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("example.com")
    );
    assert_eq!(term.shell_state.shell_integration.username(), Some("alice"));
    assert_eq!(
        term.session_variables().path,
        Some("/home/alice/Work Dir".to_string())
    );
    assert_eq!(
        term.session_variables().hostname,
        Some("example.com".to_string())
    );
    assert_eq!(term.session_variables().username, Some("alice".to_string()));

    // Query/fragment stripped and percent-decoded unicode
    term.process(b"\x1b]7;file://remote.host/home/alice/caf%C3%A9?foo=bar#frag\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/alice/café")
    );
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("remote.host")
    );

    // Non-file scheme should be ignored (no change)
    term.process(b"\x1b]7;http://example.com/should_not_set\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/alice/café")
    );
}

#[test]
fn test_osc7_hostname_updates() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Start with remote host
    term.process(b"\x1b]7;file://server1/home/user\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server1")
    );

    // Switch to localhost
    term.process(b"\x1b]7;file:///home/user\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());

    // Switch to different remote host
    term.process(b"\x1b]7;file://server2/home/user\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server2")
    );
}

#[test]
fn test_osc7_cwd_history_records_hostname() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    term.process(b"\x1b]7;file://server1/home/user\x1b\\");
    term.process(b"\x1b]7;file:///home/local\x1b\\");

    let history = term.get_cwd_changes();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].new_cwd, "/home/user");
    assert_eq!(history[0].hostname.as_deref(), Some("server1"));
    assert_eq!(history[1].hostname, None);
}

#[test]
fn test_osc7_emits_cwd_changed_event() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    term.process(b"\x1b]7;file://server1/home/user\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::CwdChanged(change)
            if change.new_cwd == "/home/user"
                && change.hostname.as_deref() == Some("server1")
        )),
        "CwdChanged event with hostname should be emitted",
    );

    // With subscription filter should still receive
    let mut filter = std::collections::HashSet::new();
    filter.insert(crate::terminal::TerminalEventKind::CwdChanged);
    term.set_event_subscription(filter);

    term.process(b"\x1b]7;file:///home/local\x1b\\");
    let subscribed = term.poll_subscribed_events();
    assert!(
        subscribed.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::CwdChanged(change)
            if change.new_cwd == "/home/local" && change.hostname.is_none()
        )),
        "Subscribed poll should return CwdChanged event"
    );
}

#[test]
fn test_osc1337_current_dir() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    term.process(b"\x1b]1337;CurrentDir=/tmp/somewhere\x07");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/tmp/somewhere")
    );
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::CwdChanged(change)
                if change.new_cwd == "/tmp/somewhere"
        )),
        "CurrentDir should emit CwdChanged like OSC 7"
    );

    // Empty path is ignored (no state change, no event)
    term.process(b"\x1b]1337;CurrentDir=\x07");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/tmp/somewhere")
    );
    assert!(term.poll_events().is_empty());
}

#[test]
fn test_osc1337_current_dir_preserves_host_state() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Establish host identity via OSC 7, then change directory via 1337
    term.process(b"\x1b]7;file://server1/home/user\x1b\\");
    term.process(b"\x1b]1337;CurrentDir=/var/log\x07");
    assert_eq!(term.shell_state.shell_integration.cwd(), Some("/var/log"));
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server1")
    );
    assert_eq!(
        term.session_variables().hostname,
        Some("server1".to_string())
    );
}

#[test]
fn test_notifications_osc9() {
    let mut term = Terminal::new(80, 24);

    // OSC 9 notification
    term.process(b"\x1b]9;Test notification\x1b\\");
    let notifications = term.notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].title, "");
    assert_eq!(notifications[0].message, "Test notification");
}

#[test]
fn test_notifications_security() {
    let mut term = Terminal::new(80, 24);

    // Enable security
    term.process(b"\x1b[?1002h"); // Just to ensure terminal processes sequences

    // Create a terminal with insecure sequences disabled
    let mut secure_term = Terminal::new(80, 24);
    secure_term.security_state.disable_insecure_sequences = true;

    // OSC 9 should be blocked
    secure_term.process(b"\x1b]9;Should be blocked\x1b\\");
    assert_eq!(secure_term.notifications().len(), 0);

    // OSC 8 (hyperlinks) should be blocked
    secure_term.process(b"\x1b]8;;https://evil.com\x1b\\");
    assert!(secure_term.hyperlink_state.current_hyperlink_id.is_none());
}

#[test]
fn test_ansi_palette_reset() {
    let mut term = Terminal::new(80, 24);

    // Modify a color (we can't easily test this without accessing private fields,
    // so we'll just ensure the sequence doesn't crash)
    term.process(b"\x1b]104;3\x1b\\"); // Reset color 3

    // Reset all colors
    term.process(b"\x1b]104\x1b\\");
}

#[test]
fn test_default_color_reset() {
    let mut term = Terminal::new(80, 24);

    // OSC 110 - Reset foreground
    term.process(b"\x1b]110\x1b\\");

    // OSC 111 - Reset background
    term.process(b"\x1b]111\x1b\\");

    // OSC 112 - Reset cursor color
    term.process(b"\x1b]112\x1b\\");
}

#[test]
fn test_query_default_colors() {
    let mut term = Terminal::new(80, 24);

    // OSC 10 - Query foreground
    term.process(b"\x1b]10;?\x1b\\");
    let response = term.drain_responses();
    assert!(response.starts_with(b"\x1b]10;rgb:"));

    // OSC 11 - Query background
    term.process(b"\x1b]11;?\x1b\\");
    let response = term.drain_responses();
    assert!(response.starts_with(b"\x1b]11;rgb:"));

    // OSC 12 - Query cursor color
    term.process(b"\x1b]12;?\x1b\\");
    let response = term.drain_responses();
    assert!(response.starts_with(b"\x1b]12;rgb:"));
}

#[test]
fn test_is_insecure_osc() {
    let term = Terminal::new(80, 24);

    // Without security enabled
    assert!(!super::is_insecure_osc(&term.security_state, "0"));
    assert!(!super::is_insecure_osc(&term.security_state, "8"));
    assert!(!super::is_insecure_osc(&term.security_state, "52"));

    // With security enabled
    let mut secure_term = Terminal::new(80, 24);
    secure_term.security_state.disable_insecure_sequences = true;

    assert!(!super::is_insecure_osc(&secure_term.security_state, "0")); // Title is safe
    assert!(super::is_insecure_osc(&secure_term.security_state, "8")); // Hyperlinks
    assert!(super::is_insecure_osc(&secure_term.security_state, "52")); // Clipboard
    assert!(super::is_insecure_osc(&secure_term.security_state, "9")); // Notifications
    assert!(super::is_insecure_osc(&secure_term.security_state, "777")); // Notifications
}

#[test]
fn test_clipboard_operations() {
    let mut term = Terminal::new(80, 24);

    // Set clipboard (base64 encoded "Hello")
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"Hello");
    let sequence = format!("\x1b]52;c;{}\x1b\\", encoded);
    term.process(sequence.as_bytes());
    assert_eq!(
        term.clipboard_state.clipboard_content,
        Some("Hello".to_string())
    );

    // Empty payload is treated as a no-op (preserve existing clipboard content)
    term.process(b"\x1b]52;c;\x1b\\");
    assert_eq!(
        term.clipboard_state.clipboard_content,
        Some("Hello".to_string())
    );
}

#[test]
fn test_clipboard_query_security() {
    let mut term = Terminal::new(80, 24);
    term.clipboard_state.allow_clipboard_read = false;

    // Set clipboard
    let encoded = base64::engine::general_purpose::STANDARD.encode(b"Secret");
    let sequence = format!("\x1b]52;c;{}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Query should be blocked
    term.process(b"\x1b]52;c;?\x1b\\");
    let response = term.drain_responses();
    assert_eq!(response, b""); // No response when clipboard read is disabled
}

#[test]
fn test_title_with_special_chars() {
    let mut term = Terminal::new(80, 24);

    // Title with Unicode
    term.process("\x1b]0;测试标题\x1b\\".as_bytes());
    assert_eq!(term.title(), "测试标题");

    // Title with spaces and punctuation
    term.process(b"\x1b]0;Test: A Title! (v1.0)\x1b\\");
    assert_eq!(term.title(), "Test: A Title! (v1.0)");
}

// === OSC 9;4 Progress Bar Tests ===

#[test]
fn test_progress_bar_normal() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4;1;50 - Set normal progress to 50%
    term.process(b"\x1b]9;4;1;50\x1b\\");

    assert!(term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Normal
    );
    assert_eq!(term.progress_value(), 50);
}

#[test]
fn test_progress_bar_hidden() {
    let mut term = Terminal::new(80, 24);

    // First set a progress
    term.process(b"\x1b]9;4;1;75\x1b\\");
    assert!(term.has_progress());

    // Then hide it with OSC 9;4;0
    term.process(b"\x1b]9;4;0\x1b\\");

    assert!(!term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Hidden
    );
}

#[test]
fn test_progress_bar_error() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4;2;100 - Error progress at 100%
    term.process(b"\x1b]9;4;2;100\x1b\\");

    assert!(term.has_progress());
    assert_eq!(term.progress_state(), crate::terminal::ProgressState::Error);
    assert_eq!(term.progress_value(), 100);
}

#[test]
fn test_progress_bar_indeterminate() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4;3 - Indeterminate progress
    term.process(b"\x1b]9;4;3\x1b\\");

    assert!(term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Indeterminate
    );
    // Progress value is not meaningful for indeterminate
}

#[test]
fn test_progress_bar_warning() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4;4;80 - Warning/paused progress at 80%
    term.process(b"\x1b]9;4;4;80\x1b\\");

    assert!(term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Warning
    );
    assert_eq!(term.progress_value(), 80);
}

#[test]
fn test_progress_bar_clamps_to_100() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4;1;150 - Progress value above 100 should clamp
    term.process(b"\x1b]9;4;1;150\x1b\\");

    assert_eq!(term.progress_value(), 100);
}

#[test]
fn test_progress_bar_manual_set() {
    let mut term = Terminal::new(80, 24);

    // Use the programmatic API
    term.set_progress(crate::terminal::ProgressState::Warning, 65);

    assert!(term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Warning
    );
    assert_eq!(term.progress_value(), 65);

    // Clear it
    term.clear_progress();

    assert!(!term.has_progress());
    assert_eq!(
        term.progress_state(),
        crate::terminal::ProgressState::Hidden
    );
}

#[test]
fn test_progress_bar_does_not_affect_notifications() {
    let mut term = Terminal::new(80, 24);

    // OSC 9 with message (notification)
    term.process(b"\x1b]9;Test notification\x1b\\");
    assert_eq!(term.notifications().len(), 1);
    assert_eq!(term.notifications()[0].message, "Test notification");

    // Progress bar should still be hidden
    assert!(!term.has_progress());

    // Progress bar sequence
    term.process(b"\x1b]9;4;1;50\x1b\\");

    // Should have progress now
    assert!(term.has_progress());
    // Notification count should not increase
    assert_eq!(term.notifications().len(), 1);
}

#[test]
fn test_progress_bar_sequence_format() {
    use crate::terminal::ProgressBar;

    // Test escape sequence generation
    assert_eq!(
        ProgressBar::hidden().to_escape_sequence(),
        "\x1b]9;4;0\x1b\\"
    );
    assert_eq!(
        ProgressBar::normal(50).to_escape_sequence(),
        "\x1b]9;4;1;50\x1b\\"
    );
    assert_eq!(
        ProgressBar::error(100).to_escape_sequence(),
        "\x1b]9;4;2;100\x1b\\"
    );
    assert_eq!(
        ProgressBar::indeterminate().to_escape_sequence(),
        "\x1b]9;4;3\x1b\\"
    );
    assert_eq!(
        ProgressBar::warning(75).to_escape_sequence(),
        "\x1b]9;4;4;75\x1b\\"
    );
}

// === OSC 1337 SetBadgeFormat Tests ===

#[test]
fn test_set_badge_format_simple() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Simple text badge
    let encoded = STANDARD.encode("Production");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    assert_eq!(term.badge_format(), Some("Production"));
}

#[test]
fn test_set_badge_format_with_variables() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Badge with variable interpolation
    let encoded = STANDARD.encode(r"\(username)@\(hostname)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    assert_eq!(term.badge_format(), Some(r"\(username)@\(hostname)"));
}

#[test]
fn test_set_badge_format_with_session_prefix() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Badge with session.variable syntax
    let encoded = STANDARD.encode(r"\(session.path)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    assert_eq!(term.badge_format(), Some(r"\(session.path)"));
}

#[test]
fn test_clear_badge_format() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Set a badge
    let encoded = STANDARD.encode("Test Badge");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());
    assert!(term.badge_format().is_some());

    // Clear badge with empty value
    term.process(b"\x1b]1337;SetBadgeFormat=\x1b\\");
    assert!(term.badge_format().is_none());
}

#[test]
fn test_set_badge_format_rejects_unsafe() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Try to set a badge with shell command injection
    let encoded = STANDARD.encode("$(whoami)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Should be rejected (badge should remain None)
    assert!(term.badge_format().is_none());
}

#[test]
fn test_set_badge_format_rejects_escape_sequences() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Try to set a badge with escape sequences
    let encoded = STANDARD.encode("\x1b[31mred\x1b[0m");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Should be rejected
    assert!(term.badge_format().is_none());
}

#[test]
fn test_evaluate_badge() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Set badge format
    let encoded = STANDARD.encode(r"\(username)@\(hostname)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Set session variables
    term.session_variables_mut().set_username("alice");
    term.session_variables_mut().set_hostname("server1");

    // Evaluate badge
    let result = term.evaluate_badge();
    assert_eq!(result, Some("alice@server1".to_string()));
}

#[test]
fn test_evaluate_badge_with_dimensions() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(120, 40);

    // Set badge format with dimensions
    let encoded = STANDARD.encode(r"\(columns)x\(rows)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Dimensions should be available from session variables
    let result = term.evaluate_badge();
    assert_eq!(result, Some("120x40".to_string()));
}

#[test]
fn test_badge_dimensions_update_on_resize() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Set badge format with dimensions
    let encoded = STANDARD.encode(r"\(columns)x\(rows)");
    let sequence = format!("\x1b]1337;SetBadgeFormat={}\x1b\\", encoded);
    term.process(sequence.as_bytes());

    // Initial evaluation
    assert_eq!(term.evaluate_badge(), Some("80x24".to_string()));

    // Resize terminal
    term.resize(120, 40);

    // Dimensions should update
    assert_eq!(term.evaluate_badge(), Some("120x40".to_string()));
}

#[test]
fn test_evaluate_badge_none() {
    let term = Terminal::new(80, 24);

    // No badge format set
    assert!(term.evaluate_badge().is_none());
}

#[test]
fn test_session_variables_sync_with_title() {
    let mut term = Terminal::new(80, 24);

    // Set title
    term.set_title("My Terminal".to_string());

    // Session variables should have the title
    assert_eq!(
        term.session_variables().get("title"),
        Some("My Terminal".to_string())
    );
}

#[test]
fn test_session_variables_bell_count() {
    let mut term = Terminal::new(80, 24);

    // Send some bells
    term.process(b"\x07\x07\x07");

    // Bell count should be tracked in session variables
    assert_eq!(
        term.session_variables().get("bell_count"),
        Some("3".to_string())
    );
}

#[test]
fn test_set_user_var_basic() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Encode "myhost.example.com" as base64
    let value = STANDARD.encode("myhost.example.com");
    let seq = format!("\x1b]1337;SetUserVar=hostname={}\x07", value);
    term.process(seq.as_bytes());

    // Verify the variable was stored
    assert_eq!(term.get_user_var("hostname"), Some("myhost.example.com"));
}

#[test]
fn test_set_user_var_event_emitted() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    let value = STANDARD.encode("alice");
    let seq = format!("\x1b]1337;SetUserVar=username={}\x07", value);
    term.process(seq.as_bytes());

    let events = term.poll_events();
    let user_var_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::UserVarChanged { .. }))
        .collect();
    assert_eq!(user_var_events.len(), 1);

    if let crate::terminal::TerminalEvent::UserVarChanged {
        name,
        value,
        old_value,
    } = &user_var_events[0]
    {
        assert_eq!(name, "username");
        assert_eq!(value, "alice");
        assert!(old_value.is_none());
    } else {
        panic!("Expected UserVarChanged event");
    }
}

#[test]
fn test_set_user_var_update_with_old_value() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Set initial value
    let value1 = STANDARD.encode("server1");
    let seq1 = format!("\x1b]1337;SetUserVar=host={}\x07", value1);
    term.process(seq1.as_bytes());
    term.poll_events(); // drain

    // Update value
    let value2 = STANDARD.encode("server2");
    let seq2 = format!("\x1b]1337;SetUserVar=host={}\x07", value2);
    term.process(seq2.as_bytes());

    let events = term.poll_events();
    let user_var_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::UserVarChanged { .. }))
        .collect();
    assert_eq!(user_var_events.len(), 1);

    if let crate::terminal::TerminalEvent::UserVarChanged {
        name,
        value,
        old_value,
    } = &user_var_events[0]
    {
        assert_eq!(name, "host");
        assert_eq!(value, "server2");
        assert_eq!(old_value.as_deref(), Some("server1"));
    }
}

#[test]
fn test_set_user_var_no_event_when_same_value() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    // Set value
    let value = STANDARD.encode("same");
    let seq = format!("\x1b]1337;SetUserVar=key={}\x07", value);
    term.process(seq.as_bytes());
    term.poll_events(); // drain

    // Set the same value again
    term.process(seq.as_bytes());

    let events = term.poll_events();
    let user_var_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::UserVarChanged { .. }))
        .collect();
    assert_eq!(user_var_events.len(), 0, "No event when value unchanged");
}

#[test]
fn test_set_user_var_multiple_variables() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    let host = STANDARD.encode("myhost");
    let user = STANDARD.encode("myuser");
    let dir = STANDARD.encode("/home/myuser");

    let seq = format!(
            "\x1b]1337;SetUserVar=hostname={}\x07\x1b]1337;SetUserVar=username={}\x07\x1b]1337;SetUserVar=currentDir={}\x07",
            host, user, dir
        );
    term.process(seq.as_bytes());

    assert_eq!(term.get_user_var("hostname"), Some("myhost"));
    assert_eq!(term.get_user_var("username"), Some("myuser"));
    assert_eq!(term.get_user_var("currentDir"), Some("/home/myuser"));

    let vars = term.get_user_vars();
    assert_eq!(vars.len(), 3);
}

#[test]
fn test_set_user_var_invalid_base64() {
    let mut term = Terminal::new(80, 24);

    // Invalid base64
    let seq = b"\x1b]1337;SetUserVar=key=!!!invalid!!!\x07";
    term.process(seq);

    // Variable should not be set
    assert!(term.get_user_var("key").is_none());
}

#[test]
fn test_set_user_var_missing_separator() {
    let mut term = Terminal::new(80, 24);

    // Missing = between name and value
    let seq = b"\x1b]1337;SetUserVar=keyonly\x07";
    term.process(seq);

    // Nothing should be set
    assert!(term.get_user_var("keyonly").is_none());
}

#[test]
fn test_set_user_var_empty_name() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    let value = STANDARD.encode("test");
    let seq = format!("\x1b]1337;SetUserVar=={}\x07", value);
    term.process(seq.as_bytes());

    // Empty name should be rejected
    assert!(term.get_user_vars().is_empty());
}

#[test]
fn test_set_user_var_available_in_session_variables() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let mut term = Terminal::new(80, 24);

    let value = STANDARD.encode("testval");
    let seq = format!("\x1b]1337;SetUserVar=myvar={}\x07", value);
    term.process(seq.as_bytes());

    // Should be accessible via session_variables.get() for badge evaluation
    assert_eq!(
        term.session_variables().get("myvar"),
        Some("testval".to_string())
    );
}

// === OSC 934 Named Progress Bar Tests ===

#[test]
fn test_osc934_set_progress_bar() {
    let mut term = Terminal::new(80, 24);

    // OSC 934 ; set ; dl-1 ; percent=50 ; label=Downloading ST
    term.process(b"\x1b]934;set;dl-1;percent=50;label=Downloading\x1b\\");

    let bars = term.named_progress_bars();
    assert_eq!(bars.len(), 1);

    let bar = bars.get("dl-1").unwrap();
    assert_eq!(bar.id, "dl-1");
    assert_eq!(bar.state, crate::terminal::ProgressState::Normal);
    assert_eq!(bar.percent, 50);
    assert_eq!(bar.label, Some("Downloading".to_string()));
}

#[test]
fn test_osc934_set_with_state() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;build;state=indeterminate;label=Compiling\x1b\\");

    let bar = term.get_named_progress_bar("build").unwrap();
    assert_eq!(bar.state, crate::terminal::ProgressState::Indeterminate);
    assert_eq!(bar.label, Some("Compiling".to_string()));
}

#[test]
fn test_osc934_update_progress_bar() {
    let mut term = Terminal::new(80, 24);

    // Create
    term.process(b"\x1b]934;set;dl-1;percent=10;label=Starting\x1b\\");
    assert_eq!(term.get_named_progress_bar("dl-1").unwrap().percent, 10);

    // Update
    term.process(b"\x1b]934;set;dl-1;percent=75;label=Almost done\x1b\\");
    let bar = term.get_named_progress_bar("dl-1").unwrap();
    assert_eq!(bar.percent, 75);
    assert_eq!(bar.label, Some("Almost done".to_string()));

    // Still only one bar
    assert_eq!(term.named_progress_bars().len(), 1);
}

#[test]
fn test_osc934_multiple_bars() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;dl-1;percent=30;label=File 1\x1b\\");
    term.process(b"\x1b]934;set;dl-2;percent=60;label=File 2\x1b\\");
    term.process(b"\x1b]934;set;build;state=indeterminate\x1b\\");

    assert_eq!(term.named_progress_bars().len(), 3);
    assert_eq!(term.get_named_progress_bar("dl-1").unwrap().percent, 30);
    assert_eq!(term.get_named_progress_bar("dl-2").unwrap().percent, 60);
    assert_eq!(
        term.get_named_progress_bar("build").unwrap().state,
        crate::terminal::ProgressState::Indeterminate
    );
}

#[test]
fn test_osc934_remove_progress_bar() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;dl-1;percent=50\x1b\\");
    term.process(b"\x1b]934;set;dl-2;percent=70\x1b\\");
    assert_eq!(term.named_progress_bars().len(), 2);

    term.process(b"\x1b]934;remove;dl-1\x1b\\");
    assert_eq!(term.named_progress_bars().len(), 1);
    assert!(term.get_named_progress_bar("dl-1").is_none());
    assert!(term.get_named_progress_bar("dl-2").is_some());
}

#[test]
fn test_osc934_remove_all() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;a;percent=10\x1b\\");
    term.process(b"\x1b]934;set;b;percent=20\x1b\\");
    term.process(b"\x1b]934;set;c;percent=30\x1b\\");
    assert_eq!(term.named_progress_bars().len(), 3);

    term.process(b"\x1b]934;remove_all\x1b\\");
    assert!(term.named_progress_bars().is_empty());
}

#[test]
fn test_osc934_event_emitted_on_set() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;dl-1;percent=42;label=Test\x1b\\");

    let events = term.poll_events();
    let pb_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ProgressBarChanged { .. }))
        .collect();
    assert_eq!(pb_events.len(), 1);

    if let crate::terminal::TerminalEvent::ProgressBarChanged {
        action,
        id,
        state,
        percent,
        label,
    } = &pb_events[0]
    {
        assert_eq!(*action, crate::terminal::ProgressBarAction::Set);
        assert_eq!(id, "dl-1");
        assert_eq!(*state, Some(crate::terminal::ProgressState::Normal));
        assert_eq!(*percent, Some(42));
        assert_eq!(*label, Some("Test".to_string()));
    } else {
        panic!("Expected ProgressBarChanged event");
    }
}

#[test]
fn test_osc934_event_emitted_on_remove() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;dl-1;percent=42\x1b\\");
    term.poll_events(); // Clear set event

    term.process(b"\x1b]934;remove;dl-1\x1b\\");
    let events = term.poll_events();
    let pb_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ProgressBarChanged { .. }))
        .collect();
    assert_eq!(pb_events.len(), 1);

    if let crate::terminal::TerminalEvent::ProgressBarChanged { action, id, .. } = &pb_events[0] {
        assert_eq!(*action, crate::terminal::ProgressBarAction::Remove);
        assert_eq!(id, "dl-1");
    }
}

#[test]
fn test_osc934_event_emitted_on_remove_all() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;a;percent=10\x1b\\");
    term.process(b"\x1b]934;set;b;percent=20\x1b\\");
    term.poll_events(); // Clear set events

    term.process(b"\x1b]934;remove_all\x1b\\");
    let events = term.poll_events();
    let pb_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ProgressBarChanged { .. }))
        .collect();
    assert_eq!(pb_events.len(), 1);

    if let crate::terminal::TerminalEvent::ProgressBarChanged { action, .. } = &pb_events[0] {
        assert_eq!(*action, crate::terminal::ProgressBarAction::RemoveAll);
    }
}

#[test]
fn test_osc934_no_event_on_remove_nonexistent() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;remove;nonexistent\x1b\\");
    let events = term.poll_events();
    let pb_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ProgressBarChanged { .. }))
        .collect();
    assert_eq!(pb_events.len(), 0);
}

#[test]
fn test_osc934_no_event_on_remove_all_empty() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;remove_all\x1b\\");
    let events = term.poll_events();
    let pb_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ProgressBarChanged { .. }))
        .collect();
    assert_eq!(pb_events.len(), 0);
}

#[test]
fn test_osc934_invalid_sequence_ignored() {
    let mut term = Terminal::new(80, 24);

    // Invalid action
    term.process(b"\x1b]934;invalid\x1b\\");
    assert!(term.named_progress_bars().is_empty());

    // Missing ID for set
    term.process(b"\x1b]934;set\x1b\\");
    assert!(term.named_progress_bars().is_empty());

    // Missing ID for remove
    term.process(b"\x1b]934;remove\x1b\\");
    assert!(term.named_progress_bars().is_empty());
}

#[test]
fn test_osc934_bell_terminated() {
    let mut term = Terminal::new(80, 24);

    // BEL-terminated variant
    term.process(b"\x1b]934;set;dl-1;percent=99;label=Done\x07");

    let bar = term.get_named_progress_bar("dl-1").unwrap();
    assert_eq!(bar.percent, 99);
    assert_eq!(bar.label, Some("Done".to_string()));
}

#[test]
fn test_osc934_warning_state() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;job;state=warning;percent=80;label=Disk space low\x1b\\");

    let bar = term.get_named_progress_bar("job").unwrap();
    assert_eq!(bar.state, crate::terminal::ProgressState::Warning);
    assert_eq!(bar.percent, 80);
    assert_eq!(bar.label, Some("Disk space low".to_string()));
}

#[test]
fn test_osc934_error_state() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]934;set;build;state=error;label=Build failed\x1b\\");

    let bar = term.get_named_progress_bar("build").unwrap();
    assert_eq!(bar.state, crate::terminal::ProgressState::Error);
    assert_eq!(bar.label, Some("Build failed".to_string()));
}

#[test]
fn test_osc934_does_not_affect_osc94() {
    let mut term = Terminal::new(80, 24);

    // OSC 9;4 and OSC 934 are independent
    term.process(b"\x1b]9;4;1;50\x1b\\");
    term.process(b"\x1b]934;set;dl-1;percent=75\x1b\\");

    // OSC 9;4 state should be unchanged
    assert!(term.has_progress());
    assert_eq!(term.progress_value(), 50);

    // OSC 934 state should be independent
    assert_eq!(term.named_progress_bars().len(), 1);
    assert_eq!(term.get_named_progress_bar("dl-1").unwrap().percent, 75);
}

// === OSC 1337 RemoteHost Tests ===

#[test]
fn test_remote_host_user_and_hostname() {
    let mut term = Terminal::new(80, 24);

    // OSC 1337 ; RemoteHost=alice@server1.example.com ST
    term.process(b"\x1b]1337;RemoteHost=alice@server1.example.com\x1b\\");

    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server1.example.com")
    );
    assert_eq!(term.shell_state.shell_integration.username(), Some("alice"));
}

#[test]
fn test_remote_host_hostname_only() {
    let mut term = Terminal::new(80, 24);

    // No username, just hostname
    term.process(b"\x1b]1337;RemoteHost=myserver\x1b\\");

    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("myserver")
    );
    assert!(term.shell_state.shell_integration.username().is_none());
}

#[test]
fn test_remote_host_empty_user_at_hostname() {
    let mut term = Terminal::new(80, 24);

    // Empty username with @ prefix
    term.process(b"\x1b]1337;RemoteHost=@myserver\x1b\\");

    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("myserver")
    );
    assert!(term.shell_state.shell_integration.username().is_none());
}

#[test]
fn test_remote_host_localhost_clears_hostname() {
    let mut term = Terminal::new(80, 24);

    // First set a remote host
    term.process(b"\x1b]1337;RemoteHost=alice@remote\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("remote")
    );

    // Then switch back to localhost
    term.process(b"\x1b]1337;RemoteHost=alice@localhost\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());
    assert_eq!(term.shell_state.shell_integration.username(), Some("alice"));
}

#[test]
fn test_remote_host_localhost_case_insensitive() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]1337;RemoteHost=user@LOCALHOST\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());

    term.process(b"\x1b]1337;RemoteHost=user@Localhost\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());
}

#[test]
fn test_remote_host_without_a_directory_publishes_no_cwd() {
    use crate::terminal::TerminalEvent as E;
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]1337;RemoteHost=alice@remote-server\x1b\\");

    assert_eq!(term.shell_state.shell_integration.cwd(), None);
    assert!(term.get_cwd_history().is_empty());
    let events = term.poll_events();
    assert!(!events.iter().any(|e| matches!(e, E::CwdChanged(_))
        || matches!(e, E::EnvironmentChanged { key, .. } if key == "cwd")));
    assert!(events.iter().any(|e| matches!(
        e,
        E::RemoteHostTransition { hostname, username, .. }
        if hostname == "remote-server" && username.as_deref() == Some("alice")
    )));

    // A user change alone is still observable.
    term.process(b"\x1b]1337;RemoteHost=bob@remote-server\x1b\\");
    assert!(term.poll_events().iter().any(|e| matches!(
        e,
        E::RemoteHostTransition { username, old_username, .. }
        if username.as_deref() == Some("bob") && old_username.as_deref() == Some("alice")
    )));
}

#[test]
fn test_remote_host_emits_cwd_changed_event() {
    let mut term = Terminal::new(80, 24);

    term.set_accept_osc7(true);
    term.process(b"\x1b]1337;CurrentDir=/srv\x1b\\");
    term.poll_events();
    term.process(b"\x1b]1337;RemoteHost=alice@remote-server\x1b\\");

    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::CwdChanged(change)
            if change.hostname.as_deref() == Some("remote-server")
                && change.username.as_deref() == Some("alice")
                && change.new_cwd == "/srv"
        )),
        "CwdChanged event with hostname and username should be emitted",
    );
}

#[test]
fn test_remote_host_bell_terminated() {
    let mut term = Terminal::new(80, 24);

    // BEL-terminated variant
    term.process(b"\x1b]1337;RemoteHost=bob@host2\x07");

    assert_eq!(term.shell_state.shell_integration.hostname(), Some("host2"));
    assert_eq!(term.shell_state.shell_integration.username(), Some("bob"));
}

#[test]
fn test_remote_host_session_variables_updated() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]1337;RemoteHost=alice@server1\x1b\\");

    let vars = term.session_variables();
    assert_eq!(vars.hostname, Some("server1".to_string()));
    assert_eq!(vars.username, Some("alice".to_string()));
}

#[test]
fn test_remote_host_empty_payload_ignored() {
    let mut term = Terminal::new(80, 24);

    // Empty payload should be ignored
    term.process(b"\x1b]1337;RemoteHost=\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());
    assert!(term.shell_state.shell_integration.username().is_none());
}

#[test]
fn test_remote_host_empty_hostname_ignored() {
    let mut term = Terminal::new(80, 24);

    // user@ with no hostname
    term.process(b"\x1b]1337;RemoteHost=alice@\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());
    assert!(term.shell_state.shell_integration.username().is_none());
}

#[test]
fn test_remote_host_overrides_osc7_hostname() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Set hostname via OSC 7
    term.process(b"\x1b]7;file://server1/home/user\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server1")
    );

    // Override via RemoteHost
    term.process(b"\x1b]1337;RemoteHost=bob@server2\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("server2")
    );
    assert_eq!(term.shell_state.shell_integration.username(), Some("bob"));
}

#[test]
fn test_remote_host_updates_sequence() {
    let mut term = Terminal::new(80, 24);

    // First remote host
    term.process(b"\x1b]1337;RemoteHost=alice@host1\x1b\\");
    assert_eq!(term.shell_state.shell_integration.hostname(), Some("host1"));
    assert_eq!(term.shell_state.shell_integration.username(), Some("alice"));

    // Second remote host
    term.process(b"\x1b]1337;RemoteHost=bob@host2\x1b\\");
    assert_eq!(term.shell_state.shell_integration.hostname(), Some("host2"));
    assert_eq!(term.shell_state.shell_integration.username(), Some("bob"));
}

#[test]
fn test_remote_host_loopback_addresses() {
    let mut term = Terminal::new(80, 24);

    // IPv4 loopback
    term.process(b"\x1b]1337;RemoteHost=user@127.0.0.1\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());

    // IPv6 loopback
    term.process(b"\x1b]1337;RemoteHost=user@::1\x1b\\");
    assert!(term.shell_state.shell_integration.hostname().is_none());
}

#[test]
fn test_remote_host_preserves_existing_cwd() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // Set cwd via OSC 7
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/project")
    );

    // Set remote host - should not clear cwd
    term.process(b"\x1b]1337;RemoteHost=alice@remote\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        Some("/home/user/project")
    );
    assert_eq!(
        term.shell_state.shell_integration.hostname(),
        Some("remote")
    );
}

// ========== Semantic Zone Tests ==========

#[test]
fn test_zones_created_by_osc_133() {
    let mut term = Terminal::new(80, 24);

    // Prompt start
    term.process(b"\x1b]133;A\x07");
    assert_eq!(term.get_zones().len(), 1);
    assert_eq!(term.get_zones()[0].zone_type, crate::zone::ZoneType::Prompt);

    // Type a command - first set it via shell integration
    term.process(b"ls -la");

    // Command start
    term.shell_integration_mut()
        .set_command("ls -la".to_string());
    term.process(b"\x1b]133;B\x07");
    assert_eq!(term.get_zones().len(), 2);
    assert_eq!(
        term.get_zones()[1].zone_type,
        crate::zone::ZoneType::Command
    );
    assert_eq!(term.get_zones()[1].command.as_deref(), Some("ls -la"));

    // Command executed (output begins)
    term.process(b"\x1b]133;C\x07");
    assert_eq!(term.get_zones().len(), 3);
    assert_eq!(term.get_zones()[2].zone_type, crate::zone::ZoneType::Output);
    assert_eq!(term.get_zones()[2].command.as_deref(), Some("ls -la"));

    // Some output
    term.process(b"file1.txt\r\nfile2.txt\r\n");

    // Command finished with exit code 0
    term.process(b"\x1b]133;D;0\x07");
    // Output zone should be closed with exit code
    assert_eq!(term.get_zones()[2].exit_code, Some(0));
}

#[test]
fn test_zones_multiple_commands() {
    let mut term = Terminal::new(80, 24);

    // First command cycle: A -> B -> C -> D
    term.process(b"\x1b]133;A\x07$ ");
    term.process(b"\x1b]133;B\x07");
    term.process(b"\x1b]133;C\x07output1\r\n");
    term.process(b"\x1b]133;D;0\x07");

    // Second command cycle
    term.process(b"\x1b]133;A\x07$ ");
    term.process(b"\x1b]133;B\x07");
    term.process(b"\x1b]133;C\x07output2\r\n");
    term.process(b"\x1b]133;D;1\x07");

    // Should have 6 zones (Prompt, Command, Output) x 2
    let zones = term.get_zones();
    assert_eq!(zones.len(), 6);
    assert_eq!(zones[0].zone_type, crate::zone::ZoneType::Prompt);
    assert_eq!(zones[1].zone_type, crate::zone::ZoneType::Command);
    assert_eq!(zones[2].zone_type, crate::zone::ZoneType::Output);
    assert_eq!(zones[3].zone_type, crate::zone::ZoneType::Prompt);
    assert_eq!(zones[4].zone_type, crate::zone::ZoneType::Command);
    assert_eq!(zones[5].zone_type, crate::zone::ZoneType::Output);
    assert_eq!(zones[2].exit_code, Some(0));
    assert_eq!(zones[5].exit_code, Some(1));
}

#[test]
fn test_zones_not_created_on_alt_screen() {
    let mut term = Terminal::new(80, 24);

    // Switch to alt screen
    term.process(b"\x1b[?1049h");

    // OSC 133 on alt screen should not create zones
    term.process(b"\x1b]133;A\x07");
    assert!(term.get_zones().is_empty());

    // Switch back to primary
    term.process(b"\x1b[?1049l");

    // Now it should create zones
    term.process(b"\x1b]133;A\x07");
    assert_eq!(term.get_zones().len(), 1);
}

#[test]
fn test_zones_cleared_on_reset() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;A\x07");
    assert_eq!(term.get_zones().len(), 1);

    term.reset();
    assert!(term.get_zones().is_empty());
}

#[test]
fn test_zones_evicted_on_scrollback_wrap() {
    // Small scrollback to trigger eviction quickly
    let mut term = Terminal::with_scrollback(80, 5, 10);

    // Create a prompt zone
    term.process(b"\x1b]133;A\x07");
    term.process(b"\x1b]133;B\x07");
    term.process(b"\x1b]133;C\x07");

    // Generate enough output to fill scrollback and wrap
    for i in 0..20 {
        term.process(format!("line {}\r\n", i).as_bytes());
    }

    // Command finished
    term.process(b"\x1b]133;D;0\x07");

    // Zones with rows below the scrollback floor should be evicted
    let zones = term.get_zones();
    let floor = term
        .active_grid()
        .total_lines_scrolled()
        .saturating_sub(term.active_grid().max_scrollback());
    for zone in zones {
        assert!(
            zone.abs_row_end >= floor,
            "Zone {:?} at rows {}-{} should be >= floor {}",
            zone.zone_type,
            zone.abs_row_start,
            zone.abs_row_end,
            floor
        );
    }
}

#[test]
fn test_zone_get_zone_at() {
    let mut term = Terminal::new(80, 24);

    // Create zones with newlines between markers so each zone spans distinct rows
    // Prompt at row 0
    term.process(b"\x1b]133;A\x07$ \r\n");
    // Command at row 1
    term.process(b"\x1b]133;B\x07ls\r\n");
    // Output at row 2
    term.process(b"\x1b]133;C\x07output line 1\r\noutput line 2\r\n");
    // Finish at row 4
    term.process(b"\x1b]133;D;0\x07");

    // Row 0 should be in the Prompt zone (abs_row_start=0, closed at row 0)
    let zone = term.get_zone_at(0);
    assert!(zone.is_some());
    assert_eq!(zone.unwrap().zone_type, crate::zone::ZoneType::Prompt);

    // Row 1 should be in the Command zone
    let zone = term.get_zone_at(1);
    assert!(zone.is_some());
    assert_eq!(zone.unwrap().zone_type, crate::zone::ZoneType::Command);

    // Row 2 should be in the Output zone
    let zone = term.get_zone_at(2);
    assert!(zone.is_some());
    assert_eq!(zone.unwrap().zone_type, crate::zone::ZoneType::Output);

    // Row way beyond zones should return None
    assert!(term.get_zone_at(1000).is_none());
}

// ========== Command Output Capture Tests ==========

#[test]
fn test_get_command_output_basic() {
    let mut term = Terminal::new(80, 24);
    term.shell_integration_mut().set_command("ls".to_string());
    term.start_command_execution("ls".to_string());
    term.process(b"\x1b]133;A\x07$ \r\n");
    term.process(b"\x1b]133;B\x07ls\r\n");
    term.process(b"\x1b]133;C\x07");
    term.process(b"file1.txt\r\nfile2.txt\r\n");
    term.process(b"\x1b]133;D;0\x07");
    term.end_command_execution(Some(0));

    let output = term.get_command_output(0);
    assert!(output.is_some());
    let text = output.unwrap();
    assert!(text.output.contains("file1.txt"));
    assert!(text.output.contains("file2.txt"));
}

#[test]
fn test_get_command_output_out_of_bounds() {
    let term = Terminal::new(80, 24);
    assert!(term.get_command_output(0).is_none());
    assert!(term.get_command_output(100).is_none());
}

#[test]
fn test_get_command_output_no_zone() {
    let mut term = Terminal::new(80, 24);
    term.start_command_execution("echo hi".to_string());
    term.end_command_execution(Some(0));
    assert!(term.get_command_output(0).is_none());
}

#[test]
fn test_get_command_output_multiple_commands() {
    let mut term = Terminal::new(80, 24);

    term.shell_integration_mut().set_command("cmd1".to_string());
    term.start_command_execution("cmd1".to_string());
    term.process(b"\x1b]133;A\x07$ \r\n");
    term.process(b"\x1b]133;B\x07cmd1\r\n");
    term.process(b"\x1b]133;C\x07");
    term.process(b"output1\r\n");
    term.process(b"\x1b]133;D;0\x07");
    term.end_command_execution(Some(0));

    term.shell_integration_mut().set_command("cmd2".to_string());
    term.start_command_execution("cmd2".to_string());
    term.process(b"\x1b]133;A\x07$ \r\n");
    term.process(b"\x1b]133;B\x07cmd2\r\n");
    term.process(b"\x1b]133;C\x07");
    term.process(b"output2\r\n");
    term.process(b"\x1b]133;D;0\x07");
    term.end_command_execution(Some(0));

    let out0 = term.get_command_output(0).unwrap();
    assert!(out0.output.contains("output2"));
    let out1 = term.get_command_output(1).unwrap();
    assert!(out1.output.contains("output1"));
}

#[test]
fn test_get_command_outputs_filters_evicted() {
    // Use a larger terminal so the "new" command's output doesn't scroll past its zone
    let mut term = Terminal::with_scrollback(80, 24, 50);

    // First command - will be evicted
    term.shell_integration_mut().set_command("old".to_string());
    term.start_command_execution("old".to_string());
    term.process(b"\x1b]133;A\x07$ \r\n");
    term.process(b"\x1b]133;B\x07old\r\n");
    term.process(b"\x1b]133;C\x07");
    term.process(b"old output\r\n");
    term.process(b"\x1b]133;D;0\x07");
    term.end_command_execution(Some(0));

    // Generate enough output to push old command past scrollback
    for i in 0..80 {
        term.process(format!("filler line {}\r\n", i).as_bytes());
    }

    // Second command - recent, output stays in visible grid (no scrolling between C and D)
    term.shell_integration_mut().set_command("new".to_string());
    term.start_command_execution("new".to_string());
    term.process(b"\x1b]133;A\x07$ \r\n");
    term.process(b"\x1b]133;B\x07new\r\n");
    term.process(b"\x1b]133;C\x07");
    term.process(b"new output"); // No \r\n — stays on same line as C marker
    term.process(b"\x1b]133;D;0\x07");
    term.end_command_execution(Some(0));

    let outputs = term.get_command_outputs();
    // Old command's output should be evicted, only new should remain
    assert!(!outputs.is_empty());
    assert!(outputs.iter().any(|o| o.output.contains("new output")));
    // Old command should not be in extractable outputs
    assert!(!outputs.iter().any(|o| o.command == "old"));

    // Direct index access: old command (index 1) should return None
    assert!(term.get_command_output(1).is_none());
    // New command (index 0) should still work
    assert!(term.get_command_output(0).is_some());
}

#[test]
fn test_get_command_output_no_output_rows_returns_none() {
    // A command where end_command_execution is called but no Output zone was created
    // (e.g., the last zone isn't an Output zone).
    let mut term = Terminal::new(80, 24);
    term.start_command_execution("echo hi".to_string());
    // Only create a Prompt zone, no Output zone
    term.process(b"\x1b]133;A\x07$ ");
    term.end_command_execution(Some(0));
    // output_start_row/output_end_row should be None since last zone is Prompt, not Output
    assert!(term.get_command_output(0).is_none());
}

// ========== Contextual Awareness Event Tests ==========

#[test]
fn test_zone_opened_events_emitted() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;A\x1b\\");
    let events = term.poll_events();
    assert!(events.iter().any(|e| matches!(
        e,
        crate::terminal::TerminalEvent::ZoneOpened {
            zone_type,
            ..
        } if *zone_type == crate::zone::ZoneType::Prompt
    )));
}

#[test]
fn test_zone_closed_on_transition() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;A\x1b\\");
    term.poll_events(); // drain
    term.process(b"\x1b]133;B\x1b\\");
    let events = term.poll_events();
    // Should have ZoneClosed for prompt and ZoneOpened for command
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::ZoneClosed {
                zone_type,
                ..
            } if *zone_type == crate::zone::ZoneType::Prompt
        )),
        "Expected ZoneClosed for Prompt"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::ZoneOpened {
                zone_type,
                ..
            } if *zone_type == crate::zone::ZoneType::Command
        )),
        "Expected ZoneOpened for Command"
    );
}

#[test]
fn test_zone_closed_with_exit_code() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;A\x1b\\");
    term.process(b"\x1b]133;B\x1b\\");
    term.process(b"\x1b]133;C\x1b\\");
    term.poll_events(); // drain
    term.process(b"\x1b]133;D;0\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::ZoneClosed {
                zone_type,
                exit_code: Some(0),
                ..
            } if *zone_type == crate::zone::ZoneType::Output
        )),
        "Expected ZoneClosed for Output with exit_code=0"
    );
}

#[test]
fn test_zone_ids_monotonically_increase() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;A\x1b\\"); // zone 0 (Prompt)
    term.process(b"\x1b]133;B\x1b\\"); // zone 1 (Command)
    term.process(b"\x1b]133;C\x1b\\"); // zone 2 (Output)
    let events = term.poll_events();
    let zone_ids: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            crate::terminal::TerminalEvent::ZoneOpened { zone_id, .. } => Some(*zone_id),
            _ => None,
        })
        .collect();
    assert_eq!(zone_ids, vec![0, 1, 2]);
}

#[test]
fn test_full_zone_lifecycle() {
    let mut term = Terminal::new(80, 24);
    // Full cycle: A -> B -> C -> D
    term.process(b"\x1b]133;A\x1b\\");
    term.process(b"\x1b]133;B\x1b\\");
    term.process(b"\x1b]133;C\x1b\\");
    term.process(b"\x1b]133;D;0\x1b\\");
    let events = term.poll_events();

    // Count opens and closes
    let opens: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ZoneOpened { .. }))
        .collect();
    let closes: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, crate::terminal::TerminalEvent::ZoneClosed { .. }))
        .collect();

    // 3 opens (Prompt, Command, Output), 3 closes (Prompt, Command, Output)
    assert_eq!(opens.len(), 3, "Expected 3 ZoneOpened events");
    assert_eq!(closes.len(), 3, "Expected 3 ZoneClosed events");
}

// ========== Environment Change Event Tests ==========

#[test]
fn test_environment_changed_on_cwd() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);
    term.process(b"\x1b]7;file:///home/user/project\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::EnvironmentChanged {
                key,
                value,
                ..
            } if key == "cwd" && value == "/home/user/project"
        )),
        "Expected EnvironmentChanged event for cwd"
    );
}

#[test]
fn test_remote_host_transition_from_osc7() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);
    term.process(b"\x1b]7;file://remotehost/home/user\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::RemoteHostTransition {
                hostname,
                old_hostname: None,
                ..
            } if hostname == "remotehost"
        )),
        "Expected RemoteHostTransition event from OSC 7"
    );
}

#[test]
fn test_remote_host_transition_from_osc1337() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]1337;RemoteHost=alice@server1\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::RemoteHostTransition {
                hostname,
                ..
            } if hostname == "server1"
        )),
        "Expected RemoteHostTransition event from OSC 1337"
    );
}

#[test]
fn test_environment_changed_hostname() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);
    term.process(b"\x1b]7;file://myhost/home/user\x1b\\");
    let events = term.poll_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            crate::terminal::TerminalEvent::EnvironmentChanged {
                key,
                value,
                ..
            } if key == "hostname" && value == "myhost"
        )),
        "Expected EnvironmentChanged event for hostname"
    );
}

// === OSC 1337 iTerm2 inline image wire tests ===
//
// Wire format: `\x1b]1337;File=<params>:<base64>\x07` with `;`-separated
// arguments. iTerm2 ends the parameter section at the FIRST ':'
// (VT100XtermParser.m, kXtermParserHeaderEndState), so colon-separated
// arguments truncate the params and the remainder fails base64 decode —
// rejected here to match iTerm2.

/// Base64 of a self-contained 2x2 red PNG (73 decoded bytes).
const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP4z8AARAwQCgAf7gP9i18U1AAAAABJRU5ErkJggg==";
const TINY_PNG_BYTES: usize = 73;

fn tiny_png_inline_sequence() -> Vec<u8> {
    format!(
        "\x1b]1337;File=inline=1;size={}:{}\x07",
        TINY_PNG_BYTES, TINY_PNG_B64
    )
    .into_bytes()
}

fn has_inline_image_dropped(events: &[crate::terminal::TerminalEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, crate::terminal::TerminalEvent::InlineImageDropped { .. }))
}

#[test]
fn test_osc1337_inline_image_single_sequence() {
    let mut term = Terminal::new(80, 24);
    term.process(&tiny_png_inline_sequence());

    assert_eq!(term.graphics_count(), 1, "one inline image must be stored");
    let graphic = &term.all_graphics()[0];
    assert_eq!((graphic.width, graphic.height), (2, 2));

    let events = term.poll_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, crate::terminal::TerminalEvent::GraphicsAdded { .. })),
        "GraphicsAdded must fire for a placed inline image"
    );
    assert!(
        !has_inline_image_dropped(&events),
        "a well-formed sequence must not produce a drop diagnostic"
    );
}

#[test]
fn test_osc1337_inline_image_chunked_wire_delivery() {
    // Feed the sequence 7 bytes at a time across process() calls — the way a
    // PTY delivers it. The OSC parser must buffer until the terminator.
    let seq = tiny_png_inline_sequence();
    let mut term = Terminal::new(80, 24);
    for chunk in seq.chunks(7) {
        term.process(chunk);
    }

    assert_eq!(
        term.graphics_count(),
        1,
        "chunked wire delivery must still yield the image"
    );
    assert_eq!(term.all_graphics()[0].width, 2);
}

#[test]
fn test_osc1337_inline_image_multipart_delivery() {
    let mut term = Terminal::new(80, 24);
    term.process(
        format!(
            "\x1b]1337;MultipartFile=inline=1;size={}\x07",
            TINY_PNG_BYTES
        )
        .as_bytes(),
    );
    // Split the base64 at a 4-character boundary so each half decodes
    // independently (36 + 37 decoded bytes = 73).
    let split = TINY_PNG_B64.len() / 2 / 4 * 4;
    let (first, second) = TINY_PNG_B64.split_at(split);
    term.process(format!("\x1b]1337;FilePart={}\x07", first).as_bytes());
    term.process(format!("\x1b]1337;FilePart={}\x07", second).as_bytes());

    assert_eq!(
        term.graphics_count(),
        1,
        "MultipartFile/FilePart delivery must yield the image"
    );
}

#[test]
fn test_osc1337_malformed_missing_payload_separator() {
    // ';' used where the ':' params/payload separator belongs: the sequence
    // contains no colon at all.
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1b]1337;File=inline=1;size={}\x07", TINY_PNG_BYTES).as_bytes());

    assert_eq!(term.graphics_count(), 0);
    let events = term.poll_events();
    assert!(
        has_inline_image_dropped(&events),
        "a malformed File= sequence must produce an InlineImageDropped diagnostic, got {:?}",
        events
    );
}

#[test]
fn test_osc1337_malformed_colon_separated_args_rejected() {
    // Args joined with ':' instead of ';' — observed twice from real emitters.
    // iTerm2 ends the params section at the first ':' so the remaining args
    // land in the payload and fail base64 decode; this test locks in the
    // reject-to-match-iTerm2 decision.
    let mut term = Terminal::new(80, 24);
    term.process(
        format!(
            "\x1b]1337;File=inline=1:size={}:{}\x07",
            TINY_PNG_BYTES, TINY_PNG_B64
        )
        .as_bytes(),
    );

    assert_eq!(term.graphics_count(), 0);
    let events = term.poll_events();
    assert!(
        has_inline_image_dropped(&events),
        "colon-separated args must be rejected with an InlineImageDropped diagnostic, got {:?}",
        events
    );
}

#[test]
fn test_osc1337_malformed_invalid_base64() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]1337;File=inline=1:not!base64@#\x07");

    assert_eq!(term.graphics_count(), 0);
    let events = term.poll_events();
    assert!(
        has_inline_image_dropped(&events),
        "invalid base64 payload must produce an InlineImageDropped diagnostic"
    );
}

#[test]
fn test_osc1337_filepart_without_multipartfile() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]1337;FilePart=aGVsbG8=\x07");

    assert_eq!(term.graphics_count(), 0);
    let events = term.poll_events();
    assert!(
        has_inline_image_dropped(&events),
        "FilePart without MultipartFile must produce an InlineImageDropped diagnostic"
    );
}

#[test]
fn test_osc1337_multipart_restart_fails_superseded_transfer() {
    let mut term = Terminal::new(80, 24);
    // MultipartFile A (file transfer, not inline) with one chunk appended.
    term.process(b"\x1b]1337;MultipartFile=size=100;name=YS50eHQ=\x07");
    term.process(b"\x1b]1337;FilePart=aGVsbG8=\x07");
    let active = term.get_active_transfers();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].filename, "a.txt");
    let id_a = active[0].id;

    // A second MultipartFile replaces the multipart buffer: A's manager
    // entry is unreachable afterwards, so it must be failed into the
    // bounded completed ring rather than left active forever.
    term.process(b"\x1b]1337;MultipartFile=size=100;name=Yi50eHQ=\x07");

    let active = term.get_active_transfers();
    assert_eq!(
        active.len(),
        1,
        "the restart must be the sole active transfer"
    );
    assert_eq!(active[0].filename, "b.txt");

    let completed = term.get_completed_transfers();
    let superseded = completed
        .iter()
        .find(|t| t.id == id_a)
        .expect("superseded transfer must land in the completed ring");
    assert!(matches!(
        &superseded.status,
        crate::terminal::TransferStatus::Failed(msg) if msg == "superseded by MultipartFile restart"
    ));
}

#[test]
fn test_osc7_rejects_decoded_nul_and_control_chars() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    term.process(b"\x1b]7;file:///tmp/a%00b\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        None,
        "a decoded NUL must not enter the cwd state"
    );
    term.process(b"\x1b]7;file:///tmp/a%0Ab\x1b\\");
    assert_eq!(
        term.shell_state.shell_integration.cwd(),
        None,
        "a decoded C0 control must not enter the cwd state"
    );

    // The gate rejects the path; it does not disable OSC 7.
    term.process(b"\x1b]7;file:///tmp/ok\x1b\\");
    assert_eq!(term.shell_state.shell_integration.cwd(), Some("/tmp/ok"));
}

#[test]
fn test_current_dir_rejects_control_chars() {
    let mut term = Terminal::new(80, 24);
    // audit SEC-005: OSC 7 tracking is opt-in by default; tests exercise the opt-in path
    term.set_accept_osc7(true);

    // The OSC parser cannot deliver raw C0 controls, but the handler is a
    // pub(crate) seam — it must reject them the way parse_osc7_url does.
    let accept = term.security_state.accept_osc7;
    let handle_current_dir = |term: &mut Terminal, path: &str| {
        let mut cwd = super::iterm::CwdCapability::new(
            &mut term.shell_state,
            &mut term.badge_state,
            &mut term.events,
            &mut term.command_history_state,
            term.host.max_cwd_history,
        );
        super::iterm::handle_current_dir(&mut cwd, accept, path);
    };
    handle_current_dir(&mut term, "/tmp/a\0b");
    assert_eq!(term.shell_state.shell_integration.cwd(), None);
    handle_current_dir(&mut term, "/tmp/a\nb");
    assert_eq!(term.shell_state.shell_integration.cwd(), None);

    handle_current_dir(&mut term, "/tmp/ok");
    assert_eq!(term.shell_state.shell_integration.cwd(), Some("/tmp/ok"));
}

#[test]
fn dynamic_color_reset_restores_the_hosts_colors_or_the_built_ins() {
    use crate::color::Color;

    let set = b"\x1b]10;#010203\x07\x1b]11;#040506\x07\x1b]12;#070809\x07";
    let reset = b"\x1b]110\x07\x1b]111\x07\x1b]112\x07";
    let colors = |term: &Terminal| (term.default_fg(), term.default_bg(), term.cursor_color());

    let mut plain = Terminal::new(80, 24);
    plain.process(set);
    plain.process(reset);
    // What a terminal that was never told a colour has, so reset cells and
    // the pen stay default (R3-034).
    assert_eq!(colors(&plain), colors(&Terminal::new(80, 24)));
    plain.process(b"x\r\n");
    let restore = plain.export_screen_restore_sequence();
    assert!(!restore.contains("38;2;"), "{restore:?}");

    let mut themed = Terminal::new(80, 24);
    let theme = (
        Color::Rgb(9, 8, 7),
        Color::Rgb(6, 5, 4),
        Color::Rgb(3, 2, 1),
    );
    themed.set_default_fg(theme.0);
    themed.set_default_bg(theme.1);
    themed.set_cursor_color(theme.2);
    themed.process(set);
    // The configured colors outlive RIS.
    themed.process(b"\x1bc");
    themed.process(reset);
    assert_eq!(colors(&themed), theme);
}

/// The command of the `command_executed` event and of the output zone after
/// `133;C` with the given tail, following a command named "earlier".
fn command_after(tail: &str) -> Option<String> {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;C;earlier\x07\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07\r\n");
    term.process(format!("\x1b]133;C{tail}\x07").as_bytes());
    let command = term.shell_integration().command().map(str::to_string);
    let zone = term.get_zones().last().unwrap().command.clone();
    assert_eq!(zone, command, "{tail:?}");
    command
}

/// R3-041: an empty command text is "no command", not the earlier one.
#[test]
fn osc133_c_with_empty_text_clears_the_command() {
    assert_eq!(command_after(";"), None);
    assert_eq!(command_after(";   "), None);
}

/// R3-042: the OSC parser splits at every `;`, the command keeps them.
#[test]
fn osc133_c_keeps_semicolons_in_the_command() {
    for command in ["echo a; false", "a;b;;c;", "ls ; echo \u{e9}"] {
        assert_eq!(
            command_after(&format!(";{command}")).as_deref(),
            Some(command)
        );
    }
}

/// R3-043: semantic-prompt options are not the command; `cmdline_url=` and
/// `cmdline=` carry it.
#[test]
fn osc133_c_reads_options_instead_of_reporting_them() {
    for (tail, want) in [
        (";cmdline_url=echo%20hi", Some("echo hi")),
        (
            ";cmdline_url=echo%20a%3B%20b%C3%A9;aid=1",
            Some("echo a; b\u{e9}"),
        ),
        (";aid=7;cmdline=ls -l", Some("ls -l")),
        // Control characters do not come back through the encoding.
        (";cmdline_url=a%1B%5Bm%0Ab", Some("a[m b")),
        (";cmdline_url=100%", Some("100%")),
        (";cmdline_url=", None),
        (";aid=123", None),
        (";special_key=1;click_events=1", None),
        // Anything else is the command as sent.
        (";FOO=1 make", Some("FOO=1 make")),
        (";x=1; echo $x", Some("x=1; echo $x")),
        (";k=1 ./run", Some("k=1 ./run")),
    ] {
        assert_eq!(command_after(tail).as_deref(), want, "{tail:?}");
    }
}

/// R3-041: after `D`, neither a text field that is not UTF-8 nor the next
/// `B` may name the finished command again.
#[test]
fn osc133_finished_command_does_not_name_the_next_one() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]133;C;earlier\x07\x1b]133;D;0\x07\x1b]133;A\x07\x1b]133;B\x07");
    assert_eq!(term.get_zones().last().unwrap().command, None);
    assert_eq!(term.shell_integration().command(), Some("earlier"));
    term.process(b"\r\n\x1b]133;C\x07");
    assert_eq!(term.get_zones().last().unwrap().command, None);
    term.process(b"\x1b]133;D;0\x07\x1b]133;C;ls \xff\x07");
    assert_eq!(term.shell_integration().command(), Some("ls \u{fffd}"));
}

/// R3-042: past its 16th parameter the OSC parser drops the text, so the
/// guard keeps the later `;` of a `133;C` mark inside the last one.
#[test]
fn osc133_c_keeps_a_command_with_many_semicolons() {
    let command = (0..30).map(|i| format!("c{i};")).collect::<String>() + "end";
    assert_eq!(
        command_after(&format!(";{command}")).as_deref(),
        Some(command.as_str())
    );
    // Split at every byte, and nothing carries into the next sequence.
    let mut term = Terminal::new(80, 24);
    let data = format!(
        "\x1b]133;C;{command}\x07\x1b]8;id=x;u{}\x07x",
        ";a".repeat(20)
    );
    for byte in data.as_bytes() {
        term.process(&[*byte]);
    }
    assert_eq!(term.shell_integration().command(), Some(command.as_str()));
    let id = term.active_grid().get(0, 0).unwrap().flags.hyperlink_id;
    assert_eq!(
        term.get_hyperlink_url(id.unwrap().get()),
        Some(format!("u{}", ";a".repeat(20)))
    );
}

/// A RIS met while the guard reads ahead keeps all of its place in the OSC
/// that follows: the folding of `;` and the payload cap.
#[test]
fn a_ris_ahead_of_an_osc_keeps_the_guard_in_step() {
    let command = ";a".repeat(30);
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1bc\x1b]133;C;x{command}\x07").as_bytes());
    assert_eq!(
        term.shell_integration().command(),
        Some(format!("x{command}").as_str())
    );
    for head in ["\x1bc\x1b]0;aaa", "\x1bc\x1b]133;C;a;;;;;;;;;;;;;;;;;;"] {
        let mut term = Terminal::new(80, 24);
        term.set_max_osc_data_length(64);
        term.process(head.as_bytes());
        term.process(&[b'b'; 200]);
        term.process(b"\x07");
        assert_eq!(term.title(), "", "{head:?}");
        assert_eq!(term.shell_integration().command(), None, "{head:?}");
    }
}

fn png_b64(width: u32, height: u32) -> String {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(width, height, image::Rgba([255, 0, 0, 255]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())
}

fn osc_1337(term: &mut Terminal, body: &str) {
    term.process(format!("\x1b]1337;{body}\x07").as_bytes());
}

fn drop_reasons(events: &[crate::terminal::TerminalEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            crate::terminal::TerminalEvent::InlineImageDropped { reason } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

/// g-22: FileEnd closes a multipart transfer, with or without `size=`.
#[test]
fn iterm_file_end_completes_a_multipart_image() {
    let data = png_b64(4, 4);
    let size = base64::engine::general_purpose::STANDARD
        .decode(&data)
        .unwrap()
        .len();
    for size_param in [format!(";size={size}"), String::new()] {
        let mut term = Terminal::new(80, 24);
        osc_1337(&mut term, &format!("MultipartFile=inline=1{size_param}"));
        let (head, tail) = data.split_at(16);
        osc_1337(&mut term, &format!("FilePart={head}"));
        osc_1337(&mut term, &format!("FilePart={tail}"));
        osc_1337(&mut term, "FileEnd");
        assert_eq!(term.graphics_count(), 1, "{size_param:?}");
        let dropped = drop_reasons(&term.poll_events());
        assert!(dropped.is_empty(), "{size_param:?}: {dropped:?}");
    }
}

/// g-22: a download without `size=` collects until FileEnd.
#[test]
fn iterm_file_end_completes_an_unsized_download() {
    let mut term = Terminal::new(80, 24);
    osc_1337(&mut term, "MultipartFile=name=YQ==");
    osc_1337(&mut term, "FilePart=aGVsbG8g");
    osc_1337(&mut term, "FilePart=d29ybGQ=");
    osc_1337(&mut term, "FileEnd");
    let events = term.poll_events();
    assert!(events.iter().any(|e| matches!(
        e,
        crate::terminal::TerminalEvent::FileTransferCompleted { size: 11, .. }
    )));
    assert!(drop_reasons(&events).is_empty());
}

/// g-22: without `size=` the store and transfer limits still bound what is
/// collected, and the reservation is returned.
#[test]
fn iterm_unsized_transfers_over_the_limit_are_dropped() {
    let mut term = Terminal::new(80, 24);
    let mut limits = *term.graphics.graphics_store.limits();
    limits.max_total_memory = 8;
    term.graphics.graphics_store = crate::graphics::GraphicsStore::with_limits(limits);
    let idle = term.output_budget.budget.used();
    osc_1337(&mut term, "MultipartFile=inline=1");
    osc_1337(&mut term, "FilePart=aGVsbG8g");
    osc_1337(&mut term, "FilePart=d29ybGQ=");
    assert_eq!(drop_reasons(&term.poll_events()).len(), 1);
    assert!(term.graphics.iterm_multipart_buffer.is_none());
    assert_eq!(term.output_budget.budget.used(), idle);

    term.set_max_transfer_size(8);
    osc_1337(&mut term, "MultipartFile=name=YQ==");
    osc_1337(&mut term, "FilePart=aGVsbG8g");
    osc_1337(&mut term, "FilePart=d29ybGQ=");
    assert!(term
        .poll_events()
        .iter()
        .any(|e| matches!(e, crate::terminal::TerminalEvent::FileTransferFailed { .. })));
    assert!(term.graphics.iterm_multipart_buffer.is_none());
}

/// g-23: an image sequence over the OSC length limit says so.
#[test]
fn iterm_image_over_the_osc_limit_reports_the_drop() {
    let payload = "A".repeat(1_100_000);
    for chunk in [usize::MAX, 4096] {
        for body in [
            "File=inline=1:",
            "MultipartFile=inline=1;name=",
            "FilePart=",
        ] {
            let mut term = Terminal::new(80, 24);
            let bytes = format!("\x1b]1337;{body}{payload}\x07after");
            for part in bytes.as_bytes().chunks(chunk) {
                term.process(part);
            }
            let dropped = drop_reasons(&term.poll_events());
            assert_eq!(dropped.len(), 1, "{body} in {chunk}: {dropped:?}");
            assert!(dropped[0].contains("1048576"), "{dropped:?}");
            assert!(term.content().starts_with("after"), "{body}");
        }
    }
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1b]0;{payload}\x07after").as_bytes());
    assert!(drop_reasons(&term.poll_events()).is_empty());
    assert!(term.content().starts_with("after"));
}

/// g-23: an over-limit FilePart ends its transfer.
#[test]
fn iterm_file_part_over_the_osc_limit_ends_the_transfer() {
    let payload = "A".repeat(1_100_000);
    let mut term = Terminal::new(80, 24);
    osc_1337(&mut term, "MultipartFile=name=YQ==");
    osc_1337(&mut term, &format!("FilePart={payload}"));
    assert!(term
        .poll_events()
        .iter()
        .any(|e| matches!(e, crate::terminal::TerminalEvent::FileTransferFailed { .. })));
    assert!(term.graphics.iterm_multipart_buffer.is_none());
    assert!(term.get_active_transfers().is_empty());
}

/// Cursor row and placement size after one inline image of `width` x `height`
/// pixels in the default 1x2 px cells of an 80x24 grid.
fn iterm_sized(width: u32, height: u32, args: &str) -> (usize, Option<u32>, Option<u32>) {
    let mut term = Terminal::new(80, 24);
    osc_1337(
        &mut term,
        &format!("File=inline=1{args}:{}", png_b64(width, height)),
    );
    let row = term.cursor().row;
    let image = term
        .all_graphics()
        .last()
        .or_else(|| term.all_scrollback_graphics().last())
        .expect("one image");
    (row, image.placement.columns, image.placement.rows)
}

/// g-09: width= and height= size the placement and the cursor advance.
#[test]
fn iterm_width_and_height_size_the_image() {
    assert_eq!(iterm_sized(10, 40, ""), (20, None, None));
    assert_eq!(
        iterm_sized(10, 40, ";width=auto;height=auto"),
        (20, None, None)
    );
    assert_eq!(iterm_sized(10, 40, ";height=5"), (5, None, Some(5)));
    assert_eq!(iterm_sized(10, 40, ";height=5cells"), (5, None, Some(5)));
    assert_eq!(iterm_sized(10, 40, ";height=20px"), (10, None, Some(10)));
    assert_eq!(iterm_sized(10, 40, ";height=19px"), (10, None, Some(10)));
    assert_eq!(iterm_sized(40, 10, ";width=50%"), (5, Some(40), None));
    assert_eq!(
        iterm_sized(10, 40, ";width=10;height=5"),
        (5, Some(3), Some(5))
    );
    assert_eq!(
        iterm_sized(10, 40, ";width=10;height=5;preserveAspectRatio=0"),
        (5, Some(10), Some(5))
    );
    for junk in ["NaN", "-5", "-5px", "nan%"] {
        assert_eq!(
            iterm_sized(10, 40, &format!(";height={junk}")),
            (20, None, None),
            "height={junk}"
        );
    }
    for huge in ["1e300", "inf", "99999999999px"] {
        let rows = iterm_sized(10, 40, &format!(";height={huge}")).2;
        assert_eq!(rows, Some(16384), "height={huge}");
    }
}

/// g-09: a multipart image is sized the same way.
#[test]
fn iterm_multipart_image_honours_height() {
    let mut term = Terminal::new(80, 24);
    osc_1337(&mut term, "MultipartFile=inline=1;height=5");
    osc_1337(&mut term, &format!("FilePart={}", png_b64(10, 40)));
    osc_1337(&mut term, "FileEnd");
    assert_eq!(term.cursor().row, 5);
}

// OSC 1337 file transfers under `disable_insecure_sequences`.

/// 4x4 red PNG.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAYAAACp8Z5+AAAAFUlEQVR4nGP8z8DwnwEJMCFziBMAAIPRAgYEvCRHAAAAAElFTkSuQmCC";

fn osc1337(body: &str) -> Vec<u8> {
    format!("\x1b]1337;{body}\x07").into_bytes()
}

/// Every file-transfer command, well formed and not.
fn transfer_sequences() -> Vec<Vec<u8>> {
    let too_big = usize::MAX;
    let mut all: Vec<Vec<u8>> = [
        format!("File=inline=1:{PNG_B64}"),
        "File=name=aGV5LnR4dA==;inline=0:ZGF0YQ==".to_string(),
        "File=inline=0:@@@bad@@@".to_string(),
        "File=inline=1".to_string(),
        "File".to_string(),
        "File:ZGF0YQ==".to_string(),
        "MultipartFile=inline=1;size=4".to_string(),
        "MultipartFile=name=aGV5LnR4dA==;size=4".to_string(),
        format!("MultipartFile=inline=1;size={too_big}"),
        format!("MultipartFile=size={too_big}"),
        "MultipartFile".to_string(),
        "FilePart=AAAA".to_string(),
        "FilePart".to_string(),
        "FileEnd".to_string(),
        "FileEnd=".to_string(),
        "RequestUpload=format=tgz".to_string(),
        "RequestUpload".to_string(),
    ]
    .iter()
    .map(|body| osc1337(body))
    .collect();
    // The handler skips a parameter that is not UTF-8, so what follows it is
    // still read as the command.
    let mut skipped = b"\x1b]1337;\xff;".to_vec();
    skipped.extend_from_slice(format!("File=inline=1:{PNG_B64}\x07").as_bytes());
    all.push(skipped);
    all
}

fn blocking_terminal() -> Terminal {
    let mut term = Terminal::new(80, 24);
    term.set_disable_insecure_sequences(true);
    term
}

fn assert_nothing_happened(term: &mut Terminal, what: &str) {
    assert_eq!(term.graphics_count(), 0, "{what}: graphics");
    assert_eq!(term.poll_events(), Vec::new(), "{what}: events");
    assert!(term.drain_responses().is_empty(), "{what}: reply");
    assert!(
        term.graphics.iterm_multipart_buffer.is_none(),
        "{what}: multipart buffer"
    );
    let manager = &term.graphics.file_transfer_manager;
    assert!(manager.active_transfers().is_empty(), "{what}: active");
    assert!(
        manager.completed_transfers().is_empty(),
        "{what}: completed"
    );
    assert_eq!(term.output_budget.budget.used(), 0, "{what}: budget");
    assert_eq!((term.cursor.col, term.cursor.row), (0, 0), "{what}: cursor");
}

#[test]
fn osc1337_file_commands_are_dropped_when_insecure_sequences_are_disabled() {
    for sequence in transfer_sequences() {
        let mut term = blocking_terminal();
        term.process(&sequence);
        assert_nothing_happened(&mut term, &String::from_utf8_lossy(&sequence));
    }
}

#[test]
fn osc1337_over_the_length_limit_is_dropped_silently() {
    for key in ["File", "MultipartFile", "FilePart"] {
        let payload = "A".repeat(200);
        let sequence = osc1337(&format!("{key}=inline=1:{payload}"));

        // The incremental guard drops the payload before the dispatch.
        let mut term = blocking_terminal();
        term.set_max_osc_data_length(64);
        term.process(&sequence);
        assert_nothing_happened(&mut term, key);

        // The limit lowered inside a sequence reaches the dispatch check.
        let mut term = blocking_terminal();
        term.process(&sequence[..sequence.len() - 1]);
        term.set_max_osc_data_length(64);
        term.process(b"\x07");
        assert_nothing_happened(&mut term, key);
    }
}

#[test]
fn osc1337_inside_a_passthrough_wrapper_is_dropped() {
    let image = format!("\x1b]1337;File=inline=1:{PNG_B64}\x07");
    let tmux = format!("\x1bPtmux;\x1b{image}\x1b\\");
    let screen = format!("\x1bP{image}\x1b\\");
    for wrapped in [tmux, screen] {
        let mut open = Terminal::new(80, 24);
        open.process(wrapped.as_bytes());
        assert_eq!(open.graphics_count(), 1, "{wrapped:?} reaches the handler");

        let mut term = blocking_terminal();
        term.process(wrapped.as_bytes());
        assert_nothing_happened(&mut term, &wrapped);
    }
}

#[test]
fn disabling_insecure_sequences_ends_an_open_multipart_transfer() {
    for (start, is_download) in [
        ("MultipartFile=inline=1;size=64", false),
        ("MultipartFile=name=aGV5LnR4dA==;size=64", true),
    ] {
        let mut term = Terminal::new(80, 24);
        term.process(&osc1337(start));
        term.process(&osc1337("FilePart=AAAA"));
        term.poll_events();

        term.set_disable_insecure_sequences(true);

        let events = term.poll_events();
        let ended = match events.as_slice() {
            [crate::terminal::TerminalEvent::FileTransferFailed { .. }] => is_download,
            [crate::terminal::TerminalEvent::InlineImageDropped { .. }] => !is_download,
            _ => false,
        };
        assert!(ended, "{start}: {events:?}");
        assert!(term.graphics.iterm_multipart_buffer.is_none());
        assert!(term
            .graphics
            .file_transfer_manager
            .active_transfers()
            .is_empty());
        assert_eq!(term.output_budget.budget.multipart_bytes(), 0);

        // The rest of the transfer is dropped without a report.
        term.process(&osc1337("FilePart=AAAA"));
        term.process(&osc1337("FileEnd"));
        assert_eq!(term.poll_events(), Vec::new());
        assert_eq!(term.graphics_count(), 0);
        assert!(term.drain_responses().is_empty());
    }
}

#[test]
fn other_osc1337_commands_still_work_when_insecure_sequences_are_disabled() {
    let mut term = blocking_terminal();
    term.set_accept_osc7(true);
    term.process(&osc1337("CurrentDir=/srv"));
    term.process(&osc1337("RemoteHost=me@box"));
    term.process(&osc1337("SetUserVar=k=dg=="));
    term.process(&osc1337("SetBadgeFormat=aGk="));
    assert_eq!(term.shell_integration().cwd(), Some("/srv"));
    assert_eq!(term.shell_integration().hostname(), Some("box"));
    assert_eq!(term.get_user_var("k"), Some("v"));
    assert_eq!(term.badge_format(), Some("hi"));
    assert!(!super::is_insecure_osc(&term.security_state, "1337"));
}

/// r2-new-code-06: only the file commands can drop an inline image.
#[test]
fn unknown_osc1337_commands_drop_no_inline_image() {
    let mut term = Terminal::new(80, 24);
    for command in [
        "ShellIntegrationVersion=1;shell=bash",
        "SetMark",
        "CopyToClipboard=general",
    ] {
        term.process(&osc1337(command));
        assert_eq!(term.poll_events(), Vec::new(), "{command}");
    }
    term.process(&osc1337("File=inline=1"));
    assert!(matches!(
        term.poll_events().as_slice(),
        [crate::terminal::TerminalEvent::InlineImageDropped { .. }]
    ));
}

/// r2-attach-11: the `;` of an OSC 9 text belong to it.
#[test]
fn osc9_notification_text_keeps_its_semicolons() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b]9;a; b;c\x07");
    assert_eq!(term.take_notifications()[0].message, "a; b;c");
    term.process(b"\x1b]777;notify;t;a; b\x07");
    assert_eq!(term.take_notifications()[0].message, "a; b");
    term.process(b"\x1b]9;4;1;50\x07");
    assert!(term.take_notifications().is_empty());
    assert_eq!(term.progress_bar().progress, 50);
}

#[test]
fn osc104_restores_the_hosts_palette() {
    let configured = crate::color::Color::Rgb(0x12, 0x34, 0x56);
    for reset in [&b"\x1b]104\x07"[..], b"\x1b]104;1\x07"] {
        let mut term = Terminal::new(20, 5);
        term.set_ansi_palette_color(1, configured).unwrap();
        term.process(b"\x1b]4;1;#abcdef\x07");
        term.process(reset);
        assert_eq!(term.get_ansi_color(1), Some(configured), "{reset:?}");
        assert_eq!(term.program_color_sequences(), "", "{reset:?}");
    }
}

fn osc4(index: u16, spec: &str) -> String {
    format!("\x1b]4;{index};{spec}\x07")
}

/// r3-new-code-03: a colour a program set counts as the program's even when
/// it equals the built-in one, as on a mux mirror, which has no theme.
#[test]
fn a_palette_entry_set_to_the_built_in_value_is_the_programs() {
    let mut term = Terminal::new(20, 5);
    let red = osc4(1, "#b43c2a");
    term.process(red.as_bytes());
    assert_eq!(term.program_color_sequences(), red);
    for undo in ["\x1b]104;1\x07", "\x1b]104\x07", "\x1bc"] {
        term.process(red.as_bytes());
        term.process(undo.as_bytes());
        assert_eq!(term.program_color_sequences(), "", "{undo:?}");
    }
    term.process(red.as_bytes());
    term.set_ansi_palette_color(1, crate::color::Color::Rgb(1, 2, 3))
        .unwrap();
    assert_eq!(term.program_color_sequences(), "");
}

#[test]
fn xtpopcolors_restores_which_palette_entries_are_the_programs() {
    let mut term = Terminal::new(20, 5);
    let (one, two) = (osc4(1, "#010101"), osc4(200, "#020202"));
    term.process(one.as_bytes());
    term.process(b"\x1b[#P");
    term.process(two.as_bytes());
    term.process(b"\x1b]104;1\x07");
    assert_eq!(term.program_color_sequences(), two);
    term.process(b"\x1b[#Q");
    assert_eq!(term.program_color_sequences(), one);
}

/// r3-new-code-04: entries from 16 up are sent again too.
#[test]
fn palette_entries_from_16_up_are_the_programs_until_reset() {
    let mut term = Terminal::new(20, 5);
    let palette = *term.get_ansi_palette();
    let set = osc4(17, "#0a0b0c");
    for undo in ["\x1b]104;17\x07", "\x1b]104\x07", "\x1bc"] {
        term.process(set.as_bytes());
        assert_eq!(term.program_color_sequences(), set);
        assert_eq!(*term.get_ansi_palette(), palette);
        term.process(undo.as_bytes());
        assert_eq!(term.program_color_sequences(), "", "{undo:?}");
    }
    term.process(osc4(256, "#0a0b0c").as_bytes());
    assert_eq!(term.program_color_sequences(), "");
}

/// r3-core-06: every pair of an OSC 4 and every index of an OSC 104 applies,
/// also past the 16 parameters vte keeps and over several reads.
#[test]
fn osc4_and_osc104_apply_every_entry() {
    let pairs: String = (0..16).map(|i| format!(";{i};#0000{i:02x}")).collect();
    let set = format!("\x1b]4{pairs}\x07");
    let reset = format!(
        "\x1b]104{}\x1b\\",
        (0..16).map(|i| format!(";{i}")).collect::<String>()
    );
    let entry = |i: usize| crate::color::Color::Rgb(0, 0, i as u8);
    for chunk in [1, 7, usize::MAX] {
        let mut term = Terminal::new(20, 5);
        let defaults = *term.get_ansi_palette();
        for part in set.as_bytes().chunks(chunk) {
            term.process(part);
        }
        for i in 0..16 {
            assert_eq!(term.get_ansi_palette()[i], entry(i), "{i}, chunk {chunk}");
        }
        for part in reset.as_bytes().chunks(chunk) {
            term.process(part);
        }
        assert_eq!(*term.get_ansi_palette(), defaults, "chunk {chunk}");
        assert_eq!(term.program_color_sequences(), "");
    }
}

#[test]
fn a_bad_entry_does_not_stop_the_others() {
    let mut term = Terminal::new(20, 5);
    term.process(b"\x1b]4;x;#010101;1;?;2;nonsense;3;#030303;200;#040404;5\x07");
    assert_eq!(
        term.program_color_sequences(),
        "\x1b]4;3;#030303\x07\x1b]4;200;#040404\x07"
    );
    assert_eq!(term.drain_responses(), b"");
    term.process(b"\x1b]104;x;3;;200\x07");
    assert_eq!(term.program_color_sequences(), "");
}

/// vte splits an OSC at each `;` and keeps 16 parameters; a text with more
/// arrives whole, also when it spans two reads.
#[test]
fn osc_text_keeps_every_semicolon() {
    let text = (0..=20)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(";");
    let run = |sequence: String| {
        let mut term = Terminal::new(80, 5);
        term.set_accept_osc7(true);
        let (first, second) = sequence.as_bytes().split_at(sequence.len() / 2 + 11);
        term.process(first);
        term.process(second);
        term
    };

    for command in ["0", "2"] {
        let term = run(format!("\x1b]{command};{text}\x07"));
        assert_eq!(term.title(), text, "OSC {command}");
    }
    let mut term = run(format!("\x1b]21;{text}\x07"));
    term.process(b"\x1b]23\x07");
    assert_eq!(term.title(), text, "OSC 21");

    let term = run(format!("\x1b]7;file:///tmp/{text}\x07"));
    assert_eq!(
        term.shell_integration().cwd(),
        Some(&*format!("/tmp/{text}"))
    );

    let mut term = run(format!("\x1b]8;;http://e/{text}\x07"));
    let url = term
        .poll_events()
        .into_iter()
        .find_map(|event| match event {
            crate::terminal::TerminalEvent::HyperlinkAdded { url, .. } => Some(url),
            _ => None,
        });
    assert_eq!(url, Some(format!("http://e/{text}")), "OSC 8");

    for sequence in [
        format!("\x1b]9;{text}\x07"),
        format!("\x1b]99;;{text}\x07"),
        format!("\x1b]777;notify;t;{text}\x07"),
    ] {
        let term = run(sequence.clone());
        let messages: Vec<&str> = term
            .notifications()
            .iter()
            .map(|n| n.message.as_str())
            .collect();
        assert_eq!(messages, [text.as_str()], "{sequence:?}");
    }
}

/// (title, message) of every notification the sequences raise.
fn osc99_notifications(sequences: &[&str]) -> Vec<(String, String)> {
    let mut term = Terminal::new(80, 5);
    for metadata_and_payload in sequences {
        term.process(format!("\x1b]99;{metadata_and_payload}\x1b\\").as_bytes());
    }
    term.notifications()
        .iter()
        .map(|n| (n.title.clone(), n.message.clone()))
        .collect()
}

/// Payload types other than `title` and `body` are not text to show.
#[test]
fn osc99_control_payloads_are_not_notifications() {
    let done = || vec![(String::new(), "Build done".to_string())];
    for control in ["?", "close", "alive", "icon", "buttons", "future"] {
        let lone = format!("i=a:p={control};eA==");
        assert_eq!(osc99_notifications(&[&lone]), [], "{control}");
        // A later title still arrives, and only the title.
        let got = osc99_notifications(&[&lone, "i=a;Build done"]);
        assert_eq!(got, done(), "{control} before");
    }
    // `?`, `close` and `alive` leave a pending notification alone.
    for control in ["?", "close", "alive"] {
        let message = format!("i=a:p={control};x");
        let got = osc99_notifications(&["i=a:d=0;Build ", &message, "i=a;done"]);
        assert_eq!(got, done(), "{control}");
        let got = osc99_notifications(&["i=a:d=0;Build done", &message]);
        assert_eq!(got, [], "{control} finishes nothing");
    }
    // Icon data is dropped, but `d=1` on it finishes the notification.
    for icon in ["i=a:p=icon:e=1;iVBORw0K", "i=a:p=icon:e=1;not base64!"] {
        assert_eq!(osc99_notifications(&["i=a:d=0;Build done", icon]), done());
        let first = icon.replace("p=icon", "d=0:p=icon");
        assert_eq!(osc99_notifications(&[&first, "i=a;Build done"]), done());
    }
}

#[test]
fn osc99_empty_notification_is_ignored() {
    for empty in [";", "i=a;", "i=a:p=body;", "i=a:d=1:p=icon;eA=="] {
        assert_eq!(osc99_notifications(&[empty]), [], "{empty:?}");
    }
}
