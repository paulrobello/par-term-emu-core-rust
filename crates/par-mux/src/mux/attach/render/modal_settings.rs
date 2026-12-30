//! The settings dialog (herdr's settings overlay): tabbed sections of
//! `[client]` config keys — reached from the side panel's command menu.
//! Every TUI-facing `[client]` key has a row here (the CLAUDE.md rule):
//! toggles flip on Enter, small choice lists cycle on Enter, and
//! numbers, hex colors, and chords edit through the prompt modal seeded
//! with the value in force and validated before anything is written.
//! Arrows (or `j`/`k`) move the selection, Tab/←/→ (or `h`/`l`) switch
//! sections, Escape (or `q`) closes. The integrations section lists the
//! installs and its Enter (or `u`) reinstalls the stale ones; the states
//! section is a multi-select (space toggles).

use super::{Modal, WindowSession};
use crate::mux::attach::panels::{spell_key, HelpRow};
use crate::mux::attach::settings_write::{
    toggle_client_list_entry, write_client_key, SettingValue,
};
use crate::mux::config::Management;
use par_term_emu_core::keyboard::TermKeyEvent;

/// The dialog's overlay title.
pub(super) const SETTINGS_TITLE: &str = " settings ";

/// The dialog's sections, in tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsSection {
    Sidebar,
    Borders,
    General,
    Notify,
    States,
    Keys,
    Integrations,
}

/// The named `agent-rows` layouts the dialog cycles through: each is the
/// token spelling written to the config (herdr's default, a one-line
/// compact form, and everything the sidebar can show).
const AGENT_ROWS_PRESETS: &[(&str, &[&[&str]])] = &[
    (
        "default",
        &[&["state_icon", "workspace", "project"], &["agent"]],
    ),
    ("compact", &[&["state_icon", "agent"]]),
    (
        "detailed",
        &[
            &["state_icon", "state", "workspace", "project"],
            &["agent", "pane"],
        ],
    ),
    (
        "verbose",
        &[&["state_icon", "state", "agent"], &["message"]],
    ),
];

impl SettingsSection {
    pub(super) const ALL: [Self; 7] = [
        Self::Sidebar,
        Self::Borders,
        Self::General,
        Self::Notify,
        Self::States,
        Self::Keys,
        Self::Integrations,
    ];

    fn tab(self) -> &'static str {
        match self {
            Self::Sidebar => "sidebar",
            Self::Borders => "borders",
            Self::General => "general",
            Self::Notify => "notify",
            Self::States => "states",
            Self::Keys => "keys",
            Self::Integrations => "integrations",
        }
    }

    /// The section's heading and one-line description.
    fn heading(self) -> (&'static str, &'static str) {
        match self {
            Self::Sidebar => ("side panel", "what the workspace side panel shows"),
            Self::Borders => ("borders", "the divider and border look, and the theme"),
            Self::General => ("general", "client behavior and the attach mode"),
            Self::Notify => ("notifications", "how agent state changes are announced"),
            Self::States => (
                "notify on",
                "the agent states whose arrival notifies (space toggles)",
            ),
            Self::Keys => ("keys", "the prefix and every management chord"),
            Self::Integrations => (
                "agent hook integrations",
                "session hooks (par-mux --install-agent-hooks)",
            ),
        }
    }

    /// The integrations section's roster note (the second description
    /// line): what the hooks do, and the manual path for unhooked agents.
    fn note(self) -> Option<&'static str> {
        match self {
            Self::Integrations => Some("hooks register running agents; unhooked: use adopt-pane"),
            _ => None,
        }
    }

    /// The multi-select states section's entries.
    fn choices(self) -> &'static [&'static str] {
        match self {
            Self::States => crate::mux::config::NOTIFY_STATES,
            _ => &[],
        }
    }

    /// The section's editable rows (the states and integrations sections
    /// keep their own shapes).
    fn rows(self) -> &'static [SettingSpec] {
        match self {
            Self::Sidebar => SIDEBAR_ROWS,
            Self::Borders => BORDERS_ROWS,
            Self::General => GENERAL_ROWS,
            Self::Notify => NOTIFY_ROWS,
            Self::Keys => KEYS_ROWS,
            Self::States | Self::Integrations => &[],
        }
    }

    /// The section's selectable row count (its rows, the states
    /// multi-select's entries, or the integrations list).
    pub(super) fn row_count(self, state: &SettingsState) -> usize {
        match self {
            Self::States => self.choices().len(),
            Self::Integrations => state.integrations.len(),
            Self::Borders => self.rows().len() + THEME_ROWS.len(),
            _ => self.rows().len(),
        }
    }
}

/// What one row edits and how Enter applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingKind {
    /// on/off — Enter flips it.
    Toggle,
    /// A fixed choice list — Enter cycles to the next (wrapping).
    Choice(&'static [&'static str]),
    /// A whole number in range — Enter edits it in the prompt.
    Number { min: u32, max: u32 },
    /// A `#rrggbb` hex color (an empty prompt clears to the built-in).
    Hex,
    /// A chord in the tmux spelling (one after-prefix key).
    Chord,
    /// The reload chord (prefix + key spelling; the last token binds).
    ReloadChord,
    /// Free text, e.g. a file path (an empty prompt clears to the
    /// built-in).
    Text,
    /// A comma-separated list (an empty prompt clears it).
    List,
    /// One `[[client.popup]]` entry by index (`usize::MAX` = a new one),
    /// spelled `KEY [WxH] COMMAND`; an empty prompt deletes it.
    Popup(usize),
    /// A custom theme's name: a new theme's, or the edited one's.
    ThemeName,
    /// One colour of the edited theme, by slot.
    ThemeColor(usize),
}

/// Reads one row's value in force out of [`SettingsValues`].
type FieldGetter = fn(&SettingsValues) -> FieldVal;

/// The value a choice row writes for its chosen word.
type ChoiceEncoder = fn(String) -> SettingValue;

/// One editable `[client]` key, a settings-registry row (QA-703): the
/// key, its label and kind, and how its value is read and written, so a
/// key string lives once beside the code that reads and writes it.
#[derive(Debug, Clone, Copy)]
pub(super) struct SettingSpec {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) kind: SettingKind,
    /// The value in force.
    get: FieldGetter,
    /// What an empty text value reads as.
    empty: &'static str,
    /// The written value for a choice row's chosen word.
    encode_choice: ChoiceEncoder,
}

impl SettingSpec {
    const fn new(
        key: &'static str,
        label: &'static str,
        kind: SettingKind,
        get: FieldGetter,
    ) -> Self {
        Self {
            key,
            label,
            kind,
            get,
            empty: "built-in",
            encode_choice: SettingValue::Str,
        }
    }

    /// A prompt-edited row with no value in force of its own (a popup
    /// entry, whose seed comes from the entry).
    pub(super) const fn prompt_only(
        key: &'static str,
        label: &'static str,
        kind: SettingKind,
    ) -> Self {
        Self::new(key, label, kind, |_| FieldVal::Text(String::new()))
    }

    const fn empty_reads(self, empty: &'static str) -> Self {
        Self { empty, ..self }
    }

    const fn encodes_choice(self, encode_choice: ChoiceEncoder) -> Self {
        Self {
            encode_choice,
            ..self
        }
    }

    /// The row's value in force.
    fn value(&self, values: &SettingsValues) -> FieldVal {
        (self.get)(values)
    }
}

/// A chord row's value: the bound byte in the tmux spelling.
fn chord(key: crate::mux::config::ChordKey) -> FieldVal {
    FieldVal::Text(crate::mux::config::spell_chord(&key))
}

/// The sidebar section's rows.
const SIDEBAR_ROWS: &[SettingSpec] = &[
    SettingSpec::new(
        "sidebar-on-launch",
        "show on attach",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.sidebar_on_launch),
    ),
    SettingSpec::new(
        "sidebar-width",
        "width",
        SettingKind::Number { min: 6, max: 60 },
        |v| FieldVal::Num(v.sidebar_width as u32),
    ),
    SettingSpec::new(
        "git-poll-secs",
        "git poll secs",
        SettingKind::Number { min: 0, max: 600 },
        |v| FieldVal::Num(u32::try_from(v.git_poll_secs).unwrap_or(600)),
    ),
    SettingSpec::new(
        "agent-rows",
        "agent lines",
        SettingKind::Choice(&["default", "compact", "detailed", "verbose"]),
        |v| FieldVal::Text(v.agent_rows_preset()),
    )
    .encodes_choice(|name| SettingValue::Rows(SettingsValues::preset_rows(&name))),
    SettingSpec::new(
        "agents-sort",
        "agents sort",
        SettingKind::Choice(&["grouped", "priority"]),
        |v| FieldVal::Text(v.agents_sort.clone()),
    ),
];

