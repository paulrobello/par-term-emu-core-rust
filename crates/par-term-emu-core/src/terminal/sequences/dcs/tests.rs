use super::*;
use vte::Params;

fn create_test_terminal() -> Terminal {
    Terminal::new(80, 24)
}

fn create_empty_params() -> Params {
    Params::default()
}

#[test]
fn test_dcs_hook_sixel() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    assert!(term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, Some('q'));
    assert!(term.dcs_state.sixel_parser.is_some());
    assert!(term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_dcs_hook_sixel_with_params() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    assert!(term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, Some('q'));
    assert!(term.dcs_state.sixel_parser.is_some());
}

#[test]
fn test_dcs_hook_sixel_blocked_by_security() {
    let mut term = create_test_terminal();
    term.security_state.disable_insecure_sequences = true;
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Should be blocked
    assert!(!term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, None);
    assert!(term.dcs_state.sixel_parser.is_none());
}

#[test]
fn test_dcs_hook_non_sixel_action() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'p',
    );

    assert!(term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, Some('p'));
    assert!(term.dcs_state.sixel_parser.is_none()); // Not created for non-sixel
}

#[test]
fn test_dcs_put_sixel_data() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    // Start sixel
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    assert!(term.dcs_state.sixel_parser.is_some());

    // Send sixel data characters
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Parser should process the data
    assert!(term.dcs_state.dcs_active);
}

#[test]
fn test_dcs_put_not_active() {
    let mut term = create_test_terminal();

    // Try to put data without activating DCS
    dcs_put(&mut term.dcs_state, b'A');

    // Should be ignored
    assert!(!term.dcs_state.dcs_active);
}

#[test]
fn test_dcs_put_color_command() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send color command: #0
    dcs_put(&mut term.dcs_state, b'#');
    dcs_put(&mut term.dcs_state, b'0');

    assert_eq!(term.dcs_state.dcs_buffer, b"#0");
}

#[test]
fn test_dcs_put_raster_attributes() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send raster attributes: "1;1;100;100
    for &byte in b"\"1;1;100;100" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Should accumulate in buffer
    assert!(!term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_dcs_put_repeat_command() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send repeat command: !10?
    for &byte in b"!10?" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Should process when complete
    assert!(term.dcs_state.dcs_active);
}

#[test]
fn test_dcs_put_carriage_return() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send carriage return
    dcs_put(&mut term.dcs_state, b'$');

    // Parser should handle it
    assert!(term.dcs_state.dcs_active);
}

#[test]
fn test_dcs_put_new_line() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send new line
    dcs_put(&mut term.dcs_state, b'-');

    // Parser should handle it
    assert!(term.dcs_state.dcs_active);
}

#[test]
fn test_dcs_unhook_cleans_up() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    assert!(term.dcs_state.dcs_active);

    term.dcs_unhook();

    assert!(!term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, None);
    assert!(term.dcs_state.dcs_buffer.is_empty());
    assert!(term.dcs_state.sixel_parser.is_none());
}

#[test]
fn test_dcs_unhook_processes_remaining_buffer() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Add some data to buffer
    term.dcs_state.dcs_buffer.extend_from_slice(b"#0");

    term.dcs_unhook();

    // Buffer should be processed and cleared
    assert!(term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_dcs_unhook_sixel_advances_cursor() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    let start_row = term.cursor.row;

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Create minimal sixel graphic
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }

    term.dcs_unhook();

    // PM-006 last-row semantics: the cursor rests ON the image's last
    // occupied row. This 2-px-tall graphic spans one cell row, so the row
    // does not move; the column resets so following text starts at the
    // left edge. A taller graphic advances ceil(height/cell) - 1 rows
    // (pinned by pm006_probe_sixel_height_advances_by_cell_height).
    assert_eq!(term.cursor.col, 0, "following text starts at the left edge");
    assert_eq!(
        term.cursor.row, start_row,
        "a sub-cell graphic parks the cursor on its own row"
    );
}

