//! What each pane asked the host to report, for a passthrough pane switch.
//! The reporting of the pane being left is taken back, and returning to a
//! pane sets its own again, so its shadow keeps reading its output while it
//! is hidden. A replay carries none of this.

use super::*;
use std::collections::{BTreeMap, HashMap};

/// What a pane asked of the host that the core terminal does not keep: the
/// report modes, the palette above 15, the pointer shape and the title. It
/// outlives the shadow emulator, which every redraw replaces.
#[derive(Debug, Default)]
pub(super) struct HostModes {
    /// Parameter bytes of the `CSI ?` sequence being read.
    params: Vec<u8>,
    state: Scan,
    /// Reverse video (5), pixel mouse (1016), in-band resize (2048), color
    /// scheme (2031).
    on: [bool; 4],
    /// The body of the OSC being read.
    osc: Vec<u8>,
    /// OSC 4 specs for indexes 16-255, as the pane spelled them.
    palette: BTreeMap<u8, Vec<u8>>,
    pointer: Option<Vec<u8>>,
    title: Option<Vec<u8>>,
    /// Titles saved with `CSI 22 t`, the newest last.
    saved_titles: Vec<Option<Vec<u8>>>,
    /// The last `CSI 23 t` found a saved title.
    popped: bool,
    /// A pop went back to before the pane set any title.
    pub(super) untitled: bool,
}

/// Titles one pane can have saved, as in xterm; the oldest is dropped.
const MAX_SAVED_TITLES: usize = 10;

/// cap: Bytes of one OSC the record reads; a longer one is skipped.
const MAX_HOST_OSC: usize = 4096;

const MODES: [&[u8]; 4] = [b"5", b"1016", b"2048", b"2031"];

#[derive(Debug, Default, Clone, Copy)]
enum Scan {
    #[default]
    Ground,
    Escape,
    Csi,
    /// A CSI without a private marker, in its parameters.
    Params,
    Private,
    Osc,
    /// An ESC inside an OSC: the terminator, or a new sequence.
    OscEscape,
}

impl HostModes {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state = match (self.state, byte) {
                (Scan::Osc, 0x07) | (Scan::OscEscape, b'\\') => {
                    self.record_osc();
                    Scan::Ground
                }
                (Scan::Osc, 0x1b) => Scan::OscEscape,
                (_, 0x18 | 0x1a) => Scan::Ground,
                // A control inside a CSI runs, and the sequence goes on.
                (state @ (Scan::Csi | Scan::Params), 0x00..=0x1a | 0x1c..=0x1f) => state,
                (Scan::Osc, _) => {
                    if self.osc.len() <= MAX_HOST_OSC {
                        self.osc.push(byte);
                    }
                    Scan::Osc
                }
                (_, 0x1b) => Scan::Escape,
                (Scan::Escape | Scan::OscEscape, b']') => {
                    self.osc.clear();
                    Scan::Osc
                }
                (Scan::Escape | Scan::OscEscape, b'[') => Scan::Csi,
                (Scan::Escape | Scan::OscEscape, b'c') => {
                    self.on = Default::default();
                    self.palette.clear();
                    self.pointer = None;
                    self.title = None;
                    self.saved_titles.clear();
                    self.untitled = false;
                    Scan::Ground
                }
                (Scan::Csi, b'?') => {
                    self.params.clear();
                    Scan::Private
                }
                (Scan::Csi, b'0'..=b'9' | b';') => {
                    self.params.clear();
                    self.params.push(byte);
                    Scan::Params
                }
                (Scan::Params, b'0'..=b'9' | b';' | b':') => {
                    if self.params.len() < 64 {
                        self.params.push(byte);
                    }
                    Scan::Params
                }
                (Scan::Params, b't') => {
                    self.title_stack_op();
                    Scan::Ground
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

    /// `CSI 22 t` and `CSI 23 t`, whose sub-parameters the core ignores too.
    fn title_stack_op(&mut self) {
        let first = self.params.split(|&b| b == b';' || b == b':').next();
        let number = first
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| digits.parse::<u32>().ok());
        match number {
            Some(22) => {
                if self.saved_titles.len() == MAX_SAVED_TITLES {
                    self.saved_titles.remove(0);
                }
                self.saved_titles.push(self.title.clone());
            }
            Some(23) => {
                let saved = self.saved_titles.pop();
                self.popped = saved.is_some();
                if let Some(title) = saved {
                    self.untitled = title.is_none();
                    self.title = title;
                }
            }
            _ => {}
        }
    }

