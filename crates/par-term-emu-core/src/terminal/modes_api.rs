//! VT mode accessors and alternate-screen switching (ARC-003): mouse/focus/
//! paste/insert/LNM modes, DECSC/DECRC, margins, cursor style, and tab stops.

use super::Terminal;
use crate::color::Color;
use crate::cursor::CursorStyle;
use crate::debug;
use crate::graphics::PlacementBuffer;
use crate::mouse::{MouseEncoding, MouseMode};
use crate::terminal::replay_snapshot::SavedDecState;

impl Terminal {
    /// Queue the answer to a query the host made through the API, for
    /// [`drain_responses`](Self::drain_responses). An answer that would take
    /// the undrained replies past the parser's bound is dropped whole.
    pub fn push_query_reply(&mut self, reply: &[u8]) {
        if self.response_buffer.len() + reply.len() <= super::MAX_RESPONSE_BYTES {
            self.response_buffer.extend_from_slice(reply);
        }
    }

    /// Set cursor style programmatically (bypasses DECSCUSR parsing)
    /// Use this when the terminal emulator's UI settings change the cursor style,
    /// rather than sending DECSCUSR escape sequences to the PTY.
    pub fn set_cursor_style(&mut self, style: CursorStyle) {
        self.cursor.set_style(style);
    }

    /// Check if alternate screen is active
    pub fn is_alt_screen_active(&self) -> bool {
        self.alt_screen_active
    }

    /// Switch to alternate screen. It gets back the cursor position it was
    /// left with. This is the screen API's behavior; the escape sequences
    /// leave the cursor in place.
    pub fn use_alt_screen(&mut self) {
        if !self.alt_screen_active {
            let kept = self.alt_cursor;
            self.enter_alt_screen(true);
            (self.cursor.col, self.cursor.row) = (kept.col, kept.row);
        }
    }

    /// Switch to primary screen, bringing back the cursor position it had
    /// when it was left.
    pub fn use_primary_screen(&mut self) {
        if self.alt_screen_active {
            let kept = self.alt_cursor;
            self.exit_alt_screen(false);
            (self.cursor.col, self.cursor.row) = (kept.col, kept.row);
        }
    }

    /// Enter the alternate screen buffer (DECSET 47/1047/1049).
    /// `clear_alt` blanks the alternate grid on entry (1047/1049); mode 47
    /// preserves the alternate screen's prior contents. The cursor is shared
    /// and stays put (modes 47/1047); `alt_cursor` records where this screen
    /// was left. No-op when already on the alternate screen — xterm does not
    /// nest alt screens.
    pub(super) fn enter_alt_screen(&mut self, clear_alt: bool) {
        if !self.alt_screen_active {
            // Pending trigger rows index the primary grid; scan them before
            // the visible grid swaps underneath (ARC-064).
            self.flush_pending_trigger_rows();
            // Symmetric with exit: a REP pending on the primary's last
            // printed character must not fire on the alternate screen.
            // Parser-driven switches clear it per dispatch (xterm).
            self.charset_state.rep_char = None;
            debug::log_screen_switch(true, "use_alt_screen");
            self.alt_cursor = self.cursor;
            self.alt_screen_active = true;
            let had_flags = self.keyboard_state.keyboard_flags != 0;
            self.keyboard_state.enter_alternate();
            if had_flags {
                self.events
                    .push(crate::terminal::TerminalEvent::ModeChanged(
                        "keyboard_protocol".to_string(),
                        false,
                    ));
            }
            self.graphics
                .graphics_store
                .set_active_buffer(PlacementBuffer::Alternate);
            self.pending_wrap = false;
            if clear_alt {
                // Clear the alternate screen buffer to ensure it starts blank
                self.clear_alternate_screen();
                self.triggers.drop_alt_highlights();
            }
            self.invalidate_visible_screen();
            // Notify about alt screen entry
            self.events
                .push(crate::terminal::TerminalEvent::ModeChanged(
                    "alternate_screen".to_string(),
                    true,
                ));
        }
    }