/// The borders section's rows: the border look, then the theme.
const BORDERS_ROWS: &[SettingSpec] = &[
    SettingSpec::new(
        "border-lines",
        "line style",
        SettingKind::Choice(&["boxes", "unicode", "double", "heavy", "ascii"]),
        |v| FieldVal::Text(v.border_lines.clone()),
    ),
    SettingSpec::new("pane-borders", "pane boxes", SettingKind::Toggle, |v| {
        FieldVal::Bool(v.pane_borders)
    }),
    SettingSpec::new(
        "show-label-in-border",
        "labels in border",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.show_label_in_border),
    ),
    SettingSpec::new(
        "pane-gaps",
        "pane gaps",
        SettingKind::Number { min: 0, max: 8 },
        |v| FieldVal::Num(v.pane_gaps as u32),
    ),
    SettingSpec::new(
        "border-active-color",
        "focus color",
        SettingKind::Hex,
        |v| FieldVal::Text(v.border_active_color.clone()),
    ),
    SettingSpec::new("border-color", "border color", SettingKind::Hex, |v| {
        FieldVal::Text(v.border_color.clone())
    }),
    SettingSpec::new(
        "scrollbar-thumb-color",
        "scrollbar thumb",
        SettingKind::Hex,
        |v| FieldVal::Text(v.scrollbar_thumb_color.clone()),
    ),
    SettingSpec::new(
        "theme",
        "theme",
        SettingKind::Choice(crate::mux::theme::THEME_NAMES),
        |v| {
            let configured = theme_spelling(&v.theme, &v.theme.theme);
            if configured == "auto" {
                FieldVal::TextWithHint(configured, format!("({})", v.theme.effective()))
            } else {
                FieldVal::Text(configured)
            }
        },
    ),
    SettingSpec::new(
        "theme-dark",
        "auto: dark host",
        SettingKind::Choice(crate::mux::theme::PRESET_NAMES),
        |v| FieldVal::Text(theme_spelling(&v.theme, &v.theme.dark)),
    ),
    SettingSpec::new(
        "theme-light",
        "auto: light host",
        SettingKind::Choice(crate::mux::theme::PRESET_NAMES),
        |v| FieldVal::Text(theme_spelling(&v.theme, &v.theme.light)),
    ),
    // Typed hex, no palette: its named colors are accents for thin rules,
    // and its preview paints only those.
    SettingSpec::new("background-color", "background", SettingKind::Hex, |v| {
        FieldVal::Text(v.background_color.clone())
    }),
];

/// The theme editor's entries, after the borders section's rows.
const THEME_ROWS: [&str; 2] = ["new theme\u{2026}", "edit theme\u{2026}"];

/// The general section's rows (the popups follow as trailing rows).
const GENERAL_ROWS: &[SettingSpec] = &[
    SettingSpec::new(
        "mode",
        "attach mode",
        SettingKind::Choice(&["render", "passthrough"]),
        |v| FieldVal::Text(v.mode.clone()),
    ),
    SettingSpec::new(
        "scrollbar-gutter",
        "scroll gutter",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.scrollbar_gutter),
    ),
    SettingSpec::new(
        "change-cursor-shape",
        "change cursor shape",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.change_cursor_shape),
    ),
    SettingSpec::new(
        "copy-mode-auto-exit",
        "yank exits copy mode",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.copy_mode_auto_exit),
    ),
    SettingSpec::new(
        "resize-step",
        "resize step",
        SettingKind::Number { min: 1, max: 99 },
        |v| FieldVal::Num(v.resize_step),
    ),
    SettingSpec::new(
        "tab-width-min",
        "tab min width",
        SettingKind::Number { min: 0, max: 60 },
        |v| FieldVal::Num(v.tab_width_min as u32),
    ),
    SettingSpec::new(
        "tab-width-max",
        "tab max width",
        SettingKind::Number { min: 0, max: 120 },
        |v| FieldVal::Num(v.tab_width_max as u32),
    ),
    SettingSpec::new(
        "session-strip",
        "session strip",
        SettingKind::Choice(&["auto", "always", "off"]),
        |v| FieldVal::Text(v.session_strip.clone()),
    ),
    SettingSpec::new(
        "agent-state-dots",
        "agent dots",
        SettingKind::Choice(&["off", "on"]),
        |v| FieldVal::Text(v.agent_state_dots.clone()),
    ),
    SettingSpec::new(
        "kitty-graphics",
        "kitty graphics",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.kitty_graphics),
    ),
    SettingSpec::new(
        "cell-borders",
        "cell borders",
        SettingKind::Choice(&["auto", "on", "off"]),
        |v| FieldVal::Text(v.cell_borders.clone()),
    ),
    SettingSpec::new(
        "session-picker",
        "session picker",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.session_picker),
    ),
    SettingSpec::new(
        "prefer-default-workspace",
        "prefer default workspace",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.prefer_default_workspace),
    ),
    SettingSpec::new("git-status", "git status badge", SettingKind::Toggle, |v| {
        FieldVal::Bool(v.git_status)
    }),
    SettingSpec::new(
        "pane-clipboard",
        "pane clipboard",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.pane_clipboard),
    ),
    SettingSpec::new(
        "pane-hyperlinks",
        "pane hyperlinks",
        SettingKind::Toggle,
        |v| FieldVal::Bool(v.pane_hyperlinks),
    ),
];

/// The notify section's rows: delivery, then the sound keys.
const NOTIFY_ROWS: &[SettingSpec] = &[
    SettingSpec::new(
        "notify-delivery",
        "delivery",
        SettingKind::Choice(crate::mux::config::NOTIFY_DELIVERIES),
        |v| FieldVal::Text(v.notify_delivery.clone()),
    ),
    SettingSpec::new("sound", "sounds", SettingKind::Toggle, |v| {
        FieldVal::Bool(v.sound.enabled)
    }),
    SettingSpec::new("sound-done", "done sound", SettingKind::Text, |v| {
        FieldVal::Text(v.sound.done.clone())
    }),
    SettingSpec::new("sound-blocked", "blocked sound", SettingKind::Text, |v| {
        FieldVal::Text(v.sound.blocked.clone())
    }),
    SettingSpec::new("sound-mute", "muted agents", SettingKind::List, |v| {
        FieldVal::Text(v.sound.mute.join(", "))
    })
    .empty_reads("none"),
    SettingSpec::new("sound-player", "sound player", SettingKind::Text, |v| {
        FieldVal::Text(v.sound.player.clone())
    })
    .empty_reads("os default"),
];

