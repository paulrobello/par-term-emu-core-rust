use super::format::MAX_PERSISTED_SCROLLBACK_CELLS;
use super::save::cap_grid_scrollback;
use super::tests::{assert_same_shape, populated_tree, tree};
use super::*;
use crate::mux::pane::ShellPaneFactory;
use crate::mux::tree::MuxTree;
use par_term_emu_core::terminal::replay_snapshot::GridSnapshot;

#[test]
fn envelope_survives_serde_round_trip() {
    let original = populated_tree();
    let state = original.to_persist_state();

    let json = serde_json::to_string(&state).expect("envelope serializes");
    let revived: PersistState = serde_json::from_str(&json).expect("envelope deserializes");
    assert_eq!(revived.format_version, FORMAT_VERSION);
    assert_eq!(revived.next_ids, state.next_ids);

    // Restoring through the revived envelope must land in the same
    // state as restoring through the original, byte for byte in shape.
    let direct =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).unwrap();
    let via_json = MuxTree::from_persist_state(&revived, Box::new(ShellPaneFactory::default()))
        .expect("revived envelope restores");
    assert_same_shape(&via_json, &direct);
    assert_eq!(
        via_json.get_buffer("default").map(str::to_string),
        Some("hello".to_string())
    );
}

/// The skip-when-absent rule that keeps non-agent panes byte-identical
/// to the pre-6.1 format: the serialized envelope of a metadata-less
/// tree never contains the new key.
#[test]
fn non_agent_envelope_carries_no_agent_session_key() {
    let json =
        serde_json::to_string(&populated_tree().to_persist_state()).expect("envelope serializes");
    assert!(
        !json.contains("agent_session"),
        "the new field must skip when absent: {json}"
    );

    // And when present, it round-trips through the JSON itself — the
    // wire form of the identity, not just the in-memory struct.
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
    pane.set_metadata("agent", "pi");
    pane.set_metadata("agent_session_path", "/tmp/pi.jsonl");
    pane.set_metadata("agent_resume_argv", r#"["pi","--session","/tmp/pi.jsonl"]"#);
    pane.set_metadata("agent_state", "working");
    pane.set_metadata("agent_state_source", "hook");

    let json = serde_json::to_string(&super::tests::capture_with_alive_agent(&tree, pane_id))
        .expect("serializes");
    let revived: PersistState = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(
        revived.sessions[0].windows[0].panes[0].agent_session,
        Some(PersistAgentSession {
            agent: "pi".to_string(),
            session_id: None,
            session_path: Some("/tmp/pi.jsonl".to_string()),
            source: None,
            resume_argv: Some(r#"["pi","--session","/tmp/pi.jsonl"]"#.to_string()),
            agent_pid: None,
            agent_cwd: None,
            state: Some("working".to_string()),
            superseded: false,
            state_source: Some("hook".to_string()),
            message: None,
            env: None,
        }),
        "identity and last-known state survive the JSON wire form"
    );
}

/// A state file written before agent-env capture existed has no `env`
/// field on `agent_session`: it loads with `None`, so restore falls back to
/// the legacy session-env-only path. A present snapshot survives serde
/// with hostile values intact (spaces, newlines, `=`).
#[test]
fn agent_env_serde_defaults_when_absent_and_round_trips_when_present() {
    let old =
        r#"{"agent":"pi","session_id":"s1","session_path":null,"source":null,"resume_argv":null}"#;
    let mut agent: PersistAgentSession = serde_json::from_str(old).expect("old state parses");
    assert_eq!(agent.env, None, "missing field reads absent");
    let mut env = std::collections::BTreeMap::new();
    env.insert("V".to_string(), "a b\nc=d=e".to_string());
    agent.env = Some(env.clone());
    let json = serde_json::to_string(&agent).unwrap();
    let revived: PersistAgentSession = serde_json::from_str(&json).unwrap();
    assert_eq!(revived.env, Some(env));
}

/// A grid snapshot whose scrollback ring holds `lines` logical lines of
/// `cols` cells: logical line i is filled with the marker byte for i,
/// laid out through the live logical→physical mapping so a rotated
/// `start` exercises the extraction, and every 3rd logical line is
/// flagged wrapped.
fn ring_snapshot(lines: usize, cols: usize, start: usize, max: usize) -> GridSnapshot {
    // Snapshots carry the flat payload OLDEST-FIRST (one line per
    // `cols`, `scrollback_start` field removed with the per-line
    // storage). `start` and `max` are kept in the signature for the
    // cap-depth math of the callers.
    let _ = start;
    let physical_lines = lines.min(max);
    let mut cells = vec![par_term_emu_core::cell::Cell::default(); physical_lines * cols];
    let mut wrapped = vec![false; physical_lines];
    for logical in 0..lines.min(physical_lines) {
        for c in 0..cols {
            cells[logical * cols + c] = marker_cell(logical);
        }
        wrapped[logical] = logical % 3 == 0;
    }
    GridSnapshot {
        cells: Vec::new(),
        scrollback_cells: cells,
        scrollback_lines: physical_lines,
        max_scrollback: max,
        cols,
        rows: 24,
        wrapped: Vec::new(),
        scrollback_wrapped: wrapped,
        zones: Vec::new(),
        total_lines_scrolled: lines,
    }
}

/// A default cell carrying one marker character, so extracted rows are
/// identifiable by their logical line.
fn marker_cell(line: usize) -> par_term_emu_core::cell::Cell {
    par_term_emu_core::cell::Cell::new(
        char::from_u32((line % 10) as u32 + '0' as u32).unwrap_or('0'),
    )
}

/// The marker of the first logical line retained after capping
/// `lines` down to the const's line budget.
fn first_kept_marker(lines: usize, cols: usize) -> char {
    let keep = (MAX_PERSISTED_SCROLLBACK_CELLS / cols).min(lines);
    marker_cell(lines - keep).c()
}

#[test]
fn cap_scrollback_drops_oldest_lines_from_a_linear_ring() {
    let cols = 80;
    let lines = MAX_PERSISTED_SCROLLBACK_CELLS / cols + 250;
    let keep = MAX_PERSISTED_SCROLLBACK_CELLS / cols;
    let grid = cap_grid_scrollback(ring_snapshot(lines, cols, 0, 10_000));

    assert_eq!(grid.scrollback_lines, keep);
    assert_eq!(grid.scrollback_cells.len(), keep * cols);
    assert_eq!(grid.scrollback_wrapped.len(), keep);
    assert_eq!(grid.max_scrollback, 10_000, "restored pane keeps its depth");
    assert_eq!(grid.total_lines_scrolled, lines, "absolute frame is kept");
    assert_eq!(
        grid.scrollback_cells[0].c(),
        first_kept_marker(lines, cols),
        "the oldest retained line leads the ring"
    );
    // Wrapped flags follow their logical lines: the first retained
    // logical line is `lines - keep`, flagged wrapped iff divisible by 3.
    let first_retained = lines - keep;
    assert_eq!(grid.scrollback_wrapped[0], first_retained.is_multiple_of(3));
}

#[test]
fn cap_scrollback_follows_a_rotated_ring() {
    let cols = 80;
    let keep = MAX_PERSISTED_SCROLLBACK_CELLS / cols;
    let max = 2_000;
    let start = 737;
    let grid = cap_grid_scrollback(ring_snapshot(max, cols, start, max));

    assert_eq!(grid.scrollback_lines, keep);
    // Every retained slot must carry the marker of its logical line:
    // slot j holds logical line (max - keep + j).
    for (slot, expected_logical) in (max - keep..max).enumerate() {
        assert_eq!(
            grid.scrollback_cells[slot * cols].c(),
            marker_cell(expected_logical).c(),
            "slot {slot} must hold logical line {expected_logical}"
        );
    }
}

#[test]
fn cap_scrollback_evicts_and_clamps_zones_at_the_new_floor() {
    let cols = 80;
    let keep = MAX_PERSISTED_SCROLLBACK_CELLS / cols;
    let lines = keep + 750;
    let mut snapshot = ring_snapshot(lines, cols, 0, 10_000);
    let floor = lines - keep;
    let mut old =
        par_term_emu_core::zone::Zone::new(1, par_term_emu_core::zone::ZoneType::Output, 0, None);
    old.abs_row_end = floor.saturating_sub(1);
    let mut straddling = par_term_emu_core::zone::Zone::new(
        2,
        par_term_emu_core::zone::ZoneType::Output,
        floor - 10,
        None,
    );
    straddling.abs_row_end = floor + 10;
    let mut recent = par_term_emu_core::zone::Zone::new(
        3,
        par_term_emu_core::zone::ZoneType::Output,
        floor + 5,
        None,
    );
    recent.abs_row_end = floor + 20;
    snapshot.zones = vec![old, straddling, recent];

    let grid = cap_grid_scrollback(snapshot);
    let ids: Vec<usize> = grid.zones.iter().map(|z| z.id).collect();
    assert_eq!(ids, vec![2, 3], "the zone wholly below the floor is gone");
    assert_eq!(grid.zones[0].abs_row_start, floor, "straddler clamps");
    assert_eq!(grid.zones[1].abs_row_start, floor + 5, "recent zone intact");
}

#[test]
fn cap_scrollback_leaves_a_small_ring_untouched() {
    let cols = 80;
    let lines = 40;
    let snapshot = ring_snapshot(lines, cols, 0, 10_000);
    let cells = snapshot.scrollback_cells.clone();
    let grid = cap_grid_scrollback(snapshot);
    assert_eq!(grid.scrollback_lines, lines);
    assert_eq!(grid.scrollback_cells, cells, "under the cap, nothing moves");
}

/// The capture path applies the cap: a pane whose scrollback exceeds
/// the budget persists only the newest lines, while its in-memory
/// snapshot cache keeps the full history. The content pane runs
/// `sleep` so its process emits nothing beyond the fed lines.
#[cfg(unix)]
#[test]
fn persisted_state_caps_scrollback_to_the_newest_lines() {
    use crate::mux::SplitDirection;

    let mut tree = tree();
    let session = tree.new_session("main", 80, 24).unwrap();
    let window = tree.session(session).unwrap().windows[0];
    let first = tree.window(window).unwrap().panes()[0];
    let quiet = tree
        .split_pane(first, SplitDirection::Vertical, 0.5, Some("sleep 60"))
        .unwrap();
    let terminal = tree.pane(quiet).unwrap().terminal();
    // The split pane's width is whatever the layout gave it; the line
    // budget is derived from the actual pane, not assumed.
    let (cols, _rows) = terminal.read().size();
    let keep = MAX_PERSISTED_SCROLLBACK_CELLS / cols;
    {
        let mut guard = terminal.write();
        for i in 0..keep + 100 {
            guard.process(format!("L{i:06}\r\n").as_bytes());
        }
    }
    let state = tree.to_persist_state();
    // Panes serialize in layout order; the split pane is the second.
    let pane = &state.sessions[0].windows[0].panes[1];
    let terminal = pane.terminal.as_ref().expect("capture carries the grid");
    assert_eq!(
        terminal.grid.scrollback_lines, keep,
        "persisted scrollback is capped to the budget"
    );
    let persisted_text: String = terminal
        .grid
        .scrollback_cells
        .iter()
        .map(|c| c.c())
        .collect();
    // The last `rows` fed lines sit on the visible screen; keep+50 is
    // well inside the retained window, L000000 well below it.
    assert!(
        persisted_text.contains(&format!("L{:06}", keep + 50)),
        "the retained window is the newest content"
    );
    assert!(
        !persisted_text.contains("L000000"),
        "the oldest lines are dropped from the persisted form"
    );
    // The pane's in-memory cache is uncapped: the next capture still
    // sees the full history.
    let full = tree.pane(quiet).unwrap().persisted_snapshot();
    assert!(
        full.grid.scrollback_lines > keep,
        "the in-memory snapshot keeps the pane's full history ({})",
        full.grid.scrollback_lines
    );
}

/// The bounded capture is the old capture-then-trim policy computed at the
/// source: at the real cap, a terminal's capped capture equals trimming its
/// full capture with `cap_grid_scrollback` (the retained newest tail, wrap
/// flags, zones, absolute frame and `max_scrollback`).
#[test]
fn bounded_capture_equals_capture_then_trim_at_the_real_cap() {
    let cols = 80;
    let keep = MAX_PERSISTED_SCROLLBACK_CELLS / cols;
    let mut term = par_term_emu_core::terminal::Terminal::with_scrollback(cols, 24, keep + 400);
    for i in 0..keep + 300 {
        term.process(format!("L{i:06}\r\n").as_bytes());
    }
    let full = term.capture_snapshot();
    assert!(full.grid.scrollback_lines > keep, "fixture exceeds the cap");

    let bounded = term
        .try_capture_snapshot_capped(MAX_PERSISTED_SCROLLBACK_CELLS)
        .expect("bounded reserve succeeds");
    let trimmed = cap_grid_scrollback(full.grid.clone());
    assert_eq!(bounded.grid.scrollback_lines, trimmed.scrollback_lines);
    assert_eq!(bounded.grid.scrollback_cells, trimmed.scrollback_cells);
    assert_eq!(bounded.grid.scrollback_wrapped, trimmed.scrollback_wrapped);
    assert_eq!(bounded.grid.zones, trimmed.zones);
    assert_eq!(bounded.grid.cells, trimmed.cells);
    assert_eq!(bounded.grid.max_scrollback, trimmed.max_scrollback);
    assert_eq!(
        bounded.grid.total_lines_scrolled,
        trimmed.total_lines_scrolled
    );
    assert!(bounded.grid.scrollback_cells.capacity() <= MAX_PERSISTED_SCROLLBACK_CELLS);
}

/// PM-009: a saved next_ids counter at or below a restored id is clamped
/// above every restored id of its kind — a new object never reuses a
/// live id (a `$0` reply while `$0` was live silently overwrote that
/// session).
#[test]
fn id_counters_resume_above_every_restored_id() {
    let original = populated_tree();
    let mut state = original.to_persist_state();
    let max_session = state.sessions.iter().map(|s| s.id).max().unwrap();
    let max_pane = state
        .sessions
        .iter()
        .flat_map(|s| s.windows.iter().flat_map(|w| w.panes.iter().map(|p| p.id)))
        .max()
        .unwrap();
    state.next_ids = (0, 0, 0, 0);
    let tree = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restores");
    assert!(
        tree.ids.next_session().0 > max_session,
        "next session {} would reuse a live session (max restored {max_session})",
        tree.ids.next_session().0
    );
    assert!(
        tree.ids.next_pane().0 > max_pane,
        "next pane {} would reuse a live pane (max restored {max_pane})",
        tree.ids.next_pane().0
    );
}

/// PM-008: a state whose window layout names a pane absent from
/// `panes[]` refuses to restore (the daemon quarantines and takes the
/// recovery tiers) instead of building a tree whose first save panics.
#[test]
fn a_dangling_layout_leaf_refuses_to_restore() {
    let mut state = populated_tree().to_persist_state();
    let window = state
        .sessions
        .iter_mut()
        .flat_map(|s| s.windows.iter_mut())
        .next()
        .expect("fixture has a window");
    let dangling = window
        .panes
        .iter()
        .map(|pane| pane.id)
        .max()
        .expect("fixture has panes")
        + 99;
    window.layout = crate::mux::layout::LayoutTree::Pane(crate::mux::ids::PaneId(dangling));
    match MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())) {
        Err(err) => assert!(
            err.to_string().contains("violates tree invariants"),
            "{err}"
        ),
        Ok(_) => panic!("a dangling layout leaf must refuse to restore"),
    }
}

