//! Synchronized updates, bracketed paste, and the kitty keyboard protocol.

use super::*;

#[test]
fn test_synchronized_updates() {
    let mut term = Terminal::new(80, 24);

    // Initially disabled
    assert!(!term.synchronized_updates());

    // Enable synchronized updates
    term.process(b"\x1b[?2026h");
    assert!(term.synchronized_updates());

    // Process some content - it should be buffered
    term.process(b"Buffered");
    let content = term.content();
    // Content should be empty because it's buffered
    assert!(!content.contains("Buffered"));

    // Disable synchronized updates - this should flush the buffer
    term.process(b"\x1b[?2026l");
    assert!(!term.synchronized_updates());

    // Now content should appear
    let content = term.content();
    assert!(content.contains("Buffered"));
}

#[test]
fn test_synchronized_updates_multiple_updates() {
    let mut term = Terminal::new(80, 24);

    // Enable synchronized updates
    term.process(b"\x1b[?2026h");

    // Send multiple updates
    term.process(b"Line1\r\n");
    term.process(b"Line2\r\n");
    term.process(b"Line3");

    // All should be buffered
    let content = term.content();
    assert!(!content.contains("Line1"));
    assert!(!content.contains("Line2"));
    assert!(!content.contains("Line3"));

    // Disable and flush
    term.process(b"\x1b[?2026l");

    // All lines should appear
    let content = term.content();
    assert!(content.contains("Line1"));
    assert!(content.contains("Line2"));
    assert!(content.contains("Line3"));
}

#[test]
fn test_synchronized_updates_manual_flush() {
    let mut term = Terminal::new(80, 24);

    // Enable synchronized updates
    term.process(b"\x1b[?2026h");
    term.process(b"Test");

    // Content buffered
    assert!(!term.content().contains("Test"));

    // Manual flush
    term.flush_synchronized_updates();

    // Content should appear, mode still enabled
    assert!(term.content().contains("Test"));
    assert!(term.synchronized_updates());
}

#[test]
fn test_paste_with_bracketed_mode() {
    let mut term = Terminal::new(80, 24);

    // Enable bracketed paste mode
    term.process(b"\x1b[?2004h");
    assert!(term.bracketed_paste());

    // Paste content
    term.paste("Hello World");

    // Content should appear with bracketed paste markers processed
    let content = term.content();
    assert!(content.contains("Hello World"));
}

#[test]
fn test_paste_without_bracketed_mode() {
    let mut term = Terminal::new(80, 24);

    // Bracketed paste mode disabled by default
    assert!(!term.bracketed_paste());

    // Paste content
    term.paste("Direct Paste");

    // Content should appear directly
    let content = term.content();
    assert!(content.contains("Direct Paste"));
}

#[test]
fn test_paste_multiline() {
    let mut term = Terminal::new(80, 24);

    // Enable bracketed paste
    term.process(b"\x1b[?2004h");

    // Paste multiline content
    term.paste("Line 1\nLine 2\nLine 3");

    // All lines should appear
    let content = term.content();
    assert!(content.contains("Line 1"));
    assert!(content.contains("Line 2"));
    assert!(content.contains("Line 3"));
}

#[test]
fn test_paste_special_characters() {
    let mut term = Terminal::new(80, 24);

    // Paste content with special characters
    term.paste("Tab:\tNewline:\nCarriage:\r");

    // Content should be processed correctly
    let content = term.content();
    assert!(content.contains("Tab:"));
    assert!(content.contains("Newline:"));
    assert!(content.contains("Carriage:"));
}

// Kitty Keyboard Protocol tests
#[test]
fn test_kitty_keyboard_query() {
    let mut term = Terminal::new(80, 24);

    // Query keyboard capabilities (should return 0 initially)
    term.process(b"\x1b[?u");
    assert_eq!(term.drain_responses(), b"\x1b[?0u");
}

#[test]
fn test_kitty_keyboard_set_mode() {
    let mut term = Terminal::new(80, 24);

    // Set keyboard mode with flags 1 (disambiguate)
    term.process(b"\x1b[=1;1u");
    assert_eq!(term.keyboard_flags(), 1);

    // Query should return the set flags
    term.process(b"\x1b[?u");
    assert_eq!(term.drain_responses(), b"\x1b[?1u");

    // Set different flags (3 = disambiguate + report events)
    term.process(b"\x1b[=3;1u");
    assert_eq!(term.keyboard_flags(), 3);

    // Unset (mode 0)
    term.process(b"\x1b[=0;0u");
    assert_eq!(term.keyboard_flags(), 0);
}

