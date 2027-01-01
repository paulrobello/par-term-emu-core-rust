use crate::color::{Color, NamedColor};
use crate::cursor::CursorStyle;
use crate::mouse::{MouseEncoding, MouseMode};
use crate::terminal::{Terminal, TerminalEvent};

#[test]
fn erase_display_clears_wrapped_line_metadata() {
    let mut term = Terminal::new(10, 8);
    term.process(b"0123456789wrapped");
    assert!(term.active_grid().is_line_wrapped(0));

    term.process(b"\x1b[2J");
    term.process(b"\x1b[6;1HMARKER");

    assert_eq!(term.cursor.row, 5);
    assert!(!term.active_grid().is_line_wrapped(0));
    assert_eq!(term.content().lines().nth(5), Some("MARKER"));
}

// ========== Cursor Movement Tests ==========

#[test]
fn test_cursor_up() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;10H"); // Move to (10,10)

    term.process(b"\x1b[5A"); // Move up 5
    assert_eq!(term.cursor.row, 4); // 10-1-5 = 4 (0-indexed)

    term.process(b"\x1b[A"); // Default (1)
    assert_eq!(term.cursor.row, 3);

    term.process(b"\x1b[0A"); // 0 treated as 1
    assert_eq!(term.cursor.row, 2);
}

#[test]
fn test_cursor_down() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[5;10H"); // Move to (10,5)

    term.process(b"\x1b[3B"); // Move down 3
    assert_eq!(term.cursor.row, 7); // 5-1+3 = 7 (0-indexed)

    // Test bounds
    term.process(b"\x1b[100B");
    assert_eq!(term.cursor.row, 23); // Last row (0-indexed)
}

#[test]
fn test_cursor_forward() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;10H");

    term.process(b"\x1b[5C"); // Move right 5
    assert_eq!(term.cursor.col, 14); // 10-1+5 = 14 (0-indexed)

    // Test bounds
    term.process(b"\x1b[100C");
    assert_eq!(term.cursor.col, 79); // Last column
}

#[test]
fn test_cursor_back() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;20H");

    term.process(b"\x1b[10D"); // Move left 10
    assert_eq!(term.cursor.col, 9); // 20-1-10 = 9 (0-indexed)

    // Test bounds
    term.process(b"\x1b[100D");
    assert_eq!(term.cursor.col, 0); // First column
}

#[test]
fn test_cursor_position() {
    let mut term = Terminal::new(80, 24);

    // CUP - Cursor Position (1-indexed)
    term.process(b"\x1b[10;20H");
    assert_eq!(term.cursor.row, 9); // 0-indexed
    assert_eq!(term.cursor.col, 19);

    // Default position (1,1)
    term.process(b"\x1b[H");
    assert_eq!(term.cursor.row, 0);
    assert_eq!(term.cursor.col, 0);

    // HVP (same as CUP)
    term.process(b"\x1b[5;10f");
    assert_eq!(term.cursor.row, 4);
    assert_eq!(term.cursor.col, 9);
}

#[test]
fn test_cursor_horizontal_absolute() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;10H");

    // CHA - Move to column 30 (1-indexed)
    term.process(b"\x1b[30G");
    assert_eq!(term.cursor.col, 29); // 0-indexed
    assert_eq!(term.cursor.row, 9); // Row unchanged
}

#[test]
fn test_cursor_vertical_absolute() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;10H");

    // VPA - Move to row 15 (1-indexed)
    term.process(b"\x1b[15d");
    assert_eq!(term.cursor.row, 14); // 0-indexed
    assert_eq!(term.cursor.col, 9); // Column unchanged
}

#[test]
fn test_cursor_next_prev_line() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[10;20H");

    // CNL - Cursor next line (move down and to column 0)
    term.process(b"\x1b[3E");
    assert_eq!(term.cursor.row, 12); // 10-1+3 = 12
    assert_eq!(term.cursor.col, 0);

    // CPL - Cursor previous line (move up and to column 0)
    term.process(b"\x1b[5F");
    assert_eq!(term.cursor.row, 7); // 12-5 = 7
    assert_eq!(term.cursor.col, 0);
}

// ========== SGR Attribute Tests ==========

#[test]
fn test_sgr_reset() {
    let mut term = Terminal::new(80, 24);

    // Set some attributes
    term.process(b"\x1b[1;31;42m"); // Bold, red fg, green bg

    // Reset all
    term.process(b"\x1b[0m");
    assert!(!term.attrs.flags.bold());
}

#[test]
fn test_sgr_bold_dim_italic() {
    let mut term = Terminal::new(80, 24);

    // Bold
    term.process(b"\x1b[1m");
    assert!(term.attrs.flags.bold());

    // Dim
    term.process(b"\x1b[2m");
    assert!(term.attrs.flags.dim());

    // Italic
    term.process(b"\x1b[3m");
    assert!(term.attrs.flags.italic());

    // Reset bold/dim
    term.process(b"\x1b[22m");
    assert!(!term.attrs.flags.bold());
    assert!(!term.attrs.flags.dim());

    // Reset italic
    term.process(b"\x1b[23m");
    assert!(!term.attrs.flags.italic());
}

#[test]
fn test_sgr_underline() {
    let mut term = Terminal::new(80, 24);

    // Underline
    term.process(b"\x1b[4m");
    assert!(term.attrs.flags.underline());

    // No underline
    term.process(b"\x1b[24m");
    assert!(!term.attrs.flags.underline());
}

#[test]
fn test_sgr_other_attributes() {
    let mut term = Terminal::new(80, 24);

    // Blink
    term.process(b"\x1b[5m");
    assert!(term.attrs.flags.blink());
    term.process(b"\x1b[25m");
    assert!(!term.attrs.flags.blink());

    // Reverse
    term.process(b"\x1b[7m");
    assert!(term.attrs.flags.reverse());
    term.process(b"\x1b[27m");
    assert!(!term.attrs.flags.reverse());

    // Hidden
    term.process(b"\x1b[8m");
    assert!(term.attrs.flags.hidden());
    term.process(b"\x1b[28m");
    assert!(!term.attrs.flags.hidden());

    // Strikethrough
    term.process(b"\x1b[9m");
    assert!(term.attrs.flags.strikethrough());
    term.process(b"\x1b[29m");
    assert!(!term.attrs.flags.strikethrough());
}