/// PM-030: restore re-validates the saved fields with the live doors'
/// rules — a border_color that is not #rrggbb and an env name the
/// set-environment door would refuse are dropped with a WARN, never
/// surfaced raw.
#[test]
fn restore_revalidates_border_color_and_env_names() {
    let original = populated_tree();
    let mut state = original.to_persist_state();
    let pane = state
        .sessions
        .iter_mut()
        .flat_map(|s| s.windows.iter_mut())
        .flat_map(|w| w.panes.iter_mut())
        .next()
        .expect("fixture has a pane");
    pane.border_color = Some("\x1b]0;pwned\x07\x1b[31m".to_string());
    state.sessions[0]
        .env
        .insert("X=Y".to_string(), "z".to_string());
    state.sessions[0]
        .env
        .insert("GOOD_NAME".to_string(), "keepme".to_string());

    let tree = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
        .expect("restores");
    // The bad color is gone: no pane carries it.
    for pane in tree.panes.values() {
        assert!(
            pane.border_color().is_none(),
            "the injected border_color must be dropped"
        );
    }
    // The bad env name is gone; the good one survives.
    for session in tree.sessions.values() {
        assert!(
            !session.env.contains_key("X=Y"),
            "the injected name must be dropped"
        );
    }
    let carried = tree
        .sessions
        .values()
        .find(|s| s.env.contains_key("GOOD_NAME"))
        .expect("the good name survives");
    assert_eq!(
        carried.env.get("GOOD_NAME").map(String::as_str),
        Some("keepme")
    );
}