#[test]
fn test_kitty_keyboard_push_pop() {
    let mut term = Terminal::new(80, 24);

    // Set initial flags
    term.process(b"\x1b[=1;1u");
    assert_eq!(term.keyboard_flags(), 1);

    // Push new flags to stack
    term.process(b"\x1b[>3u");
    assert_eq!(term.keyboard_flags(), 3);

    // Push another set
    term.process(b"\x1b[>7u");
    assert_eq!(term.keyboard_flags(), 7);

    // Pop once
    term.process(b"\x1b[<1u");
    assert_eq!(term.keyboard_flags(), 3);

    // Pop again
    term.process(b"\x1b[<1u");
    assert_eq!(term.keyboard_flags(), 1);

    // A pop that finds the stack empty resets all flags, as kitty does
    term.process(b"\x1b[<1u");
    assert_eq!(term.keyboard_flags(), 0);
}

/// `CSI < u` without a count pops one entry: a program that pushes `CSI > 11 u`
/// and pops with a bare `CSI < u` on exit must not leave its flags on.
#[test]
fn test_kitty_keyboard_pop_without_a_count_pops_one() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[>11u");
    assert_eq!(term.keyboard_flags(), 11);
    term.process(b"\x1b[<u");
    assert_eq!(term.keyboard_flags(), 0);

    term.process(b"\x1b[>3u\x1b[>7u");
    term.process(b"\x1b[<0u");
    assert_eq!(term.keyboard_flags(), 3, "a count of 0 pops one as well");
}

#[test]
fn test_kitty_keyboard_pop_multiple() {
    let mut term = Terminal::new(80, 24);

    // Set initial flags
    term.process(b"\x1b[=1;1u");

    // Push multiple values
    term.process(b"\x1b[>3u");
    term.process(b"\x1b[>7u");
    term.process(b"\x1b[>15u");
    assert_eq!(term.keyboard_flags(), 15);

    // Pop 2 at once
    term.process(b"\x1b[<2u");
    assert_eq!(term.keyboard_flags(), 3);
}

#[test]
fn test_kitty_keyboard_report_mode() {
    let mut term = Terminal::new(80, 24);

    // Set flags
    term.process(b"\x1b[=5;1u");
    assert_eq!(term.keyboard_flags(), 5);

    // Use mode 3 to report current flags
    term.process(b"\x1b[=0;3u");
    assert_eq!(term.drain_responses(), b"\x1b[?5u");
}

#[test]
fn test_kitty_keyboard_alternate_screen_stacks() {
    let mut term = Terminal::new(80, 24);

    // Set flags on main screen
    term.process(b"\x1b[=1;1u");
    term.process(b"\x1b[>3u");
    assert_eq!(term.keyboard_flags(), 3);

    // Switch to alternate screen
    term.process(b"\x1b[?1049h");
    assert!(term.is_alt_screen_active());

    // Push should use alternate stack
    term.process(b"\x1b[>7u");
    assert_eq!(term.keyboard_flags(), 7);

    // Pop from alternate stack
    term.process(b"\x1b[<1u");
    assert_eq!(term.keyboard_flags(), 0);

    // Switch back to main screen
    term.process(b"\x1b[?1049l");
    assert!(!term.is_alt_screen_active());

    // Pop from main stack
    term.process(b"\x1b[<1u");
    assert_eq!(term.keyboard_flags(), 1);
}

#[test]
fn test_kitty_keyboard_reset() {
    let mut term = Terminal::new(80, 24);

    // Set flags
    term.process(b"\x1b[=15;1u");
    assert_eq!(term.keyboard_flags(), 15);

    // Reset terminal
    term.reset();

    // Flags should be reset to 0
    assert_eq!(term.keyboard_flags(), 0);
}

#[test]
fn test_title_stack_is_bounded() {
    for push in ["\x1b[22;2t", "\x1b]21\x1b\\", "\x1b]21;pushed\x1b\\"] {
        let mut term = Terminal::new(80, 24);
        term.process(push.repeat(100_000).as_bytes());
        assert_eq!(term.title_state.title_stack.len(), 10, "{push:?}");
    }
    // The newest entry pops first, and the oldest ones are gone.
    let mut term = Terminal::new(80, 24);
    for i in 0..15 {
        term.process(format!("\x1b]21;{i}\x1b\\").as_bytes());
    }
    for want in (5..15).rev() {
        term.process(b"\x1b[23t");
        assert_eq!(term.title(), want.to_string());
    }
    term.process(b"\x1b[23t");
    assert_eq!(term.title(), "5");
}