/// The keys section's rows: the prefix, the reload chord, then every
/// management chord.
const KEYS_ROWS: &[SettingSpec] = &[
    SettingSpec::new("prefix", "prefix", SettingKind::Chord, |v| {
        chord(crate::mux::config::ChordKey::plain(v.prefix))
    }),
    SettingSpec::new("reload", "reload config", SettingKind::ReloadChord, |v| {
        FieldVal::Text(format!("{} {}", spell_key(v.prefix), spell_key(v.reload)))
    }),
    SettingSpec::new("split-right", "split right", SettingKind::Chord, |v| {
        chord(v.management.split_right)
    }),
    SettingSpec::new("split-down", "split down", SettingKind::Chord, |v| {
        chord(v.management.split_down)
    }),
    SettingSpec::new("kill-pane", "kill pane", SettingKind::Chord, |v| {
        chord(v.management.kill_pane)
    }),
    SettingSpec::new(
        "break-pane",
        "promote pane to tab",
        SettingKind::Chord,
        |v| chord(v.management.break_pane),
    ),
    SettingSpec::new("join-pane", "join pane into tab", SettingKind::Chord, |v| {
        chord(v.management.join_pane)
    }),
    SettingSpec::new("palette", "command palette", SettingKind::Chord, |v| {
        chord(v.management.palette)
    }),
    SettingSpec::new("new-window", "new window", SettingKind::Chord, |v| {
        chord(v.management.new_window)
    }),
    SettingSpec::new("resize", "resize mode", SettingKind::Chord, |v| {
        chord(v.management.resize)
    }),
    SettingSpec::new("swap-prev", "swap prev pane", SettingKind::Chord, |v| {
        chord(v.management.swap_prev)
    }),
    SettingSpec::new(
        "move-window-left",
        "move tab left",
        SettingKind::Chord,
        |v| chord(v.management.move_window_left),
    ),
    SettingSpec::new(
        "move-window-right",
        "move tab right",
        SettingKind::Chord,
        |v| chord(v.management.move_window_right),
    ),
    SettingSpec::new(
        "tab-strip-left",
        "tab strip left",
        SettingKind::Chord,
        |v| chord(v.management.tab_strip_left),
    ),
    SettingSpec::new(
        "tab-strip-right",
        "tab strip right",
        SettingKind::Chord,
        |v| chord(v.management.tab_strip_right),
    ),
    SettingSpec::new("swap-next", "swap next pane", SettingKind::Chord, |v| {
        chord(v.management.swap_next)
    }),
    SettingSpec::new(
        "workspace-next",
        "next workspace",
        SettingKind::Chord,
        |v| chord(v.management.workspace_next),
    ),
    SettingSpec::new(
        "workspace-prev",
        "prev workspace",
        SettingKind::Chord,
        |v| chord(v.management.workspace_prev),
    ),
    SettingSpec::new("help", "keybinds", SettingKind::Chord, |v| {
        chord(v.management.help)
    }),
    SettingSpec::new("picker", "window picker", SettingKind::Chord, |v| {
        chord(v.management.picker)
    }),
    SettingSpec::new("zoom", "zoom pane", SettingKind::Chord, |v| {
        chord(v.management.zoom)
    }),
    SettingSpec::new("rename-window", "rename window", SettingKind::Chord, |v| {
        chord(v.management.rename_window)
    }),
    SettingSpec::new("rename-pane", "rename pane", SettingKind::Chord, |v| {
        chord(v.management.rename_pane)
    }),
    SettingSpec::new("border-cycle", "cycle borders", SettingKind::Chord, |v| {
        chord(v.management.border_cycle)
    }),
    SettingSpec::new(
        "border-color-cycle",
        "cycle border colors",
        SettingKind::Chord,
        |v| chord(v.management.border_color_cycle),
    ),
    SettingSpec::new("pane-color", "pane color", SettingKind::Chord, |v| {
        chord(v.management.pane_color)
    }),
    SettingSpec::new("label-toggle", "toggle labels", SettingKind::Chord, |v| {
        chord(v.management.label_toggle)
    }),
    SettingSpec::new(
        "workspace-picker",
        "workspace picker",
        SettingKind::Chord,
        |v| chord(v.management.workspace_picker),
    ),
    SettingSpec::new("sidebar", "toggle sidebar", SettingKind::Chord, |v| {
        chord(v.management.sidebar)
    }),
    SettingSpec::new("status-bar", "toggle status bar", SettingKind::Chord, |v| {
        chord(v.management.status_bar)
    }),
    SettingSpec::new(
        "notify-jump",
        "jump to notification",
        SettingKind::Chord,
        |v| chord(v.management.notify_jump),
    ),
    SettingSpec::new(
        "layout-even-horizontal",
        "layout even horizontal",
        SettingKind::Chord,
        |v| chord(v.management.layout_even_horizontal),
    ),
    SettingSpec::new(
        "layout-even-vertical",
        "layout even vertical",
        SettingKind::Chord,
        |v| chord(v.management.layout_even_vertical),
    ),
    SettingSpec::new(
        "layout-main-horizontal",
        "layout main horizontal",
        SettingKind::Chord,
        |v| chord(v.management.layout_main_horizontal),
    ),
    SettingSpec::new(
        "layout-main-vertical",
        "layout main vertical",
        SettingKind::Chord,
        |v| chord(v.management.layout_main_vertical),
    ),
    SettingSpec::new("layout-tiled", "layout tiled", SettingKind::Chord, |v| {
        chord(v.management.layout_tiled)
    }),
    SettingSpec::new("respawn", "respawn dead pane", SettingKind::Chord, |v| {
        chord(v.management.respawn)
    }),
];

/// A prompt-edited row handed to the prompt modal: what to validate and
/// write on commit, plus the dialog state to restore when the prompt
/// closes (commit or cancel both return to the dialog).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SettingEdit {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) kind: SettingKind,
    pub(super) back: SettingsState,
}

/// The open dialog: its section, the selected row, the body's first
/// visible row (the keys section scrolls), and the integration rows read
/// when it opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SettingsState {
    pub section: SettingsSection,
    pub selected: usize,
    pub top: usize,
    /// One row per integration: the agent name, the status text, and
    /// whether the hook is installed (the row mark). Hook rows grade
    /// their text against the agent binary's PATH presence; extensions
    /// and the skill have no binary and never read detected.
    pub integrations: Vec<(String, String, bool)>,
    /// The configured popups: the general section's trailing rows.
    pub popups: Vec<crate::mux::popup::PopupEntry>,
    /// The open theme editor: it takes the dialog's place, and its colours
    /// preview for as long as it is here.
    pub editor: Option<super::modal_theme::ThemeDraft>,
}

/// The current config values the dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SettingsValues {
    /// The config's `mode`: chosen at launch, so no live setting mirrors
    /// it and the last applied file is its record.
    pub mode: String,
    pub sidebar_on_launch: bool,
    pub sidebar_width: u16,
    pub agent_rows: Vec<Vec<String>>,
    pub border_lines: String,
    /// The agents area's roster ordering (config `agents-sort`) — the
    /// word in force, `grouped` or `priority`.
    pub agents_sort: String,
    pub pane_borders: bool,
    pub show_label_in_border: bool,
    pub pane_gaps: u16,
    pub border_active_color: String,
    pub border_color: String,
    /// The scrollbar thumb color in force (config `scrollbar-thumb-color`),
    /// `#rrggbb`; empty = the accent at reduced intensity (dim).
    pub scrollbar_thumb_color: String,
    /// Config `background-color` as in force; empty = the host's.
    pub background_color: String,
    pub theme: crate::mux::theme::ThemeSelection,
    pub scrollbar_gutter: bool,
    pub copy_mode_auto_exit: bool,
    pub change_cursor_shape: bool,
    pub kitty_graphics: bool,
    pub pane_clipboard: bool,
    pub pane_hyperlinks: bool,
    /// The cell border spelling in force (config `cell-borders`): `auto`,
    /// `on`, or `off`.
    pub cell_borders: String,
    pub session_picker: bool,
    pub prefer_default_workspace: bool,
    pub git_status: bool,
    /// The git badge poll interval in seconds (`[client] git-poll-secs`).
    pub git_poll_secs: u64,
    pub resize_step: u32,
    /// The tab strip's width bounds (config `tab-width-min`/`-max`;
    /// 0 = none).
    pub tab_width_min: u16,
    pub tab_width_max: u16,
    /// The session strip's visibility mode (config `session-strip`) —
    /// the word in force, `auto`, `always`, or `off`.
    pub session_strip: String,
    /// The agent-state dots (config `agent-state-dots`) — the word in
    /// force, `off` or `on`.
    pub agent_state_dots: String,
    pub notify_delivery: String,
    pub notify_states: Vec<String>,
    pub sound: crate::mux::config::SoundSettings,
    pub prefix: u8,
    pub reload: u8,
    pub management: Management,
}

/// A theme key's canonical spelling (an alias like `tokyonight` must
/// match its choice-list entry, or Enter would cycle from the first
/// entry); an unknown name shows as spelled.
fn theme_spelling(theme: &crate::mux::theme::ThemeSelection, name: &str) -> String {
    theme.lookup(name).unwrap_or(name).to_string()
}

/// One row's current value: what the row displays and what Enter acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FieldVal {
    Bool(bool),
    Num(u32),
    Text(String),
    /// A configured value plus the hint the row displays beside it — the
    /// theme's `auto` naming the preset it resolved to. Cycling and the
    /// edit seed read the raw value; only the paint adds the hint.
    TextWithHint(String, String),
}

impl SettingsValues {
    /// The preset name the live `agent-rows` matches (`custom` when it
    /// matches none — a hand-edited layout the dialog leaves alone
    /// until a preset is chosen).
    fn agent_rows_preset(&self) -> String {
        for (name, lines) in AGENT_ROWS_PRESETS {
            let rendered: Vec<Vec<String>> = lines
                .iter()
                .map(|line| line.iter().map(|token| token.to_string()).collect())
                .collect();
            if rendered == self.agent_rows {
                return name.to_string();
            }
        }
        "custom".to_string()
    }

    /// The preset's token lines, for writing.
    fn preset_rows(name: &str) -> Vec<Vec<String>> {
        for (preset, lines) in AGENT_ROWS_PRESETS {
            if *preset == name {
                return lines
                    .iter()
                    .map(|line| line.iter().map(|token| token.to_string()).collect())
                    .collect();
            }
        }
        Vec::new()
    }
}

/// The panel's fixed content width — every row pads to it so the box
/// keeps its size across sections.
pub(super) const PANEL_WIDTH: usize = 64;

/// The body's fixed row count (the keys section scrolls inside it).
pub(super) const BODY_ROWS: usize = 8;

/// The lines above a panel's body, each with the rank at which a short
/// frame drops it (lowest first), fitted into `room` rows with the footer
/// and at least one body row. Returns the lines kept, whether the footer
/// is, and the body's row count.
pub(super) fn fit_panel(mut head: Vec<(u8, HelpRow)>, room: usize) -> (Vec<HelpRow>, bool, usize) {
    for rank in 0..3 {
        if head.len().saturating_add(2) > room {
            head.retain(|(at, _)| *at > rank);
        }
    }
    let footer = room >= 2;
    let visible = room
        .saturating_sub(head.len() + usize::from(footer))
        .clamp(1, BODY_ROWS);
    (
        head.into_iter().map(|(_, row)| row).collect(),
        footer,
        visible,
    )
}

