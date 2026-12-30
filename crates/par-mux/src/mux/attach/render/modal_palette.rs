//! The color palette: the named colors as a grid, moved with the arrow
//! keys, previewed on the panes as the selection moves, kept with Enter
//! and undone with Escape. The settings dialog opens it on its two
//! border color rows; the pane-color chord opens it for the focused pane.

use super::modal_settings::{SettingEdit, SettingKind, SettingsState};
use super::{colors, Modal, WindowSession};
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::panels::HelpRow;
use crate::mux::attach::settings_write::SettingValue;
use par_term_emu_core::keyboard::TermKeyEvent;
use ratatui::style::Color as RtColor;

/// The palette's overlay title.
pub(super) const PALETTE_TITLE: &str = " color ";

/// Entries per grid row, and every cell's width in columns.
const COLS: usize = 4;
const CELL: usize = 10;
const FOOTER: &str = " move arrows/hjkl · keep enter · back esc/q ";

/// What a kept color is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PaletteTarget {
    /// A border color row of the settings dialog: the `[client]` key its
    /// value is written to, the row's label, and the dialog to return to.
    Setting {
        key: &'static str,
        label: &'static str,
        back: SettingsState,
    },
    /// The focused pane's own border color, by pane id: kept colors go
    /// to the daemon.
    Pane(u32),
    /// One colour of the edited theme, by slot.
    ThemeColor { slot: usize, back: SettingsState },
}

/// The open palette: what it colors, the selected entry, and `before`,
/// the color Escape puts back: the one in force when it opened, replaced
/// by what the daemon reports while the palette previews a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaletteState {
    pub(super) target: PaletteTarget,
    pub(super) selected: usize,
    before: Option<RtColor>,
}

/// One entry of the grid, by position: the built-in colors, then every
/// named color, then (for a settings row) the typed-hex prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    Default,
    Named(usize),
    Custom,
}

fn row(text: String, accent: bool, footer: bool) -> HelpRow {
    HelpRow {
        text,
        accent,
        footer,
        render_only: false,
    }
}

fn entry_count(target: &PaletteTarget) -> usize {
    1 + colors::NAMED_COLORS.len() + usize::from(!matches!(target, PaletteTarget::Pane(_)))
}

fn entry_at(target: &PaletteTarget, index: usize) -> Option<Entry> {
    match index {
        0 => Some(Entry::Default),
        index if index <= colors::NAMED_COLORS.len() => Some(Entry::Named(index - 1)),
        index if index == colors::NAMED_COLORS.len() + 1 => {
            (!matches!(target, PaletteTarget::Pane(_))).then_some(Entry::Custom)
        }
        _ => None,
    }
}

/// The color an entry stands for: `None` is the built-in look, or the
/// typed-hex prompt, which has none of its own.
fn entry_color(entry: Entry) -> Option<RtColor> {
    match entry {
        Entry::Default | Entry::Custom => None,
        Entry::Named(index) => colors::NAMED_COLORS.get(index).map(|named| named.color),
    }
}

fn entry_name(entry: Entry) -> String {
    match entry {
        Entry::Default => "default".to_string(),
        Entry::Named(index) => colors::NAMED_COLORS[index].name.to_string(),
        Entry::Custom => "custom…".to_string(),
    }
}

/// The panel rows and the selected cell's highlight span. Pure over the
/// state — the unit-test surface.
fn compose_palette(state: &PaletteState) -> (Vec<HelpRow>, Vec<(usize, usize, usize)>) {
    let heading = match &state.target {
        PaletteTarget::Setting { label, .. } => format!(" {label} "),
        PaletteTarget::Pane(pane) => format!(" pane %{pane} border "),
        PaletteTarget::ThemeColor { slot, .. } => {
            format!(" theme color {} ", crate::mux::theme::COLOR_KEYS[*slot])
        }
    };
    let mut rows = vec![row(heading, true, false)];
    let count = entry_count(&state.target);
    for grid_row in 0..count.div_ceil(COLS) {
        let mut text = String::new();
        for col in 0..COLS {
            let theme = matches!(state.target, PaletteTarget::ThemeColor { .. });
            let label = entry_at(&state.target, grid_row * COLS + col)
                .map(|entry| match entry {
                    Entry::Default if theme => "base".to_string(),
                    entry => entry_name(entry),
                })
                .unwrap_or_default();
            text.push_str(&format!(" {:<width$} ", label, width = CELL - 2));
        }
        rows.push(row(text, false, false));
    }
    rows.push(row(FOOTER.to_string(), false, true));
    // A span is `(row, from, to)` in the overlay's inner columns: the
    // selected cell's full width, reversed.
    let (grid_row, col) = (state.selected / COLS, state.selected % COLS);
    let highlight = (1 + grid_row, col * CELL, col * CELL + CELL);
    (rows, vec![highlight])
}

