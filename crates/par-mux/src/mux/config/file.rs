//! The config file's location, loading, and `--gen-config` rendering.

use std::path::{Path, PathBuf};

use super::{
    spell_chord, AgentAppendFile, Chords, ClientSection, ConfigFile, DaemonSection,
    EffectiveConfig, MachineProfile,
};
use crate::mux::theme::{check_name, quoted, ThemeEntry, COLOR_KEYS, MAX_CUSTOM_THEMES};
use serde::Deserialize as _;

/// Environment override for the config file location (`PAR_MUX_CONFIG`),
/// else `<config dir>/par-mux/config.toml` via `dirs::config_dir()`.
/// `None` when the platform has no config dir and no override is set.
pub fn config_file_path() -> Option<PathBuf> {
    // `var_os` reads are allowed (QA-196 targets test WRITES); this is
    // the feature's one production env read.
    if let Some(path) = std::env::var_os("PAR_MUX_CONFIG").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(path));
    }
    dirs::config_dir().map(|dir| dir.join("par-mux").join("config.toml"))
}

/// The text of the config file at `path`. A FIFO with no writer would block
/// `--stop`, a start and `reload-config`, so only a regular file is read (a
/// character device too: `/dev/null` is an empty config).
pub fn read_config_text(path: &Path) -> std::io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let kind = file.metadata()?.file_type();
        if !kind.is_file() && !kind.is_char_device() {
            return Err(std::io::Error::other("not a regular file"));
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut file, &mut text)?;
        Ok(text)
    }
    #[cfg(not(unix))]
    {
        std::fs::read_to_string(path)
    }
}

/// Read and parse the config file at `path`. `Ok(None)` = no file
/// (defaults apply); `Err` = a file exists but cannot be read, or is not
/// valid TOML at the syntax level — callers surface that. A value of the
/// wrong type, an enum value outside the accepted set, or an unknown key
/// or section costs that key or a warning, not the file (PM-012).
pub fn load_file(path: &Path) -> Result<Option<ConfigFile>, String> {
    Ok(load_file_reporting(path)?.map(|(file, _)| file))
}

