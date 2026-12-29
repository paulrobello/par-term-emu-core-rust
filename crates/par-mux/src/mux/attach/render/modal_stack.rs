//! The modal state machine's state: the one modal that owns the
//! keyboard (and, for most, the pointer), the popup command window that
//! outranks it, and the per-modal state that has no home in its
//! `modal_*` file — the menus' refused-close arm, the picker's join
//! offer, copy mode's committed search matches, and the assembler the
//! modal text fields type through. Opening, closing, and painting a
//! modal stay on [`super::WindowSession`]: every one of them touches the
//! renderer's overlay or the chrome.

use super::popup;
use super::{copy_mode, GroupCloseArm, MenuTarget, Modal};
use crate::mux::attach::text_input::Utf8Assembler;
use crate::mux::config::Chords;
use crate::mux::popup::Popup;

pub(super) struct ModalStack {
    /// The modal that owns the keyboard (and, for most, the pointer), if
    /// any: see [`Modal`]. One field, so two open modals are
    /// unrepresentable.
    pub(super) current: Modal,
    /// Reassembles multi-byte characters typed into the modal text
    /// fields (prompt, picker/help filters, scroll search).
    pub(super) text_utf8: Utf8Assembler,
    /// The popup command windows (config `[[client.popup]]`).
    pub(super) popups: Vec<Popup>,
    /// The popup on screen or opening; it owns the input while set.
    pub(super) popup: Option<popup::OpenPopup>,
    /// Opens a popup's pane stream; tests swap it for a fake.
    pub(super) popup_opener: popup::PopupOpener,
    /// The focused pane a `join-pane` chord is offering: set when the
    /// join-mode window picker opens, taken by the activation (or cleared
    /// with the picker's dismissal).
    pub(super) join_source: Option<u32>,
    /// Copy mode's committed search matches (n/N walk them): the
    /// `(absolute line, column)` of every hit, in line order.
    pub(super) scroll_matches: Vec<(usize, usize)>,
    /// Where the match walk stands.
    pub(super) scroll_match_ix: usize,
    /// Whether a yank leaves copy mode ([`Modal::Copy`]; config
    /// `copy-mode-auto-exit`). Default on.
    pub(super) copy_mode_auto_exit: bool,
    /// A workspace-menu close the daemon refused for its linked worktree
    /// workspaces: until it lapses, that workspace's menu offers
    /// `close group`, which sends `kill-workspace -g`.
    pub(super) group_close: Option<GroupCloseArm>,
    /// The daemon socket a popup's stream connects to; set only by a
    /// real attach.
    pub(super) socket: Option<std::path::PathBuf>,
}

impl ModalStack {
    /// The config-sourced modal state starts at the canonical defaults
    /// (ARC-131: one source, `Chords::with_defaults`); the launch config
    /// overrides them.
    pub(super) fn from_chords(chords: &Chords) -> Self {
        Self {
            current: Modal::None,
            text_utf8: Utf8Assembler::default(),
            popups: chords.popups.clone(),
            popup: None,
            popup_opener: popup::open_stream,
            join_source: None,
            scroll_matches: Vec::new(),
            scroll_match_ix: 0,
            copy_mode_auto_exit: chords.copy_mode_auto_exit,
            group_close: None,
            socket: None,
        }
    }

    /// Make `modal` the one that owns input: the modal text fields start
    /// with no half-typed character carried over from the last one.
    pub(super) fn open(&mut self, modal: Modal) {
        self.current = modal;
        self.text_utf8 = Default::default();
    }

    /// No modal owns the keyboard; input goes to the panes.
    pub(super) fn close(&mut self) {
        self.current = Modal::None;
    }

    /// Run `f` over copy mode's state, restoring it whatever `f` does.
    /// `None` when copy mode is not the modal up (the caller then
    /// treats the key as not its business).
    pub(super) fn with_copy_state<R>(
        &mut self,
        f: impl FnOnce(&mut copy_mode::CopyModeState) -> R,
    ) -> Option<R> {
        let taken = std::mem::take(&mut self.current);
        let Modal::Copy(mut state) = taken else {
            self.current = taken;
            return None;
        };
        let out = f(&mut state);
        self.current = Modal::Copy(state);
        Some(out)
    }

    /// The pane copy mode is on, while it is up.
    pub(super) fn copy_pane(&self) -> Option<u32> {
        match &self.current {
            Modal::Copy(state) => Some(state.pane),
            _ => None,
        }
    }

    /// Copy mode's status-row badge: the mode word plus the cursor's
    /// `absolute-line:column`, beside the scroll cue. `None` outside
    /// copy mode.
    pub(super) fn copy_mode_badge(&self) -> Option<String> {
        let Modal::Copy(state) = &self.current else {
            return None;
        };
        let mode = match state.visual_mode {
            copy_mode::VisualMode::None => "COPY",
            copy_mode::VisualMode::Char => "VISUAL",
            copy_mode::VisualMode::Line => "V-LINE",
            copy_mode::VisualMode::Block => "V-BLOCK",
        };
        Some(format!(
            "-- {mode} -- {}:{}",
            state.cursor_absolute_line, state.cursor_col
        ))
    }

    /// The search line's live prompt on the status row.
    pub(super) fn copy_search_line_up(&self) -> bool {
        matches!(&self.current, Modal::Copy(state) if state.is_searching)
    }

    /// Whether `target` is the workspace an unexpired refused close armed
    /// for `close group`.
    pub(super) fn group_close_armed(&self, target: &MenuTarget) -> bool {
        match (target, &self.group_close) {
            (MenuTarget::Workspace(id), Some(arm)) => {
                arm.workspace == *id && std::time::Instant::now() < arm.until
            }
            _ => false,
        }
    }

    /// The popup bound to the after-prefix `byte`, if any.
    pub(super) fn popup_for_key(&self, byte: u8) -> Option<&Popup> {
        self.popups.iter().find(|p| p.key == byte)
    }

    /// Whether a popup owns the input (open, or still opening).
    pub(super) fn popup_active(&self) -> bool {
        self.popup.is_some()
    }

    /// The scratch window to leave out of this client's tab strip.
    pub(super) fn popup_window(&self) -> Option<&str> {
        self.popup.as_ref().and_then(|o| o.window.as_deref())
    }
}