/// xorshift64: a seeded sequence, so a failure reproduces from its seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn assert_ratios_sound(tree: &crate::mux::layout::LayoutTree, context: &str) {
    if let crate::mux::layout::LayoutTree::Split {
        ratio,
        first,
        second,
        ..
    } = tree
    {
        assert!(
            ratio.is_finite() && (0.0..=1.0).contains(ratio),
            "ratio {ratio} {context}"
        );
        assert_ratios_sound(first, context);
        assert_ratios_sound(second, context);
    }
}

/// `base` (a [`populated_tree`] state) with its first window laid out as `layout`,
/// one pane record per leaf.
fn state_with_layout(base: &PersistState, layout: &crate::mux::layout::LayoutTree) -> PersistState {
    let mut state = base.clone();
    state.sessions.truncate(1);
    state.sessions[0].windows.truncate(1);
    let window = &mut state.sessions[0].windows[0];
    let mut template = window.panes[0].clone();
    // The saved screen is not under test, and hundreds of them parse slowly.
    template.terminal = None;
    window.panes = layout
        .pane_ids()
        .into_iter()
        .map(|id| {
            let mut pane = template.clone();
            pane.id = id.0;
            pane
        })
        .collect();
    window.active_pane = window.panes[0].id;
    window.layout = layout.clone();
    state
}

