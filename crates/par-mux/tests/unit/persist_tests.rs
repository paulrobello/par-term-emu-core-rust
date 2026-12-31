use super::format::{
    clamp_restored_grid_dims, MAX_RESTORED_COLS, MAX_RESTORED_ROWS, MIN_RESTORED_COLS,
    MIN_RESTORED_ROWS,
};
use super::restore::{agent_of_invocation, move_screen_to_history};
use super::save::{
    kept_snapshots, lastgood_path, maintain_snapshot_history_in, state_has_panes, SNAPSHOT_LIMIT,
};
use super::*;
use crate::mux::agent_resume::SURVIVING_TAIL;
use crate::mux::ids::{PaneId, SessionId, WindowId};
use crate::mux::layout::SplitDirection;
use crate::mux::pane::{MuxError, SpawnContext};
use crate::mux::pane::{MuxPane, PaneFactory, ShellPaneFactory};
use crate::mux::tree::MuxTree;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

/// A per-test target path inside a fresh `TempDir`. The directory name
/// carries OS-provided randomness, so neither parallel tests nor a later
/// run can share it (a `process::id()`-derived name repeats once the OS
/// recycles the pid, and a stale state file would then be loaded). The
/// returned guard removes the directory — target, `.tmp` sibling, and any
/// quarantined copy — on drop, even when the test panics; bind it to a
/// name, since `let _` would drop it at once.
fn temp_target(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix(&format!("par-mux-persist-{name}-"))
        .tempdir()
        .expect("create persist temp dir");
    let target = dir.path().join("state.json");
    (dir, target)
}

/// The tmp sibling `save_to` must never leave behind.
fn tmp_sibling(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

/// Criterion 2 (card 01a17f4438): a kill -9 mid-save leaves a partial
/// `<target>.tmp` beside a complete target. The loader reads only the
/// target, and the next save replaces the tmp wholesale — the state
/// file is never the torn half.
#[test]
fn leftover_tmp_never_defeats_the_state() {
    let (_dir, target) = temp_target("tmp-orphan");
    save_to(&tree(), &target).expect("the first save");
    let tmp = tmp_sibling(&target);
    fs::write(&tmp, b"{\"format_version\":").expect("plant a partial tmp");

    assert!(
        matches!(load_or_quarantine(&target), Loaded::State(_)),
        "the loader reads the complete target, not the tmp"
    );

    save_to(&tree(), &target).expect("the next save succeeds");
    assert!(
        !tmp.exists(),
        "the rename consumed the leftover tmp; the state file was never torn"
    );
}

/// Criterion 1 (card 01a17f4438): a second daemon's claim on an
/// occupied state file refuses, naming the holder's pid from the lock
/// file; dropping the holder releases the claim.
#[test]
fn state_lock_refuses_a_second_holder_until_released() {
    let (_dir, target) = temp_target("state-lock");
    let first = acquire_state_lock(&target).expect("the first claim");
    let second = acquire_state_lock(&target);
    let err = second.expect_err("a second claim refuses");
    assert!(
        err.to_string().contains("already served by another daemon"),
        "the refusal names the situation: {err}"
    );
    assert!(
        err.to_string().contains(&std::process::id().to_string()),
        "the refusal names the holder's pid: {err}"
    );
    drop(first);
    acquire_state_lock(&target).expect("the claim releases on drop");
}

pub(super) fn tree() -> MuxTree {
    MuxTree::new(Box::new(ShellPaneFactory::default()))
}

#[test]
fn layout_name_validation() {
    for ok in ["dev", "work-1", "a.b_c"] {
        assert!(valid_layout_name(ok), "{ok}");
    }
    for bad in ["", ".", "..", "a/b", "../x", "a b", "üñî"] {
        assert!(!valid_layout_name(bad), "{bad:?}");
    }
    // PM-065: no hidden files, no names a flag scan reads as an option, and
    // a length the filesystem accepts with the `.json` and `.panes` suffixes.
    for bad in ["...", ".hidden", "-x", "--", &"a".repeat(201)] {
        assert!(!valid_layout_name(bad), "{bad:?}");
    }
    assert!(valid_layout_name(&"a".repeat(200)));
    assert!(valid_layout_name("a.hidden"));
}

/// PM-038: a layout whose tree names a pane its window does not carry is a
/// corrupt layout, refused at load before restore spawns or replaces
/// anything (it once panicked mid-swap and left a phantom pane).
#[test]
fn layout_load_refuses_a_tree_that_names_a_missing_pane() {
    let dir = tempfile::tempdir().unwrap();
    let tree = populated_tree();
    save_layout_in(dir.path(), &tree, "base").unwrap();
    let file = layout_file_in(dir.path(), "base").unwrap();
    let mut state = load_layout_in(dir.path(), "base").unwrap();
    state.sessions[0].windows[0].layout = crate::mux::layout::LayoutTree::Pane(PaneId(99));
    fs::write(&file, serde_json::to_string(&state).unwrap()).unwrap();

    let err = load_layout_in(dir.path(), "base").unwrap_err();
    assert!(
        matches!(err, PersistError::Serialize(_)),
        "a dangling leaf reads as a corrupt layout: {err}"
    );
    assert!(
        err.to_string().contains("pane 99"),
        "the reason names the pane: {err}"
    );
}

/// PM-018 (security-flagged): the daemon owns its state tree, so every
/// directory it creates is 0700 and every file 0600 under the default umask
/// (a 0755 directory here is the unfixed behavior; under `umask 000` it was
/// 0777). The saved state, the lock, the grid and env sidecars, and the
/// snapshot history all live under the tree.
#[cfg(unix)]
#[test]
fn the_state_tree_is_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let base = tempfile::tempdir().unwrap();
    let state_dir = base.path().join("fresh").join("state");
    let target = state_dir.join("par-mux").join("daemon.state.json");
    let _lock = acquire_state_lock(&target).unwrap();
    let mut tree = populated_tree();
    let pane = tree.pane_mut(PaneId(0)).expect("pane %0");
    pane.set_metadata("agent", "claude");
    save_to(&tree, &target).unwrap();

    let mut insecure = Vec::new();
    let mut stack = vec![state_dir.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let mode = meta.permissions().mode() & 0o777;
            let want = if meta.is_dir() { 0o700 } else { 0o600 };
            if mode != want {
                insecure.push(format!("{} {mode:o}", path.display()));
            }
            if meta.is_dir() {
                stack.push(path);
            }
        }
    }
    assert!(insecure.is_empty(), "not owner-only: {insecure:#?}");
    assert_eq!(
        fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
}

#[cfg(unix)]
#[test]
fn startup_tightens_existing_managed_state_directory_only() {
    use std::os::unix::fs::PermissionsExt;

    let base = tempfile::tempdir().unwrap();
    fs::set_permissions(base.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let state = base.path().join("par-mux");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o775)).unwrap();

    let _lock = acquire_state_lock(&state.join("daemon.state.json")).unwrap();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&state), 0o700);
    assert_eq!(mode(base.path()), 0o755);
}

/// PM-040: deleting a layout deletes the screen grids and environment
/// sidecars saved beside it, not just the `.json`.
#[test]
fn layout_kill_removes_its_sidecar_directories() {
    let dir = tempfile::tempdir().unwrap();
    let tree = populated_tree();
    save_layout_in(dir.path(), &tree, "good").unwrap();
    let layouts = layouts_dir_in(dir.path());
    for sidecar in ["good.panes", "good.env"] {
        fs::create_dir_all(layouts.join(sidecar)).unwrap();
        fs::write(layouts.join(sidecar).join("pane-0.json"), "{}").unwrap();
    }
    fs::create_dir_all(layouts.join("other.panes")).unwrap();
    kill_layout_in(dir.path(), "good").unwrap();
    let left: Vec<_> = fs::read_dir(&layouts)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["other.panes"], "only the other layout's data stays");
}

/// r1-restart-09: `x` and `x.state` share one screen store, so the second
/// name is not saved. A pair already on disk stays listed and loadable.
#[test]
fn a_layout_name_ending_in_state_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let tree = populated_tree();
    let err = save_layout_in(dir.path(), &tree, "work.state").unwrap_err();
    assert!(err.to_string().contains(".state"), "{err}");
    assert!(list_layouts_in(dir.path()).is_empty());
    assert!(valid_layout_name("work.state"), "it still loads and kills");
}

/// r1-restart-09: killing one of an existing `x` / `x.state` pair leaves the
/// other its saved screens and environment; killing the second removes them.
#[test]
fn killing_one_of_a_shared_store_pair_keeps_the_stores() {
    for (killed, kept) in [("work", "work.state"), ("work.state", "work")] {
        let dir = tempfile::tempdir().unwrap();
        let layouts = layouts_dir_in(dir.path());
        for sidecar in ["work.panes", "work.env"] {
            fs::create_dir_all(layouts.join(sidecar)).unwrap();
        }
        for name in [killed, kept] {
            fs::write(layouts.join(format!("{name}.json")), "{}").unwrap();
        }
        kill_layout_in(dir.path(), killed).unwrap();
        assert_eq!(list_layouts_in(dir.path()), [kept]);
        assert!(layouts.join("work.panes").is_dir(), "kill {killed}");
        assert!(layouts.join("work.env").is_dir(), "kill {killed}");
        kill_layout_in(dir.path(), kept).unwrap();
        assert!(!layouts.join("work.panes").exists());
        assert!(!layouts.join("work.env").exists());
    }
}

#[test]
fn layout_save_load_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let tree = populated_tree();
    let path = save_layout_in(dir.path(), &tree, "dev").unwrap();
    assert_eq!(path, layouts_dir_in(dir.path()).join("dev.json"));
    let loaded = load_layout_in(dir.path(), "dev").unwrap();
    // Live panes keep producing output, so a second capture of `tree`
    // is not comparable; the file's own JSON is the captured state. v4:
    // the file is metadata only (panes carry `grid_rev`, no `terminal`),
    // so the comparison strips the load-side re-attached grids back off.
    let on_disk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(
        on_disk["sessions"][0]["windows"][0]["panes"][0]
            .as_object()
            .unwrap()
            .get("terminal")
            .is_none(),
        "the layout file carries no grid bytes"
    );
    let mut stripped = loaded.clone();
    for pane in stripped
        .sessions
        .iter_mut()
        .flat_map(|s| &mut s.windows)
        .flat_map(|w| &mut w.panes)
    {
        pane.terminal = None;
    }
    assert_eq!(serde_json::to_value(&stripped).unwrap(), on_disk);
    assert_eq!(loaded.format_version, FORMAT_VERSION);
    let names: Vec<&str> = loaded.sessions.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"main") && names.contains(&"other"));
    assert!(matches!(
        load_layout_in(dir.path(), "nope"),
        Err(PersistError::Io(_))
    ));
}

#[test]
fn layout_save_overwrites() {
    let dir = tempfile::tempdir().unwrap();
    let tree = populated_tree();
    save_layout_in(dir.path(), &tree, "dev").unwrap();
    save_layout_in(dir.path(), &tree, "dev").unwrap();
    assert_eq!(list_layouts_in(dir.path()), vec!["dev".to_string()]);
}

#[test]
fn layout_list_and_kill() {
    let dir = tempfile::tempdir().unwrap();
    assert!(list_layouts_in(dir.path()).is_empty());
    let tree = populated_tree();
    save_layout_in(dir.path(), &tree, "zed").unwrap();
    save_layout_in(dir.path(), &tree, "alpha").unwrap();
    assert_eq!(list_layouts_in(dir.path()), ["alpha", "zed"]);
    kill_layout_in(dir.path(), "alpha").unwrap();
    assert_eq!(list_layouts_in(dir.path()), ["zed"]);
    assert!(kill_layout_in(dir.path(), "alpha").is_err());
}

#[test]
fn layout_load_rejects_corrupt_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = layout_file_in(dir.path(), "bad").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "{ not json").unwrap();
    assert!(matches!(
        load_layout_in(dir.path(), "bad"),
        Err(PersistError::Serialize(_))
    ));
    assert!(path.exists(), "a bad layout file is left in place");
}

#[test]
fn layout_save_state_writes_captured_state() {
    let dir = tempfile::tempdir().unwrap();
    let state = populated_tree().to_persist_state();
    save_layout_state_in(dir.path(), &state, "dev").unwrap();
    let loaded = load_layout_in(dir.path(), "dev").unwrap();
    assert_eq!(loaded.saved_at_unix_ms, state.saved_at_unix_ms);
    assert!(save_layout_state_in(dir.path(), &state, "../x").is_err());
}

#[test]
fn layout_rejects_bad_name_without_io() {
    let dir = tempfile::tempdir().unwrap();
    let err = save_layout_in(dir.path(), &populated_tree(), "../x").unwrap_err();
    assert!(matches!(err, PersistError::InvalidLayoutName { .. }));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// Commands restores handed the factory, in spawn order.
type RecordedCommands = Vec<(PaneId, Option<String>)>;

/// The `PAR_MUX_RESUME_SESSION_ID` values restores handed the factory,
/// in spawn order.
type RecordedResumeIds = Vec<(PaneId, Option<String>)>;

/// Records the command each restore computed, delegating the actual
/// spawn to a bounded sleeper: restoring an agent pane must not launch a
/// real agent CLI from a unit test, and the recorded value is the
/// assertion target — exactly what `from_persist_state` handed the
/// factory.
type RecordedEnvs = Vec<(PaneId, Option<std::collections::BTreeMap<String, String>>)>;

#[derive(Clone, Default)]
struct RecordingFactory {
    received: std::sync::Arc<std::sync::Mutex<RecordedCommands>>,
    /// The size each pane was created at, in spawn order — the grid
    /// allocation input (ARC-113b).
    sizes: std::sync::Arc<std::sync::Mutex<Vec<(PaneId, u16, u16)>>>,
    /// The `PAR_MUX_RESUME_SESSION_ID` each restore handed the factory,
    /// in spawn order — the start-command wrapper's resume hook.
    resume_ids: std::sync::Arc<std::sync::Mutex<RecordedResumeIds>>,
    /// The session-level env each restore handed the factory, in spawn
    /// order — the captured agent-env + session-env merge.
    envs: std::sync::Arc<std::sync::Mutex<RecordedEnvs>>,
}

impl RecordingFactory {
    fn command_for(&self, id: PaneId) -> Option<String> {
        self.received
            .lock()
            .unwrap()
            .iter()
            .find(|(pane, _)| *pane == id)
            .and_then(|(_, command)| command.clone())
    }

    /// The `PAR_MUX_RESUME_SESSION_ID` pane `id` was spawned with.
    fn resume_session_id_for(&self, id: PaneId) -> Option<String> {
        self.resume_ids
            .lock()
            .unwrap()
            .iter()
            .find(|(pane, _)| *pane == id)
            .and_then(|(_, value)| value.clone())
    }

    /// The size pane `id` was created at — what its grid was allocated
    /// with.
    fn size_for(&self, id: PaneId) -> (u16, u16) {
        self.sizes
            .lock()
            .unwrap()
            .iter()
            .find(|(pane, _, _)| *pane == id)
            .map(|(_, cols, rows)| (*cols, *rows))
            .expect("recorded pane")
    }

    /// The session-level env pane `id` was spawned with.
    fn env_for(&self, id: PaneId) -> Option<std::collections::BTreeMap<String, String>> {
        self.envs
            .lock()
            .unwrap()
            .iter()
            .find(|(pane, _)| *pane == id)
            .and_then(|(_, env)| env.clone())
    }
}

impl PaneFactory for RecordingFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.received
            .lock()
            .unwrap()
            .push((id, command.map(str::to_string)));
        self.sizes.lock().unwrap().push((id, cols, rows));
        self.resume_ids.lock().unwrap().push((
            id,
            context
                .env
                .and_then(|env| env.get("PAR_MUX_RESUME_SESSION_ID").cloned()),
        ));
        self.envs.lock().unwrap().push((id, context.env.cloned()));
        let mut pane =
            ShellPaneFactory::default().create_pane(id, cols, rows, Some("sleep 60"), context)?;
        // The real factory records the REQUESTED command (its default is
        // empty); the sleeper above only keeps the pane alive in unit
        // tests, so the recorded field must be put back by hand.
        pane.set_spawn_command(command.map(str::to_string));
        Ok(pane)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
    }
}

/// Two sessions: the first with a split window plus a second window, the
/// second plain — enough shape that a round trip has something to lose.
pub(super) fn populated_tree() -> MuxTree {
    populated_tree_on(tree())
}

/// [`populated_tree`] over a caller-supplied factory: the quiet variant
/// pins `sleep` panes so their generation advances only when a test
/// writes into the terminal (the factory's documented test-quiet child).
fn quiet_tree() -> MuxTree {
    MuxTree::new(Box::new(ShellPaneFactory {
        default_command: Some("sleep 300".to_string()),
        ..Default::default()
    }))
}

/// The multi-pane, multi-window shape the persist assertions build on,
/// over any factory.
pub(super) fn populated_tree_on(mut tree: MuxTree) -> MuxTree {
    let main = tree.new_session("main", 80, 24).unwrap();
    let main_window = tree.session(main).unwrap().windows[0];
    let first = tree.window(main_window).unwrap().panes()[0];
    let second = tree
        .split_pane(first, SplitDirection::Vertical, 0.25, None)
        .unwrap();
    tree.select_pane(second).unwrap();
    let logs = tree.new_window(main, "logs", 100, 30).unwrap();
    tree.select_window(logs).unwrap();
    tree.set_buffer("default", "hello".to_string());
    tree.new_session("other", 120, 40).unwrap();
    tree
}

/// ARC-032: the two-phase capture (collect under the lock, capture
/// after) produces the same save as the one-shot form, modulo the
/// timestamp.
///
/// Parity is a claim about a QUIESCENT tree: a pane whose PTY produced
/// output between the two captures legitimately differs, so each attempt
/// requires every pane's generation to hold still across both captures
/// and retries while startup output is still landing.
#[test]
fn two_phase_capture_matches_one_shot() {
    let tree = populated_tree();
    let generations = |tree: &MuxTree| {
        tree.sessions()
            .iter()
            .flat_map(|s| tree.session(*s).unwrap().windows.clone())
            .flat_map(|w| tree.window(w).unwrap().panes())
            .map(|p| tree.pane(p).unwrap().update_generation())
            .collect::<Vec<_>>()
    };
    for _ in 0..50 {
        let before = generations(&tree);
        let one_shot = serde_json::to_value(tree.to_persist_state()).unwrap();
        let two_phase = serde_json::to_value(tree.collect_persist_capture().capture()).unwrap();
        if generations(&tree) == before {
            // Each capture stamps its own wall clock: the save's, and every
            // pane's terminal snapshot (the bounded capture does not share
            // a cached snapshot between the two captures).
            let strip = |mut value: serde_json::Value| {
                value.as_object_mut().unwrap().remove("saved_at_unix_ms");
                for session in value["sessions"].as_array_mut().unwrap() {
                    for window in session["windows"].as_array_mut().unwrap() {
                        for pane in window["panes"].as_array_mut().unwrap() {
                            if let Some(terminal) = pane["terminal"].as_object_mut() {
                                terminal.remove("timestamp");
                            }
                        }
                    }
                }
                value
            };
            assert_eq!(strip(one_shot), strip(two_phase));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("panes never quiesced within 5 s; parity not testable this run");
}

/// ARC-032: the capture owns no tree borrow — it completes after the
/// tree is gone, the lifetime-level guarantee that the expensive half
/// (grid walks, cwd syscalls) cannot be running under the tree lock.
#[test]
fn capture_outlives_the_tree() {
    let capture = {
        let tree = populated_tree();
        tree.collect_persist_capture()
    };
    let state = capture.capture();
    assert!(!state.sessions.is_empty(), "the captured tree had sessions");
}

/// Assert every structural fact a round trip must preserve.
pub(super) fn assert_same_shape(restored: &MuxTree, original: &MuxTree) {
    let mut original_sessions = original.sessions();
    original_sessions.sort();
    let mut restored_sessions = restored.sessions();
    restored_sessions.sort();
    assert_eq!(restored_sessions, original_sessions, "same session ids");

    for id in &original_sessions {
        let a = original.session(*id).unwrap();
        let b = restored.session(*id).unwrap();
        assert_eq!(b.name, a.name, "session {id} name");
        assert_eq!(b.windows, a.windows, "session {id} window ids, in order");
        assert_eq!(b.active, a.active, "session {id} active window index");

        for window_id in &a.windows {
            let wa = original.window(*window_id).unwrap();
            let wb = restored.window(*window_id).unwrap();
            assert_eq!(wb.name, wa.name, "window {window_id} name");
            assert_eq!((wb.cols, wb.rows), (wa.cols, wa.rows));
            assert_eq!(wb.active, wa.active, "window {window_id} active pane");
            assert_eq!(
                wb.layout, wa.layout,
                "window {window_id} layout shape (splits, ratios, leaf order)"
            );
            for pane_id in wa.panes() {
                assert!(restored.pane(pane_id).is_some(), "pane {pane_id} restored");
                assert_eq!(
                    restored.pane(pane_id).unwrap().spawn_command(),
                    original.pane(pane_id).unwrap().spawn_command(),
                    "pane {pane_id} spawn command"
                );
            }
        }
    }
}

#[test]
fn round_trip_preserves_sessions_windows_layout_and_active_panes() {
    let original = populated_tree();
    let state = original.to_persist_state();

    assert_eq!(state.format_version, FORMAT_VERSION);
    assert_eq!(state.sessions.len(), 2);
    assert_eq!(
        state.sessions.iter().map(|s| s.id).collect::<Vec<_>>(),
        vec![0, 1],
        "sessions serialize in id order"
    );

    let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("state this build wrote must restore");
    assert_same_shape(&restored, &original);
    assert_eq!(
        restored.get_buffer("default").map(str::to_string),
        Some("hello".to_string()),
        "named buffers survive the round trip"
    );
}

#[test]
fn session_env_round_trips_and_restored_panes_spawn_with_it() {
    let mut original = populated_tree();
    let main = original
        .sessions()
        .into_iter()
        .find(|id| original.session(*id).unwrap().name == "main")
        .unwrap();
    original
        .set_session_env(main, "TOKEN", Some("s3cret value"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("env.state.json");
    save_to(&original, &target).unwrap();
    let Loaded::State(state) = load_or_quarantine(&target) else {
        panic!("the saved file must load back");
    };
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let env = &restored.session(main).unwrap().env;
    assert_eq!(env.get("TOKEN").map(String::as_str), Some("s3cret value"));
    for window in &restored.session(main).unwrap().windows {
        for pane in restored.window(*window).unwrap().panes() {
            assert_eq!(&factory.spawn_of(pane).env, env);
        }
    }
}

#[test]
fn a_state_file_without_session_env_loads_with_an_empty_one() {
    let mut json = serde_json::to_value(populated_tree().to_persist_state()).unwrap();
    for session in json["sessions"].as_array_mut().unwrap() {
        session.as_object_mut().unwrap().remove("env");
    }
    let state: PersistState = serde_json::from_value(json).unwrap();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    for id in restored.sessions() {
        assert!(restored.session(id).unwrap().env.is_empty());
    }
}

#[cfg(unix)]
#[test]
fn a_state_file_is_owner_only_even_over_a_stale_world_readable_tmp() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("s.state.json");
    let tmp = dir.path().join("s.state.json.tmp");
    fs::write(&tmp, b"stale").unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644)).unwrap();
    save_to(&populated_tree(), &target).unwrap();
    let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn restore_spawns_each_pane_with_its_session_and_window_identity() {
    let original = populated_tree();
    let state = original.to_persist_state();
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone()))
        .expect("state this build wrote must restore");
    for session_id in restored.sessions() {
        let session = restored.session(session_id).unwrap();
        for window_id in &session.windows {
            for pane_id in restored.window(*window_id).unwrap().panes() {
                let spawn = factory.spawn_of(pane_id);
                assert_eq!(spawn.session, Some((session_id, session.name.clone())));
                assert_eq!(spawn.window, Some(*window_id));
            }
        }
    }
}

/// Criterion 2 (card 01a17f7511): a restore re-lands each pane in its
/// persisted cwd — the directory Paul's agents lost to $HOME after
/// the 2026-10-27 crash-loop restores. The pane's child lives in the
/// workdir and no OSC 7 exists (the agent-pane shape), so the capture
/// reads the cwd off the child.
/// Unix only: same platform gap as a_pane_without_osc7 below — the
/// capture reads the child's kernel cwd and `process_cwd` has no
/// Windows implementation.
#[test]
#[cfg(unix)]
fn restore_spawns_each_pane_in_its_persisted_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let workdir = dir.path().join("workdir");
    fs::create_dir_all(&workdir).unwrap();
    let mut original = populated_tree();
    let main = original
        .sessions()
        .into_iter()
        .find(|id| original.session(*id).unwrap().name == "main")
        .unwrap();
    let window = original
        .new_window_with_cwd(main, "cwdtest", 80, 24, Some(&workdir))
        .unwrap();
    let pane = original.window(window).unwrap().panes()[0];
    let persisted = original
        .pane(pane)
        .unwrap()
        .persistence_cwd()
        .expect("the capture reads the cwd off the child");
    // The kernel reports macOS's /private prefix; compare canonically.
    assert_eq!(
        persisted.canonicalize().unwrap(),
        workdir.canonicalize().unwrap(),
        "the save holds the spawn cwd"
    );

    let state = original.to_persist_state();
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let _restored = MuxTree::from_persist_state(&state, Box::new(factory.clone()))
        .expect("state this build wrote must restore");
    let spawn = factory.spawn_of(pane);
    assert_eq!(
        spawn.cwd.map(|cwd| cwd.canonicalize().unwrap()),
        Some(workdir.canonicalize().unwrap()),
        "the restore hands the factory the persisted cwd"
    );
}

/// The 2026-11-20 oauth42 incident (card 01a1fb05c3): a claude session
/// that moved itself into a worktree left the pane's SHELL in the main
/// checkout, so the save captured the shell's cwd and the restart resume
/// spawned fenced out of the worktree. The save must capture the AGENT
/// process's own directory for the resume. Unix only: the capture reads
/// the agent's kernel cwd (`process_cwd` has no Windows implementation).
#[test]
#[cfg(unix)]
fn a_save_captures_the_agent_process_cwd_for_resume() {
    let _checkout = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let (tree, pane_id) = tree_with_metadata(&[("agent", "sleep"), ("agent_session_id", "s-1")]);
    let child = tree
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child") as i32;
    // A real process in the worktree the synthetic table presents as the
    // claimed agent: the cwd capture must read THIS process, not the
    // pane's shell child (which lives elsewhere).
    let mut agent_proc = std::process::Command::new("sleep")
        .arg("30")
        .current_dir(worktree.path())
        .spawn()
        .unwrap();
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[
        (child, 1, Some(vec!["bash".to_string()])),
        (
            agent_proc.id() as i32,
            child,
            Some(vec!["sleep".to_string()]),
        ),
    ]);
    let state = tree
        .collect_persist_capture()
        .capture_with_table(Some(table));
    let agent_cwd = state.sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("claimed")
        .agent_cwd
        .as_deref()
        .expect("the agent process's own cwd was captured for the resume");
    assert_eq!(
        std::path::PathBuf::from(agent_cwd).canonicalize().unwrap(),
        worktree.path().canonicalize().unwrap(),
        "the resume cwd is the agent's directory, not the shell's"
    );
    let _ = agent_proc.kill();
    let _ = agent_proc.wait();
}

/// The resume spawn re-enters the agent's own directory when the save
/// captured one — the pane's shell cwd is only the fallback (card
/// 01a1fb05c3).
#[test]
fn an_agent_cwd_directs_the_resume_spawn_into_it() {
    let checkout = tempfile::tempdir().unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let (tree, pane_id) = tree_with_agent_pane();
    let mut state = tree.to_persist_state();
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.cwd = Some(checkout.path().to_string_lossy().into_owned());
    pane.agent_session = Some(super::format::PersistAgentSession {
        agent: "claude".to_string(),
        session_id: Some("s-1".to_string()),
        session_path: None,
        source: None,
        resume_argv: None,
        agent_pid: None,
        superseded: false,
        agent_cwd: Some(worktree.path().to_string_lossy().into_owned()),
        state: None,
        state_source: None,
        message: None,
        env: None,
    });
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("the state restores");
    let spawn = factory.spawn_of(pane_id);
    assert_eq!(
        spawn.cwd.map(|cwd| cwd.canonicalize().unwrap()),
        Some(worktree.path().canonicalize().unwrap()),
        "the resume lands where the agent ran, not where the shell sat"
    );
}