#[test]
fn test_process_sixel_command_empty_buffer() {
    let mut term = create_test_terminal();

    super::sixel::process_sixel_command(&mut term.dcs_state);

    // Should handle gracefully
    assert!(term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_process_sixel_command_no_parser() {
    let mut term = create_test_terminal();
    term.dcs_state.dcs_buffer.extend_from_slice(b"#0");

    super::sixel::process_sixel_command(&mut term.dcs_state);

    // Should handle gracefully when no parser exists
}

#[test]
fn test_dcs_sequence_isolation() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    // Start first DCS
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    dcs_put(&mut term.dcs_state, b'?');
    term.dcs_unhook();

    assert!(!term.dcs_state.dcs_active);
    assert!(term.dcs_state.sixel_parser.is_none());

    // Start second DCS
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    assert!(term.dcs_state.dcs_active);
    assert!(term.dcs_state.sixel_parser.is_some());
}

#[test]
fn test_dcs_hook_clears_previous_state() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    // Set some state
    term.dcs_state.dcs_buffer.extend_from_slice(b"old data");
    term.dcs_state.dcs_active = true;

    // Hook new DCS
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Buffer should be cleared
    assert!(term.dcs_state.dcs_buffer.is_empty());
    assert!(term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, Some('q'));
}

#[test]
fn test_dcs_multiple_commands_in_sequence() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send multiple commands
    for &byte in b"#0" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Buffer should accumulate
    assert_eq!(term.dcs_state.dcs_buffer, b"#0");

    // Process by sending data char
    dcs_put(&mut term.dcs_state, b'?');

    // Buffer should be cleared after processing
    assert_eq!(term.dcs_state.dcs_buffer.len(), 0);
}

#[test]
fn test_dcs_color_command_parsing() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send color definition: #1;2;100;100;100
    for &byte in b"#1;2;100;100;100" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Trigger processing with data char
    dcs_put(&mut term.dcs_state, b'?');

    // Should have processed color command
    assert!(term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_dcs_raster_attributes_parsing() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send raster attributes: "1;1;800;600
    for &byte in b"\"1;1;800;600" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Trigger processing with data char
    dcs_put(&mut term.dcs_state, b'?');

    // Should have processed raster command
    assert!(term.dcs_state.dcs_buffer.is_empty());
}

#[test]
fn test_dcs_graphics_list_updated() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    let initial_graphics_count = term.graphics_count();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );

    // Send minimal sixel data
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }

    term.dcs_unhook();

    // Graphics list should have one more entry
    assert_eq!(term.graphics_count(), initial_graphics_count + 1);
}

#[test]
fn test_sixel_graphics_limit_enforced() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    // Only allow 2 graphics to be retained
    term.set_max_sixel_graphics(2);

    // Helper to emit a tiny sixel graphic
    let emit_sixel = |term: &mut Terminal| {
        dcs_hook(
            &mut term.dcs_state,
            &term.security_state,
            term.graphics.sixel_limits,
            &params,
            &[],
            false,
            'q',
        );
        for &byte in b"??" {
            dcs_put(&mut term.dcs_state, byte);
        }
        term.dcs_unhook();
    };

    emit_sixel(&mut term);
    emit_sixel(&mut term);
    assert_eq!(term.graphics_count(), 2);
}

#[test]
fn test_sixel_graphics_limit_drops_oldest() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    term.set_max_sixel_graphics(1);

    let emit_sixel = |term: &mut Terminal| {
        dcs_hook(
            &mut term.dcs_state,
            &term.security_state,
            term.graphics.sixel_limits,
            &params,
            &[],
            false,
            'q',
        );
        for &byte in b"??" {
            dcs_put(&mut term.dcs_state, byte);
        }
        term.dcs_unhook();
    };

    emit_sixel(&mut term);
    assert_eq!(term.graphics_count(), 1);

    emit_sixel(&mut term);
    // Limit enforced - still only 1 graphic
    assert_eq!(term.graphics_count(), 1);

    // Emit a third graphic; limit should still be enforced
    emit_sixel(&mut term);
    assert_eq!(term.graphics_count(), 1);
}