/// `top` moved as little as keeps `selected` inside a `visible`-row window
/// over `count` rows.
fn scroll_top(top: usize, selected: usize, visible: usize, count: usize) -> usize {
    let top = top.min(count.saturating_sub(visible));
    top.clamp((selected + 1).saturating_sub(visible), selected)
}

/// The label column's width.
pub(super) const LABEL_WIDTH: usize = 20;

/// The rows of one composed dialog plus each highlighted span
/// `(row, from_col, to_col)` and the row index the body starts at.
pub(super) struct SettingsPanel {
    /// The body's row count in this frame.
    pub visible: usize,
    pub rows: Vec<HelpRow>,
    pub highlights: Vec<(usize, usize, usize)>,
    pub body_start: usize,
}

pub(super) fn row(text: String, accent: bool, footer: bool) -> HelpRow {
    let pad = PANEL_WIDTH.saturating_sub(text.chars().count());
    HelpRow {
        text: format!("{text}{}", " ".repeat(pad)),
        accent,
        footer,
        render_only: false,
    }
}

/// One row's display text: `on`/`off` for toggles, digits for numbers,
/// the text itself otherwise (an empty value reads `built-in`, `none`
/// for the mute list, `os default` for the player). Text wider than the
/// value column keeps its tail (a path's file name) behind `…`.
fn field_display(spec: &SettingSpec, field: &FieldVal) -> String {
    let text = match field {
        FieldVal::Bool(on) => if *on { "on" } else { "off" }.to_string(),
        FieldVal::Num(n) => n.to_string(),
        FieldVal::TextWithHint(text, hint) => format!("{text} {hint}"),
        FieldVal::Text(text) if text.is_empty() => spec.empty.to_string(),
        FieldVal::Text(text) => text.clone(),
    };
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let width = PANEL_WIDTH - 4 - LABEL_WIDTH;
    let len = text.chars().count();
    if len <= width {
        return text;
    }
    let tail: String = text.chars().skip(len - (width - 1)).collect();
    format!("\u{2026}{tail}")
}

/// Compose the dialog (herdr's layout): the tab row with the current
/// section highlighted, a blank, the section heading (accent) and its
/// description, a blank, the body — one row per editable key with the
/// value in force right-aligned (`▸` on the selection), the states
/// multi-select (`[x]`/`[ ]`), or the integrations list — scrolled by
/// the dialog's `top`, padded to a fixed height, then the footer
/// controls. Pure — the unit-test surface.
pub(super) fn compose_settings(
    state: &SettingsState,
    values: &SettingsValues,
    room: usize,
) -> SettingsPanel {
    if let Some(draft) = &state.editor {
        return super::modal_theme::compose_editor(draft, room);
    }
    let mut head: Vec<(u8, HelpRow)> = Vec::new();
    let mut highlights = Vec::new();
    // The tab row: each tab ` name `, the current one highlighted.
    let mut tabs = String::new();
    for section in SettingsSection::ALL {
        let from = tabs.chars().count();
        tabs.push_str(&format!(" {} ", section.tab()));
        if section == state.section {
            highlights.push((0, from, tabs.chars().count()));
        }
    }
    head.push((2, row(tabs, false, false)));
    head.push((0, row(String::new(), false, false)));
    let (heading, description) = state.section.heading();
    head.push((1, row(format!(" {heading}"), true, false)));
    head.push((0, row(format!(" {description}"), false, false)));
    if let Some(note) = state.section.note() {
        head.push((0, row(format!(" {note}"), false, false)));
    }
    head.push((0, row(String::new(), false, false)));
    let (mut rows, footer, visible) = fit_panel(head, room);
    if rows.is_empty() {
        highlights.clear();
    }
    let body_start = rows.len();
    let body: Vec<String> = match state.section {
        SettingsSection::Integrations => state
            .integrations
            .iter()
            .enumerate()
            .map(|(at, (agent, status, installed))| {
                let pointer = if at == state.selected {
                    "\u{25B8}"
                } else {
                    " "
                };
                let mark = if *installed { "\u{2713}" } else { "-" };
                format!(" {pointer} {mark} {agent:<10} {status}")
            })
            .collect(),
        SettingsSection::States => state
            .section
            .choices()
            .iter()
            .enumerate()
            .map(|(at, choice)| {
                let pointer = if at == state.selected {
                    "\u{25B8}"
                } else {
                    " "
                };
                let mark = if values.notify_states.iter().any(|s| s == choice) {
                    "[x]"
                } else {
                    "[ ]"
                };
                format!(" {pointer} {mark} {choice}")
            })
            .collect(),
        section => {
            let mut body: Vec<String> = section
                .rows()
                .iter()
                .enumerate()
                .map(|(at, spec)| {
                    let pointer = if at == state.selected {
                        "\u{25B8}"
                    } else {
                        " "
                    };
                    let value = field_display(spec, &spec.value(values));
                    format!(
                        " {} {:<width$} {:>vwidth$}",
                        pointer,
                        spec.label,
                        value,
                        width = LABEL_WIDTH,
                        vwidth = PANEL_WIDTH - 4 - LABEL_WIDTH
                    )
                })
                .collect();
            if section == SettingsSection::Borders {
                body.extend(THEME_ROWS.iter().enumerate().map(|(at, label)| {
                    let selected = state.selected == section.rows().len() + at;
                    let pointer = if selected { "\u{25B8}" } else { " " };
                    format!(" {pointer} {label}")
                }));
            }
            if section == SettingsSection::General {
                body.extend(state.popup_row_texts(section.rows().len(), LABEL_WIDTH, PANEL_WIDTH));
            }
            body
        }
    };
    // The selection's highlight rides the composed pointer row inside
    // the body's scrolled window.
    let selected_in_body = state.selected.saturating_sub(state.top).min(visible - 1);
    for i in 0..visible {
        let at = state.top + i;
        let text = body.get(at).cloned().unwrap_or_default();
        if i == selected_in_body && at < body.len() {
            highlights.push((rows.len(), 0, PANEL_WIDTH));
        }
        rows.push(row(text, false, false));
    }
    let controls = match state.section {
        SettingsSection::Integrations => {
            " \u{2190}\u{2192} section \u{b7} i install \u{b7} enter/u update outdated \u{b7} esc close "
        }
        SettingsSection::States => {
            " \u{2191}\u{2193} select \u{b7} space toggle \u{b7} tab section \u{b7} esc close "
        }
        _ => " \u{2191}\u{2193} select \u{b7} enter edit \u{b7} tab section \u{b7} esc close ",
    };
    if footer {
        rows.push(row(controls.to_string(), false, true));
    }
    SettingsPanel {
        rows,
        highlights,
        body_start,
        visible,
    }
}

/// The integrations rows as the dialog shows them: every hook, then the
/// extensions, then the bundled skill — name, the version-aware currency
/// string, and the installed mark. A hook row that is not installed
/// grades its text against the agent binary's PATH presence: detected
/// reads `detected - hook not installed (i to install)`, otherwise
/// `not detected`.
fn integrations_rows() -> Vec<(String, String, bool)> {
    let mut integrations: Vec<(String, String, bool)> = crate::mux::integrations::hook_status()
        .into_iter()
        .map(|hook| {
            let text = if hook.installed {
                hook.asset.display(true)
            } else if hook.detected {
                "detected - hook not installed (i to install)".to_string()
            } else {
                "not detected".to_string()
            };
            (hook.agent, text, hook.installed)
        })
        .collect();
    integrations.extend(
        crate::mux::integrations::extension_status()
            .into_iter()
            .map(|ext| (ext.agent, ext.asset.display(ext.installed), ext.installed)),
    );
    if let Ok(skill) = crate::mux::skill_installer::skill_status() {
        integrations.push((
            "skill".to_string(),
            skill.asset.display(skill.installed),
            skill.installed,
        ));
    }
    integrations
}

impl WindowSession {
    /// Open the settings dialog on its first section.
    pub(super) fn enter_settings(&mut self) {
        // Every bundled integration, each row's value the version-aware
        // currency (`v2`, `v1 → v2 outdated`, `asset missing`, `not
        // installed`) so a stale install is visible without leaving the
        // dialog.
        let integrations = integrations_rows();
        let state = SettingsState {
            section: SettingsSection::Sidebar,
            selected: 0,
            top: 0,
            integrations,
            popups: self.popup_entries(),
            editor: None,
        };
        self.open_modal(Modal::Settings(state));
        self.refresh_settings();
    }