/// [`load_file`] plus one line per section, key or value that was dropped,
/// for a caller that answers the user (`reload-config`).
pub(crate) fn load_file_reporting(
    path: &Path,
) -> Result<Option<(ConfigFile, Vec<String>)>, String> {
    let text = match read_config_text(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let (file, ignored) = parse_str(&text).map_err(|err| format!("{}: {err}", path.display()))?;
    for line in &ignored {
        log::warn!("par-mux: config: {line}");
    }
    Ok(Some((file, ignored)))
}

/// [`parse_str`] without its list of dropped entries.
#[cfg(test)]
pub(crate) fn load_str(text: &str) -> Result<ConfigFile, String> {
    parse_str(text).map(|(file, _)| file)
}

/// Parse config text with per-key tolerance: each section applies key by
/// key against the schema, so a wrong-typed value (or an enum value
/// outside the accepted set) costs that key — with a warning naming it —
/// while everything valid keeps applying (PM-012, the IMP-001 rule). The
/// second value names everything that was dropped.
fn parse_str(text: &str) -> Result<(ConfigFile, Vec<String>), String> {
    let value: toml::Value =
        toml::from_str(text).map_err(|err| format!("TOML parse failed: {err}"))?;
    let table = value
        .as_table()
        .ok_or_else(|| "config root must be a table".to_string())?;
    let mut file = ConfigFile::default();
    let mut ignored = Vec::new();
    for (section, body) in table {
        match section.as_str() {
            "daemon" => apply_section(&mut file.daemon, body, "daemon", &mut ignored),
            "client" => apply_section(&mut file.client, body, "client", &mut ignored),
            "machines" => apply_machines(&mut file.machines, body, &mut ignored),
            "themes" => apply_themes(&mut file.themes, body, &mut ignored),
            other => ignored.push(format!("ignored: [{other}] is not a known section")),
        }
    }
    // These two are plain strings in the schema, so the trial above accepts
    // any spelling and the daemon falls back to a default.
    for (key, stated, accepted) in [
        (
            "exit-action",
            file.daemon.exit_action.as_deref(),
            &["remove", "hold", "shell"],
        ),
        (
            "split-start-dir",
            file.daemon.split_start_dir.as_deref(),
            &["home-dir", "previous-pane-dir", "workspace-dir"],
        ),
    ] {
        if let Some(value) = stated.filter(|value| !accepted.contains(value)) {
            ignored.push(format!(
                "ignored: daemon.{key} = {value:?} is not one of {}",
                accepted.join(", ")
            ));
        }
    }
    Ok((file, ignored))
}

/// Apply one section's table key by key: unknown keys warn and are
/// dropped; a key whose value does not deserialize warns and is dropped;
/// the surviving keys apply. Cumulative trials pin the failing key even
/// when keys interact.
fn apply_section<T>(section: &mut T, body: &toml::Value, name: &str, ignored: &mut Vec<String>)
where
    T: serde::de::DeserializeOwned + serde::Serialize + Default + Clone,
{
    let Some(entries) = body.as_table() else {
        ignored.push(format!("ignored: [{name}] must be a table"));
        return;
    };
    let mut good = toml::Table::new();
    for (key, value) in entries {
        // The section's schema denies unknown fields, so one trial
        // distinguishes an unrecognized key from a wrong-typed value by
        // the error text.
        let mut trial = good.clone();
        trial.insert(key.clone(), value.clone());
        match T::deserialize(toml::Value::Table(trial.clone())) {
            Ok(_) => good = trial,
            Err(err) if err.to_string().contains("unknown field") => {
                ignored.push(format!("ignored: {name}.{key} is not a known setting"));
            }
            Err(_) => ignored.push(format!("ignored: {name}.{key} = {value} is not valid")),
        }
    }
    match T::deserialize(toml::Value::Table(good)) {
        Ok(parsed) => *section = parsed,
        Err(err) => ignored.push(format!("ignored: [{name}] could not apply: {err}")),
    }
}

/// The `[machines.<label>]` profiles: labels are free-form, so there is
/// no known-key check; each label's table must deserialize as one
/// [`MachineProfile`] or it warns and is dropped on its own.
fn apply_machines(
    map: &mut std::collections::BTreeMap<String, MachineProfile>,
    body: &toml::Value,
    ignored: &mut Vec<String>,
) {
    let Some(entries) = body.as_table() else {
        ignored.push("ignored: [machines] must be a table".to_string());
        return;
    };
    let mut good = toml::Table::new();
    for (label, body) in entries {
        let mut trial = toml::Table::new();
        trial.insert(label.clone(), body.clone());
        if std::collections::BTreeMap::<String, MachineProfile>::deserialize(toml::Value::Table(
            trial,
        ))
        .is_ok()
        {
            good.insert(label.clone(), body.clone());
        } else {
            ignored.push(format!(
                "ignored: [machines.{label}] is not a valid machine profile"
            ));
        }
    }
    if let Ok(map2) = std::collections::BTreeMap::deserialize(toml::Value::Table(good)) {
        *map = map2;
    }
}

/// The `[themes.<name>]` tables: a bad name, color or base, or one past
/// the limit, warns and drops that theme alone.
fn apply_themes(
    map: &mut std::collections::BTreeMap<String, ThemeEntry>,
    body: &toml::Value,
    ignored: &mut Vec<String>,
) {
    let Some(entries) = body.as_table() else {
        ignored.push("ignored: [themes] must be a table".to_string());
        return;
    };
    for (name, body) in entries {
        let checked = check_name(name)
            .map_err(str::to_string)
            .and_then(|()| {
                ThemeEntry::deserialize(body.clone())
                    .map_err(|_| "is not a table of base and colors".to_string())
            })
            .and_then(|entry| entry.resolve().map(|_| entry));
        match checked {
            Ok(entry) if map.len() < MAX_CUSTOM_THEMES => {
                map.insert(name.clone(), entry);
            }
            Ok(_) => ignored.push(format!(
                "ignored: theme {}: too many themes (limit {MAX_CUSTOM_THEMES})",
                quoted(name)
            )),
            Err(why) => ignored.push(format!("ignored: theme {}: {why}", quoted(name))),
        }
    }
}

/// Load the canonical config file (or `Ok(None)` when absent/mislocated),
/// logging a warning and falling back to defaults when it exists but does
/// not parse — unreadable config must not brick daemon startup, the same
/// rule the state file follows (D3.2).
pub fn load_canonical() -> ConfigFile {
    let Some(path) = config_file_path() else {
        return ConfigFile::default();
    };
    match load_file(&path) {
        Ok(file) => file.unwrap_or_default(),
        Err(err) => {
            log::warn!("par-mux: ignoring config: {err}");
            ConfigFile::default()
        }
    }
}

/// A reload's honest variant: absent stays `Ok(None)`-shaped (defaults /
/// current values apply), but a PRESENT file that does not parse is an
/// `Err` — a user editing their config mid-attach must see the mistake
/// on the status row, not have it silently ignored.
pub fn load_canonical_checked() -> Result<ConfigFile, String> {
    let Some(path) = config_file_path() else {
        return Ok(ConfigFile::default());
    };
    Ok(load_file(&path)?.unwrap_or_default())
}

/// Map a resolved `[daemon] socket` value to a socket path: an absolute
/// path stands as-is; anything else (including `default` and empty) names
/// a default socket path.
#[must_use]
pub fn socket_value_to_path(value: &str) -> PathBuf {
    if value.is_empty() {
        return crate::mux::default_socket_path("default");
    }
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        crate::mux::default_socket_path(value)
    }
}