/// Paul, 2026-11-23: restore passes an agent ALL the arguments it was
/// launched with, except the resume — that is rebuilt from the persisted
/// session. The typed words (agent-start) compose with the session-built
/// shape.
#[test]
fn restore_composes_the_typed_launch_argv_with_the_session_resume() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_session_id", "s-1"),
        (
            "agent_launch_argv",
            r#"["claude","--dangerously-skip-permissions"]"#,
        ),
    ]);
    // capture_with_table(None): the fixed-table seam keeps every claim
    // (the real table would prove the `sleep` child not-claude and drop it).
    let state = tree.collect_persist_capture().capture_with_table(None);
    let pane = &state.sessions[0].windows[0].panes[0];
    assert_eq!(
        pane.agent_launch_argv.as_deref(),
        Some(r#"["claude","--dangerously-skip-permissions"]"#),
        "the typed words ride the save"
    );
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let cmd = factory.command_for(pane_id).expect("spawn recorded");
    assert!(
        cmd.contains("'--dangerously-skip-permissions'") && cmd.contains("'--resume' 's-1'"),
        "composed argv carries the launch flag and the session-built resume: {cmd}"
    );
}

/// Everything `pane` still holds, oldest line first: a restored live pane's
/// saved screen is in its scrollback on Windows and on its screen elsewhere.
fn history_and_screen(tree: &MuxTree, pane: PaneId) -> String {
    let terminal = tree.pane(pane).unwrap().terminal();
    let terminal = terminal.read();
    let grid = terminal.grid();
    let mut text = String::new();
    for index in 0..grid.scrollback_len() {
        let line = grid.scrollback_line(index).expect("line in range");
        text.extend(line.iter().map(|cell| cell.c()));
        text.push('\n');
    }
    text + &terminal.content()
}

/// The Windows restore step: the text goes to the scrollback in order, once,
/// and the screen is blank with the cursor home, as ConPTY's copy is.
#[test]
fn moving_the_screen_to_history_keeps_every_line_and_blanks_the_screen() {
    let mut term = par_term_emu_core::terminal::Terminal::with_scrollback(20, 4, 100);
    term.process(b"one\r\ntwo\r\n\r\nfour\r\nfive");
    move_screen_to_history(&mut term).deliver();
    assert_eq!(term.content().trim(), "");
    assert_eq!((term.cursor().col, term.cursor().row), (0, 0));
    let history: Vec<String> = (0..term.grid().scrollback_len())
        .map(|i| term.grid().scrollback_line(i).unwrap())
        .map(|line| line.iter().map(|cell| cell.c()).collect::<String>())
        .map(|line| line.trim_end().to_string())
        .collect();
    assert_eq!(history, ["one", "two", "", "four", "five"]);
    move_screen_to_history(&mut term).deliver();
    assert_eq!(
        term.grid().scrollback_len(),
        5,
        "a blank screen adds nothing"
    );
}

/// ConPTY repaints the whole screen as a restored pane's shell starts. The
/// saved text must still be there afterwards, and the new prompt on screen.
#[cfg(windows)]
#[test]
fn a_restored_screen_survives_the_new_shells_first_paint() {
    let settle = |tree: &MuxTree, pane: PaneId| {
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        while !tree
            .pane(pane)
            .unwrap()
            .terminal()
            .read()
            .content()
            .contains('>')
        {
            assert!(std::time::Instant::now() < deadline, "no prompt appeared");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // The repaint can follow the first prompt.
        std::thread::sleep(std::time::Duration::from_millis(1500));
    };
    let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    let session = tree.new_session("kept", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane = tree.window(window).unwrap().panes()[0];
    settle(&tree, pane);
    tree.pane(pane)
        .unwrap()
        .with_terminal_mut(|term| term.process(b"\r\nSAVED-LINE\r\n"));
    let state = tree.collect_persist_capture().capture_with_table(None);
    drop(tree);
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    settle(&restored, pane);
    let text = history_and_screen(&restored, pane);
    assert_eq!(text.matches("SAVED-LINE").count(), 1, "{text}");
}

/// Two panes of one state file claim the same live conversation (card
/// 01a256cf: a resumed session in a worktree pane while the original pane
/// kept its older claim). Restoring both would run two agents against one
/// transcript for as long as both lived, so the conversation resumes in the
/// first pane only. The other comes back as a plain live shell in its own
/// cwd, with no resume wrapper, no resume variable and no agent claim, and
/// keeps its saved screen.
#[test]
fn two_panes_claiming_one_conversation_resume_it_only_once() {
    let mut tree = tree();
    let mut ids = Vec::new();
    for name in ["first", "second"] {
        let session = tree.new_session(name, 80, 24).unwrap();
        let window = tree.session(session).unwrap().windows[0];
        let pane = tree.window(window).unwrap().panes()[0];
        let pane_mut = tree.pane_mut(pane).unwrap();
        pane_mut.set_metadata("agent", "claude");
        pane_mut.set_metadata("agent_session_id", "dup-1");
        ids.push(pane);
    }
    let state = tree.collect_persist_capture().capture_with_table(None);
    for session in &state.sessions {
        assert!(
            session.windows[0].panes[0].agent_session.is_some(),
            "control: both panes saved the claim"
        );
    }
    let factory = RecordingFactory::default();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let resumed: Vec<PaneId> = ids
        .iter()
        .copied()
        .filter(|id| {
            factory
                .command_for(*id)
                .is_some_and(|cmd| cmd.contains("'--resume' 'dup-1'"))
        })
        .collect();
    assert_eq!(
        resumed.len(),
        1,
        "exactly one pane resumes the conversation"
    );
    let loser = ids
        .iter()
        .copied()
        .find(|id| !resumed.contains(id))
        .expect("one pane lost the claim");
    assert_eq!(
        factory.command_for(loser),
        None,
        "the other pane asks for the default shell, not a wrapper or its saved command"
    );
    assert_eq!(factory.resume_session_id_for(loser), None);
    let claim_of = |id: PaneId| {
        restored
            .pane(id)
            .and_then(|pane| pane.metadata().get("agent_session_id").cloned())
    };
    assert_eq!(
        claim_of(resumed[0]).as_deref(),
        Some("dup-1"),
        "the winner keeps its claim"
    );
    assert_eq!(claim_of(loser), None, "the loser carries no claim");
    let screen = history_and_screen(&restored, loser);
    assert!(
        screen.contains("already resumed in %") && screen.contains(&format!("%{}", resumed[0].0)),
        "the loser says where its session went: {screen:?}"
    );
    let winner_screen = history_and_screen(&restored, resumed[0]);
    assert!(
        !winner_screen.contains("already resumed"),
        "the winner prints no note: {winner_screen:?}"
    );
}

/// The same duplicate when both panes restore through their start command:
/// the first re-runs its wrapper with the session id exported, the second
/// must not, since the wrapper (or the id it receives) would resume the
/// same conversation again.
#[test]
fn a_duplicate_claim_never_reaches_a_second_start_command_wrapper() {
    let mut tree = tree();
    let mut ids = Vec::new();
    for name in ["first", "second"] {
        let session = tree.new_session(name, 80, 24).unwrap();
        let window = tree.session(session).unwrap().windows[0];
        let pane = tree.window(window).unwrap().panes()[0];
        let pane_mut = tree.pane_mut(pane).unwrap();
        pane_mut.set_metadata("agent", "claude");
        pane_mut.set_metadata("agent_session_id", "dup-2");
        pane_mut.set_restore_start_command(true);
        ids.push(pane);
    }
    let mut state = tree.collect_persist_capture().capture_with_table(None);
    for session in &mut state.sessions {
        session.windows[0].panes[0].spawn_command = Some("claude-wrapper --model sonnet".into());
    }
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let wrapped: Vec<PaneId> = ids
        .iter()
        .copied()
        .filter(|id| factory.command_for(*id).as_deref() == Some("claude-wrapper --model sonnet"))
        .collect();
    assert_eq!(wrapped.len(), 1, "exactly one wrapper runs");
    assert_eq!(
        factory.resume_session_id_for(wrapped[0]).as_deref(),
        Some("dup-2"),
        "the winner's wrapper receives the id"
    );
    let loser = ids
        .iter()
        .copied()
        .find(|id| !wrapped.contains(id))
        .expect("one pane lost the claim");
    assert_eq!(
        factory.command_for(loser),
        None,
        "the loser asks for the default shell"
    );
    assert_eq!(factory.resume_session_id_for(loser), None, "and gets no id");
}

/// The pane's own `--restore start-command` choice outlives any number of
/// restarts; a pane that lost its command drops it.
#[test]
fn the_start_command_flag_survives_repeated_restores() {
    let mut tree = tree();
    let session = tree.new_session("w", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(pane_id)
        .unwrap()
        .set_restore_start_command(true);
    let mut state = tree.collect_persist_capture().capture_with_table(None);
    state.sessions[0].windows[0].panes[0].spawn_command = Some("claude-wrapper".into());
    for restart in 1..=3 {
        let factory = RecordingFactory::default();
        let restored =
            MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
        assert_eq!(
            factory.command_for(pane_id).as_deref(),
            Some("claude-wrapper"),
            "the wrapper runs on restart {restart}"
        );
        state = restored.collect_persist_capture().capture_with_table(None);
        assert!(
            state.sessions[0].windows[0].panes[0].restore_start_command,
            "restart {restart} keeps the flag"
        );
    }

    state.sessions[0].windows[0].panes[0].spawn_command = None;
    let restored = MuxTree::from_persist_state(&state, Box::new(RecordingFactory::default()))
        .expect("restores");
    let saved = restored.collect_persist_capture().capture_with_table(None);
    assert!(!saved.sessions[0].windows[0].panes[0].restore_start_command);
}

/// A restore stays inside the daemon's scrollback budget: the saved
/// snapshot's depth (10 000 lines) is NOT adopted by a pane the budget
/// granted less, and the pane's budget share comes back when it drops.
/// Control: a factory with no budget keeps the saved depth, as before.
#[test]
fn a_restored_pane_stays_inside_the_scrollback_budget() {
    use crate::mux::pane::ScrollbackBudget;
    let mut source = tree();
    source.new_session("deep", 80, 24).unwrap();
    let state = source.to_persist_state();
    drop(source);
    let saved_depth = state.sessions[0].windows[0].panes[0]
        .terminal
        .as_ref()
        .map(|t| t.grid.max_scrollback)
        .expect("the saved pane carries a snapshot");
    assert_eq!(saved_depth, 10_000, "the fixture saves a full-depth pane");

    let budget = std::sync::Arc::new(ScrollbackBudget::new(80 * 300));
    let factory = ShellPaneFactory {
        scrollback_budget: Some(std::sync::Arc::clone(&budget)),
        default_command: Some("sleep 30".to_string()),
        ..Default::default()
    };
    let restored = MuxTree::from_persist_state(&state, Box::new(factory)).expect("restores");
    let session = restored.sessions()[0];
    let window = restored.session(session).unwrap().windows[0];
    let pane_id = restored.window(window).unwrap().panes()[0];
    let depth = restored
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .grid()
        .max_scrollback();
    assert_eq!(depth, 300, "the budget's grant wins over the saved depth");
    assert_eq!(budget.used_cells(), 300 * 80);
    drop(restored);
    assert_eq!(
        budget.used_cells(),
        0,
        "dropping the tree returns the budget"
    );

    let unbudgeted = ShellPaneFactory {
        default_command: Some("sleep 30".to_string()),
        ..Default::default()
    };
    let restored = MuxTree::from_persist_state(&state, Box::new(unbudgeted)).expect("restores");
    let session = restored.sessions()[0];
    let window = restored.session(session).unwrap().windows[0];
    let pane_id = restored.window(window).unwrap().panes()[0];
    let depth = restored
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .grid()
        .max_scrollback();
    assert_eq!(depth, 10_000, "no budget: the saved depth is kept");
}

/// A direct-spawn agent pane (the daemon holds only the shell string)
/// composes from a quote-aware parse of the persisted spawn command.
#[test]
fn restore_composes_from_the_persisted_spawn_command_for_direct_spawns() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-1")]);
    let mut state = tree.collect_persist_capture().capture_with_table(None);
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.spawn_command = Some("claude --dangerously-skip-permissions --model 'opus plan'".into());
    pane.agent_session = Some(super::format::PersistAgentSession {
        agent: "claude".to_string(),
        session_id: Some("s-1".to_string()),
        session_path: None,
        source: None,
        resume_argv: None,
        agent_pid: None,
        superseded: false,
        agent_cwd: None,
        state: None,
        state_source: None,
        message: None,
        env: None,
    });
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let cmd = factory.command_for(pane_id).expect("spawn recorded");
    assert!(
        cmd.contains("'--dangerously-skip-permissions'")
            && cmd.contains("'opus plan'")
            && cmd.contains("'--resume' 's-1'"),
        "spawn-command parse composes launch args + rebuilt resume: {cmd}"
    );
}

/// Every failure of the composition — a malformed persisted argv, an agent
/// outside the table and hook-less — degrades to the historical chain
/// (hook-reported argv verbatim, then the per-agent table), never a dead
/// pane.
#[test]
fn a_malformed_launch_argv_degrades_to_the_historical_chain() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_session_id", "s-1"),
        ("agent_launch_argv", "not json"),
    ]);
    let state = tree.collect_persist_capture().capture_with_table(None);
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let cmd = factory.command_for(pane_id).expect("spawn recorded");
    assert!(
        cmd.contains("'claude'") && cmd.contains("'--resume' 's-1'"),
        "the historical chain still resumes: {cmd}"
    );
}