    /// The values the dialog shows as in force.
    fn settings_values(&self) -> SettingsValues {
        let hex = |color: Option<ratatui::style::Color>| match color {
            Some(ratatui::style::Color::Rgb(r, g, b)) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => String::new(),
        };
        SettingsValues {
            mode: self
                .applied_client
                .mode
                .clone()
                .unwrap_or_else(|| "render".to_string()),
            sidebar_on_launch: self.sidebar_on_launch,
            sidebar_width: self.render_opts.sidebar_width,
            agent_rows: self.agent_rows.clone(),
            border_lines: self.render_opts.glyphs.name().to_string(),
            agents_sort: self.renderer.agents_sort().config_value().to_string(),
            pane_borders: self.render_opts.pane_borders,
            show_label_in_border: self.render_opts.show_label_in_border,
            pane_gaps: self.render_opts.pane_gaps,
            border_active_color: hex(self.render_opts.border_active),
            border_color: hex(self.render_opts.border_plain),
            scrollbar_thumb_color: hex(self.render_opts.scrollbar_thumb),
            background_color: self
                .background
                .setting
                .map(|(r, g, b)| format!("#{r:02x}{g:02x}{b:02x}"))
                .unwrap_or_default(),
            theme: self.theme.clone(),
            scrollbar_gutter: self.render_opts.scrollbar_gutter,
            copy_mode_auto_exit: self.modals.copy_mode_auto_exit,
            change_cursor_shape: self.cursor.change_cursor_shape,
            kitty_graphics: self.kitty.enabled,
            pane_clipboard: self.relay_clipboard,
            pane_hyperlinks: self.renderer.relays_links(),
            cell_borders: self.borders.setting.clone(),
            session_picker: self.session_picker,
            prefer_default_workspace: self.prefer_default_workspace,
            git_status: self.git_status,
            git_poll_secs: self.git_poll_secs,
            resize_step: self.chords.resize_step,
            tab_width_min: self.chrome.tab_strip.bounds.min,
            tab_width_max: self.chrome.tab_strip.bounds.max,
            session_strip: self.session_strip_mode.config_value().to_string(),
            agent_state_dots: if self.agent_state_dots { "on" } else { "off" }.to_string(),
            notify_delivery: self.notify.delivery.name().to_string(),
            notify_states: self.notify.states.clone(),
            sound: self.notify.sound.clone(),
            prefix: self.chords.input_route.prefix,
            reload: self.chords.input_route.reload_key,
            management: self.chords.management,
        }
    }

    /// Re-compose the overlay from the dialog's state: the popup rows are
    /// the ones in force now, and the body scrolls to the selection in
    /// whatever height the frame has.
    pub(super) fn refresh_settings(&mut self) {
        self.apply_theme();
        let popups = self.popup_entries();
        let values = self.settings_values();
        let room = self.renderer.overlay_room();
        let Modal::Settings(state) = &mut self.modals.current else {
            return;
        };
        state.popups = popups;
        let count = state.section.row_count(state) + state.popup_rows();
        state.selected = state.selected.min(count.saturating_sub(1));
        let visible = compose_settings(state, &values, room).visible;
        match &mut state.editor {
            Some(draft) => draft.scroll_to_selection(visible),
            None => state.top = scroll_top(state.top, state.selected, visible, count),
        }
        let panel = compose_settings(state, &values, room);
        self.renderer
            .set_overlay(Some((SETTINGS_TITLE, panel.rows, None)));
        self.renderer.set_overlay_highlights(panel.highlights);
    }

    /// Close the dialog.
    pub(super) fn leave_settings(&mut self) {
        if matches!(self.modals.current, Modal::Settings(_)) {
            self.modals.close();
        }
        self.renderer.set_overlay(None);
        self.apply_theme();
    }

    /// The integrations tab's button: reinstall every integration graded
    /// stale (`v1 → v2 outdated`, `asset missing` under a surviving
    /// registration) — never-installed rows are left alone. The rows
    /// re-grade and the outcome flashes on the status row.
    fn settings_update_integrations(&mut self) {
        let (updated, failed) = crate::mux::integrations::update_outdated_integrations();
        if let Modal::Settings(state) = &mut self.modals.current {
            state.integrations = integrations_rows();
        }
        if !failed.is_empty() {
            self.chrome.flash(format!(
                "integrations: update failed — {}",
                failed.join(", ")
            ));
        } else if updated.is_empty() {
            self.chrome
                .flash("integrations: everything current".to_string());
        } else {
            self.chrome
                .flash(format!("integrations: updated {}", updated.join(", ")));
        }
        self.draw_status_row();
        self.refresh_settings();
    }

    /// The integrations tab's install button (`i`): install the session
    /// hooks of every detected-but-uninstalled agent arm — the rows the
    /// page reads `detected - hook not installed`. The rows re-grade and
    /// the outcome flashes on the status row; a failure line names the
    /// arm and why (an absent config directory, mostly).
    fn settings_install_detected(&mut self) {
        let (installed, failed) = crate::mux::integrations::install_detected_hooks();
        if let Modal::Settings(state) = &mut self.modals.current {
            state.integrations = integrations_rows();
        }
        if !failed.is_empty() {
            self.chrome.flash(format!(
                "integrations: install failed — {}",
                failed.join(", ")
            ));
        } else if installed.is_empty() {
            self.chrome
                .flash("integrations: nothing detected to install".to_string());
        } else {
            self.chrome
                .flash(format!("integrations: installed {}", installed.join(", ")));
        }
        self.draw_status_row();
        self.refresh_settings();
    }

    /// Switch section by `delta` (wrapping).
    fn settings_move_section(&mut self, delta: isize) {
        let Modal::Settings(state) = &self.modals.current else {
            return;
        };
        let at = SettingsSection::ALL
            .iter()
            .position(|s| *s == state.section)
            .unwrap_or(0) as isize;
        let next = SettingsSection::ALL
            [(at + delta).rem_euclid(SettingsSection::ALL.len() as isize) as usize];
        if let Modal::Settings(state) = &mut self.modals.current {
            state.section = next;
            state.selected = 0;
            state.top = 0;
        }
        self.refresh_settings();
    }

    /// Move the selection by `delta`, clamped to the section's rows, the
    /// body's window following the selection.
    pub(super) fn settings_move_selection(&mut self, delta: isize) {
        if let Modal::Settings(state) = &mut self.modals.current {
            if let Some(draft) = &mut state.editor {
                draft.move_selection(delta);
                self.refresh_settings();
                return;
            }
            let count = state.section.row_count(state) + state.popup_rows();
            if count > 0 {
                state.selected =
                    (state.selected as isize + delta).clamp(0, count as isize - 1) as usize;
            }
        }
        self.refresh_settings();
    }

    /// Whether the selected row's value changes in place — a toggle or a
    /// choice — so ←/→ cycle it instead of switching sections.
    fn settings_selected_is_discrete(&self) -> bool {
        let Modal::Settings(state) = &self.modals.current else {
            return false;
        };
        state
            .section
            .rows()
            .get(state.selected)
            .is_some_and(|spec| matches!(spec.kind, SettingKind::Toggle | SettingKind::Choice(_)))
    }

    /// Apply the selection as a value change: a toggle flips, a choice
    /// cycles by `delta` (wrapping), and a number/hex/chord opens the
    /// prompt seeded with the value in force (the prompt's commit
    /// validates and writes). The states section toggles its entry; the
    /// integrations section runs the update button (reinstall the stale).
    pub(super) fn settings_apply(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        delta: isize,
    ) {
        let Modal::Settings(state) = &self.modals.current else {
            return;
        };
        if state.editor.is_some() {
            self.theme_editor_apply(conn);
            return;
        }
        let section = state.section;
        let selected = state.selected;
        let back = state.clone();
        match section {
            SettingsSection::States => {
                let Some(choice) = section.choices().get(selected).copied() else {
                    return;
                };
                // On or off as the dialog shows it; the list is the file's.
                let on = !self.notify.states.iter().any(|s| s == choice);
                self.settings_toggle_entry(conn, "notify-states", choice, on);
            }
            SettingsSection::Integrations => self.settings_update_integrations(),
            section => {
                if section == SettingsSection::General && selected >= section.rows().len() {
                    self.edit_popup_row(selected - section.rows().len(), back);
                    return;
                }
                if section == SettingsSection::Borders && selected >= section.rows().len() {
                    self.theme_row_apply(selected - section.rows().len(), back);
                    return;
                }
                let Some(spec) = section.rows().get(selected) else {
                    return;
                };
                // The two border color rows pick from the color palette,
                // which previews on the panes; its `custom…` entry opens
                // the typed-hex prompt.
                if matches!(spec.kind, SettingKind::Hex)
                    && matches!(spec.key, "border-active-color" | "border-color")
                {
                    self.enter_color_palette(super::modal_palette::PaletteTarget::Setting {
                        key: spec.key,
                        label: spec.label,
                        back,
                    });
                    return;
                }
                let values = self.settings_values();
                match spec.kind {
                    SettingKind::Toggle => {
                        let FieldVal::Bool(on) = spec.value(&values) else {
                            return;
                        };
                        self.settings_write_and_reload(conn, spec.key, SettingValue::Bool(!on));
                    }
                    SettingKind::Choice(choices) => {
                        let current = match spec.value(&values) {
                            FieldVal::Text(text) => text,
                            FieldVal::TextWithHint(text, _) => text,
                            _ => return,
                        };
                        let mut choices: Vec<&str> = choices.to_vec();
                        if matches!(spec.key, "theme" | "theme-dark" | "theme-light") {
                            choices.extend(values.theme.custom.keys().map(String::as_str));
                        }
                        let len = choices.len() as isize;
                        let next = match choices.iter().position(|choice| *choice == current) {
                            Some(at) => {
                                choices[(at as isize + delta).rem_euclid(len) as usize].to_string()
                            }
                            None => choices[delta.rem_euclid(len) as usize].to_string(),
                        };
                        let value = (spec.encode_choice)(next);
                        self.settings_write_and_reload(conn, spec.key, value);
                    }
                    kind @ (SettingKind::Number { .. }
                    | SettingKind::Hex
                    | SettingKind::Chord
                    | SettingKind::ReloadChord
                    | SettingKind::Text
                    | SettingKind::List
                    | SettingKind::Popup(_)
                    | SettingKind::ThemeName
                    | SettingKind::ThemeColor(_)) => {
                        let seed = match spec.value(&values) {
                            FieldVal::Text(text) => text,
                            FieldVal::TextWithHint(text, _) => text,
                            FieldVal::Num(n) => n.to_string(),
                            FieldVal::Bool(on) => on.to_string(),
                        };
                        self.enter_setting_prompt(spec, kind, seed, back);
                    }
                }
            }
        }
        self.refresh_settings();
    }