#[test]
fn test_dcs_cursor_position_after_graphic() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    term.cursor.col = 10;
    term.cursor.row = 5;

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }
    term.dcs_unhook();

    // After sixel, cursor should be at column 0 (left margin)
    assert_eq!(term.cursor.col, 0);
    // Row should have advanced
    assert!(term.cursor.row >= 5);
}

/// DECSDM defaults to reset (scrolling mode): the sixel paints at the cursor
/// and the cursor advances below the image (the long-standing behavior).
#[test]
fn test_decsdm_scrolling_mode_is_default() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    term.cursor.col = 10;
    term.cursor.row = 5;

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }
    term.dcs_unhook();

    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!(graphics.len(), 1, "sixel should be stored");
    assert_eq!(
        graphics[0].position,
        (10, 5),
        "scrolling mode must place at the cursor"
    );
    assert_eq!(term.cursor.col, 0, "scrolling mode advances the cursor");
    assert!(term.cursor.row >= 5);
}

/// DECSET 80 (display mode) paints the sixel at the home position and leaves
/// the cursor untouched.
#[test]
fn test_decsdm_display_mode_places_at_home_without_cursor_move() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    term.process(b"\x1b[?80h");
    term.cursor.col = 10;
    term.cursor.row = 5;

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    for &byte in b"????" {
        dcs_put(&mut term.dcs_state, byte);
    }
    term.dcs_unhook();

    let graphics = term.graphics.graphics_store.all_graphics();
    assert_eq!(graphics.len(), 1, "sixel should be stored");
    assert_eq!(
        graphics[0].position,
        (0, 0),
        "display mode must paint at the home position"
    );
    assert_eq!(
        (term.cursor.col, term.cursor.row),
        (10, 5),
        "display mode must not move the cursor"
    );
}

#[test]
fn test_decsdm_decrqm_reports_and_resets() {
    let mut term = create_test_terminal();

    term.process(b"\x1b[?80$p");
    assert_eq!(term.drain_responses(), b"\x1b[?80;2$y", "default is reset");

    term.process(b"\x1b[?80h");
    term.process(b"\x1b[?80$p");
    assert_eq!(term.drain_responses(), b"\x1b[?80;1$y", "set reports 1");

    term.process(b"\x1b[?80l");
    term.process(b"\x1b[?80$p");
    assert_eq!(term.drain_responses(), b"\x1b[?80;2$y", "reset reports 2");

    // RIS restores the default
    term.process(b"\x1b[?80h\x1bc");
    term.process(b"\x1b[?80$p");
    assert_eq!(term.drain_responses(), b"\x1b[?80;2$y", "RIS resets DECSDM");
}

#[test]
fn test_decsdm_reset_by_decstr() {
    let mut term = create_test_terminal();

    term.process(b"\x1b[?80h");
    term.process(b"\x1b[?80$p");
    assert_eq!(term.drain_responses(), b"\x1b[?80;1$y");

    // DECSTR restores the default
    term.process(b"\x1b[!p");
    term.process(b"\x1b[?80$p");
    assert_eq!(
        term.drain_responses(),
        b"\x1b[?80;2$y",
        "DECSTR resets DECSDM"
    );
}

#[test]
fn test_dcs_non_sixel_action_ignored() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'x',
    );
    assert!(term.dcs_state.dcs_active);
    assert_eq!(term.dcs_state.dcs_action, Some('x'));

    // Put some data
    dcs_put(&mut term.dcs_state, b'A');
    dcs_put(&mut term.dcs_state, b'B');

    // Should not create sixel parser
    assert!(term.dcs_state.sixel_parser.is_none());

    term.dcs_unhook();
    assert!(!term.dcs_state.dcs_active);
}