/// The launch words round-trip: a restored pane's metadata carries them,
/// so the next save re-persists them and composition survives restarts.
#[test]
fn the_launch_argv_round_trips_through_a_second_save() {
    let (tree, _pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_session_id", "s-1"),
        ("agent_launch_argv", r#"["claude","--foo"]"#),
    ]);
    let state = tree.collect_persist_capture().capture_with_table(None);
    let factory = RecordingFactory::default();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    let second = restored.collect_persist_capture().capture_with_table(None);
    let pane = &second.sessions[0].windows[0].panes[0];
    assert_eq!(
        pane.agent_launch_argv.as_deref(),
        Some(r#"["claude","--foo"]"#),
        "the passthrough re-persists the typed words"
    );
}

/// A worktree deleted between save and restore (branch merged, tree
/// removed) degrades to the pane's own cwd — the session re-lands in its
/// checkout instead of a vanished directory or $HOME.
#[test]
fn a_vanished_agent_cwd_falls_back_to_the_pane_cwd() {
    let checkout = tempfile::tempdir().unwrap();
    let (tree, pane_id) = tree_with_agent_pane();
    let mut state = tree.to_persist_state();
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.cwd = Some(checkout.path().to_string_lossy().into_owned());
    pane.agent_session = Some(super::format::PersistAgentSession {
        agent: "claude".to_string(),
        session_id: Some("s-1".to_string()),
        session_path: None,
        source: None,
        resume_argv: None,
        agent_pid: None,
        superseded: false,
        agent_cwd: Some("/par-mux-test-no-such-dir".to_string()),
        state: None,
        state_source: None,
        message: None,
        env: None,
    });
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("the state restores");
    let spawn = factory.spawn_of(pane_id);
    assert_eq!(
        spawn.cwd.map(|cwd| cwd.canonicalize().unwrap()),
        Some(checkout.path().canonicalize().unwrap()),
        "a vanished agent cwd falls back to the pane's own cwd"
    );
}

/// A pane saved DEAD keeps its cwd: the restore seeds it into the
/// pane's terminal OSC 7 state, so the agent-append resume and any
/// respawn-pane re-land where the pane lived — the seam the churn's
/// daemon deaths fell through when they saved Paul's agents dead.
#[test]
fn a_dead_panes_cwd_is_seeded_for_its_resume() {
    let dir = tempfile::tempdir().unwrap();
    let workdir = dir.path().join("workdir");
    fs::create_dir_all(&workdir).unwrap();
    let mut original = populated_tree();
    let main = original
        .sessions()
        .into_iter()
        .find(|id| original.session(*id).unwrap().name == "main")
        .unwrap();
    let window = original
        .new_window_with_cwd(main, "cwdtest", 80, 24, Some(&workdir))
        .unwrap();
    let pane = original.window(window).unwrap().panes()[0];
    let mut json = serde_json::to_value(original.to_persist_state()).unwrap();
    for session in json["sessions"].as_array_mut().unwrap() {
        for window_json in session["windows"].as_array_mut().unwrap() {
            for pane_json in window_json["panes"].as_array_mut().unwrap() {
                if pane_json["id"] == pane.0 {
                    pane_json["dead"] = serde_json::Value::Bool(true);
                }
            }
        }
    }
    let state: PersistState = serde_json::from_value(json).unwrap();
    // The dead pane survives the restore only under remain-on-exit
    // (Paul's config shape — the churn's daemon deaths saved his agent
    // panes dead, and the agent-append resume respawns them).
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(crate::mux::pane::ShellPaneFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .expect("the state restores");
    let restored_pane = restored.pane(pane).unwrap();
    let seeded = restored_pane.with_terminal_mut(|term| {
        term.current_directory()
            .map(std::path::PathBuf::from)
            .map(|cwd| cwd.canonicalize().unwrap())
    });
    assert_eq!(
        seeded.as_deref(),
        Some(workdir.canonicalize().unwrap().as_path()),
        "the dead pane's terminal carries the persisted cwd for its resume"
    );
}

/// SEC-209: names in a (hand-edited or older) save file are assigned
/// directly on restore, so restore strips them too.
#[test]
fn restore_strips_control_characters_from_tree_names() {
    let mut tree = tree();
    let workspace = tree.new_workspace("ws");
    let session = tree.new_session("s", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let mut state = tree.to_persist_state();
    for ws in &mut state.workspaces {
        ws.name = "w\x1bs".to_string();
    }
    for s in &mut state.sessions {
        s.name = "s\x07n".to_string();
        for w in &mut s.windows {
            w.name = "w\u{9b}n".to_string();
        }
    }
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(restored.workspace(workspace).unwrap().name, "ws");
    assert_eq!(restored.session(session).unwrap().name, "sn");
    assert_eq!(restored.window(window).unwrap().name, "wn");
}

#[test]
fn round_trip_preserves_user_titles() {
    let mut tree = tree();
    let session = tree.new_session("titled", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(pane_id)
        .expect("the session's pane exists")
        .set_user_title("keep me");

    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.pane(pane_id).and_then(|p| p.user_title()),
        Some("keep me"),
        "the user title survives the round trip"
    );
}

#[test]
fn a_save_file_without_the_title_field_still_loads() {
    // serde(default): a save file written before user titles existed
    // carries no `user_title` key and must decode with no title rather
    // than fail — the strip below simulates exactly that older file.
    let mut tree = tree();
    let session = tree.new_session("old", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(pane_id)
        .unwrap()
        .set_user_title("dropped by the strip");

    let json = serde_json::to_string(&tree.to_persist_state()).unwrap();
    assert!(
        json.contains("user_title"),
        "positive control: the field is on the wire"
    );
    let old_format = json.replace(",\"user_title\":\"dropped by the strip\"", "");
    assert!(
        !old_format.contains("user_title"),
        "the strip removed the only occurrence"
    );

    let state: PersistState =
        serde_json::from_str(&old_format).expect("a pre-title save file decodes");
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.pane(pane_id).and_then(|p| p.user_title()),
        None,
        "a missing field decodes as no title, not an error"
    );
}

#[test]
fn round_trip_preserves_a_pane_border_color() {
    let mut tree = tree();
    let session = tree.new_session("colored", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(pane_id)
        .expect("the session's pane exists")
        .set_border_color("#FF8800");
    assert_eq!(
        tree.pane(pane_id).and_then(|p| p.border_color()),
        Some("#ff8800"),
        "the stored spelling is lower-case"
    );

    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.pane(pane_id).and_then(|p| p.border_color()),
        Some("#ff8800"),
        "the pane's own border color survives the round trip"
    );
}

#[test]
fn a_save_file_without_the_border_color_field_still_loads() {
    // serde(default): a save file written before pane border colors
    // existed carries no `border_color` key and must decode with no color
    // rather than fail.
    let mut tree = tree();
    let session = tree.new_session("old", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(pane_id).unwrap().set_border_color("#ff8800");

    let json = serde_json::to_string(&tree.to_persist_state()).unwrap();
    assert!(
        json.contains("\"border_color\""),
        "positive control: the field is on the wire"
    );
    let old_format = json.replace(",\"border_color\":\"#ff8800\"", "");
    assert!(
        !old_format.contains("border_color"),
        "the strip removed the only occurrence"
    );

    let state: PersistState = serde_json::from_str(&old_format).expect("a pre-color save decodes");
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.pane(pane_id).and_then(|p| p.border_color()),
        None,
        "a missing field decodes as no color, not an error"
    );
}

/// A pane's last reported cwd (OSC 7 first, the process's live cwd
/// second) is captured on save and handed back to the factory on
/// restore, so a resumed pane — shell or agent — lands where it left
/// off instead of in the daemon's start directory. Unix only: the
/// OSC 7 URL is built from a `/`-rooted tempdir path, and the fallback
/// probe below needs a pid→cwd source Windows does not offer.
#[test]
#[cfg(unix)]
fn osc7_cwd_is_captured_and_restored_panes_spawn_in_it() {
    let mut tree = tree();
    let session = tree.new_session("cwd", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let dir = tempfile::tempdir().unwrap();
    let reported = dir.path().join("project");
    std::fs::create_dir(&reported).unwrap();
    // The shell-integration report a pane with OSC 7 hooks emits on
    // every prompt — the primary cwd source.
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(format!("\x1b]7;file://localhost{}\x1b\\", reported.display()).as_bytes());

    let state = tree.to_persist_state();
    assert_eq!(
        state.sessions[0].windows[0].panes[0].cwd.as_deref(),
        Some(reported.to_str().unwrap()),
        "positive control: the OSC 7 cwd is on the wire"
    );

    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.spawn_of(pane_id).cwd.as_deref(),
        Some(reported.as_path()),
        "the restored spawn carries the persisted cwd"
    );
    assert!(restored.pane(pane_id).is_some());
}

/// Without OSC 7 the pane's live process cwd is captured instead — a
/// plain shell that never reported anything still restores where the
/// user had `cd`-ed, because the child's own cwd is readable. Unix
/// only: `process_cwd` has no Windows implementation (no documented
/// pid→cwd API), so there is nothing to assert there.
#[test]
#[cfg(unix)]
fn a_pane_without_osc7_persists_its_process_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ShellPaneFactory {
        cwd: Some(dir.path().to_path_buf()),
        ..ShellPaneFactory::default()
    };
    let pane = factory
        .create_pane(
            PaneId(1),
            80,
            24,
            Some("sleep 60"),
            &SpawnContext::default(),
        )
        .unwrap();
    // The kernel resolves symlinks in the vnode path (`/var` →
    // `/private/var` on macOS), so compare canonical-to-canonical.
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    assert_eq!(
        pane.persistence_cwd().as_deref(),
        Some(canonical.as_path()),
        "no OSC 7 report falls back to the process's live cwd"
    );
}

/// OSC 7 wins when both sources exist: the shell's report is the
/// pane's logical cwd even if the child process has moved. Unix only,
/// for the same reason as the process-cwd test above (the report URL
/// is `/`-rooted; the losing fallback is unix's pid→cwd probe).
#[test]
#[cfg(unix)]
fn osc7_wins_over_the_process_cwd() {
    let spawn_dir = tempfile::tempdir().unwrap();
    let factory = ShellPaneFactory {
        cwd: Some(spawn_dir.path().to_path_buf()),
        ..ShellPaneFactory::default()
    };
    let pane = factory
        .create_pane(
            PaneId(1),
            80,
            24,
            Some("sleep 60"),
            &SpawnContext::default(),
        )
        .unwrap();
    let reported = tempfile::tempdir().unwrap();
    pane.terminal().write().set_accept_osc7(true);
    pane.terminal()
        .write()
        .process(format!("\x1b]7;file://localhost{}\x1b\\", reported.path().display()).as_bytes());
    assert_eq!(
        pane.persistence_cwd().as_deref(),
        Some(reported.path()),
        "the OSC 7 report outranks the process cwd"
    );
}

/// A persisted cwd whose directory no longer exists must not fail the
/// restore: the pane spawns in home and the pane itself says so.
/// Unix only: the degradation lives in the unix spawn path — windows
/// ConPTY refuses to spawn into a nonexistent cwd instead of falling
/// back, so the alive-pane assert cannot hold there.
#[test]
#[cfg(unix)]
fn a_gone_persisted_cwd_falls_back_to_home_with_a_visible_message() {
    let _window = crate::mux::test_log::lock_window();
    crate::mux::test_log::clear();
    let mut tree = tree();
    let session = tree.new_session("gone", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let mut state = tree.to_persist_state();
    state.sessions[0].windows[0].panes[0].cwd = Some("/par-mux-test-no-such-dir".to_string());

    let mut restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("a gone cwd degrades, never fails the restore");
    assert!(
        restored.pane_mut(pane_id).unwrap().poll_running(),
        "the pane is alive in the fallback cwd"
    );
    let snapshot = restored
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .capture_snapshot();
    let text: String = snapshot.grid.cells.iter().map(|c| c.c()).collect();
    assert!(
        text.contains("par-mux: /par-mux-test-no-such-dir is gone"),
        "the fallback announced itself in the pane; screen held: {text}"
    );
    // IMP-005: the daemon log names the missing cwd too, so an operator
    // reading it (not the pane) sees why a restore landed in the fallback.
    assert!(
        crate::mux::test_log::lines()
            .iter()
            .any(|line| line.contains("/par-mux-test-no-such-dir") && line.contains("missing")),
        "the log names the missing cwd: {:?}",
        crate::mux::test_log::lines()
    );
    // QA-195 consistency check: the wait-free cursor matches the
    // terminal's after a restore. Not isolating — the re-fit that ends
    // `from_persist_state` republishes too. Both are read under the
    // terminal's read lock, since every publish holds its write lock.
    let pane = restored.pane(pane_id).unwrap();
    let (published, cursor) = {
        let terminal = pane.terminal();
        let term = terminal.read();
        (
            pane.published_cursor(),
            (term.cursor().col, term.cursor().row),
        )
    };
    assert_eq!(
        published, cursor,
        "the geometry mirror follows the restored screen"
    );
}

/// Records whether a zone eviction reached the observer and whether the
/// pane's terminal lock was free while the callback ran (a delivery
/// inside `with_terminal_mut` fails `try_read` on the delivering thread).
#[cfg(unix)]
struct TerminalLockProbe {
    terminal: std::sync::Weak<parking_lot::RwLock<par_term_emu_core::terminal::Terminal>>,
    scrolled_out: std::sync::atomic::AtomicBool,
    terminal_lock_was_free: std::sync::atomic::AtomicBool,
}

#[cfg(unix)]
impl par_term_emu_core::terminal::observer::TerminalObserver for TerminalLockProbe {
    fn on_zone_event(&self, event: &par_term_emu_core::terminal::TerminalEvent) {
        use std::sync::atomic::Ordering;
        if matches!(
            event,
            par_term_emu_core::terminal::TerminalEvent::ZoneScrolledOut { .. }
        ) {
            let free = self
                .terminal
                .upgrade()
                .is_some_and(|terminal| terminal.try_read().is_some());
            self.terminal_lock_was_free.store(free, Ordering::SeqCst);
            self.scrolled_out.store(true, Ordering::SeqCst);
        }
    }
}

/// Spawns quiet `sleep 60` panes, each carrying a [`TerminalLockProbe`]
/// attached before restore touches its terminal.
#[cfg(unix)]
#[derive(Default)]
struct RestoreProbeFactory {
    probes: std::sync::Arc<std::sync::Mutex<Vec<std::sync::Arc<TerminalLockProbe>>>>,
}

#[cfg(unix)]
impl PaneFactory for RestoreProbeFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        _command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        let pane =
            ShellPaneFactory::default().create_pane(id, cols, rows, Some("sleep 60"), context)?;
        let terminal = pane.terminal();
        let probe = std::sync::Arc::new(TerminalLockProbe {
            terminal: std::sync::Arc::downgrade(&terminal),
            scrolled_out: std::sync::atomic::AtomicBool::new(false),
            terminal_lock_was_free: std::sync::atomic::AtomicBool::new(false),
        });
        terminal.write().add_observer(probe.clone());
        self.probes.lock().unwrap().push(probe);
        Ok(pane)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
    }
}

/// Card 01a119fc: the gone-cwd note restore writes into a restored pane
/// raises observer events (here a zone the note scrolls out of a
/// scrollback parked at its cap). They must not be lost, and they are
/// delivered after the pane's terminal write lock drops — not inline
/// inside `with_terminal_mut`.
#[cfg(unix)]
#[test]
fn restore_note_observer_events_arrive_after_the_terminal_lock_drops() {
    use std::sync::atomic::Ordering;
    let mut tree = tree();
    let session = tree.new_session("note", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let mut state = tree.to_persist_state();
    drop(tree);

    // A screen holding one completed command zone at the top of a
    // scrollback filled exactly to its cap, cursor on the bottom row:
    // the first line the note scrolls evicts that zone.
    let (cols, rows) = (80usize, 24usize);
    let mut term = par_term_emu_core::terminal::Terminal::with_scrollback(cols, rows, 50);
    let mut bytes =
        b"\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07".to_vec();
    let line = "x".repeat(cols);
    let fill = term.grid().max_scrollback() - term.grid().scrollback_len() + rows - 3;
    for _ in 0..fill {
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(line.as_bytes());
    }
    term.process(&bytes);
    assert_eq!(term.grid().scrollback_len(), term.grid().max_scrollback());
    assert_eq!(term.cursor().row, rows - 1, "cursor on the bottom row");
    assert_eq!(term.get_zones().len(), 3, "no zone evicted yet");
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.terminal = Some(term.capture_snapshot());
    pane.cwd = Some("/par-mux-test-no-such-dir".to_string());

    let factory = RestoreProbeFactory::default();
    let probes = factory.probes.clone();
    let mut restored = MuxTree::from_persist_state(&state, Box::new(factory))
        .expect("a gone cwd degrades, never fails the restore");
    let probe = probes.lock().unwrap()[0].clone();
    assert!(
        restored.take_observer_batches().is_empty(),
        "restore drained its own batches"
    );

    assert!(
        probe.scrolled_out.load(Ordering::SeqCst),
        "the note's ZoneScrolledOut reached the observer by the time restore returned"
    );
    assert!(
        probe.terminal_lock_was_free.load(Ordering::SeqCst),
        "the observer ran under the pane's terminal write lock"
    );
    let snapshot = restored
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .capture_snapshot();
    let text: String = snapshot.grid.cells.iter().map(|c| c.c()).collect();
    assert!(text.contains("par-mux: /par-mux-test-no-such-dir is gone"));
}

/// serde(default): a save file written before pane cwds existed carries
/// no `cwd` key and must decode — and spawn — with the factory default.
/// The save-side tree runs on [`RecordingFactory`]'s silent sleeper like
/// `held_dead_tree`: the default factory spawns the user's login shell,
/// whose first prompt (iTerm2 shell integration's OSC 1337 CurrentDir,
/// an OSC 7 alias) overwrote the test's OSC 7 `/tmp` cwd under full-gate
/// load and stripped nothing (measured 2026-11-27, checkall-ci).
#[test]
fn a_save_file_without_the_cwd_field_still_loads() {
    let mut tree = MuxTree::new(Box::new(RecordingFactory::default()));
    let session = tree.new_session("old", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"\x1b]7;file://localhost/tmp\x1b\\");

    let json = serde_json::to_string(&tree.to_persist_state()).unwrap();
    assert!(
        json.contains("\"cwd\""),
        "positive control: the field is on the wire"
    );
    let old_format = json.replace(",\"cwd\":\"/tmp\"", "");
    assert!(
        !old_format.contains("\"cwd\""),
        "the strip removed the only occurrence"
    );

    let state: PersistState =
        serde_json::from_str(&old_format).expect("a pre-cwd save file decodes");
    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.spawn_of(pane_id).cwd,
        None,
        "a missing field decodes as no cwd, not an error"
    );
    assert!(restored.pane(pane_id).is_some());
}

/// A one-pane tree on [`RecordingFactory`] (a silent `sleep`, so no
/// prompt bytes race the assertions) whose pane carries a frozen screen
/// that sets up an alt screen and mouse mode, then is marked held-dead
/// with `exit_code`. Returns the tree and the pane id.
fn held_dead_tree(exit_code: Option<i32>) -> (MuxTree, PaneId) {
    let mut tree = MuxTree::new(Box::new(RecordingFactory::default()));
    let session = tree.new_session("dead", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.terminal()
        .write()
        .process(b"MAIN-LINE\x1b[?1049h\x1b[?1000hALT-LINE");
    pane.set_metadata("agent", "claude");
    pane.set_metadata("agent_session_id", "sess-114");
    // An explicit start command, so the round-trip pin below asserts real
    // retention and not whatever command the recording factory's sleeper
    // happened to leave on the pane.
    pane.set_spawn_command(Some("sleep 60".to_string()));
    pane.mark_dead_with_code(exit_code);
    (tree, pane_id)
}

/// ARC-114: a held-dead pane survives a save/restore as a held-dead
/// pane — no process, exit code kept, screen byte-for-byte (the alt
/// screen and mouse mode a respawned pane would have reset stay), and
/// the spawn command retained for a later `respawn-pane`.
#[test]
fn a_held_dead_pane_round_trips_as_held_dead() {
    let (tree, pane_id) = held_dead_tree(Some(3));
    let state = tree.to_persist_state();
    let saved = &state.sessions[0].windows[0].panes[0];
    assert!(saved.dead, "positive control: dead is on the wire");
    assert_eq!(saved.exit_code, Some(3));
    assert!(
        saved.terminal.as_ref().unwrap().alt_screen_active,
        "control: alt screen up"
    );

    let json = serde_json::to_string(&state).unwrap();
    let state: PersistState = serde_json::from_str(&json).unwrap();
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();

    assert!(
        factory.command_for(pane_id).is_none() && factory.sizes.lock().unwrap().is_empty(),
        "a dead pane is never handed to the spawning factory path"
    );
    let pane = restored.pane(pane_id).unwrap();
    assert!(pane.dead());
    assert_eq!(pane.exit_code(), Some(3), "the code is not clobbered");
    assert!(pane.child_pid().is_none(), "no process behind it");
    assert_eq!(pane.spawn_command(), Some("sleep 60"));

    // Identity is re-hung for a later respawn, but no resume invocation
    // ran (the factory above was never asked to spawn anything).
    let resaved = restored.to_persist_state();
    assert!(saved.agent_session.is_some(), "control: identity was saved");
    assert_eq!(
        resaved.sessions[0].windows[0].panes[0].agent_session, saved.agent_session,
        "the agent identity survives a dead restore"
    );

    let want = state.sessions[0].windows[0].panes[0]
        .terminal
        .as_ref()
        .unwrap();
    let got = pane.terminal().read().capture_snapshot();
    assert_eq!(got.grid.cells, want.grid.cells, "main screen identical");
    assert_eq!(
        got.alt_grid.cells, want.alt_grid.cells,
        "alt screen identical"
    );
    assert!(got.alt_screen_active, "alt screen not reset to primary");
    assert_eq!(got.cursor.col, want.cursor.col);
    assert_eq!(got.cursor.row, want.cursor.row);
    assert_ne!(
        pane.terminal().read().mouse_mode(),
        par_term_emu_core::mouse::MouseMode::Off,
        "mouse mode kept: there is no new process to protect"
    );
    let text: String = got.alt_grid.cells.iter().map(|c| c.c()).collect();
    assert!(text.contains("ALT-LINE"), "the frozen content is real");
}

/// remain-on-exit off (the default): a persisted dead entry is DROPPED
/// at restore, honoring the current setting — and the kill-pane cascade
/// takes its window, session, and workspace with it when it was the
/// last pane. A live pane in the same save is untouched.
#[test]
fn auto_remove_restore_drops_dead_entries() {
    let (mut tree, dead_id) = held_dead_tree(Some(3));
    let live_id = tree
        .split_pane(dead_id, SplitDirection::Vertical, 0.5, None)
        .unwrap();
    let state = tree.to_persist_state();

    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(restored.pane(dead_id).is_none(), "the dead entry is gone");
    assert!(
        restored.pane(live_id).is_some(),
        "the live pane survives the prune"
    );
    assert!(
        !restored.sessions.is_empty(),
        "the window still has a live pane, so the session stays"
    );
    tree_consistency(&restored);
}

/// remain-on-exit off, dead-only save, the DEFAULT: the workspace's
/// last pane cascades closed with its exit — the restored tree is
/// empty (session and workspace gone with it), matching what the live
/// reaper removes.
#[test]
fn auto_remove_restore_cascades_a_workspaces_last_dead_pane() {
    let (tree, pane_id) = held_dead_tree(Some(3));
    let state = tree.to_persist_state();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(
        restored.pane(pane_id).is_none(),
        "the last dead entry cascades away, it is not held"
    );
    assert!(
        restored.sessions.is_empty(),
        "the emptied session cascaded away"
    );
    assert!(restored.workspaces.is_empty(), "the workspace went too");
    tree_consistency(&restored);
}

/// remain-on-exit off, keep-one-tab opt-in: a respawn-on workspace's
/// last dead pane is kept held dead, exactly what the live reaper
/// holds for the `set-workspace-respawn` path.
#[test]
fn auto_remove_restore_keeps_a_respawn_workspaces_last_dead_pane_held() {
    let (mut tree, pane_id) = held_dead_tree(Some(3));
    let ws = tree.workspace_of_pane(pane_id).unwrap();
    tree.set_workspace_respawn(ws, true).unwrap();
    let state = tree.to_persist_state();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    let pane = restored.pane(pane_id).expect("the last pane is kept");
    assert!(pane.dead());
    assert_eq!(pane.exit_code(), Some(3));
    assert_eq!(restored.sessions.len(), 1, "its session stays");
    tree_consistency(&restored);
}

/// remain-on-exit off, two dead panes in one workspace (separate
/// windows): both drop through the cascade — the second is also its
/// workspace's last once the first is gone, and the default no longer
/// keeps it.
#[test]
fn auto_remove_restore_drops_dead_entries_down_to_the_last() {
    let (mut tree, first) = held_dead_tree(Some(3));
    let session = tree.sessions()[0];
    let window = tree.new_window(session, "two", 80, 24).unwrap();
    let second = tree.window(window).unwrap().panes()[0];
    tree.pane_mut(second).unwrap().mark_dead_with_code(Some(4));
    let state = tree.to_persist_state();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(
        restored.pane(first).is_none(),
        "the first dead entry is gone"
    );
    assert!(
        restored.pane(second).is_none(),
        "the last dead entry cascades away too"
    );
    assert!(
        restored.workspaces.is_empty(),
        "the emptied workspace cascaded away"
    );
    tree_consistency(&restored);
}

/// remain-on-exit on: the pre-existing ARC-114 behavior — the dead
/// entry restores held-dead even though auto-remove is the product
/// default (the daemon was configured to hold).
#[test]
fn hold_restore_keeps_a_dead_entry_held_dead() {
    let (tree, pane_id) = held_dead_tree(Some(3));
    let state = tree.to_persist_state();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(restored.pane(pane_id).unwrap().dead());
    assert_eq!(restored.pane(pane_id).unwrap().exit_code(), Some(3));
}

/// A dead pane with an unknown exit code stays dead with `None`, and a
/// live pane in the same save is respawned as before.
#[test]
fn dead_state_is_per_pane_and_live_panes_still_respawn() {
    let (mut tree, dead_id) = held_dead_tree(None);
    let live_id = tree
        .split_pane(dead_id, SplitDirection::Vertical, 0.5, None)
        .unwrap();
    let state = tree.to_persist_state();
    let factory = RecordingFactory::default();
    let mut restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(restored.pane(dead_id).unwrap().dead());
    assert_eq!(restored.pane(dead_id).unwrap().exit_code(), None);
    assert!(!restored.pane(live_id).unwrap().dead());
    assert!(restored.pane_mut(live_id).unwrap().poll_running());
    assert!(
        factory
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|(pane, _)| *pane == live_id),
        "live pane spawned"
    );
    assert!(
        !factory
            .received
            .lock()
            .unwrap()
            .iter()
            .any(|(pane, _)| *pane == dead_id),
        "dead pane did not"
    );
}

/// ARC-114 compat: a save file without the new fields (any pre-ARC-114
/// daemon's) decodes and restores every pane alive, and a live pane
/// serializes without them so older daemons read newer files unchanged.
#[test]
fn a_save_file_without_the_dead_fields_loads_alive() {
    let (tree, pane_id) = held_dead_tree(Some(5));
    let mut value = serde_json::to_value(tree.to_persist_state()).unwrap();
    let pane = &mut value["sessions"][0]["windows"][0]["panes"][0];
    assert_eq!(pane["dead"], true, "positive control: on the wire");
    assert_eq!(pane["exit_code"], 5, "positive control: on the wire");
    let pane = pane.as_object_mut().unwrap();
    pane.remove("dead");
    pane.remove("exit_code");
    let state: PersistState = serde_json::from_value(value).expect("old file decodes");
    let mut restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert!(!restored.pane(pane_id).unwrap().dead());
    assert_eq!(restored.pane(pane_id).unwrap().exit_code(), None);
    assert!(
        restored.pane_mut(pane_id).unwrap().poll_running(),
        "respawned"
    );

    let live = serde_json::to_value(populated_tree().to_persist_state()).unwrap();
    for pane in live["sessions"][0]["windows"][0]["panes"]
        .as_array()
        .unwrap()
    {
        assert!(
            pane.get("dead").is_none() && pane.get("exit_code").is_none(),
            "a live pane serializes byte-compatibly with the older format"
        );
    }
}

/// The persisted cwd of a dead pane survives the restore (where
/// `respawn-pane` picks it, from `MuxPane::cwd_candidates`) without any
/// spawn-time landing logic.
#[cfg(unix)]
#[test]
fn a_dead_panes_cwd_survives_restore_for_respawn() {
    let (tree, pane_id) = held_dead_tree(Some(0));
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"\x1b]7;file://localhost/tmp\x1b\\");
    let state = tree.to_persist_state();
    assert_eq!(
        state.sessions[0].windows[0].panes[0].cwd.as_deref(),
        Some("/tmp")
    );
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert_eq!(
        restored.pane(pane_id).unwrap().persistence_cwd().as_deref(),
        Some(Path::new("/tmp")),
        "re-saving a restored dead pane keeps its cwd"
    );
    let candidates = restored.pane(pane_id).unwrap().cwd_candidates();
    assert_eq!(
        crate::mux::dir_check::first_usable_dir(candidates).as_deref(),
        Some(Path::new("/tmp"))
    );
}

#[test]
fn restored_allocator_resumes_without_colliding() {
    let original = populated_tree();
    let state = original.to_persist_state();

    let mut restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.to_persist_state().next_ids,
        state.next_ids,
        "the allocator's counters travel with the state"
    );

    let fresh = restored.new_session("fresh", 80, 24).unwrap();
    assert_eq!(
        fresh,
        SessionId(state.next_ids.1),
        "a restored server's first new session must take the persisted next id"
    );
}

/// Workspaces round-trip: members, order, active pointers, and names
/// all travel, and a restored bare `new-session` lands in the
/// persisted ACTIVE workspace.
#[test]
fn workspaces_round_trip_through_persistence() {
    let mut original = populated_tree();
    let ws_main = original
        .resolve_new_session_workspace(None)
        .expect("populated_tree created its default");
    let ws_dev = original.new_workspace("dev");
    original.rename_workspace(ws_main, "prod").unwrap();
    let expected_main = original.workspace(ws_main).unwrap().sessions.clone();
    original.select_workspace(ws_dev).unwrap();
    let s3 = original.new_session("in-dev", 80, 24).unwrap();

    let state = original.to_persist_state();
    assert_eq!(state.active_workspace, Some(ws_dev.0));
    assert_eq!(
        state
            .workspaces
            .iter()
            .find(|w| w.id == ws_main.0)
            .unwrap()
            .name,
        "prod"
    );

    let mut restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(restored.workspaces().len(), 2);
    assert_eq!(restored.active_workspace(), Some(ws_dev));
    assert_eq!(
        restored.workspace(ws_main).unwrap().sessions,
        expected_main,
        "workspace membership and order travel"
    );
    assert_eq!(
        restored.workspace(ws_dev).unwrap().sessions,
        vec![s3],
        "the post-rename session landed in the active workspace"
    );
    // A restored bare new-session lands in the persisted active
    // workspace — not a fresh default.
    let fresh = restored.new_session("fresh", 80, 24).unwrap();
    assert_eq!(restored.workspace_of_session(fresh), Some(ws_dev));
    tree_consistency(&restored);
}

/// A v2-shaped state file (pre-workspaces) fails the version gate and
/// is quarantined rather than partially read — the documented
/// no-migration policy.
#[test]
fn a_pre_workspace_state_file_is_quarantined() {
    let (dir, target) = temp_target("v2-quarantine");
    let mut value = serde_json::to_value(populated_tree().to_persist_state()).unwrap();
    value["format_version"] = serde_json::json!(2);
    value.as_object_mut().unwrap().remove("workspaces");
    value.as_object_mut().unwrap().remove("active_workspace");
    let bytes = serde_json::to_vec(&value).unwrap();
    std::fs::write(&target, &bytes).unwrap();

    match load_or_quarantine(&target) {
        Loaded::Quarantined { from, .. } => assert_eq!(from, target),
        other => panic!("a v2 file must quarantine, got {other:?}"),
    }
    drop(dir);
}

/// Assert helper: brute-force the reverse indexes on a restored tree.
fn tree_consistency(tree: &MuxTree) {
    tree.assert_indexes_consistent();
    for session in tree.sessions() {
        assert!(
            tree.workspace_of_session(session).is_some(),
            "every restored session belongs to a workspace"
        );
    }
}

/// SEC-128: a dead pane whose OSC 7 report named a remote host saves and
/// restores with the host beside the cwd, so `respawn_cwd` still sees the
/// report as remote.
#[cfg(unix)]
#[test]
fn a_dead_panes_remote_osc7_host_survives_restore() {
    let (tree, pane_id) = held_dead_tree(Some(0));
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"\x1b]7;file://remote-host/some/path\x1b\\");
    let state = tree.to_persist_state();
    let saved = &state.sessions[0].windows[0].panes[0];
    assert_eq!(saved.cwd.as_deref(), Some("/some/path"));
    assert_eq!(saved.cwd_host.as_deref(), Some("remote-host"));
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    let pane = restored.pane(pane_id).unwrap();
    let term = pane.terminal();
    let term = term.read();
    assert_eq!(term.current_directory(), Some("/some/path"));
    assert_eq!(term.shell_integration().hostname(), Some("remote-host"));
}

/// A workspace's worktree link rides the state file as a `worktree`
/// object, an ordinary workspace carries no key (so files written
/// before worktree workspaces existed keep their shape), and a file
/// without the key restores an unlinked workspace.
#[test]
fn worktree_link_persists_and_old_files_load_unlinked() {
    let (mut tree, pane_id) = held_dead_tree(Some(0));
    let ws = tree.workspace_of_pane(pane_id).unwrap();
    let plain = serde_json::to_value(tree.to_persist_state()).unwrap();
    assert!(
        plain["workspaces"][0].get("worktree").is_none(),
        "an unlinked workspace serializes without the key"
    );
    let link = crate::mux::tree::WorktreeLink {
        repo: PathBuf::from("/src/app"),
        checkout: PathBuf::from("/src/app-worktrees/x"),
        branch: Some("x".to_string()),
    };
    tree.set_worktree_link(ws, Some(link.clone())).unwrap();
    let mut value = serde_json::to_value(tree.to_persist_state()).unwrap();
    assert_eq!(
        value["workspaces"][0]["worktree"],
        serde_json::json!({"repo": "/src/app", "checkout": "/src/app-worktrees/x", "branch": "x"})
    );
    let state: PersistState = serde_json::from_value(value.clone()).unwrap();
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert_eq!(restored.workspace(ws).unwrap().worktree, Some(link));

    value["workspaces"][0]
        .as_object_mut()
        .unwrap()
        .remove("worktree");
    let state: PersistState = serde_json::from_value(value).expect("old file decodes");
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    assert_eq!(restored.workspace(ws).unwrap().worktree, None);
}

/// A save file written before `cwd_host` existed decodes with no host
/// (today's behavior), and a pane without one serializes without the key.
#[cfg(unix)]
#[test]
fn a_save_file_without_cwd_host_loads_as_before() {
    let (tree, pane_id) = held_dead_tree(Some(0));
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"\x1b]7;file://remote-host/some/path\x1b\\");
    let mut value = serde_json::to_value(tree.to_persist_state()).unwrap();
    let pane = value["sessions"][0]["windows"][0]["panes"][0]
        .as_object_mut()
        .unwrap();
    assert_eq!(
        pane["cwd_host"], "remote-host",
        "positive control: on the wire"
    );
    pane.remove("cwd_host");
    let state: PersistState = serde_json::from_value(value).expect("old file decodes");
    assert_eq!(state.sessions[0].windows[0].panes[0].cwd_host, None);
    let restored = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(RecordingFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    let pane = restored.pane(pane_id).unwrap();
    let term = pane.terminal();
    let term = term.read();
    assert_eq!(term.current_directory(), Some("/some/path"));
    assert_eq!(term.shell_integration().hostname(), None);
    drop(term);

    let (plain, _) = held_dead_tree(Some(0));
    let json = serde_json::to_string(&plain.to_persist_state()).unwrap();
    assert!(!json.contains("cwd_host"), "absent host is not serialized");
}

#[test]
fn unknown_format_version_is_refused() {
    let original = populated_tree();
    let mut state = original.to_persist_state();
    state.format_version = FORMAT_VERSION + 1;

    let result = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()));
    assert!(
        matches!(
            result,
            Err(PersistError::UnsupportedVersion { found, supported })
                if found == FORMAT_VERSION + 1 && supported == FORMAT_VERSION
        ),
        "an unknown envelope version must refuse, not guess"
    );
}

/// ARC-113b: a corrupt or hostile state file's window size must not
/// reach the factory's grid allocation unchecked — zero collapses the
/// grid's column math and `u16::MAX` (the persisted field's ceiling)
/// asks the allocator for tens of gigabytes. The restore clamps to the
/// same bounds a live client's size request is held to, and the
/// clamped size is both what the factory spawned the pane at and what
/// the restored window reports.
#[test]
fn restore_clamps_a_hostile_window_size() {
    let mut state = populated_tree().to_persist_state();
    let zero_window = state.sessions[0].windows[0].id;
    let huge_window = state.sessions[0].windows[1].id;
    let zero_pane = state.sessions[0].windows[0].panes[0].id;
    let huge_pane = state.sessions[0].windows[1].panes[0].id;
    state.sessions[0].windows[0].cols = 0;
    state.sessions[0].windows[0].rows = 0;
    state.sessions[0].windows[1].cols = u16::MAX;
    state.sessions[0].windows[1].rows = u16::MAX;

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();

    assert_eq!(
        restored.window(WindowId(zero_window)).unwrap().cols,
        MIN_RESTORED_COLS,
        "a zero-size window restores at the column floor"
    );
    assert_eq!(
        restored.window(WindowId(zero_window)).unwrap().rows,
        MIN_RESTORED_ROWS,
        "a zero-size window restores at the row floor"
    );
    assert_eq!(
        factory.size_for(PaneId(zero_pane)),
        (MIN_RESTORED_COLS, MIN_RESTORED_ROWS)
    );
    assert_eq!(
        restored.window(WindowId(huge_window)).unwrap().cols,
        MAX_RESTORED_COLS,
        "a u16::MAX window restores at the column ceiling"
    );
    assert_eq!(
        restored.window(WindowId(huge_window)).unwrap().rows,
        MAX_RESTORED_ROWS,
        "a u16::MAX window restores at the row ceiling"
    );
    assert_eq!(
        factory.size_for(PaneId(huge_pane)),
        (MAX_RESTORED_COLS, MAX_RESTORED_ROWS)
    );
}

/// ARC-113c2: a hostile snapshot's grid dims must clamp to the same
/// bounds as the window size, and the cell/wrapped vecs must be
/// reshaped to the clamped shape — `Grid::restore_from_snapshot`
/// adopts all of them wholesale.
#[test]
fn clamp_restored_grid_dims_clamps_hostile_dims_and_reshapes_cells() {
    let tree = populated_tree();
    let session_id = *tree.sessions.keys().next().unwrap();
    let window_id = tree.session(session_id).unwrap().windows[0];
    let pane_id = tree.window(window_id).unwrap().panes()[0];
    let mut snap = tree
        .pane(pane_id)
        .unwrap()
        .terminal()
        .read()
        .capture_snapshot();

    snap.grid.cols = 0;
    snap.grid.rows = 0;
    clamp_restored_grid_dims(&mut snap);
    assert_eq!(snap.grid.cols, usize::from(MIN_RESTORED_COLS));
    assert_eq!(snap.grid.rows, usize::from(MIN_RESTORED_ROWS));
    assert_eq!(snap.grid.cells.len(), snap.grid.cols * snap.grid.rows);
    assert_eq!(snap.grid.wrapped.len(), snap.grid.rows);

    snap.grid.cols = usize::from(u16::MAX);
    snap.grid.rows = usize::from(u16::MAX);
    clamp_restored_grid_dims(&mut snap);
    assert_eq!(snap.grid.cols, usize::from(MAX_RESTORED_COLS));
    assert_eq!(snap.grid.rows, usize::from(MAX_RESTORED_ROWS));
    assert_eq!(snap.grid.cells.len(), snap.grid.cols * snap.grid.rows);
    assert_eq!(snap.grid.wrapped.len(), snap.grid.rows);
}

/// ARC-113c2 end to end: a state file carrying hostile grid dims in a
/// pane's snapshot must restore, with the pane's terminal left inside
/// the restored bounds and readable rather than panicking on collapsed
/// or giant row-major math.
#[test]
fn restore_survives_a_hostile_snapshot_grid_size() {
    let mut state = populated_tree().to_persist_state();
    let zero_pane = state.sessions[0].windows[0].panes[0].id;
    let huge_pane = state.sessions[0].windows[1].panes[0].id;
    for (window, cols, rows) in [
        (0, 0usize, 0usize),
        (1, usize::from(u16::MAX), usize::from(u16::MAX)),
    ] {
        let terminal = state.sessions[0].windows[window].panes[0]
            .terminal
            .as_mut()
            .unwrap();
        terminal.grid.cols = cols;
        terminal.grid.rows = rows;
    }

    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();

    for pane_id in [PaneId(zero_pane), PaneId(huge_pane)] {
        let terminal = restored.pane(pane_id).expect("restored pane").terminal();
        let (cols, rows) = terminal.read().size();
        assert!(
            (usize::from(MIN_RESTORED_COLS)..=usize::from(MAX_RESTORED_COLS)).contains(&cols)
                && (usize::from(MIN_RESTORED_ROWS)..=usize::from(MAX_RESTORED_ROWS))
                    .contains(&rows),
            "restored pane is {cols}x{rows}, outside the restored bounds"
        );
        let _ = terminal.read().content();
    }
}

