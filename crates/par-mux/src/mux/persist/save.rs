//! Saving: the two-phase tree capture (ARC-032), the scrollback cap, and
//! the atomic write with its last-good and snapshot-history tiers.

use super::format::{
    unix_ms, PersistAgentSession, PersistError, PersistPane, PersistSession, PersistState,
    PersistWindow, PersistWorkspace, PersistWorktreeLink, FORMAT_VERSION,
    MAX_PERSISTED_SCROLLBACK_CELLS,
};
use crate::mux::foreground::ProcessTable;
use crate::mux::ids::{PaneId, SessionId, WindowId, WorkspaceId};
use crate::mux::layout::LayoutTree;
use crate::mux::pane::{capped_snapshot_from_parts, PaneSnapshotParts};
use crate::mux::tree::MuxTree;
#[cfg(test)]
use par_term_emu_core::terminal::replay_snapshot::GridSnapshot;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Capture one pane's agent-session identity from its metadata, or `None`
/// when nothing the resume path can use is there: identity requires an id,
/// a path, or a reported invocation — an agent label alone is a pane
/// hook-claimed for state but carrying no session worth resuming.
fn agent_session_from_metadata(metadata: &HashMap<String, String>) -> Option<PersistAgentSession> {
    // Through the typed claim (ARC-113c): the same identity fields the
    // roster reads, parsed once. The argv re-renders compact — byte-identical
    // to what the report path stored, so the save format does not drift.
    let claim = crate::mux::hooks::AgentClaim::from_metadata(metadata)?;
    let session = PersistAgentSession {
        agent: claim.agent,
        session_id: claim.session_id,
        session_path: claim.session_path,
        source: claim.source,
        resume_argv: claim
            .resume_argv
            .map(|argv| serde_json::to_string(&argv).unwrap_or_default()),
        agent_pid: claim.agent_pid,
        superseded: claim.superseded,
        agent_cwd: None,
        state: claim.state,
        state_source: claim.state_source,
        message: claim.message,
        env: None,
    };
    (session.session_id.is_some()
        || session.session_path.is_some()
        || session.resume_argv.is_some())
    .then_some(session)
}

/// The conversation a claim names: its agent and session id or path.
fn conversation_of(session: &PersistAgentSession) -> Option<(String, String)> {
    let id = session
        .session_id
        .as_deref()
        .or(session.session_path.as_deref())?;
    Some((session.agent.clone(), id.to_string()))
}

/// The kept resume identity to save for `pane`: its agent never came up, so
/// the claim is gone although nothing ended the conversation. Dropped for
/// good once the agent is seen or another pane claims the conversation.
fn settle_kept(
    pane: &mut PaneCapture,
    table: &Option<ProcessTable>,
    claimants: &HashMap<(String, String), Vec<PaneId>>,
) -> Option<crate::mux::pane::KeptResume> {
    let mut slot = pane.kept_resume.lock();
    let kept = slot.as_ref()?;
    let seen = table
        .as_ref()
        .zip(pane.child_pid)
        .is_some_and(|(table, root)| {
            [
                Some(kept.session.agent.as_str()),
                pane.agent_label.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|agent| {
                table.agent_alive(root, agent) == crate::mux::foreground::Liveness::Matches
            })
        });
    let taken = conversation_of(&kept.session)
        .and_then(|key| claimants.get(&key))
        .is_some_and(|ids| ids.iter().any(|id| *id != pane.id));
    if seen || taken {
        *slot = None;
        return None;
    }
    if pane.dead || pane.agent_session.is_some() {
        return None;
    }
    slot.clone()
}

/// Fill `agent.env` for one captured pane — the OFF-LOCK half of the save
/// (ARC-032): the process-table snapshot and the per-agent exec-env read
/// (macOS `KERN_PROCARGS2`, Linux `/proc/<pid>/environ`) run here, after
/// the tree lock drops. The pid is the descendant walk's match (the pane's
/// direct child is usually the shell the agent ran under, whose exec env
/// can differ from the agent's own); the fresh read wins over the pane's
/// cached last-known env, which covers a read that fails (mid-exec, the
/// process just gone) and is keyed to the session identity it was read
/// under, so a relabeled pane never inherits another session's env. A
/// fresh read lands in the cache as the next save's fallback.
fn resolve_agent_env(
    table: &Option<crate::mux::foreground::ProcessTable>,
    agent: &mut PersistAgentSession,
    child_pid: Option<u32>,
    cache: &parking_lot::Mutex<Option<crate::mux::pane::AgentEnvSnapshot>>,
) {
    let identity = agent
        .session_id
        .clone()
        .or_else(|| agent.session_path.clone());
    let agent_pid = table
        .as_ref()
        .zip(child_pid)
        .and_then(|(table, root)| table.agent_pid(root, &agent.agent));
    // The resume cwd (card 01a1fb05c3): the AGENT process's own working
    // directory, not the shell's. An agent that moved itself into a
    // worktree leaves the pane's shell in the main checkout — the pane
    // cwd chain (OSC 7, child pid, spawn floor) never sees the move, and
    // a resume from there lands the session fenced out of its worktree.
    // Read off the same descendant walk the env read uses; a failed read
    // (process gone, platform gap) leaves `None` and the restore falls
    // back to the pane cwd.
    agent.agent_cwd = agent_pid
        .and_then(|pid| u32::try_from(pid).ok())
        .and_then(crate::mux::dir_check::live_cwd)
        .map(|dir| dir.to_string_lossy().into_owned());
    let fresh = agent_pid
        .and_then(crate::mux::foreground::read_env)
        .map(|env| {
            let env = super::format::strip_agent_env_for_persistence(env.into_iter().collect());
            *cache.lock() = Some(crate::mux::pane::AgentEnvSnapshot {
                env: env.clone(),
                agent: agent.agent.clone(),
                session: identity.clone(),
            });
            env
        });
    agent.env = fresh.or_else(|| {
        cache
            .lock()
            .clone()
            .filter(|snapshot| snapshot.agent == agent.agent && snapshot.session == identity)
            .map(|snapshot| snapshot.env)
    });
}