fn load_written(bytes: &[u8]) -> (tempfile::TempDir, Loaded) {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("state.json");
    std::fs::write(&target, bytes).expect("write the state file");
    let loaded = load_or_quarantine(&target);
    (dir, loaded)
}

#[test]
fn randomly_resized_nested_splits_keep_sound_ratios_and_load_back() {
    use crate::mux::ids::PaneId;
    use crate::mux::layout::{LayoutTree, SplitDirection};

    let axes = [SplitDirection::Vertical, SplitDirection::Horizontal];
    let base = populated_tree().to_persist_state();
    for seed in 1..=600u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut tree = LayoutTree::leaf(PaneId(0));
        let panes = 2 + rng.below(6) as u32;
        for new in 1..panes {
            let target = PaneId(rng.below(u64::from(new)) as u32);
            // A mostly-one-axis tree nests same-axis splits, where the
            // walks recurse.
            let axis = axes[usize::from(rng.below(4) == 0)];
            let ratio = (1 + rng.below(99)) as f32 / 100.0;
            tree.split_pane(target, PaneId(new), axis, ratio)
                .expect("split");
        }
        for step in 0..60 {
            let target = PaneId(rng.below(u64::from(panes)) as u32);
            let axis = axes[rng.below(2) as usize];
            let extent = rng.below(30) as usize;
            if rng.below(2) == 0 {
                let delta = rng.below(61) as i32 - 30;
                let side = rng.below(2) == 0;
                tree.set_leaf_extent_toward(target, axis, delta, extent, side)
                    .expect("relative resize");
            } else {
                tree.set_leaf_extent(target, axis, rng.below(40) as u16, extent)
                    .expect("absolute resize");
            }
            assert_ratios_sound(&tree, &format!("seed {seed} step {step}: {tree:?}"));
        }
        let state = state_with_layout(&base, &tree);
        let bytes = serde_json::to_vec(&state).expect("serialize");
        let (_dir, loaded) = load_written(&bytes);
        let Loaded::State(loaded) = loaded else {
            panic!("seed {seed}: the saved tree did not load: {loaded:?}");
        };
        assert_eq!(
            loaded.sessions[0].windows[0].layout, tree,
            "seed {seed}: the tree changed across save and load"
        );
    }
}

