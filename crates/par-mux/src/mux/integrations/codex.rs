//! codex arm: codex reads claude-format hooks from `~/.codex/hooks.json`,
//! gated by a `[features] hooks = true` flag in `~/.codex/config.toml`
//! (herdr's proven model). Installing merges matcher-less entries for the
//! five lifecycle events codex fires (SessionStart, UserPromptSubmit,
//! PermissionRequest, Stop, SessionEnd — `HOOK_EVENT_NAMES` in codex's
//! hooks crate, claude-wire names) into hooks.json with the engine in
//! [`super`] and enables the flag with a comment-preserving line edit;
//! uninstall removes the entries and the script but leaves the flag —
//! without hook entries it enables nothing.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::hook_entries::{merge_entries, unmerge_entries, HookEntry};
use super::{
    has_command, home_dir, hook_asset_path as asset_path_for, hook_command_with_action,
    remove_marked_file, save_settings, write_hook_asset,
};

const CODEX_HOOK_ASSET_POSIX: &str =
    include_str!("../../../integrations/hooks/par-mux-codex-session-hook.sh");
const CODEX_HOOK_ASSET_WINDOWS: &str =
    include_str!("../../../integrations/hooks/par-mux-codex-session-hook.ps1");

/// The asset file name for the current platform — the `.ps1` port on
/// Windows, the `.sh` reporter elsewhere. Runtime-selected (not cfg-split)
/// so both arms compile on every platform and the selection is assertable
/// in tests instead of invisible to the non-Windows build.
fn codex_hook_install_name() -> &'static str {
    if cfg!(windows) {
        "par-mux-codex-session-hook.ps1"
    } else {
        "par-mux-codex-session-hook.sh"
    }
}

/// The hook asset contents for the current platform.
fn codex_hook_asset() -> &'static str {
    if cfg!(windows) {
        CODEX_HOOK_ASSET_WINDOWS
    } else {
        CODEX_HOOK_ASSET_POSIX
    }
}

/// Marker identifying the installed codex script as ours.
pub const CODEX_HOOK_MARKER: &str = "PAR_MUX_INTEGRATION_ID=codex";

const CODEX_HOME_ENV_VAR: &str = "CODEX_HOME";
const CODEX_HOOKS_FILE_NAME: &str = "hooks.json";
const CODEX_CONFIG_FILE_NAME: &str = "config.toml";

/// Outcome of a codex hook install.
#[derive(Debug)]
pub struct CodexHookInstall {
    /// Where the hook script asset was written.
    pub hook_path: PathBuf,
    /// The claude-format hooks file that was merged into.
    pub hooks_path: PathBuf,
    /// The TOML config whose `[features] hooks` flag was enabled.
    pub config_path: PathBuf,
    /// Whether hooks.json changed (false = our entry was already present).
    pub hooks_changed: bool,
    /// Whether config.toml changed (false = the flag was already enabled).
    pub config_changed: bool,
}

/// Outcome of a codex hook uninstall.
#[derive(Debug)]
pub struct CodexHookUninstall {
    /// Where the hook script asset lived.
    pub hook_path: PathBuf,
    /// The claude-format hooks file our entry was removed from.
    pub hooks_path: PathBuf,
    /// The flag in this file is deliberately left behind — see the module doc.
    pub config_path: PathBuf,
    /// Whether hooks.json changed (false = our entry was not there).
    pub hooks_changed: bool,
    /// Whether the hook script asset was actually ours to delete.
    pub hook_removed: bool,
}

/// Resolve the codex config home (`$CODEX_HOME`, which codex honors, else
/// `~/.codex`).
pub fn codex_config_dir() -> io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(CODEX_HOME_ENV_VAR).filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(home_dir()?.join(".codex"))
}

/// Where the hook script asset lives: par-mux's own config directory.
/// The installed hook asset's currency against the bundled copy —
/// the version-aware half of the status surfaces.
pub(crate) fn hook_asset_state() -> crate::mux::integrations::AssetState {
    match hook_asset_path() {
        Ok(path) => crate::mux::integrations::AssetState::at(&path, codex_hook_asset()),
        Err(_) => crate::mux::integrations::AssetState::absent(codex_hook_asset()),
    }
}

fn hook_asset_path() -> io::Result<PathBuf> {
    asset_path_for(codex_hook_install_name())
}

/// The hooks.json entries par-mux installs, in merge order: the event name
/// and the action-bearing command (claude's model — the action picks the
/// asset's arm, the event key only routes the invocation; codex documents
/// the claude-wire names as its stable `HOOK_EVENT_NAMES`). Codex ignores
/// matcher fields on these events, so every group is matcher-less.
fn install_entries(hook_path: &Path) -> [HookEntry; 5] {
    [
        HookEntry::any("SessionStart", codex_hook_command(hook_path)),
        HookEntry::any(
            "UserPromptSubmit",
            hook_command_with_action(hook_path, "prompt"),
        ),
        HookEntry::any(
            "PermissionRequest",
            hook_command_with_action(hook_path, "question"),
        ),
        HookEntry::any("Stop", hook_command_with_action(hook_path, "stop")),
        HookEntry::any("SessionEnd", hook_command_with_action(hook_path, "release")),
    ]
}

/// Install the codex session hook: write the script asset, merge the five
/// lifecycle entries into hooks.json, and enable `[features] hooks`.
pub fn install_codex_hook() -> io::Result<CodexHookInstall> {
    install_codex_hook_into(&codex_config_dir()?, &hook_asset_path()?)
}