/// The collected-under-lock half of a tree save (ARC-032): the structure
/// plus per-pane capture handles, no pane payloads. Built by
/// [`MuxTree::collect_persist_capture`] while the tree lock is held (cheap
/// field reads only); [`PersistCapture::try_capture`] then finishes the save
/// after the lock drops. Bounded grid snapshots and per-pane cwd lookups
/// run without holding the tree lock.
pub struct PersistCapture {
    next_ids: (u32, u32, u32, u32),
    workspaces: Vec<WorkspaceCapture>,
    active_workspace: Option<WorkspaceId>,
    sessions: Vec<SessionCapture>,
    buffers: HashMap<String, String>,
    /// The tree's per-boot nonce, mixed into every pane's grid revision
    /// so no two daemon lives produce the same revision for different
    /// content (`grid_store`).
    nonce: String,
}

struct WorkspaceCapture {
    id: WorkspaceId,
    name: String,
    active: usize,
    sessions: Vec<SessionId>,
    respawn_last: bool,
    exit_action: Option<crate::mux::config::ExitAction>,
    restore_policy: Option<crate::mux::config::RestorePolicy>,
    worktree: Option<crate::mux::tree::WorktreeLink>,
}

struct SessionCapture {
    id: SessionId,
    name: String,
    active: usize,
    env: BTreeMap<String, String>,
    windows: Vec<WindowCapture>,
}

struct WindowCapture {
    id: WindowId,
    name: String,
    cols: u16,
    rows: u16,
    active_pane: PaneId,
    layout: LayoutTree,
    panes: Vec<PaneCapture>,
}

struct PaneCapture {
    id: PaneId,
    parts: PaneSnapshotParts,
    spawn_command: Option<String>,
    user_title: Option<String>,
    border_color: Option<String>,
    agent_session: Option<PersistAgentSession>,
    agent_launch_argv: Option<String>,
    child_pid: Option<u32>,
    agent_env: std::sync::Arc<parking_lot::Mutex<Option<crate::mux::pane::AgentEnvSnapshot>>>,
    dead: bool,
    exit_code: Option<i32>,
    restore_start_command: bool,
    unrestored: Option<std::sync::Arc<PersistPane>>,
    resumed_agent: bool,
    kept_resume: crate::mux::pane::KeptResumeSlot,
    /// The pane's claimed agent label.
    agent_label: Option<String>,
}

impl PersistCapture {
    /// Test seam: make the bounded scrollback capture of `pane` fail with a
    /// reserve error, so the abandon-whole-capture path is exercised
    /// deterministically (a real allocator refusal cannot be forced).
    #[cfg(all(test, unix))]
    pub(crate) fn inject_reserve_failure(&mut self, pane: PaneId) {
        for window in self
            .sessions
            .iter_mut()
            .flat_map(|session| session.windows.iter_mut())
        {
            for capture in window.panes.iter_mut().filter(|capture| capture.id == pane) {
                capture.parts.inject_reserve_failure = true;
            }
        }
    }

    /// Finish the capture off the tree lock: bounded pane snapshots and
    /// cwd resolution, with sessions sorted by id.
    ///
    /// Fails, having produced nothing, when a pane's bounded scrollback
    /// cannot be reserved: a caller that publishes only on `Ok` leaves the
    /// previous saved state untouched.
    pub fn try_capture(self) -> Result<PersistState, PersistError> {
        self.try_capture_with_table(crate::mux::foreground::ProcessTable::snapshot())
    }

    /// [`Self::try_capture`] for tests, where the bounded reservation of a
    /// small fixture cannot fail. Unlike the production path, the returned
    /// state has every pane's snapshot materialized: the save-path
    /// laziness (PM-014) is exercised through `save_capture`/`write_job`
    /// on a capture that kept its handles, while assertions that read
    /// pane content in memory get the shape a LOAD produces.
    #[cfg(test)]
    pub fn capture(self) -> PersistState {
        let mut state = self.try_capture().expect("test capture reserves");
        materialize_snapshots_for_test(&mut state);
        state
    }

    /// [`Self::try_capture_with_table`] for tests whose fixture cannot fail
    /// the bounded reservation, with the same test-side materialization as
    /// [`Self::capture`].
    #[cfg(test)]
    pub(crate) fn capture_with_table(self, table: Option<ProcessTable>) -> PersistState {
        let mut state = self
            .try_capture_with_table(table)
            .expect("test capture reserves");
        materialize_snapshots_for_test(&mut state);
        state
    }

