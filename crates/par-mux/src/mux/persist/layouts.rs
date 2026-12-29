//! Named layouts: whole-tree captures saved under `<base>/par-mux/layouts`.

use super::format::{PersistError, PersistState, FORMAT_VERSION, RESTORABLE_FORMAT_VERSIONS};
use super::save::{write_job, SaveOrigin};
use super::state_file::platform_state_dir;
use crate::mux::tree::MuxTree;
use parking_lot::Mutex;
use std::fs;
use std::path::{Path, PathBuf};

/// One writer or reader of a layouts store at a time: a save goes through a
/// fixed temporary name and collects the sidecar files it does not name.
/// Never take the tree lock while holding this.
static STORE: Mutex<()> = Mutex::new(());

/// Where named layouts live: `<base>/par-mux/layouts`. `base` is the same
/// test seam as [`state_file_in`](super::state_file_in).
#[must_use]
pub fn layouts_dir_in(base: &Path) -> PathBuf {
    base.join("par-mux").join("layouts")
}

/// [`layouts_dir_in`] under the platform state dir.
#[must_use]
pub fn layouts_dir() -> PathBuf {
    layouts_dir_in(&platform_state_dir())
}

/// The longest layout name: the file stem plus `.json` or `.panes` must fit
/// a 255-byte file name.
const MAX_LAYOUT_NAME: usize = 200;

/// Whether `name` is a safe layout file stem: 1 to 200
/// characters of `[A-Za-z0-9._-]` that do not start with `.` (a hidden
/// file) or `-` (a flag word the verbs cannot take as a name).
#[must_use]
pub fn valid_layout_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_LAYOUT_NAME
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether layout `name` may be saved: a [`valid_layout_name`] that does not
/// end in `.state`, because `x.state` and `x` share one screen and environment
/// store. Loading, listing and killing accept such a name, so a layout already
/// saved under one stays usable.
pub fn check_layout_save_name(name: &str) -> Result<(), PersistError> {
    if valid_layout_name(name) && !name.ends_with(".state") {
        return Ok(());
    }
    Err(PersistError::InvalidLayoutName {
        name: name.to_string(),
    })
}

/// The layouts file for `name` under an explicit layouts directory — the
/// seam a persisting daemon dispatches through, so a `--state-dir` daemon
/// keeps the store beside its state file. A rejected name never reaches
/// the filesystem, exactly like the base-based [`layout_file_in`].
pub fn layout_file_in_dir(dir: &Path, name: &str) -> Result<PathBuf, PersistError> {
    if !valid_layout_name(name) {
        return Err(PersistError::InvalidLayoutName {
            name: name.to_string(),
        });
    }
    Ok(dir.join(format!("{name}.json")))
}

/// The file for layout `name` under the base whose layouts dir is
/// `<base>/par-mux/layouts`; a rejected name never reaches the filesystem.
pub fn layout_file_in(base: &Path, name: &str) -> Result<PathBuf, PersistError> {
    layout_file_in_dir(&layouts_dir_in(base), name)
}

/// Capture `tree` and write it as layout `name`, overwriting any previous
/// layout of that name. This borrows `tree` across the file write, so a
/// caller holding the tree lock should capture under it and call
/// [`save_layout_state_in`] after dropping it.
pub fn save_layout_in(base: &Path, tree: &MuxTree, name: &str) -> Result<PathBuf, PersistError> {
    save_layout_state_in(base, &tree.try_to_persist_state()?, name)
}

/// Write an already-captured `state` as layout `name` under an explicit
/// layouts directory. Touches no tree, so it is safe off-lock.
pub fn save_layout_state_in_dir(
    dir: &Path,
    state: &PersistState,
    name: &str,
) -> Result<PathBuf, PersistError> {
    check_layout_save_name(name)?;
    let target = layout_file_in_dir(dir, name)?;
    let _store = STORE.lock();
    // `Reap` skips the last-good and snapshot-history siblings, which exist
    // for the daemon's boot state and would litter the layouts dir.
    write_job(SaveOrigin::Reap, state, &target)?;
    Ok(target)
}

/// Write an already-captured `state` as layout `name`, overwriting any
/// previous layout of that name. Touches no tree, so it is safe off-lock.
pub fn save_layout_state_in(
    base: &Path,
    state: &PersistState,
    name: &str,
) -> Result<PathBuf, PersistError> {
    save_layout_state_in_dir(&layouts_dir_in(base), state, name)
}

/// Refuse a decoded layout whose tree names a pane its window does not
/// carry, or lists one pane twice. Restore trusts these references: a
/// dangling leaf panicked it mid-swap, after the live tree's panes were
/// already replaced. This runs before anything is spawned or killed, and a
/// failure reads as a corrupt layout file.
fn check_layout_references(state: &PersistState) -> Result<(), PersistError> {
    for window in state.sessions.iter().flat_map(|s| &s.windows) {
        let mut seen = std::collections::HashSet::new();
        if !window.panes.iter().all(|pane| seen.insert(pane.id)) {
            return Err(corrupt_layout(format!(
                "window {} lists a pane twice",
                window.id
            )));
        }
        for leaf in window.layout.pane_ids() {
            if !seen.contains(&leaf.0) {
                return Err(corrupt_layout(format!(
                    "window {} lays out pane {} that it does not carry",
                    window.id, leaf.0
                )));
            }
        }
        if !seen.is_empty() && !seen.contains(&window.active_pane) {
            return Err(corrupt_layout(format!(
                "window {} names an active pane it does not carry",
                window.id
            )));
        }
    }
    Ok(())
}