/// Render `eff` as config-file TOML: every setting spelled, with a short
/// header. Round-trips through [`load_file`].
#[must_use]
pub fn render(eff: &EffectiveConfig) -> String {
    render_file(&effective_file(eff))
}

/// `eff` with every display setting at its built-in default.
fn effective_file(eff: &EffectiveConfig) -> ConfigFile {
    // The display defaults come from the one canonical chord set, so the
    // generated file cannot drift from what the client applies (ARC-131).
    let defaults = Chords::with_defaults();
    ConfigFile {
        client: ClientSection {
            prefix: Some(eff.prefix.clone()),
            mode: Some(eff.mode.clone()),
            reload: Some(eff.reload.clone()),
            git_poll_secs: Some(eff.git_poll_secs),
            agents_sort: Some(defaults.agents_sort.clone()),
            session_strip: Some(defaults.session_strip.clone()),
            agent_state_dots: Some(defaults.agent_state_dots.clone()),
            split_right: None,
            layout_even_horizontal: None,
            layout_even_vertical: None,
            layout_main_horizontal: None,
            layout_main_vertical: None,
            layout_tiled: None,
            split_down: None,
            kill_pane: None,
            break_pane: None,
            join_pane: None,
            palette: None,
            new_window: None,
            resize: None,
            resize_step: None,
            swap_prev: None,
            move_window_left: None,
            move_window_right: None,
            tab_strip_left: None,
            tab_strip_right: None,
            swap_next: None,
            workspace_next: None,
            workspace_prev: None,
            help: None,
            picker: Some(spell_chord(&defaults.management.picker)),
            zoom: None,
            rename_window: None,
            rename_pane: None,
            border_cycle: None,
            border_color_cycle: None,
            pane_color: None,
            label_toggle: None,
            workspace_picker: None,
            sidebar: None,
            status_bar: None,
            respawn: None,
            notify_jump: None,
            sidebar_width: Some(defaults.sidebar_width),
            sidebar_on_launch: Some(defaults.sidebar_on_launch),
            agent_rows: Some(defaults.agent_rows.clone()),
            notify_delivery: Some(defaults.notify_delivery.clone()),
            notify_states: Some(defaults.notify_states.clone()),
            sound: Some(defaults.sound.enabled),
            sound_player: Some(defaults.sound.player.clone()),
            sound_done: Some(defaults.sound.done.clone()),
            sound_blocked: Some(defaults.sound.blocked.clone()),
            sound_mute: Some(defaults.sound.mute.clone()),
            border_lines: Some(defaults.border_lines.clone()),
            pane_borders: None,
            show_label_in_border: Some(defaults.show_label_in_border),
            pane_gaps: Some(defaults.pane_gaps),
            tab_width_min: Some(defaults.tab_width_min),
            tab_width_max: Some(defaults.tab_width_max),
            scrollbar_gutter: Some(defaults.scrollbar_gutter),
            copy_mode_auto_exit: Some(defaults.copy_mode_auto_exit),
            change_cursor_shape: Some(defaults.change_cursor_shape),
            kitty_graphics: Some(defaults.kitty_graphics),
            pane_clipboard: Some(defaults.pane_clipboard),
            pane_hyperlinks: Some(defaults.pane_hyperlinks),
            cell_borders: Some(defaults.cell_borders.clone()),
            session_picker: Some(defaults.session_picker),
            prefer_default_workspace: Some(defaults.prefer_default_workspace),
            git_status: Some(defaults.git_status),
            border_active_color: Some(eff.border_active_color.clone()),
            border_color: Some(eff.border_color.clone()),
            scrollbar_thumb_color: Some(eff.scrollbar_thumb_color.clone()),
            background_color: Some(eff.background_color.clone()),
            theme: Some(defaults.theme.clone()),
            theme_dark: Some(defaults.theme_dark.clone()),
            theme_light: Some(defaults.theme_light.clone()),
            popup: None,
        },
        daemon: DaemonSection {
            auto_update: eff.auto_update,
            update_interval: Some(eff.update_interval.clone()),
            socket: Some(eff.socket.clone()),
            state_dir: Some(eff.state_dir.clone()),
            pane_endpoints: Some(eff.pane_endpoints),
            expose_control_socket: Some(eff.expose_control_socket),
            xterm_resize_reflow: Some(eff.xterm_resize_reflow),
            scrollback_lines: Some(eff.scrollback_lines),
            scrollback_budget_cells: Some(eff.scrollback_budget_cells),
            max_active_readers: Some(eff.max_active_readers),
            remain_on_exit: Some(eff.remain_on_exit),
            exit_action: Some(eff.exit_action.name().to_string()),
            exit_empty: Some(eff.exit_empty),
            split_start_dir: Some(eff.split_start_dir.clone()),
            agent_resume_prompt: Some(eff.agent_resume_prompt.clone()),
            agent_append: AgentAppendFile {
                claude: Some(eff.agent_append.claude.clone()),
                codex: Some(eff.agent_append.codex.clone()),
                grok: Some(eff.agent_append.grok.clone()),
                muse: Some(eff.agent_append.muse.clone()),
                droid: Some(eff.agent_append.droid.clone()),
                copilot: Some(eff.agent_append.copilot.clone()),
                cursor: Some(eff.agent_append.cursor.clone()),
                kimi: Some(eff.agent_append.kimi.clone()),
                qwen: Some(eff.agent_append.qwen.clone()),
                qodercli: Some(eff.agent_append.qodercli.clone()),
                devin: Some(eff.agent_append.devin.clone()),
                gemini: Some(eff.agent_append.gemini.clone()),
                amp: Some(eff.agent_append.amp.clone()),
                mastracode: Some(eff.agent_append.mastracode.clone()),
            },
        },
        machines: Default::default(),
        themes: Default::default(),
    }
}