// ========== DCS routing by intermediate byte (regression for the 'q' mix-up) ==========

#[test]
fn test_dcs_hook_routes_by_intermediate() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    // No intermediate -> Sixel (unchanged existing behavior)
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        &[],
        false,
        'q',
    );
    assert_eq!(term.dcs_state.dcs_kind, DcsKind::Sixel);
    assert!(term.dcs_state.sixel_parser.is_some());
    term.dcs_unhook();

    // '+' intermediate -> XTGETTCAP, must NOT create a sixel parser
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        b"+",
        false,
        'q',
    );
    assert_eq!(term.dcs_state.dcs_kind, DcsKind::XtGetTcap);
    assert!(term.dcs_state.sixel_parser.is_none());
    term.dcs_unhook();

    // '$' intermediate -> DECRQSS, must NOT create a sixel parser
    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        b"$",
        false,
        'q',
    );
    assert_eq!(term.dcs_state.dcs_kind, DcsKind::Decrqss);
    assert!(term.dcs_state.sixel_parser.is_none());
    term.dcs_unhook();
}

#[test]
fn test_dcs_put_xtgettcap_buffers_raw_bytes_not_sixel_parser() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        b"+",
        false,
        'q',
    );
    for &byte in b"544e" {
        dcs_put(&mut term.dcs_state, byte);
    }

    // Bytes go straight to the buffer; no sixel parser is ever created for XTGETTCAP.
    assert_eq!(term.dcs_state.dcs_buffer, b"544e");
    assert!(term.dcs_state.sixel_parser.is_none());
}

/// Minimal hex encoder mirroring `query::encode_hex`, kept local to the test
/// module since `query` is a private submodule.
fn hex_encode(s: &str) -> String {
    s.bytes().map(|b| format!("{:02x}", b)).collect()
}

// ========== XTGETTCAP (DCS + q) ==========

#[test]
fn test_xtgettcap_known_capability_term_name() {
    let mut term = create_test_terminal();

    // "TN" hex-encoded is "544e"
    term.process(b"\x1bP+q544e\x1b\\");

    assert!(term.has_pending_responses());
    let response = term.drain_responses();
    let expected = format!("\x1bP1+r544e={}\x1b\\", hex_encode("xterm-256color"));
    assert_eq!(response, expected.as_bytes());
}

#[test]
fn test_xtgettcap_known_capability_colors() {
    let mut term = create_test_terminal();

    // "Co" hex-encoded is "436f"
    term.process(b"\x1bP+q436f\x1b\\");

    let response = term.drain_responses();
    let expected = format!("\x1bP1+r436f={}\x1b\\", hex_encode("256"));
    assert_eq!(response, expected.as_bytes());
}

#[test]
fn test_xtgettcap_unknown_capability() {
    let mut term = create_test_terminal();

    // "ZZ" hex-encoded is "5a5a" - not in the curated capability table
    term.process(b"\x1bP+q5a5a\x1b\\");

    let response = term.drain_responses();
    assert_eq!(response, b"\x1bP0+r5a5a\x1b\\");
}

#[test]
fn test_xtgettcap_multiple_names_semicolon_separated() {
    let mut term = create_test_terminal();

    // "TN" (544e) known, "ZZ" (5a5a) unknown
    term.process(b"\x1bP+q544e;5a5a\x1b\\");

    let response = term.drain_responses();
    let mut expected = format!("\x1bP1+r544e={}\x1b\\", hex_encode("xterm-256color")).into_bytes();
    expected.extend_from_slice(b"\x1bP0+r5a5a\x1b\\");
    assert_eq!(response, expected);
}

// ========== DECRQSS (DCS $ q) ==========

#[test]
fn test_decrqss_sgr_default() {
    let mut term = create_test_terminal();

    term.process(b"\x1bP$qm\x1b\\");

    let response = term.drain_responses();
    let text = String::from_utf8(response).expect("response should be valid utf8");
    assert!(text.starts_with("\x1bP1$r"), "got: {text:?}");
    assert!(text.ends_with("m\x1b\\"), "got: {text:?}");
}