/// A pane saved while a full-screen app held the alternate screen is
/// respawned with a fresh shell, which must write to the main screen:
/// left on the old app's alternate screen, its output never scrolls
/// into history, so the pane has no scrollback after a restart.
#[cfg(unix)]
#[test]
fn restore_returns_a_full_screen_pane_to_the_main_screen() {
    let mut tree = tree();
    let session = tree.new_session("main", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let first = tree.window(window).unwrap().panes()[0];
    let quiet = tree
        .split_pane(first, SplitDirection::Vertical, 0.5, Some("sleep 60"))
        .unwrap();
    {
        let terminal = tree.pane(quiet).unwrap().terminal();
        let mut guard = terminal.write();
        guard.process(b"shell line\r\n\x1b[?1049h\x1b[?1h\x1b=\x1b[?1000h\x1b[3;10rtui");
        assert!(guard.is_alt_screen_active(), "setup: app on the alt screen");
    }

    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    let terminal = restored.pane(quiet).unwrap().terminal();
    let mut guard = terminal.write();
    assert!(
        !guard.is_alt_screen_active(),
        "the new shell writes to the main screen"
    );
    let after = guard.capture_snapshot();
    assert!(
        !after.application_cursor,
        "the app's cursor-key mode is gone"
    );
    assert!(!after.application_keypad, "the app's keypad mode is gone");
    assert_eq!(after.mouse_mode, par_term_emu_core::mouse::MouseMode::Off);
    assert_eq!(
        (after.scroll_region_top, after.scroll_region_bottom),
        (0, after.rows - 1),
        "the app's scroll region is gone"
    );
    let screen_text: String = after.grid.cells.iter().map(|c| c.c()).collect();
    assert!(
        screen_text.contains("shell line"),
        "the main screen's content survives"
    );

    for i in 0..40 {
        guard.process(format!("new line {i:02}\r\n").as_bytes());
    }
    assert!(
        guard.capture_snapshot().grid.scrollback_lines > 0,
        "new output scrolls into the main screen's history"
    );
}

/// Screen content and scrollback survive the round trip. The content
/// pane runs `sleep` so its process emits nothing — the only bytes in
/// its terminal are the ones the test fed directly, making the
/// before/after comparison deterministic.
#[cfg(unix)]
#[test]
fn round_trip_preserves_screen_content_and_scrollback() {
    let mut tree = tree();
    let session = tree.new_session("main", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let first = tree.window(window).unwrap().panes()[0];
    let quiet = tree
        .split_pane(first, SplitDirection::Vertical, 0.5, Some("sleep 60"))
        .unwrap();

    let terminal = tree.pane(quiet).unwrap().terminal();
    {
        let mut guard = terminal.write();
        for i in 0..40 {
            guard.process(format!("scroll line {i:02}\r\n").as_bytes());
        }
        guard.process(b"ZQX-VISIBLE-TAIL");
    }
    let before = terminal.read().capture_snapshot();
    assert!(
        before.grid.scrollback_lines > 0,
        "test setup must push real content into scrollback"
    );

    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();

    let after = restored
        .pane(quiet)
        .unwrap()
        .terminal()
        .read()
        .capture_snapshot();
    assert_eq!(
        after.grid.scrollback_lines, before.grid.scrollback_lines,
        "scrollback line count survives"
    );
    assert_eq!(
        after.grid.total_lines_scrolled, before.grid.total_lines_scrolled,
        "scroll history survives"
    );
    let scrollback_text: String = after.grid.scrollback_cells.iter().map(|c| c.c()).collect();
    assert!(
        scrollback_text.contains("scroll line 05"),
        "scrollback content survives the round trip"
    );
    let screen_text: String = after.grid.cells.iter().map(|c| c.c()).collect();
    assert!(
        screen_text.contains("ZQX-VISIBLE-TAIL"),
        "visible content survives the round trip"
    );

    let pane = restored.pane(quiet).unwrap();
    assert!(
        pane.is_running(),
        "the restored pane's process is new, but running"
    );
    assert_eq!(pane.spawn_command(), Some("sleep 60"));
}

#[test]
fn save_lands_at_the_target_with_no_tmp_leftover_and_round_trips() {
    let (_dir, target) = temp_target("save");
    let original = populated_tree();

    save_to(&original, &target).expect("save succeeds");

    // Rename semantics (D3.3): the complete state is AT the target and
    // the tmp sibling is gone — a crash mid-save can only leave the old
    // state or this tmp, never a torn target.
    assert!(target.exists(), "state lands at the target");
    assert!(
        !tmp_sibling(&target).exists(),
        "no .tmp sibling survives a completed save"
    );

    match load_or_quarantine(&target) {
        Loaded::State(state) => {
            assert_eq!(state.format_version, FORMAT_VERSION);
            assert_eq!(state.sessions.len(), 2);
            let restored =
                MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
                    .expect("saved state restores");
            assert_same_shape(&restored, &original);
        }
        other => panic!("expected a readable state file, got {other:?}"),
    }
}

/// Write bytes straight to `target`, creating the parent — the shape a
/// torn or foreign write leaves on disk (no save_to on the path).
fn write_raw(target: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(target.parent().expect("temp targets have a parent")).unwrap();
    std::fs::write(target, bytes).unwrap();
}

#[test]
fn torn_write_is_quarantined_and_starts_fresh() {
    let (_dir, target) = temp_target("torn");
    let full = serde_json::to_string(&populated_tree().to_persist_state()).unwrap();
    // Half the bytes made it to "disk" — exactly what a torn
    // non-atomic write leaves behind.
    write_raw(&target, &full.as_bytes()[..full.len() / 2]);

    match load_or_quarantine(&target) {
        Loaded::Quarantined { from, to } => {
            assert_eq!(from, target);
            assert!(to.exists(), "the torn file is preserved aside, not deleted");
            assert!(!target.exists(), "the load path is clear for the next save");
        }
        other => panic!("expected quarantine, got {other:?}"),
    }
}

#[test]
fn unknown_version_state_is_quarantined() {
    let (_dir, target) = temp_target("version");
    let mut state = populated_tree().to_persist_state();
    state.format_version = FORMAT_VERSION + 7;
    write_raw(&target, serde_json::to_string(&state).unwrap().as_bytes());

    assert!(matches!(
        load_or_quarantine(&target),
        Loaded::Quarantined { .. }
    ));
    assert!(!target.exists());
}

#[test]
fn missing_state_file_is_a_quiet_fresh_start() {
    let (_dir, target) = temp_target("missing");
    assert!(matches!(load_or_quarantine(&target), Loaded::Fresh));
    assert!(!target.exists(), "a fresh start must not create anything");
}

// --- the last-good snapshot: the shutdown race cannot wipe the layout ---

/// The reboot/logout race in three deterministic saves: a pane-bearing
/// structural save, then the reaper persisting a burst of pane deaths
/// (empty), then the daemon's own final save (still empty). The load
/// must resurrect the pre-exit layout, not the raced emptiness.
#[test]
fn snapshot_history_writes_throttles_and_prunes() {
    let (_dir, target) = temp_target("history");
    let populated = populated_tree().to_persist_state();
    write_job(SaveOrigin::Command, &populated, &target).unwrap();

    // The save itself wrote the first snapshot (nothing to throttle).
    let after_save = kept_snapshots(&target);
    assert_eq!(after_save.len(), 1, "one snapshot per interval");

    // A long interval throttles the next copy away.
    maintain_snapshot_history_in(
        &target,
        std::time::Duration::from_secs(60 * 60),
        SNAPSHOT_LIMIT,
    )
    .unwrap();
    assert_eq!(kept_snapshots(&target).len(), 1);

    // A short interval writes again, and the cap prunes the oldest. A
    // snapshot's name is its wall-clock millisecond, so two copies inside
    // one millisecond are one file and the cap never has three to prune.
    for _ in 0..4 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        maintain_snapshot_history_in(&target, std::time::Duration::ZERO, 2).unwrap();
    }
    let kept = kept_snapshots(&target);
    assert_eq!(kept.len(), 2, "capped at the configured count");
    assert!(
        kept.windows(2).all(|pair| pair[0] <= pair[1]),
        "oldest first: {kept:?}"
    );
}

/// A DELIBERATE empty save (Command origin) clears the history tier
/// with .lastgood — the next start is fresh. A raced empty save (Reap
/// origin keeps both tiers) restores, and with .lastgood gone the
/// history snapshot is the tier that answers.
#[test]
fn an_empty_state_recovers_through_the_history_tier_only_when_raced() {
    let (_dir, target) = temp_target("empty-history");
    let populated = populated_tree().to_persist_state();
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    write_job(SaveOrigin::Command, &tree().to_persist_state(), &target).unwrap();
    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            !state_has_panes(&state),
            "the deliberate empty is not resurrected from history"
        ),
        other => panic!("expected a state, got {other:?}"),
    }

    // The raced shape: a pane-bearing save, then the reaper persisting
    // a burst of pane deaths with .lastgood lost.
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    write_job(SaveOrigin::Reap, &tree().to_persist_state(), &target).unwrap();
    std::fs::remove_file(lastgood_path(&target)).unwrap();
    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            state_has_panes(&state),
            "the history snapshot restored the pane-bearing layout"
        ),
        other => panic!("expected a restored state, got {other:?}"),
    }
}

#[test]
fn a_corrupt_state_recovers_through_lastgood_then_the_history_tier() {
    let (dir, target) = temp_target("corrupt-history");
    let populated = populated_tree().to_persist_state();
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    std::fs::remove_file(lastgood_path(&target)).unwrap();
    std::fs::write(&target, "{ not json").unwrap();

    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(state_has_panes(&state)),
        other => panic!("expected the history tier, got {other:?}"),
    }
    assert!(
        dir.path().read_dir().unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".quarantine-")),
        "the corrupt file was still quarantined for inspection"
    );
}

/// An unreadable state file is evidence of a tree, not an absent one: it
/// is quarantined like a corrupt file and the last-good snapshot answers.
/// A directory at the path is the read error that reproduces under any
/// user, root included.
#[test]
fn an_unreadable_state_file_is_quarantined_and_recovers_through_lastgood() {
    let (dir, target) = temp_target("unreadable");
    let populated = populated_tree().to_persist_state();
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();

    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(state_has_panes(&state)),
        other => panic!("expected the last-good snapshot, got {other:?}"),
    }
    let quarantine = dir
        .path()
        .read_dir()
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains(".quarantine-"))
        })
        .expect("the unreadable file was quarantined for inspection");
    assert!(
        quarantine.is_dir(),
        "the evidence survives with its type intact"
    );
    assert!(!target.exists(), "the state path is free for the next save");
}

/// A shutdown save whose state dir was deleted mid-run respects the
/// deletion (D3: no resurrection) — the Windows VM measured the
/// user-visible half of this card: saves failing 183 left no dir, and
/// the shutdown save correctly skipped instead of recreating it.
#[test]
fn a_shutdown_save_respects_a_state_dir_deleted_mid_run() {
    let (dir, target) = temp_target("deleted-dir");
    let populated = populated_tree().to_persist_state();
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    assert!(target.is_file());

    std::fs::remove_dir_all(dir.path()).unwrap();

    write_job(SaveOrigin::Shutdown, &populated, &target)
        .expect("the shutdown save skips, it does not fail");
    assert!(
        !dir.path().exists(),
        "the deleted state dir must not be resurrected"
    );
    // A live-daemon save (Command origin) keeps creating the dir — the
    // daemon owns its state until the exit.
    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    assert!(target.is_file());
}

/// Every file under `dir` with its bytes, keyed by relative path: the
/// state file, last-good copy, history tier, grid and env sidecars.
#[cfg(unix)]
fn dir_contents(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// A scrollback reservation refused while capturing one pane abandons the
/// whole save before publication: every file of the last good persisted
/// state (state, last-good, history, grid and env sidecars) is byte-for-byte
/// what it was, for every origin, and the state still restores with every
/// pane's saved screen. The failure is injected deterministically; a real
/// allocator refusal cannot be forced.
#[cfg(unix)]
#[test]
fn a_failed_scrollback_reserve_leaves_the_last_good_state_unchanged() {
    use super::save::save_capture;

    let (dir, target) = temp_target("reserve-fail");
    let tree = populated_tree();
    save_capture(tree.collect_persist_capture(), SaveOrigin::Command, &target).unwrap();
    let before = dir_contents(dir.path());
    assert!(
        before
            .keys()
            .any(|path| path.to_string_lossy().contains(".grid.json")),
        "the good state carries grid files: {:?}",
        before.keys().collect::<Vec<_>>()
    );

    let victim = *tree.panes.keys().min().expect("populated tree has panes");
    for origin in [
        SaveOrigin::Command,
        SaveOrigin::Reap,
        SaveOrigin::Shutdown,
        SaveOrigin::ShutdownEmpty,
    ] {
        let mut capture = tree.collect_persist_capture();
        capture.inject_reserve_failure(victim);
        let err = save_capture(capture, origin, &target).expect_err("the capture must fail");
        assert!(
            matches!(err, PersistError::CaptureAlloc { pane, .. } if pane == victim.0),
            "{origin:?}: {err}"
        );
        assert_eq!(
            dir_contents(dir.path()),
            before,
            "{origin:?}: a failed capture must not touch any persisted file"
        );
    }

    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            state
                .sessions
                .iter()
                .flat_map(|s| &s.windows)
                .flat_map(|w| &w.panes)
                .all(|pane| pane.grid_rev.is_some() && pane.terminal.is_some()),
            "every pane keeps its saved screen reference"
        ),
        other => panic!("the last good state loaded as {other:?}"),
    }
}

#[test]
fn a_captured_state_defers_pane_snapshots_to_the_write() {
    // PM-014: the capture carries live handles, not grids — the write
    // materializes one pane at a time so a flooded tree's save peaks at
    // one materialized grid. The deferred write still lands a complete
    // file: every pane keeps a screen and a revision name.
    let tree = populated_tree();
    let state = tree.try_to_persist_state().expect("capture reserves");
    assert!(
        !state.sessions.is_empty() && !state.sessions[0].windows[0].panes.is_empty(),
        "positive control: the fixture has panes"
    );
    for pane in state
        .sessions
        .iter()
        .flat_map(|s| &s.windows)
        .flat_map(|w| &w.panes)
    {
        assert!(
            pane.terminal.is_none(),
            "the capture materializes no grid (pane {})",
            pane.id
        );
        assert!(
            pane.snapshot_parts.is_some(),
            "pane {} keeps its capture handle",
            pane.id
        );
        assert!(
            pane.grid_rev.is_none(),
            "pane {}'s revision is a write-time fact",
            pane.id
        );
    }
    let (_dir, target) = temp_target("deferred-snapshots");
    write_job(SaveOrigin::Command, &state, &target).unwrap();
    let loaded = match load_or_quarantine(&target) {
        Loaded::State(state) => state,
        other => panic!("the save loaded as {other:?}"),
    };
    for pane in loaded
        .sessions
        .iter()
        .flat_map(|s| &s.windows)
        .flat_map(|w| &w.panes)
    {
        assert!(
            pane.grid_rev.is_some() && pane.terminal.is_some(),
            "pane {} landed a screen and a revision",
            pane.id
        );
    }
}

#[test]
fn a_deferred_snapshot_carries_post_capture_output_and_a_stable_quiet_revision() {
    // The write snapshots the pane as it stands at write time: output
    // that lands between capture and write rides the save. The revision
    // is the capture's key — valid because a pane's generation only
    // advances when its content does — and a second save of the
    // now-quiet pane keeps that exact revision file instead of writing
    // a new one.
    let tree = populated_tree_on(quiet_tree());
    let state = tree.try_to_persist_state().expect("capture reserves");
    let pane_id = PaneId(state.sessions[0].windows[0].panes[0].id);
    let terminal = tree.pane(pane_id).unwrap().terminal();
    terminal.write().process(b"AFTER-CAPTURE\r\n");
    let (_dir, target) = temp_target("deferred-rev");
    write_job(SaveOrigin::Command, &state, &target).unwrap();
    let load_at = |target: &Path| match load_or_quarantine(target) {
        Loaded::State(state) => state,
        other => panic!("the save loaded as {other:?}"),
    };
    let saved = &load_at(&target).sessions[0].windows[0].panes[0];
    let text: String = saved
        .terminal
        .as_ref()
        .expect("the pane landed a screen")
        .grid
        .cells
        .iter()
        .map(|c| c.c())
        .collect();
    assert!(
        text.contains("AFTER-CAPTURE"),
        "the write-time snapshot carries post-capture output; screen: {text:?}"
    );
    assert!(saved.grid_rev.is_some(), "the pane names a revision");
    // A quiet second save keeps the same revision file on disk. Startup
    // output can still land between two saves (a shell's, or ConPTY's setup
    // on Windows), so a pair counts only when the generation held across it.
    let generation = || tree.pane(pane_id).unwrap().update_generation();
    let save = || {
        let state = tree.try_to_persist_state().expect("capture reserves");
        write_job(SaveOrigin::Command, &state, &target).unwrap();
        load_at(&target).sessions[0].windows[0].panes[0]
            .grid_rev
            .clone()
    };
    for _ in 0..120 {
        let before = generation();
        let (first, second) = (save(), save());
        if generation() == before {
            assert_eq!(
                first, second,
                "a quiet pane's revision is stable across saves"
            );
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the pane's generation never held across two saves");
}

#[test]
fn reap_saves_cannot_degrade_the_last_good_snapshot() {
    let (_dir, target) = temp_target("race");
    let populated = populated_tree().to_persist_state();
    let empty = tree().to_persist_state();
    assert!(state_has_panes(&populated) && !state_has_panes(&empty));

    write_job(SaveOrigin::Command, &populated, &target).unwrap();
    write_job(SaveOrigin::Reap, &empty, &target).unwrap();
    write_job(SaveOrigin::Shutdown, &empty, &target).unwrap();

    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            state_has_panes(&state),
            "the pre-exit layout is restored, not the raced emptiness"
        ),
        other => panic!("a readable state file loaded as {other:?}"),
    }
}

/// A deliberately emptied tree (kill-pane of the last pane, a Command
/// save) clears the snapshot: the next start is fresh, not a
/// resurrection of panes the user closed on purpose.
#[test]
fn a_command_empty_save_clears_the_last_good_snapshot() {
    let (_dir, target) = temp_target("deliberate");
    write_job(
        SaveOrigin::Command,
        &populated_tree().to_persist_state(),
        &target,
    )
    .unwrap();
    write_job(SaveOrigin::Command, &tree().to_persist_state(), &target).unwrap();
    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            !state_has_panes(&state),
            "a deliberate empty is the honest state — no resurrection"
        ),
        other => panic!("a readable state file loaded as {other:?}"),
    }
}

/// The exit-when-empty daemon's final save is deliberate the same way:
/// everything closed, no signal raced it, so the snapshot goes and the
/// next start is fresh. Contrast with the Shutdown arm above, where the
/// emptiness may be the reboot race and the snapshot must survive.
#[test]
fn an_exit_when_empty_final_save_clears_the_last_good_snapshot() {
    let (_dir, target) = temp_target("empty-exit");
    write_job(
        SaveOrigin::Command,
        &populated_tree().to_persist_state(),
        &target,
    )
    .unwrap();
    write_job(
        SaveOrigin::ShutdownEmpty,
        &tree().to_persist_state(),
        &target,
    )
    .unwrap();
    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(
            !state_has_panes(&state),
            "the empty exit is deliberate — no resurrection"
        ),
        other => panic!("a readable state file loaded as {other:?}"),
    }
}

/// ARC-097: exit-when-empty also fires when every pane is dead. That
/// tree is pane-bearing, so the ShutdownEmpty save refreshes the
/// snapshot instead of clearing it — the next start respawns those
/// panes (MUX.md, Pane Reaping).
#[test]
fn shutdown_empty_with_dead_panes_refreshes_lastgood() {
    let (_dir, target) = temp_target("all-dead-exit");
    write_job(SaveOrigin::Command, &tree().to_persist_state(), &target).unwrap();
    assert!(
        !lastgood_path(&target).exists(),
        "precondition: no snapshot"
    );

    let dead = populated_tree().to_persist_state();
    assert!(state_has_panes(&dead));
    write_job(SaveOrigin::ShutdownEmpty, &dead, &target).unwrap();
    let snapshot: PersistState =
        serde_json::from_slice(&fs::read(lastgood_path(&target)).unwrap()).unwrap();
    assert!(
        state_has_panes(&snapshot),
        "an all-dead exit keeps its panes for the next start"
    );
}

/// The shutdown-family save respects a state dir deleted while the
/// daemon ran (the `--stop; rm -rf state` script window): no dir is
/// re-created, and the save is a silent Ok. A live daemon's earlier
/// saves keep creating the dir.
#[test]
fn a_shutdown_save_does_not_resurrect_a_deleted_state_dir() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("state").join("par-mux-state.json");
    write_job(SaveOrigin::Command, &tree().to_persist_state(), &target).unwrap();
    assert!(target.exists(), "precondition: the live save created it");
    // The script's deletion, inside the --stop-to-exit window.
    fs::remove_file(&target).unwrap();
    fs::remove_dir(target.parent().unwrap()).unwrap();
    write_job(SaveOrigin::Shutdown, &tree().to_persist_state(), &target).unwrap();
    assert!(
        !target.parent().unwrap().exists(),
        "the shutdown save did not re-create the deleted dir"
    );
    // An earlier save of a still-running daemon keeps creating the dir.
    write_job(SaveOrigin::Command, &tree().to_persist_state(), &target).unwrap();
    assert!(target.exists(), "a live save re-creates it");
}

/// ARC-119: the off-lock shutdown save lands the tree's structure,
/// applies the origin's snapshot rule, and leaves the tree mutex free.
/// Content parity with the one-shot capture is
/// `two_phase_capture_matches_one_shot` (`to_persist_state` is the
/// same two calls); live shells make a byte comparison racy here.
#[test]
fn save_off_lock_writes_the_tree_and_releases_the_lock() {
    let (_dir, target) = temp_target("off-lock");
    let tree = parking_lot::Mutex::new(populated_tree());
    save_off_lock(&tree, &target, SaveOrigin::Shutdown).unwrap();
    assert!(
        tree.try_lock().is_some(),
        "the tree mutex is free once the save returns"
    );
    let written: PersistState = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    let expected = tree.lock().to_persist_state();
    let shape = |state: &PersistState| {
        state
            .sessions
            .iter()
            .map(|s| {
                let windows: Vec<_> = s
                    .windows
                    .iter()
                    .map(|w| (w.id, w.panes.iter().map(|p| p.id).collect::<Vec<_>>()))
                    .collect();
                (s.id, s.name.clone(), windows)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(shape(&written), shape(&expected));
    assert_eq!(written.next_ids, expected.next_ids);
    assert_eq!(written.buffers, expected.buffers);
    assert!(
        lastgood_path(&target).exists(),
        "a pane-bearing Shutdown save refreshes the snapshot"
    );
}

/// Positive control for the fallback: an empty state with NO snapshot
/// behind it loads empty — the fallback cannot invent panes.
#[test]
fn an_empty_state_without_a_snapshot_loads_empty() {
    let (_dir, target) = temp_target("no-snapshot");
    write_job(SaveOrigin::Shutdown, &tree().to_persist_state(), &target).unwrap();
    match load_or_quarantine(&target) {
        Loaded::State(state) => assert!(!state_has_panes(&state)),
        other => panic!("a readable state file loaded as {other:?}"),
    }
}

/// The snapshot is a cache, not evidence: a corrupt one is ignored
/// (not quarantined), and the empty main state loads as itself.
#[test]
fn a_corrupt_lastgood_is_ignored() {
    let (_dir, target) = temp_target("corrupt-good");
    write_job(
        SaveOrigin::Command,
        &populated_tree().to_persist_state(),
        &target,
    )
    .unwrap();
    let lastgood = lastgood_path(&target);
    assert!(lastgood.exists(), "a pane-bearing save wrote the snapshot");
    std::fs::write(&lastgood, b"not json").unwrap();
    write_job(SaveOrigin::Reap, &tree().to_persist_state(), &target).unwrap();
    match load_or_quarantine(&target) {
        // The corrupt lastgood is ignored as a source; the history
        // snapshot the populated save left answers in its place (the
        // same content .lastgood would have carried), and the corrupt
        // file itself is left exactly as found.
        Loaded::State(state) => assert!(state_has_panes(&state)),
        other => panic!("a readable state file loaded as {other:?}"),
    }
    assert_eq!(
        std::fs::read(&lastgood).unwrap(),
        b"not json",
        "the corrupt snapshot is never consumed or rewritten"
    );
}

#[test]
fn state_files_are_keyed_by_socket_stem_under_the_par_mux_dir() {
    // default_socket_path produces `<base>/par-mux-<name>.sock`, so the
    // stem that keys the state file is `par-mux-<name>` in full.
    let base = Path::new("/base");
    let a = state_file_in(base, Path::new("/tmp/par-mux-alpha.sock"));
    let b = state_file_in(base, Path::new("/tmp/par-mux-beta.sock"));
    assert!(a.ends_with("par-mux/par-mux-alpha.state.json"));
    assert!(b.ends_with("par-mux/par-mux-beta.state.json"));
    assert_ne!(a, b, "two servers on different sockets never share state");
}

/// One pane carrying the given metadata keys — the shared base for the
/// agent-identity tests.
fn tree_with_metadata(metadata: &[(&str, &str)]) -> (MuxTree, PaneId) {
    let mut tree = tree();
    let session = tree.new_session("agents", 80, 24).unwrap();
    let pane_id = tree
        .session(session)
        .unwrap()
        .windows
        .iter()
        .filter_map(|window| tree.window(*window))
        .flat_map(|window| window.panes())
        .next()
        .unwrap();
    let pane = tree.pane_mut(pane_id).unwrap();
    for (key, value) in metadata {
        pane.set_metadata(key, value);
    }
    (tree, pane_id)
}

/// One pane whose metadata carries the full hook-reported identity.
fn tree_with_agent_pane() -> (MuxTree, PaneId) {
    let (mut tree, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        ("agent_session_path", "/tmp/pi-session.jsonl"),
        ("agent_source", "par-mux:pi"),
        (
            "agent_resume_argv",
            r#"["pi","--session","/tmp/pi-session.jsonl"]"#,
        ),
        // State travels now: the roster survives a restart (bounded by
        // the liveness sweep and the agent's next report).
        ("agent_state", "working"),
        ("agent_state_source", "hook"),
        // Keys that must NOT travel: process-local bookkeeping and
        // provenance-of-start.
        ("agent_seq", "1000"),
        ("agent_session_start_source", "startup"),
    ]);
    // Nor the typed, display-only half of the claim (ARC-113).
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.telemetry = Some(crate::mux::hooks::StoredTelemetry {
        sampled_at_unix_ms: 1,
        canonical_b64: "e30=".to_string(),
    });
    pane.seq_by_source.insert("par-mux:pi".to_string(), 1000);
    (tree, pane_id)
}

/// Capture `tree` through an ALIVE process table: the pane's child gets a
/// shell entry plus a descendant whose argv matches the pane's CLAIMED
/// agent — the positive-control table for capture-side agent tests (the
/// resurrect gate under test drops provably dead claims).
pub(super) fn capture_with_alive_agent(
    tree: &MuxTree,
    pane_id: PaneId,
) -> super::format::PersistState {
    let child = tree
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child");
    let claimed = tree
        .pane(pane_id)
        .unwrap()
        .metadata()
        .get("agent")
        .cloned()
        .unwrap_or_else(|| "pi".to_string());
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[
        (child as i32, 1, Some(vec!["bash".to_string()])),
        (child as i32 + 100_007, child as i32, Some(vec![claimed])),
    ]);
    tree.collect_persist_capture()
        .capture_with_table(Some(table))
}

/// Paul's 2026-10-31 report: the restart resumed agents that had already
/// exited. A hook claim the process table proves dead (`pi` absent from the
/// pane's tree; the child runs a bare shell) must not ride the save — the
/// claim drops, so restore respawns the pane's plain start command instead
/// of resurrecting a finished session.
#[test]
#[cfg(unix)]
fn a_claim_whose_agent_is_provably_dead_does_not_persist_for_resume() {
    let (tree, pane_id) = tree_with_agent_pane();
    let child = tree
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child");
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[(
        child as i32,
        1,
        Some(vec!["bash".to_string()]),
    )]);
    let state = tree
        .collect_persist_capture()
        .capture_with_table(Some(table));
    let pane = &state.sessions[0].windows[0].panes[0];
    assert!(
        pane.agent_session.is_none(),
        "a provably dead agent's claim must not ride the save"
    );
}