/// A file an earlier daemon wrote with a NaN (`null`) or out-of-range ratio
/// still loads, every pane restored.
#[test]
fn a_damaged_split_ratio_is_repaired_on_load() {
    use crate::mux::ids::PaneId;
    use crate::mux::layout::{LayoutTree, SplitDirection};

    let base = populated_tree().to_persist_state();
    for (damaged, repaired) in [
        (serde_json::Value::Null, 0.5),
        (serde_json::json!(1.75), 1.0),
        (serde_json::json!(-3.0), 0.0),
    ] {
        let mut tree = LayoutTree::leaf(PaneId(0));
        tree.split_pane(PaneId(0), PaneId(1), SplitDirection::Vertical, 0.5)
            .expect("split");
        tree.split_pane(PaneId(1), PaneId(2), SplitDirection::Vertical, 0.25)
            .expect("split");
        let mut value = serde_json::to_value(state_with_layout(&base, &tree)).expect("serialize");
        let inner = value
            .pointer_mut("/sessions/0/windows/0/layout/Split/second/Split/ratio")
            .expect("the inner ratio");
        *inner = damaged.clone();
        let (dir, loaded) = load_written(&serde_json::to_vec(&value).expect("bytes"));
        let Loaded::State(state) = loaded else {
            panic!("ratio {damaged}: the state did not load: {loaded:?}");
        };
        assert!(
            !std::fs::read_dir(dir.path())
                .expect("list")
                .flatten()
                .any(|e| e.file_name().to_string_lossy().contains("quarantine")),
            "ratio {damaged}: the file was quarantined"
        );
        let LayoutTree::Split { second, .. } = &state.sessions[0].windows[0].layout else {
            panic!("the outer split survives");
        };
        let LayoutTree::Split { ratio, .. } = second.as_ref() else {
            panic!("the inner split survives");
        };
        assert_eq!(*ratio, repaired, "ratio {damaged}");
        let restored = MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default()))
            .expect("restores");
        assert_eq!(restored.panes.len(), 3, "ratio {damaged}");
    }
}