/// Install with explicit paths (test/install seam).
pub fn install_codex_hook_into(codex_dir: &Path, hook_path: &Path) -> io::Result<CodexHookInstall> {
    if !codex_dir.is_dir() {
        return Err(super::install_skipped(format!(
            "codex config directory not found at {}. install codex first",
            codex_dir.display()
        )));
    }
    let hooks_path = codex_dir.join(CODEX_HOOKS_FILE_NAME);
    let config_path = codex_dir.join(CODEX_CONFIG_FILE_NAME);

    let hooks_content = read_or_default(&hooks_path, "{}\n")?;
    let config_content = read_or_default(&config_path, "")?;

    // Merge and verify BOTH files before writing anything: a malformed user
    // config must fail with every file — and the asset — untouched. All five
    // entries merge against the sequentially updated text so a fresh install
    // (or an upgrade from the SessionStart-only version) splices in one
    // write.
    let (current, hooks_changed) =
        merge_entries(hooks_content, &hooks_path, &install_entries(hook_path))?;
    let config_updated = ensure_features_hooks_true(&config_content, &config_path)?;

    write_hook_asset(hook_path, codex_hook_asset())?;

    if hooks_changed {
        save_settings(&hooks_path, &current)?;
    }
    if let Some(updated) = &config_updated {
        save_settings(&config_path, updated)?;
    }

    Ok(CodexHookInstall {
        hook_path: hook_path.to_path_buf(),
        hooks_path,
        config_path,
        hooks_changed,
        config_changed: config_updated.is_some(),
    })
}

/// Uninstall the codex session hook: remove our entries from hooks.json and
/// delete the script asset when it is ours. The `[features] hooks` flag in
/// config.toml is left behind: without hook entries it enables nothing, and
/// removing a flag the user may have set themselves is not ours to decide.
pub fn uninstall_codex_hook() -> io::Result<CodexHookUninstall> {
    uninstall_codex_hook_into(&codex_config_dir()?, &hook_asset_path()?)
}

/// Uninstall with explicit paths (test/install seam).
pub fn uninstall_codex_hook_into(
    codex_dir: &Path,
    hook_path: &Path,
) -> io::Result<CodexHookUninstall> {
    let hooks_path = codex_dir.join(CODEX_HOOKS_FILE_NAME);
    let config_path = codex_dir.join(CODEX_CONFIG_FILE_NAME);

    let mut hooks_changed = false;
    if hooks_path.is_file() {
        let content = fs::read_to_string(&hooks_path)?;
        if let Some(updated) = unmerge_entries(&content, &hooks_path, &install_entries(hook_path))?
        {
            save_settings(&hooks_path, &updated)?;
            hooks_changed = true;
        }
    }

    let hook_removed = remove_marked_file(hook_path, CODEX_HOOK_MARKER)?;

    Ok(CodexHookUninstall {
        hook_path: hook_path.to_path_buf(),
        hooks_path,
        config_path,
        hooks_changed,
        hook_removed,
    })
}

/// The hooks.json command: `sh <script> session` on POSIX, herdr's
/// powershell -File form on Windows — both always quote the path (the
/// grok-arm heritage).
fn codex_hook_command(hook_path: &Path) -> String {
    hook_command_with_action(hook_path, "session")
}

fn read_or_default(path: &Path, default: &str) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(content),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(default.to_string()),
        Err(err) => Err(err),
    }
}

/// Enable `[features] hooks = true` in codex config.toml text. `Ok(None)` =
/// already enabled, byte-exact no-op. The edit is a line splice that never
/// moves untouched bytes, and the result is verified by a real TOML parse
/// before the caller is allowed to write it.
fn ensure_features_hooks_true(content: &str, config_path: &Path) -> io::Result<Option<String>> {
    // Parse before touching: a config that is not valid TOML is a clear
    // error with nothing written, mirroring the jsonc arms.
    let parsed = toml::from_str::<toml::Table>(content).map_err(|err| {
        io::Error::other(format!("failed to parse {}: {err}", config_path.display()))
    })?;
    if features_hooks_enabled(&parsed) {
        return Ok(None);
    }
    // An explicit `hooks = false` is the user's own switch (they may have
    // turned hooks off to silence their own hooks.json entries): flipping it
    // would re-enable them silently, and uninstall never restores it.
    if features_hooks_value(&parsed) == Some(false) {
        return Err(super::install_skipped(format!(
            "hooks disabled in {} [features]: set hooks = true there to enable the codex hook",
            config_path.display()
        )));
    }

    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let trailing_newline = content.ends_with('\n');
    let mut features_header_index = None;
    let mut hooks_line_index = None;
    let mut in_features = false;

    for (index, line) in lines.iter().enumerate() {
        if let Some(header) = toml_table_header(line) {
            in_features = header == "[features]";
            if in_features && features_header_index.is_none() {
                features_header_index = Some(index);
            }
            continue;
        }
        if in_features && hooks_line_index.is_none() && is_toml_key(line, "hooks") {
            hooks_line_index = Some(index);
        }
    }

    let updated = if let Some(hooks_index) = hooks_line_index {
        let line = &lines[hooks_index];
        let comment = toml_comment_start(line).map(str::to_string);
        lines[hooks_index] = match comment {
            Some(comment) => format!("hooks = true {comment}"),
            None => "hooks = true".to_string(),
        };
        join_toml_lines(lines, trailing_newline)
    } else if let Some(header_index) = features_header_index {
        lines.insert(header_index + 1, "hooks = true".to_string());
        join_toml_lines(lines, trailing_newline)
    } else {
        let mut result = content.trim_end_matches('\n').to_string();
        if !result.is_empty() {
            result.push('\n');
            result.push('\n');
        }
        result.push_str("[features]\nhooks = true\n");
        result
    };

    // Fail closed: the edited text must parse back with the flag enabled
    // before the caller is allowed to write it. A dotted
    // `features = { hooks = false }` conflicts with the appended table and
    // fails here — correctly, since a line edit cannot flip that form.
    let reparsed = toml::from_str::<toml::Table>(&updated).map_err(|err| {
        io::Error::other(format!(
            "failed to safely update codex config at {}: {err}",
            config_path.display()
        ))
    })?;
    if !features_hooks_enabled(&reparsed) {
        return Err(io::Error::other(format!(
            "failed to safely update codex config at {}",
            config_path.display()
        )));
    }
    Ok(Some(updated))
}

