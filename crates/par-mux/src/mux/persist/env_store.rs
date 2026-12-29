//! The env sidecar store (card 01a1fa94a26c): pane agent-env captures and
//! session env maps live OUTSIDE the state file. The agent capture sweeps
//! up every secret the pane's agent ran with (`PD_RTDB_TOKEN_*` and
//! friends), and the single JSON every downstream reader parses must not
//! carry them — the sidecars keep the same owner-only posture as the
//! state file while the state file itself stays env-free.
//!
//! Layout beside `<target>`: `<stem>.env/pane-<id>.json` and
//! `<stem>.env/session-<id>.json`, each written atomically `0600`. A pane
//! record carries the claim identity it belongs to, so a load pairs a
//! sidecar with the main file's claim only when both name the same agent
//! session — a stale sidecar from a relabeled pane never leaks in.

use super::format::{PersistError, PersistState};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// One pane's external env record. `session` is the identity key the save
/// side's cache uses (`session_id`, else `session_path`); a load merges the
/// record only when the main file's claim names the same pair.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct PaneEnvRecord {
    /// The claim's agent label.
    pub agent: String,
    /// The claim's session identity (`session_id`, else `session_path`),
    /// when either exists.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub session: Option<String>,
    /// The captured, spawn-stripped environment.
    pub env: BTreeMap<String, String>,
}

/// One session's external env record.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct SessionEnvRecord {
    /// The session environment.
    pub env: BTreeMap<String, String>,
}

/// What [`split_env_out_of`] pulled out of a state: the records the sidecar
/// writer lands, keyed by their owner ids.
#[derive(Debug, Default)]
pub(crate) struct ExtractedEnv {
    /// Pane id → the pane's agent-env record.
    pub panes: BTreeMap<u32, PaneEnvRecord>,
    /// Session id → the session's env record.
    pub sessions: BTreeMap<u32, SessionEnvRecord>,
}

/// Where `target`'s env sidecars live: the `<stem>.env` directory beside it
/// (`par-mux-default.state.json` → `par-mux-default.env`).
pub(super) fn env_store_dir(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state");
    let stem = name
        .strip_suffix(".state.json")
        .or_else(|| name.strip_suffix(".json"))
        .unwrap_or(name);
    let dir = format!("{stem}.env");
    match target.parent() {
        Some(parent) => parent.join(dir),
        None => PathBuf::from(dir),
    }
}

/// Strip every env map out of `state` (in place), returning what was
/// removed. `write_job` serializes the stripped state — the state file
/// itself never carries env — and lands the removed maps as sidecars.
pub(crate) fn split_env_out_of(state: &mut PersistState) -> ExtractedEnv {
    let mut extracted = ExtractedEnv::default();
    for session in &mut state.sessions {
        if !session.env.is_empty() {
            extracted.sessions.insert(
                session.id,
                SessionEnvRecord {
                    env: std::mem::take(&mut session.env),
                },
            );
        }
        for window in &mut session.windows {
            for pane in &mut window.panes {
                let Some(agent) = &mut pane.agent_session else {
                    continue;
                };
                if let Some(env) = agent.env.take() {
                    extracted.panes.insert(
                        pane.id,
                        PaneEnvRecord {
                            agent: agent.agent.clone(),
                            session: agent
                                .session_id
                                .clone()
                                .or_else(|| agent.session_path.clone()),
                            env,
                        },
                    );
                }
            }
        }
    }
    extracted
}

/// Land `extracted` as sidecars beside `target`, returning the file names
/// the current state owns — everything else in the store is stale by the
/// next GC pass. Panes and sessions whose env is absent get no file (an
/// unreadable capture must not resurrect stale env from an older sidecar).
pub(crate) fn write_env_records(
    target: &Path,
    extracted: &ExtractedEnv,
) -> Result<HashSet<String>, PersistError> {
    let mut keep = HashSet::new();
    if extracted.panes.is_empty() && extracted.sessions.is_empty() {
        return Ok(keep);
    }
    let dir = env_store_dir(target);
    super::state_file::create_private_dir_all(&dir)?;
    for (pane_id, record) in &extracted.panes {
        let name = format!("pane-{pane_id}.json");
        write_sidecar(&dir.join(&name), record)?;
        keep.insert(name);
    }
    for (session_id, record) in &extracted.sessions {
        let name = format!("session-{session_id}.json");
        write_sidecar(&dir.join(&name), record)?;
        keep.insert(name);
    }
    Ok(keep)
}

/// Whether `name` is `pane-<id>.json.tmp` or `session-<id>.json.tmp`, as
/// [`write_sidecar`] names its temp file.
fn is_sidecar_temp_name(name: &str) -> bool {
    name.strip_suffix(".json.tmp")
        .and_then(|rest| {
            rest.strip_prefix("pane-")
                .or_else(|| rest.strip_prefix("session-"))
        })
        .is_some_and(|id| id.parse::<u32>().is_ok())
}