impl PaletteState {
    /// The edited theme as the picker's selection would leave it: the
    /// entry's colour, or for `custom\u{2026}` the one it had.
    pub(super) fn previewed_theme(&self) -> Option<super::modal_theme::ThemeDraft> {
        let PaletteTarget::ThemeColor { slot, back } = &self.target else {
            return None;
        };
        let color = match entry_at(&self.target, self.selected)? {
            Entry::Custom => self.before,
            entry => entry_color(entry),
        };
        let mut draft = back.editor.clone()?;
        draft.colors[*slot] = color.and_then(colors::channels_of);
        Some(draft)
    }
}

impl WindowSession {
    /// The daemon's word on pane `pane`'s own color, while a palette is
    /// previewing that pane: the preview stays on screen, and `color`
    /// becomes what closing without a choice puts back. False when no
    /// palette previews the pane, so the caller paints it.
    pub(super) fn palette_holds_pane_color(&mut self, pane: u32, color: Option<RtColor>) -> bool {
        match &mut self.modals.current {
            Modal::Palette(state) if matches!(state.target, PaletteTarget::Pane(p) if p == pane) => {
                state.before = color;
                true
            }
            _ => false,
        }
    }

    /// Open the palette on `target`, the entry selected being the color
    /// in force when it is one of the palette's.
    pub(super) fn enter_color_palette(&mut self, target: PaletteTarget) {
        let before = match &target {
            PaletteTarget::Setting { key, .. } => {
                if *key == "border-active-color" {
                    self.render_opts.border_active
                } else {
                    self.render_opts.border_plain
                }
            }
            PaletteTarget::Pane(pane) => self.renderer.pane_color(*pane),
            PaletteTarget::ThemeColor { slot, back } => back
                .editor
                .as_ref()
                .and_then(|draft| draft.colors[*slot])
                .map(crate::mux::theme::rt),
        };
        // A theme colour off the grid selects `custom\u{2026}`, so opening
        // the picker does not preview a different colour.
        let off_grid = match target {
            PaletteTarget::ThemeColor { .. } if before.is_some() => colors::NAMED_COLORS.len() + 1,
            _ => 0,
        };
        let selected = before
            .and_then(colors::named_index)
            .map_or(off_grid, |index| index + 1);
        self.open_modal(Modal::Palette(PaletteState {
            target,
            selected,
            before,
        }));
        self.refresh_color_palette();
    }

    /// Re-compose the overlay from the palette's state.
    pub(super) fn refresh_color_palette(&mut self) {
        self.apply_theme();
        let Modal::Palette(state) = &self.modals.current else {
            return;
        };
        let (rows, highlights) = compose_palette(state);
        self.renderer.set_overlay(Some((PALETTE_TITLE, rows, None)));
        self.renderer.set_overlay_highlights(highlights);
    }

    /// Close the palette, leaving whatever it previewed in place.
    fn close_palette(&mut self) {
        self.modals.close();
        self.renderer.set_overlay(None);
    }

    fn palette_state(&self) -> Option<PaletteState> {
        match &self.modals.current {
            Modal::Palette(state) => Some(state.clone()),
            _ => None,
        }
    }

    /// Show `color` for the palette's target without keeping it: the
    /// session's border colors (nothing is written), or one pane's own
    /// color (nothing is sent).
    fn preview_palette_color(&mut self, target: &PaletteTarget, color: Option<RtColor>) {
        match target {
            PaletteTarget::Setting { key, .. } => {
                let (active, plain) = (
                    self.render_opts.border_active,
                    self.render_opts.border_plain,
                );
                if *key == "border-active-color" {
                    self.set_border_colors(color, plain);
                } else {
                    self.set_border_colors(active, color);
                }
            }
            PaletteTarget::Pane(pane) => self.renderer.set_pane_color(*pane, color),
            // Read from the picker's own state (`previewed_theme`).
            PaletteTarget::ThemeColor { .. } => {}
        }
    }

    /// Move the selection by whole rows and columns, stopping at the
    /// grid's edges and the last entry; the color under the selection is
    /// previewed as it moves.
    fn palette_move(&mut self, rows: isize, cols: isize) {
        let Some(state) = self.palette_state() else {
            return;
        };
        let count = entry_count(&state.target) as isize;
        let (grid_row, col) = (
            state.selected as isize / COLS as isize,
            state.selected as isize % COLS as isize,
        );
        let next = match (rows, cols) {
            (0, cols) if cols != 0 => {
                let col = col + cols;
                (col >= 0 && col < COLS as isize && grid_row * COLS as isize + col < count)
                    .then(|| grid_row * COLS as isize + col)
            }
            (rows, 0) => Some(((grid_row + rows) * COLS as isize + col).clamp(0, count - 1)),
            _ => None,
        };
        let Some(next) = next else {
            return;
        };
        if next as usize != state.selected {
            self.modals.current = Modal::Palette(PaletteState {
                selected: next as usize,
                ..state.clone()
            });
            if let Some(entry) = entry_at(&state.target, next as usize) {
                self.preview_palette_color(&state.target, entry_color(entry));
            }
        }
        self.refresh_color_palette();
    }