    /// Open the prompt modal on one setting row, seeded with its value in
    /// force; the prompt's commit validates and writes, and closing it
    /// (either way) restores this dialog.
    pub(super) fn enter_setting_prompt(
        &mut self,
        spec: &SettingSpec,
        kind: SettingKind,
        seed: String,
        back: SettingsState,
    ) {
        let edit = SettingEdit {
            key: spec.key,
            label: spec.label,
            kind,
            back,
        };
        self.open_modal(Modal::Prompt(super::PromptState {
            text: seed,
            target: super::PromptTarget::Setting(Box::new(edit)),
        }));
        self.refresh_prompt();
    }

    /// Commit a setting edited in the prompt: validate `text` against the
    /// row's kind (a bad value flashes and the prompt stays up, nothing
    /// written), write it, reload, and restore the dialog. Returns
    /// whether the prompt closed.
    pub(super) fn setting_prompt_commit(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        edit: &SettingEdit,
        text: &str,
    ) -> bool {
        let text = text.trim();
        let value = match edit.kind {
            // An empty hex color clears the override (the built-in).
            SettingKind::Hex if text.is_empty() => Some(SettingValue::Str(String::new())),
            SettingKind::Hex => {
                if crate::mux::config::parse_hex_color(text).is_some() {
                    Some(SettingValue::Str(text.to_string()))
                } else {
                    self.chrome
                        .flash(format!("{}: expected #rrggbb", edit.label));
                    None
                }
            }
            SettingKind::Number { min, max } => {
                // The loader raises a git poll of 1 or 2 seconds to 3.
                let git_poll = edit.key == "git-poll-secs";
                match text.parse::<u32>() {
                    Ok(n) if (min..=max).contains(&n) && !(git_poll && matches!(n, 1 | 2)) => {
                        Some(SettingValue::Int(n as i64))
                    }
                    _ => {
                        let expected = if git_poll {
                            format!("0 or 3..={max}")
                        } else {
                            format!("{min}..={max}")
                        };
                        self.chrome
                            .flash(format!("{}: expected {expected}", edit.label));
                        None
                    }
                }
            }
            SettingKind::Chord => {
                // The prefix is a bare byte (no Alt); every other chord row
                // accepts the full chord grammar.
                let valid = if edit.key == "prefix" {
                    crate::mux::config::parse_prefix(text).is_some()
                } else {
                    crate::mux::config::parse_chord(text).is_some()
                };
                if valid {
                    Some(SettingValue::Str(text.to_string()))
                } else {
                    self.chrome.flash(format!(
                        "{}: expected one key, tmux spelling (e.g. x, C-x or M-1)",
                        edit.label
                    ));
                    None
                }
            }
            SettingKind::ReloadChord => {
                if crate::mux::config::reload_chord_key(text).is_ok() {
                    Some(SettingValue::Str(text.to_string()))
                } else {
                    self.chrome
                        .flash(format!("{}: expected e.g. \"C-b C-r\"", edit.label));
                    None
                }
            }
            SettingKind::Text => Some(SettingValue::Str(text.to_string())),
            SettingKind::List => Some(SettingValue::List(
                text.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect(),
            )),
            SettingKind::Popup(index) => return self.popup_setting_commit(conn, edit, index, text),
            SettingKind::ThemeName => return self.theme_name_commit(edit, text),
            SettingKind::ThemeColor(slot) => return self.theme_color_commit(edit, slot, text),
            SettingKind::Toggle | SettingKind::Choice(_) => None,
        };
        let Some(value) = value else {
            self.draw_status_row();
            return false;
        };
        let width = match value {
            SettingValue::Int(n) if edit.key == "sidebar-width" => u16::try_from(n).ok(),
            _ => None,
        };
        // The reload applies a width only when the file's value moved; a
        // typed one also replaces a dragged width the file never held.
        if self.settings_write_and_reload(conn, edit.key, value) {
            if let Some(width) = width {
                self.apply_sidebar_width(width);
                self.persist_sidebar();
            }
        }
        // Back to the dialog either way: a failed write already flashed
        // on the status row.
        self.open_modal(Modal::Settings(edit.back.clone()));
        self.refresh_settings();
        true
    }

    /// Write one `[client]` key and run the reload chord's path (the
    /// client rebinds from the file it just wrote, the daemon re-reads
    /// too). Returns whether the write happened.
    pub(super) fn settings_write_and_reload(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        key: &str,
        value: SettingValue,
    ) -> bool {
        let Some(path) = self.settings_path.clone() else {
            self.chrome
                .flash("settings: no config file location known".to_string());
            return false;
        };
        if let Err(err) = write_client_key(&path, key, &value) {
            self.chrome.flash(format!("settings not saved: {err}"));
            self.draw_status_row();
            return false;
        }
        self.reload_config(conn);
        true
    }

    /// Put `entry` into the list `[client] <key>` or take it out, and reload.
    fn settings_toggle_entry(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        key: &str,
        entry: &str,
        on: bool,
    ) {
        let Some(path) = self.settings_path.clone() else {
            self.chrome
                .flash("settings: no config file location known".to_string());
            return;
        };
        let written = toggle_client_list_entry(
            &path,
            key,
            entry,
            on,
            &self.notify.states,
            crate::mux::config::NOTIFY_STATES,
        );
        if let Err(err) = written {
            self.chrome.flash(format!("settings not saved: {err}"));
            self.draw_status_row();
            return;
        }
        self.reload_config(conn);
    }

    /// One key while the dialog is up: the arrows select, and ←/→ CHANGE
    /// the selected row's value when it is discrete (a toggle flips, a
    /// choice cycles — the natural gesture on `delivery`; on the
    /// prompt-edited rows and the states/integrations sections they keep
    /// switching sections); Escape closes; everything else is consumed.
    pub(super) fn settings_key(
        &mut self,
        ev: &TermKeyEvent,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) {
        use par_term_emu_core::keyboard::TermKey;
        if self.theme_editor_up() {
            match ev.key() {
                TermKey::Escape => self.theme_editor_byte(conn, 0x1b),
                TermKey::Up => self.settings_move_selection(-1),
                TermKey::Down => self.settings_move_selection(1),
                _ => {}
            }
            return;
        }
        match ev.key() {
            TermKey::Escape => self.leave_settings(),
            TermKey::Up => self.settings_move_selection(-1),
            TermKey::Down => self.settings_move_selection(1),
            TermKey::Left | TermKey::Right => {
                let delta = if ev.key() == TermKey::Left { -1 } else { 1 };
                if self.settings_selected_is_discrete() {
                    self.settings_apply(conn, delta);
                } else {
                    self.settings_move_section(delta);
                }
            }
            _ => {}
        }
    }

    /// One plain byte while the dialog is up: `j`/`k` select, Tab /
    /// `l` / `h` switch sections, Enter / space apply, Escape / `q`
    /// close. Returns whether the dialog is still up.
    pub(super) fn settings_byte(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        byte: u8,
    ) -> bool {
        if self.theme_editor_up() {
            self.theme_editor_byte(conn, byte);
            return matches!(self.modals.current, Modal::Settings(_));
        }
        match byte {
            b'q' | 0x1b => self.leave_settings(),
            b'k' => self.settings_move_selection(-1),
            b'j' => self.settings_move_selection(1),
            b'\t' | b'l' => self.settings_move_section(1),
            b'h' => self.settings_move_section(-1),
            b'\r' | b'\n' | b' ' => self.settings_apply(conn, 1),
            b'u' => {
                let on_integrations = matches!(
                    &self.modals.current,
                    Modal::Settings(state) if state.section == SettingsSection::Integrations
                );
                if on_integrations {
                    self.settings_update_integrations();
                }
            }
            b'i' => {
                let on_integrations = matches!(
                    &self.modals.current,
                    Modal::Settings(state) if state.section == SettingsSection::Integrations
                );
                if on_integrations {
                    self.settings_install_detected();
                }
            }
            _ => {}
        }
        matches!(self.modals.current, Modal::Settings(_))
    }