/// The gate must not bite a live agent: the claimed agent IS in the pane's
/// tree, so the claim rides the save.
#[test]
#[cfg(unix)]
fn a_claim_with_a_live_agent_still_persists_for_resume() {
    let (tree, pane_id) = tree_with_agent_pane();
    let state = capture_with_alive_agent(&tree, pane_id);
    let pane = &state.sessions[0].windows[0].panes[0];
    assert!(
        pane.agent_session.is_some(),
        "an alive agent's claim rides the save"
    );
}

/// Neither direction may guess when the probe cannot decide: no table
/// (Windows) keeps the claim — the resume stays best-effort exactly as
/// before the gate.
#[test]
#[cfg(unix)]
fn a_claim_under_no_process_table_keeps_the_resume_path() {
    let (tree, _pane_id) = tree_with_agent_pane();
    let state = tree.collect_persist_capture().capture_with_table(None);
    let pane = &state.sessions[0].windows[0].panes[0];
    assert!(
        pane.agent_session.is_some(),
        "an unprovable claim keeps the resume path"
    );
}
/// The resume spawn re-lands in the pane's persisted cwd: the agent's
/// invocation (claude resolves transcripts per cwd) must run where the
/// session lived, not in the daemon's start directory. Unix only: the
/// persisted cwd is seeded through a `/`-rooted OSC 7 URL.
#[test]
#[cfg(unix)]
fn a_resume_invocation_spawns_in_the_persisted_cwd() {
    let (tree, pane_id) = tree_with_agent_pane();
    let dir = tempfile::tempdir().unwrap();
    let reported = dir.path().join("repo");
    std::fs::create_dir(&reported).unwrap();
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(format!("\x1b]7;file://localhost{}\x1b\\", reported.display()).as_bytes());
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = crate::mux::pane::test_support::ContextRecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let spawn = factory.spawn_of(pane_id);
    assert_eq!(
        spawn.cwd.as_deref(),
        Some(reported.as_path()),
        "the resume spawn carries the persisted cwd"
    );
    assert!(
        restored.pane(pane_id).is_some()
            && state.sessions[0].windows[0].panes[0]
                .agent_session
                .is_some(),
        "positive control: this pane restored through the resume path"
    );
}

/// The 01a1a765 residual of the resurrect report: a claim whose STAMPED
/// agent pid is provably gone from the pane's tree must not ride the save
/// even when another same-label agent is alive in the pane — label
/// liveness alone resurrects a dead session when the replacement agent's
/// reports were refused by the nested-agent guard (hook v5 stamps the
/// reporting agent's pid; the daemon validates the stamp against the
/// pane's tree at report time).
#[test]
#[cfg(unix)]
fn a_claim_whose_stamped_agent_pid_is_gone_does_not_persist_for_resume() {
    let (mut tree, pane_id) = tree_with_agent_pane();
    let child = tree
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child");
    // The stamp: the agent pid the session report recorded, pointing at a
    // process that is NOT in the pane's tree (it exited), while a
    // DIFFERENT same-label process lives in the tree (a replacement
    // agent the nested-agent guard refuses to re-key to).
    tree.pane_mut(pane_id)
        .unwrap()
        .set_metadata("agent_pid", &(child as i32 + 200_009).to_string());
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[
        (child as i32, 1, Some(vec!["bash".to_string()])),
        (
            child as i32 + 100_007,
            child as i32,
            Some(vec![tree
                .pane(pane_id)
                .unwrap()
                .metadata()
                .get("agent")
                .cloned()
                .unwrap_or_else(|| "pi".to_string())]),
        ),
    ]);
    let state = tree
        .collect_persist_capture()
        .capture_with_table(Some(table));
    let pane = &state.sessions[0].windows[0].panes[0];
    assert!(
        pane.agent_session.is_none(),
        "a claim whose stamped agent pid is gone must not ride the save, even with a same-label agent alive in the pane"
    );
}

/// The stamp must not bite the agent it names: the claimed pid IS in the
/// pane's tree, so the claim rides the save exactly as before.
#[test]
#[cfg(unix)]
fn a_claim_whose_stamped_agent_pid_is_alive_persists_for_resume() {
    let (mut tree, pane_id) = tree_with_agent_pane();
    let child = tree
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child");
    let claimed_pid = child as i32 + 100_007;
    tree.pane_mut(pane_id)
        .unwrap()
        .set_metadata("agent_pid", &claimed_pid.to_string());
    let state = capture_with_alive_agent(&tree, pane_id);
    let pane = &state.sessions[0].windows[0].panes[0];
    let agent = pane.agent_session.as_ref().expect("claim rides the save");
    assert_eq!(agent.agent_pid, Some(claimed_pid), "the stamp persists");
}

/// An unstamped claim (a v4 hook's report, an older save) keeps the
/// label-liveness verdict — best-effort exactly as before the stamp.
#[test]
#[cfg(unix)]
fn an_unstamped_claim_keeps_the_label_liveness_verdict() {
    let (tree, pane_id) = tree_with_agent_pane();
    let state = capture_with_alive_agent(&tree, pane_id);
    let pane = &state.sessions[0].windows[0].panes[0];
    let agent = pane.agent_session.as_ref().expect("claim rides the save");
    assert_eq!(agent.agent_pid, None, "no stamp on a v4-era claim");
}

/// Paul's 2026-11-04 report: the daemon still restored claude sessions
/// that had exited for days. A pre-fix restore persisted its GENERATED
/// resume wrapper as the pane's spawn_command, so once the claim was gone
/// (agent exited; release/gate cleared it) every later fallback respawn
/// re-ran the wrapper's frozen `--resume <dead-id>` verbatim. The wrapper
/// must never execute again: the pane restores as a plain shell (card
/// 01a1a75c).
#[test]
#[cfg(unix)]
fn a_stale_resume_wrapper_spawn_command_does_not_resurrect() {
    let (tree, pane_id) = tree_with_agent_pane();
    let mut state = tree.to_persist_state();
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.agent_session = None;
    pane.spawn_command = Some(crate::mux::agent_resume::render_surviving(&[
        "claude".to_string(),
        "--resume".to_string(),
        "dead-session-id".to_string(),
    ]));
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let command = factory.command_for(pane_id);
    assert!(
        !command
            .as_deref()
            .unwrap_or_default()
            .contains("dead-session-id"),
        "no fallback respawn may re-run the stale wrapper's --resume id (got {command:?})"
    );
    assert_eq!(
        restored.pane(pane_id).unwrap().spawn_command(),
        None,
        "the wrapper must not survive as the pane's respawn default"
    );
    // And it must not ride the NEXT save either: the healed state carries
    // no wrapper for any later restore.
    let re_saved = restored.to_persist_state();
    assert!(
        !re_saved.sessions[0].windows[0].panes[0]
            .spawn_command
            .as_deref()
            .unwrap_or_default()
            .contains("dead-session-id"),
        "the healed save must not re-persist the wrapper"
    );
}

/// The forward half of card 01a1a75c: a restore that DOES resume an agent
/// spawns the generated wrapper as the pane's process, but the pane's
/// respawn default stays its PERSISTED start command — never the wrapper,
/// whose --resume id is frozen at restore time.
#[test]
#[cfg(unix)]
fn a_resume_restore_keeps_the_persisted_spawn_command_not_the_wrapper() {
    let (tree, pane_id) = tree_with_agent_pane();
    let mut state = capture_with_alive_agent(&tree, pane_id);
    state.sessions[0].windows[0].panes[0].spawn_command = Some("make watch".to_string());
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    // Positive control: this pane restored through the resume path (the
    // factory received an invocation carrying the session identity).
    assert!(
        factory
            .command_for(pane_id)
            .is_some_and(|cmd| cmd.contains("pi-session")),
        "positive control: the pane restored through the resume path"
    );
    assert_eq!(
        restored.pane(pane_id).unwrap().spawn_command(),
        Some("make watch"),
        "the generated wrapper must not become the pane's spawn_command"
    );
    let re_saved = restored.to_persist_state();
    assert_eq!(
        re_saved.sessions[0].windows[0].panes[0].spawn_command,
        Some("make watch".to_string()),
        "the next save persists the original start command, not the wrapper"
    );
}

/// A released pane restores through its ORIGINAL command, not the
/// resume invocation: the release cleared the session identity, so
/// persistence has nothing to resume and Phase 3 behavior resumes.
#[test]
fn a_released_pane_restores_through_the_original_command() {
    let (tree, pane_id) = tree_with_agent_pane();
    let tree = std::sync::Arc::new(parking_lot::Mutex::new(tree));
    let release = format!(
        r#"{{"id":"t-9","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"pi","seq":2000,"source":"par-mux:test"}}}}"#
    );
    let (reply, _) = crate::mux::hooks::handle_report(&release, &tree);
    assert!(reply.contains(r#""result":"ok""#), "released: {reply}");
    let tree = std::sync::Arc::into_inner(tree)
        .expect("the test holds the only reference")
        .into_inner();

    let state = tree.to_persist_state();
    assert!(
        state.sessions[0].windows[0].panes[0]
            .agent_session
            .is_none(),
        "the release cleared what the resume path needs"
    );

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.command_for(pane_id),
        None,
        "the pane respawns its original command (the default shell), not a resume"
    );
    assert!(restored.pane(pane_id).is_some());
}

#[test]
fn agent_session_identity_round_trips() {
    let (original, pane_id) = tree_with_agent_pane();
    let state = capture_with_alive_agent(&original, pane_id);
    let persisted = state.sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("the agent pane carries its identity");
    assert_eq!(
        persisted,
        &PersistAgentSession {
            agent: "pi".to_string(),
            session_id: Some("s-1".to_string()),
            session_path: Some("/tmp/pi-session.jsonl".to_string()),
            source: Some("par-mux:pi".to_string()),
            resume_argv: Some(r#"["pi","--session","/tmp/pi-session.jsonl"]"#.to_string()),
            agent_pid: None,
            superseded: false,
            agent_cwd: None,
            state: Some("working".to_string()),
            state_source: Some("hook".to_string()),
            message: None,
            env: None,
        },
        "capture reads identity plus the last-known state"
    );

    // Restore writes the identity back as metadata, so a re-capture of
    // the restored tree holds the same identity — the format round-trip.
    // The recording factory keeps the real pi CLI out of the test while
    // proving what restore actually spawned (task 6.3): the reported
    // invocation, verbatim.
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    {
        let pane = restored.pane(pane_id).expect("restored pane");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("working"),
            "the restored pane is on the roster before its agent's next report"
        );
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("hook"),
            "the restored claim keeps its hook authority"
        );
    }
    let expected = if cfg!(windows) {
        // The POSIX surviving tail cannot cross cmd.exe; on Windows the
        // recorded spawn is the bare invocation (the real argv path is
        // covered by a_windows_resume_receives_the_exact_arguments).
        "'pi' '--session' '/tmp/pi-session.jsonl'".to_string()
    } else {
        format!("'pi' '--session' '/tmp/pi-session.jsonl'{SURVIVING_TAIL}")
    };
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some(expected.as_str()),
        "restore spawns the hook-reported invocation, not the original command"
    );
    let recaptured = capture_with_alive_agent(&restored, pane_id);
    assert_eq!(
        recaptured.sessions[0].windows[0].panes[0].agent_session,
        state.sessions[0].windows[0].panes[0].agent_session,
        "identity survives tree -> format -> tree -> format"
    );

    // The restored pane holds the identity and the last-known state
    // (the roster survives the restart), but none of the process-local
    // bookkeeping.
    let pane = restored.pane(pane_id).unwrap();
    assert_eq!(pane.metadata().get("agent").map(String::as_str), Some("pi"));
    assert!(
        !pane.metadata().contains_key("agent_seq"),
        "the restarted agent's first report is never stale"
    );
    assert!(
        !pane.metadata().contains_key("agent_session_start_source"),
        "start source describes the PREVIOUS process's start — stale after a restart"
    );
    assert!(
        pane.telemetry.is_none(),
        "telemetry is display-only and ephemeral — a restored pane serves absent, never a stale sample"
    );
    assert!(
        pane.seq_by_source.is_empty(),
        "sequence stamps are volatile — the restarted agent's first report is never stale"
    );
}

/// The captured agent env rides a restore: the resumed pane spawns with
/// the snapshot as its env base, explicit session env entries override it,
/// and the stale-for-spawn keys (a hand-edited file's socket endpoint, the
/// old terminal dimensions) never reach the spawn. The restored pane also
/// carries the env as its agent-env cache seed, so the next save retains
/// it even if the relaunched process cannot be read yet.
#[test]
fn restored_agent_pane_spawns_with_captured_env_under_session_overrides() {
    use std::collections::BTreeMap;
    let (mut original, pane_id) = tree_with_agent_pane();
    let session_id = original
        .sessions()
        .first()
        .copied()
        .expect("the agent tree has a session");
    original
        .set_session_env(session_id, "AGENT_TEST_VAR", Some("session-wins"))
        .expect("set-environment works");
    let mut state = capture_with_alive_agent(&original, pane_id);
    {
        let persisted = state.sessions[0].windows[0].panes[0]
            .agent_session
            .as_mut()
            .expect("the agent pane carries its identity");
        let mut env = BTreeMap::new();
        env.insert("AGENT_TEST_VAR".to_string(), "snapshot".to_string());
        env.insert("AGENT_TEST_ONLY".to_string(), "from-agent".to_string());
        env.insert(
            "PAR_MUX_SOCKET".to_string(),
            "/tmp/old-daemon.sock".to_string(),
        );
        env.insert("COLUMNS".to_string(), "999".to_string());
        persisted.env = Some(env);
    }
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let env = factory.env_for(pane_id).expect("the spawn carried an env");
    assert_eq!(
        env.get("AGENT_TEST_VAR").map(String::as_str),
        Some("session-wins"),
        "an explicit session env entry overrides the snapshot"
    );
    assert_eq!(
        env.get("AGENT_TEST_ONLY").map(String::as_str),
        Some("from-agent"),
        "the snapshot values the session does not set ride through"
    );
    assert!(
        !env.contains_key("PAR_MUX_SOCKET"),
        "the previous daemon's socket endpoint must not reach the spawn"
    );
    assert!(
        !env.contains_key("COLUMNS"),
        "stale terminal dimensions must not reach the spawn"
    );
    let pane = restored.pane(pane_id).expect("restored pane");
    let seeded = pane.agent_env_snapshot().expect("the env was seeded");
    assert_eq!(
        seeded.env.get("AGENT_TEST_ONLY").map(String::as_str),
        Some("from-agent"),
        "the restored pane caches the snapshot for the next save's retention"
    );
    assert_eq!(
        seeded.session.as_deref(),
        Some("s-1"),
        "the cache is keyed to the session identity (id, else path)"
    );
}

/// Build one captured state whose agent pane carries a token-shaped env
/// and whose session carries one too — the exact shape the sidecar split
/// exists for (card 01a1fa94a26c).
fn state_with_secret_envs(original: &mut MuxTree, pane_id: PaneId) -> PersistState {
    let session_id = original
        .sessions()
        .first()
        .copied()
        .expect("the agent tree has a session");
    original
        .set_session_env(
            session_id,
            "PD_RTDB_TOKEN_SESSION",
            Some("sess-tok-0123456789abcdef"),
        )
        .expect("set-environment works");
    let mut state = capture_with_alive_agent(original, pane_id);
    let persisted = state.sessions[0].windows[0].panes[0]
        .agent_session
        .as_mut()
        .expect("the agent pane carries its identity");
    let mut env = std::collections::BTreeMap::new();
    env.insert(
        "PD_RTDB_TOKEN_DIRECTOR".to_string(),
        "agent-tok-0123456789abcdef".to_string(),
    );
    env.insert("PLAIN_KEY".to_string(), "not-a-secret".to_string());
    persisted.env = Some(env);
    state
}

/// Criterion 1 (card 01a1fa94a26c): a freshly-written state file carries
/// no env at all — neither the session map nor the pane agent-env capture,
/// so no plaintext token can ride the one JSON every downstream reader
/// parses. The sidecar store beside the file holds both maps instead.
#[test]
fn a_fresh_state_file_carries_no_env_and_no_tokens() {
    let (mut original, pane_id) = tree_with_agent_pane();
    let state = state_with_secret_envs(&mut original, pane_id);
    let (dir, target) = temp_target("env-split");
    write_state(&state, &target).expect("the save lands");
    let text = fs::read_to_string(&target).unwrap();
    assert!(
        !text.contains("PD_RTDB_TOKEN"),
        "no token-shaped env KEY rides the state file: {text}"
    );
    assert!(
        !text.contains("tok-0123456789abcdef"),
        "no secret env VALUE rides the state file: {text}"
    );
    assert!(
        !text.contains("\"env\""),
        "no env map rides the state file at all: {text}"
    );

    // The sidecar store beside the file carries both maps.
    let store = dir.path().join("state.env");
    let pane_sidecar = fs::read_to_string(store.join("pane-0.json")).unwrap_or_default();
    assert!(
        pane_sidecar.contains("PD_RTDB_TOKEN_DIRECTOR"),
        "the pane's env landed in its sidecar: {pane_sidecar}"
    );
    let session_sidecar =
        fs::read_to_string(store.join(format!("session-{}.json", state.sessions[0].id)))
            .unwrap_or_default();
    assert!(
        session_sidecar.contains("PD_RTDB_TOKEN_SESSION"),
        "the session's env landed in its sidecar: {session_sidecar}"
    );
}

/// Criterion 2 (card 01a1fa94a26c): the split changes storage, not
/// behavior — a load through `load_or_quarantine` merges the sidecars
/// back, and the restored panes spawn with the same env composition as
/// before (agent snapshot as base, explicit session entries over it).
#[test]
fn sidecar_env_restores_and_spawns_end_to_end() {
    let (mut original, pane_id) = tree_with_agent_pane();
    original
        .set_session_env(
            original.sessions().first().copied().unwrap(),
            "AGENT_SESSION_OVERRIDE",
            Some("session-wins"),
        )
        .expect("set-environment works");
    let state = state_with_secret_envs(&mut original, pane_id);
    let (_dir, target) = temp_target("env-roundtrip");
    write_state(&state, &target).expect("the save lands");

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the saved file must load back");
    };
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&loaded, Box::new(factory.clone())).expect("restore");
    let env = factory.env_for(pane_id).expect("the spawn carried an env");
    assert_eq!(
        env.get("PD_RTDB_TOKEN_DIRECTOR").map(String::as_str),
        Some("agent-tok-0123456789abcdef"),
        "the pane's captured env reached the spawn from its sidecar"
    );
    assert_eq!(
        env.get("PD_RTDB_TOKEN_SESSION").map(String::as_str),
        Some("sess-tok-0123456789abcdef"),
        "the session env reached the spawn from its sidecar"
    );
    assert_eq!(
        env.get("AGENT_SESSION_OVERRIDE").map(String::as_str),
        Some("session-wins"),
        "explicit session entries still override the snapshot"
    );
    assert_eq!(
        env.get("PLAIN_KEY").map(String::as_str),
        Some("not-a-secret"),
        "non-secret snapshot values ride through unchanged"
    );
}

/// A pre-split state file (env embedded inline) still restores with that
/// env — the read side keeps reading the field, so an upgrade externalizes
/// on the next save rather than losing the data.
#[test]
fn inline_env_from_a_pre_split_state_file_still_restores() {
    let (mut original, pane_id) = tree_with_agent_pane();
    let state = state_with_secret_envs(&mut original, pane_id);
    let (_dir, target) = temp_target("env-legacy");
    // Serialize the state AS-IS (inline env), bypassing write_job's split.
    fs::write(&target, serde_json::to_vec(&state).unwrap()).unwrap();

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the legacy file must load");
    };
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&loaded, Box::new(factory.clone())).expect("restore");
    let env = factory.env_for(pane_id).expect("the spawn carried an env");
    assert_eq!(
        env.get("PD_RTDB_TOKEN_DIRECTOR").map(String::as_str),
        Some("agent-tok-0123456789abcdef"),
        "inline env from the old format still reaches the spawn"
    );
}

/// A sidecar whose recorded claim identity does not match the main file's
/// claim is ignored — a stale sidecar from a relabeled pane never leaks
/// another session's env into the spawn.
#[test]
fn a_stale_sidecar_with_a_different_session_identity_is_ignored() {
    let (mut original, pane_id) = tree_with_agent_pane();
    let state = state_with_secret_envs(&mut original, pane_id);
    let (dir, target) = temp_target("env-stale");
    write_state(&state, &target).expect("the save lands");

    // Rewrite the pane sidecar under a DIFFERENT session identity.
    let sidecar = dir.path().join("state.env").join("pane-0.json");
    let mut record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&sidecar).unwrap()).unwrap();
    record["session"] = serde_json::json!("a-different-session");
    fs::write(&sidecar, serde_json::to_string(&record).unwrap()).unwrap();

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the state must load");
    };
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&loaded, Box::new(factory.clone())).expect("restore");
    let env = factory.env_for(pane_id).expect("the spawn carried an env");
    assert!(
        !env.contains_key("PD_RTDB_TOKEN_DIRECTOR"),
        "a sidecar keyed to another session identity must not reach the spawn: {env:?}"
    );
}

/// A save whose capture holds no env for a pane drops that pane's stale
/// sidecar — an unreadable capture must not resurrect an older env on the
/// next load.
#[test]
fn a_save_drops_sidecars_for_panes_that_lost_their_env() {
    let (mut original, pane_id) = tree_with_agent_pane();
    let state = state_with_secret_envs(&mut original, pane_id);
    let (dir, target) = temp_target("env-gc");
    write_state(&state, &target).expect("the save lands");
    let store = dir.path().join("state.env");
    let sidecar = store.join(format!("pane-{}.json", pane_id.0));
    assert!(sidecar.exists(), "the first save landed the sidecar");

    // Re-save the same tree with the env stripped (the capture could not
    // read it): the sidecar must go, not linger as stale state.
    let mut bare = state.clone();
    bare.sessions[0].windows[0].panes[0]
        .agent_session
        .as_mut()
        .unwrap()
        .env = None;
    bare.sessions[0].env.clear();
    write_state(&bare, &target).expect("the save lands");
    assert!(
        !sidecar.exists(),
        "a pane whose capture holds no env keeps no sidecar"
    );
    assert!(
        !store
            .join(format!("session-{}.json", state.sessions[0].id))
            .exists(),
        "a session whose env emptied keeps no sidecar"
    );
}

/// Criterion 1 (card 01a1fa94ce7a): the state file is pane metadata only.
/// No grid bytes ride it — a reader that wants cwd, session identity, or
/// layout parses O(panes) bytes, and each pane's terminal lives in its
/// own content-addressed file beside it, referenced by `grid_rev`.
#[test]
fn the_state_file_is_metadata_only_and_panes_reference_grid_files() {
    let (dir, target) = temp_target("grid-split");
    write_state(&populated_tree().to_persist_state(), &target).expect("the save lands");

    let text = fs::read_to_string(&target).unwrap();
    assert!(
        !text.contains("\"terminal\"") && !text.contains("\"cells\""),
        "the state file carries no grid bytes: {}",
        &text[..text.len().min(400)]
    );
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["format_version"], serde_json::json!(FORMAT_VERSION));
    let panes = &json["sessions"][0]["windows"][0]["panes"];
    assert!(
        panes[0]["grid_rev"].is_string(),
        "every pane record references its grid file"
    );
    assert!(panes[0].get("cwd").is_some() || panes[0]["id"].is_number());

    // The referenced files exist beside the state file and hold the
    // snapshots.
    let store = dir.path().join("state.panes");
    let rev = panes[0]["grid_rev"].as_str().unwrap();
    let grid_file = store.join(format!("pane-0-{rev}.grid.json"));
    let snapshot: par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot =
        serde_json::from_str(&fs::read_to_string(&grid_file).unwrap()).unwrap();
    assert!(
        snapshot.cols > 0,
        "the grid file parses back into a snapshot"
    );
}

#[test]
fn blank_grid_sidecar_is_under_ten_kilobytes() {
    let (dir, target) = temp_target("grid-compact");
    let mut tree = tree();
    tree.new_session("blank", 80, 24).unwrap();
    let mut state = tree.to_persist_state();
    let pane = &mut state.sessions[0].windows[0].panes[0];
    let snapshot = pane.terminal.as_mut().unwrap();
    for grid in [&mut snapshot.grid, &mut snapshot.alt_grid] {
        grid.cells = vec![par_term_emu_core::cell::Cell::default(); 80 * 24];
    }
    write_state(&state, &target).unwrap();
    let sidecar = fs::read_dir(dir.path().join("state.panes"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let size = sidecar.metadata().unwrap().len();
    assert!(size < 10_000, "blank 80x24 sidecar is {size} bytes");
    println!("blank 80x24 sidecar is {size} bytes");
}

#[test]
fn compact_and_legacy_grid_sidecars_restore_the_same_cells() {
    use par_term_emu_core::cell::Cell;

    let (dir, target) = temp_target("grid-compact-compat");
    let mut tree = tree();
    tree.new_session("compat", 80, 24).unwrap();
    let mut state = tree.to_persist_state();
    let snapshot = state.sessions[0].windows[0].panes[0]
        .terminal
        .as_mut()
        .unwrap();
    snapshot.grid.cells = vec![Cell::default(); 80 * 24];
    snapshot.alt_grid.cells = vec![Cell::default(); 80 * 24];
    snapshot.grid.cells[83] = Cell::new('X');
    snapshot.alt_grid.cells[99] = Cell::new('Y');
    let legacy_bytes = serde_json::to_vec(snapshot).unwrap();
    write_state(&state, &target).unwrap();
    let path = fs::read_dir(dir.path().join("state.panes"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let load = || {
        let Loaded::State(loaded) = load_or_quarantine(&target) else {
            panic!("state should load")
        };
        let mut snapshot = loaded.sessions[0].windows[0].panes[0]
            .terminal
            .clone()
            .unwrap();
        super::format::clamp_restored_grid_dims(&mut snapshot);
        snapshot
    };
    let compact = load();
    fs::write(path, legacy_bytes).unwrap();
    let legacy = load();
    assert_eq!(compact.grid.cells, legacy.grid.cells);
    assert_eq!(compact.alt_grid.cells, legacy.alt_grid.cells);
    assert_eq!(compact.grid.cells.len(), 80 * 24);
    assert_eq!(compact.alt_grid.cells.len(), 80 * 24);
    assert_eq!(compact.grid.cells[83].c(), 'X');
    assert_eq!(compact.alt_grid.cells[99].c(), 'Y');
}

/// Criterion 2 (card 01a1fa94ce7a): a save rewrites only the panes whose
/// content changed. The grid revision is content-addressed (the snapshot
/// cache's validity key), so an unchanged pane's revision file already
/// exists and is skipped by name; a changed pane lands a new revision and
/// the unreferenced old one is collected.
#[test]
fn a_save_rewrites_only_the_changed_panes_grid() {
    let (dir, target) = temp_target("grid-write-amp");
    let mut state = populated_tree().to_persist_state();
    let set_rev = |state: &mut PersistState, pane: usize, rev: &str| {
        state.sessions[0].windows[0].panes[pane].grid_rev = Some(rev.to_string());
    };
    set_rev(&mut state, 0, "nonce-1x80x24");
    set_rev(&mut state, 1, "nonce-9x80x24");
    write_state(&state, &target).expect("the first save");

    let store = dir.path().join("state.panes");
    let unchanged = store.join("pane-1-nonce-9x80x24.grid.json");
    let unchanged_before = fs::metadata(&unchanged).unwrap().modified().unwrap();

    // Pane 0's content changed (new revision); pane 1 did not.
    let mut second = state.clone();
    set_rev(&mut second, 0, "nonce-2x80x24");
    write_state(&second, &target).expect("the second save");

    assert!(
        store.join("pane-0-nonce-2x80x24.grid.json").exists(),
        "the changed pane's new revision landed"
    );
    let unchanged_after = fs::metadata(&unchanged).unwrap().modified().unwrap();
    assert_eq!(
        unchanged_before, unchanged_after,
        "the unchanged pane's grid file was not rewritten"
    );
}

/// Criterion 3 (card 01a1fa94ce7a): a v3 state file (terminals inline,
/// no grid_rev) loads and restores its screens — the v4 bump is a
/// migration-on-read, not a quarantine.
#[test]
fn a_v3_state_file_with_inline_terminals_loads_and_restores() {
    let (tree, pane_id) = tree_with_agent_pane();
    let mut state = tree.to_persist_state();
    state.format_version = FORMAT_VERSION - 1;
    for session in &mut state.sessions {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                pane.grid_rev = None;
                pane.terminal = pane.terminal.clone().or_else(|| {
                    Some(
                        tree.pane(pane_id)
                            .unwrap()
                            .terminal()
                            .read()
                            .capture_snapshot(),
                    )
                });
            }
        }
    }
    let (_dir, target) = temp_target("grid-v3-migration");
    fs::write(&target, serde_json::to_vec(&state).unwrap()).unwrap();

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the v3 file must load, not quarantine");
    };
    let restored = MuxTree::from_persist_state(&loaded, Box::new(ShellPaneFactory::default()))
        .expect("the v3 tree rebuilds");
    assert!(restored.pane(pane_id).is_some(), "the pane restored");
    assert!(
        loaded.sessions[0].windows[0].panes[0].terminal.is_some(),
        "the inline terminal was used, no grid files needed"
    );
}

/// A pane whose grid file is missing at load (deleted, or a GC race
/// against a hand-copied state) restores its structure and process
/// without the saved screen — a degraded pane, never a failed boot.
#[test]
fn a_missing_grid_file_restores_the_pane_without_its_screen() {
    let (dir, target) = temp_target("grid-missing");
    let state = populated_tree().to_persist_state();
    write_state(&state, &target).expect("the save");
    let store = dir.path().join("state.panes");
    let victim = fs::read_dir(&store)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("pane-0-"))
        })
        .expect("pane 0's grid file");
    fs::remove_file(victim.path()).unwrap();

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the state must load");
    };
    assert!(
        loaded.sessions[0].windows[0].panes[0].terminal.is_none(),
        "the pane's terminal is absent, not fatal"
    );
    let restored = MuxTree::from_persist_state(&loaded, Box::new(ShellPaneFactory::default()))
        .expect("a missing grid degrades, never blocks the boot");
    assert!(!restored.sessions().is_empty(), "the tree rebuilt");
}