    /// Leave the alternate screen buffer (DECRST 47/1047/1049).
    /// `clear_alt` blanks the alternate grid before returning (1047); mode 47
    /// leaves its contents intact. No-op when already on the primary screen.
    pub(super) fn exit_alt_screen(&mut self, clear_alt: bool) {
        if self.alt_screen_active {
            // Pending trigger rows index the alternate grid; scan them
            // before the visible grid swaps back (ARC-064).
            self.flush_pending_trigger_rows();
            // A REP pending from the alternate screen's last printed
            // character must not fire on the primary screen. Parser-driven
            // switches already clear it (every csi/esc dispatch does); this
            // covers the programmatic API path, which skips the parser.
            self.charset_state.rep_char = None;
            debug::log_screen_switch(false, "use_primary_screen");
            if clear_alt {
                self.clear_alternate_screen();
                self.triggers.drop_alt_highlights();
            }
            self.alt_cursor = self.cursor;
            self.alt_screen_active = false;
            self.graphics
                .graphics_store
                .set_active_buffer(PlacementBuffer::Primary);
            self.pending_wrap = false;
            self.invalidate_visible_screen();
            // The alternate screen's keyboard flags and stack go with it, so a
            // program that ends without its pop leaves none on in the shell.
            let had_flags = self.keyboard_state.keyboard_flags != 0;
            self.keyboard_state.leave_alternate();
            let has_flags = self.keyboard_state.keyboard_flags != 0;
            if had_flags != has_flags {
                self.events
                    .push(crate::terminal::TerminalEvent::ModeChanged(
                        "keyboard_protocol".to_string(),
                        has_flags,
                    ));
            }
            // Also reset modifyOtherKeys mode
            if self.keyboard_state.modify_other_keys_mode != 0 {
                self.keyboard_state.modify_other_keys_mode = 0;
                self.events
                    .push(crate::terminal::TerminalEvent::ModeChanged(
                        "modify_other_keys".to_string(),
                        false,
                    ));
            }
            // And focus tracking
            if self.modes.focus_tracking {
                self.modes.focus_tracking = false;
                self.events
                    .push(crate::terminal::TerminalEvent::ModeChanged(
                        "focus_tracking".to_string(),
                        false,
                    ));
            }
            // Notify about alt screen exit
            self.events
                .push(crate::terminal::TerminalEvent::ModeChanged(
                    "alternate_screen".to_string(),
                    false,
                ));
        }
    }

    /// Get mouse mode
    pub fn mouse_mode(&self) -> MouseMode {
        self.modes.mouse_mode
    }

    /// Set mouse mode
    pub fn set_mouse_mode(&mut self, mode: MouseMode) {
        self.modes.mouse_mode = mode;
    }

    /// Get mouse encoding
    pub fn mouse_encoding(&self) -> MouseEncoding {
        self.modes.mouse_encoding
    }

    /// Set mouse encoding
    pub fn set_mouse_encoding(&mut self, encoding: MouseEncoding) {
        self.modes.mouse_encoding = encoding;
    }

    /// Check if Sixel display mode (DECSDM, DECSET 80) is set.
    pub fn sixel_display_mode(&self) -> bool {
        self.modes.sixel_display_mode
    }

    /// Check if DECSACE selects the stream extent for DECCARA and DECRARA.
    pub fn attribute_change_extent_is_stream(&self) -> bool {
        self.modes.attribute_change_extent == super::AttributeChangeExtent::Stream
    }

    /// Check if focus tracking is enabled
    pub fn focus_tracking(&self) -> bool {
        self.modes.focus_tracking
    }

    /// Set focus tracking
    pub fn set_focus_tracking(&mut self, enabled: bool) {
        self.modes.focus_tracking = enabled;
    }

    /// Save current cursor state
    pub fn save_cursor(&mut self) {
        let dec = SavedDecState {
            g0_charset: self.charset_state.g0_charset,
            g1_charset: self.charset_state.g1_charset,
            active_g: self.charset_state.active_g,
            pending_wrap: self.pending_wrap,
            origin_mode: self.modes.origin_mode,
            char_protected: self.modes.char_protected,
        };
        let screen = usize::from(self.alt_screen_active);
        self.saved_state[screen].save(&self.cursor, &self.attrs, dec);
    }

    /// Restore previously saved cursor state
    pub fn restore_cursor(&mut self) {
        let screen = usize::from(self.alt_screen_active);
        let dec = self.saved_state[screen].restore(&mut self.cursor, &mut self.attrs);
        self.charset_state.g0_charset = dec.g0_charset;
        self.charset_state.g1_charset = dec.g1_charset;
        self.charset_state.active_g = dec.active_g;
        self.modes.char_protected = dec.char_protected;
        // Set directly: the DECSET path homes the cursor, and the saved
        // position is already absolute.
        self.modes.origin_mode = dec.origin_mode;
        // The screen may have shrunk since the save, and under origin mode
        // the margins bound the position, as in xterm.
        let (cols, rows) = self.size();
        let mut last_col = cols.saturating_sub(1);
        let mut last_row = rows.saturating_sub(1);
        if dec.origin_mode {
            last_row = last_row.min(self.margins.scroll_region_bottom);
            if self.margins.use_lr_margins {
                last_col = last_col.min(self.margins.right_margin);
            }
        }
        self.cursor.col = self.cursor.col.min(last_col);
        self.cursor.row = self.cursor.row.min(last_row);
        // A wrap can only be pending where printing would set one.
        self.pending_wrap = dec.pending_wrap
            && self.modes.auto_wrap
            && (self.cursor.col + 1 == cols
                || (self.margins.use_lr_margins && self.cursor.col == self.margins.right_margin));
    }