#[test]
fn test_sgr_basic_colors() {
    let mut term = Terminal::new(80, 24);

    // Foreground colors (30-37)
    term.process(b"\x1b[31m"); // Red
    assert_eq!(term.attrs.fg, Color::Named(NamedColor::Red));

    term.process(b"\x1b[34m"); // Blue
    assert_eq!(term.attrs.fg, Color::Named(NamedColor::Blue));

    // Background colors (40-47)
    term.process(b"\x1b[42m"); // Green
    assert_eq!(term.attrs.bg, Color::Named(NamedColor::Green));

    // Bright colors (90-97)
    term.process(b"\x1b[91m"); // Bright red
    assert_eq!(term.attrs.fg, Color::Named(NamedColor::BrightRed));

    // Reset to defaults
    term.process(b"\x1b[39m");
    assert_eq!(term.attrs.fg, term.theme.default_fg);
    term.process(b"\x1b[49m");
    assert_eq!(term.attrs.bg, term.theme.default_bg);
}

#[test]
fn test_sgr_rgb_colors() {
    let mut term = Terminal::new(80, 24);

    // Foreground RGB (38;2;r;g;b)
    term.process(b"\x1b[38;2;255;128;64m");
    assert_eq!(term.attrs.fg, Color::Rgb(255, 128, 64));

    // Background RGB (48;2;r;g;b)
    term.process(b"\x1b[48;2;10;20;30m");
    assert_eq!(term.attrs.bg, Color::Rgb(10, 20, 30));
}

#[test]
fn test_sgr_256_colors() {
    let mut term = Terminal::new(80, 24);

    // Foreground 256 color (38;5;idx)
    term.process(b"\x1b[38;5;123m");
    assert_eq!(term.attrs.fg, Color::from_ansi_code(123));

    // Background 256 color (48;5;idx)
    term.process(b"\x1b[48;5;200m");
    assert_eq!(term.attrs.bg, Color::from_ansi_code(200));
}

// ========== Mode Tests ==========

#[test]
fn test_private_mode_cursor_visibility() {
    let mut term = Terminal::new(80, 24);

    // Show cursor
    term.process(b"\x1b[?25h");
    assert!(term.cursor.visible);

    // Hide cursor
    term.process(b"\x1b[?25l");
    assert!(!term.cursor.visible);
}

#[test]
fn test_private_mode_application_cursor() {
    let mut term = Terminal::new(80, 24);

    // Enable application cursor
    term.process(b"\x1b[?1h");
    assert!(term.modes.application_cursor);

    // Disable
    term.process(b"\x1b[?1l");
    assert!(!term.modes.application_cursor);
}

#[test]
fn test_private_mode_autowrap() {
    let mut term = Terminal::new(80, 24);

    // Disable autowrap
    term.process(b"\x1b[?7l");
    assert!(!term.modes.auto_wrap);

    // Enable autowrap
    term.process(b"\x1b[?7h");
    assert!(term.modes.auto_wrap);
}

#[test]
fn test_private_mode_alt_screen() {
    let mut term = Terminal::new(80, 24);

    // Switch to alternate screen
    term.process(b"\x1b[?1049h");
    assert!(term.alt_screen_active);

    // Switch back to primary
    term.process(b"\x1b[?1049l");
    assert!(!term.alt_screen_active);
}

#[test]
fn test_private_mode_47_alt_screen() {
    let mut term = Terminal::new(80, 24);
    term.process(b"primary");

    // Mode 47: switch to alt screen, no clear, no cursor save
    term.process(b"\x1b[?47h");
    assert!(term.alt_screen_active);
    term.process(b"\x1b[Halt47");

    // Switch back; primary content intact
    term.process(b"\x1b[?47l");
    assert!(!term.alt_screen_active);
    assert_eq!(term.grid.row(0).unwrap()[0].c, 'p');
    assert_eq!(term.grid.row(0).unwrap()[6].c, 'y');

    // Re-enter via 47: no clear on entry or exit, alt content survives
    term.process(b"\x1b[?47h");
    assert!(term.alt_screen_active);
    assert_eq!(term.alt_grid.row(0).unwrap()[0].c, 'a');
    assert_eq!(term.alt_grid.row(0).unwrap()[4].c, '7');
}

#[test]
fn test_private_mode_1047_clear_on_exit() {
    let mut term = Terminal::new(80, 24);
    term.process(b"primary");

    term.process(b"\x1b[?1047h");
    assert!(term.alt_screen_active);
    term.process(b"alt1047");

    // Leaving 1047 clears the alternate screen before switching back
    term.process(b"\x1b[?1047l");
    assert!(!term.alt_screen_active);
    assert_eq!(term.grid.row(0).unwrap()[0].c, 'p');

    // Re-enter via 47 (no clear on entry): alt screen must be blank
    term.process(b"\x1b[?47h");
    assert!(term.alt_screen_active);
    assert_eq!(term.alt_grid.row(0).unwrap()[0].c, ' ');
    assert_eq!(term.alt_grid.row(0).unwrap()[4].c, ' ');
}

#[test]
fn test_private_mode_1047_clear_on_entry() {
    let mut term = Terminal::new(80, 24);

    // Leave content on the alt screen via 47 (which does not clear)
    term.process(b"\x1b[?47h");
    term.process(b"leftover");
    term.process(b"\x1b[?47l");

    // 1047 clears the alternate screen before entering
    term.process(b"\x1b[?1047h");
    assert!(term.alt_screen_active);
    assert_eq!(term.alt_grid.row(0).unwrap()[0].c, ' ');
}

#[test]
fn test_private_mode_1048_cursor_round_trip() {
    let mut term = Terminal::new(80, 24);

    // 1048 set saves the cursor (DECSC), no screen switch
    term.process(b"\x1b[5;5H");
    term.process(b"\x1b[?1048h");
    assert!(!term.alt_screen_active);

    term.process(b"\x1b[10;10H");
    term.process(b"\x1b[?1048l");
    assert_eq!((term.cursor.col, term.cursor.row), (4, 4));
    assert!(!term.alt_screen_active);
}