#[test]
fn test_decrqss_cursor_style() {
    let mut term = create_test_terminal();

    // Note the leading space: DECSCUSR's mnemonic is " q" (space + q)
    term.process(b"\x1bP$q q\x1b\\");

    let response = term.drain_responses();
    let text = String::from_utf8(response).expect("response should be valid utf8");
    assert!(text.starts_with("\x1bP1$r"), "got: {text:?}");
    assert!(text.ends_with(" q\x1b\\"), "got: {text:?}");
}

#[test]
fn test_decrqss_scroll_region() {
    let mut term = create_test_terminal();

    // DECSTBM: set scroll region to rows 5..10 (1-indexed)
    term.process(b"\x1b[5;10r");
    term.drain_responses(); // discard anything unrelated

    term.process(b"\x1bP$qr\x1b\\");

    let response = term.drain_responses();
    assert_eq!(response, b"\x1bP1$r5;10r\x1b\\");
}

#[test]
fn test_decrqss_unknown_mnemonic() {
    let mut term = create_test_terminal();

    term.process(b"\x1bP$qZZ\x1b\\");

    let response = term.drain_responses();
    assert_eq!(response, b"\x1bP0$r\x1b\\");
}

// ========== Cell borders (DCS 1 + b) ==========

/// Without its parameter the `+ b` framing is not the cell border protocol.
/// `Params` cannot be built with a value from here, so the positive and the
/// other negative parameter cases are driven through `process` in
/// `terminal/tests/cell_borders.rs`.
#[test]
fn test_dcs_hook_cell_border_needs_its_parameter() {
    let mut term = create_test_terminal();
    let params = create_empty_params();

    dcs_hook(
        &mut term.dcs_state,
        &term.security_state,
        term.graphics.sixel_limits,
        &params,
        b"+",
        false,
        'b',
    );
    assert_eq!(term.dcs_state.dcs_kind, DcsKind::Other);
    assert!(term.dcs_state.sixel_parser.is_none());
    term.dcs_unhook();
}

/// The cell border payload cap is far below `MAX_DCS_BUFFER`: a 256-byte
/// payload is buffered whole and the byte that makes it 257 overflows, so
/// unhook drops it. Every other kind keeps the 64 KiB cap.
#[test]
fn test_dcs_put_cell_border_caps_at_256_bytes() {
    let mut term = create_test_terminal();
    term.dcs_state.dcs_active = true;
    term.dcs_state.dcs_kind = DcsKind::CellBorder;
    for _ in 0..MAX_CELL_BORDER_PAYLOAD_BYTES {
        dcs_put(&mut term.dcs_state, b'a');
    }
    assert!(!term.dcs_state.dcs_overflow);
    assert_eq!(
        term.dcs_state.dcs_buffer.len(),
        MAX_CELL_BORDER_PAYLOAD_BYTES
    );
    dcs_put(&mut term.dcs_state, b'a');
    assert!(term.dcs_state.dcs_overflow);
    assert_eq!(
        term.dcs_state.dcs_buffer.len(),
        MAX_CELL_BORDER_PAYLOAD_BYTES,
        "the overflowing byte is not buffered"
    );

    let mut term = create_test_terminal();
    term.dcs_state.dcs_active = true;
    term.dcs_state.dcs_kind = DcsKind::Other;
    for _ in 0..=MAX_CELL_BORDER_PAYLOAD_BYTES {
        dcs_put(&mut term.dcs_state, b'a');
    }
    assert!(!term.dcs_state.dcs_overflow);
}

