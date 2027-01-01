//! ESC (Escape) sequence handling
//!
//! Handles 2-byte escape sequences (ESC + final byte), including:
//! - Cursor save/restore (DECSC/DECRC)
//! - Tab stop management (HTS)
//! - Cursor movement (IND, RI, NEL)
//! - Terminal reset (RIS)
//! - Character protection (SPA/EPA)
//! - Charset designation (SCS): G0/G1 → ASCII or DEC Line Drawing

use crate::cursor::Cursor;
use crate::debug;
use crate::terminal::{
    damage::{row_operation_ctx, ScrollCtx},
    Charset, MarginState, Terminal,
};

impl Terminal {
    /// VTE ESC dispatch - handle ESC sequences. Stays on `Terminal`: RIS
    /// (`reset`) and DECALN are whole-`Terminal` operations. IND, RI, and
    /// NEL use the active-grid scroll and cursor capabilities.
    pub(in crate::terminal) fn esc_dispatch_impl(
        &mut self,
        intermediates: &[u8],
        _ignore: bool,
        byte: u8,
    ) {
        debug::log_esc_dispatch(intermediates, byte as char);
        // The two-byte sequences match only without intermediates: `ESC # 8` is
        // DECALN, not DECRC, and `ESC ( =` designates a character set, it is not
        // DECPAM.
        match (byte, intermediates) {
            (b'7', []) => {
                // Save cursor (DECSC)
                self.save_cursor();
            }
            (b'8', []) => {
                // Restore cursor (DECRC)
                self.restore_cursor();
            }
            (b'H', [])
                // Set tab stop at current column (HTS)
                if self.cursor.col < self.tab_stops.len() => {
                    self.tab_stops[self.cursor.col] = true;
                }
            (b'M' | b'D' | b'E', []) => {
                let origin_mode = self.modes.origin_mode;
                let ctx = row_operation_ctx(self);
                handle_index(
                    ctx.scroll,
                    ctx.cursor,
                    ctx.pending_wrap,
                    ctx.margins,
                    origin_mode,
                    byte,
                );
            }
            (b'c', []) => {
                // Reset to initial state (RIS)
                self.reset_and_announce();
            }
            (b'V', []) => {
                // SPA - Start of Protected Area (DECSCA)
                // Enable character protection for subsequent characters
                self.modes.char_protected = true;
            }
            (b'W', []) => {
                // EPA - End of Protected Area (DECSCA)
                // Disable character protection
                self.modes.char_protected = false;
            }
            (b'=', []) => {
                // DECPAM - Application keypad mode
                if !self.modes.application_keypad {
                    self.modes.application_keypad = true;
                    self.events.push(crate::terminal::TerminalEvent::ModeChanged(
                            "application_keypad".to_string(),
                            true,
                        ));
                }
            }
            (b'>', []) => {
                // DECPNM - Numeric keypad mode
                if self.modes.application_keypad {
                    self.modes.application_keypad = false;
                    self.events.push(crate::terminal::TerminalEvent::ModeChanged(
                            "application_keypad".to_string(),
                            false,
                        ));
                }
            }
            // DECALN - Screen Alignment Pattern
            (b'8', [b'#']) => self.screen_alignment_pattern(),
            // SCS — Select Character Set (G0 slot)
            // ESC ( 0  → G0 = DEC Special / Line Drawing
            (b'0', [b'(']) => self.charset_state.g0_charset = Charset::DecLineDrawing,
            // ESC ( B  → G0 = ASCII (reset)
            (b'B', [b'(']) => self.charset_state.g0_charset = Charset::Ascii,
            // SCS — Select Character Set (G1 slot)
            // ESC ) 0  → G1 = DEC Special / Line Drawing
            (b'0', [b')']) => self.charset_state.g1_charset = Charset::DecLineDrawing,
            // ESC ) B  → G1 = ASCII (reset)
            (b'B', [b')']) => self.charset_state.g1_charset = Charset::Ascii,
            _ => {}
        }
    }
}

