//! Mode-related CSI sequence handling (SM/RM)
//!
//! Capability boundary (ARC-002): ANSI SM/RM (IRM 4, LNM 20) is a free
//! function over the mode flags and the event broker. The DEC private-mode
//! table (DECSET/DECRST) stays on `Terminal`: its arms orchestrate several
//! sub-structs at once — the alt-screen trio swaps grids and cursors and
//! flushes pending trigger rows, 1048 saves/restores cursor + pen, and
//! 2026 flushes the synchronized-update buffer through `process`.

use crate::mouse::{MouseEncoding, MouseMode};
use crate::terminal::{EventBroker, Terminal, TerminalModes};
use vte::Params;

/// ANSI SM (`enabled`) / RM: IRM (4) and LNM (20). Emits `ModeChanged`
/// only when the mode actually changes; other params are ignored.
fn set_ansi_mode(modes: &mut TerminalModes, events: &mut EventBroker, param: u16, enabled: bool) {
    let (flag, name) = match param {
        4 => (&mut modes.insert_mode, "insert_mode"),
        20 => (
            &mut modes.line_feed_new_line_mode,
            "line_feed_new_line_mode",
        ),
        _ => return,
    };
    if *flag != enabled {
        *flag = enabled;
        events.push(crate::terminal::TerminalEvent::ModeChanged(
            name.to_string(),
            enabled,
        ));
    }
}

/// Every DEC private mode the terminal implements (DECSET/DECRST params,
/// ARC-009). The set/reset arms of [`Terminal::set_dec_private_mode`] are
/// this list; adding a mode means one arm there plus one label arm in
/// [`Terminal::dec_mode_label`]. Drives the set/reset/report symmetry test.
#[cfg(test)]
pub(crate) const DEC_PRIVATE_MODES: &[u16] = &[
    1, 6, 7, 9, 25, 47, 69, 80, 1000, 1002, 1003, 1004, 1005, 1006, 1015, 1047, 1048, 1049, 2004,
    2026, 2032,
];

impl Terminal {
    pub(crate) fn handle_csi_mode(&mut self, action: char, params: &Params, intermediates: &[u8]) {
        let private = intermediates.contains(&b'?');

        // Specialized handling for synchronized updates to ensure the sequence itself is processed
        // even if buffering is active
        let mut is_sync_update = false;
        if private {
            for param_slice in params {
                if param_slice.first() == Some(&2026) {
                    is_sync_update = true;
                    break;
                }
            }
        }

        if is_sync_update {
            self.sync_state.synchronized_updates = false;
            self.handle_csi_mode_impl(action, params, intermediates);
            // We do NOT restore synchronized_updates here because handle_csi_mode_impl
            // just set it to its new intended value (true for SM, false for RM).
        } else {
            self.handle_csi_mode_impl(action, params, intermediates);
        }
    }