/// PM-006 probe: a 120-px sixel with the pane's 10x20 cells must advance
/// the cursor 6 rows (END lands on 1-indexed row 10), not 8.
#[test]
fn pm006_probe_sixel_height_advances_by_cell_height() {
    let mut term = Terminal::new(80, 24);
    term.set_cell_dimensions(10, 20);
    let mut payload = String::from("L1\nL2\nL3\n\x1bPq#0;2;100;0;0#0");
    let bands: Vec<&str> = vec!["!10~"; 20];
    payload.push_str(&bands.join("-"));
    payload.push_str("\x1b\\\nEND");
    term.process(payload.as_bytes());
    // L1-L3 take rows 0-2; the image occupies rows 3-8 (120 px / 20 px
    // cells = 6 rows) and the cursor rests ON row 8; the payload's own
    // newline then moves below, landing END on 1-indexed row 10.
    assert_eq!(
        term.cursor.row, 9,
        "the image parks the cursor on its last row; the payload's newline completes the move"
    );
}

/// A raster declaration with next to no data costs its buffer, not a pass
/// over every declared pixel (R3-050): the decoder's buffer is the image's.
#[test]
fn a_declared_but_undrawn_sixel_is_not_copied_pixel_by_pixel() {
    let mut term = crate::terminal::Terminal::new(80, 24);
    term.process(b"\x1bPq\"1;1;1024;1024~\x1b\\");
    let image = term.all_graphics().last().cloned();
    let image = image.unwrap_or_else(|| term.all_scrollback_graphics().last().unwrap().clone());
    assert_eq!(image.pixels.len(), 1024 * 1024 * 4);
    assert_eq!(
        image.pixels.as_ptr() as usize,
        crate::sixel::LAST_BUILT_PIXELS.get()
    );
}

/// The image of one sixel sequence, as (width, height, RGBA pixels).
fn sixel_image(p2: u8, body: &str) -> (usize, usize, Vec<u8>) {
    let mut term = Terminal::new(80, 24);
    term.process(format!("\x1bP0;{p2};0q{body}\x1b\\").as_bytes());
    let image = term
        .all_graphics()
        .last()
        .or_else(|| term.all_scrollback_graphics().last())
        .expect("one image");
    (image.width, image.height, image.pixels.to_vec())
}

fn rgba(image: &(usize, usize, Vec<u8>), x: usize, y: usize) -> [u8; 4] {
    let at = (y * image.0 + x) * 4;
    image.2[at..at + 4].try_into().unwrap()
}

/// g-08: a line break or space inside sixel data must not eat the command
/// before it.
#[test]
fn sixel_commands_survive_wrapped_data() {
    let plain = "\"1;1;8;6#1;2;100;0;0#2;2;0;100;0#1~~#2!3~#1~";
    let wanted = sixel_image(0, plain);
    assert_eq!(rgba(&wanted, 0, 0), [255, 0, 0, 255]);
    let breaks = [
        ("raster attributes", "8;6"),
        ("palette entry", "#2;2;0;100;0"),
        ("colour select", "~~#2"),
        ("repeat count", "!3"),
    ];
    for gap in ["\n", "\r\n", " "] {
        for (name, after) in breaks {
            let wrapped = plain.replacen(after, &format!("{after}{gap}"), 1);
            assert!(
                sixel_image(0, &wrapped) == wanted,
                "{gap:?} after the {name} changed the image"
            );
        }
    }
}

/// g-19: a pixel nothing drew is transparent for every P2, left and right of
/// the drawn ones; colour 0 itself still paints.
#[test]
fn undrawn_sixel_pixels_are_transparent() {
    for p2 in [0, 1, 2] {
        let image = sixel_image(p2, "#0;2;100;0;0#0??~??$-?????~");
        assert_eq!(rgba(&image, 2, 0), [255, 0, 0, 255], "P2={p2} drawn");
        for (x, y) in [(0, 0), (1, 5), (3, 0), (4, 5), (0, 6), (4, 11)] {
            assert_eq!(rgba(&image, x, y)[3], 0, "P2={p2} undrawn ({x},{y})");
        }
    }
}