/// A grid file no recovery tier references is collected: a pane that
/// moved to a new revision leaves its old file behind while the history
/// snapshot that captured it is still within its keep window (the tier's
/// whole job), and is collected on the first save after that tier no
/// longer names it.
#[test]
fn unreferenced_grid_files_are_gcd() {
    let (dir, target) = temp_target("grid-gc");
    let mut state = populated_tree().to_persist_state();
    state.sessions[0].windows[0].panes[0].grid_rev = Some("nonce-1x80x24".to_string());
    write_state(&state, &target).expect("the first save");
    let stale = dir
        .path()
        .join("state.panes")
        .join("pane-0-nonce-1x80x24.grid.json");
    assert!(stale.exists());

    let mut second = state.clone();
    second.sessions[0].windows[0].panes[0].grid_rev = Some("nonce-2x80x24".to_string());
    write_state(&second, &target).expect("the second save");
    // The first save's history snapshot (written within its keep window)
    // still names the old revision — the tier keeps it, deliberately.
    assert!(
        stale.exists(),
        "a revision a kept snapshot references survives the GC pass"
    );

    // Age the tier out; the next save collects what nothing names.
    for snapshot in kept_snapshots(&target) {
        fs::remove_file(snapshot).unwrap();
    }
    write_state(&second, &target).expect("the third save");
    assert!(
        !stale.exists(),
        "the superseded revision was collected once no tier referenced it"
    );
}

/// The save's env read is best-effort with retention: a claimed pane whose
/// agent process cannot be matched (here: the pane child is a plain sleep,
/// no agent process in its tree) persists its cached last-known env when
/// the cache was read under the SAME session identity, and nothing when
/// the cache belongs to a different session.
#[test]
fn agent_env_capture_retains_last_known_env_under_the_same_identity() {
    use std::collections::BTreeMap;
    let (mut tree, pane_id) = tree_with_agent_pane();
    let mut env = BTreeMap::new();
    env.insert("AGENT_TEST_ONLY".to_string(), "retained".to_string());
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.set_agent_env_snapshot(crate::mux::pane::AgentEnvSnapshot {
        agent: "pi".to_string(),
        env: env.clone(),
        session: Some("s-1".to_string()),
    });
    let retained = capture_with_alive_agent(&tree, pane_id).sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("claimed")
        .env
        .clone()
        .expect("the last-known env is retained, not dropped");
    assert_eq!(
        retained.get("AGENT_TEST_ONLY").map(String::as_str),
        Some("retained")
    );

    // A cache captured under a DIFFERENT session identity never transfers.
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.set_agent_env_snapshot(crate::mux::pane::AgentEnvSnapshot {
        agent: "pi".to_string(),
        env,
        session: Some("other-session".to_string()),
    });
    let dropped = capture_with_alive_agent(&tree, pane_id).sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("claimed")
        .env
        .clone();
    assert_eq!(dropped, None, "another session's env is not inherited");
}

/// The classifier behind the scrape-tier restore door (its unit
/// cases): a bare, PATH'd, Windows-wrapped, or case-mismatched agent
/// invocation classifies; a shell, an editor editing `claude.md`, a
/// quoted nested command, and no command at all do not.
#[test]
fn agent_of_invocation_names_the_bundled_agents_by_first_token() {
    let engine = crate::mux::scrape::ScrapeEngine::bundled();
    for kind in [
        "claude", "codex", "grok", "muse", "droid", "copilot", "cursor", "kimi", "qwen",
    ] {
        assert_eq!(
            agent_of_invocation(&engine, Some(kind)),
            Some(kind.to_string()),
            "a bare `{kind}` invocation classifies"
        );
    }
    assert_eq!(
        agent_of_invocation(&engine, Some("/usr/local/bin/claude")),
        Some("claude".to_string()),
        "a PATH'd invocation classifies by basename"
    );
    assert_eq!(
        agent_of_invocation(&engine, Some("claude.exe --resume x")),
        Some("claude".to_string()),
        "the Windows wrapper suffix strips before the lookup"
    );
    assert_eq!(
        agent_of_invocation(&engine, Some("Claude")),
        Some("claude".to_string()),
        "the lookup is case-insensitive"
    );
    for invocation in [
        Some("bash"),
        Some("vim claude.md"),
        Some("sh -c 'claude'"),
        Some(""),
        None,
    ] {
        assert_eq!(
            agent_of_invocation(&engine, invocation),
            None,
            "{invocation:?} must not classify"
        );
    }
}

/// A scrape-tier claim saves no identity, so the round trip must still
/// bring the LABEL back: restore re-derives the agent kind from the
/// pane's respawn command under the adopt-pane gate, and the 1s tick
/// rewrites the scraped state from there.
#[test]
fn an_adopted_pane_relabels_from_its_spawn_command_at_restore() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_state", "blocked"),
        ("agent_state_source", "scrape"),
    ]);
    let mut state = tree.to_persist_state();
    let pane_state = &mut state.sessions[0].windows[0].panes[0];
    pane_state.spawn_command = Some("/opt/homebrew/bin/claude".to_string());
    assert!(
        pane_state.agent_session.is_none(),
        "control: a scrape claim saves no identity, so nothing else can restore the label"
    );

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let pane = restored.pane(pane_id).expect("restored pane");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("claude"),
        "restore re-derives the label from the spawn command"
    );
    assert!(
        !pane.metadata().contains_key("agent_state"),
        "the label is restored WITHOUT state — the 1s tick rewrites it"
    );
}

/// The gate is real: a shell invocation stays unlabeled, so a plain
/// shell pane restored after a restart is exactly as absent from the
/// roster as it was before this door existed.
#[test]
fn a_shell_invocation_stays_unlabeled_at_restore() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_state", "blocked"),
        ("agent_state_source", "scrape"),
    ]);
    let mut state = tree.to_persist_state();
    state.sessions[0].windows[0].panes[0].spawn_command = Some("bash -l".to_string());

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert!(
        restored
            .pane(pane_id)
            .expect("restored pane")
            .metadata()
            .get("agent")
            .is_none(),
        "a shell invocation never re-derives an agent label"
    );
}

/// ARC-113c: a PRE-CHANGE state file still loads. The on-disk identity
/// shape is unchanged by the typed claim — the fixture hand-writes the
/// legacy `agent_session` block (argv as a verbatim JSON string,
/// nothing state-shaped) into an otherwise captured state, and the
/// restored pane's claim reads back through the typed view.
#[test]
fn a_pre_change_agent_identity_json_loads_and_reads_typed() {
    let (original, pane_id) = tree_with_agent_pane();
    let mut value = serde_json::to_value(original.to_persist_state()).unwrap();
    value["sessions"][0]["windows"][0]["panes"][0]["agent_session"] = serde_json::json!({
        "agent": "pi",
        "session_id": "s-1",
        "session_path": "/tmp/pi-session.jsonl",
        "source": "par-mux:pi",
        "resume_argv": r#"["pi","--session","/tmp/pi-session.jsonl"]"#
    });
    let json = serde_json::to_string(&value).unwrap();
    assert!(
        json.contains(r#""resume_argv":"[\"pi\",\"--session\",\"/tmp/pi-session.jsonl\"]""#),
        "the on-disk shape must keep argv a JSON string, not an array: {json}"
    );

    let state: PersistState = serde_json::from_str(&json).unwrap();
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let pane = restored.pane(pane_id).unwrap();
    assert_eq!(pane.metadata().get("agent").map(String::as_str), Some("pi"));
    assert_eq!(
        pane.metadata().get("agent_session_id").map(String::as_str),
        Some("s-1")
    );
    assert_eq!(
        pane.metadata()
            .get("agent_session_path")
            .map(String::as_str),
        Some("/tmp/pi-session.jsonl")
    );
    assert_eq!(
        pane.metadata().get("agent_source").map(String::as_str),
        Some("par-mux:pi")
    );
    assert_eq!(
        pane.metadata().get("agent_resume_argv").map(String::as_str),
        Some(r#"["pi","--session","/tmp/pi-session.jsonl"]"#),
        "a valid argv lands byte-identical, not normalized"
    );

    let claim = pane.agent_claim().expect("restored identity is a claim");
    assert_eq!(claim.agent, "pi");
    assert_eq!(claim.session_id.as_deref(), Some("s-1"));
    assert_eq!(claim.session_path.as_deref(), Some("/tmp/pi-session.jsonl"));
    assert_eq!(claim.source.as_deref(), Some("par-mux:pi"));
    assert_eq!(
        claim.resume_argv.as_deref(),
        Some(
            &[
                "pi".to_string(),
                "--session".to_string(),
                "/tmp/pi-session.jsonl".to_string()
            ][..]
        )
    );
    assert_eq!(
        claim.state, None,
        "the old file carries nothing state-shaped"
    );
    assert_eq!(claim.seq, None);
    assert_eq!(claim.session_start_source, None);
}

/// The pi/omp shape on the wire today: path-only identity plus the
/// reported invocation, no session id at all.
#[test]
fn pi_shaped_path_only_identity_round_trips() {
    let mut tree = tree();
    let session = tree.new_session("agents", 80, 24).unwrap();
    let pane_id = tree
        .session(session)
        .unwrap()
        .windows
        .iter()
        .filter_map(|window| tree.window(*window))
        .flat_map(|window| window.panes())
        .next()
        .unwrap();
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.set_metadata("agent", "omp");
    pane.set_metadata("agent_session_path", "/tmp/omp-session.jsonl");
    pane.set_metadata(
        "agent_resume_argv",
        r#"["omp","--resume=/tmp/omp-session.jsonl"]"#,
    );

    let state = capture_with_alive_agent(&tree, pane_id);
    assert_eq!(
        state.sessions[0].windows[0].panes[0].agent_session,
        Some(PersistAgentSession {
            agent: "omp".to_string(),
            session_id: None,
            session_path: Some("/tmp/omp-session.jsonl".to_string()),
            source: None,
            resume_argv: Some(r#"["omp","--resume=/tmp/omp-session.jsonl"]"#.to_string()),
            agent_pid: None,
            superseded: false,
            agent_cwd: None,
            state: None,
            state_source: None,
            message: None,
            env: None,
        }),
        "a path-only ref is identity enough — the id-OR-path wire contract"
    );

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert!(
        restored
            .pane(pane_id)
            .unwrap()
            .metadata()
            .contains_key("agent_resume_argv"),
        "the override 6.2 reads survives the restart"
    );
    let expected = if cfg!(windows) {
        "'omp' '--resume=/tmp/omp-session.jsonl'".to_string()
    } else {
        format!("'omp' '--resume=/tmp/omp-session.jsonl'{SURVIVING_TAIL}")
    };
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some(expected.as_str()),
        "restore spawns the reported invocation for the path-only shape too"
    );
}

/// Task 6.3: an agent with NO reported invocation gets the table's argv
/// through the same restore chain.
#[test]
fn restore_spawns_a_table_resume_for_an_agent_without_a_reported_invocation() {
    let (original, pane_id) =
        tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "abc-123")]);
    let state = capture_with_alive_agent(&original, pane_id);
    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    let expected = if cfg!(windows) {
        "'claude' '--resume' 'abc-123'".to_string()
    } else {
        format!("'claude' '--resume' 'abc-123'{SURVIVING_TAIL}")
    };
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some(expected.as_str()),
        "the table builds the invocation when nothing was reported"
    );
    assert_eq!(
        restored
            .pane(pane_id)
            .unwrap()
            .metadata()
            .get("agent")
            .map(String::as_str),
        Some("claude"),
        "identity still lands as metadata for the next cycle"
    );
}

/// The `[daemon.agent-append]` table rides along on a table-built
/// resume: the restart-resumed agent gets the flags an `agent-start`
/// would have typed, `{name}` falls back to the pane id when no cwd
/// was persisted, and the pinned form keeps the host's config out.
#[test]
fn restore_appends_the_agent_append_words_onto_the_resume_argv() {
    let (original, pane_id) =
        tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "abc-123")]);
    let state = capture_with_alive_agent(&original, pane_id);
    let factory = RecordingFactory::default();
    let table = crate::mux::config::AgentAppend {
        claude: "--continue --dangerously-skip-permissions".into(),
        ..Default::default()
    };
    MuxTree::from_persist_state_with_policy(&state, Box::new(factory.clone()), false, &table, "")
        .unwrap();
    let invocation = "'claude' '--resume' 'abc-123' '--continue' '--dangerously-skip-permissions'";
    let expected = if cfg!(windows) {
        invocation.to_string()
    } else {
        format!("{invocation}{}", SURVIVING_TAIL)
    };
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some(expected.as_str()),
        "the resume argv carries the configured words, deduped and cwd-free"
    );
}

/// Task 6.3 degradation 1: an agent with no table entry and no report
/// falls back to the pane's original spawn command.
#[test]
fn an_agent_with_no_table_entry_and_no_report_falls_back_to_the_original_command() {
    let mut tree = tree();
    let session = tree.new_session("agents", 80, 24).unwrap();
    let main_window = tree.session(session).unwrap().windows[0];
    let first = tree.window(main_window).unwrap().panes()[0];
    let pane_id = tree
        .split_pane(first, SplitDirection::Vertical, 0.25, Some("sleep 60"))
        .unwrap();
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.set_metadata("agent", "kimi");
    pane.set_metadata("agent_session_id", "kimi-arc-1");

    let state = tree.to_persist_state();
    // Real factory: the fallback command is the original sleep, safe to
    // actually spawn.
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_eq!(
        restored.pane(pane_id).unwrap().spawn_command(),
        Some("sleep 60"),
        "no table entry means fresh-spawn behavior, not an error"
    );
}

/// Task 6.3 degradation 2: a session ref the table cannot use (a path
/// for an id-only agent) falls back the same way.
#[test]
fn a_ref_the_table_cannot_use_falls_back_to_the_original_command() {
    let (original, pane_id) =
        tree_with_metadata(&[("agent", "claude"), ("agent_session_path", "/tmp/s.jsonl")]);
    let state = original.to_persist_state();
    let factory = RecordingFactory::default();
    MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.command_for(pane_id),
        None,
        "claude cannot resume from a path — the pane restores as it was"
    );
}

/// Task 6.3 degradation 3: an agent binary that no longer exists. No
/// probe detects the absence at restore time — the invocation spawns
/// anyway, carrying the surviving tail, so the runtime failure lands
/// in the pane (shell error message, fallback shell) and not in the
/// restore chain.
#[test]
fn an_absent_agent_binary_degrades_inside_the_pane_not_the_restore() {
    let (original, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        (
            "agent_resume_argv",
            r#"["par-mux-test-no-such-binary","--resume","s-1"]"#,
        ),
    ]);
    let state = capture_with_alive_agent(&original, pane_id);
    let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restore completes — an absent binary is the pane's problem");
    // The invocation still SPAWNS as generated (the pane below runs the
    // wrapper and degrades inside itself — pinned by
    // a_failed_resume_leaves_a_live_pane_with_its_restored_history), but
    // the generated wrapper is not the pane's RETAINED start command (card
    // 01a1a75c): this pane had no original command, so nothing is.
    assert_eq!(
        restored.pane(pane_id).unwrap().spawn_command(),
        None,
        "no probe swapped in a fallback — the failure is contained in the pane"
    );
}

/// A factory that returns a pane only after its child has printed the failed
/// resume's notice: the order in which a child is quicker than the restore.
#[cfg(unix)]
struct OutputBeforeReturnFactory(ShellPaneFactory);

#[cfg(unix)]
impl OutputBeforeReturnFactory {
    fn wait_for_notice(pane: MuxPane) -> MuxPane {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !history_text(&pane).contains("par-mux: agent resume failed") {
            assert!(
                std::time::Instant::now() < deadline,
                "the child never printed its notice"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        pane
    }
}

#[cfg(unix)]
impl PaneFactory for OutputBeforeReturnFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.0
            .create_pane(id, cols, rows, command, context)
            .map(Self::wait_for_notice)
    }

    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.0
            .create_argv_pane(id, cols, rows, argv, context)
            .map(Self::wait_for_notice)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        self.0.create_dead_pane(id, cols, rows, command, exit_code)
    }
}

/// A pane's scrollback and screen as one string.
#[cfg(unix)]
fn history_text(pane: &MuxPane) -> String {
    let snapshot = pane.terminal().read().capture_snapshot();
    let mut text: String = snapshot
        .grid
        .scrollback_cells
        .iter()
        .map(|c| c.c())
        .collect();
    text.extend(snapshot.grid.cells.iter().map(|c| c.c()));
    text
}

/// What a restored pane's child prints before the restore is finished stays,
/// after the restored history.
#[test]
#[cfg(unix)]
fn output_printed_before_the_restore_returns_is_kept() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        (
            "agent_resume_argv",
            r#"["par-mux-test-no-such-binary","--resume","s-1"]"#,
        ),
    ]);
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"ON-SCREEN-MARK\r\n");
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = OutputBeforeReturnFactory(ShellPaneFactory::default());
    let restored =
        MuxTree::from_persist_state(&state, Box::new(factory)).expect("restore completes");

    let text = history_text(restored.pane(pane_id).unwrap());
    let history = text.find("ON-SCREEN-MARK");
    let notice = text.find("par-mux: agent resume failed");
    assert!(
        history.is_some() && notice.is_some() && history < notice,
        "history then the child's notice: history={history:?} notice={notice:?}"
    );
}

/// The D6.3 promise behind degradation 3: a restored agent pane whose
/// resume invocation exits non-zero must stay ALIVE — the reaper never
/// gets a dead pane, so the restored screen, scrollback, and agent
/// identity survive for a retry or an explicit `kill-pane`. Runs the
/// real spawn path (`sh -c` with the missing binary), unix only.
#[test]
#[cfg(unix)]
fn a_failed_resume_leaves_a_live_pane_with_its_restored_history() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        (
            "agent_resume_argv",
            r#"["par-mux-test-no-such-binary","--resume","s-1"]"#,
        ),
    ]);
    // Markers written straight into the terminal (not through the
    // child): 40 lines of scrollback plus on-screen content that the
    // restore must still carry after the resume fails.
    {
        let terminal = tree.pane(pane_id).unwrap().terminal();
        let mut guard = terminal.write();
        for i in 0..40u16 {
            guard.process(format!("PRE-MARK-{:02}\r\n", i).as_bytes());
        }
        guard.process(b"ON-SCREEN-MARK\r\n");
    }
    let state = capture_with_alive_agent(&tree, pane_id);

    // Restore through the REAL factory: the pane's process is
    // `sh -c '<missing binary> ... || { ...; exec shell }'`. sh fails
    // near-instantly (127); the tail decides whether the pane survives.
    let mut restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restore completes");

    // Give the failed exec far longer than `sh` needs to die, requiring
    // the pane running throughout — pre-fix, poll_running() flips false
    // within the first poll and the daemon-side reaper would have
    // persisted the pane's deletion by now. Poll for the fallback's
    // marker instead of sleeping a fixed span: under a parallel test
    // run's process-spawn load, the printf can take seconds to land
    // (QA-133 measured 20/20 solo passes at the old fixed 3s, and a
    // ~1-in-20 failure only under the parallel `mux::` filter). A
    // marker that never arrives still fails below.
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut text = String::new();
    loop {
        assert!(
            restored.pane_mut(pane_id).unwrap().poll_running(),
            "the pane must survive its failed resume"
        );
        let snapshot = restored
            .pane(pane_id)
            .unwrap()
            .terminal()
            .read()
            .capture_snapshot();
        text.clear();
        text.extend(snapshot.grid.scrollback_cells.iter().map(|c| c.c()));
        text.extend(snapshot.grid.cells.iter().map(|c| c.c()));
        if (text.contains("PRE-MARK-00")
            && text.contains("PRE-MARK-39")
            && text.contains("par-mux: agent resume failed"))
            || std::time::Instant::now() >= deadline
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    // The restored history and the fallback's own trace are both still
    // readable (screen or scrollback — the shell's startup bytes may
    // have scrolled the markers up).
    assert!(
        text.contains("PRE-MARK-00") && text.contains("PRE-MARK-39"),
        "restored scrollback survived the failed resume"
    );
    assert!(
        text.contains("par-mux: agent resume failed"),
        "the fallback announced itself in the pane"
    );

    // The agent identity survives the next persist — only an explicit
    // kill-pane (or kill-window) removes it.
    let recaptured = capture_with_alive_agent(&restored, pane_id);
    let session = recaptured.sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("agent identity survived the failed resume");
    assert_eq!(session.agent, "pi");
    assert_eq!(
        session.resume_argv.as_deref(),
        Some(r#"["par-mux-test-no-such-binary","--resume","s-1"]"#)
    );
}

/// The surviving tail covers the CLEAN exit too (card 01a13d03
/// criterion 1): a restored agent that exits 0 must also leave a live
/// pane — the reaper never sees a dead restored pane; only an explicit
/// `kill-pane` removes it. Runs the real spawn path (`sh -c` with
/// `true` as the whole invocation), unix only.
#[test]
#[cfg(unix)]
fn a_clean_agent_exit_also_leaves_a_live_pane() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        ("agent_resume_argv", r#"["true"]"#),
    ]);
    // Markers written straight into the terminal (not through the
    // child): content the restore must still carry after the agent
    // exits cleanly.
    {
        let terminal = tree.pane(pane_id).unwrap().terminal();
        let mut guard = terminal.write();
        guard.process(b"PRE-MARK\r\n");
    }
    let state = capture_with_alive_agent(&tree, pane_id);

    // Restore through the REAL factory: the pane's process is
    // `sh -c ''true''; { ...; exec shell }`. `true` exits 0 almost
    // immediately; the tail's clean-exit message decides the pass.
    let mut restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restore completes");

    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    let mut text = String::new();
    loop {
        assert!(
            restored.pane_mut(pane_id).unwrap().poll_running(),
            "the pane must survive its agent's clean exit"
        );
        let snapshot = restored
            .pane(pane_id)
            .unwrap()
            .terminal()
            .read()
            .capture_snapshot();
        text.clear();
        text.extend(snapshot.grid.scrollback_cells.iter().map(|c| c.c()));
        text.extend(snapshot.grid.cells.iter().map(|c| c.c()));
        if text.contains("par-mux: agent exited") || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    assert!(
        text.contains("par-mux: agent exited"),
        "the tail announced the clean exit in the pane"
    );
    assert!(
        text.contains("PRE-MARK"),
        "restored scrollback survived the clean exit"
    );

    // The agent identity survives the next persist — only an explicit
    // kill-pane (or kill-window) removes it.
    let recaptured = capture_with_alive_agent(&restored, pane_id);
    let session = recaptured.sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .expect("agent identity survived the clean exit");
    assert_eq!(session.agent, "pi");
    assert_eq!(session.resume_argv.as_deref(), Some(r#"["true"]"#));
}

/// Card 01a0d9b38c98: a Windows restore hands the resume argv to the
/// process verbatim, with no cmd.exe string re-parse in between (the
/// POSIX single-quote rendering made cmd treat `'claude'` as the
/// program name, so every resume failed). The observer is
/// powershell.exe — a PE, so the direct transport — printing each
/// argument between markers; a session path carrying a space, an `&`,
/// and a quote must arrive byte-identical.
#[test]
#[cfg(windows)]
fn a_windows_resume_receives_the_exact_arguments() {
    let script = std::env::temp_dir().join("par-mux-resume-observer.ps1");
    std::fs::write(
        &script,
        "foreach ($a in $args) { Write-Output \"ARG<$a>\" }\r\n",
    )
    .unwrap();
    let tricky = "C:\\my sessions\\s 1 & continue's.txt";
    // Serialize with serde_json — hand-splicing Windows paths into a
    // JSON literal produces invalid \-escapes, which the resume chain
    // would (correctly) reject back to the table.
    let argv = serde_json::to_string(&vec![
        "powershell.exe".to_string(),
        "-NoProfile".to_string(),
        // The default policy on a stock Windows blocks .ps1 files.
        "-ExecutionPolicy".to_string(),
        "Bypass".to_string(),
        "-File".to_string(),
        script.display().to_string(),
        tricky.to_string(),
        "plain".to_string(),
    ])
    .unwrap();
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "pi"),
        ("agent_session_id", "s-1"),
        ("agent_resume_argv", &argv),
    ]);
    let state = tree.to_persist_state();
    let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restore completes");

    // powershell's first start under a fresh ConPTY can take seconds.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    let text = loop {
        let snapshot = restored
            .pane(pane_id)
            .unwrap()
            .terminal()
            .read()
            .capture_snapshot();
        let mut text: String = snapshot
            .grid
            .scrollback_cells
            .iter()
            .map(|c| c.c())
            .collect();
        text.extend(snapshot.grid.cells.iter().map(|c| c.c()));
        if text.contains("ARG<plain>") || std::time::Instant::now() >= deadline {
            break text;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    };
    assert!(
        text.contains(&format!("ARG<{tricky}>")),
        "the tricky argument arrived byte-identical, saw: {text:?}"
    );
    assert!(
        text.contains("ARG<plain>"),
        "every argument arrived, saw: {text:?}"
    );
    let _ = std::fs::remove_file(&script);
}

/// Task 6.3 criterion 3: a non-agent pane restores byte-identically to
/// Phase 3 — same spawn command through the real factory, and the
/// restore invents no agent session.
#[test]
fn non_agent_panes_restore_through_the_unchanged_phase3_path() {
    let original = populated_tree();
    let state = original.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    assert_same_shape(&restored, &original);
    let recaptured = restored.to_persist_state();
    assert!(recaptured
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .flat_map(|window| window.panes.iter())
        .all(|pane| pane.agent_session.is_none()));
}