    fn handle_csi_mode_impl(&mut self, action: char, params: &Params, intermediates: &[u8]) {
        let private = intermediates.contains(&b'?');
        match action {
            'h' => {
                // Set Mode (SM / DECSET)
                for param_slice in params {
                    let param = param_slice.first().copied().unwrap_or(0);
                    if private {
                        self.handle_decset(param);
                    } else {
                        set_ansi_mode(&mut self.modes, &mut self.events, param, true);
                    }
                }
            }
            'l' => {
                // Reset Mode (RM / DECRST)
                for param_slice in params {
                    let param = param_slice.first().copied().unwrap_or(0);
                    if private {
                        self.handle_decrst(param);
                    } else {
                        set_ansi_mode(&mut self.modes, &mut self.events, param, false);
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn handle_decset(&mut self, param: u16) {
        let old_label = self.dec_mode_label(param);
        self.set_dec_private_mode(param, true);
        let new_label = self.dec_mode_label(param);
        emit_mode_changed(&mut self.events, param, old_label, new_label, true);
    }

    pub(crate) fn handle_decrst(&mut self, param: u16) {
        let old_label = self.dec_mode_label(param);
        self.set_dec_private_mode(param, false);
        let new_label = self.dec_mode_label(param);
        emit_mode_changed(&mut self.events, param, old_label, new_label, false);
    }

    /// The current value label of one DEC private mode — the single copy of
    /// the mode table's read side, used for change detection around
    /// [`set_dec_private_mode`]. `None` = unrecognized. 1048 (save/restore)
    /// is an action, not a persistent mode, so it labels `None`.
    pub(crate) fn dec_mode_label(&self, param: u16) -> Option<String> {
        match param {
            1 => Some(format!("app_cursor:{}", self.modes.application_cursor)),
            6 => Some(format!("origin:{}", self.modes.origin_mode)),
            7 => Some(format!("wrap:{}", self.modes.auto_wrap)),
            25 => Some(format!("cursor_visible:{}", self.cursor.visible)),
            69 => Some(format!("lr_margins:{}", self.margins.use_lr_margins)),
            9 | 1000 | 1002 | 1003 => Some(format!("mouse:{:?}", self.modes.mouse_mode)),
            1005 | 1006 | 1015 => Some(format!("mouse_enc:{:?}", self.modes.mouse_encoding)),
            47 | 1047 | 1049 => Some(format!("alt_screen:{}", self.alt_screen_active)),
            1004 => Some(format!("focus_tracking:{}", self.modes.focus_tracking)),
            2004 => Some(format!("bracketed_paste:{}", self.modes.bracketed_paste)),
            2026 => Some(format!(
                "sync_updates:{}",
                self.sync_state.synchronized_updates
            )),
            80 => Some(format!("sixel_display:{}", self.modes.sixel_display_mode)),
            2032 => Some(format!("drop_target:{}", self.modes.drop_target_reporting)),
            _ => None,
        }
    }

    /// Apply one DEC private mode — DECSET when `enabled`, DECRST when not —
    /// the single copy of the mode table's write side. Asymmetric modes keep
    /// an explicit per-direction body: mouse selection/encoding (each set
    /// param picks its own value, every reset lands on Off/Default), the
    /// alt-screen trio, and the synchronized-update flush on reset.
    pub(crate) fn set_dec_private_mode(&mut self, param: u16, enabled: bool) {
        match param {
            1 => self.modes.application_cursor = enabled,
            6 => {
                // Origin mode homes the cursor in both directions.
                self.modes.origin_mode = enabled;
                self.pending_wrap = false;
                // Home: the region's corner when origin mode confines to it
                let top = if enabled {
                    self.margins.scroll_region_top
                } else {
                    0
                };
                self.cursor.goto(self.margins.return_col(0, enabled), top);
            }
            7 => {
                self.modes.auto_wrap = enabled;
                if !enabled {
                    self.pending_wrap = false;
                }
            }
            25 => self.cursor.visible = enabled,
            69 => {
                self.margins.use_lr_margins = enabled;
                if !enabled {
                    self.pending_wrap = false;
                    self.margins.left_margin = 0;
                    self.margins.right_margin = self.size().0.saturating_sub(1);
                }
            }
            9 if enabled => self.modes.mouse_mode = MouseMode::X10,
            1000 if enabled => self.modes.mouse_mode = MouseMode::Normal,
            1002 if enabled => self.modes.mouse_mode = MouseMode::ButtonEvent,
            1003 if enabled => self.modes.mouse_mode = MouseMode::AnyEvent,
            9 | 1000 | 1002 | 1003 => self.modes.mouse_mode = MouseMode::Off,
            1005 if enabled => self.modes.mouse_encoding = MouseEncoding::Utf8,
            1006 if enabled => self.modes.mouse_encoding = MouseEncoding::Sgr,
            1015 if enabled => self.modes.mouse_encoding = MouseEncoding::Urxvt,
            1005 | 1006 | 1015 => self.modes.mouse_encoding = MouseEncoding::Default,
            47 => {
                if enabled {
                    self.enter_alt_screen(false);
                } else {
                    self.exit_alt_screen(false);
                }
            }
            1047 => {
                if enabled {
                    self.enter_alt_screen(true);
                } else {
                    self.exit_alt_screen(true);
                }
            }
            1048 => {
                if enabled {
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            1049 => {
                // xterm treats 1049 as "save cursor as in DECSC" before
                // switching to the alternate screen and "restore cursor as in
                // DECRC" after switching back. Each screen has its own slot,
                // so the entry save is the primary's and nothing done on the
                // alternate screen replaces it; a second 1049h saves into the
                // alternate screen's slot and clears the screen again.
                if enabled {
                    self.save_cursor();
                    if self.alt_screen_active {
                        self.alt_grid.clear();
                        self.triggers.drop_alt_highlights();
                        self.pending_wrap = false;
                        self.invalidate_visible_screen();
                    } else {
                        // Not `use_alt_screen`: the sequence leaves the
                        // cursor where it is, as modes 47 and 1047 do.
                        self.enter_alt_screen(true);
                    }
                } else {
                    self.use_primary_screen();
                    self.restore_cursor();
                }
            }
            1004 => self.modes.focus_tracking = enabled,
            2004 => self.modes.bracketed_paste = enabled,
            2026 => {
                self.sync_state.synchronized_updates = enabled;
                if !enabled {
                    self.sync_state.sync_update_explicitly_disabled = true;
                    // The entry point running this parse delivers the events
                    self.replay_synchronized_buffer();
                }
            }
            80 => self.modes.sixel_display_mode = enabled,
            2032 => self.modes.drop_target_reporting = enabled,
            _ => {
                crate::debug_log!(
                    "CSI",
                    "Unsupported {}: {}",
                    if enabled { "DECSET" } else { "DECRST" },
                    param
                );
            }
        }
    }
}

/// Push the ModeChanged event when the mode's label actually moved —
/// the shared tail of DECSET/DECRST. The alt-screen trio (47/1047/1049)
/// emits from the screen-switch helpers instead.
fn emit_mode_changed(
    events: &mut EventBroker,
    param: u16,
    old_label: Option<String>,
    new_label: Option<String>,
    enabled: bool,
) {
    if old_label == new_label || matches!(param, 47 | 1047 | 1049) {
        return;
    }
    use crate::terminal::TerminalEvent;
    let mode_name = match param {
        1 => "application_cursor",
        4 => "insert_mode",
        6 => "origin_mode",
        7 => "auto_wrap",
        20 => "line_feed_new_line_mode",
        25 => "cursor_visible",
        69 => "lr_margins",
        9 => "mouse_x10",
        1000 => "mouse_normal",
        1002 => "mouse_button_event",
        1003 => "mouse_any_event",
        1004 => "focus_tracking",
        1005 => "mouse_utf8",
        1006 => "mouse_sgr",
        1015 => "mouse_urxvt",
        1049 => "alternate_screen",
        2004 => "bracketed_paste",
        2026 => "synchronized_updates",
        80 => "sixel_display_mode",
        2032 => "drop_target_reporting",
        _ => "unknown",
    };
    events.push(TerminalEvent::ModeChanged(mode_name.to_string(), enabled));
}