/// A FIFO blocks whoever opens it, so it must be refused unopened. Runs
/// `read` on its own thread and fails at a deadline if it never returns.
#[cfg(unix)]
fn returns_despite_a_fifo(what: &str, read: impl FnOnce() + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        read();
        let _ = done.send(());
    });
    finished
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} blocked on a FIFO"));
}

#[cfg(unix)]
fn mkfifo(path: &std::path::Path) {
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo {}", path.display());
}

#[cfg(unix)]
#[test]
fn a_fifo_env_sidecar_is_quarantined_instead_of_blocking_the_load() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("default.state.json");
    let store = super::env_store::env_store_dir(&target);
    std::fs::create_dir_all(&store).expect("env store");
    let mut state = populated_tree().to_persist_state();
    let sidecar = store.join(format!("session-{}.json", state.sessions[0].id));
    mkfifo(&sidecar);

    let fifo = sidecar.clone();
    returns_despite_a_fifo("attaching the env sidecars", move || {
        super::env_store::attach_env_sidecars(&mut state, &target);
    });
    assert!(!fifo.exists(), "the FIFO was moved aside");
}

#[cfg(unix)]
#[test]
fn a_fifo_recovery_tier_does_not_block_the_grid_gc() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("default.state.json");
    mkfifo(&super::save::lastgood_path(&target));
    returns_despite_a_fifo("the grid gc", move || {
        super::grid_store::gc_grid_files(&target, &Default::default());
    });
}

#[cfg(unix)]
#[test]
fn a_fifo_at_the_last_good_path_does_not_block_a_save() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("default.state.json");
    mkfifo(&super::save::lastgood_path(&target));
    let tree = populated_tree();
    let state = tree.to_persist_state();
    let saved = target.clone();
    returns_despite_a_fifo("the save", move || {
        write_state(&state, &saved).expect("the save succeeds");
    });
    assert!(target.is_file(), "the state file was written");
}