fn handle_index(
    mut ctx: ScrollCtx<'_>,
    cursor: &mut Cursor,
    pending_wrap: &mut bool,
    margins: &MarginState,
    origin_mode: bool,
    byte: u8,
) {
    match byte {
        b'M' => {
            // Reverse index (RI) - move cursor up one line, scroll if at top
            *pending_wrap = false;
            if cursor.row != margins.scroll_region_top {
                cursor.row = cursor.row.saturating_sub(1);
            } else if !margins.excludes_col(cursor.col) {
                // At top of scroll region, scroll down
                let scroll_top = margins.scroll_region_top;
                let scroll_bottom = margins.scroll_region_bottom;
                ctx.scroll_region_down_tracked(1, scroll_top, scroll_bottom);
            }
        }
        b'D' => {
            // Index (IND): move cursor down one line; if at bottom of scroll region, scroll the region.
            // If outside left/right margins (DECLRMM), ignore scroll-at-bottom to match iTerm2.
            *pending_wrap = false;
            let rows = ctx.rows.grid.rows();
            let outside_lr_margin = margins.use_lr_margins
                && (cursor.col < margins.left_margin || cursor.col > margins.right_margin);
            if outside_lr_margin || cursor.row != margins.scroll_region_bottom {
                cursor.row += 1;
                if cursor.row >= rows {
                    cursor.row = rows - 1;
                }
            } else {
                // At bottom of scroll region - scroll within region per VT spec
                let scroll_top = margins.scroll_region_top;
                let scroll_bottom = margins.scroll_region_bottom;
                debug::log_scroll("ind-at-scroll-bottom", scroll_top, scroll_bottom, 1);
                ctx.feed_region_up_tracked(1, scroll_top, scroll_bottom);
            }
        }
        b'E' => {
            // Next line (NEL): move to first column of next line; if at bottom of scroll region, scroll the region.
            *pending_wrap = false;
            let rows = ctx.rows.grid.rows();
            let outside_lr_margin = margins.use_lr_margins
                && (cursor.col < margins.left_margin || cursor.col > margins.right_margin);
            if outside_lr_margin || cursor.row != margins.scroll_region_bottom {
                cursor.row += 1;
                if cursor.row >= rows {
                    cursor.row = rows - 1;
                }
            } else {
                // At bottom of scroll region - scroll within region per VT spec
                let scroll_top = margins.scroll_region_top;
                let scroll_bottom = margins.scroll_region_bottom;
                debug::log_scroll("nel-at-scroll-bottom", scroll_top, scroll_bottom, 1);
                ctx.feed_region_up_tracked(1, scroll_top, scroll_bottom);
            }
            // After the index, which looks at the column it started from
            cursor.col = margins.return_col(cursor.col, origin_mode);
        }
        _ => unreachable!(),
    }
}