/// g-21: the raster declaration never cuts drawn pixels off.
#[test]
fn sixel_raster_size_keeps_the_drawn_pixels() {
    let size = |body: &str| {
        let image = sixel_image(0, body);
        (image.0, image.1)
    };
    assert_eq!(size("\"1;1;0;0!6~"), (6, 6), "0x0 declared");
    assert_eq!(size("\"1;1;2;6!6~-!6~"), (6, 12), "2x6 declared");
    assert_eq!(size("!1024~"), (1024, 6), "as wide as the limit");
    assert_eq!(size("\"1;1;100;20~????"), (100, 20), "empty lower band");
    assert_eq!(
        size("\"1;1;4;6~!9?"),
        (4, 6),
        "trailing blanks do not widen"
    );
    assert_eq!(
        size("\"1;1;2000;6~"),
        (1024, 6),
        "declaration over the limit"
    );
    assert_eq!(size("\"1;1;0;0??"), (0, 0), "nothing declared or drawn");
}

/// g-20: the DEC colour circle starts at blue.
#[test]
fn sixel_hls_hue_starts_at_blue() {
    for (hue, wanted) in [
        (0, [0, 0, 255, 255]),
        (120, [255, 0, 0, 255]),
        (240, [0, 255, 0, 255]),
        (360, [0, 0, 255, 255]),
    ] {
        let image = sixel_image(0, &format!("#1;1;{hue};50;100#1~"));
        assert_eq!(rgba(&image, 0, 0), wanted, "hue {hue}");
    }
    let grey = sixel_image(0, "#1;1;120;50;0#1~");
    assert_eq!(rgba(&grey, 0, 0), [127, 127, 127, 255]);
}

/// g-20: a percentage over 100 saturates instead of wrapping at 256.
#[test]
fn sixel_colour_percentages_saturate() {
    let rgb = sixel_image(0, "#1;2;300;0;0#1~");
    assert_eq!(rgba(&rgb, 0, 0), [255, 0, 0, 255]);
    let hls = sixel_image(0, "#1;1;0;356;0#1~");
    assert_eq!(rgba(&hls, 0, 0), [255, 255, 255, 255]);
}

#[test]
fn test_sixel_color_definition_selects_the_color() {
    let mut term = create_test_terminal();
    // A red column, then green defined in another register and drawn.
    term.process(b"\x1bPq#1;2;100;0;0#1~#2;2;0;100;0~\x1b\\");
    let graphics = term.all_graphics();
    assert_eq!(graphics[0].get_pixel(0, 0), Some((255, 0, 0, 255)));
    assert_eq!(graphics[0].get_pixel(1, 0), Some((0, 255, 0, 255)));
}

#[test]
fn test_decrqss_sgr_reply_recreates_the_pen() {
    let pens = [
        "4",
        "4:2",
        "4:3",
        "4:4",
        "4:5",
        "53",
        "4;53",
        "4;58:5:9",
        "4:3;58:2::10:20:30",
        "31;104;4;58:5:200",
        "38;5;67;48;2;1;2;3",
        "1;2;3;4:3;5;7;8;9;53;38;2;4;5;6;48;5;7;58:2::7:8:9",
    ];
    for pen in pens {
        let mut term = create_test_terminal();
        term.process(format!("\x1b[{pen}m\x1bP$qm\x1b\\").as_bytes());
        let reply = String::from_utf8(term.drain_responses()).unwrap();
        let sgr = reply
            .strip_prefix("\x1bP1$r")
            .and_then(|r| r.strip_suffix("\x1b\\"))
            .unwrap_or_else(|| panic!("unexpected reply {reply:?} for {pen}"));

        let mut fresh = create_test_terminal();
        fresh.process(format!("\x1b[{sgr}").as_bytes());
        term.process(b"x");
        fresh.process(b"x");
        let (want, got) = (
            term.active_grid().get(0, 0).unwrap(),
            fresh.active_grid().get(0, 0).unwrap(),
        );
        assert_eq!(got, want, "pen {pen} reported as {sgr}");
    }
}
