//! VTE Perform trait implementation for Terminal
//!
//! This module implements the `vte::Perform` trait, which is the primary
//! interface between the terminal parser and the terminal state.
//! Most methods here delegate to specialized handlers in other modules.

use crate::debug;
use crate::terminal::sequences::dcs::{dcs_hook, dcs_put};
use crate::terminal::{BellEvent, Terminal, TerminalEvent};
use vte::{Params, Perform};

impl Perform for Terminal {
    fn print(&mut self, c: char) {
        // REP repeats the most recently printed character; tracked
        // for every print, ASCII or not.
        self.charset_state.rep_char = Some(c);
        // Printable ASCII is collected and written as a run (see
        // `Terminal::flush_print_run`); everything else flushes the run
        // first, so the grid sees the characters in stream order.
        if matches!(c, ' '..='~') {
            self.parse_buffers.print_run.push(c as u8);
            return;
        }
        self.flush_print_run();
        debug::log_print(c, self.cursor.col, self.cursor.row);

        // Fast path for the Kitty TGP placeholder character (U+10EEEE):
        // these cells encode image IDs, not text, so Unicode normalization
        // is pure waste. The combining-diacritic fast path lives in
        // `write_char` where the target cell is in scope.
        if c == crate::graphics::placeholder::PLACEHOLDER_CHAR {
            self.write_char(c);
            return;
        }

        // ASCII is a fixed point of every Unicode normalization form, so
        // plain ASCII can skip the normalization pass entirely.
        if c.is_ascii() {
            self.write_char(c);
            return;
        }

        // Apply Unicode normalization if configured
        if !self.unicode_state.normalization_form.is_none() {
            let normalized = self.unicode_state.normalization_form.normalize_char(c);
            let mut chars = normalized.chars();
            if let Some(first) = chars.next() {
                self.write_char(first);
                for ch in chars {
                    self.write_char(ch);
                }
            }
        } else {
            self.write_char(c);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.charset_state.rep_char = None;
        self.flush_print_run();
        self.charset_state.printed_in_last_column = false;
        debug::log_execute(byte);
        match byte {
            b'\n' | b'\x0b' | b'\x0c' => self.write_char('\n'),
            b'\r' => self.write_char('\r'),
            b'\t' => self.write_char('\t'),
            b'\x08' => self.write_char('\x08'),
            b'\x05' => {
                // ENQ (Enquiry) - send answerback string if configured
                if let Some(ref answerback) = self.title_state.answerback_string {
                    self.response_buffer
                        .extend_from_slice(answerback.as_bytes());
                }
            }
            b'\x07' => {
                // Bell - increment counter for visual bell support
                self.progress_state.bell_count = self.progress_state.bell_count.wrapping_add(1);
                // Also increment in session variables for badge evaluation
                self.badge_state.session_variables.increment_bell_count();
                self.badge_state.changed = true;
                // Add bell event based on volume settings
                let event = if self.bell_volumes.warning > 0 {
                    BellEvent::WarningBell(self.bell_volumes.warning)
                } else {
                    BellEvent::VisualBell
                };
                self.events.push_bell(event.clone());
                self.events.push(TerminalEvent::BellRang(event));
            }
            0x0E => {
                // SO — Shift Out: switch active charset to G1
                self.charset_state.active_g = 1;
            }
            0x0F => {
                // SI — Shift In: switch active charset to G0
                self.charset_state.active_g = 0;
            }
            _ => {}
        }
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.charset_state.rep_char = None;
        self.flush_print_run();
        dcs_hook(
            &mut self.dcs_state,
            &self.security_state,
            self.graphics.sixel_limits,
            params,
            intermediates,
            ignore,
            action,
        );
    }

    fn put(&mut self, byte: u8) {
        self.flush_print_run();
        dcs_put(&mut self.dcs_state, byte);
    }

    fn unhook(&mut self) {
        self.flush_print_run();
        self.dcs_unhook();
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        self.charset_state.rep_char = None;
        self.flush_print_run();
        self.osc_dispatch_impl(params, bell_terminated);
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        self.flush_print_run();
        // SGR moves nothing, so a mark still joins the character before it.
        if action != 'm' || !intermediates.is_empty() {
            self.charset_state.printed_in_last_column = false;
        }
        self.csi_dispatch_impl(params, intermediates, ignore, action);
        // REP (just dispatched) read it; nothing after a sequence repeats.
        self.charset_state.rep_char = None;
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        self.charset_state.rep_char = None;
        self.flush_print_run();
        self.charset_state.printed_in_last_column = false;
        self.esc_dispatch_impl(intermediates, ignore, byte);
    }
}