    /// The title the pane has set and not taken back.
    pub(super) fn title(&self) -> Option<&[u8]> {
        self.title.as_deref()
    }

    /// What gives the host the title the last pop brought back; nothing
    /// for a pop that found no saved one.
    pub(super) fn title_after_pop(&self) -> Vec<u8> {
        match (&self.title, self.popped) {
            (Some(title), true) => [b"\x1b]2;".as_slice(), title, b"\x07"].concat(),
            // From before the pane set one: the title from before the
            // attach, saved again for the detach.
            (None, true) => [TITLE_RESTORE, TITLE_SAVE].concat(),
            (_, false) => Vec::new(),
        }
    }

    fn record_osc(&mut self) {
        if self.osc.len() > MAX_HOST_OSC {
            return;
        }
        let mut fields = self.osc.splitn(2, |&b| b == b';');
        let command = fields.next().unwrap_or_default();
        let body = fields.next();
        let index = |field: &[u8]| std::str::from_utf8(field).ok()?.parse::<u8>().ok();
        match (command, body) {
            (b"0" | b"2", Some(title)) => {
                self.title = Some(title.to_vec());
                self.untitled = false;
            }
            (b"4", Some(pairs)) => {
                let mut pairs = pairs.split(|&b| b == b';');
                while let (Some(at), Some(spec)) = (pairs.next(), pairs.next()) {
                    // Colors 0-15 are the core terminal's to keep.
                    if let Some(at) = index(at).filter(|&at| at >= 16 && spec != b"?") {
                        self.palette.insert(at, spec.to_vec());
                    }
                }
            }
            (b"104", None | Some(b"")) => self.palette.clear(),
            (b"104", Some(indexes)) => {
                for at in indexes.split(|&b| b == b';').filter_map(index) {
                    self.palette.remove(&at);
                }
            }
            (b"22", Some(shape)) if !matches!(shape.first(), Some(b'?' | b'<' | b'>')) => {
                self.pointer = (!shape.is_empty()).then(|| shape.to_vec());
            }
            _ => {}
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
        let mut osc = |command: &str, body: &[u8], end: &[u8]| {
            out.extend_from_slice(format!("\x1b]{command};").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(end);
        };
        for (at, spec) in &self.palette {
            osc(&format!("4;{at}"), spec, b"\x07");
        }
        if let Some(shape) = &self.pointer {
            osc("22", shape, b"\x1b\\");
        }
        if let Some(title) = &self.title {
            osc("2", title, b"\x07");
        }
        if self.untitled {
            // The host's title from before the attach, still saved after.
            out.extend_from_slice(TITLE_RESTORE);
            out.extend_from_slice(TITLE_SAVE);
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

/// `flags` over `stack` as pushes, so that each later pop returns to the entry
/// beneath. A bottom entry of 0 stands for what the screen already has, and
/// without a stack the flags are one push, as [`pushed_flags`].
pub(super) fn pushed_keys(stack: &[u16], flags: u16) -> Vec<u8> {
    let pushes = par_term_emu_core::terminal::keyboard_push_sequences(stack, flags);
    let pushes = pushes.strip_prefix("\x1b[=0u").unwrap_or(&pushes);
    pushes.as_bytes().to_vec()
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