    /// Keep the selected entry: a settings row is written to the config
    /// file and the dialog returns; a pane's color goes to the daemon.
    /// `custom…` opens the typed-hex prompt instead.
    fn palette_activate(&mut self, conn: &mut AttachConn) {
        let Some(state) = self.palette_state() else {
            return;
        };
        let Some(entry) = entry_at(&state.target, state.selected) else {
            return;
        };
        if let PaletteTarget::ThemeColor { slot, back } = &state.target {
            let color = entry_color(entry).and_then(colors::channels_of);
            let custom = entry == Entry::Custom;
            self.close_palette();
            self.theme_color_picked(*slot, back.clone(), color, custom);
            return;
        }
        if entry == Entry::Custom {
            let PaletteTarget::Setting {
                key, label, back, ..
            } = state.target.clone()
            else {
                return;
            };
            // The prompt shows the color in force, so the panes go back
            // to it first.
            self.preview_palette_color(&state.target, state.before);
            self.close_palette();
            let edit = SettingEdit {
                key,
                label,
                kind: SettingKind::Hex,
                back,
            };
            self.open_modal(Modal::Prompt(super::PromptState {
                text: state.before.and_then(colors::hex_of).unwrap_or_default(),
                target: super::PromptTarget::Setting(Box::new(edit)),
            }));
            self.refresh_prompt();
            return;
        }
        let name = entry_name(entry);
        let hex = entry_color(entry).and_then(colors::hex_of);
        match state.target {
            PaletteTarget::ThemeColor { .. } => {}
            PaletteTarget::Setting { key, label, back } => {
                let value = SettingValue::Str(hex.unwrap_or_default());
                // The preview stays: a write that fails leaves the color
                // on for this session and says why on the status row.
                self.close_palette();
                if self.settings_write_and_reload(conn, key, value) {
                    self.chrome.flash(format!("{label}: {name}"));
                }
                self.open_modal(Modal::Settings(back));
                self.refresh_settings();
                self.draw_status_row();
            }
            PaletteTarget::Pane(pane) => {
                // The preview stays on until the daemon's reply; the
                // broadcast that follows confirms it. A refusal (a daemon
                // without `-b`) puts back the color the pane had.
                let before = state.before;
                self.close_palette();
                let argument = hex.unwrap_or_default();
                self.send_then(
                    conn,
                    &format!("select-pane -t %{pane} -b '{argument}'"),
                    move |session, _conn, reply| {
                        let text = if reply.ok {
                            format!("pane color: {name}")
                        } else {
                            session.renderer.set_pane_color(pane, before);
                            format!(
                                "pane color: {}",
                                reply.body.first().map(String::as_str).unwrap_or("failed")
                            )
                        };
                        session.chrome.flash(text);
                        session.draw_status_row();
                    },
                );
            }
        }
    }

    /// Leave without keeping: the color in force when the palette opened
    /// goes back, and a settings row returns to its dialog.
    pub(super) fn palette_cancel(&mut self) {
        let Some(state) = self.palette_state() else {
            return;
        };
        self.preview_palette_color(&state.target, state.before);
        self.close_palette();
        if let PaletteTarget::Setting { back, .. } | PaletteTarget::ThemeColor { back, .. } =
            state.target
        {
            self.open_modal(Modal::Settings(back));
            self.refresh_settings();
        }
    }

    /// One plain byte while the palette is up. Returns whether it is
    /// still up.
    pub(super) fn palette_byte(&mut self, conn: &mut AttachConn, byte: u8) -> bool {
        match byte {
            0x1b | b'q' => self.palette_cancel(),
            b'\r' | b'\n' | b' ' => self.palette_activate(conn),
            b'h' => self.palette_move(0, -1),
            b'l' => self.palette_move(0, 1),
            b'j' => self.palette_move(1, 0),
            b'k' => self.palette_move(-1, 0),
            _ => {}
        }
        matches!(self.modals.current, Modal::Palette(_))
    }

    /// One key event while the palette is up (the CSI-u / functional
    /// spellings; plain bytes land in [`Self::palette_byte`]).
    pub(super) fn palette_key(&mut self, conn: &mut AttachConn, ev: &TermKeyEvent) {
        use par_term_emu_core::keyboard::TermKey;
        match (ev.key(), ev.modifiers) {
            (TermKey::Escape, _) => self.palette_cancel(),
            (TermKey::Enter, 0) => self.palette_activate(conn),
            (TermKey::Up, 0) => self.palette_move(-1, 0),
            (TermKey::Down, 0) => self.palette_move(1, 0),
            (TermKey::Left, 0) => self.palette_move(0, -1),
            (TermKey::Right, 0) => self.palette_move(0, 1),
            _ => {}
        }
    }

    /// A press on grid row `row` (0 is the first row under the heading),
    /// inner column `col`: the cell under it is selected and kept.
    pub(super) fn palette_click(&mut self, conn: &mut AttachConn, row: usize, col: usize) {
        let Some(state) = self.palette_state() else {
            return;
        };
        let index = row * COLS + col / CELL;
        if entry_at(&state.target, index).is_none() {
            return;
        }
        self.modals.current = Modal::Palette(PaletteState {
            selected: index,
            ..state.clone()
        });
        self.refresh_color_palette();
        self.palette_activate(conn);
    }
}