    /// [`Self::capture`] with an explicit process table — the test seam
    /// (the real snapshot reads the host's process table; the gate's
    /// verdict must be deterministic in tests).
    pub(crate) fn try_capture_with_table(
        self,
        table: Option<ProcessTable>,
    ) -> Result<PersistState, PersistError> {
        let nonce = self.nonce;
        // The panes claiming each conversation, so a kept identity is not
        // written beside the claim of the pane that holds it now.
        let mut claimants: HashMap<(String, String), Vec<PaneId>> = HashMap::new();
        for pane in self
            .sessions
            .iter()
            .flat_map(|session| &session.windows)
            .flat_map(|window| &window.panes)
        {
            if let Some(key) = pane.agent_session.as_ref().and_then(conversation_of) {
                claimants.entry(key).or_default().push(pane.id);
            }
        }
        let mut workspaces: Vec<PersistWorkspace> = self
            .workspaces
            .into_iter()
            .map(|workspace| PersistWorkspace {
                id: workspace.id.0,
                name: workspace.name,
                active_session_index: workspace.active,
                respawn_last: workspace.respawn_last,
                exit_action: workspace.exit_action.map(|a| a.name().to_string()),
                restore_policy: workspace
                    .restore_policy
                    .map(crate::mux::config::RestorePolicy::name)
                    .map(str::to_string),
                worktree: workspace.worktree.as_ref().map(PersistWorktreeLink::from),
                sessions: workspace
                    .sessions
                    .into_iter()
                    .map(|session| session.0)
                    .collect(),
            })
            .collect();
        workspaces.sort_by_key(|workspace| workspace.id);
        let mut sessions: Vec<PersistSession> = self
            .sessions
            .into_iter()
            .map(|session| {
                Ok(PersistSession {
                    id: session.id.0,
                    name: session.name,
                    active_window_index: session.active,
                    env: session.env,
                    windows: session
                        .windows
                        .into_iter()
                        .map(|window| {
                            Ok(PersistWindow {
                                id: window.id.0,
                                name: window.name,
                                cols: window.cols,
                                rows: window.rows,
                                active_pane: window.active_pane.0,
                                layout: window.layout,
                                panes: window
                                    .panes
                                    .into_iter()
                                    .map(|mut pane| {
                                        // The resurrect gate (Paul, 2026-10-31): a
                                        // hook claim whose agent the process table
                                        // PROVES gone from the pane's tree must not
                                        // ride the save — restore would re-launch a
                                        // finished session. Mismatch only: Unknown
                                        // (Windows, unreadable argv, mid-exit race)
                                        // keeps the claim, the resume stays
                                        // best-effort. A held-dead pane skips the
                                        // gate: it never resumes (ARC-114), its
                                        // stale child pid proves nothing, and its
                                        // claim only carries identity for the
                                        // roster.
                                        if let Some(agent) =
                                            pane.agent_session.as_ref().filter(|_| !pane.dead)
                                        {
                                            let alive = table.as_ref().zip(pane.child_pid).map(
                                                |(table, root)| {
                                                    table.agent_alive(root, &agent.agent)
                                                },
                                            );
                                            let mut dead = matches!(
                                                alive,
                                                Some(crate::mux::foreground::Liveness::Mismatch)
                                            );
                                            // Identity liveness (hook v5's stamp, card
                                            // 01a1a765): a stamped pid provably gone
                                            // from the pane's tree marks the CLAIMED
                                            // session dead even when another
                                            // same-label agent runs in the pane — the
                                            // composition (no-release exit + refused
                                            // replacement reports) that resurrected a
                                            // dead transcript at restart. No stamp
                                            // (v4 hook, older save) or an unwalkable
                                            // tree keeps the label verdict above.
                                            if !dead {
                                                dead = agent.agent_pid.is_some_and(|pid| {
                                                    table.as_ref().zip(pane.child_pid).and_then(
                                                        |(table, root)| {
                                                            table.pid_in_tree(root, pid)
                                                        },
                                                    ) == Some(false)
                                                });
                                            }
                                            if dead {
                                                pane.agent_session = None;
                                                pane.agent_launch_argv = None;
                                            }
                                        }
                                        if let Some(agent) = &mut pane.agent_session {
                                            resolve_agent_env(
                                                &table,
                                                agent,
                                                pane.child_pid,
                                                &pane.agent_env,
                                            );
                                        }
                                        if let Some(record) =
                                            settle_kept(&mut pane, &table, &claimants)
                                        {
                                            pane.agent_session = Some(record.session);
                                            pane.agent_launch_argv = record.launch_argv;
                                        }
                                        // The scrollback is NOT copied here any more
                                        // (PM-014): the pane's capture handle rides
                                        // the in-memory state and the write
                                        // materializes its bounded snapshot one
                                        // pane at a time, so a flooded tree's save
                                        // peaks at one materialized grid instead
                                        // of every pane's. cwd stays a capture-time
                                        // read (before the handle moves) so a pane
                                        // that moves between capture and write
                                        // keeps the cwd it was captured with.
                                        let cwd = pane
                                            .parts
                                            .cwd()
                                            .map(|dir| dir.to_string_lossy().into_owned());
                                        let cwd_host = pane.parts.cwd_host();
                                        let resumed_agent =
                                            pane.resumed_agent && pane.agent_session.is_none();
                                        let mut saved = PersistPane {
                                            resumed_agent,
                                            id: pane.id.0,
                                            // The grid revision is filled by the
                                            // write from the same snapshot key the
                                            // snapshot is taken under, so a
                                            // revision name always matches its
                                            // file's bytes (card 01a1fa94ce7a).
                                            grid_rev: None,
                                            terminal: None,
                                            snapshot_parts: Some(pane.parts),
                                            spawn_command: pane.spawn_command,
                                            user_title: pane.user_title,
                                            border_color: pane.border_color,
                                            agent_session: pane.agent_session,
                                            agent_launch_argv: pane.agent_launch_argv,
                                            cwd,
                                            cwd_host,
                                            dead: pane.dead,
                                            exit_code: pane.exit_code,
                                            restore_start_command: pane.restore_start_command,
                                        };
                                        // A pane the restore could not spawn
                                        // keeps what the file said about its
                                        // process, so the next start retries it.
                                        if let Some(record) = pane.unrestored {
                                            saved.dead = record.dead;
                                            saved.resumed_agent = record.resumed_agent;
                                            saved.exit_code = record.exit_code;
                                            saved.spawn_command = record.spawn_command.clone();
                                            saved.agent_session = record.agent_session.clone();
                                            saved.agent_launch_argv =
                                                record.agent_launch_argv.clone();
                                            saved.cwd = record.cwd.clone();
                                            saved.cwd_host = record.cwd_host.clone();
                                            saved.restore_start_command =
                                                record.restore_start_command;
                                        }
                                        Ok(saved)
                                    })
                                    .collect::<Result<Vec<_>, PersistError>>()?,
                            })
                        })
                        .collect::<Result<Vec<_>, PersistError>>()?,
                })
            })
            .collect::<Result<Vec<_>, PersistError>>()?;
        sessions.sort_by_key(|session| session.id);

        Ok(PersistState {
            format_version: FORMAT_VERSION,
            saved_at_unix_ms: unix_ms(),
            next_ids: self.next_ids,
            workspaces,
            active_workspace: self.active_workspace.map(|id| id.0),
            sessions,
            buffers: self.buffers,
            persist_nonce: Some(nonce),
        })
    }
}