fn features_hooks_value(config: &toml::Table) -> Option<bool> {
    config
        .get("features")
        .and_then(|features| features.get("hooks"))
        .and_then(|hooks| hooks.as_bool())
}

fn features_hooks_enabled(config: &toml::Table) -> bool {
    features_hooks_value(config) == Some(true)
}

fn join_toml_lines(lines: Vec<String>, trailing_newline: bool) -> String {
    let mut result = lines.join("\n");
    if trailing_newline || result.is_empty() {
        result.push('\n');
    }
    result
}

/// The table header of a TOML line (`[features]`, `[[hooks]]`), or None for
/// anything else — including a `[features]` inside brackets-quoted keys, which
/// codex config does not use. Ported from herdr's codex integration.
fn toml_table_header(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || !trimmed.starts_with('[') {
        return None;
    }

    let header_end = if trimmed.starts_with("[[") {
        trimmed.find("]]").map(|index| index + 2)?
    } else {
        trimmed.find(']').map(|index| index + 1)?
    };
    let header = &trimmed[..header_end];
    let rest = trimmed[header_end..].trim_start();
    if !rest.is_empty() && !rest.starts_with('#') {
        return None;
    }

    Some(header)
}

/// Whether a line assigns to `key` at table-body level (`key = ...`).
/// `codex_hooks` and `hooks_extra` do not match `hooks`. Ported from herdr.
fn is_toml_key(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.starts_with('#') || !trimmed.starts_with(key) {
        return false;
    }

    trimmed[key.len()..].trim_start().starts_with('=')
}

/// The ` # comment` suffix of a TOML value, honoring quotes so a `#` inside a
/// string is not mistaken for one. Ported from herdr.
fn toml_comment_start(value: &str) -> Option<&str> {
    let mut quote = None;
    let mut escaped = false;
    for (index, ch) in value.char_indices() {
        if let Some(quote_char) = quote {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
                continue;
            }
            if ch == quote_char {
                quote = None;
            }
            continue;
        }

        match ch {
            '"' | '\'' => quote = Some(ch),
            '#' if index == 0 || value[..index].ends_with(char::is_whitespace) => {
                return Some(&value[index..]);
            }
            _ => {}
        }
    }

    None
}

/// Startup self-heal: rewrite the script asset when hooks.json still carries
/// our entry but the script is gone — the hooks directory has repeatedly
/// been deleted out from under live registrations while the entries in the
/// agent's own config survived.
pub fn heal_codex_hook_asset() {
    let Ok(codex_dir) = codex_config_dir() else {
        return; // no home to resolve against — nothing to heal
    };
    let Ok(hook_path) = hook_asset_path() else {
        return;
    };
    if let Err(err) = heal_codex_hook_asset_into(&codex_dir, &hook_path) {
        log::warn!("codex mux-hook heal skipped: {err}");
    }
}

/// Whether codex's hooks.json carries par-mux's SessionStart entry
/// (read-only).
pub(crate) fn codex_hook_installed() -> bool {
    let Ok(codex_dir) = codex_config_dir() else {
        return false;
    };
    let hooks_path = codex_dir.join(CODEX_HOOKS_FILE_NAME);
    let Ok(content) = fs::read_to_string(&hooks_path) else {
        return false;
    };
    let Ok(hook_path) = hook_asset_path() else {
        return false;
    };
    let command = codex_hook_command(&hook_path);
    has_command(&content, &hooks_path, &command, "SessionStart").unwrap_or(false)
}

