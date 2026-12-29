//! The theme editor inside the settings dialog: one row per colour of a
//! custom theme, then save, rename and delete. The draft lives in
//! [`SettingsState::editor`], so the picker and the prompt return to it,
//! and the preview is read from whichever modal holds it: closing the
//! dialog by any road drops the preview.

use super::modal_palette::PaletteTarget;
use super::modal_settings::{
    fit_panel, row, SettingEdit, SettingKind, SettingSpec, SettingsPanel, SettingsState,
    LABEL_WIDTH, PANEL_WIDTH,
};
use super::{Modal, PromptTarget, WindowSession};
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::settings_write::{delete_theme, save_theme, theme_in_file, ThemeSave};
use crate::mux::theme::{
    check_name, CustomTheme, Palette, Rgb, AUTO, COLOR_KEYS, DEFAULT_BASE, MAX_CUSTOM_THEMES,
};

/// The editor's rows after the colours.
const SAVE: usize = COLOR_KEYS.len();
const RENAME: usize = SAVE + 1;
const DELETE: usize = SAVE + 2;

/// A custom theme being edited. Nothing reaches the file before `save`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ThemeDraft {
    /// The name in the file; `None` for a theme not saved yet.
    original: Option<String>,
    name: String,
    base: &'static str,
    pub(super) colors: [Option<Rgb>; 11],
    /// `colors` as the editor was opened.
    opened: [Option<Rgb>; 11],
    selected: usize,
    pub(super) top: usize,
    /// `delete` was chosen and waits for `y`.
    confirm_delete: bool,
}

impl ThemeDraft {
    fn new(original: Option<String>, name: String, theme: CustomTheme) -> Self {
        Self {
            original,
            name,
            base: theme.base,
            colors: theme.colors,
            opened: theme.colors,
            selected: 0,
            top: 0,
            confirm_delete: false,
        }
    }

    pub(super) fn palette(&self) -> Palette {
        CustomTheme {
            base: self.base,
            colors: self.colors,
        }
        .palette()
    }

    /// The row count: a theme not yet in the file has nothing to rename
    /// or delete.
    fn rows(&self) -> usize {
        if self.original.is_some() {
            DELETE + 1
        } else {
            SAVE + 1
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        self.confirm_delete = false;
        self.selected =
            (self.selected as isize + delta).clamp(0, self.rows() as isize - 1) as usize;
    }

    /// Keep the selection inside a `visible`-row body.
    pub(super) fn scroll_to_selection(&mut self, visible: usize) {
        self.top = self
            .top
            .min(self.rows().saturating_sub(visible))
            .clamp((self.selected + 1).saturating_sub(visible), self.selected);
    }
}

/// The name prompt's title.
pub(super) fn name_title(edit: &SettingEdit) -> &'static str {
    if edit.back.editor.is_some() {
        " rename theme "
    } else {
        " new theme name "
    }
}