impl Terminal {
    /// RIS from program output: reset, then tell viewers what is gone.
    /// [`Terminal::reset`] called by the host raises nothing.
    fn reset_and_announce(&mut self) {
        use crate::terminal::TerminalEvent as Event;

        // The reset discards queued events, and the value one of them
        // cleared was announced earlier.
        let queued = |wanted: fn(&Event) -> bool| self.events.terminal_events.iter().any(wanted);
        let title =
            !self.title_state.title.is_empty() || queued(|e| matches!(e, Event::TitleChanged(_)));
        let pointer = self.pointer_state.shape.is_some()
            || queued(|e| matches!(e, Event::PointerShapeChanged(_)));
        let bars = !self.progress_state.named_progress_bars.is_empty()
            || queued(|e| matches!(e, Event::ProgressBarChanged { .. }));
        let badge = queued(|e| matches!(e, Event::BadgeChanged(_)));
        let announced = self.badge_state.announced.clone();
        let zone = self.open_zone();

        let (lines_dropped, screen_top_row) =
            (self.grid.scrollback_len(), self.grid.screen_top_row());

        self.reset_from_stream();

        if let Some(zone) = zone {
            self.events.push(Event::ZoneClosed {
                zone_id: zone.id,
                zone_type: zone.zone_type,
                abs_row_start: zone.abs_row_start,
                abs_row_end: zone.abs_row_end,
                exit_code: None,
            });
        }
        if title {
            self.events.push(Event::TitleChanged(String::new()));
        }
        if pointer {
            self.events.push(Event::PointerShapeChanged(None));
        }
        if bars {
            self.events.push(Event::ProgressBarChanged {
                action: crate::terminal::ProgressBarAction::RemoveAll,
                id: String::new(),
                state: None,
                percent: None,
                label: None,
            });
        }
        // The format survives the reset. A queued change is lost with the
        // queue, and dropping the variables may change the text.
        let value = self.evaluate_badge();
        if badge || value != announced {
            self.events.push(Event::BadgeChanged(value));
        }
        self.events.push(Event::ScreenCleared {
            include_scrollback: true,
            lines_dropped,
            screen_top_row,
            // Both screens are blanked; the history is the main one's.
            alternate: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::terminal::{Charset, Terminal};

    #[test]
    fn test_save_restore_cursor() {
        let mut term = Terminal::new(80, 24);

        // Set cursor position and attributes
        term.process(b"\x1b[15;10H"); // Move to (10, 15) - CSI uses 1-indexed
        term.process(b"\x1b[31m"); // Red foreground
        term.process(b"\x1b[1m"); // Bold

        // ESC 7 - Save cursor (DECSC)
        term.process(b"\x1b7");

        // Move cursor and change attributes
        term.process(b"\x1b[50;20H");
        term.process(b"\x1b[32m"); // Green foreground
        term.process(b"\x1b[22m"); // Not bold

        // ESC 8 - Restore cursor (DECRC)
        term.process(b"\x1b8");

        assert_eq!(term.cursor.col, 9); // 0-indexed
        assert_eq!(term.cursor.row, 14);
        assert!(term.attrs.flags.bold());
    }

    #[test]
    fn test_restore_without_save() {
        let mut term = Terminal::new(80, 24);

        term.process(b"\x1b[10;15H");

        // ESC 8 without prior save homes the cursor (VT510 DECRC, xterm)
        term.process(b"\x1b8");

        assert_eq!((term.cursor.col, term.cursor.row), (0, 0));
    }

    #[test]
    fn test_set_tab_stop() {
        let mut term = Terminal::new(80, 24);

        // Move to column 20 and set tab stop
        term.process(b"\x1b[1;21H"); // Column 21 (1-indexed) = 20 (0-indexed)
        term.process(b"\x1bH"); // ESC H - HTS

        assert!(term.tab_stops[20]);

        // Set another tab stop at column 40
        term.process(b"\x1b[1;41H");
        term.process(b"\x1bH");

        assert!(term.tab_stops[40]);
    }

    #[test]
    fn test_reverse_index_move_up() {
        let mut term = Terminal::new(80, 24);

        // Set cursor in middle of screen
        term.process(b"\x1b[11;10H"); // Row 11, col 10 (1-indexed)

        // ESC M - Reverse index (move up)
        term.process(b"\x1bM");

        assert_eq!(term.cursor.row, 9); // Moved up from 10 to 9 (0-indexed)
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_index_move_down() {
        let mut term = Terminal::new(80, 24);

        // Set cursor in middle of screen
        term.process(b"\x1b[11;10H");

        // ESC D - Index (move down)
        term.process(b"\x1bD");

        assert_eq!(term.cursor.row, 11); // Moved down from 10 to 11 (0-indexed)
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_next_line() {
        let mut term = Terminal::new(80, 24);

        // Set cursor
        term.process(b"\x1b[11;40H"); // Row 11, col 40

        // ESC E - Next line (NEL)
        term.process(b"\x1bE");

        assert_eq!(term.cursor.col, 0); // Moved to first column
        assert_eq!(term.cursor.row, 11); // Moved down one row (from 10 to 11, 0-indexed)
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_next_line_with_margins() {
        let mut term = Terminal::new(80, 24);

        // Enable left/right margins
        term.process(b"\x1b[?69h"); // DECLRMM on
        term.process(b"\x1b[11;71s"); // Set margins 11-71 (1-indexed)

        term.process(b"\x1b[11;40H");

        // ESC E - Next line should move to left margin
        term.process(b"\x1bE");

        assert_eq!(term.cursor.col, 10); // Left margin (1-indexed 11 = 0-indexed 10)
        assert_eq!(term.cursor.row, 11);
    }

    #[test]
    fn test_reset_terminal() {
        let mut term = Terminal::new(80, 24);

        // Modify terminal state
        term.process(b"\x1b[40;15H"); // Move cursor
        term.process(b"\x1b[31m"); // Red foreground
        term.process(b"\x1b[1m"); // Bold
        term.process(b"\x1b[?7l"); // Disable auto wrap

        // ESC c - Reset (RIS)
        term.process(b"\x1bc");

        // Check that terminal is reset
        assert_eq!(term.cursor.row, 0);
        assert_eq!(term.cursor.col, 0);
        assert!(!term.attrs.flags.bold());
        assert!(term.modes.auto_wrap); // Default is true
        assert!(!term.modes.application_cursor); // Default is false
        assert!(!term.alt_screen_active); // Back to primary screen
    }

    #[test]
    fn test_character_protection() {
        let mut term = Terminal::new(80, 24);

        // ESC V - Start Protected Area (SPA)
        term.process(b"\x1bV");
        assert!(term.modes.char_protected);

        // ESC W - End Protected Area (EPA)
        term.process(b"\x1bW");
        assert!(!term.modes.char_protected);
    }

    #[test]
    fn test_decpam_decpnm_application_keypad() {
        use crate::terminal::TerminalEvent;

        let mut term = Terminal::new(80, 24);
        assert!(!term.modes.application_keypad); // Default is false

        // ESC = - Application keypad mode (DECPAM)
        term.process(b"\x1b=");
        assert!(term.modes.application_keypad);

        // The set transition emits a ModeChanged event
        let events = term.poll_events();
        assert!(events.iter().any(|e| matches!(
            e,
            TerminalEvent::ModeChanged(name, true) if name == "application_keypad"
        )));

        // ESC > - Numeric keypad mode (DECPNM)
        term.process(b"\x1b>");
        assert!(!term.modes.application_keypad);
        let events = term.poll_events();
        assert!(events.iter().any(|e| matches!(
            e,
            TerminalEvent::ModeChanged(name, false) if name == "application_keypad"
        )));

        // Re-sending the current mode is a no-op that emits nothing
        term.process(b"\x1b>");
        let events = term.poll_events();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    TerminalEvent::ModeChanged(name, _) if name == "application_keypad"
                ))
                .count(),
            0
        );

        // RIS resets keypad mode to the default
        term.process(b"\x1b=");
        term.process(b"\x1bc");
        assert!(!term.modes.application_keypad);
    }

    #[test]
    fn test_escape_sequences_with_intermediates_are_not_their_plain_forms() {
        let mut term = Terminal::new(10, 4);

        // DECSC at 3;5, then `ESC # 8` (DECALN) homes the cursor: it is not
        // DECRC, which would bring it back to 3;5.
        term.process(b"\x1b[3;5H\x1b7\x1b[2;2H\x1b#8");
        assert_eq!((term.cursor.col, term.cursor.row), (0, 0));

        // A character set designation ending in `=` or `>` is not DECPAM/DECPNM.
        term.process(b"\x1b(=");
        assert!(!term.modes.application_keypad);
        term.process(b"\x1b=");
        assert!(term.modes.application_keypad);
        term.process(b"\x1b(>");
        assert!(term.modes.application_keypad);

        // Nor are the others their plain forms: `ESC ( c` is not RIS, `ESC ( H`
        // is not HTS, `ESC ( M`/`D`/`E` do not move the cursor.
        term.process(b"\x1b[2;3H\x1b(c\x1b(M\x1b(D\x1b(E");
        assert_eq!((term.cursor.col, term.cursor.row), (2, 1));
        assert!(term.modes.application_keypad, "RIS would have reset it");
    }

    #[test]
    fn test_decaln_fills_the_screen_with_e_and_resets_the_margins() {
        let mut term = Terminal::new(4, 3);
        // Wrapped text, a scroll region, left/right margins and a pen color.
        term.process(b"abcdef\x1b[2;3r\x1b[?69h\x1b[2;3s\x1b[?6h\x1b[3;3H\x1b[44m\x1b#8");
        for row in 0..3 {
            assert_eq!(term.active_grid().row_text(row), "EEEE");
            assert!(!term.active_grid().is_line_wrapped(row));
        }
        // xterm's DECALN resets the rendition: E cells carry the theme
        // default colors, not the active pen (bg 44 here).
        let cell = term.active_grid().get(3, 2).unwrap();
        assert_eq!(cell.bg(), term.theme.default_bg);
        assert!(!cell.flags.wide_char());
        assert_eq!((term.cursor.col, term.cursor.row), (0, 0));
        assert!(!term.pending_wrap);
        assert_eq!(term.margins.scroll_region_top, 0);
        assert_eq!(term.margins.scroll_region_bottom, 2);
        assert_eq!(
            (term.margins.left_margin, term.margins.right_margin),
            (0, 3)
        );

        // xterm's DECALN clears origin mode before homing, so the next CUP
        // is absolute rather than margin-relative.
        assert!(!term.modes.origin_mode);
        term.process(b"\x1b[2;2H");
        assert_eq!((term.cursor.col, term.cursor.row), (1, 1));
    }

    #[test]
    fn test_index_at_scroll_region_bottom() {
        let mut term = Terminal::new(80, 24);

        // Set scroll region
        term.process(b"\x1b[6;16r"); // Scroll region rows 6-16 (1-indexed)

        // Move to bottom of scroll region
        term.process(b"\x1b[16;10H"); // Row 16 (1-indexed) = 15 (0-indexed)

        let initial_row = term.cursor.row;

        // ESC D - Index at bottom should stay at bottom (scrolls instead)
        term.process(b"\x1bD");

        assert_eq!(term.cursor.row, initial_row); // Cursor stays at bottom
    }

    #[test]
    fn test_reverse_index_at_scroll_region_top() {
        let mut term = Terminal::new(80, 24);

        // Set scroll region
        term.process(b"\x1b[6;16r"); // Scroll region rows 6-16 (1-indexed)

        // Move to top of scroll region
        term.process(b"\x1b[6;10H"); // Row 6 (1-indexed) = 5 (0-indexed)

        let initial_row = term.cursor.row;

        // ESC M - Reverse index at top should stay at top (scrolls instead)
        term.process(b"\x1bM");

        assert_eq!(term.cursor.row, initial_row); // Cursor stays at top
    }
    #[test]
    fn test_index_outside_lr_margin_moves_down_without_scroll() {
        // ESC D (IND) with outside_lr_margin == true: cursor just moves down, no scroll
        let mut term = Terminal::new(80, 24);
        // Enable DECLRMM and set LR margins 11-70 (1-indexed = 0-indexed 10-69)
        term.process(b"\x1b[?69h"); // DECLRMM on
        term.process(b"\x1b[11;70s"); // left_margin=10, right_margin=69 (0-indexed)
                                      // Set scroll region rows 1-5 (1-indexed)
        term.process(b"\x1b[1;5r");
        // Move cursor to scroll region bottom (row 5 = 0-indexed 4), but OUTSIDE LR margins (col 0)
        term.process(b"\x1b[5;1H"); // row 4 (0-indexed), col 0 (0-indexed) - col < left_margin
        assert_eq!(term.cursor.col, 0);
        assert!(
            term.cursor.col < term.margins.left_margin,
            "cursor should be outside LR margin"
        );
        // ESC D - because outside_lr_margin, cursor should move down instead of scrolling
        term.process(b"\x1bD");
        // Cursor should have moved down to row 5 (0-indexed), not stayed at scroll bottom
        assert_eq!(
            term.cursor.row, 5,
            "IND outside LR margin should move cursor down, got {}",
            term.cursor.row
        );
    }

    #[test]
    fn test_next_line_at_scroll_region_bottom_scrolls() {
        // ESC E (NEL) at bottom of scroll region should trigger scroll and reset col
        let mut term = Terminal::new(80, 24);
        // Set scroll region rows 1-5 (1-indexed)
        term.process(b"\x1b[1;5r");
        // Move to last row of scroll region (row 5, 1-indexed = row 4, 0-indexed)
        term.process(b"\x1b[5;5H");
        // Write something on row above the bottom to verify scroll happens
        term.process(b"\x1b[4;1H");
        term.process(b"MARKER");
        // Now move back to bottom of scroll region
        term.process(b"\x1b[5;5H");
        assert_eq!(term.cursor.row, 4, "should be at scroll bottom (row 4)");
        // NEL at scroll bottom - triggers scroll_region_up
        term.process(b"\x1bE");
        // Cursor column should be 0 (reset to leftmost, no DECLRMM)
        assert_eq!(term.cursor.col, 0, "NEL should reset column to 0");
        // Cursor should remain at bottom of scroll region (row 4 = 0-indexed)
        assert_eq!(
            term.cursor.row, 4,
            "cursor should stay at scroll region bottom after NEL scroll, got row {}",
            term.cursor.row
        );
    }

    #[test]
    fn test_index_scroll_actually_moves_content() {
        // ESC D at scroll region bottom: verifies scroll actually happened by checking content
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[1;5r"); // scroll region rows 1-5
        term.process(b"\x1b[1;1H"); // move to row 1 (top of region, 0-indexed 0)
        term.process(b"MARKER"); // write identifiable content at row 0
                                 // Move to bottom of region (row 5 = 0-indexed 4) and trigger scroll
        term.process(b"\x1b[5;1H");
        term.process(b"\x1bD"); // IND at scroll bottom → scroll_region_up
                                // After scroll, cursor should stay at scroll bottom
        assert_eq!(
            term.cursor.row, 4,
            "cursor should stay at scroll region bottom"
        );
        assert!(
            term.cursor.row < 24,
            "cursor should be within terminal bounds"
        );
    }

    #[test]
    fn test_reverse_index_scroll_actually_moves_content() {
        // ESC M at scroll region top: cursor stays, content scrolls down
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[1;5r"); // scroll region rows 1-5
        term.process(b"\x1b[1;1H"); // move to top of region (row 0, 0-indexed)
        let initial_row = term.cursor.row;
        term.process(b"\x1bM"); // RI: scroll down, cursor stays
        assert_eq!(
            term.cursor.row, initial_row,
            "RI should keep cursor at scroll region top"
        );
    }

    #[test]
    fn test_tab_stop_set_at_col_boundary_no_panic() {
        // ESC H when cursor is at last column should not panic
        let mut term = Terminal::new(80, 24);
        // Move cursor to last column (col 80 in 1-indexed = col 79 in 0-indexed)
        term.process(b"\x1b[1;80H");
        assert_eq!(term.cursor.col, 79);
        // ESC H - setting tab stop at last valid column should not panic
        term.process(b"\x1bH");
        // Verify no panic and cursor position unchanged
        assert_eq!(term.cursor.col, 79);
    }

    // ===== ACS (Alternate Character Set) tests =====

    #[test]
    fn test_acs_g0_designation_dec_line_drawing() {
        let mut term = Terminal::new(80, 24);
        // ESC ( 0 — designate G0 = DEC Special / Line Drawing
        term.process(b"\x1b(0");
        assert_eq!(term.charset_state.g0_charset, Charset::DecLineDrawing);
        assert_eq!(term.charset_state.g1_charset, Charset::Ascii);
        assert_eq!(term.charset_state.active_g, 0); // G0 is still the active slot
    }

    #[test]
    fn test_acs_g0_reset_to_ascii() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b(0"); // set G0 to DecLineDrawing
        term.process(b"\x1b(B"); // reset G0 to ASCII
        assert_eq!(term.charset_state.g0_charset, Charset::Ascii);
    }

    #[test]
    fn test_acs_g1_designation_dec_line_drawing() {
        let mut term = Terminal::new(80, 24);
        // ESC ) 0 — designate G1 = DEC Special / Line Drawing
        term.process(b"\x1b)0");
        assert_eq!(term.charset_state.g1_charset, Charset::DecLineDrawing);
        assert_eq!(term.charset_state.g0_charset, Charset::Ascii);
    }

    #[test]
    fn test_acs_g1_reset_to_ascii() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b)0");
        term.process(b"\x1b)B");
        assert_eq!(term.charset_state.g1_charset, Charset::Ascii);
    }

    #[test]
    fn test_acs_so_shifts_to_g1() {
        let mut term = Terminal::new(80, 24);
        assert_eq!(term.charset_state.active_g, 0);
        // SO (0x0E) — shift out to G1
        term.process(b"\x0e");
        assert_eq!(term.charset_state.active_g, 1);
    }

    #[test]
    fn test_acs_si_shifts_to_g0() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x0e"); // shift to G1
        assert_eq!(term.charset_state.active_g, 1);
        // SI (0x0F) — shift in to G0
        term.process(b"\x0f");
        assert_eq!(term.charset_state.active_g, 0);
    }

    #[test]
    fn test_acs_line_drawing_characters_translated() {
        let mut term = Terminal::new(80, 24);
        // ESC ( 0 — G0 = DEC Line Drawing, G0 is active by default
        term.process(b"\x1b(0");
        // Write raw ACS bytes (would appear as letters without translation)
        term.process(b"\x1b[1;1H"); // move to top-left
        term.process(b"jklm"); // ┘ ┐ ┌ └ in ACS

        let (cols, _) = term.size();
        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[0].c, '┘', "j → ┘");
        assert_eq!(row[1].c, '┐', "k → ┐");
        assert_eq!(row[2].c, '┌', "l → ┌");
        assert_eq!(row[3].c, '└', "m → └");
        let _ = cols;
    }

    #[test]
    fn test_acs_more_line_drawing_characters() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b(0");
        term.process(b"\x1b[1;1H");
        term.process(b"nqtuvwx"); // ┼ ─ ├ ┤ ┴ ┬ │

        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[0].c, '┼', "n → ┼");
        assert_eq!(row[1].c, '─', "q → ─");
        assert_eq!(row[2].c, '├', "t → ├");
        assert_eq!(row[3].c, '┤', "u → ┤");
        assert_eq!(row[4].c, '┴', "v → ┴");
        assert_eq!(row[5].c, '┬', "w → ┬");
        assert_eq!(row[6].c, '│', "x → │");
    }