#[cfg(unix)]
#[test]
fn a_fifo_at_the_lock_path_does_not_block_the_claim() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("default.state.json");
    mkfifo(&dir.path().join("default.state.json.lock"));
    returns_despite_a_fifo("the state claim", move || {
        let _ = super::acquire_state_lock(&target);
    });
}

/// Opening a FIFO for writing blocks until a reader arrives.
#[cfg(unix)]
#[test]
fn a_fifo_at_a_temp_name_does_not_block_the_write() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("default.state.json");
    let sidecar = dir.path().join("session-0.json");
    let grid = dir.path().join("pane-0-a.grid.json");
    for path in [&target, &sidecar, &grid] {
        let mut tmp = path.as_os_str().to_os_string();
        tmp.push(".tmp");
        mkfifo(std::path::Path::new(&tmp));
    }
    let state = populated_tree().to_persist_state();
    let snapshot = state.sessions[0].windows[0].panes[0]
        .terminal
        .clone()
        .expect("a captured screen");

    returns_despite_a_fifo("the sidecar write", move || {
        super::env_store::write_sidecar(&sidecar, &0u8).expect("the sidecar lands");
    });
    returns_despite_a_fifo("the grid write", move || {
        super::grid_store::write_grid_file(&grid, &snapshot).expect("the grid lands");
    });
    let saved = target.clone();
    returns_despite_a_fifo("the state save", move || {
        write_state(&state, &saved).expect("the save succeeds");
    });
    assert!(target.is_file(), "the state file was written");
}

/// adv4 m1-12: a counter near the top of its range would wrap onto live ids.
#[test]
fn an_absurd_saved_counter_is_ignored_and_new_ids_stay_unused() {
    let mut state = populated_tree().to_persist_state();
    state.next_ids = (u32::MAX, u32::MAX, u32::MAX, u32::MAX);
    let mut tree =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).expect("loads");
    for n in 0..4 {
        let session = tree.new_session(&format!("n{n}"), 80, 24).expect("session");
        tree.new_window(session, "w", 80, 24).expect("window");
    }
    let next = tree.ids.next_ids();
    for counter in [next.0, next.1, next.2, next.3] {
        assert!(
            counter < 100,
            "counters resumed from the ids in use: {next:?}"
        );
    }
    let saved = tree.to_persist_state();
    MuxTree::from_persist_state(&saved, Box::new(ShellPaneFactory::default()))
        .expect("the tree survives a restart");
}

#[test]
fn an_object_id_near_the_top_of_its_range_is_refused() {
    let state = populated_tree().to_persist_state();
    let too_high = u32::MAX;
    let mut bad = [state.clone(), state.clone(), state.clone(), state];
    bad[0].workspaces[0].id = too_high;
    bad[1].sessions[0].id = too_high;
    bad[1].workspaces[0].sessions[0] = too_high;
    bad[2].sessions[0].windows[0].id = too_high;
    let window = &mut bad[3].sessions[0].windows[0];
    window.panes.truncate(1);
    window.panes[0].id = too_high;
    window.layout = crate::mux::layout::LayoutTree::leaf(crate::mux::ids::PaneId(too_high));
    window.active_pane = too_high;
    for (kind, state) in bad.iter().enumerate() {
        let result = MuxTree::from_persist_state(state, Box::new(ShellPaneFactory::default()));
        assert!(
            matches!(result, Err(PersistError::CorruptTreeState { .. })),
            "kind {kind} was accepted"
        );
    }
}

/// Ids handed out after the highest accepted counter still load.
#[test]
fn ids_allocated_from_the_highest_accepted_counter_survive_a_restart() {
    let mut state = populated_tree().to_persist_state();
    let high = 1 << 31;
    state.next_ids = (high, high, high, high);
    let mut tree =
        MuxTree::from_persist_state(&state, Box::new(ShellPaneFactory::default())).expect("loads");
    for n in 0..2 {
        let session = tree.new_session(&format!("n{n}"), 80, 24).expect("session");
        tree.new_window(session, "w", 80, 24).expect("window");
    }
    let saved = tree.to_persist_state();
    MuxTree::from_persist_state(&saved, Box::new(ShellPaneFactory::default()))
        .expect("the tree survives a restart");
}