    /// Check if bracketed paste is enabled
    pub fn bracketed_paste(&self) -> bool {
        self.modes.bracketed_paste
    }

    /// Check if drop-target reporting is enabled (DECSET 2032): the host
    /// terminal reports each file dropped onto this program's pane as
    /// `CSI ? 2032 ; col ; row n` (1-based pane-grid coordinates) ahead of
    /// its normal drop handling.
    pub fn drop_target_reporting(&self) -> bool {
        self.modes.drop_target_reporting
    }

    /// Set bracketed paste mode
    pub fn set_bracketed_paste(&mut self, enabled: bool) {
        self.modes.bracketed_paste = enabled;
    }

    /// Check if reverse video mode is enabled (DECSCNM)
    pub fn reverse_video(&self) -> bool {
        self.modes.reverse_video
    }

    /// Check if bold brightening is enabled
    /// When enabled, bold text with ANSI colors 0-7 brightens to 8-15
    pub fn bold_brightening(&self) -> bool {
        self.host.bold_brightening
    }

    /// Set bold brightening mode
    pub fn set_bold_brightening(&mut self, enabled: bool) {
        self.host.bold_brightening = enabled;
    }

    /// Get auto-wrap mode state
    pub fn auto_wrap_mode(&self) -> bool {
        self.modes.auto_wrap
    }

    /// Get origin mode state
    pub fn origin_mode(&self) -> bool {
        self.modes.origin_mode
    }

    /// Get application cursor mode state
    pub fn application_cursor(&self) -> bool {
        self.modes.application_cursor
    }

    /// Get application keypad mode state (DECPAM/DECPNM)
    pub fn application_keypad(&self) -> bool {
        self.modes.application_keypad
    }

    /// Get current scroll region (top, bottom)
    pub fn scroll_region(&self) -> (usize, usize) {
        (
            self.margins.scroll_region_top,
            self.margins.scroll_region_bottom,
        )
    }

    /// Get left and right margins
    pub fn left_right_margins(&self) -> (usize, usize) {
        (self.margins.left_margin, self.margins.right_margin)
    }

    /// Get ANSI color by index
    pub fn get_ansi_color(&self, index: usize) -> Option<Color> {
        self.theme.ansi_palette.get(index).cloned()
    }

    /// Get insert mode (IRM) state
    pub fn insert_mode(&self) -> bool {
        self.modes.insert_mode
    }

    /// Get line feed/new line mode (LNM) state
    pub fn line_feed_new_line_mode(&self) -> bool {
        self.modes.line_feed_new_line_mode
    }

    // === Tab Stop Management ===

    /// Get all tab stop positions
    pub fn get_tab_stops(&self) -> Vec<usize> {
        self.tab_stops
            .iter()
            .enumerate()
            .filter(|(_, &set)| set)
            .map(|(i, _)| i)
            .collect()
    }

    /// Set a tab stop at the specified column
    pub fn set_tab_stop(&mut self, col: usize) {
        if col < self.tab_stops.len() {
            self.tab_stops[col] = true;
        }
    }

    /// Clear a tab stop at the specified column
    pub fn clear_tab_stop(&mut self, col: usize) {
        if col < self.tab_stops.len() {
            self.tab_stops[col] = false;
        }
    }

    /// Clear all tab stops
    pub fn clear_all_tab_stops(&mut self) {
        for set in self.tab_stops.iter_mut() {
            *set = false;
        }
    }
}

#[cfg(test)]
mod accessor_tests {
    use crate::terminal::Terminal;

    #[test]
    fn reads_sixel_display_mode_and_attribute_change_extent() {
        let mut term = Terminal::new(20, 4);
        assert!(!term.sixel_display_mode());
        assert!(!term.attribute_change_extent_is_stream());
        term.process(b"\x1b[?80h\x1b[1*x");
        assert!(term.sixel_display_mode());
        assert!(term.attribute_change_extent_is_stream());
        term.process(b"\x1b[?80l\x1b[2*x");
        assert!(!term.sixel_display_mode());
        assert!(!term.attribute_change_extent_is_stream());
    }
}