#[test]
fn test_mode_47_no_nesting_with_1049() {
    let mut term = Terminal::new(80, 24);
    term.process(b"primary");

    // Enter alt via 1049, write, then 47h must be a no-op (already alt)
    term.process(b"\x1b[?1049h\x1b[H");
    term.process(b"alt");
    term.process(b"\x1b[?47h");
    assert!(term.alt_screen_active);
    assert_eq!(term.alt_grid.row(0).unwrap()[0].c, 'a');

    // 1049 reset restores the primary screen
    term.process(b"\x1b[?1049l");
    assert!(!term.alt_screen_active);
    assert_eq!(term.grid.row(0).unwrap()[0].c, 'p');
}

#[test]
fn test_private_mode_mouse() {
    let mut term = Terminal::new(80, 24);

    // Normal mouse tracking
    term.process(b"\x1b[?1000h");
    assert!(matches!(term.modes.mouse_mode, MouseMode::Normal));

    // Button event mode
    term.process(b"\x1b[?1002h");
    assert!(matches!(term.modes.mouse_mode, MouseMode::ButtonEvent));

    // Any event mode
    term.process(b"\x1b[?1003h");
    assert!(matches!(term.modes.mouse_mode, MouseMode::AnyEvent));

    // Disable
    term.process(b"\x1b[?1000l");
    assert!(matches!(term.modes.mouse_mode, MouseMode::Off));
}

#[test]
fn test_private_mode_mouse_encoding() {
    let mut term = Terminal::new(80, 24);

    // SGR mouse
    term.process(b"\x1b[?1006h");
    assert!(matches!(term.modes.mouse_encoding, MouseEncoding::Sgr));

    // UTF-8 mouse
    term.process(b"\x1b[?1005h");
    assert!(matches!(term.modes.mouse_encoding, MouseEncoding::Utf8));

    // URXVT mouse
    term.process(b"\x1b[?1015h");
    assert!(matches!(term.modes.mouse_encoding, MouseEncoding::Urxvt));

    // Reset to default
    term.process(b"\x1b[?1006l");
    assert!(matches!(term.modes.mouse_encoding, MouseEncoding::Default));
}

#[test]
fn test_private_mode_bracketed_paste() {
    let mut term = Terminal::new(80, 24);

    // Enable bracketed paste
    term.process(b"\x1b[?2004h");
    assert!(term.modes.bracketed_paste);

    // Disable
    term.process(b"\x1b[?2004l");
    assert!(!term.modes.bracketed_paste);
}

// ========== Device Response Tests ==========