/// Heal with explicit paths (test seam). `Ok(())` in every skip case:
/// script present, agent not installed, or our entry not registered. A
/// malformed hooks.json surfaces as an error with nothing written. Neither
/// hooks.json nor config.toml is ever touched.
pub(crate) fn heal_codex_hook_asset_into(codex_dir: &Path, hook_path: &Path) -> io::Result<()> {
    if hook_path.exists() {
        return Ok(());
    }
    let hooks_path = codex_dir.join(CODEX_HOOKS_FILE_NAME);
    let Ok(content) = fs::read_to_string(&hooks_path) else {
        return Ok(()); // agent not installed — nothing registers the script
    };
    let command = codex_hook_command(hook_path);
    if has_command(&content, &hooks_path, &command, "SessionStart")? {
        write_hook_asset(hook_path, codex_hook_asset())?;
        // The deleter is unidentified; this line dates any recurrence in the debug log.
        log::info!("mux hook heal: restored {}", hook_path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as JsonValue;
    use std::fs;
    use std::path::Path;

    use super::super::parse_serde;

    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    #[test]
    fn heal_rewrites_a_deleted_script_and_leaves_agent_files_untouched() {
        let root = temp_root();
        let codex_dir = root.path().join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), REAL_WORLD_CONFIG).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        let hook = root.path().join("par-mux-codex-session-hook.sh");
        install_codex_hook_into(&codex_dir, &hook).unwrap();
        let hooks_after_install = fs::read_to_string(codex_dir.join("hooks.json")).unwrap();
        let config_after_install = fs::read_to_string(codex_dir.join("config.toml")).unwrap();
        fs::remove_file(&hook).unwrap();

        heal_codex_hook_asset_into(&codex_dir, &hook).unwrap();

        assert_eq!(fs::read_to_string(&hook).unwrap(), codex_hook_asset());
        assert_eq!(
            fs::read_to_string(codex_dir.join("hooks.json")).unwrap(),
            hooks_after_install
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            config_after_install
        );
    }

    #[test]
    fn heal_does_not_create_a_script_without_registration() {
        let root = temp_root();
        let codex_dir = root.path().join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        let hook = root.path().join("par-mux-codex-session-hook.sh");

        heal_codex_hook_asset_into(&codex_dir, &hook).unwrap();

        assert!(!hook.exists());
    }

    /// A realistic codex config.toml: comments, nested tables — including a
    /// profile-scoped features table that must not be mistaken for the
    /// top-level one — and no hooks flag yet.
    const REAL_WORLD_CONFIG: &str = r#"# codex configuration
model = "gpt-5-codex"
notify = ["notify-send", "--app-name", "codex"]

[profiles.work.features]
hooks = false

[features]
# experimental toggles
web_search = true

[mcp_servers.github]
command = "gh"
args = ["mcp", "serve"]
"#;

    /// A hooks.json a user might already have: their own SessionStart hook
    /// and an unrelated event.
    const REAL_WORLD_HOOKS: &str = r#"{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/usr/local/bin/codex-motd"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/usr/local/bin/codex-done"
          }
        ]
      }
    ]
  }
}
"#;

    fn installed_command(hook_path: &Path) -> String {
        codex_hook_command(hook_path)
    }

    fn session_start_commands(content: &str) -> Vec<String> {
        let value: JsonValue = parse_serde(content, Path::new("<test>")).expect("parses");
        value
            .get("hooks")
            .and_then(|hooks| hooks.get("SessionStart"))
            .and_then(JsonValue::as_array)
            .expect("SessionStart array")
            .iter()
            .flat_map(|group| {
                group
                    .get("hooks")
                    .and_then(JsonValue::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(|entry| entry.get("command").and_then(JsonValue::as_str))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .map(String::from)
            .collect()
    }

    fn features_hooks(config: &str) -> Option<bool> {
        toml::from_str::<toml::Table>(config)
            .expect("parses")
            .get("features")
            .and_then(|f| f.get("hooks"))
            .and_then(|v| v.as_bool())
    }

    #[test]
    fn install_preserves_user_toml_entries_comments_and_formatting() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), REAL_WORLD_CONFIG).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let result = install_codex_hook_into(&codex_dir, &hook).unwrap();

        assert!(result.hooks_changed && result.config_changed);

        // Every line of the user's TOML survives verbatim.
        let config = fs::read_to_string(&result.config_path).unwrap();
        for line in REAL_WORLD_CONFIG.lines() {
            assert!(
                config.contains(line),
                "user toml line must survive untouched: {line}"
            );
        }
        assert_eq!(features_hooks(&config), Some(true));
        assert_eq!(
            toml::from_str::<toml::Table>(&config)
                .unwrap()
                .get("profiles")
                .and_then(|p| p.get("work"))
                .and_then(|w| w.get("features"))
                .and_then(|f| f.get("hooks"))
                .and_then(|v| v.as_bool()),
            Some(false),
            "the profile-scoped features table is not ours to touch"
        );

        // Every line of the user's hooks.json survives, ours joins theirs.
        let hooks = fs::read_to_string(&result.hooks_path).unwrap();
        for line in REAL_WORLD_HOOKS.lines() {
            assert!(
                hooks.contains(line),
                "user hooks line must survive untouched: {line}"
            );
        }
        let mut commands = session_start_commands(&hooks);
        commands.sort();
        let mut expected = vec![
            "/usr/local/bin/codex-motd".to_string(),
            installed_command(&hook),
        ];
        expected.sort();
        assert_eq!(commands, expected);

        // The entry is matcher-less (codex has no claude matcher space).
        let value: JsonValue = parse_serde(&hooks, Path::new("<test>")).unwrap();
        let ours = &value["hooks"]["SessionStart"]
            .as_array()
            .unwrap()
            .iter()
            .find(|group| {
                group
                    .get("hooks")
                    .and_then(JsonValue::as_array)
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| {
                            entry.get("command").and_then(JsonValue::as_str)
                                == Some(installed_command(&hook).as_str())
                        })
                    })
            })
            .expect("our group");
        assert!(ours.get("matcher").is_none());

        let asset = fs::read_to_string(&hook).unwrap();
        assert_eq!(asset, codex_hook_asset());
        assert!(asset.contains(CODEX_HOOK_MARKER));
        assert!(asset.contains("CODEX_THREAD_ID"));
        assert!(
            asset.contains("PAR_MUX_INTEGRATION_VERSION=4"),
            "the idle-capture regeneration bumps the integration version: {asset}"
        );
        let resume_argv = if cfg!(windows) {
            r#"@("codex", "resume", "$sessionId")"#
        } else {
            r#""codex", "resume", session_id"#
        };
        assert!(asset.contains(resume_argv));
        assert!(!asset.contains("HERDR_"), "fully env-renamed port");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&hook).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755, "the hook must be executable");
        }
    }

    #[test]
    fn an_explicit_disabled_flag_is_never_flipped_and_nothing_is_written() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let original = "[features]\nhooks = false # keep me\n";
        fs::write(codex_dir.join("config.toml"), original).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let err = install_codex_hook_into(&codex_dir, &hook).unwrap_err();

        assert!(
            super::super::is_install_skipped(&err),
            "a user's own switch is a skip, not a failure: {err}"
        );
        assert!(err.to_string().contains("hooks disabled"), "{err}");
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            original
        );
        assert!(!codex_dir.join("hooks.json").exists(), "no leftover {{}}");
        assert!(!hook.exists(), "not even the asset is written");
    }

    #[test]
    fn a_config_without_features_gets_the_table_appended() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        let hook = root.path().join(codex_hook_install_name());

        install_codex_hook_into(&codex_dir, &hook).unwrap();

        let config = fs::read_to_string(codex_dir.join("config.toml")).unwrap();
        assert!(config.starts_with("model = \"gpt-5\"\n\n[features]\nhooks = true\n"));
        assert_eq!(features_hooks(&config), Some(true));
    }

    #[test]
    fn a_missing_config_and_hooks_file_are_created() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let result = install_codex_hook_into(&codex_dir, &hook).unwrap();

        assert!(result.hooks_changed && result.config_changed);
        let config = fs::read_to_string(&result.config_path).unwrap();
        assert_eq!(config, "[features]\nhooks = true\n");
        let commands = session_start_commands(&fs::read_to_string(&result.hooks_path).unwrap());
        assert_eq!(commands, vec![installed_command(&hook)]);
    }

    #[test]
    fn reinstall_is_a_byte_exact_noop() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), REAL_WORLD_CONFIG).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        install_codex_hook_into(&codex_dir, &hook).unwrap();
        let config_once = fs::read_to_string(codex_dir.join("config.toml")).unwrap();
        let hooks_once = fs::read_to_string(codex_dir.join("hooks.json")).unwrap();

        let second = install_codex_hook_into(&codex_dir, &hook).unwrap();
        assert!(
            !second.hooks_changed && !second.config_changed,
            "reinstall is a no-op on both files"
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            config_once
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("hooks.json")).unwrap(),
            hooks_once
        );
    }

    #[test]
    fn a_dotted_features_table_fails_closed_and_writes_nothing() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        // A line edit cannot flip a dotted/inline features table without
        // creating a duplicate definition — refuse instead. (The flag is
        // unset here, so this is the line-splice failure and not the
        // explicit-false skip.)
        fs::write(
            codex_dir.join("config.toml"),
            "model = \"gpt-5\"\nfeatures = { web_search = true }\n",
        )
        .unwrap();
        let original_hooks = "{}\n";
        fs::write(codex_dir.join("hooks.json"), original_hooks).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let err = install_codex_hook_into(&codex_dir, &hook)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("failed to safely update codex config"),
            "error names the file and the refusal: {err}"
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            "model = \"gpt-5\"\nfeatures = { web_search = true }\n"
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("hooks.json")).unwrap(),
            original_hooks
        );
        assert!(!hook.exists(), "not even the asset is written");
    }

    #[test]
    fn malformed_toml_fails_and_writes_nothing() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let original_config = "model = \n";
        fs::write(codex_dir.join("config.toml"), original_config).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let err = install_codex_hook_into(&codex_dir, &hook)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("failed to parse"),
            "error names the file: {err}"
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            original_config
        );
        assert!(!hook.exists());
    }

    #[test]
    fn malformed_hooks_json_fails_and_writes_nothing() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        let original_hooks = "{oops";
        fs::write(codex_dir.join("hooks.json"), original_hooks).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let err = install_codex_hook_into(&codex_dir, &hook)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("failed to parse"),
            "error names the file: {err}"
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("hooks.json")).unwrap(),
            original_hooks
        );
        assert_eq!(
            fs::read_to_string(codex_dir.join("config.toml")).unwrap(),
            "model = \"gpt-5\"\n",
            "the verified-but-unwritten config edit never reaches disk"
        );
        assert!(!hook.exists());
    }

    #[test]
    fn missing_codex_directory_is_an_actionable_error() {
        let root = temp_root();
        let hook = root.path().join(codex_hook_install_name());

        let err = install_codex_hook_into(&root.path().join("never"), &hook)
            .unwrap_err()
            .to_string();

        assert!(
            err.contains("codex config directory not found at"),
            "error must name the path: {err}"
        );
        assert!(
            err.contains("install codex first"),
            "error must say what to do: {err}"
        );
    }

    #[test]
    fn uninstall_restores_hooks_json_and_leaves_the_flag() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), REAL_WORLD_CONFIG).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        let hook = root.path().join(codex_hook_install_name());
        install_codex_hook_into(&codex_dir, &hook).unwrap();

        let result = uninstall_codex_hook_into(&codex_dir, &hook).unwrap();

        assert!(result.hooks_changed && result.hook_removed);
        // hooks.json is byte-identical to before we ever touched it.
        assert_eq!(
            fs::read_to_string(&result.hooks_path).unwrap(),
            REAL_WORLD_HOOKS
        );
        // The flag stays: without hook entries it enables nothing, and it may
        // predate our install.
        assert_eq!(
            features_hooks(&fs::read_to_string(&result.config_path).unwrap()),
            Some(true)
        );
        assert!(!hook.exists());
    }

    #[test]
    fn uninstall_removes_our_entry_from_a_mixed_group_and_keeps_the_users() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let command = installed_command(&root.path().join(codex_hook_install_name()));
        // A group the user built that carries BOTH their command and ours.
        let mixed = format!(
            r#"{{"hooks":{{"SessionStart":[{{"hooks":[{{"type":"command","command":"/usr/local/bin/codex-motd"}},{{"type":"command","command":{command}}}]}}]}}}}"#,
            command = serde_json::to_string(&command).unwrap()
        );
        fs::write(codex_dir.join("hooks.json"), mixed).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        uninstall_codex_hook_into(&codex_dir, &hook).unwrap();

        let after = fs::read_to_string(codex_dir.join("hooks.json")).unwrap();
        assert_eq!(
            session_start_commands(&after),
            vec!["/usr/local/bin/codex-motd".to_string()],
            "the user's entry survives, ours is gone"
        );
    }

    #[test]
    fn uninstall_noops_when_absent_and_leaves_foreign_assets_alone() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        // A same-named asset that is NOT ours.
        let hook = root.path().join(codex_hook_install_name());
        fs::write(&hook, "// user's own script, no marker\n").unwrap();

        let result = uninstall_codex_hook_into(&codex_dir, &hook).unwrap();

        assert!(!result.hooks_changed);
        assert!(
            !result.hook_removed,
            "a file without our marker is not ours"
        );
        assert_eq!(
            fs::read_to_string(&result.hooks_path).unwrap(),
            REAL_WORLD_HOOKS
        );
        assert_eq!(
            fs::read_to_string(&hook).unwrap(),
            "// user's own script, no marker\n"
        );
    }

    #[test]
    fn install_preserves_both_files_modes() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(codex_dir.join("config.toml"), REAL_WORLD_CONFIG).unwrap();
        fs::write(codex_dir.join("hooks.json"), REAL_WORLD_HOOKS).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                codex_dir.join("config.toml"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            fs::set_permissions(
                codex_dir.join("hooks.json"),
                fs::Permissions::from_mode(0o600),
            )
            .unwrap();
            let hook = root.path().join(codex_hook_install_name());

            install_codex_hook_into(&codex_dir, &hook).unwrap();

            let config_mode = fs::metadata(codex_dir.join("config.toml"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let hooks_mode = fs::metadata(codex_dir.join("hooks.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(config_mode, 0o600, "the atomic rewrite preserves the mode");
            assert_eq!(hooks_mode, 0o600, "the atomic rewrite preserves the mode");
        }
    }

    #[test]
    fn the_windows_ps1_asset_is_a_marked_reporter_port() {
        // The uninstall marker and the reporter contract, checked against the
        // asset contents directly so the .ps1 variant cannot drift from the
        // .sh reporter shape it ports (the file is never installed on this
        // platform, so nothing else would catch it).
        assert!(CODEX_HOOK_ASSET_WINDOWS.contains(CODEX_HOOK_MARKER));
        assert!(
            CODEX_HOOK_ASSET_WINDOWS.contains("pane.report_agent_session"),
            "speaks the same control-socket method"
        );
        assert!(
            CODEX_HOOK_ASSET_WINDOWS.contains("session-idle"),
            "the fresh-pane idle report survives the port (card 01a19f8f)"
        );
        assert!(
            CODEX_HOOK_ASSET_WINDOWS.contains("pane.report_agent")
                && CODEX_HOOK_ASSET_WINDOWS.contains("pane.release_agent"),
            "the state and release arms survive the port"
        );
        assert!(CODEX_HOOK_ASSET_WINDOWS.contains("par-mux:codex"));
        assert!(CODEX_HOOK_ASSET_WINDOWS.contains("session_resume_argv"));
        // The codex-specific guards survive the port.
        assert!(CODEX_HOOK_ASSET_WINDOWS.contains("CODEX_THREAD_ID"));
        assert!(CODEX_HOOK_ASSET_WINDOWS.contains("SessionStart"));
    }

    /// Fresh install registers all five lifecycle events codex fires
    /// (claude-wire names, matcher-less — codex ignores matchers on these),
    /// each with its own action-bearing command so the asset's arms dispatch.
    #[test]
    fn install_registers_all_five_lifecycle_events() {
        let root = temp_root();
        let codex_dir = root.path().join("codex");
        fs::create_dir_all(&codex_dir).unwrap();
        let hook = root.path().join(codex_hook_install_name());

        let result = install_codex_hook_into(&codex_dir, &hook).unwrap();

        let hooks = fs::read_to_string(&result.hooks_path).unwrap();
        for (event, action) in [
            ("SessionStart", "session"),
            ("UserPromptSubmit", "prompt"),
            ("PermissionRequest", "question"),
            ("Stop", "stop"),
            ("SessionEnd", "release"),
        ] {
            let commands: Vec<String> = {
                let value: JsonValue = parse_serde(&hooks, Path::new("<test>")).unwrap();
                value["hooks"][event]
                    .as_array()
                    .unwrap_or_else(|| panic!("{event} registered"))
                    .iter()
                    .flat_map(|group| {
                        group["hooks"].as_array().map(|entries| {
                            entries
                                .iter()
                                .filter_map(|e| e.get("command").and_then(JsonValue::as_str))
                                .map(String::from)
                                .collect::<Vec<_>>()
                        })
                    })
                    .flatten()
                    .collect()
            };
            assert_eq!(
                commands,
                vec![hook_command_with_action(&hook, action)],
                "{event} carries exactly our {action} command"
            );
        }
    }

    /// One hook run against a local listener: writes the shipped POSIX asset
    /// to a temp file, feeds it `payload` on stdin with the pane env and
    /// `CODEX_THREAD_ID` set, and returns the reported params — `None` when
    /// nothing arrived within the deadline (the guard refused).
    #[cfg(unix)]
    fn run_hook(payload: &str, thread_id: &str) -> Option<JsonValue> {
        run_hook_action("session", payload, thread_id)
    }

    /// [`run_hook`] with the asset's action argument under test — the v3
    /// arms dispatch on it (prompt/stop/question/release).
    #[cfg(unix)]
    fn run_hook_action(action: &str, payload: &str, thread_id: &str) -> Option<JsonValue> {
        run_hook_lines(action, payload, thread_id)
            .into_iter()
            .next()
            .map(|request| request["params"].clone())
    }

    /// [`run_hook`] collecting EVERY report line the hook run delivers (the
    /// v4 session action reports identity and the fresh-pane idle state in
    /// one run — card 01a19f8f), in order, until the hook closes.
    #[cfg(unix)]
    fn run_hook_lines(action: &str, payload: &str, thread_id: &str) -> Vec<JsonValue> {
        use std::io::Write as _;
        use std::net::Shutdown;
        use std::os::unix::net::UnixListener;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("hook.sock");
        let listener = UnixListener::bind(&socket).expect("binds the test listener");
        let script = dir.path().join("hook.sh");
        fs::write(&script, CODEX_HOOK_ASSET_POSIX).expect("writes the asset");
        let mut child = Command::new("sh")
            .arg(&script)
            .arg(action)
            .env("PAR_MUX_ENV", "1")
            .env("PAR_MUX_SOCKET", &socket)
            .env("PAR_MUX_PANE_ID", "pane-1")
            .env("CODEX_THREAD_ID", thread_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("runs the hook");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.as_bytes())
            .expect("feeds the payload");

        listener.set_nonblocking(true).expect("nonblocking accept");
        let started = Instant::now();
        let deadline = started + Duration::from_secs(10);
        let (stream, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    // A refusal exits the hook without connecting; once the
                    // process is gone and a short grace has passed, nothing
                    // is coming.
                    if child.try_wait().ok().flatten().is_some()
                        && started.elapsed() > Duration::from_millis(300)
                    {
                        return Vec::new();
                    }
                    assert!(
                        Instant::now() < deadline,
                        "the hook never reported against {payload}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_millis(250)))
            .expect("read timeout");
        let mut buf = Vec::new();
        let mut reader = std::io::BufReader::new(stream);
        use std::io::BufRead as _;
        // Report lines can land late under load; a single-shot read turns
        // that into a flaky panic, so poll until every line arrives (the
        // hook closes the connection when the run is done) or a deadline.
        let read_deadline = Instant::now() + Duration::from_secs(10);
        let mut reports: Vec<String> = Vec::new();
        loop {
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) if buf.ends_with(b"\n") => {
                    reports.push(String::from_utf8(buf).expect("utf-8 report"));
                    buf = Vec::new();
                }
                Ok(_) => {}
                Err(err)
                    if err.kind() == std::io::ErrorKind::WouldBlock
                        || err.kind() == std::io::ErrorKind::TimedOut =>
                {
                    assert!(
                        Instant::now() < read_deadline,
                        "the report lines never arrived within 10s"
                    );
                }
                Err(err) => panic!("read failed: {err}"),
            }
        }
        let _ = reader.get_ref().shutdown(Shutdown::Both);
        reports
            .iter()
            .map(|line| serde_json::from_str::<JsonValue>(line.trim()).expect("parses the report"))
            .collect()
    }

    /// The rollout-filename correction (card 01a14584371a721490a1859e2c3379c0):
    /// codex's hook payload names the THREAD, and `codex resume` does not
    /// resolve every thread id — measured live (codex 0.163) when a restored
    /// pane resumed into "no rollout found for thread id" while the
    /// transcript's rollout existed under a different id. The hook must
    /// report the id the rollout filename carries. Drives the shipped asset
    /// end to end, unix only.
    #[test]
    #[cfg(unix)]
    fn the_hook_reports_the_rollout_filename_id_over_the_payload_thread_id() {
        let rollout =
            "/sessions/rollout-2026-10-16T09-06-31-01a14577-0a9f-7801-a917-39c2d81b6388.jsonl";

        // Mismatched payload: the file's id wins, and the resume argv uses it.
        let params = run_hook(
            &format!(
                r#"{{"hook_event_name":"SessionStart","session_id":"0e581433-aaaa-7111-8111-111111111111","transcript_path":"{rollout}","source":"resume"}}"#
            ),
            "0e581433-aaaa-7111-8111-111111111111",
        )
        .expect("the mismatched payload reports");
        assert_eq!(
            params["agent_session_id"], "01a14577-0a9f-7801-a917-39c2d81b6388",
            "the rollout filename's id is the resumable one"
        );
        assert_eq!(
            params["session_resume_argv"],
            serde_json::json!(["codex", "resume", "01a14577-0a9f-7801-a917-39c2d81b6388"]),
            "the resume argv carries the corrected id"
        );
        assert_eq!(params["agent_session_path"], rollout);

        // Matching payload: nothing to correct, the payload id survives.
        let params = run_hook(
            r#"{"hook_event_name":"SessionStart","session_id":"01a14577-0a9f-7801-a917-39c2d81b6388","transcript_path":"/sessions/rollout-2026-10-16T09-06-31-01a14577-0a9f-7801-a917-39c2d81b6388.jsonl","source":"startup"}"#,
            "01a14577-0a9f-7801-a917-39c2d81b6388",
        )
        .expect("the matching payload reports");
        assert_eq!(
            params["agent_session_id"], "01a14577-0a9f-7801-a917-39c2d81b6388",
            "a payload id the file agrees with is kept"
        );

        // No transcript: the payload id is all there is.
        let params = run_hook(
            r#"{"hook_event_name":"SessionStart","session_id":"0e581433-bbbb-7222-8222-222222222222","source":"startup"}"#,
            "0e581433-bbbb-7222-8222-222222222222",
        )
        .expect("the transcript-less payload reports");
        assert_eq!(
            params["agent_session_id"], "0e581433-bbbb-7222-8222-222222222222",
            "without a rollout filename the payload id stands"
        );

        // The fork guard: a different CODEX_THREAD_ID refuses to report.
        let refused = run_hook(
            r#"{"hook_event_name":"SessionStart","session_id":"0e581433-cccc-7333-8333-333333333333","transcript_path":"/sessions/rollout-2026-10-16T09-06-31-01a14577-0a9f-7801-a917-39c2d81b6388.jsonl","source":"startup"}"#,
            "99999999-9999-7999-8999-999999999999",
        );
        assert!(refused.is_none(), "the thread-id guard still refuses");
    }

    /// The v3 idle-at-prompt capture (card 01a19ec3): codex 0.166's
    /// claude-wire hook events (session_start/user-prompt-submit/
    /// permission-request/stop/session-end `.command.input` in codex's
    /// hooks/src/schema.rs — session_id + turn_id + transcript_path + cwd +
    /// hook_event_name + model + permission_mode, deny_unknown_fields) must
    /// map working/idle/question/release so an idle codex pane at its
    /// prompt enrolls on the roster. Drives the shipped asset end to end,
    /// unix only.
    #[test]
    #[cfg(unix)]
    fn the_hook_reports_working_idle_question_and_release_for_the_lifecycle_events() {
        // The payload names thread …5555…; the rollout filename carries the
        // resumable id …4444…, so every report that knows the transcript
        // must correct to it (the id the daemon's release-proof compares).
        let session_id = "0e581433-eeee-7555-8555-555555555555";
        let transcript =
            "/sessions/rollout-2026-11-02T10-00-00-0e581433-dddd-7444-8444-444444444444.jsonl";
        let resumable = "0e581433-dddd-7444-8444-444444444444";

        // UserPromptSubmit → working, with identity so the daemon
        // re-establishes a lost claim.
        let params = run_hook_action(
            "prompt",
            &format!(
                r#"{{"hook_event_name":"UserPromptSubmit","session_id":"{session_id}","turn_id":"t1","transcript_path":"{transcript}","cwd":"/w","model":"gpt-5-codex","permission_mode":"default","prompt":"ship it"}}"#
            ),
            session_id,
        )
        .expect("the prompt payload reports");
        assert_eq!(params["state"], "working", "a prompt submit is working");
        assert_eq!(params["agent_session_id"], resumable);
        assert_eq!(params["agent_session_path"], transcript);

        // Stop → idle: the turn finished, codex is back at its prompt — the
        // idle-at-prompt capture this integration previously lacked. The
        // rollout filename's id wins on state reports too.
        let params = run_hook_action(
            "stop",
            &format!(
                r#"{{"hook_event_name":"Stop","session_id":"{session_id}","turn_id":"t1","transcript_path":"{transcript}","cwd":"/w","model":"gpt-5-codex","permission_mode":"default","stop_hook_active":false,"last_assistant_message":null}}"#
            ),
            session_id,
        )
        .expect("the stop payload reports");
        assert_eq!(
            params["state"], "idle",
            "a finished turn is idle-at-prompt — the roster enrollment"
        );
        assert_eq!(
            params["agent_session_id"], resumable,
            "the rollout filename's resumable id wins on state reports too"
        );

        // PermissionRequest → question: the direct analog of the claude
        // Notification arm's "permission" mapping.
        let params = run_hook_action(
            "question",
            &format!(
                r#"{{"hook_event_name":"PermissionRequest","session_id":"{session_id}","turn_id":"t1","transcript_path":null,"cwd":"/w","model":"gpt-5-codex","permission_mode":"default","tool_name":"shell","tool_input":{{"command":"rm -rf /"}}}}"#
            ),
            session_id,
        )
        .expect("the permission payload reports");
        assert_eq!(params["state"], "question");
        assert_eq!(
            params["agent_session_id"], session_id,
            "without a rollout filename the payload id stands"
        );
        assert!(
            params.get("agent_session_path").is_none(),
            "a null transcript adds no path"
        );

        // SessionEnd → release, with the session id as ownership proof.
        let params = run_hook_action(
            "release",
            &format!(
                r#"{{"hook_event_name":"SessionEnd","session_id":"{session_id}","transcript_path":null,"cwd":"/w","reason":"exit"}}"#
            ),
            session_id,
        )
        .expect("the session-end payload reports");
        assert!(
            params.get("state").is_none(),
            "a release carries no state field"
        );
        assert_eq!(params["agent_session_id"], session_id);

        // An event outside the five registered lifecycle events reports
        // nothing (the session arm's SessionStart contract).
        let refused = run_hook(
            r#"{"hook_event_name":"PostToolUse","session_id":"0e581433-eeee-7555-8555-555555555555","turn_id":"t1","transcript_path":null,"cwd":"/w","model":"gpt-5-codex","permission_mode":"default","tool_name":"shell","tool_input":{}}"#,
            "0e581433-eeee-7555-8555-555555555555",
        );
        assert!(refused.is_none(), "unregistered event names stay inert");
    }

    /// The v4 session action also enrolls idle (card 01a19f8f): the roster
    /// lists only panes WITH state and codex's Stop fires per turn, so a
    /// fresh pane idling at the Ready prompt since startup stays invisible
    /// until its first turn completes. The session run reports identity
    /// first, then the idle state on the same connection, so the state
    /// claim carries the session id the daemon just learned.
    #[test]
    #[cfg(unix)]
    fn a_session_report_rides_a_fresh_pane_idle_state_so_the_roster_never_waits_for_a_first_turn() {
        let session_id = "0e581433-ffff-7666-8666-666666666666";
        let transcript =
            "/sessions/rollout-2026-11-02T10-00-00-0e581433-eeee-7555-8555-555555555555.jsonl";
        let resumable = "0e581433-eeee-7555-8555-555555555555";

        let reports = run_hook_lines(
            "session",
            &format!(
                r#"{{"hook_event_name":"SessionStart","session_id":"{session_id}","transcript_path":"{transcript}","source":"startup"}}"#
            ),
            session_id,
        );
        assert_eq!(reports.len(), 2, "identity then idle, one run");
        assert_eq!(
            reports[0]["method"], "pane.report_agent_session",
            "the identity report comes first"
        );
        assert_eq!(
            reports[0]["params"]["session_resume_argv"],
            serde_json::json!(["codex", "resume", resumable]),
            "identity keeps its resume argv (the rollout id wins)"
        );
        assert_eq!(
            reports[1]["method"], "pane.report_agent",
            "the idle state report follows on the same run"
        );
        assert_eq!(reports[1]["params"]["state"], "idle");
        assert_eq!(
            reports[1]["params"]["agent_session_id"], resumable,
            "the state claim carries the established session id"
        );
        assert_eq!(reports[1]["params"]["agent_session_path"], transcript);

        // A transcript-less session still rides the idle report, without a
        // path, and keeps the payload's id.
        let bare = run_hook_lines(
            "session",
            &format!(
                r#"{{"hook_event_name":"SessionStart","session_id":"{session_id}","source":"startup"}}"#
            ),
            session_id,
        );
        assert_eq!(bare.len(), 2, "idle rides a transcript-less session too");
        assert_eq!(bare[1]["params"]["state"], "idle");
        assert_eq!(bare[1]["params"]["agent_session_id"], session_id);
        assert!(bare[1]["params"].get("agent_session_path").is_none());
    }
}