impl MuxTree {
    /// Capture the whole tree into its persisted form (D3.2) — the one-shot
    /// form of [`Self::collect_persist_capture`] + [`PersistCapture::try_capture`],
    /// for callers that do not hold the tree lock through the capture.
    pub fn try_to_persist_state(&self) -> Result<PersistState, PersistError> {
        self.collect_persist_capture().try_capture()
    }

    /// [`Self::try_to_persist_state`] for tests, where the bounded
    /// reservation of a small fixture cannot fail.
    #[cfg(test)]
    pub fn to_persist_state(&self) -> PersistState {
        let mut state = self.try_to_persist_state().expect("test capture reserves");
        materialize_snapshots_for_test(&mut state);
        state
    }

    /// The under-lock half of a save (ARC-032): structure and capture
    /// handles only. Pair with [`PersistCapture::try_capture`] after dropping
    /// the tree lock.
    pub fn collect_persist_capture(&self) -> PersistCapture {
        PersistCapture {
            next_ids: self.ids.next_ids(),
            nonce: self.persist_nonce.clone(),
            workspaces: self
                .workspaces
                .values()
                .map(|workspace| WorkspaceCapture {
                    id: workspace.id,
                    name: workspace.name.clone(),
                    active: workspace.active,
                    sessions: workspace.sessions.clone(),
                    respawn_last: workspace.respawn_last,
                    exit_action: workspace.exit_action,
                    restore_policy: workspace.restore_policy,
                    worktree: workspace.worktree.clone(),
                })
                .collect(),
            active_workspace: self.active_workspace,
            sessions: self
                .sessions
                .values()
                .filter_map(|session| {
                    let mut active = session.active;
                    let mut windows = Vec::with_capacity(session.windows.len());
                    for (index, window_id) in session.windows.iter().enumerate() {
                        match self.capture_window(*window_id) {
                            Some(window) => windows.push(window),
                            None if index < session.active => active -= 1,
                            None => {}
                        }
                    }
                    (!windows.is_empty()).then(|| SessionCapture {
                        id: session.id,
                        name: session.name.clone(),
                        active: active.min(windows.len() - 1),
                        env: session.env.clone(),
                        windows,
                    })
                })
                .collect(),
            buffers: self.buffers.clone(),
        }
    }