#[test]
fn test_device_status_report() {
    let mut term = Terminal::new(80, 24);

    // DSR 5 - Operating status
    term.process(b"\x1b[5n");
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b[0n");

    // DSR 6 - Cursor position report
    term.process(b"\x1b[10;20H");
    term.process(b"\x1b[6n");
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b[10;20R"); // 1-indexed
}

/// IMP-006: DECXCPR (`CSI ? 6 n`) answers with the '?' prefix and the
/// page field — `CSI ? Pl ; Pc ; Pp R` — the shape DECXCPR waiters parse
/// for; the plain CPR shape (no '?', no page) can stall them. With DECOM
/// set both CPR forms report the row relative to the scroll region top.
#[test]
fn decxcpr_answers_with_the_private_prefix_and_page_field() {
    let mut term = Terminal::new(80, 24);

    // The card's query: DECOM on, scroll region 5;10, cursor home.
    term.process(b"\x1b[?6h\x1b[5;10r\x1b[H\x1b[?6n");
    assert_eq!(
        term.drain_responses(),
        b"\x1b[?1;1;1R",
        "DECXCPR answers CSI ? row ; col ; page R, origin-relative under DECOM"
    );

    // The same state through the plain arm keeps its shape, origin-relative.
    term.process(b"\x1b[?6n\x1b[6n");
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b[?1;1;1R\x1b[1;1R");

    // Outside origin mode the row is absolute again (DECOM off homes the
    // cursor, so park it explicitly).
    term.process(b"\x1b[?6l\x1b[10;20H\x1b[?6n");
    assert_eq!(term.drain_responses(), b"\x1b[?10;20;1R");
}

#[test]
fn test_device_attributes() {
    let mut term = Terminal::new(80, 24);

    // Primary DA - should include parameter 52 for OSC 52 clipboard
    term.process(b"\x1b[c");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(response_str.starts_with("\x1b[?"));
    assert!(
        response_str.contains(";52"),
        "DA1 should advertise OSC 52 clipboard (param 52)"
    );

    // Secondary DA
    term.process(b"\x1b[>c");
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b[>82;10000;0c");
}

#[test]
fn test_xtversion() {
    let mut term = Terminal::new(80, 24);

    // XTVERSION: CSI > q
    term.process(b"\x1b[>q");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.starts_with("\x1bP>|par-term("),
        "XTVERSION should respond with par-term version"
    );
    assert!(
        response_str.ends_with(")\x1b\\"),
        "XTVERSION should end with ST"
    );
}

// ========== Scroll Region and Tab Tests ==========

#[test]
fn test_scroll_region() {
    let mut term = Terminal::new(80, 24);

    // Set scroll region rows 6-16 (1-indexed)
    term.process(b"\x1b[6;16r");
    assert_eq!(term.margins.scroll_region_top, 5); // 0-indexed
    assert_eq!(term.margins.scroll_region_bottom, 15);

    // Reset to full screen
    term.process(b"\x1b[r");
    assert_eq!(term.margins.scroll_region_top, 0);
    assert_eq!(term.margins.scroll_region_bottom, 23);
}

#[test]
fn test_tab_stops() {
    let mut term = Terminal::new(80, 24);

    // Set a tab stop
    term.process(b"\x1b[1;20H");
    term.process(b"\x1bH"); // HTS (ESC H)
    assert!(term.tab_stops[19]); // 0-indexed

    // Clear tab at current position
    term.process(b"\x1b[g"); // or \x1b[0g
    assert!(!term.tab_stops[19]);

    // Clear all tabs
    term.process(b"\x1b[3g");
    assert!(!term.tab_stops.iter().any(|&x| x));
}

// ========== Cursor Style Tests ==========

#[test]
fn test_cursor_style() {
    let mut term = Terminal::new(80, 24);

    // Blinking block
    term.process(b"\x1b[1 q");
    assert_eq!(term.cursor.style, CursorStyle::BlinkingBlock);

    // Steady block
    term.process(b"\x1b[2 q");
    assert_eq!(term.cursor.style, CursorStyle::SteadyBlock);

    // Blinking underline
    term.process(b"\x1b[3 q");
    assert_eq!(term.cursor.style, CursorStyle::BlinkingUnderline);

    // Steady underline
    term.process(b"\x1b[4 q");
    assert_eq!(term.cursor.style, CursorStyle::SteadyUnderline);

    // Blinking bar
    term.process(b"\x1b[5 q");
    assert_eq!(term.cursor.style, CursorStyle::BlinkingBar);

    // Steady bar
    term.process(b"\x1b[6 q");
    assert_eq!(term.cursor.style, CursorStyle::SteadyBar);
}

// ========== Save/Restore Cursor Tests ==========

#[test]
fn test_save_restore_cursor_ansi() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b[10;15H");
    term.process(b"\x1b[31m"); // Red fg

    // Save cursor (ANSI.SYS style)
    term.process(b"\x1b[s");

    // Move and change
    term.process(b"\x1b[20;5H");
    term.process(b"\x1b[32m");

    // Restore cursor
    term.process(b"\x1b[u");
    assert_eq!(term.cursor.col, 14); // 0-indexed
    assert_eq!(term.cursor.row, 9);
}

// ========== XTWINOPS Tests ==========

#[test]
fn test_xtwinops_report_size() {
    let mut term = Terminal::new(80, 24);

    // Report text area size (CSI 18 t)
    term.process(b"\x1b[18t");
    let response = term.drain_responses();
    assert_eq!(response, b"\x1b[8;24;80t");
}

#[test]
fn test_xtwinops_title_stack() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b]0;Original\x1b\\");

    // Save title (CSI 22 t)
    term.process(b"\x1b[22t");

    term.process(b"\x1b]0;New\x1b\\");

    // Restore title (CSI 23 t)
    term.process(b"\x1b[23t");
    assert_eq!(term.title(), "Original");
}

// ========== Insert Mode Tests ==========

#[test]
fn test_insert_mode() {
    let mut term = Terminal::new(80, 24);

    // Enable insert mode (IRM)
    term.process(b"\x1b[4h");
    assert!(term.modes.insert_mode);

    // Disable insert mode
    term.process(b"\x1b[4l");
    assert!(!term.modes.insert_mode);
}

// ========== Mode Changed Event Tests ==========

/// Helper: drain events and find ModeChanged events matching a mode name
fn find_mode_events(term: &mut Terminal, mode: &str) -> Vec<(String, bool)> {
    term.poll_events()
        .into_iter()
        .filter_map(|e| match e {
            TerminalEvent::ModeChanged(m, enabled) if m == mode => Some((m, enabled)),
            _ => None,
        })
        .collect()
}

#[test]
fn test_mode_changed_event_mouse_normal() {
    let mut term = Terminal::new(80, 24);
    term.poll_events(); // Clear any initial events

    // Enable normal mouse tracking
    term.process(b"\x1b[?1000h");
    let events = find_mode_events(&mut term, "mouse_normal");
    assert_eq!(events.len(), 1);
    assert!(events[0].1); // enabled = true

    // Disable mouse tracking
    term.process(b"\x1b[?1000l");
    let events = find_mode_events(&mut term, "mouse_normal");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1); // enabled = false
}

#[test]
fn test_mode_changed_event_mouse_button_event() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?1002h");
    let events = find_mode_events(&mut term, "mouse_button_event");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?1002l");
    let events = find_mode_events(&mut term, "mouse_button_event");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_mouse_any_event() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?1003h");
    let events = find_mode_events(&mut term, "mouse_any_event");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?1003l");
    let events = find_mode_events(&mut term, "mouse_any_event");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_mouse_encoding() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    // Enable SGR encoding
    term.process(b"\x1b[?1006h");
    let events = find_mode_events(&mut term, "mouse_sgr");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    // Disable SGR encoding
    term.process(b"\x1b[?1006l");
    let events = find_mode_events(&mut term, "mouse_sgr");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_bracketed_paste() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?2004h");
    let events = find_mode_events(&mut term, "bracketed_paste");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?2004l");
    let events = find_mode_events(&mut term, "bracketed_paste");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_application_cursor() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?1h");
    let events = find_mode_events(&mut term, "application_cursor");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?1l");
    let events = find_mode_events(&mut term, "application_cursor");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_focus_tracking() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?1004h");
    let events = find_mode_events(&mut term, "focus_tracking");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?1004l");
    let events = find_mode_events(&mut term, "focus_tracking");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_cursor_visible() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    // Hide cursor
    term.process(b"\x1b[?25l");
    let events = find_mode_events(&mut term, "cursor_visible");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);

    // Show cursor
    term.process(b"\x1b[?25h");
    let events = find_mode_events(&mut term, "cursor_visible");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);
}

#[test]
fn test_mode_changed_event_alternate_screen() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    // Enter alt screen
    term.process(b"\x1b[?1049h");
    let events = find_mode_events(&mut term, "alternate_screen");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    // Leave alt screen
    term.process(b"\x1b[?1049l");
    let events = find_mode_events(&mut term, "alternate_screen");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_origin_mode() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[?6h");
    let events = find_mode_events(&mut term, "origin_mode");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[?6l");
    let events = find_mode_events(&mut term, "origin_mode");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_event_auto_wrap() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    // Disable auto-wrap (default is on)
    term.process(b"\x1b[?7l");
    let events = find_mode_events(&mut term, "auto_wrap");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);

    // Re-enable auto-wrap
    term.process(b"\x1b[?7h");
    let events = find_mode_events(&mut term, "auto_wrap");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);
}

#[test]
fn test_mode_changed_event_insert_mode() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    term.process(b"\x1b[4h");
    let events = find_mode_events(&mut term, "insert_mode");
    assert_eq!(events.len(), 1);
    assert!(events[0].1);

    term.process(b"\x1b[4l");
    let events = find_mode_events(&mut term, "insert_mode");
    assert_eq!(events.len(), 1);
    assert!(!events[0].1);
}

#[test]
fn test_mode_changed_no_event_when_mouse_already_off() {
    let mut term = Terminal::new(80, 24);
    term.poll_events();

    // Mouse is already off, resetting should not emit an event
    term.process(b"\x1b[?1000l");
    let all_events: Vec<_> = term
        .poll_events()
        .into_iter()
        .filter(|e| matches!(e, TerminalEvent::ModeChanged(..)))
        .collect();
    assert!(all_events.is_empty());
}