#[test]
fn panes_without_resumable_identity_serialize_agent_session_none() {
    // A non-agent pane…
    let bare = populated_tree();
    let state = bare.to_persist_state();
    let persisted_panes: Vec<&PersistPane> = state
        .sessions
        .iter()
        .flat_map(|s| s.windows.iter().flat_map(|w| w.panes.iter()))
        .collect();
    assert!(!persisted_panes.is_empty());
    assert!(
        persisted_panes
            .iter()
            .all(|pane| pane.agent_session.is_none()),
        "no metadata, no agent_session"
    );

    // …and a pane hook-claimed for STATE but carrying no session —
    // an agent label alone is nothing the resume path can use.
    let mut tree = tree();
    let session = tree.new_session("agents", 80, 24).unwrap();
    let pane_id = tree
        .session(session)
        .unwrap()
        .windows
        .iter()
        .filter_map(|window| tree.window(*window))
        .flat_map(|window| window.panes())
        .next()
        .unwrap();
    tree.pane_mut(pane_id)
        .unwrap()
        .set_metadata("agent", "kimi");
    let state = tree.to_persist_state();
    assert_eq!(
        state.sessions[0].windows[0].panes[0].agent_session, None,
        "label-only panes carry nothing to resume"
    );
}

/// The version boundary: v3 (the superseded version, terminals inline)
/// RESTORES — the v4 bump is a migration-on-read, not a quarantine —
/// while anything older is refused exactly like an unknown version, a
/// boundary rather than a silent partial read.
#[test]
fn previous_format_version_is_refused() {
    let original = populated_tree();
    let mut state = original.to_persist_state();
    state.format_version = FORMAT_VERSION - 1;
    MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("the superseded v3 restores: migration-on-read, not quarantine");

    state.format_version = FORMAT_VERSION - 2;
    let result = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()));
    assert!(
        matches!(
            result,
            Err(PersistError::UnsupportedVersion { found, supported })
                if found == FORMAT_VERSION - 2 && supported == FORMAT_VERSION
        ),
        "a version older than the superseded one must be refused, not partially read"
    );
}

/// A pane created with the restore-start-command option keeps its start
/// command across a restart even after its agent reported a session —
/// the hook-reported argv and the per-agent table both lose — and the
/// reported session id reaches that command as `PAR_MUX_RESUME_SESSION_ID`
/// so a wrapper can pass `--resume` itself. The identity still rides back,
/// so the roster keeps the pane.
#[test]
fn a_flagged_pane_restores_via_its_start_command_with_the_resume_session_id() {
    let (mut tree, pane_id) =
        tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-9")]);
    tree.pane_mut(pane_id)
        .unwrap()
        .set_restore_start_command(true);
    let mut state = capture_with_alive_agent(&tree, pane_id);
    state.sessions[0].windows[0].panes[0].spawn_command =
        Some("claude-wrapper --model sonnet --plugin-dir /opt/mod".to_string());

    let factory = RecordingFactory::default();
    let restored = MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some("claude-wrapper --model sonnet --plugin-dir /opt/mod"),
        "the start command re-runs with every flag, not the resume shape"
    );
    assert_eq!(
        factory.resume_session_id_for(pane_id).as_deref(),
        Some("s-9"),
        "the hook-reported id reaches the start command as PAR_MUX_RESUME_SESSION_ID"
    );
    let claim = restored
        .pane(pane_id)
        .unwrap()
        .agent_claim()
        .expect("the identity still rides back");
    assert_eq!(
        claim.session_id.as_deref(),
        Some("s-9"),
        "the roster keeps the reported session"
    );
}

/// The default-on continuation prompt: a daemon restart that resumes a
/// claude session passes the configured prompt as the trailing positional,
/// so the resumed session starts working instead of idling at its prompt.
#[test]
fn a_restart_passes_the_continuation_prompt_to_a_resumed_claude() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-9")]);
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = RecordingFactory::default();
    MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        false,
        &crate::mux::config::AgentAppend::default(),
        crate::mux::config::DEFAULT_AGENT_RESUME_PROMPT,
    )
    .unwrap();
    let command = factory.command_for(pane_id).expect("the resume argv");
    assert!(
        command.contains("'--resume' 's-9'"),
        "the session still resumes: {command}"
    );
    assert!(
        command.contains("interrupted by a daemon restart"),
        "the continuation prompt rides the argv: {command}"
    );
}

/// An empty `agent-resume-prompt` disables the injection: the resumed
/// argv is exactly the historical resume shape.
#[test]
fn an_empty_resume_prompt_config_injects_nothing() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-9")]);
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = RecordingFactory::default();
    MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();
    let command = factory.command_for(pane_id).expect("the resume argv");
    assert!(
        !command.contains("interrupted"),
        "no prompt rides a disabled config: {command}"
    );
    assert!(
        command.contains("'--resume' 's-9'"),
        "the session still resumes: {command}"
    );
}

/// A persisted park message composes in front of the configured prompt, so
/// the agent regains its own parked context before the assess-first text.
#[test]
fn a_parked_message_composes_into_the_continuation_prompt() {
    let (tree, pane_id) = tree_with_metadata(&[
        ("agent", "claude"),
        ("agent_session_id", "s-9"),
        ("agent_message", "awaiting 2 background agents"),
    ]);
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = RecordingFactory::default();
    MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        false,
        &crate::mux::config::AgentAppend::default(),
        crate::mux::config::DEFAULT_AGENT_RESUME_PROMPT,
    )
    .unwrap();
    let command = factory.command_for(pane_id).expect("the resume argv");
    assert!(
        command.contains("You were parked as: awaiting 2 background agents."),
        "the parked context leads the prompt: {command}"
    );
}

/// The injection is allowlisted to agents whose resume CLI verifiably takes
/// a trailing positional prompt: a codex resume argv stays prompt-less even
/// with the prompt configured.
#[test]
fn agents_without_a_verified_resume_prompt_shape_are_not_injected() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "codex"), ("agent_session_id", "s-9")]);
    let state = capture_with_alive_agent(&tree, pane_id);

    let factory = RecordingFactory::default();
    MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        false,
        &crate::mux::config::AgentAppend::default(),
        crate::mux::config::DEFAULT_AGENT_RESUME_PROMPT,
    )
    .unwrap();
    let command = factory.command_for(pane_id).expect("the resume argv");
    assert!(
        !command.contains("interrupted"),
        "an unverified resume shape stays prompt-less: {command}"
    );
}

/// The workspace-level `start-command` policy does for every pane in the
/// workspace what the per-pane flag does for one, with no flag set.
#[test]
fn the_workspace_start_command_policy_restores_agent_panes_via_their_start_commands() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-1")]);
    let mut state = tree.to_persist_state();
    state.sessions[0].windows[0].panes[0].spawn_command = Some("bash -l".to_string());
    state.workspaces[0].restore_policy = Some("start-command".to_string());

    let factory = RecordingFactory::default();
    MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
    assert_eq!(
        factory.command_for(pane_id).as_deref(),
        Some("bash -l"),
        "the workspace policy re-runs the start command, not a resume"
    );
}

/// `none` disables restore of the workspace's panes entirely: their
/// sessions never rebuild, the workspace itself restores empty (the same
/// state `new-workspace` creates), and sibling workspaces are untouched.
#[test]
fn the_workspace_none_policy_drops_its_panes_and_keeps_the_workspace() {
    let mut tree = tree();
    let keep = tree.new_session("keep", 80, 24).unwrap();
    let drop_workspace = tree.new_workspace("drop");
    let drop = tree.new_session("drop-agent", 80, 24).unwrap();
    let drop_pane = tree
        .session(drop)
        .unwrap()
        .windows
        .iter()
        .filter_map(|w| tree.window(*w))
        .flat_map(|w| w.panes())
        .next()
        .unwrap();
    let mut state = tree.to_persist_state();
    let workspace = state
        .workspaces
        .iter_mut()
        .find(|w| w.id == drop_workspace.0)
        .expect("the drop workspace was captured");
    workspace.restore_policy = Some("none".to_string());

    let restored =
        MuxTree::from_persist_state(&state, Box::new(RecordingFactory::default())).unwrap();
    assert!(
        restored.session(drop).is_none(),
        "the none workspace's session never restores"
    );
    assert!(restored.pane(drop_pane).is_none());
    assert!(restored.session(keep).is_some(), "siblings are untouched");
    assert!(
        restored
            .workspaces
            .values()
            .any(|w| w.name == "drop" && w.sessions.is_empty()),
        "the workspace itself survives, empty"
    );
    tree_consistency(&restored);
}

/// The workspace policy and the pane flag are part of the saved state:
/// the tree setter lands them on the wire, the JSON round trip keeps
/// them, and a pre-flag state file (fields stripped, the shape an older
/// daemon writes) loads with the defaults.
#[test]
fn restore_policy_and_the_pane_flag_round_trip_through_the_state_file() {
    let mut tree = tree();
    let workspace = tree.new_workspace("policy");
    let session = tree.new_session("policy", 80, 24).unwrap();
    let pane_id = tree
        .session(session)
        .unwrap()
        .windows
        .iter()
        .filter_map(|w| tree.window(*w))
        .flat_map(|w| w.panes())
        .next()
        .unwrap();
    tree.set_workspace_restore_policy(
        workspace,
        Some(crate::mux::config::RestorePolicy::StartCommand),
    )
    .unwrap();
    tree.pane_mut(pane_id)
        .unwrap()
        .set_restore_start_command(true);

    let state = tree.to_persist_state();
    let saved_workspace = state
        .workspaces
        .iter()
        .find(|w| w.id == workspace.0)
        .expect("the policy workspace was captured");
    assert_eq!(
        saved_workspace.restore_policy.as_deref(),
        Some("start-command"),
        "the workspace policy is on the wire"
    );
    assert!(
        state.sessions[0].windows[0].panes[0].restore_start_command,
        "the pane flag is on the wire"
    );

    let json = serde_json::to_string(&state).unwrap();
    let state: PersistState = serde_json::from_str(&json).unwrap();
    assert_eq!(
        state.workspaces[0].restore_policy.as_deref(),
        Some("start-command"),
        "the policy survives the JSON round trip"
    );
    assert!(
        state.sessions[0].windows[0].panes[0].restore_start_command,
        "the flag survives the JSON round trip"
    );

    // A state file written before the fields existed (an older daemon's
    // shape) loads with the defaults — serde default, not an error.
    let mut value = serde_json::to_value(&state).unwrap();
    value["workspaces"][0]
        .as_object_mut()
        .unwrap()
        .remove("restore_policy");
    value["sessions"][0]["windows"][0]["panes"][0]
        .as_object_mut()
        .unwrap()
        .remove("restore_start_command");
    let state: PersistState = serde_json::from_value(value).unwrap();
    assert_eq!(state.workspaces[0].restore_policy, None);
    assert!(!state.sessions[0].windows[0].panes[0].restore_start_command);
}

