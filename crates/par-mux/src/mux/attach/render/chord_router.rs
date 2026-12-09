//! Chord routing's state and its pure classifier: the prefix chord
//! machinery and stdin tokenizer ([`InputRouteState`]), the management
//! chord table, and the resize step. The handlers a chord runs stay on
//! [`super::WindowSession`]: they touch the renderer, the chrome, and
//! the modal stack.

use super::input_route::keyboard::PrefixChord;
use super::input_route::InputRouteState;
use crate::mux::attach::ManagementKey;
use crate::mux::config::{ChordKey, Chords, Management};

/// Everything the prefix chord dispatch reads: the armed flag and the
/// rebindable keys, the management table a chord byte is matched
/// against, and the resize step the resize mode and the divider drag
/// move by.
pub(super) struct ChordRouter {
    /// Input routing's live state: the prefix chord machinery and the
    /// stdin tokenizer — see [`InputRouteState`].
    pub(super) input_route: InputRouteState,
    /// The window/pane management chords (split % / split " / kill x /
    /// new-window c): the key bytes matched after the prefix. Live
    /// rebindable by the reload.
    pub(super) management: Management,
    /// Cells per resize step (config `resize-step`): each arrow press in
    /// resize mode and each cell of a divider drag.
    pub(super) resize_step: u32,
}

impl ChordRouter {
    /// The chords start at the canonical defaults (ARC-131: one source,
    /// `Chords::with_defaults`); the launch config overrides them.
    pub(super) fn from_chords(chords: &Chords) -> Self {
        Self {
            input_route: InputRouteState::from_chords(chords),
            management: chords.management,
            resize_step: chords.resize_step,
        }
    }

    /// The chord half of a resolved chord set: the keys and the resize
    /// step, live-rebindable by the reload.
    pub(super) fn apply_chords(&mut self, chords: &Chords) {
        self.input_route.prefix = chords.prefix;
        self.input_route.literal = chords.prefix;
        self.input_route.reload_key = chords.reload;
        self.management = chords.management;
        self.resize_step = chords.resize_step;
    }

    /// Classify the byte after the prefix. Precedence matters where the
    /// configurable keys collide with the fixed table: reload first (it
    /// never shadows `d`), then the management chords, then resize, help,
    /// and picker, then the fixed `d`/`[`/switch arms, then the literal
    /// prefix; anything else is unbound and consumed.
    pub(super) fn prefix_chord(&self, byte: u8) -> PrefixChord {
        if byte == self.input_route.reload_key && byte != b'd' {
            return PrefixChord::Reload;
        }
        if let Some(key) = self.management_key(ChordKey::plain(byte)) {
            return PrefixChord::Management(key);
        }
        if ChordKey::plain(byte) == self.management.resize {
            return PrefixChord::Resize;
        }
        if ChordKey::plain(byte) == self.management.help {
            return PrefixChord::Help;
        }
        if ChordKey::plain(byte) == self.management.picker {
            return PrefixChord::Picker;
        }
        match byte {
            b'd' => PrefixChord::Detach,
            b'[' => PrefixChord::CopyMode,
            b'e' => PrefixChord::EditScrollback,
            b'n' | b'p' | b'(' | b')' | b'o' => PrefixChord::Switch,
            b if b == self.input_route.literal => PrefixChord::Literal,
            _ => PrefixChord::Unbound,
        }
    }

    /// The configurable management chord bound to `chord`, if any (first
    /// match wins when two keys share a byte).
    pub(super) fn management_key(&self, chord: ChordKey) -> Option<ManagementKey> {
        let m = &self.management;
        let table = [
            (m.split_right, ManagementKey::SplitRight),
            (m.split_down, ManagementKey::SplitDown),
            (m.kill_pane, ManagementKey::KillPane),
            (m.break_pane, ManagementKey::BreakPane),
            (m.join_pane, ManagementKey::JoinPane),
            (m.palette, ManagementKey::Palette),
            (m.new_window, ManagementKey::NewWindow),
            (m.swap_prev, ManagementKey::SwapPrev),
            (m.swap_next, ManagementKey::SwapNext),
            (m.move_window_left, ManagementKey::MoveWindowLeft),
            (m.move_window_right, ManagementKey::MoveWindowRight),
            (m.tab_strip_left, ManagementKey::TabStripLeft),
            (m.tab_strip_right, ManagementKey::TabStripRight),
            (m.workspace_next, ManagementKey::WorkspaceNext),
            (m.workspace_prev, ManagementKey::WorkspacePrev),
            (m.zoom, ManagementKey::Zoom),
            (m.rename_window, ManagementKey::RenameWindow),
            (m.rename_pane, ManagementKey::RenamePane),
            (m.border_cycle, ManagementKey::BorderCycle),
            (m.border_color_cycle, ManagementKey::BorderColorCycle),
            (m.pane_color, ManagementKey::PaneColor),
            (m.label_toggle, ManagementKey::Labels),
            (m.workspace_picker, ManagementKey::WorkspacePicker),
            (m.sidebar, ManagementKey::Sidebar),
            (m.status_bar, ManagementKey::StatusBar),
            (m.respawn, ManagementKey::Respawn),
            (m.notify_jump, ManagementKey::NotifyJump),
            (
                m.layout_even_horizontal,
                ManagementKey::LayoutEvenHorizontal,
            ),
            (m.layout_even_vertical, ManagementKey::LayoutEvenVertical),
            (
                m.layout_main_horizontal,
                ManagementKey::LayoutMainHorizontal,
            ),
            (m.layout_main_vertical, ManagementKey::LayoutMainVertical),
            (m.layout_tiled, ManagementKey::LayoutTiled),
        ];
        table
            .into_iter()
            .find(|(bound, _)| *bound == chord)
            .map(|(_, key)| key)
    }
}