// ─── DECRQM (Request Mode) ─────────────────────────────────────────────────

#[test]
fn test_decrqm_application_cursor_off_by_default() {
    let mut term = Terminal::new(80, 24);
    // Query DEC private mode 1 (application cursor) — should be reset (status=2)
    term.process(b"\x1b[?1$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("$y"),
        "DECRQM response should contain $y, got: {:?}",
        response_str
    );
    assert!(
        response_str.contains(";2"),
        "application cursor should be reset by default, got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_application_cursor_after_setting() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?1h"); // enable application cursor
    term.process(b"\x1b[?1$p"); // query
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains(";1"),
        "application cursor should be set (status=1), got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_auto_wrap_on_by_default() {
    let mut term = Terminal::new(80, 24);
    // Auto-wrap (mode 7) is on by default
    term.process(b"\x1b[?7$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains(";1"),
        "auto-wrap should be set by default (status=1), got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_unrecognized_mode_returns_zero() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?9999$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains(";0"),
        "unrecognized mode should return status 0, got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_ansi_insert_mode_off_by_default() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("$y"),
        "DECRQM ANSI response should contain $y, got: {:?}",
        response_str
    );
    assert!(
        response_str.contains(";2"),
        "insert mode should be reset by default, got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_alt_screen_after_enable() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?1049h"); // enable alt screen
    term.process(b"\x1b[?1049$p"); // query
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains(";1"),
        "alt screen should be set after enable, got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_legacy_alt_screen_modes() {
    let mut term = Terminal::new(80, 24);

    // 47 reports set/reset from the alt screen state
    term.process(b"\x1b[?47$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("\x1b[?47;2$y"),
        "47 should report reset, got: {:?}",
        response_str
    );

    term.process(b"\x1b[?47h");
    term.process(b"\x1b[?1047$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("\x1b[?1047;1$y"),
        "1047 should report set while alt active, got: {:?}",
        response_str
    );

    term.process(b"\x1b[?47l");
    term.process(b"\x1b[?47$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("\x1b[?47;2$y"),
        "47 should report reset after leaving alt, got: {:?}",
        response_str
    );
}

#[test]
fn test_decrqm_mode_1048_saved_cursor() {
    let mut term = Terminal::new(80, 24);

    term.process(b"\x1b[?1048$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("\x1b[?1048;2$y"),
        "1048 should report reset with no saved cursor, got: {:?}",
        response_str
    );

    term.process(b"\x1b[?1048h");
    term.process(b"\x1b[?1048$p");
    let response = term.drain_responses();
    let response_str = std::str::from_utf8(&response).unwrap();
    assert!(
        response_str.contains("\x1b[?1048;1$y"),
        "1048 should report set with a saved cursor, got: {:?}",
        response_str
    );
}

// ─── DECSLRM (Set Left-Right Margins) ─────────────────────────────────────

#[test]
fn test_decslrm_sets_margins_when_declrmm_enabled() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?69h"); // enable DECLRMM
    term.process(b"\x1b[10;70s"); // set left=10, right=70 (1-indexed)
    assert_eq!(
        term.margins.left_margin, 9,
        "left margin should be 9 (0-indexed)"
    );
    assert_eq!(
        term.margins.right_margin, 69,
        "right margin should be 69 (0-indexed)"
    );
}

#[test]
fn test_decslrm_ignored_when_declrmm_disabled() {
    let mut term = Terminal::new(80, 24);
    // DECLRMM is off by default; CSI s without params or without DECLRMM = cursor save
    term.process(b"\x1b[5;10H");
    term.process(b"\x1b[s"); // save cursor (not DECSLRM since DECLRMM is off and no params)
    assert_eq!(
        term.margins.left_margin, 0,
        "left margin should remain 0 without DECLRMM"
    );
    assert_eq!(
        term.margins.right_margin, 79,
        "right margin should remain 79 without DECLRMM"
    );
}

// ─── DECCRA (Copy Rectangular Area) ────────────────────────────────────────

#[test]
fn test_deccra_copies_content() {
    use crate::text_utils::cells_to_text;
    let mut term = Terminal::new(80, 24);
    // Write "ABCDE" on row 1 col 1
    term.process(b"\x1b[1;1H");
    term.process(b"ABCDE");
    // DECCRA: copy rows 1-1, cols 1-5, page 1 → dest row 5, col 1, page 1
    // Format: CSI Pt;Pl;Pb;Pr;Pp;Dt;Dl;Dp $v
    term.process(b"\x1b[1;1;1;5;1;5;1;1$v");
    let rows = term.get_row_range(4, 5); // 0-indexed row 4 = 1-indexed row 5
    let row4_text = cells_to_text(&rows[0]);
    assert!(
        row4_text.starts_with("ABCDE"),
        "DECCRA should copy 'ABCDE' to row 5, got: {:?}",
        &row4_text[..row4_text.len().min(10)]
    );
}

// ─── DECSERA (Selective Erase Rectangular Area) ────────────────────────────

#[test]
fn test_decsera_erases_unprotected_cells() {
    use crate::text_utils::cells_to_text;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[1;1H");
    term.process(b"hello");
    // DECSERA: erase rows 1-1, cols 1-5
    // Format: CSI Pt;Pl;Pb;Pr ${
    term.process(b"\x1b[1;1;1;5${");
    let rows = term.get_row_range(0, 1);
    let row0_text = cells_to_text(&rows[0]);
    let region: String = row0_text.chars().take(5).collect();
    assert!(
        region.chars().all(|c| c == ' '),
        "DECSERA should erase unprotected cells to spaces, got: {:?}",
        region
    );
}

#[test]
fn test_decsera_off_grid_or_inverted_rectangle_is_noop() {
    // Fuzz crash-e913e0eb: a left column past the grid width indexed
    // `cells[left]` out of bounds in the pair-edge pass.
    let mut term = Terminal::new(80, 24);
    term.process(b"hello");
    term.process(b"\x1b[1;400;5;5${"); // left (400) > clamped right (80)
    term.process(b"\x1b[30;1;40;5${"); // top (30) > clamped bottom (24)
    term.process(b"\x1b[5;1;2;5${"); // inverted rows
    assert!(term.content().starts_with("hello"));
}

// ─── DECSED / DECSEL (selective erase in display / line) ───────────────────

/// Screen row `row` of `term` with trailing blanks trimmed.
fn sel_row(term: &Terminal, row: usize) -> String {
    term.active_grid().row_text(row).trim_end().to_string()
}

/// Write `text` at the cursor, under DECSCA 1 when `protected`.
fn write_cells(term: &mut Terminal, text: &str, protected: bool) {
    if protected {
        term.process(b"\x1b[1\"q");
    }
    term.process(text.as_bytes());
    if protected {
        term.process(b"\x1b[0\"q");
    }
}

#[test]
fn decsel_erases_exactly_the_unprotected_cells_in_range() {
    use crate::cell::Cell;
    let cell = |term: &Terminal, col: usize| term.active_grid().get(col, 0).unwrap().clone();

    // 0: cursor to end of line. "AB" protected, "CD" not, cursor on B.
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", true);
    write_cells(&mut term, "CD", false);
    let kept = [cell(&term, 0), cell(&term, 1)];
    term.process(b"\x1b[1;2H\x1b[?K");
    assert_eq!(sel_row(&term, 0), "AB");
    let kept_after = [cell(&term, 0), cell(&term, 1)];
    assert_eq!(
        kept_after, kept,
        "protected cells keep text, colours and flags"
    );

    // 1: start of line through the cursor, on the protected C, which
    // keeps its column.
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", false);
    write_cells(&mut term, "CD", true);
    let kept: [Cell; 2] = [cell(&term, 2), cell(&term, 3)];
    term.process(b"\x1b[1;3H\x1b[?1K");
    assert_eq!(sel_row(&term, 0), "  CD");
    assert_eq!([cell(&term, 2), cell(&term, 3)], kept);

    // 2: the whole line.
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", true);
    write_cells(&mut term, "CD", false);
    let kept = [cell(&term, 0), cell(&term, 1)];
    term.process(b"\x1b[?2K");
    assert_eq!(sel_row(&term, 0), "AB");
    assert_eq!([cell(&term, 0), cell(&term, 1)], kept);
}

#[test]
fn decsed_erases_exactly_the_unprotected_cells_in_range() {
    // Row 0 "AB" protected + "CD" not, row 1 "E" protected + "F" not,
    // row 2 "GH" not.
    fn screen() -> Terminal {
        let mut term = Terminal::new(10, 3);
        write_cells(&mut term, "AB", true);
        write_cells(&mut term, "CD", false);
        term.process(b"\r\n");
        write_cells(&mut term, "E", true);
        write_cells(&mut term, "F", false);
        term.process(b"\r\n");
        write_cells(&mut term, "GH", false);
        term
    }
    let rows = |term: &Terminal| [sel_row(term, 0), sel_row(term, 1), sel_row(term, 2)];

    // 0: cursor (on B) to the end of the screen.
    let mut term = screen();
    term.process(b"\x1b[1;2H\x1b[?J");
    assert_eq!(rows(&term), ["AB", "E", ""]);

    // 1: start of the screen through the cursor (on F): the rows above
    // lose their unprotected cells too.
    let mut term = screen();
    term.process(b"\x1b[2;2H\x1b[?1J");
    assert_eq!(rows(&term), ["AB", "E", "GH"]);

    // 2: the whole screen, reported like ED 2.
    let mut term = screen();
    term.poll_events();
    term.process(b"\x1b[?2J");
    assert_eq!(rows(&term), ["AB", "E", ""]);
    assert!(term.poll_events().iter().any(|e| matches!(
        e,
        TerminalEvent::ScreenCleared {
            include_scrollback: false,
            ..
        }
    )));
}

#[test]
fn plain_ed_and_el_still_erase_protected_cells() {
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", true);
    write_cells(&mut term, "CD", false);
    term.process(b"\x1b[1;2H\x1b[K");
    assert_eq!(sel_row(&term, 0), "A");

    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", true);
    write_cells(&mut term, "CD", false);
    term.process(b"\x1b[1;2H\x1b[J");
    assert_eq!(sel_row(&term, 0), "A");
}

#[test]
fn selective_erase_fills_erased_cells_with_the_sgr_background() {
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "AB", true);
    write_cells(&mut term, "CD", false);
    let kept_bg = term.active_grid().get(0, 0).unwrap().bg();
    term.process(b"\x1b[41m\x1b[?2K");
    let grid = term.active_grid();
    assert_eq!(sel_row(&term, 0), "AB");
    assert_eq!(grid.get(0, 0).unwrap().bg(), kept_bg);
    assert_eq!(grid.get(2, 0).unwrap().bg(), Color::Named(NamedColor::Red));
    assert_eq!(grid.get(3, 0).unwrap().bg(), Color::Named(NamedColor::Red));
}

#[test]
fn selective_erase_blanks_an_orphaned_unprotected_wide_half() {
    // "A" then a wide character on columns 1-2, all unprotected.
    fn screen() -> Terminal {
        let mut term = Terminal::new(10, 3);
        term.process("A中".as_bytes());
        term
    }
    let flags = |term: &Terminal, col: usize| term.active_grid().get(col, 0).unwrap().flags;

    // DECSEL 1 through the base (cursor on column 1): the spacer outside
    // the range is blanked with it.
    let mut term = screen();
    term.process(b"\x1b[1;2H\x1b[?1K");
    assert_eq!(sel_row(&term, 0), "");
    assert!(!flags(&term, 2).wide_char_spacer());

    // DECSEL 0 from the spacer (cursor on column 2): the base outside the
    // range is blanked with it.
    let mut term = screen();
    term.process(b"\x1b[1;3H\x1b[?K");
    assert_eq!(sel_row(&term, 0), "A");
    assert!(!flags(&term, 1).wide_char());
}

#[test]
fn selective_erase_leaves_protected_wide_halves_alone() {
    // A protected wide character survives DECSEL 1 through its base.
    let mut term = Terminal::new(10, 3);
    write_cells(&mut term, "A", false);
    write_cells(&mut term, "中", true);
    let kept = [
        term.active_grid().get(1, 0).unwrap().clone(),
        term.active_grid().get(2, 0).unwrap().clone(),
    ];
    term.process(b"\x1b[1;2H\x1b[?1K");
    let grid = term.active_grid();
    assert_eq!(sel_row(&term, 0), " 中");
    assert_eq!(
        [
            grid.get(1, 0).unwrap().clone(),
            grid.get(2, 0).unwrap().clone()
        ],
        kept
    );

    // A protected spacer stays (orphaned) when its unprotected base is
    // erased, and a protected base stays when its unprotected spacer is
    // erased. DECSCA covers both halves of a wide character at once, so
    // the mixed pairs are built by hand.
    let mut term = Terminal::new(10, 3);
    term.process("A中".as_bytes());
    term.active_grid_mut().row_mut(0).unwrap()[2]
        .flags
        .set_guarded(true);
    term.process(b"\x1b[1;2H\x1b[?1K");
    let grid = term.active_grid();
    assert!(!grid.get(1, 0).unwrap().flags.wide_char());
    assert!(grid.get(2, 0).unwrap().flags.wide_char_spacer());

    let mut term = Terminal::new(10, 3);
    term.process("A中".as_bytes());
    term.active_grid_mut().row_mut(0).unwrap()[1]
        .flags
        .set_guarded(true);
    term.process(b"\x1b[1;3H\x1b[?K");
    let grid = term.active_grid();
    assert!(grid.get(1, 0).unwrap().flags.wide_char());
    assert!(!grid.get(2, 0).unwrap().flags.wide_char_spacer());
}

#[test]
fn decsed_3_still_clears_scrollback() {
    let mut term = Terminal::new(10, 3);
    for line in ["one", "two", "three", "four", "five", "six"] {
        term.process(line.as_bytes());
        term.process(b"\r\n");
    }
    assert!(term.active_grid().scrollback_len() > 0);
    term.process(b"\x1b[?3J");
    assert_eq!(term.active_grid().scrollback_len(), 0);
    assert_eq!(
        (0..3).map(|row| sel_row(&term, row)).collect::<Vec<_>>(),
        ["five", "six", ""]
    );
}

// ─── Synchronized Updates ──────────────────────────────────────────────────

#[test]
fn test_synchronized_updates_mode_toggle() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[?2026h"); // enable
    assert!(
        term.sync_state.synchronized_updates,
        "synchronized_updates should be true after enable"
    );
    term.process(b"\x1b[?2026l"); // disable
    assert!(
        !term.sync_state.synchronized_updates,
        "synchronized_updates should be false after disable"
    );
}

// ─── REP ───────────────────────────────────────────────────────────────────

/// Screen row `row` of `term` with trailing blanks trimmed.
fn rep_row(term: &Terminal, row: usize) -> String {
    term.active_grid().row_text(row).trim_end().to_string()
}

#[test]
fn rep_repeats_the_character_printed_last() {
    let mut term = Terminal::new(20, 4);
    term.process(b"a\x1b[3b");
    assert_eq!(rep_row(&term, 0), "aaaa");
    assert_eq!(term.cursor.col, 4);

    // 0 and a missing count mean 1; non-ASCII and wide characters repeat
    // too, with the pen they were printed with.
    let mut term = Terminal::new(20, 4);
    term.process("x\x1b[0by\x1b[b\x1b[31m\u{2500}\x1b[2b中\x1b[1b".as_bytes());
    assert_eq!(rep_row(&term, 0), "xxyy\u{2500}\u{2500}\u{2500}中中");
    assert_eq!(
        term.active_grid().get(6, 0).unwrap().fg(),
        Color::Named(NamedColor::Red)
    );

    // A count past the row wraps like printed text.
    let mut term = Terminal::new(5, 4);
    term.process(b"=\x1b[6b");
    assert_eq!(rep_row(&term, 0), "=====");
    assert_eq!(rep_row(&term, 1), "==");

    // The DEC line drawing set applies to the repeats as well.
    let mut term = Terminal::new(10, 4);
    term.process(b"\x1b(0q\x1b[2b");
    assert_eq!(rep_row(&term, 0), "\u{2500}\u{2500}\u{2500}");

    // REP split from its character across two writes still repeats it.
    let mut term = Terminal::new(10, 4);
    term.process(b"-");
    term.process(b"\x1b[2b");
    assert_eq!(rep_row(&term, 0), "---");
}

#[test]
fn rep_does_not_repeat_a_character_that_joins_the_cell_before_it() {
    // A skin tone joins its base and has no cell of its own to repeat.
    let mut term = Terminal::new(20, 4);
    term.process("\u{1F44D}\u{1F3FD}".as_bytes());
    let before = (rep_row(&term, 0), term.cursor().col);
    term.process(b"\x1b[3b");
    assert_eq!((rep_row(&term, 0), term.cursor().col), before);
    // A flag repeats its last code point only, as separate indicators.
    let mut term = Terminal::new(20, 4);
    term.process("\u{1F1FA}\u{1F1F8}\x1b[3b".as_bytes());
    assert_eq!(rep_row(&term, 0).matches('\u{1F1F8}').count(), 4);
    // With per-code-point widths a skin tone is a character of its own.
    let mut term = Terminal::new(20, 4);
    term.set_codepoint_widths(true);
    term.process("\u{1F3FD}\x1b[1b".as_bytes());
    assert_eq!(term.cursor().col, 4);
}

#[test]
fn rep_does_nothing_without_a_character_right_before_it() {
    // Nothing printed yet, after a control, after another sequence, and a
    // second REP in a row (as xterm.js does).
    for (input, expected) in [
        (&b"\x1b[3b"[..], ""),
        (b"a\r\x1b[3b", "a"),
        (b"a\x1b[m\x1b[3b", "a"),
        (b"a\x1b[1b\x1b[2b", "aa"),
    ] {
        let mut term = Terminal::new(10, 4);
        term.process(input);
        assert_eq!(rep_row(&term, 0), expected, "{input:?}");
    }
    // A zero-width character is not repeated. Storage is verbatim
    // (PM-026): the cell keeps the decomposed grapheme as written.
    let mut term = Terminal::new(10, 4);
    term.process("e\u{301}\x1b[3b".as_bytes());
    assert_eq!(rep_row(&term, 0), "e\u{301}");
    // A private-marker or intermediate variant is not REP.
    let mut term = Terminal::new(10, 4);
    term.process(b"a\x1b[?3b");
    assert_eq!(rep_row(&term, 0), "a");
}

/// R3-028: an empty or zero Pb/Pr means the last line/column.
#[test]
fn rect_ops_treat_empty_and_zero_bottom_right_as_the_area() {
    let screen = |op: &str| {
        let mut term = crate::terminal::Terminal::new(6, 4);
        term.process(b"abcdef\r\nghijkl\r\nmnopqr");
        term.process(op.as_bytes());
        (0..4)
            .flat_map(|row| (0..6).map(move |col| (col, row)))
            .map(|(col, row)| {
                let cell = term.active_grid().get(col, row).unwrap();
                (cell.c, cell.flags.reverse())
            })
            .collect::<Vec<_>>()
    };
    // (explicit corner, forms that default it)
    for (full, short) in [
        ("\x1b[2;2;4;6$z", ["\x1b[2;2;0;0$z", "\x1b[2;2;;$z"]),
        (
            "\x1b[42;2;2;4;6$x",
            ["\x1b[42;2;2;0;0$x", "\x1b[42;2;2;;$x"],
        ),
        ("\x1b[2;2;4;6;7$r", ["\x1b[2;2;0;0;7$r", "\x1b[2;2;;;7$r"]),
        ("\x1b[2;2;4;6;7$t", ["\x1b[2;2;0;0;7$t", "\x1b[2;2;;;7$t"]),
        (
            "\x1b[1;1;4;6;1;2;2$v",
            ["\x1b[1;1;0;0;1;2;2$v", "\x1b[;;;;;2;2$v"],
        ),
        // Origin mode: the area is the margins.
        (
            "\x1b[2;3r\x1b[?6h\x1b[1;1;2;6$z",
            [
                "\x1b[2;3r\x1b[?6h\x1b[1;1;0;0$z",
                "\x1b[2;3r\x1b[?6h\x1b[;;;$z",
            ],
        ),
    ] {
        for op in short {
            assert_eq!(screen(op), screen(full), "{op:?}");
        }
        assert_ne!(screen(full), screen(""), "{full:?}");
    }
}

/// R3-IMP-11: HPR (`CSI n a`) and VPR (`CSI n e`) move like CUF and CUD.
#[test]
fn hpr_and_vpr_move_like_cuf_and_cud() {
    let cursor = |input: &str| {
        let mut term = crate::terminal::Terminal::new(10, 5);
        term.process(input.as_bytes());
        (term.cursor.col, term.cursor.row)
    };
    for (relative, cursor_form) in [("a", "C"), ("e", "B")] {
        for prefix in ["", "abcdefghij", "\x1b[2;3r"] {
            for n in ["", "0", "3", "99"] {
                assert_eq!(
                    cursor(&format!("{prefix}\x1b[{n}{relative}")),
                    cursor(&format!("{prefix}\x1b[{n}{cursor_form}")),
                    "{prefix:?} {n}{relative}"
                );
            }
        }
    }
    assert_eq!(cursor("\x1b[3a\x1b[2e"), (3, 2));
    assert_eq!(cursor("\x1b[?3a\x1b[>3e"), (0, 0));
}

/// R3-098: the REP cap counts cells, so a wide character repeats half as
/// often as a narrow one, and the row-at-a-time copy of a wide run stores
/// what one print per repeat stores.
#[test]
fn wide_rep_is_capped_in_cells_and_matches_printing() {
    let dump = |term: &crate::terminal::Terminal| {
        let grid = term.active_grid();
        let (cols, rows) = term.size();
        let screen: Vec<_> = (0..rows)
            .map(|row| (grid.row(row).unwrap().to_vec(), grid.is_line_wrapped(row)))
            .collect();
        let back: Vec<_> = (0..grid.scrollback_len())
            .map(|row| grid.scrollback_line(row).map(<[_]>::to_vec))
            .collect();
        (
            screen,
            back,
            term.cursor.col,
            term.cursor.row,
            term.pending_wrap,
            cols,
        )
    };
    for c in ["\u{65e5}", "\u{1F600}", "\u{f900}", "\u{2500}", "\u{1F1FA}"] {
        for (cols, rows) in [(10, 4), (9, 3), (2, 2), (1, 2)] {
            for prefix in ["", "a", "\x1b[31;4m", "\x1b[2;3r", "\x1b[4h", "\x1b[?7l"] {
                for count in [1, 3, 9, 65535] {
                    let mut rep = crate::terminal::Terminal::new(cols, rows);
                    rep.process(format!("{prefix}{c}\x1b[{count}b\x1b[mz").as_bytes());
                    let width = crate::unicode_width_config::char_width(
                        c.chars().next().unwrap(),
                        &Default::default(),
                    );
                    let times = count.min(cols * rows / width);
                    let mut printed = crate::terminal::Terminal::new(cols, rows);
                    printed.process(format!("{prefix}{c}{}\x1b[mz", c.repeat(times)).as_bytes());
                    assert_eq!(
                        dump(&rep),
                        dump(&printed),
                        "{c} {cols}x{rows} {prefix:?} {count}"
                    );
                }
            }
        }
    }
}

/// R3-098: the REP cells one read can print are bounded however many
/// sequences it holds, RIS included. Over the budget a REP still fills a row,
/// and the next read starts afresh.
#[test]
fn rep_output_is_bounded_per_read() {
    use crate::terminal::Terminal;
    let (cols, rows) = (40, 12);
    for c in ["a", "\u{65e5}"] {
        let mut term = Terminal::with_scrollback(cols, rows, 100_000);
        term.process(format!("{c}\x1b[65535b").repeat(1000).as_bytes());
        // Four screenfuls, then a row for each of the 1000 sequences.
        let lines = term.grid().scrollback_len();
        assert!(lines <= 4 * rows + 1100, "{c}: {lines}");

        // RIS does not refill the budget.
        term.process(format!("{}\x1bc{c}\x1b[65535b", "a\x1b[65535b".repeat(10)).as_bytes());
        assert_eq!(term.grid().row_text(2).trim_end(), "", "{c}");

        for process in [
            Terminal::process as fn(&mut Terminal, &[u8]),
            |term, data| term.apply_actions(crate::terminal::action::parse_to_actions(data)),
        ] {
            term.process("a\x1b[65535b".repeat(10).as_bytes());
            process(&mut term, format!("\x1bc{c}\x1b[65535b").as_bytes());
            assert_ne!(term.grid().row_text(rows - 1).trim_end(), "", "{c}");
        }
    }
}
