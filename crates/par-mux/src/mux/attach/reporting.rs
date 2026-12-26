//! What each pane asked the host to report, for a passthrough pane switch.
//! The reporting of the pane being left is taken back, and returning to a
//! pane sets its own again, so its shadow keeps reading its output while it
//! is hidden. A replay carries none of this.

use super::*;
use std::collections::HashMap;

/// The report modes the core terminal does not track.
#[derive(Debug, Default)]
pub(super) struct HostModes {
    /// Parameter bytes of the `CSI ?` sequence being read.
    params: Vec<u8>,
    state: Scan,
    /// Pixel mouse (1016), in-band resize (2048), color scheme (2031).
    on: [bool; 3],
}

const MODES: [&[u8]; 3] = [b"1016", b"2048", b"2031"];

#[derive(Debug, Default, Clone, Copy)]
enum Scan {
    #[default]
    Ground,
    Escape,
    Csi,
    Private,
}

impl HostModes {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (_, 0x1b) => Scan::Escape,
                (Scan::Escape, b'[') => Scan::Csi,
                (Scan::Escape, b'c') => {
                    self.on = Default::default();
                    Scan::Ground
                }
                (Scan::Csi, b'?') => {
                    self.params.clear();
                    Scan::Private
                }
                (Scan::Private, b'0'..=b'9' | b';') if self.params.len() < 64 => {
                    self.params.push(byte);
                    Scan::Private
                }
                (Scan::Private, b'h' | b'l') => {
                    for param in self.params.split(|&b| b == b';') {
                        if let Some(mode) = MODES.iter().position(|m| *m == param) {
                            self.on[mode] = byte == b'h';
                        }
                    }
                    Scan::Ground
                }
                _ => Scan::Ground,
            };
        }
    }

    /// The bytes that turn on again what the pane had on.
    pub(super) fn restore(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (mode, _) in MODES.iter().zip(self.on).filter(|(_, on)| *on) {
            out.extend_from_slice(b"\x1b[?");
            out.extend_from_slice(mode);
            out.push(b'h');
        }
        out
    }
}

/// A pane that was shown and is not now.
pub(super) struct Hidden {
    pub(super) emulator: render::PaneEmulator,
    pub(super) modes: HostModes,
}

/// The reporting state of the shown pane and of those left behind.
#[derive(Default)]
pub(super) struct Reporting {
    pub(super) shown: HostModes,
    /// The status row's wait for a complete pane sequence.
    pub(super) row: super::status_row::RowGate,
    hidden: HashMap<String, Hidden>,
    /// What the redraw after a switch sets again.
    pub(super) returning: Option<Hidden>,
    /// The pane just left had moved the host's tab stops.
    left_tabs: bool,
}

impl Reporting {
    /// Output of a pane that is not shown.
    pub(super) fn feed_hidden(&mut self, pane: &str, data: &[u8]) {
        if let Some(hidden) = self.hidden.get_mut(pane) {
            hidden.emulator.feed(data);
            hidden.modes.feed(data);
        }
    }

    /// A hidden pane's process ended or was replaced: what it asked for went
    /// with it, and the next one is tracked from its start.
    pub(super) fn restart(&mut self, pane: &str) {
        if let Some(hidden) = self.hidden.get_mut(pane) {
            let (cols, rows) = hidden.emulator.terminal().size();
            *hidden = Hidden {
                emulator: render::PaneEmulator::shadow(cols as u16, rows as u16),
                modes: HostModes::default(),
            };
        }
    }

    /// Drop what was tracked: output may have been missed.
    pub(super) fn clear(&mut self) {
        self.hidden.clear();
    }

    pub(super) fn take_left_tabs(&mut self) -> bool {
        std::mem::take(&mut self.left_tabs)
    }

    /// What to write after the replay of a pane returned to, now tracked by
    /// `new`. Flags are pushed, since the switch away popped the host's stack
    /// and the application's own pop must still end at none. `keyboard` is
    /// false when the replay reply named the keyboard state itself.
    pub(super) fn restore(
        &mut self,
        new: &par_term_emu_core::terminal::Terminal,
        keyboard: bool,
    ) -> Vec<u8> {
        let Some(Hidden { emulator, modes }) = self.returning.take() else {
            return Vec::new();
        };
        let old = emulator.terminal();
        let mut out = modes.restore();
        out.extend_from_slice(&colors(old));
        if keyboard && old.is_alt_screen_active() == new.is_alt_screen_active() {
            out.extend_from_slice(&pushed_flags(old.keyboard_flags()));
            if old.modify_other_keys_mode() != 0 {
                let mode = old.modify_other_keys_mode();
                out.extend_from_slice(format!("\x1b[>4;{mode}m").as_bytes());
            }
        }
        self.shown = modes;
        out
    }
}

/// The sequences that set the colors `term` holds besides the defaults.
pub(super) fn colors(term: &par_term_emu_core::terminal::Terminal) -> Vec<u8> {
    use par_term_emu_core::color::Color;
    let fresh = par_term_emu_core::terminal::Terminal::new(1, 1);
    // A color reset leaves an explicit value, which is a default too.
    let mut reset = par_term_emu_core::terminal::Terminal::new(1, 1);
    reset.process(PANE_LOOKS_OFF);
    let mut out = String::new();
    let mut set = |command: String, now: Color, defaults: [Color; 2]| {
        if let (false, Color::Rgb(r, g, b)) = (defaults.contains(&now), now) {
            out.push_str(&format!("\x1b]{command};#{r:02x}{g:02x}{b:02x}\x07"));
        }
    };
    for index in 0..16 {
        if let (Some(now), Some(first), Some(again)) = (
            term.get_ansi_color(index),
            fresh.get_ansi_color(index),
            reset.get_ansi_color(index),
        ) {
            set(format!("4;{index}"), now, [first, again]);
        }
    }
    set(
        "10".into(),
        term.default_fg(),
        [fresh.default_fg(), reset.default_fg()],
    );
    set(
        "11".into(),
        term.default_bg(),
        [fresh.default_bg(), reset.default_bg()],
    );
    set(
        "12".into(),
        term.cursor_color(),
        [fresh.cursor_color(), reset.cursor_color()],
    );
    out.into_bytes()
}

/// `flags` as a push, so that a later pop returns to none.
pub(super) fn pushed_flags(flags: u16) -> Vec<u8> {
    if flags == 0 {
        return Vec::new();
    }
    format!("\x1b[>{flags}u").into_bytes()
}

impl Session {
    /// The shown pane changes to `next`: take the host's reporting back from
    /// the one being left and keep its shadow for the return.
    pub(super) fn leave_pane(&mut self, next: &str) {
        self.reset_dead_process();
        let (cols, rows) = self.emulator.terminal().size();
        let fresh = render::PaneEmulator::shadow(cols as u16, rows as u16);
        let shadow = std::mem::replace(&mut self.emulator, fresh);
        let modes = std::mem::take(&mut self.reporting.shown);
        self.reporting.returning = self.reporting.hidden.remove(next);
        self.reporting.left_tabs = has_custom_tab_stops(shadow.terminal());
        if self.exited.is_none() {
            self.reporting.hidden.insert(
                self.pane.clone(),
                Hidden {
                    emulator: shadow,
                    modes,
                },
            );
        }
    }
}