    /// Collect one window and its panes; panes serialize in layout order.
    /// PM-008: a layout leaf with no pane is dropped from the saved layout,
    /// since restore refuses the whole file for one. `None` when no leaf
    /// has a pane.
    fn capture_window(&self, window_id: WindowId) -> Option<WindowCapture> {
        let window = self
            .windows
            .get(&window_id)
            .expect("session window lists only hold live windows");
        if self.is_transient(window_id) {
            return None;
        }
        let mut layout = window.layout.clone();
        for pane_id in window.panes() {
            if !self.panes.contains_key(&pane_id) {
                log::warn!(
                    "par-mux: save skipped pane {}: its window layout names a pane that is not live",
                    pane_id.0
                );
                // Refused only for the last leaf.
                layout.remove_pane(pane_id).ok()?;
            }
        }
        let leaves = layout.pane_ids();
        let active_pane = if leaves.contains(&window.active) {
            window.active
        } else {
            leaves[0]
        };
        Some(WindowCapture {
            id: window.id,
            name: window.name.clone(),
            cols: window.cols,
            rows: window.rows,
            active_pane,
            layout,
            panes: leaves
                .into_iter()
                .filter_map(|pane_id| {
                    let pane = self.panes.get(&pane_id)?;
                    Some(PaneCapture {
                        id: pane_id,
                        parts: pane.snapshot_capture_parts(),
                        spawn_command: pane.spawn_command().map(str::to_string),
                        user_title: pane.user_title().map(str::to_string),
                        border_color: pane.border_color().map(str::to_string),
                        agent_session: agent_session_from_metadata(pane.metadata()),
                        agent_launch_argv: pane.metadata().get("agent_launch_argv").cloned(),
                        child_pid: pane.child_pid(),
                        agent_env: pane.agent_env_capture_handle(),
                        dead: pane.dead(),
                        exit_code: pane.exit_code(),
                        restore_start_command: pane.restore_start_command(),
                        unrestored: pane.unrestored.clone(),
                        resumed_agent: pane.resumed_agent,
                        kept_resume: std::sync::Arc::clone(&pane.kept_resume),
                        agent_label: pane.metadata().get("agent").cloned(),
                    })
                })
                .collect(),
        })
    }
}

/// Atomically persist `tree` to `target` (D3.3): serialize to
/// `<target>.tmp`, fsync, then rename over the target — a crash mid-save
/// leaves either the complete previous state or a leftover tmp the next
/// save overwrites, never a torn file. On Unix the file is created `0600`,
/// the same owner-only posture as the socket (D3.4).
///
/// Keep only the newest `MAX_PERSISTED_SCROLLBACK_CELLS` scrollback cells
/// of one grid snapshot, dropping the oldest lines. Test-only since the cap
/// moved to the source (`capped_snapshot_from_parts` bounds the copy while
/// capturing, both grids, the alternate screen included): this
/// capture-then-trim form is the policy oracle the bounded capture is
/// asserted equal to. The result is shaped
/// exactly like a younger grid that scrolled only the retained lines:
/// oldest-first contiguous payload (`cells.len() == lines * cols`) and the
/// original `max_scrollback`, so a restored pane still grows to its
/// configured depth. Zones are dropped and clamped at the new floor the
/// same way live eviction does in `push_rows_to_scrollback` — absolute rows
/// and `total_lines_scrolled` keep their frame.
#[cfg(test)]
pub(super) fn cap_grid_scrollback(mut grid: GridSnapshot) -> GridSnapshot {
    let cols = grid.cols;
    if cols == 0 || grid.scrollback_lines == 0 {
        return grid;
    }
    let keep_lines = (MAX_PERSISTED_SCROLLBACK_CELLS / cols).min(grid.scrollback_lines);
    if keep_lines == grid.scrollback_lines {
        return grid;
    }
    // The extraction below indexes the payload through the snapshot
    // invariants (`cells.len() == lines * cols`, `wrapped` one entry per
    // line, oldest first). A snapshot violating that shape is passed
    // through untrimmed rather than sliced on a guess.
    let physical_lines = grid.scrollback_cells.len() / cols;
    if physical_lines < grid.scrollback_lines || grid.scrollback_wrapped.len() != physical_lines {
        return grid;
    }
    let drop_lines = grid.scrollback_lines - keep_lines;
    // Lines are stored oldest-first in the flat payload, so dropping the
    // oldest `drop_lines` is a plain slice of consecutive rows.
    let physicals: Vec<usize> = (drop_lines..grid.scrollback_lines).collect();
    if physicals.iter().any(|&physical| physical >= physical_lines) {
        return grid;
    }
    let mut cells = Vec::with_capacity(keep_lines * cols);
    let mut wrapped = Vec::with_capacity(keep_lines);
    for physical in physicals {
        let base = physical * cols;
        cells.extend_from_slice(&grid.scrollback_cells[base..base + cols]);
        wrapped.push(grid.scrollback_wrapped[physical]);
    }
    grid.scrollback_cells = cells;
    grid.scrollback_wrapped = wrapped;
    grid.scrollback_lines = keep_lines;
    // Zone floor mirrors `evict_zones`: zones wholly below the retained
    // window are gone (a snapshot carries no evicted-zone list), and a
    // straddling zone clamps its start to the floor.
    let floor = grid.total_lines_scrolled.saturating_sub(keep_lines);
    grid.zones = grid
        .zones
        .iter()
        .filter(|zone| zone.abs_row_end >= floor)
        .cloned()
        .map(|mut zone| {
            if zone.abs_row_start < floor {
                zone.abs_row_start = floor;
            }
            zone
        })
        .collect();
    grid
}

/// What triggered a save — decides how the last-good snapshot is treated
/// (see [`write_job`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOrigin {
    /// A successful mutating command. The honest current state, whatever it
    /// holds: pane-bearing updates the snapshot, deliberately empty (the
    /// last pane `kill-pane`d) clears it so the next start is fresh.
    Command,
    /// The reaper noticed a pane's child exited on its own. Never touches
    /// the snapshot — a burst of pane deaths (reboot/logout SIGHUPs the
    /// panes before the daemon's own stop) must not degrade it.
    Reap,
    /// The final save on a requested shutdown. Pane-bearing updates the
    /// snapshot; empty leaves it alone, because the emptiness may be the
    /// race above rather than the user's intent.
    Shutdown,
    /// The final save of an exit-when-empty daemon: zero sessions or every
    /// pane dead (attached clients do not count), held past the grace with no
    /// shutdown signal received. An empty tree clears the snapshot (the
    /// user closed everything, so the next start is fresh). An all-dead
    /// tree is pane-bearing and refreshes it, so the next start respawns
    /// those panes (MUX.md, Pane Reaping).
    ShutdownEmpty,
}