/// One sidecar's atomic write: serialize to `<file>.tmp` (`0600` from
/// creation, same posture as the state file), fsync, rename.
pub(super) fn write_sidecar<T: serde::Serialize>(
    path: &Path,
    record: &T,
) -> Result<(), PersistError> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let written = write_and_rename(&tmp, path, record);
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn write_and_rename<T: serde::Serialize>(
    tmp: &Path,
    path: &Path,
    record: &T,
) -> Result<(), PersistError> {
    let file = {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        super::read::clear_non_regular(tmp);
        options.open(tmp)?
    };
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, record)?;
    let file = writer
        .into_inner()
        .map_err(|err| PersistError::Io(err.into_error()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path)?;
    Ok(())
}

/// Remove the temp files an interrupted save left in the sidecar store.
pub(crate) fn remove_env_temps(target: &Path) {
    let dir = env_store_dir(target);
    super::state_file::remove_leftover_temps(target, &dir, is_sidecar_temp_name);
}

/// Remove sidecar files the current state no longer owns. Best-effort: a
/// failure warns and leaves the stale file — the load side's identity
/// check is the real guard, this is hygiene.
pub(crate) fn gc_env_sidecars(target: &Path, keep: &HashSet<String>) {
    let dir = env_store_dir(target);
    remove_env_temps(target);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut remaining = 0usize;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if name.ends_with(".json") && !keep.contains(&name) {
            if let Err(err) = fs::remove_file(entry.path()) {
                log::warn!(
                    "par-mux: stale env sidecar {} could not be removed: {err}",
                    entry.path().display()
                );
                remaining += 1;
            }
        } else if !name.ends_with(".tmp") {
            remaining += 1;
        }
    }
    if remaining == 0 {
        let _ = fs::remove_dir(&dir);
    }
}

/// Merge `target`'s env sidecars back into `state` at load: the inverse of
/// [`split_env_out_of`]. A pane record lands only when the main file's
/// claim names the same agent session; a session record replaces the
/// session's (empty) inline map. Best-effort — a missing or unreadable
/// store leaves the inline state exactly as parsed.
pub(crate) fn attach_env_sidecars(state: &mut PersistState, target: &Path) {
    let dir = env_store_dir(target);
    for session in &mut state.sessions {
        let path = dir.join(format!("session-{}.json", session.id));
        if let Some(record) = read_sidecar::<SessionEnvRecord>(&path) {
            session.env = record.env;
        }
        for window in &mut session.windows {
            for pane in &mut window.panes {
                let Some(agent) = &mut pane.agent_session else {
                    continue;
                };
                let path = dir.join(format!("pane-{}.json", pane.id));
                let Some(record) = read_sidecar::<PaneEnvRecord>(&path) else {
                    continue;
                };
                let identity = agent
                    .session_id
                    .clone()
                    .or_else(|| agent.session_path.clone());
                if record.agent == agent.agent && record.session == identity {
                    agent.env = Some(record.env);
                }
            }
        }
    }
}

/// Read and parse one sidecar; `None` on any read or parse failure. A
/// sidecar that EXISTS but cannot be read or parsed is evidence (PM-010):
/// it is warned about by name and renamed aside `.quarantine-<ts>` — a
/// name the gc's `*.json` filter never deletes — instead of being
/// silently ignored and then destroyed by the next save.
fn read_sidecar<T: for<'de> serde::Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = match super::read::read_state_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            log::warn!(
                "par-mux: env sidecar {} could not be read ({err}); quarantined, the \
                 session's environment is lost",
                path.display()
            );
            quarantine_sidecar(path);
            return None;
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(parsed) => Some(parsed),
        Err(err) => {
            log::warn!(
                "par-mux: env sidecar {} is not valid JSON ({err}); quarantined, the \
                 session's environment is lost",
                path.display()
            );
            quarantine_sidecar(path);
            None
        }
    }
}

/// Rename a corrupt sidecar aside so the gc cannot destroy the evidence.
fn quarantine_sidecar(path: &Path) {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(
        ".quarantine-{}",
        crate::mux::persist::format::unix_ms()
    ));
    if let Err(err) = fs::rename(path, Path::new(&name)) {
        log::warn!(
            "par-mux: env sidecar {} could not be quarantined: {err}",
            path.display()
        );
    }
}

#[cfg(test)]
mod sidecar_quarantine_tests {
    use super::*;

    /// PM-010: a sidecar that exists but is not valid JSON is warned
    /// about by name and quarantined (renamed aside where the gc's
    /// `*.json` filter cannot reach it) instead of being silently
    /// ignored and then destroyed by the next save.
    #[test]
    fn a_corrupt_sidecar_is_quarantined_not_destroyed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session-0.json");
        std::fs::write(&path, b"{not json").unwrap();
        let parsed: Option<serde_json::Value> = read_sidecar(&path);
        assert!(parsed.is_none(), "a corrupt sidecar yields nothing");
        assert!(!path.exists(), "the corrupt file moved aside");
        let quarantined: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        assert!(
            quarantined
                .iter()
                .any(|name| name.starts_with("session-0.json.quarantine-")),
            "the evidence survives under a quarantine name: {quarantined:?}"
        );
        // A missing sidecar stays a quiet None (no quarantine).
        let absent: Option<serde_json::Value> = read_sidecar(&dir.path().join("session-9.json"));
        assert!(absent.is_none());
        assert_eq!(quarantined.len(), 1, "an absent file is not quarantined");
    }
}