/// Isolate the daemon environment from the test runner and real credentials.
#[cfg(unix)]
#[test]
fn agent_environment_real_stripped_daemon_restore() {
    if !crate::mux::foreground::test_kernel_exposes_child_env() {
        eprintln!(
            "skipping: the kernel strips other-process env (capability probe negative — \
             macOS 27.2+ returns an argv-only KERN_PROCARGS2 blob)"
        );
        return;
    }
    if std::env::var_os("MUX_ENV_RESTORE_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mux::persist::tests::agent_environment_real_stripped_daemon_restore",
                "--nocapture",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .env("HOME", std::env::var_os("HOME").unwrap())
            .env("MUX_ENV_RESTORE_CHILD", "1")
            .status()
            .unwrap();
        assert!(status.success(), "isolated restore subprocess failed");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let executable = dir.path().join("envagent");
    let marker = dir.path().join("resumed");
    let ready = dir.path().join("ready");
    // Values are synthetic and assertions never dump the captured environment.
    fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$1" = resume ]; then
  [ "$AGENT_COMPLEX" = 'two words
x=y=z' ] || exit 21
  [ "$AGENT_EMPTY" = '' ] || exit 22
  [ "$PAR_MUX_CONFIG" = '/custom/config' ] || exit 23
  [ "$PAR_MUX_SOCKET" = '/new/socket' ] || exit 24
  [ "$PAR_MUX_SESSION" = 'agents' ] || exit 25
  [ -z "${CLAUDECODE+x}" ] || exit 26
  [ -z "${COLUMNS+x}" ] || exit 27
  printf restored > "$AGENT_MARKER"
else
  printf ready > "$AGENT_READY"
fi
/bin/sleep 30
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let command = format!("export PATH='{}:/usr/bin:/bin'; export AGENT_COMPLEX='two words\nx=y=z'; export AGENT_EMPTY=''; export PAR_MUX_CONFIG='/custom/config'; export COLUMNS=999; export CLAUDECODE=1; export AGENT_MARKER='{}'; export AGENT_READY='{}'; envagent", dir.path().display(), marker.display(), ready.display());
    let mut tree = MuxTree::new(Box::new(ShellPaneFactory {
        default_command: Some(command),
        socket_path: Some("/old/socket".to_string()),
        ..Default::default()
    }));
    let session = tree.new_session("agents", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "initial agent did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let pane = tree.pane_mut(pane_id).unwrap();
    pane.set_metadata("agent", "envagent");
    pane.set_metadata("agent_session_id", "original-id");
    pane.set_metadata("agent_resume_argv", r#"["envagent","resume"]"#);
    let state = tree.collect_persist_capture().capture();
    let captured = state.sessions[0].windows[0].panes[0]
        .agent_session
        .as_ref()
        .unwrap()
        .env
        .as_ref()
        .expect("actual agent environment captured");
    assert_eq!(
        captured.get("AGENT_COMPLEX").map(String::as_str),
        Some("two words\nx=y=z")
    );
    assert!(captured.contains_key("AGENT_EMPTY"));
    assert_eq!(
        captured.get("PAR_MUX_CONFIG").map(String::as_str),
        Some("/custom/config")
    );
    assert!(!captured.contains_key("PAR_MUX_SOCKET"));
    let bytes = serde_json::to_vec(&state).unwrap();
    drop(tree);
    let state: PersistState = serde_json::from_slice(&bytes).unwrap();
    let factory = || {
        Box::new(ShellPaneFactory {
            socket_path: Some("/new/socket".to_string()),
            ..Default::default()
        })
    };
    // Red discriminator: without the overlay the bare binary is not on the
    // daemon PATH, so the resume cannot produce the marker.
    let mut without_env = state.clone();
    without_env.sessions[0].windows[0].panes[0]
        .agent_session
        .as_mut()
        .unwrap()
        .env = None;
    let red = MuxTree::from_persist_state(&without_env, factory()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(
        !marker.exists(),
        "stripped daemon unexpectedly found the bare binary"
    );
    drop(red);
    let restored = MuxTree::from_persist_state(&state, factory()).unwrap();
    // Poll the marker's CONTENT, not its existence: `printf restored >
    // $AGENT_MARKER` opens the empty file before the write lands, so an
    // existence poll can read "" in that window under gate load
    // (2026-11-13 checkall-ci run).
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while !fs::read_to_string(&marker).is_ok_and(|s| s == "restored") {
        assert!(
            std::time::Instant::now() < deadline,
            "restored agent failed its environment checks"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(restored);
}

#[test]
fn cell_borders_survive_a_held_pane_restore_without_advertising() {
    use par_term_emu_core::cell_borders::{BorderSegments, CellBorderFeatures};
    let (mut tree, pane_id) = held_dead_tree(Some(0));
    let session = tree
        .session_of_window(tree.window_of_pane(pane_id).unwrap())
        .unwrap();
    tree.set_client_cell_borders(1, Some((session, CellBorderFeatures::REQUIRED)));
    tree.pane(pane_id).unwrap().with_terminal_mut(|term| {
        term.process(b"\x1b[H\x1bP1+bcell-border;set;3;16;80c5b7;0;1;1;1\x1b\\");
        assert!(term.cell_border_features().is_some());
    });
    let bytes = serde_json::to_vec(&tree.to_persist_state()).unwrap();
    let restored = MuxTree::from_persist_state_with_policy(
        &serde_json::from_slice(&bytes).unwrap(),
        Box::new(RecordingFactory::default()),
        true,
        &Default::default(),
        "",
    )
    .unwrap();
    let terminal = restored.pane(pane_id).unwrap().terminal();
    let term = terminal.read();
    let cell = term.active_grid().get(0, 0).unwrap();
    assert_eq!(
        term.border_store()
            .get(cell.border_id())
            .stroke(BorderSegments::TOP)
            .width,
        16
    );
    assert!(term.cell_borders_enabled());
    assert_eq!(term.cell_border_features(), None);
}

/// Card 01a25c88: a claim another pane of the same agent displaced keeps
/// its roster row but resumes NOTHING on restart — not the hook-reported
/// invocation, not the per-agent table shape, and not a saved start
/// command (which can itself carry a literal `--resume`). The owner pane
/// resumes the conversation exactly once, and the superseded flag
/// survives the round trip so the restored pane stays marked on the
/// roster.
#[test]
fn a_superseded_claim_is_kept_visible_but_never_resumed_on_restore() {
    let mut tree = tree();
    let mut ids = Vec::new();
    for (name, superseded) in [("first", true), ("second", false)] {
        let session = tree.new_session(name, 80, 24).unwrap();
        let window = tree.session(session).unwrap().windows[0];
        let pane = tree.window(window).unwrap().panes()[0];
        let pane_mut = tree.pane_mut(pane).unwrap();
        pane_mut.set_metadata("agent", "claude");
        pane_mut.set_metadata("agent_session_id", "dup-sup");
        pane_mut.set_metadata("agent_state", "working");
        pane_mut.set_metadata("agent_resume_argv", r#"["claude","--resume","dup-sup"]"#);
        if superseded {
            pane_mut.set_metadata("agent_superseded", "1");
            // The launch vectors restore composes from: a saved start
            // command (which can itself carry a literal --resume) and the
            // start-command replay flag.
            pane_mut.set_spawn_command(Some("claude --resume dup-sup".to_string()));
            pane_mut.set_restore_start_command(true);
        }
        ids.push(pane);
    }
    let state = tree.collect_persist_capture().capture_with_table(None);
    let loser = ids[0];
    let winner = ids[1];
    {
        let saved = serde_json::to_value(&state).expect("the state serializes");
        assert_eq!(
            saved["sessions"][0]["windows"][0]["panes"][0]["agent_session"]["superseded"], true,
            "control: the flag rode the save"
        );
        assert_eq!(
            saved["sessions"][1]["windows"][0]["panes"][0]["agent_session"]["superseded"],
            serde_json::Value::Null,
            "the owner claim is not marked (the flag is omitted while off)"
        );
    }
    let factory = RecordingFactory::default();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    // The commands restore would actually launch: the owner alone builds
    // a resume; the displaced pane asks for the default shell.
    let resumed: Vec<PaneId> = ids
        .iter()
        .copied()
        .filter(|id| {
            factory
                .command_for(*id)
                .is_some_and(|cmd| cmd.contains("--resume"))
        })
        .collect();
    assert_eq!(
        resumed,
        vec![winner],
        "exactly the owner resumes the conversation"
    );
    assert_eq!(
        factory.command_for(loser),
        None,
        "the displaced pane restores as a plain shell, not its saved start command"
    );
    assert_eq!(
        factory.resume_session_id_for(loser),
        None,
        "and carries no PAR_MUX_RESUME_SESSION_ID"
    );
    // The claim stays visible and marked: the restored pane keeps its
    // session identity under the superseded flag, with its state.
    let loser_pane = restored.pane(loser).expect("pane restored");
    let loser_claim = loser_pane
        .agent_claim()
        .expect("the displaced claim survives the restart");
    assert_eq!(loser_claim.session_id.as_deref(), Some("dup-sup"));
    assert_eq!(loser_claim.state.as_deref(), Some("working"));
    assert_eq!(
        loser_pane
            .metadata()
            .get("agent_superseded")
            .map(String::as_str),
        Some("1"),
        "still marked on the roster"
    );
    let winner_pane = restored.pane(winner).expect("pane restored");
    let winner_claim = winner_pane.agent_claim().expect("claimed");
    assert_eq!(winner_claim.session_id.as_deref(), Some("dup-sup"));
    assert_eq!(winner_pane.metadata().get("agent_superseded"), None);
}

/// Card 01a25c88: a claim persisted superseded never occupies the
/// duplicate-resume slot, so the OWNER pane wins even when it appears
/// LATER in the state file — the pre-supersession restore rule (first
/// pane in file order wins) must not demote the owner.
#[test]
fn a_superseded_claim_does_not_steal_the_duplicate_slot_from_its_owner() {
    let mut tree = tree();
    let mut ids = Vec::new();
    for (name, superseded) in [("first", true), ("second", false)] {
        let session = tree.new_session(name, 80, 24).unwrap();
        let window = tree.session(session).unwrap().windows[0];
        let pane = tree.window(window).unwrap().panes()[0];
        let pane_mut = tree.pane_mut(pane).unwrap();
        pane_mut.set_metadata("agent", "claude");
        pane_mut.set_metadata("agent_session_id", "dup-slot");
        pane_mut.set_metadata("agent_resume_argv", r#"["claude","--resume","dup-slot"]"#);
        if superseded {
            pane_mut.set_metadata("agent_superseded", "1");
        }
        ids.push(pane);
    }
    let state = tree.collect_persist_capture().capture_with_table(None);
    let loser = ids[0];
    let winner = ids[1];
    let factory = RecordingFactory::default();
    let _restored =
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).expect("restores");
    assert!(
        factory
            .command_for(loser)
            .is_none_or(|cmd| !cmd.contains("--resume")),
        "the superseded pane never resumes: got {:?}",
        factory.command_for(loser)
    );
    assert!(
        factory
            .command_for(winner)
            .is_some_and(|cmd| cmd.contains("--resume")),
        "the owner later in the file resumes: got {:?}",
        factory.command_for(winner)
    );
}

/// A window split `splits` times, always at the newest pane.
fn chained_state(splits: usize) -> (MuxTree, Result<(), MuxError>) {
    let mut tree = quiet_tree();
    let session = tree.new_session("work", 80, 24).expect("session");
    let window = tree.session(session).expect("session").windows[0];
    let mut newest = tree.window(window).expect("window").active;
    let mut outcome = Ok(());
    for _ in 0..splits {
        match tree.split_pane(newest, SplitDirection::Vertical, 0.5, None) {
            Ok(pane) => newest = pane,
            Err(err) => {
                outcome = Err(err);
                break;
            }
        }
    }
    (tree, outcome)
}

#[test]
fn a_split_past_the_depth_cap_is_refused() {
    let (tree, outcome) = chained_state(crate::mux::layout::MAX_LAYOUT_DEPTH + 1);
    assert!(
        matches!(outcome, Err(MuxError::LayoutTooDeep(_))),
        "got {outcome:?}"
    );
    // At the cap the saved file parses under serde_json's default limit,
    // which is what earlier releases read it with.
    let json = serde_json::to_vec(&tree.to_persist_state()).expect("serialize");
    serde_json::from_slice::<PersistState>(&json).expect("default-limit reader");
}

#[test]
fn a_state_deeper_than_the_default_limit_still_loads() {
    let (_dir, target) = temp_target("deep");
    let (tree, _) = chained_state(2);
    let mut state = tree.to_persist_state();
    // What an earlier release could write: 150 nested splits.
    let window = &mut state.sessions[0].windows[0];
    let template = window.panes[0].clone();
    for id in 100..250u32 {
        window
            .layout
            .split_pane(
                window.layout.pane_ids().last().copied().expect("leaf"),
                PaneId(id),
                SplitDirection::Vertical,
                0.5,
            )
            .expect("leaf");
        let mut pane = template.clone();
        pane.id = id;
        window.panes.push(pane);
    }
    fs::write(&target, serde_json::to_vec(&state).expect("serialize")).expect("write");
    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("a deep state must load");
    };
    assert_eq!(
        loaded.sessions[0].windows[0].panes.len(),
        window_panes(&state)
    );
}

fn window_panes(state: &PersistState) -> usize {
    state.sessions[0].windows[0].panes.len()
}

#[test]
fn presets_over_many_panes_stay_within_the_depth_cap() {
    use crate::mux::layout::{LayoutPreset, LayoutTree, MAX_LAYOUT_DEPTH};
    let panes: Vec<PaneId> = (0..200).map(PaneId).collect();
    for preset in [
        "even-horizontal",
        "even-vertical",
        "main-horizontal",
        "main-vertical",
        "tiled",
    ] {
        let preset = LayoutPreset::parse(preset).expect("preset");
        let tree = LayoutTree::for_preset(&panes, preset);
        assert!(tree.depth() <= MAX_LAYOUT_DEPTH, "{preset:?}");
        assert_eq!(tree.pane_ids(), panes, "{preset:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_fifo_at_the_state_path_is_quarantined_not_opened() {
    let (_dir, target) = temp_target("fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&target)
        .status()
        .expect("mkfifo");
    assert!(status.success());
    let (tx, rx) = std::sync::mpsc::channel();
    let path = target.clone();
    std::thread::spawn(move || tx.send(load_or_quarantine(&path)));
    let loaded = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("the load must not block on a FIFO");
    assert!(matches!(loaded, Loaded::Quarantined { .. }), "{loaded:?}");
}

/// Refuses to spawn the panes in `fail`, as a host short of a resource does.
struct FailingFactory {
    inner: ShellPaneFactory,
    fail: Vec<PaneId>,
    fail_argv: bool,
}

impl PaneFactory for FailingFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if self.fail.contains(&id) {
            return Err(MuxError::FdReserveSpent);
        }
        self.inner.create_pane(id, cols, rows, command, context)
    }

    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if self.fail_argv {
            return Err(MuxError::NoSuchPane(id));
        }
        self.inner.create_argv_pane(id, cols, rows, argv, context)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        self.inner
            .create_dead_pane(id, cols, rows, command, exit_code)
    }
}

/// A one-pane state whose pane carries an agent claim with `resume_argv`.
fn state_with_claim(env: Option<std::collections::BTreeMap<String, String>>) -> PersistState {
    let mut tree = quiet_tree();
    tree.new_session("work", 80, 24).expect("session");
    let mut state = tree.to_persist_state();
    let pane = &mut state.sessions[0].windows[0].panes[0];
    pane.spawn_command = Some("sleep 30".to_string());
    pane.agent_session = Some(PersistAgentSession {
        agent: "pi".to_string(),
        session_id: Some("s-1".to_string()),
        session_path: None,
        source: Some("par-mux:pi".to_string()),
        resume_argv: Some(r#"["sleep","31"]"#.to_string()),
        agent_pid: None,
        superseded: false,
        agent_cwd: None,
        state: None,
        state_source: None,
        message: None,
        env,
    });
    state
}

#[test]
fn an_agent_that_cannot_be_resumed_runs_the_original_command() {
    let state = state_with_claim(None);
    let tree = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(FailingFactory {
            inner: ShellPaneFactory::default(),
            fail: Vec::new(),
            fail_argv: true,
        }),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .expect("restores");
    let pane = tree
        .pane(PaneId(state.sessions[0].windows[0].panes[0].id))
        .expect("pane");
    assert!(!pane.dead(), "the original command runs instead");
}

/// A NUL cannot cross exec: one bad saved variable must not cost the pane.
#[cfg(unix)]
#[test]
fn a_nul_in_a_saved_variable_does_not_stop_the_pane_spawning() {
    let env = [("PAR_TEST_NUL".to_string(), "a\0b".to_string())]
        .into_iter()
        .collect();
    let state = state_with_claim(Some(env));
    let tree = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(ShellPaneFactory::default()),
        false,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .expect("restores");
    let pane = tree
        .pane(PaneId(state.sessions[0].windows[0].panes[0].id))
        .expect("pane");
    assert!(!pane.dead());
}

/// A state file that is unusable and cannot be moved must stop the start:
/// serving would save over it.
#[cfg(unix)]
#[test]
fn an_unusable_state_that_cannot_be_moved_is_reported_unmovable() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid takes no arguments and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return; // Root writes to a read-only directory.
    }
    let (dir, target) = temp_target("unmovable");
    fs::write(&target, b"{ not json").expect("corrupt");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).expect("read-only");
    let loaded = load_or_quarantine(&target);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("restore");
    assert!(matches!(loaded, Loaded::Unmovable { .. }), "{loaded:?}");
}

#[test]
fn a_named_layout_past_the_depth_cap_is_refused_on_load() {
    let (dir, _) = temp_target("deep-layout");
    let (tree, _) = chained_state(2);
    let mut state = tree.to_persist_state();
    let window = &mut state.sessions[0].windows[0];
    let template = window.panes[0].clone();
    for id in 100..100 + crate::mux::layout::MAX_LAYOUT_DEPTH as u32 {
        window
            .layout
            .split_pane(
                window.layout.pane_ids().last().copied().expect("leaf"),
                PaneId(id),
                SplitDirection::Vertical,
                0.5,
            )
            .expect("leaf");
        let mut pane = template.clone();
        pane.id = id;
        window.panes.push(pane);
    }
    crate::mux::persist::save_layout_state_in_dir(dir.path(), &state, "deep").expect("save");
    let loaded = crate::mux::persist::load_layout_in_dir(dir.path(), "deep");
    assert!(
        matches!(&loaded, Err(err) if err.to_string().contains("splits deep")),
        "a layout past the cap loaded"
    );
}

#[test]
fn a_pane_that_cannot_spawn_keeps_its_saved_state_for_the_next_start() {
    let (_dir, target) = temp_target("unrestored");
    let mut tree = quiet_tree();
    tree.new_session("work", 80, 24).expect("session");
    tree.new_session("bystander", 80, 24).expect("session");
    let mut state = tree.to_persist_state();
    let failing = state.sessions[0].windows[0].panes[0].id;
    state.sessions[0].windows[0].panes[0].spawn_command = Some("sleep 30".to_string());

    let boot = |state: &PersistState, fail: Vec<PaneId>| {
        MuxTree::from_persist_state_with_policy(
            state,
            Box::new(FailingFactory {
                inner: ShellPaneFactory::default(),
                fail,
                fail_argv: false,
            }),
            false,
            &crate::mux::config::AgentAppend::default(),
            "",
        )
        .expect("one failing pane must not fail the restore")
    };
    let first = boot(&state, vec![PaneId(failing)]);
    assert_eq!(first.sessions().len(), 2);
    assert!(first.pane(PaneId(failing)).expect("kept").dead());

    // A save while the pane is held must not turn it into a dead entry,
    // which the next start would drop.
    write_state(&first.to_persist_state(), &target).expect("save");
    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the saved state loads");
    };
    let second = boot(&loaded, Vec::new());
    assert_eq!(second.sessions().len(), 2);
    let pane = second.pane(PaneId(failing)).expect("still there");
    assert!(!pane.dead());
    assert_eq!(pane.spawn_command(), Some("sleep 30"));
}

#[test]
fn quarantine_keeps_the_grid_files_it_refers_to() {
    let (dir, target) = temp_target("keep-grids");
    let mut tree = quiet_tree();
    tree.new_session("work", 80, 24).expect("session");
    write_state(&tree.to_persist_state(), &target).expect("save");
    fs::write(&target, b"{ not json").expect("corrupt");
    let _ = load_or_quarantine(&target);
    let preserved = fs::read_dir(dir.path())
        .expect("dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .any(|name| name.contains(".quarantine-") && name.ends_with(".panes"));
    assert!(preserved, "the quarantined state's grid files are kept");
}

/// A grid saved by an older build (or edited by hand) may hold a huge cell
/// cluster; restore truncates it rather than re-seeding it to every viewer.
#[test]
fn an_oversized_saved_cell_cluster_is_truncated_on_restore() {
    let mut tree = quiet_tree();
    tree.new_session("work", 80, 24).expect("session");
    let mut state = tree.to_persist_state();
    let saved = &mut state.sessions[0].windows[0].panes[0];
    let id = PaneId(saved.id);
    let snapshot = saved.terminal.as_mut().expect("a saved grid");
    use par_term_emu_core::cell::Cell;
    let huge = Cell::from_grapheme(&format!("e{}", "\u{301}".repeat(100_000)));
    snapshot.grid.cells[0] = huge.clone();
    snapshot.alt_grid.cells[0] = huge.clone();
    snapshot.grid.scrollback_cells = vec![Cell::default(); snapshot.grid.cols];
    snapshot.grid.scrollback_cells[0] = huge;
    snapshot.grid.scrollback_wrapped = vec![false];
    snapshot.grid.scrollback_lines = 1;

    let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("the state restores");
    let terminal = restored.pane(id).expect("the pane survives").terminal();
    let text = terminal.read().export_text();
    assert!(text.contains("e\u{301}"), "the base and its marks remain");
    assert!(text.len() < 8 * 1024, "seeded text is {} bytes", text.len());
}

/// A move nests the destination the way a split does, so it obeys the cap.
#[test]
fn a_join_past_the_depth_cap_is_refused() {
    let (mut tree, outcome) = chained_state(crate::mux::layout::MAX_LAYOUT_DEPTH);
    outcome.expect("splits up to the cap");
    let session = tree.sessions()[0];
    let window = tree.session(session).expect("session").windows[0];
    let deepest = tree
        .window(window)
        .expect("window")
        .layout
        .pane_ids()
        .last()
        .copied()
        .expect("leaf");
    let other = tree.new_window(session, "other", 80, 24).expect("window");
    let source = tree.window(other).expect("window").active;
    let moved = tree.join_pane(source, deepest, SplitDirection::Vertical, 0.5);
    assert!(
        matches!(moved, Err(MuxError::LayoutTooDeep(_))),
        "got {moved:?}"
    );
}

/// x2-01: the store directories of a saved tree, with one grid to copy.
fn saved_stores(name: &str) -> (tempfile::TempDir, PathBuf, MuxTree) {
    let (dir, target) = temp_target(name);
    let mut tree = quiet_tree();
    tree.new_session("work", 80, 24).expect("session");
    write_state(&tree.to_persist_state(), &target).expect("save");
    (dir, target, tree)
}

#[test]
fn a_failed_sidecar_write_removes_its_temp_file() {
    let (dir, target, _tree) = saved_stores("failed-temp");
    let grid = fs::read_dir(super::grid_store::grid_store_dir(&target))
        .expect("grid store")
        .flatten()
        .next()
        .expect("a grid file");
    let snapshot = serde_json::from_slice(&fs::read(grid.path()).expect("read")).expect("grid");
    // A directory in the way makes the final rename fail after the write.
    let blocked = dir.path().join("pane-9-x.grid.json");
    fs::create_dir(&blocked).expect("blocker");
    super::grid_store::write_grid_file(&blocked, &snapshot).expect_err("rename fails");
    let blocked_env = dir.path().join("session-9.json");
    fs::create_dir(&blocked_env).expect("blocker");
    super::env_store::write_sidecar(&blocked_env, &7u8).expect_err("rename fails");
    let left: Vec<_> = fs::read_dir(dir.path())
        .expect("dir")
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[cfg(unix)]
#[test]
fn a_save_removes_leftover_temp_files_only_under_the_state_lock() {
    let (dir, target, mut tree) = saved_stores("leftover-temp");
    let grids = super::grid_store::grid_store_dir(&target);
    let envs = super::env_store::env_store_dir(&target);
    fs::create_dir_all(&envs).expect("env store");
    let outside = dir.path().join("outside");
    fs::write(&outside, b"keep").expect("outside");
    let ours = [
        grids.join("pane-0-dead-1x80x24.grid.json.tmp"),
        envs.join("pane-0.json.tmp"),
        envs.join("session-0.json.tmp"),
    ];
    let foreign = [
        grids.join("notes.tmp"),
        grids.join("pane-x-1.grid.json.tmp"),
        envs.join("pane-.json.tmp"),
    ];
    for path in ours.iter().chain(&foreign) {
        fs::write(path, b"partial").expect("plant");
    }
    let link = grids.join("pane-7-dead-1x80x24.grid.json.tmp");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");

    tree.new_session("more", 80, 24).expect("session");
    write_state(&tree.to_persist_state(), &target).expect("unlocked save");
    assert!(
        ours.iter().all(|path| path.exists()),
        "without the lock another process could be writing these"
    );

    let lock = crate::mux::persist::acquire_state_lock(&target).expect("lock");
    write_state(&tree.to_persist_state(), &target).expect("locked save");
    drop(lock);
    for path in &ours {
        assert!(!path.exists(), "{} survived", path.display());
    }
    for path in &foreign {
        assert!(path.exists(), "{} was deleted", path.display());
    }
    assert!(link.symlink_metadata().is_ok(), "a symlink is left alone");
    assert_eq!(fs::read(&outside).expect("target"), b"keep");
}

/// R3-069: ids are unique across the whole file and every session is in
/// exactly one workspace, for a layout load and for the boot restore.
#[test]
fn a_state_with_colliding_ids_or_orphan_sessions_is_refused() {
    let base = tempfile::tempdir().expect("tempdir");
    let good = populated_tree().try_to_persist_state().expect("capture");
    let mut bad = Vec::new();
    let mut state = good.clone();
    let mut window = state.sessions[0].windows[0].clone();
    window.id = 900;
    state.sessions[0].windows.push(window);
    bad.push(("panes", state));
    let mut state = good.clone();
    let mut window = state.sessions[0].windows[0].clone();
    for pane in &mut window.panes {
        pane.id += 900;
    }
    window.layout = crate::mux::layout::LayoutTree::Pane(PaneId(window.panes[0].id));
    window.active_pane = window.panes[0].id;
    window.panes.truncate(1);
    state.sessions[0].windows.push(window);
    bad.push(("windows", state));
    let mut state = good.clone();
    state.workspaces[0].sessions = vec![77];
    bad.push(("orphan", state));
    let mut state = good.clone();
    let mut workspace = state.workspaces[0].clone();
    workspace.sessions.clear();
    state.workspaces.push(workspace);
    bad.push(("workspaces", state));
    for (name, state) in bad {
        save_layout_state_in(base.path(), &state, name).expect("save");
        let loaded = load_layout_in(base.path(), name);
        assert!(loaded.is_err(), "{name} loads");
        let factory = Box::new(crate::mux::pane::ShellPaneFactory::default());
        assert!(
            MuxTree::from_persist_state(&state, factory).is_err(),
            "{name} restores"
        );
    }
}

/// r3-daemon-10: a last-good copy whose tree a rebuild refuses is skipped,
/// as is such a history snapshot, and the older good snapshot answers.
#[test]
fn a_damaged_tree_in_lastgood_falls_through_to_an_older_snapshot() {
    let (dir, target) = temp_target("bad-tree-tiers");
    let good = populated_tree().to_persist_state();
    let mut bad = good.clone();
    bad.sessions[0].windows[0].panes.pop();
    let bad = serde_json::to_vec(&bad).unwrap();
    let snapshots = dir.path().join("snapshots");
    fs::create_dir_all(&snapshots).unwrap();
    fs::write(
        snapshots.join("state-1000000000000.state.json"),
        serde_json::to_vec(&good).unwrap(),
    )
    .unwrap();
    fs::write(snapshots.join("state-2000000000000.state.json"), &bad).unwrap();
    fs::write(&target, &bad).unwrap();
    fs::write(lastgood_path(&target), &bad).unwrap();

    assert_eq!(peek_state(&target), StatePeek::Populated);
    assert!(lastgood_path(&target).exists(), "a peek moves nothing");
    let Loaded::State(state) = quarantine_and_recover(&target, "bad tree") else {
        panic!("a usable tier exists");
    };
    MuxTree::from_persist_state(&state, Box::new(RecordingFactory::default()))
        .expect("the chosen tier rebuilds");
    let names: Vec<String> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".quarantine-") && !name.ends_with(".d"))
        .collect();
    assert!(
        names.iter().any(|name| name.ends_with(".lastgood")),
        "the damaged last-good is kept: {names:?}"
    );
    assert!(
        names.iter().any(|name| !name.ends_with(".lastgood")),
        "the damaged state file is kept: {names:?}"
    );
}

/// The pane-less path skips and keeps a damaged last-good the same way.
#[test]
fn a_pane_less_state_keeps_a_damaged_lastgood_aside() {
    let (_dir, target) = temp_target("bad-tree-paneless");
    let mut bad = populated_tree().to_persist_state();
    let mut empty = bad.clone();
    empty.sessions.clear();
    bad.sessions[0].windows[0].panes.pop();
    fs::write(&target, serde_json::to_vec(&empty).unwrap()).unwrap();
    fs::write(lastgood_path(&target), serde_json::to_vec(&bad).unwrap()).unwrap();

    let Loaded::State(state) = load_or_quarantine(&target) else {
        panic!("the pane-less state loads as itself");
    };
    assert!(!state_has_panes(&state));
    assert!(
        !lastgood_path(&target).exists(),
        "set aside, not left to be replaced"
    );
}

/// r3-daemon-09: a layout loads every format version the state file restores.
#[test]
fn a_v3_layout_loads_with_its_text_and_other_versions_are_refused() {
    let mut tree = quiet_tree();
    let session = tree.new_session("v3", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    tree.pane(pane_id)
        .unwrap()
        .terminal()
        .write()
        .process(b"V3-LAYOUT-TEXT");
    let mut state = tree.to_persist_state();
    for session in &mut state.sessions {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                pane.grid_rev = None;
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let file = layout_file_in_dir(dir.path(), "old").unwrap();
    let write = |version: u32| {
        let mut state = state.clone();
        state.format_version = version;
        fs::write(&file, serde_json::to_vec(&state).unwrap()).unwrap();
    };

    write(3);
    let loaded = load_layout_in_dir(dir.path(), "old").expect("v3 loads");
    let restored =
        MuxTree::from_persist_state(&loaded, Box::new(RecordingFactory::default())).unwrap();
    assert!(history_and_screen(&restored, pane_id).contains("V3-LAYOUT-TEXT"));
    assert!(file.exists(), "a load leaves the file in place");

    for version in [2, 5] {
        write(version);
        assert!(
            matches!(
                load_layout_in_dir(dir.path(), "old"),
                Err(PersistError::UnsupportedVersion { .. })
            ),
            "version {version} is refused"
        );
        assert!(file.exists());
    }
}

/// r3-daemon-02: a restart drops a dead pane only where the reaper would
/// have removed it: the workspace's exit action, else the daemon's.
#[test]
fn a_restored_dead_pane_follows_its_workspace_exit_action() {
    use crate::mux::config::ExitAction;
    for (daemon_keeps, workspace, kept) in [
        (false, Some(ExitAction::Hold), true),
        (false, Some(ExitAction::Shell), true),
        (true, Some(ExitAction::Remove), false),
        (true, None, true),
        (false, None, false),
    ] {
        let (mut tree, pane_id) = held_dead_tree(Some(3));
        let ws = tree.workspace_of_pane(pane_id).unwrap();
        tree.set_workspace_exit_action(ws, workspace).unwrap();
        let state = tree.to_persist_state();
        let factory = RecordingFactory::default();
        let restored = MuxTree::from_persist_state_with_policy(
            &state,
            Box::new(factory.clone()),
            daemon_keeps,
            &crate::mux::config::AgentAppend::default(),
            "",
        )
        .unwrap();
        let case = format!("daemon_keeps={daemon_keeps} workspace={workspace:?}");
        assert_eq!(restored.pane(pane_id).is_some(), kept, "{case}");
        if let Some(pane) = restored.pane(pane_id) {
            assert!(pane.dead(), "{case}");
            assert_eq!(pane.exit_code(), Some(3), "{case}");
            assert!(
                history_and_screen(&restored, pane_id).contains("ALT-LINE"),
                "{case}"
            );
        }
        assert!(factory.command_for(pane_id).is_none(), "no process: {case}");
    }
}

/// r3-daemon-03: the words agent-start recorded leave with the claim, so a
/// later agent in the pane is not resumed with them.
#[test]
#[cfg(unix)]
fn the_launch_words_of_a_departed_agent_are_not_given_to_the_next_one() {
    const WORDS: &str = r#"["claude","--dangerously-skip-permissions"]"#;
    for sweep in [false, true] {
        let (tree, pane_id) = tree_with_metadata(&[
            ("agent", "claude"),
            ("agent_session_id", "s-1"),
            ("agent_launch_argv", WORDS),
        ]);
        let tree = std::sync::Arc::new(parking_lot::Mutex::new(tree));
        let report = |method: &str, extra: &str| {
            let (reply, _) = crate::mux::hooks::handle_report(
                &format!(
                    r#"{{"id":"1","method":"{method}","params":{{"pane_id":"{pane_id}","source":"t","agent":"claude"{extra}}}}}"#
                ),
                &tree,
            );
            assert!(reply.contains("\"ok\""), "{reply}");
        };
        if sweep {
            crate::mux::hooks::clear_agent_claim(tree.lock().pane_mut(pane_id).unwrap());
        } else {
            report("pane.release_agent", r#","seq":1"#);
        }
        report(
            "pane.report_agent_session",
            r#","seq":2,"agent_session_id":"s-2","session_start_source":"startup""#,
        );
        let state = capture_with_alive_agent(&tree.lock(), pane_id);
        let factory = RecordingFactory::default();
        MuxTree::from_persist_state(&state, Box::new(factory.clone())).unwrap();
        let command = factory.command_for(pane_id).expect("the resume argv");
        assert!(command.contains("s-2"), "{command}");
        assert!(
            !command.contains("--dangerously-skip-permissions"),
            "sweep={sweep}: {command}"
        );
    }
}

/// A save that finds the agent dead drops its launch words with its claim,
/// and a saved pane without a claim does not get words back.
#[test]
#[cfg(unix)]
fn launch_words_do_not_outlive_a_dead_or_absent_claim() {
    const WORDS: &str = r#"["pi","--yolo"]"#;
    let (mut tree, pane_id) = tree_with_agent_pane();
    tree.pane_mut(pane_id)
        .unwrap()
        .set_metadata("agent_launch_argv", WORDS);
    let child = tree.pane(pane_id).unwrap().child_pid().expect("child");
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[(
        child as i32,
        1,
        Some(vec!["bash".to_string()]),
    )]);
    let mut state = tree
        .collect_persist_capture()
        .capture_with_table(Some(table));
    let pane = &mut state.sessions[0].windows[0].panes[0];
    assert_eq!(pane.agent_launch_argv, None, "the save drops them");

    pane.agent_launch_argv = Some(WORDS.to_string());
    let restored =
        MuxTree::from_persist_state(&state, Box::new(RecordingFactory::default())).unwrap();
    assert_eq!(
        restored
            .pane(pane_id)
            .unwrap()
            .metadata()
            .get("agent_launch_argv"),
        None
    );
}

/// r3-daemon-05: the resume prompt stands before the append words, since a
/// flag there that takes many values would read it as one of them.
#[test]
fn the_resume_prompt_precedes_the_append_words() {
    let (tree, pane_id) = tree_with_metadata(&[("agent", "claude"), ("agent_session_id", "s-9")]);
    let state = capture_with_alive_agent(&tree, pane_id);
    let factory = RecordingFactory::default();
    let table = crate::mux::config::AgentAppend {
        claude: "--add-dir /tmp".into(),
        ..Default::default()
    };
    MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(factory.clone()),
        false,
        &table,
        "CARRY-ON",
    )
    .unwrap();
    let command = factory.command_for(pane_id).expect("the resume argv");
    assert!(
        command.contains("'--resume' 's-9' 'CARRY-ON' '--add-dir' '/tmp'"),
        "{command}"
    );
}

/// r3-daemon-01: a respawned pane restarts its output count, so its grid
/// revision must not repeat the replaced pane's.
#[test]
fn a_respawned_pane_does_not_reuse_the_old_grid_file() {
    let mut tree = quiet_tree();
    let session = tree.new_session("respawn", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let pane_id = tree.window(window).unwrap().panes()[0];
    let dir = tempfile::tempdir().unwrap();
    let save = |tree: &MuxTree, text: &[u8]| {
        tree.pane(pane_id).unwrap().terminal().write().process(text);
        let state = tree.collect_persist_capture().capture_with_table(None);
        save_layout_state_in_dir(dir.path(), &state, "same").unwrap();
    };
    save(&tree, b"BEFORE-RESPAWN");

    let factory = tree.factory();
    let plan = tree.begin_respawn(pane_id, true, None, None).unwrap();
    let pane = factory
        .create_pane(
            pane_id,
            plan.cols,
            plan.rows,
            plan.command.as_deref(),
            &plan.context(),
        )
        .unwrap();
    tree.complete_respawn(plan, pane).unwrap();
    save(&tree, b"AFTER-RESPAWN");

    let loaded = load_layout_in_dir(dir.path(), "same").unwrap();
    let restored =
        MuxTree::from_persist_state(&loaded, Box::new(RecordingFactory::default())).unwrap();
    let text = history_and_screen(&restored, pane_id);
    assert!(text.contains("AFTER-RESPAWN"), "{text}");
}

/// r4-daemon-01: a save that leaves `.lastgood` as it was keeps the env files
/// that copy needs.
#[test]
fn a_save_that_keeps_lastgood_keeps_its_env_sidecars() {
    let (mut original, pane_id) = tree_with_agent_pane();
    let state = state_with_secret_envs(&mut original, pane_id);
    let empty = tree().to_persist_state();
    let (_dir, target) = temp_target("env-lastgood");
    write_job(SaveOrigin::Command, &state, &target).unwrap();
    write_job(SaveOrigin::Reap, &empty, &target).unwrap();
    write_job(SaveOrigin::Shutdown, &empty, &target).unwrap();

    let Loaded::State(loaded) = load_or_quarantine(&target) else {
        panic!("the last-good state loads");
    };
    assert_eq!(loaded.sessions[0].env, state.sessions[0].env);
    assert_eq!(
        loaded.sessions[0].windows[0].panes[0]
            .agent_session
            .as_ref()
            .and_then(|agent| agent.env.clone()),
        state.sessions[0].windows[0].panes[0]
            .agent_session
            .as_ref()
            .and_then(|agent| agent.env.clone()),
    );

    // The next save that clears `.lastgood` collects them.
    write_job(SaveOrigin::Command, &empty, &target).unwrap();
    let mut store = target.clone();
    store.set_extension("env");
    assert!(!store.exists(), "a closed session's secrets are gone");
}

/// A factory that can start no program.
struct NoSpawnFactory;

impl PaneFactory for NoSpawnFactory {
    fn create_pane(
        &self,
        id: PaneId,
        _cols: u16,
        _rows: u16,
        _command: Option<&str>,
        _context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        Err(MuxError::NoSuchPane(id))
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
    }
}

/// Every retained character of `%id`, rows joined.
fn pane_text(tree: &MuxTree, id: PaneId) -> String {
    history_and_screen(tree, id).replace('\n', "")
}

/// r4-daemon-08: a pane that cannot be started keeps one copy of the notice.
#[test]
fn a_pane_that_keeps_failing_collects_one_notice() {
    const WORDS: &str = "the next daemon start retries it";
    for cols in [80u16, 20] {
        let mut original = quiet_tree();
        original.new_session("s", cols, 24).unwrap();
        let id = *original.panes.keys().next().unwrap();
        original
            .pane_mut(id)
            .unwrap()
            .with_terminal_mut(|terminal| terminal.process(b"saved text\r\n"));
        let mut state = original.to_persist_state();
        let notices = |tree: &MuxTree| {
            let text = pane_text(tree, id);
            assert!(text.contains("saved text"), "{cols}: {text}");
            text.matches(WORDS).count()
        };
        for _ in 0..6 {
            let tree = MuxTree::from_persist_state(&state, Box::new(NoSpawnFactory)).unwrap();
            assert_eq!(notices(&tree), 1, "{cols} columns");
            state = tree.to_persist_state();
        }
        // It runs again, prints, and fails later: a new notice.
        let mut tree =
            MuxTree::from_persist_state(&state, Box::new(RecordingFactory::default())).unwrap();
        tree.pane_mut(id)
            .unwrap()
            .with_terminal_mut(|terminal| terminal.process(b"newer\r\n"));
        state = tree.to_persist_state();
        let tree = MuxTree::from_persist_state(&state, Box::new(NoSpawnFactory)).unwrap();
        assert_eq!(notices(&tree), 2, "{cols} columns");
    }
}

/// r4-daemon-07: a state file holding a value no program can be started with
/// still restores live panes.
#[test]
#[cfg(unix)]
fn a_restore_drops_an_environment_value_too_long_to_exec() {
    let mut original = quiet_tree();
    original.new_session("s", 80, 24).unwrap();
    let mut state = original.to_persist_state();
    state.sessions[0]
        .env
        .insert("BIG".to_string(), "x".repeat(131_072));
    let restored = MuxTree::from_persist_state(
        &state,
        Box::new(ShellPaneFactory {
            default_command: Some("sleep 60".to_string()),
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(restored.restore_failures, 0);
    assert!(restored.panes.values().all(|pane| !pane.dead()));
}

/// r6-daemon-07: a path another host reported picks no local directory. The
/// save keeps the child's own directory for a live pane, and a file written
/// before that restores without it.
#[cfg(unix)]
#[test]
fn a_remote_osc7_path_does_not_pick_a_live_panes_directory() {
    let named = tempfile::tempdir().unwrap();
    let restore = |state: &PersistState| {
        let tree = MuxTree::from_persist_state_with_policy(
            state,
            Box::new(ShellPaneFactory::default()),
            true,
            &crate::mux::config::AgentAppend::default(),
            "",
        )
        .unwrap();
        let pane = state.sessions[0].windows[0].panes[0].id;
        let pane = tree.pane(PaneId(pane)).unwrap();
        let screen = pane.terminal().read().content();
        (pane.snapshot_capture_parts().probe_cwd(), screen)
    };
    for remote in [named.path(), Path::new("/srv/only-on-the-other-host")] {
        let mut tree = quiet_tree();
        let session = tree.new_session("remote", 80, 24).unwrap();
        let window = tree.session(session).unwrap().windows[0];
        let pane_id = tree.window(window).unwrap().panes()[0];
        let local = tree
            .pane(pane_id)
            .unwrap()
            .snapshot_capture_parts()
            .probe_cwd()
            .expect("the pane has a live child");
        let terminal = tree.pane(pane_id).unwrap().terminal();
        terminal.write().set_accept_osc7(true);
        terminal
            .write()
            .process(format!("\x1b]7;file://remote-host{}\x1b\\", remote.display()).as_bytes());

        let mut state = tree.to_persist_state();
        let saved = &mut state.sessions[0].windows[0].panes[0];
        assert_eq!(saved.cwd.as_deref(), local.to_str(), "{remote:?}");
        assert_eq!(saved.cwd_host, None);

        // The file an earlier build wrote.
        saved.cwd = Some(remote.display().to_string());
        saved.cwd_host = Some("remote-host".to_string());
        let (cwd, screen) = restore(&state);
        assert_ne!(cwd.as_deref(), Some(remote), "{remote:?}");
        assert!(!screen.contains("is gone"), "{screen}");
    }
}

/// r6-daemon-03: a saved directory that does not answer holds only its own
/// pane, with its record, and the others come back.
#[cfg(unix)]
#[test]
fn a_directory_that_does_not_answer_holds_only_its_own_pane() {
    let good = tempfile::tempdir().unwrap();
    let hung = tempfile::tempdir().unwrap();
    let mut state = populated_tree().to_persist_state();
    let panes = &mut state.sessions[0].windows[0].panes;
    panes[0].cwd = Some(hung.path().display().to_string());
    panes[1].cwd = Some(good.path().display().to_string());
    let held = PaneId(panes[0].id);
    let live = PaneId(panes[1].id);
    let _block = crate::mux::dir_check::block_checks_of(hung.path());

    let mut tree = MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(ShellPaneFactory::default()),
        true,
        &crate::mux::config::AgentAppend::default(),
        "",
    )
    .unwrap();

    assert!(tree.pane_mut(live).unwrap().poll_running());
    let pane = tree.pane(held).unwrap();
    assert!(pane.dead(), "no process runs in another directory");
    let screen = pane.terminal().read().content();
    assert!(screen.contains("could not be restored"), "{screen}");
    let saved = tree.to_persist_state();
    let record = &saved.sessions[0].windows[0].panes[0];
    assert_eq!(record.cwd.as_deref(), hung.path().to_str());
    assert!(!record.dead, "the next start retries it");
}