/// The synchronous entry the shutdown save and tests use; the per-command
/// path captures a [`PersistState`] under the tree lock and hands it to the
/// server's persist worker, which writes through [`write_job`] off the
/// lock.
pub fn save_to(tree: &MuxTree, target: &Path) -> Result<(), PersistError> {
    write_job(SaveOrigin::Shutdown, &tree.try_to_persist_state()?, target)
}

/// [`save_to`] with an explicit origin. The whole save — capture, cwd
/// syscalls, serialization, fsync — runs while the caller holds `tree`;
/// a caller with the tree behind a mutex should prefer [`save_off_lock`].
#[deprecated(
    since = "0.58.1",
    note = "holds the tree lock across fsync; use save_off_lock (ARC-119)"
)]
pub fn save_to_with_origin(
    tree: &MuxTree,
    target: &Path,
    origin: SaveOrigin,
) -> Result<(), PersistError> {
    write_job(origin, &tree.try_to_persist_state()?, target)
}

/// Save a mutex-held tree with the lock held only for the cheap structure
/// read (ARC-119): collect the capture handles under the lock, drop it,
/// then take the snapshots, resolve cwds, serialize and fsync off it — the
/// discipline every other save already follows. A wedged filesystem during
/// the final save no longer holds the tree mutex the reap tick and late
/// client commands share. A command that lands between the capture and the
/// write is not in this save, as with the periodic path.
pub fn save_off_lock(
    tree: &parking_lot::Mutex<MuxTree>,
    target: &Path,
    origin: SaveOrigin,
) -> Result<(), PersistError> {
    let capture = tree.lock().collect_persist_capture();
    save_capture(capture, origin, target)
}

/// Finish `capture` and land it. The capture completes before any file is
/// touched, so a capture failure returns here with the previous state file,
/// last-good copy, history and sidecars exactly as they were.
pub(crate) fn save_capture(
    capture: PersistCapture,
    origin: SaveOrigin,
    target: &Path,
) -> Result<(), PersistError> {
    write_job(origin, &capture.try_capture()?, target)
}

/// Serialize and atomically land one already-captured state with the
/// default (command) snapshot semantics — the library-callers' entry.
pub fn write_state(state: &PersistState, target: &Path) -> Result<(), PersistError> {
    write_job(SaveOrigin::Command, state, target)
}

/// Serialize and atomically land one already-captured state (D3.3): write to
/// `<target>.tmp`, fsync, then rename over the target, then maintain the
/// last-good snapshot per `origin`. No tree access — callable from a thread
/// that holds no locks. Clones `state` and defers to
/// `save_owned_state`; the daemon's persist worker calls the owned form
/// directly, so the hot path never pays the clone (PM-014).
///
/// Env never rides the file (card 01a1fa94a26c): every env map is first
/// split out and landed in the sidecar store beside `target`, and the
/// serialized state carries none of it. Sidecars land BEFORE the main
/// rename — the new file is the commit point of the env it references —
/// and a GC pass after the rename drops sidecars the state no longer owns.
pub fn write_job(
    origin: SaveOrigin,
    state: &PersistState,
    target: &Path,
) -> Result<(), PersistError> {
    save_owned_state(origin, state.clone(), target)
}