fn corrupt_layout(reason: String) -> PersistError {
    PersistError::Serialize(<serde_json::Error as serde::de::Error>::custom(reason))
}

/// Read layout `name` from an explicit layouts directory; unlike
/// [`load_or_quarantine`](super::load_or_quarantine), a bad file is reported and left in place: it is
/// not the daemon's boot state.
pub fn load_layout_in_dir(dir: &Path, name: &str) -> Result<PersistState, PersistError> {
    let target = layout_file_in_dir(dir, name)?;
    let _store = STORE.lock();
    let bytes = super::read::read_state_bytes(&target)?;
    let mut state: PersistState = super::read::parse_state_json(&bytes)?;
    if !RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version) {
        return Err(PersistError::UnsupportedVersion {
            found: state.format_version,
            supported: FORMAT_VERSION,
        });
    }
    check_layout_references(&state)?;
    super::restore::check_unique_ids(&state).map_err(|err| corrupt_layout(err.to_string()))?;
    for window in state.sessions.iter().flat_map(|s| s.windows.iter()) {
        if window.layout.depth() > crate::mux::layout::MAX_LAYOUT_DEPTH {
            return Err(corrupt_layout(format!(
                "window {} nests its layout {} splits deep (limit {})",
                window.id,
                window.layout.depth(),
                crate::mux::layout::MAX_LAYOUT_DEPTH
            )));
        }
    }
    // Layouts save through the same write path as the boot state, so their
    // env and grids ride the sidecar stores beside the layout file.
    super::env_store::attach_env_sidecars(&mut state, &target);
    super::grid_store::attach_grids(&mut state, &target);
    Ok(state)
}

/// Read layout `name` under the base whose layouts dir is
/// `<base>/par-mux/layouts`.
pub fn load_layout_in(base: &Path, name: &str) -> Result<PersistState, PersistError> {
    load_layout_in_dir(&layouts_dir_in(base), name)
}

/// Sorted names of the saved layouts under an explicit layouts directory;
/// a missing directory yields none.
#[must_use]
pub fn list_layouts_in_dir(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            path.file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| valid_layout_name(s))
                .map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

/// Sorted names of the saved layouts under the base whose layouts dir is
/// `<base>/par-mux/layouts`; a missing directory yields none.
#[must_use]
pub fn list_layouts_in(base: &Path) -> Vec<String> {
    list_layouts_in_dir(&layouts_dir_in(base))
}

/// Delete layout `name` from an explicit layouts directory; a missing
/// layout is the I/O not-found error. The layout's sidecar grid and env
/// directories go with it: they hold the captured screen content.
pub fn kill_layout_in_dir(dir: &Path, name: &str) -> Result<(), PersistError> {
    let target = layout_file_in_dir(dir, name)?;
    let _store = STORE.lock();
    fs::remove_file(&target)?;
    // The other of an `x` / `x.state` pair reads the same stores.
    let other_of_pair = [
        Some(format!("{name}.state.json")),
        name.strip_suffix(".state")
            .map(|stem| format!("{stem}.json")),
    ];
    let shared = other_of_pair.into_iter().flatten().any(|file| {
        let other = dir.join(file);
        other.is_file()
            && super::grid_store::grid_store_dir(&other)
                == super::grid_store::grid_store_dir(&target)
    });
    if shared {
        return Ok(());
    }
    for sidecar in [
        super::grid_store::grid_store_dir(&target),
        super::env_store::env_store_dir(&target),
    ] {
        match fs::remove_dir_all(&sidecar) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
    }
    Ok(())
}

/// Delete layout `name` under the base whose layouts dir is
/// `<base>/par-mux/layouts`; a missing layout is the I/O not-found error.
pub fn kill_layout_in(base: &Path, name: &str) -> Result<(), PersistError> {
    kill_layout_in_dir(&layouts_dir_in(base), name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::tree::MuxTree;

    /// adv4 m1-08: every client thread saves on its own, and the write goes
    /// through one fixed temporary name.
    #[test]
    fn concurrent_saves_of_one_layout_all_succeed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tree = MuxTree::new(Box::new(crate::mux::pane::ShellPaneFactory::default()));
        let state = tree.try_to_persist_state().expect("captures");
        std::thread::scope(|scope| {
            let savers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        (0..100)
                            .filter_map(|_| save_layout_state_in_dir(dir.path(), &state, "s").err())
                            .map(|err| err.to_string())
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            let errors: Vec<String> = savers
                .into_iter()
                .flat_map(|saver| saver.join().expect("saver"))
                .collect();
            assert!(
                errors.is_empty(),
                "{} failed: {:?}",
                errors.len(),
                errors.first()
            );
        });
        load_layout_in_dir(dir.path(), "s").expect("a complete layout");
    }
}