    /// A press at overlay row `row`, column `col` (inner-relative): a
    /// tab switches to its section, a row selects and applies.
    pub(super) fn settings_click(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        row: usize,
        col: usize,
    ) {
        let Modal::Settings(state) = &self.modals.current else {
            return;
        };
        let room = self.renderer.overlay_room();
        let panel = compose_settings(state, &self.settings_values(), room);
        let at = row
            .checked_sub(panel.body_start)
            .filter(|at| *at < panel.visible);
        if let Some(draft) = &state.editor {
            let index = at.map(|at| draft.top + at);
            self.theme_editor_click(conn, index);
            return;
        }
        // Body row 0 is overlay row 0 once the tab row has been dropped.
        if row == 0 && panel.body_start > 0 {
            let mut from = 0;
            for (i, section) in SettingsSection::ALL.iter().enumerate() {
                let to = from + section.tab().chars().count() + 2;
                if (from..to).contains(&col) {
                    let at = SettingsSection::ALL
                        .iter()
                        .position(|s| *s == state.section)
                        .unwrap_or(0);
                    self.settings_move_section(i as isize - at as isize);
                    return;
                }
                from = to;
            }
            return;
        }
        let Some(index) = at else {
            return;
        };
        let count = state.section.row_count(state) + state.popup_rows();
        if state.top + index < count {
            let selected = state.top + index;
            if let Modal::Settings(state) = &mut self.modals.current {
                state.selected = selected;
            }
            self.settings_apply(conn, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> SettingsValues {
        SettingsValues {
            mode: "render".to_string(),
            sidebar_on_launch: true,
            sidebar_width: 31,
            agent_rows: SettingsValues::preset_rows("default"),
            border_lines: "boxes".to_string(),
            agents_sort: "grouped".to_string(),
            pane_borders: false,
            show_label_in_border: true,
            pane_gaps: 0,
            border_active_color: String::new(),
            border_color: "#00ffff".to_string(),
            scrollbar_thumb_color: String::new(),
            background_color: String::new(),
            theme: crate::mux::theme::ThemeSelection {
                theme: "Tokyo_Night".to_string(),
                ..crate::mux::theme::ThemeSelection::default()
            },
            scrollbar_gutter: false,
            copy_mode_auto_exit: true,
            change_cursor_shape: false,
            kitty_graphics: true,
            pane_clipboard: true,
            pane_hyperlinks: true,
            cell_borders: "auto".to_string(),
            session_picker: false,
            prefer_default_workspace: false,
            git_status: true,
            git_poll_secs: 10,
            resize_step: 1,
            tab_width_min: 0,
            tab_width_max: 0,
            session_strip: "auto".to_string(),
            agent_state_dots: "off".to_string(),
            notify_delivery: "terminal".to_string(),
            notify_states: vec!["blocked".to_string(), "idle".to_string()],
            sound: crate::mux::config::SoundSettings::default(),
            prefix: 0x02,
            reload: 0x12,
            management: Management::default(),
        }
    }

    fn state(section: SettingsSection) -> SettingsState {
        SettingsState {
            section,
            selected: 0,
            top: 0,
            integrations: Vec::new(),
            popups: Vec::new(),
            editor: None,
        }
    }

    /// The registry row for `key`, across every section.
    fn lookup(key: &str) -> SettingSpec {
        SettingsSection::ALL
            .iter()
            .flat_map(|section| section.rows())
            .find(|spec| spec.key == key)
            .copied()
            .unwrap_or_else(|| panic!("no registry row for {key}"))
    }

    /// Every key appears once across the registry: a duplicate would
    /// paint twice and write the same config key from two rows.
    #[test]
    fn registry_keys_are_unique() {
        let mut keys: Vec<&str> = SettingsSection::ALL
            .iter()
            .flat_map(|section| section.rows())
            .map(|spec| spec.key)
            .collect();
        let total = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), total, "a registry key repeats");
    }

    /// The empty-value spellings and the agent-rows writer are registry
    /// data: the mute list reads `none`, the player `os default`, any
    /// other text `built-in`, and an agent-rows choice writes token lines.
    #[test]
    fn registry_rows_carry_their_empty_spelling_and_writer() {
        assert_eq!(lookup("sound-mute").empty, "none");
        assert_eq!(lookup("sound-player").empty, "os default");
        assert_eq!(lookup("sound-done").empty, "built-in");
        assert_eq!(
            (lookup("agent-rows").encode_choice)("compact".to_string()),
            SettingValue::Rows(SettingsValues::preset_rows("compact"))
        );
        assert_eq!(
            (lookup("agents-sort").encode_choice)("priority".to_string()),
            SettingValue::Str("priority".to_string())
        );
    }

    /// Every keys-section row resolves to its bound chord: a getter
    /// reading the wrong field, or none, would paint as `built-in`.
    #[test]
    fn every_keys_row_resolves_to_a_bound_chord() {
        let values = values();
        for spec in SettingsSection::Keys.rows() {
            assert!(
                matches!(spec.value(&values), FieldVal::Text(ref t) if !t.is_empty()),
                "{} has no value",
                spec.key
            );
        }
        let m = Management::default();
        assert_eq!(
            lookup("split-right").value(&values),
            FieldVal::Text(crate::mux::config::spell_chord(&m.split_right))
        );
        assert_eq!(
            lookup("notify-jump").value(&values),
            FieldVal::Text(crate::mux::config::spell_chord(&m.notify_jump))
        );
    }

    /// The integrations tab's footer names its button: Enter (or `u`)
    /// reinstalls the stale installs, and a stale row's status string
    /// renders under the mark.
    #[test]
    fn integrations_footer_offers_the_update_outdated_button() {
        let mut state = state(SettingsSection::Integrations);
        state.integrations = vec![(
            "claude".to_string(),
            "v1 \u{2192} v2 outdated".to_string(),
            true,
        )];
        let composed = compose_settings(&state, &values(), usize::MAX);
        let footer = &composed.rows.last().unwrap().text;
        assert!(
            footer.contains("update outdated"),
            "the footer offers the button: {footer}"
        );
        let body: Vec<&String> = composed.rows.iter().map(|r| &r.text).collect();
        assert!(
            body.iter().any(|t| t.contains("v1 \u{2192} v2 outdated")),
            "the status string is visible: {body:?}"
        );
    }

    /// The integrations rows read the three detection states: an
    /// installed hook keeps its version text with the `\u{2713}` mark, a
    /// detected-but-uninstalled agent reads `detected - hook not
    /// installed (i to install)` with `-`, and an undetected one reads
    /// `not detected`. The heading, the roster note, and the `i install`
    /// footer are all present.
    #[test]
    fn integrations_rows_render_the_three_detection_states() {
        let mut state = state(SettingsSection::Integrations);
        state.integrations = vec![
            (
                "claude".to_string(),
                "detected - hook not installed (i to install)".to_string(),
                false,
            ),
            ("codex".to_string(), "v2".to_string(), true),
            ("grok".to_string(), "not detected".to_string(), false),
        ];
        let composed = compose_settings(&state, &values(), usize::MAX);
        let body: Vec<&String> = composed.rows.iter().map(|r| &r.text).collect();
        let found = |needle: &str| body.iter().any(|t| t.contains(needle));
        assert!(
            found("detected - hook not installed (i to install)"),
            "{body:?}"
        );
        assert!(found("- claude"), "{body:?}");
        assert!(found("\u{2713} codex"), "{body:?}");
        assert!(found("- grok"), "{body:?}");
        assert!(found("not detected"), "{body:?}");
        assert!(found("agent hook integrations"), "the heading: {body:?}");
        assert!(found("hooks register running agents"), "the note: {body:?}");
        assert!(found("i install"), "the footer: {body:?}");
    }

    /// The integrations list selects and scrolls like the row sections:
    /// the full list is selectable, rows past the 8-row window come into
    /// view, and the pointer rides the selected row.
    #[test]
    fn integrations_rows_scroll_and_select_like_row_sections() {
        let mut st = state(SettingsSection::Integrations);
        st.integrations = (0..12)
            .map(|i| (format!("agent{i:02}"), "not detected".to_string(), false))
            .collect();
        assert_eq!(
            st.section.row_count(&st),
            12,
            "the integrations list is selectable"
        );
        // The window follows the selection, the same math
        // settings_move_selection applies.
        st.selected = 9;
        st.top = 9 + 1 - BODY_ROWS;
        let composed = compose_settings(&st, &values(), usize::MAX);
        let window: Vec<String> = composed.rows
            [composed.body_start..composed.body_start + BODY_ROWS]
            .iter()
            .map(|r| r.text.trim_end().to_string())
            .collect();
        assert!(
            window[0].contains("agent02"),
            "top follows the selection: {window:?}"
        );
        let last = window.last().unwrap();
        assert!(
            last.contains("agent09"),
            "row 9 is reachable inside the window: {window:?}"
        );
        assert!(
            last.contains('\u{25B8}'),
            "the pointer rides the selected row: {window:?}"
        );
    }

    /// The tabs row keeps every section's tab inside the fixed panel
    /// width, and every composed row pads to that width.
    #[test]
    fn tabs_and_rows_fit_the_panel() {
        for section in SettingsSection::ALL {
            let composed = compose_settings(&state(section), &values(), usize::MAX);
            assert!(
                composed.rows[0].text.chars().count() <= PANEL_WIDTH,
                "{section:?}: tabs overflow: {:?}",
                composed.rows[0].text
            );
            for row in &composed.rows {
                assert_eq!(
                    row.text.chars().count(),
                    PANEL_WIDTH,
                    "{section:?}: every row pads to the fixed width: {:?}",
                    row.text
                );
            }
            assert!(composed.rows.last().unwrap().footer);
        }
    }

    /// A row section shows each key's label with its value in force
    /// right-aligned (an empty hex reads `built-in`), the pointer on the
    /// selection.
    #[test]
    fn row_sections_show_labels_and_values() {
        let mut st = state(SettingsSection::Borders);
        st.selected = 4; // focus color
        let composed = compose_settings(&st, &values(), usize::MAX);
        let rows: Vec<&str> = composed.rows[5..13]
            .iter()
            .map(|r| r.text.as_str())
            .collect();
        assert!(rows[0].starts_with("   line style"), "{rows:?}");
        assert!(rows[0].trim_end().ends_with("boxes"), "{rows:?}");
        assert!(rows[4].starts_with(" \u{25B8} focus color"), "{rows:?}");
        assert!(rows[1].trim_end().ends_with("off"), "{rows:?}");
        assert!(rows[4].trim_end().ends_with("built-in"), "{rows:?}");
        assert!(rows[5].trim_end().ends_with("#00ffff"), "{rows:?}");
    }

    /// The borders section carries the theme rows (`theme`, `theme-dark`,
    /// `theme-light`) as choice lists, scrolled into view; an alias in
    /// force shows its canonical spelling so Enter cycles from it.
    #[test]
    fn borders_section_lists_the_theme_rows() {
        let keys: Vec<&str> = SettingsSection::Borders
            .rows()
            .iter()
            .map(|spec| spec.key)
            .collect();
        let first = keys.len() - 4;
        assert_eq!(
            &keys[first..],
            ["theme", "theme-dark", "theme-light", "background-color"]
        );
        for spec in &SettingsSection::Borders.rows()[first..first + 3] {
            assert!(matches!(spec.kind, SettingKind::Choice(_)), "{}", spec.key);
        }
        let mut st = state(SettingsSection::Borders);
        st.selected = first;
        st.top = keys.len() - BODY_ROWS;
        let composed = compose_settings(&st, &values(), usize::MAX);
        let rows: Vec<&str> = composed.rows[5..5 + BODY_ROWS]
            .iter()
            .map(|r| r.text.as_str())
            .collect();
        let theme = rows
            .iter()
            .find(|r| r.starts_with(" \u{25B8} theme"))
            .expect("theme row visible");
        assert!(theme.trim_end().ends_with("tokyo-night"), "{rows:?}");
        assert!(rows
            .iter()
            .any(|r| r.contains("auto: dark host") && r.trim_end().ends_with("default")));
        assert!(rows
            .iter()
            .any(|r| r.contains("auto: light host") && r.trim_end().ends_with("catppuccin-latte")));
    }

    /// The notify section lists every sound key with its value in force:
    /// empty files read `built-in`, an empty mute list `none`, an empty
    /// player `os default`; a long path keeps its tail inside the panel.
    #[test]
    fn notify_section_lists_the_sound_keys() {
        let keys: Vec<&str> = SettingsSection::Notify
            .rows()
            .iter()
            .map(|spec| spec.key)
            .collect();
        assert_eq!(
            keys,
            [
                "notify-delivery",
                "sound",
                "sound-done",
                "sound-blocked",
                "sound-mute",
                "sound-player"
            ]
        );
        let st = state(SettingsSection::Notify);
        let rows = |v: &SettingsValues| -> Vec<String> {
            compose_settings(&st, v, usize::MAX).rows[5..11]
                .iter()
                .map(|r| r.text.trim_end().to_string())
                .collect()
        };
        let shown = rows(&values());
        assert!(shown[1].ends_with("off"), "{shown:?}");
        assert!(shown[2].ends_with("built-in"), "{shown:?}");
        assert!(shown[3].ends_with("built-in"), "{shown:?}");
        assert!(shown[4].ends_with("none"), "{shown:?}");
        assert!(shown[5].ends_with("os default"), "{shown:?}");
        let mut v = values();
        v.sound = crate::mux::config::SoundSettings {
            enabled: true,
            player: "mpv --no-video".to_string(),
            done: format!("/very/long/{}/done.mp3", "x".repeat(80)),
            blocked: "b.wav".to_string(),
            mute: vec!["droid".to_string(), "codex".to_string()],
        };
        let shown = rows(&v);
        assert!(shown[1].ends_with("on"), "{shown:?}");
        assert!(shown[2].ends_with("xx/done.mp3"), "{shown:?}");
        assert!(shown[2].contains('\u{2026}'), "{shown:?}");
        assert!(shown[4].ends_with("droid, codex"), "{shown:?}");
        assert!(shown[5].ends_with("mpv --no-video"), "{shown:?}");
        for row in compose_settings(&st, &v, usize::MAX).rows {
            assert_eq!(row.text.chars().count(), PANEL_WIDTH, "{:?}", row.text);
        }
    }

    /// The keys section scrolls its window with the selection; the
    /// reload row shows the documented prefix+key spelling.
    #[test]
    fn keys_section_scrolls_and_spells_chords() {
        let mut st = state(SettingsSection::Keys);
        let count = st.section.row_count(&st);
        // The reload chord's spelling (row 1, top of the window).
        st.selected = 1;
        let composed = compose_settings(&st, &values(), usize::MAX);
        let reload = composed.rows[5 + 1].text.clone();
        assert!(reload.starts_with(" \u{25B8} reload config"), "{reload}");
        assert!(reload.trim_end().ends_with("C-b C-r"), "{reload}");
        // The window's tail: the last row stays visible.
        st.selected = count - 1;
        st.top = count - BODY_ROWS;
        let composed = compose_settings(&st, &values(), usize::MAX);
        let last = composed.rows[5 + BODY_ROWS - 1].text.clone();
        assert!(last.contains("respawn dead pane"), "{last}");
        assert!(last.trim_end().ends_with(" r"), "{last}");
    }

    /// The five layout-preset chords each get a keys row, spelled
    /// `M-1`..`M-5` by default.
    #[test]
    fn settings_keys_tab_lists_the_five_layout_chords() {
        let expected = [
            ("layout even horizontal", "M-1"),
            ("layout even vertical", "M-2"),
            ("layout main horizontal", "M-3"),
            ("layout main vertical", "M-4"),
            ("layout tiled", "M-5"),
        ];
        let keys = state(SettingsSection::Keys);
        let count = keys.section.row_count(&keys);
        let mut seen = Vec::new();
        for i in 0..count {
            let mut st = state(SettingsSection::Keys);
            st.selected = i;
            st.top = i;
            let row = compose_settings(&st, &values(), usize::MAX).rows[5]
                .text
                .clone();
            // The row's selection pointer and padding lead the label.
            let text = row.trim_start_matches(['\u{25B8}', ' ']);
            for (label, value) in expected {
                if text.starts_with(label) {
                    assert!(
                        text.trim_end().ends_with(value),
                        "{label} spells {value}: {row}"
                    );
                    seen.push((label, value));
                }
            }
        }
        assert_eq!(seen, expected);
    }

    /// The preset mapping round-trips: a live default reads `default`,
    /// an unknown layout reads `custom`, and preset_rows renders the
    /// token lines for writing.
    #[test]
    fn agent_rows_presets_round_trip() {
        let mut v = values();
        assert_eq!(v.agent_rows_preset(), "default");
        v.agent_rows = vec![vec!["agent".to_string()]];
        assert_eq!(v.agent_rows_preset(), "custom");
        assert_eq!(
            SettingsValues::preset_rows("compact"),
            vec![vec!["state_icon".to_string(), "agent".to_string()]]
        );
        assert!(SettingsValues::preset_rows("custom").is_empty());
    }
}