/// Consume one captured state and land it (PM-014): the same write
/// [`write_job`] documents, without the full-state copy. Env sidecars and
/// grid files stream out of `state` in place, and each pane's bounded
/// snapshot is materialized from its capture handle one pane at a time —
/// a flooded tree's save peaks at one materialized grid instead of every
/// pane's at once. A failure after grid files have landed leaves the
/// state file, last-good copy, history and env sidecars untouched; at
/// most orphan grid files remain, each named exactly as a retry names
/// it, so the retry skips rewriting them and the next successful save's
/// GC reclaims them.
pub(crate) fn save_owned_state(
    origin: SaveOrigin,
    mut state: PersistState,
    target: &Path,
) -> Result<(), PersistError> {
    if let Some(parent) = target.parent() {
        // A state dir deleted while the daemon ran must not be resurrected
        // by the final save (the measured case: a script's
        // `--stop; rm -rf state; start` — the --stop reply lands ~2.5 s
        // before the process exits, and the save-on-exit used to re-create
        // the deleted dir inside that window). A shutdown-family save
        // whose target dir is gone respects the deletion; earlier saves of
        // a live daemon keep creating the dir (the daemon owns its state
        // until the exit), and a cold start's first save creates it as
        // always.
        if matches!(origin, SaveOrigin::Shutdown | SaveOrigin::ShutdownEmpty) && !parent.exists() {
            par_term_emu_core::debug_error!(
                "MUX",
                "state dir deleted while running; shutdown save skipped: {}",
                parent.display()
            );
            return Ok(());
        }
        super::state_file::create_private_dir_all(parent)?;
    }
    // Env first (card 01a1fa94a26c): the strip is in place, so no copy of
    // the captured payloads is ever made on this path.
    let extracted = super::env_store::split_env_out_of(&mut state);
    let keep = super::env_store::write_env_records(target, &extracted)?;
    // Grids stream one pane at a time (card 01a1fa94ce7a, PM-014): the
    // metadata file carries references only. Grid files land before the
    // main rename — like the env sidecars, the new file is the commit
    // point of what it references — and unchanged revisions are skipped
    // by name.
    let keep_grids = write_grids_streaming(target, &mut state)?;
    let mut tmp = target.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);

    // Owner-only from creation, not chmod-after: the file holds pane
    // content, and a create-then-chmod leaves a umask-readable window. On
    // Windows the file inherits the owner-only ACL of the user-profile
    // state directory.
    let file = {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        super::read::clear_non_regular(&tmp);
        options.open(&tmp)?
    };
    // Buffer the encoder: `to_writer` into a bare File issues one write
    // syscall per JSON fragment, and a scrollback-heavy state (hundreds of
    // thousands of cells) spends minutes in those syscalls — measured
    // 2026-09-22 as the whole of a 122 s final save of a 136 MB state.
    let mut writer = std::io::BufWriter::new(file);
    serde_json::to_writer(&mut writer, &state)?;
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

    // A save that leaves an existing last-good copy as it was also leaves
    // the env files that copy names.
    let keeps_lastgood = lastgood_path(target).exists()
        && (origin == SaveOrigin::Reap
            || (origin == SaveOrigin::Shutdown && !state_has_panes(&state)));
    fs::rename(&tmp, target)?;
    maintain_lastgood(origin, &state, target);
    maintain_snapshot_history(origin, &state, target);
    // Sidecar GC runs AFTER the recovery tiers update, so it sees what
    // they now reference: a revision the new lastgood superseded is
    // collectable this pass, one it still names is not.
    if keeps_lastgood {
        super::env_store::remove_env_temps(target);
    } else {
        super::env_store::gc_env_sidecars(target, &keep);
    }
    super::grid_store::gc_grid_files(target, &keep_grids);
    Ok(())
}

/// Test-only counterpart of the write-side streaming: materialize every
/// deferred handle into `terminal` + `grid_rev`, so assertions can read
/// pane content from an in-memory capture the way a load would present
/// it. The production path never calls this (PM-014 keeps the write lazy).
#[cfg(test)]
fn materialize_snapshots_for_test(state: &mut PersistState) {
    let nonce = state.persist_nonce.clone().unwrap_or_default();
    for session in &mut state.sessions {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                if let Some(parts) = pane.snapshot_parts.take() {
                    pane.grid_rev = Some(grid_revision(&nonce, &parts));
                    pane.terminal = Some(
                        capped_snapshot_from_parts(&parts, MAX_PERSISTED_SCROLLBACK_CELLS)
                            .expect("test capture reserves"),
                    );
                }
            }
        }
    }
}

/// The revision naming the grid file of the capture `parts`.
fn grid_revision(nonce: &str, parts: &PaneSnapshotParts) -> String {
    let (generation, cols, rows) = parts.snapshot_key();
    format!("{nonce}-{}-{generation}x{cols}x{rows}", parts.instance())
}

/// Materialize and land every pane's grid file, one pane at a time
/// (PM-014). A pane whose capture carries a live handle snapshots from it
/// at write time, under the revision the capture's key names; a pane
/// already carrying a materialized snapshot (a borrowed `write_job`
/// clone) uses it with its captured revision. A pane's generation only
/// advances when its content does, and the revision also names which
/// pane instance it counts for, so the same revision name always
/// implies the same bytes. Trailing blank
/// cells are truncated exactly as `split_grids_out_of` truncated them.
fn write_grids_streaming(
    target: &Path,
    state: &mut PersistState,
) -> Result<std::collections::HashSet<String>, PersistError> {
    let mut keep = std::collections::HashSet::new();
    let dir = super::grid_store::grid_store_dir(target);
    super::state_file::create_private_dir_all(&dir)?;
    // The nonce outlives the loop borrow: cloned once, read per pane.
    let nonce = state
        .persist_nonce
        .clone()
        .expect("a capture carrying snapshot handles carries its nonce");
    for session in &mut state.sessions {
        for window in &mut session.windows {
            for pane in &mut window.panes {
                let (rev, mut snapshot) = match pane.snapshot_parts.take() {
                    Some(parts) => {
                        let snapshot =
                            capped_snapshot_from_parts(&parts, MAX_PERSISTED_SCROLLBACK_CELLS)
                                .map_err(|source| PersistError::CaptureAlloc {
                                    pane: pane.id,
                                    source,
                                })?;
                        (Some(grid_revision(&nonce, &parts)), snapshot)
                    }
                    None => match pane.terminal.take() {
                        Some(snapshot) => (pane.grid_rev.clone(), snapshot),
                        None => continue,
                    },
                };
                let rev = rev.expect("a materialized pane names its revision");
                let blank = par_term_emu_core::cell::Cell::default();
                for grid in [&mut snapshot.grid, &mut snapshot.alt_grid] {
                    let len = grid
                        .cells
                        .iter()
                        .rposition(|cell| *cell != blank)
                        .map_or(0, |i| i + 1);
                    grid.cells.truncate(len);
                }
                let name = super::grid_store::grid_file_name(pane.id, &rev);
                let path = dir.join(&name);
                if !path.exists() {
                    super::grid_store::write_grid_file(&path, &snapshot)?;
                }
                keep.insert(name);
                pane.grid_rev = Some(rev);
            }
        }
    }
    Ok(keep)
}
/// The snapshot sibling a pane-bearing save keeps beside the state file.
pub(super) fn lastgood_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".lastgood");
    PathBuf::from(name)
}