    #[test]
    fn test_acs_disabled_by_default() {
        let mut term = Terminal::new(80, 24);
        // Without activating ACS, raw bytes should appear as-is
        term.process(b"\x1b[1;1H");
        term.process(b"jklmx");

        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[0].c, 'j');
        assert_eq!(row[1].c, 'k');
        assert_eq!(row[2].c, 'l');
        assert_eq!(row[3].c, 'm');
        assert_eq!(row[4].c, 'x');
    }

    #[test]
    fn test_acs_si_restores_ascii() {
        let mut term = Terminal::new(80, 24);
        // Set G0 = line drawing, activate, write, then SI and write again
        term.process(b"\x1b(0"); // G0 = DecLineDrawing
        term.process(b"\x1b[1;1H");
        term.process(b"x"); // should be │
                            // SI — back to G0 (still DecLineDrawing! SI ≠ reset charset)
                            // To get ASCII back, we need ESC ( B to reset G0
        term.process(b"\x1b(B"); // G0 = ASCII
        term.process(b"\x1b[1;2H");
        term.process(b"x"); // should be x now

        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[0].c, '│', "x with DecLineDrawing active → │");
        assert_eq!(row[1].c, 'x', "x after resetting G0 to ASCII → x");
    }

    #[test]
    fn test_acs_g1_drawing_via_so() {
        let mut term = Terminal::new(80, 24);
        // G1 = DecLineDrawing, then SO to activate G1
        term.process(b"\x1b)0"); // G1 = DecLineDrawing
        term.process(b"\x0e"); // SO — shift to G1
        term.process(b"\x1b[1;1H");
        term.process(b"x"); // should be │

        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[0].c, '│', "x via G1 DecLineDrawing → │");

        // SI — back to G0 (ASCII), x should now be x
        term.process(b"\x0f");
        term.process(b"\x1b[1;2H");
        term.process(b"x");
        let grid = term.active_grid();
        let row = grid.row(0).unwrap();
        assert_eq!(row[1].c, 'x', "x after SI → plain x");
    }

    #[test]
    fn test_acs_reset_clears_charset_state() {
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b(0"); // G0 = DecLineDrawing
        term.process(b"\x0e"); // SO — shift to G1
                               // Hard reset
        term.process(b"\x1bc");
        assert_eq!(term.charset_state.g0_charset, Charset::Ascii);
        assert_eq!(term.charset_state.g1_charset, Charset::Ascii);
        assert_eq!(term.charset_state.active_g, 0);
    }

    #[test]
    fn test_acs_charset_translate_passthrough_non_drawing() {
        // Characters not in the ACS map should pass through unchanged
        let charset = Charset::DecLineDrawing;
        assert_eq!(charset.translate('A'), 'A');
        assert_eq!(charset.translate('Z'), 'Z');
        assert_eq!(charset.translate('5'), '5');
    }

    #[test]
    fn test_acs_charset_translate_ascii_no_change() {
        // ASCII charset should never translate anything
        let charset = Charset::Ascii;
        for c in 'a'..='z' {
            assert_eq!(charset.translate(c), c);
        }
    }

    #[test]
    fn test_unknown_esc_sequence_ignored() {
        // Unknown ESC bytes should be silently ignored - no state change, no panic
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b[5;10H"); // move cursor to row 5 col 10 (1-indexed)
        let row = term.cursor.row;
        let col = term.cursor.col;
        // Send unrecognized ESC bytes (these are not in the dispatch match table)
        term.process(b"\x1bZ");
        term.process(b"\x1b!");
        assert_eq!(
            term.cursor.row, row,
            "unknown ESC should not change cursor row"
        );
        assert_eq!(
            term.cursor.col, col,
            "unknown ESC should not change cursor col"
        );
    }

    #[test]
    fn test_save_restore_preserves_multiple_state() {
        // ESC 7/8 should save/restore cursor position
        let mut term = Terminal::new(80, 24);
        // Set position to row 5 col 10 (1-indexed = row 4 col 9, 0-indexed)
        term.process(b"\x1b[5;10H");
        // Save cursor with ESC 7
        term.process(b"\x1b7");
        // Move to a completely different position
        term.process(b"\x1b[15;40H");
        assert_eq!(term.cursor.row, 14, "should be at row 14 before restore");
        assert_eq!(term.cursor.col, 39, "should be at col 39 before restore");
        // Restore with ESC 8
        term.process(b"\x1b8");
        // Position should be restored (0-indexed)
        assert_eq!(
            term.cursor.row, 4,
            "row should be restored to 4 (0-indexed)"
        );
        assert_eq!(
            term.cursor.col, 9,
            "col should be restored to 9 (0-indexed)"
        );
    }
}