fn hex((r, g, b): Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// The editor's panel, the settings dialog's size.
pub(super) fn compose_editor(draft: &ThemeDraft, room: usize) -> SettingsPanel {
    let mut palette = draft.palette();
    let unsaved = if draft.original.is_none() {
        " (not saved yet)"
    } else {
        ""
    };
    let head = vec![
        (1, row(" theme editor".to_string(), true, false)),
        (0, row(String::new(), false, false)),
        (2, row(format!(" {}{unsaved}", draft.name), true, false)),
        (
            0,
            row(
                format!(" colors marked base come from {}", draft.base),
                false,
                false,
            ),
        ),
        (0, row(String::new(), false, false)),
    ];
    let (mut rows, footed, visible) = fit_panel(head, room);
    let body_start = rows.len();
    let mut highlights = Vec::new();
    for at in draft.top..draft.top + visible {
        let pointer = if at == draft.selected {
            "\u{25B8}"
        } else {
            " "
        };
        let text = match at {
            at if at < SAVE => {
                let color = hex(*palette.slot_mut(at));
                let value = match draft.colors[at] {
                    Some(_) => color,
                    None => format!("base {color}"),
                };
                format!(
                    " {pointer} {:<LABEL_WIDTH$} {value:>width$}",
                    COLOR_KEYS[at],
                    width = PANEL_WIDTH - 4 - LABEL_WIDTH
                )
            }
            SAVE => format!(" {pointer} save"),
            RENAME if draft.rows() > RENAME => format!(" {pointer} rename\u{2026}"),
            DELETE if draft.rows() > DELETE => format!(" {pointer} delete\u{2026}"),
            _ => String::new(),
        };
        if at == draft.selected {
            highlights.push((rows.len(), 0, PANEL_WIDTH));
        }
        rows.push(row(text, false, false));
    }
    let footer = if draft.confirm_delete {
        format!(
            " delete {}? y delete \u{b7} any other key keeps it ",
            draft.name
        )
    } else {
        " \u{2191}\u{2193} select \u{b7} enter edit \u{b7} esc back without saving ".to_string()
    };
    if footed {
        rows.push(row(footer, draft.confirm_delete, true));
    }
    SettingsPanel {
        rows,
        highlights,
        body_start,
        visible,
    }
}

impl WindowSession {
    /// The colours an open editor previews, from whichever of its modals
    /// is up.
    pub(super) fn theme_preview(&self) -> Option<Palette> {
        match &self.modals.current {
            Modal::Settings(state) => state.editor.as_ref().map(ThemeDraft::palette),
            Modal::Palette(state) => state.previewed_theme().map(|draft| draft.palette()),
            Modal::Prompt(prompt) => match &prompt.target {
                PromptTarget::Setting(edit) => edit.back.editor.as_ref().map(ThemeDraft::palette),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn theme_editor_up(&self) -> bool {
        matches!(&self.modals.current, Modal::Settings(state) if state.editor.is_some())
    }

    fn draft_mut(&mut self) -> Option<&mut ThemeDraft> {
        match &mut self.modals.current {
            Modal::Settings(state) => state.editor.as_mut(),
            _ => None,
        }
    }

    fn show_settings(&mut self, state: SettingsState) {
        self.open_modal(Modal::Settings(state));
        self.refresh_settings();
    }

    fn flash_now(&mut self, text: String) {
        self.chrome.flash(text);
        self.draw_status_row();
    }

    /// `new theme…` (0) or `edit theme…` (1). Editing a custom theme in
    /// force opens it; anything else is copied under a new name.
    pub(super) fn theme_row_apply(&mut self, which: usize, back: SettingsState) {
        let in_force = self.theme.effective().to_string();
        match self.theme.custom.get(&in_force) {
            Some(theme) if which == 1 => {
                let draft = ThemeDraft::new(Some(in_force.clone()), in_force, *theme);
                self.show_settings(SettingsState {
                    editor: Some(draft),
                    ..back
                });
            }
            _ if self.theme.custom.len() >= MAX_CUSTOM_THEMES => {
                self.flash_now(format!("too many themes (limit {MAX_CUSTOM_THEMES})"));
            }
            _ => self.theme_name_prompt(String::new(), back),
        }
    }

    fn theme_name_prompt(&mut self, seed: String, back: SettingsState) {
        let spec = SettingSpec::prompt_only("theme-name", "theme name", SettingKind::ThemeName);
        self.enter_setting_prompt(&spec, SettingKind::ThemeName, seed, back);
    }

    /// The name prompt: a bad or taken name keeps it up.
    pub(super) fn theme_name_commit(&mut self, edit: &SettingEdit, name: &str) -> bool {
        let mut back = edit.back.clone();
        let own = back.editor.as_ref().and_then(|d| d.original.as_deref());
        // A name the loader skipped is taken too.
        let taken = own != Some(name)
            && (self.theme.custom.contains_key(name)
                || self
                    .settings_path
                    .as_deref()
                    .is_some_and(|path| theme_in_file(path, name)));
        let refused = match check_name(name) {
            Err(why) => Some(why),
            Ok(()) if taken => Some("is already a theme"),
            Ok(()) => None,
        };
        if let Some(why) = refused {
            self.flash_now(format!("theme name: {why}"));
            return false;
        }
        match &mut back.editor {
            Some(draft) => draft.name = name.to_string(),
            None => {
                let in_force = self.theme.effective();
                let copy = self.theme.custom.get(in_force).copied();
                let preset = crate::mux::theme::canonical(in_force)
                    .filter(|name| crate::mux::theme::palette(name).is_some());
                let theme = copy.unwrap_or(CustomTheme {
                    base: preset.unwrap_or(DEFAULT_BASE),
                    colors: [None; 11],
                });
                back.editor = Some(ThemeDraft::new(None, name.to_string(), theme));
            }
        }
        self.show_settings(back);
        true
    }

    /// The picker's choice for one colour: `custom…` asks for the hex.
    pub(super) fn theme_color_picked(
        &mut self,
        slot: usize,
        mut back: SettingsState,
        color: Option<Rgb>,
        custom: bool,
    ) {
        if !custom {
            if let Some(draft) = &mut back.editor {
                draft.colors[slot] = color;
            }
            self.show_settings(back);
            return;
        }
        let seed = back
            .editor
            .as_ref()
            .map(|draft| hex(*draft.palette().slot_mut(slot)))
            .unwrap_or_default();
        let kind = SettingKind::ThemeColor(slot);
        let spec = SettingSpec::prompt_only("theme-color", COLOR_KEYS[slot], kind);
        self.enter_setting_prompt(&spec, kind, seed, back);
    }

    /// The typed colour; empty leaves it to the base.
    pub(super) fn theme_color_commit(
        &mut self,
        edit: &SettingEdit,
        slot: usize,
        text: &str,
    ) -> bool {
        let color = crate::mux::config::parse_hex_color(text);
        if color.is_none() && !text.is_empty() {
            self.flash_now(format!("{}: expected #rrggbb", edit.label));
            return false;
        }
        let mut back = edit.back.clone();
        if let Some(draft) = &mut back.editor {
            draft.colors[slot] = color;
        }
        self.show_settings(back);
        true
    }

    /// One plain byte in the editor.
    pub(super) fn theme_editor_byte(&mut self, conn: &mut AttachConn, byte: u8) {
        let Some(draft) = self.draft_mut() else {
            return;
        };
        if draft.confirm_delete {
            draft.confirm_delete = false;
            if byte == b'y' {
                self.theme_delete(conn);
            } else {
                self.refresh_settings();
            }
            return;
        }
        match byte {
            b'q' | 0x1b => {
                if let Modal::Settings(state) = &mut self.modals.current {
                    state.editor = None;
                }
                self.refresh_settings();
            }
            b'k' => self.settings_move_selection(-1),
            b'j' => self.settings_move_selection(1),
            b'\r' | b'\n' | b' ' => self.theme_editor_apply(conn),
            _ => {}
        }
    }

    /// A press on editor row `index`; anywhere else only withdraws a
    /// pending delete.
    pub(super) fn theme_editor_click(&mut self, conn: &mut AttachConn, index: Option<usize>) {
        let Some(draft) = self.draft_mut() else {
            return;
        };
        draft.confirm_delete = false;
        match index.filter(|at| *at < draft.rows()) {
            Some(at) => {
                draft.selected = at;
                self.theme_editor_apply(conn);
            }
            None => self.refresh_settings(),
        }
    }

    /// Enter on the selected editor row.
    pub(super) fn theme_editor_apply(&mut self, conn: &mut AttachConn) {
        let Modal::Settings(state) = &self.modals.current else {
            return;
        };
        let back = state.clone();
        let Some(draft) = &back.editor else {
            return;
        };
        match draft.selected {
            slot if slot < SAVE => {
                self.enter_color_palette(PaletteTarget::ThemeColor { slot, back });
            }
            SAVE => self.theme_save(conn),
            RENAME => self.theme_name_prompt(draft.name.clone(), back.clone()),
            _ => {
                if let Some(draft) = self.draft_mut() {
                    draft.confirm_delete = true;
                }
                self.refresh_settings();
            }
        }
    }

    fn theme_save(&mut self, conn: &mut AttachConn) {
        let Some(draft) = self.draft_mut().map(|draft| draft.clone()) else {
            return;
        };
        // A new theme goes into use in the slot the theme in force came
        // from, or saving it would put the old look back.
        let use_in = draft.original.is_none().then(|| {
            if crate::mux::theme::canonical(&self.theme.theme) == Some(AUTO) {
                self.theme.auto_key()
            } else {
                "theme"
            }
        });
        let save = ThemeSave {
            original: draft.original.as_deref(),
            name: &draft.name,
            base: draft.base,
            colors: &draft.colors,
            opened: &draft.opened,
            use_in,
        };
        let written = match &self.settings_path {
            Some(path) => save_theme(path, &save),
            None => Err("no config file location known".to_string()),
        };
        match written {
            Ok(()) => self.theme_written(conn, &format!("theme {}: saved", draft.name)),
            Err(err) => self.flash_now(format!("theme not saved: {err}")),
        }
    }

    fn theme_delete(&mut self, conn: &mut AttachConn) {
        let Some(draft) = self.draft_mut().map(|draft| draft.clone()) else {
            return;
        };
        let Some(name) = draft.original else {
            return;
        };
        let written = match &self.settings_path {
            Some(path) => delete_theme(path, &name, draft.base),
            None => Err("no config file location known".to_string()),
        };
        match written {
            Ok(()) => self.theme_written(conn, &format!("theme {name}: deleted")),
            Err(err) => {
                self.flash_now(format!("theme not deleted: {err}"));
                self.refresh_settings();
            }
        }
    }

    /// Close the editor, so nothing previews over what was just written,
    /// then reload it.
    fn theme_written(&mut self, conn: &mut AttachConn, done: &str) {
        if let Modal::Settings(state) = &mut self.modals.current {
            state.editor = None;
        }
        self.reload_config_with(conn, done);
        self.refresh_settings();
        self.draw_status_row();
    }
}