/// Whether the state holds a pane anywhere — the difference between "the
/// tree shrank" and "the tree is gone".
pub(super) fn state_has_panes(state: &PersistState) -> bool {
    state
        .sessions
        .iter()
        .any(|s| s.windows.iter().any(|w| !w.panes.is_empty()))
}

/// Keep `<target>.lastgood` at the newest state the user would want
/// resurrected, per the [`SaveOrigin`] matrix. Best-effort: a failure here
/// leaves the snapshot stale or absent, never the main save damaged.
fn maintain_lastgood(origin: SaveOrigin, state: &PersistState, target: &Path) {
    if origin == SaveOrigin::Reap {
        return;
    }
    let lastgood = lastgood_path(target);
    if state_has_panes(state) {
        // The copy opens an existing destination, which blocks on a FIFO.
        if fs::metadata(&lastgood).is_ok_and(|meta| !meta.is_file()) {
            log::warn!(
                "par-mux: last-good snapshot {} is not a regular file; not updated",
                lastgood.display()
            );
        } else if let Err(err) = fs::copy(target, &lastgood) {
            log::warn!(
                "par-mux: last-good snapshot update to {} failed: {err}",
                lastgood.display()
            );
        }
    } else if matches!(origin, SaveOrigin::Command | SaveOrigin::ShutdownEmpty) {
        // Deliberately empty (kill-pane of the last pane, or the daemon
        // exiting because everything closed): the next start must be fresh,
        // not a resurrection — the history snapshots clear with it, or they
        // would resurrect through the side door the lastgood removal closed
        // (pinned by a_command_empty_save_clears_the_last_good_snapshot).
        let _ = fs::remove_file(&lastgood);
        for stale in kept_snapshots(target) {
            let _ = fs::remove_file(stale);
        }
    }
    // An empty Shutdown save leaves the snapshot alone — the emptiness may
    // be the reboot race, not the user's intent.
}

/// Snapshot history (herdr's `session-snapshots/`, `SNAPSHOT_INTERVAL`
/// and `SNAPSHOT_LIMIT` as measured there): every pane-bearing save that
/// lands at least [`SNAPSHOT_INTERVAL`] after the newest kept snapshot
/// copies the state file into `snapshots/` beside it, newest-last, capped
/// at [`SNAPSHOT_LIMIT`]. Unlike herdr's layout-fingerprint dedupe, the
/// throttle alone decides: par-mux's state embeds live screens, so
/// successive saves are never layout-identical in bytes, and the interval
/// is the bound that matters.
const SNAPSHOT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
pub(super) const SNAPSHOT_LIMIT: usize = 48;

/// Where `target`'s history snapshots live: `snapshots/` beside it.
fn snapshots_dir(target: &Path) -> PathBuf {
    target
        .parent()
        .map(|parent| parent.join("snapshots"))
        .unwrap_or_else(|| PathBuf::from("snapshots"))
}

/// The kept snapshots for `target`, oldest first (the `<unix_ms>.state.json`
/// names sort lexically while every name carries the same digit count).
pub(super) fn kept_snapshots(target: &Path) -> Vec<PathBuf> {
    let stem = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let Ok(entries) = fs::read_dir(snapshots_dir(target)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(&format!("{stem}-")) && name.ends_with(".state.json")
                })
        })
        .collect();
    paths.sort();
    paths
}

/// The history tier of a save: throttled, pane-bearing states only, best
/// effort — a snapshot failure warns and never fails the save itself.
fn maintain_snapshot_history(origin: SaveOrigin, state: &PersistState, target: &Path) {
    if origin == SaveOrigin::Reap || !state_has_panes(state) {
        return;
    }
    if let Err(err) = maintain_snapshot_history_in(target, SNAPSHOT_INTERVAL, SNAPSHOT_LIMIT) {
        log::warn!(
            "par-mux: snapshot history update beside {} failed: {err}",
            target.display()
        );
    }
}

/// [`maintain_snapshot_history`] with injectable throttle and cap (tests).
pub(super) fn maintain_snapshot_history_in(
    target: &Path,
    interval: std::time::Duration,
    keep: usize,
) -> std::io::Result<()> {
    let existing = kept_snapshots(target);
    if let Some(newest) = existing.last() {
        let modified = fs::metadata(newest)?.modified()?;
        if SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age < interval)
        {
            return Ok(());
        }
    }
    let dir = snapshots_dir(target);
    super::state_file::create_private_dir_all(&dir)?;
    let stem = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    fs::copy(
        target,
        dir.join(format!("{stem}-{:.0}.state.json", unix_ms())),
    )?;
    let excess = kept_snapshots(target);
    if excess.len() > keep {
        for stale in &excess[..excess.len() - keep] {
            fs::remove_file(stale)?;
        }
    }
    Ok(())
}