#[test]
fn test_keyboard_stack_is_bounded() {
    let mut term = Terminal::new(80, 24);
    term.process("\x1b[>1u".repeat(100_000).as_bytes());
    assert_eq!(term.keyboard_stack().len(), 4096);
    for _ in 0..100_000 {
        term.push_keyboard_flags(2);
    }
    term.push_keyboard_flags(3);
    assert_eq!(term.keyboard_stack().len(), 4096);
    term.pop_keyboard_flags(1);
    assert_eq!(term.keyboard_flags(), 2);
}

#[test]
fn test_leaving_the_alternate_screen_brings_back_the_main_keyboard_state() {
    for mode in [47, 1047, 1049] {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[=1u\x1b[>2u");
        term.process(format!("\x1b[?{mode}h").as_bytes());
        assert_eq!(term.keyboard_flags(), 0, "mode {mode}");
        assert!(term.keyboard_stack().is_empty(), "mode {mode}");
        // A full-screen program that ends without its pop.
        term.process(b"\x1b[>5u\x1b[>7u");
        term.poll_events();
        term.process(format!("\x1b[?{mode}l").as_bytes());
        assert_eq!(term.keyboard_flags(), 2, "mode {mode}");
        assert_eq!(term.keyboard_stack(), [1], "mode {mode}");
        // The flags stay on, so nothing turned off.
        let events = term.poll_events();
        assert!(
            !events.iter().any(|e| matches!(
                e,
                TerminalEvent::ModeChanged(name, false) if name == "keyboard_protocol"
            )),
            "mode {mode}: {events:?}"
        );
        // The dropped alternate stack does not come back.
        term.process(format!("\x1b[?{mode}h").as_bytes());
        assert_eq!(term.keyboard_flags(), 0, "mode {mode}");
        assert!(term.keyboard_stack().is_empty(), "mode {mode}");
    }

    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[>1u\x1b[?1049h\x1b[>5u\x1bc");
    assert_eq!(term.keyboard_flags(), 0);
    term.process(b"\x1b[?1049h\x1b[?1049l");
    assert_eq!(term.keyboard_flags(), 0);
    assert!(term.keyboard_stack().is_empty());
}

/// The `ModeChanged` events one feed raises.
fn mode_events(term: &mut Terminal, input: &str) -> Vec<(String, bool)> {
    term.process(input.as_bytes());
    term.poll_events()
        .into_iter()
        .filter_map(|event| match event {
            crate::terminal::TerminalEvent::ModeChanged(name, on) => Some((name, on)),
            _ => None,
        })
        .collect()
}

/// Turning the Kitty protocol or modifyOtherKeys on or off raises one event.
/// A change between two non-zero values and a repeated sequence raise none.
#[test]
fn keyboard_protocol_and_modify_other_keys_raise_mode_changed() {
    let kitty = |on| vec![("keyboard_protocol".to_string(), on)];
    let keys = |on| vec![("modify_other_keys".to_string(), on)];
    let mut term = Terminal::new(80, 24);
    for (input, expected) in [
        ("\x1b[>1u", kitty(true)),
        ("\x1b[>3u", vec![]),
        ("\x1b[<u", vec![]),
        ("\x1b[<u", kitty(false)),
        ("\x1b[=5u", kitty(true)),
        ("\x1b[=5u", vec![]),
        ("\x1b[=2;2u", vec![]),
        ("\x1b[=0u", kitty(false)),
        ("\x1b[?u", vec![]),
        ("\x1b[>4;0m", vec![]),
        ("\x1b[>4;2m", keys(true)),
        ("\x1b[>4;1m", vec![]),
        ("\x1b[?4m", vec![]),
        ("\x1b[>4;0m", keys(false)),
        ("\x1b[1m", vec![]),
    ] {
        assert_eq!(mode_events(&mut term, input), expected, "{input:?}");
    }
}

/// The Kitty specification: a pop that empties the stack resets all flags,
/// also flags set with `CSI = u`. It raises one `off` event.
#[test]
fn a_pop_past_the_keyboard_stack_resets_the_flags() {
    for screen in ["", "\x1b[?1049h"] {
        for (set, pop) in [("\x1b[=3u", "\x1b[<u"), ("\x1b[=5u\x1b[>3u", "\x1b[<9u")] {
            let mut term = Terminal::new(80, 24);
            term.process(format!("{screen}{set}").as_bytes());
            term.poll_events();
            assert_eq!(
                mode_events(&mut term, pop),
                [("keyboard_protocol".to_string(), false)],
                "{screen:?} {set:?}"
            );
            assert_eq!(term.keyboard_flags(), 0, "{screen:?} {set:?}");
        }
        let mut term = Terminal::new(80, 24);
        term.process(format!("{screen}\x1b[=3u").as_bytes());
        term.pop_keyboard_flags(1);
        assert_eq!(term.keyboard_flags(), 0, "{screen:?}");
    }
}