/// The file text: header, the tables, the theme example.
fn render_file(file: &ConfigFile) -> String {
    let mut out = String::from(
        "# par-mux configuration.\n\
         # Precedence: CLI flags > environment > this file > built-in defaults.\n\
         # Regenerate with: par-mux --gen-config [--force]\n",
    );
    let body = toml::to_string_pretty(file).unwrap_or_default();
    out.push_str(&body);
    out.push_str(&theme_example());
    out
}

/// The commented `[themes.<name>]` example that ends the generated file.
/// It follows the last table so that uncommenting it stays valid TOML.
fn theme_example() -> String {
    format!(
        "\n# Custom themes: a [themes.<name>] table is a `base` preset plus any of\n\
         # these colors, each \"#rrggbb\":\n\
         #   {}\n\
         # Name it in [client] theme, theme-dark or theme-light. The settings\n\
         # dialog can make one too (borders tab, \"new theme…\").\n\
         # Uncomment to define one:\n\
         # [themes.dusk]\n\
         # base = \"tokyo-night\"\n\
         # accent = \"#ff8800\"\n",
        COLOR_KEYS.join(", ")
    )
}

/// The `[client]` keys [`EffectiveConfig`] supplies: a forced rewrite takes
/// them from it, not from the file being replaced.
const EFFECTIVE_CLIENT_KEYS: [&str; 8] = [
    "prefix",
    "mode",
    "reload",
    "git-poll-secs",
    "border-active-color",
    "border-color",
    "scrollbar-thumb-color",
    "background-color",
];

/// Carry what `old` set, and `eff` does not supply, into `file`: the other
/// `[client]` keys, the machines and the themes.
fn keep_file_settings(file: &mut ConfigFile, old: ConfigFile) {
    let table = |client: &ClientSection| toml::Table::try_from(client).unwrap_or_default();
    let mut client = table(&file.client);
    client.extend(
        table(&old.client)
            .into_iter()
            .filter(|(key, _)| !EFFECTIVE_CLIENT_KEYS.contains(&key.as_str())),
    );
    if let Ok(merged) = ClientSection::deserialize(toml::Value::Table(client)) {
        file.client = merged;
    }
    file.machines = old.machines;
    file.themes = old.themes;
}

/// Write `eff` as the config file at `path`, refusing to overwrite an
/// existing file unless `force`. A forced rewrite of a file that parses
/// keeps its other settings, machines and themes; comments and dropped
/// entries are lost. The write is atomic and holds the config lock. Returns
/// an error message on refusal or I/O failure.
pub fn write_file(path: &Path, eff: &EffectiveConfig, force: bool) -> Result<(), String> {
    let at = |err: std::io::Error| format!("{}: {err}", path.display());
    super::write::locked(path, || {
        if path.exists() && !force {
            return Err(format!(
                "{} already exists; pass --force to overwrite",
                path.display()
            ));
        }
        // A file nobody can read may hold anything, and the rename would
        // replace it. One that is not UTF-8 is only a file that does not parse.
        if let Err(err) = read_config_text(path) {
            use std::io::ErrorKind::{InvalidData, NotFound, Other};
            if !matches!(err.kind(), NotFound | InvalidData | Other) {
                return Err(at(err));
            }
        }
        let mut file = effective_file(eff);
        if let Ok(Some(old)) = load_file(path) {
            keep_file_settings(&mut file, old);
        }
        super::write::replace(path, &render_file(&file)).map_err(at)
    })
}
