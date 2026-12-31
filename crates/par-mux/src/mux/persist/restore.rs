//! Restoring: reading the state file through its recovery tiers
//! (quarantine, last-good, snapshot history) and rebuilding a tree from it
//! (D3.5: a pane's terminal is restored before its process starts).

use super::format::{
    clamp_restored_cell_clusters, clamp_restored_grid_dims, clamp_restored_window_size, unix_ms,
    PersistAgentSession, PersistError, PersistPane, PersistSession, PersistState, PersistWindow,
    FORMAT_VERSION, RESTORABLE_FORMAT_VERSIONS,
};
use super::read::{parse_state_json, read_state_bytes};
use super::save::{kept_snapshots, lastgood_path, state_has_panes};
use crate::mux::agent_resume::resume_invocation;
use crate::mux::dir_check::DirState;
use crate::mux::ids::{IdAllocator, PaneId, SessionId, WindowId, WorkspaceId};
use crate::mux::pane::{PaneFactory, SpawnContext, TerminalSeed};
use crate::mux::tree::{MuxSession, MuxTree, MuxWindow, MuxWorkspace};
use par_term_emu_core::terminal::{ObserverDispatchBatch, Terminal};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

impl MuxTree {
    /// Rebuild a tree from persisted state (D3.5): each live pane's terminal
    /// is restored from the snapshot before its replacement process starts, so
    /// process startup bytes never overwrite restored content and are not
    /// overwritten by it. A pane persisted held-dead gets a processless pane
    /// (ARC-114), restored after it is built.
    ///
    /// Held-dead entries are honored against the CURRENT exit action
    /// (the workspace's own, else `crate::mux::config::daemon_exit_action`):
    /// `remove` drops them, `hold` and `shell` restore them held-dead —
    /// `respawn-pane` available. The
    /// [`Self::from_persist_state_with_policy`] form pins the decision for
    /// tests.
    ///
    /// The id allocator resumes from the persisted counters, so restored
    /// panes keep their `%N` identities and new panes do not collide.
    pub fn from_persist_state(
        state: &PersistState,
        factory: Box<dyn PaneFactory>,
    ) -> Result<MuxTree, PersistError> {
        Self::from_persist_state_with_policy(
            state,
            factory,
            crate::mux::config::daemon_exit_action() != crate::mux::config::ExitAction::Remove,
            // Test/embedder form: the resume-append table pins blank here;
            // the daemon boots through `_with_policy` with the resolved
            // table, so no test inherits the host's config entries. The
            // resume prompt pins empty the same way: no injected turn.
            &crate::mux::config::AgentAppend::default(),
            "",
        )
    }

    /// [`Self::from_persist_state`] with the daemon's default exit action
    /// pinned as `default_keeps_dead`. A persisted dead entry whose
    /// workspace's action (else that default) is `remove` is dropped through
    /// the kill-pane cascade, so a window whose last pane was dead closes and
    /// an emptied session (and workspace) go with it; any other entry is
    /// restored held-dead exactly as ARC-114 defined.
    pub fn from_persist_state_with_policy(
        state: &PersistState,
        factory: Box<dyn PaneFactory>,
        default_keeps_dead: bool,
        agent_append: &crate::mux::config::AgentAppend,
        agent_resume_prompt: &str,
    ) -> Result<MuxTree, PersistError> {
        if !RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version) {
            return Err(PersistError::UnsupportedVersion {
                found: state.format_version,
                supported: FORMAT_VERSION,
            });
        }
        check_tree(state)?;

        let mut panes: HashMap<PaneId, crate::mux::pane::MuxPane> = HashMap::new();
        let mut failures = 0;
        // Each session with its windows in order; linked into the tree
        // through `MuxTree::insert_window` below, which maintains the
        // reverse indexes (ARC-096).
        let mut sessions: Vec<(MuxSession, Vec<MuxWindow>)> = Vec::new();
        // Panes whose persisted cwd was gone at restore — they spawned in
        // home and get a visible note after their content is restored.
        let mut cwd_fallbacks: HashMap<u32, String> = HashMap::new();
        let mut note_batches = Vec::new();
        // Panes restored before their process started, and what that deferred.
        let mut seeded = HashMap::new();
        // The live conversations already resumed by an earlier pane of this
        // restore, keyed by agent and conversation, with the pane that won.
        let mut resumed_in: HashMap<(String, String), u32> = HashMap::new();

        // Each session's workspace restore policy, read before the pane
        // loop: panes spawn before `restore_workspaces` re-links the
        // workspaces, so the policy travels by session id. An unknown
        // spelling (a hand-edited file) degrades to the default.
        let mut policy_of_session: HashMap<u32, crate::mux::config::RestorePolicy> = HashMap::new();
        for workspace in &state.workspaces {
            let Some(policy) = workspace
                .restore_policy
                .as_deref()
                .and_then(crate::mux::config::RestorePolicy::parse)
            else {
                continue;
            };
            for session_id in &workspace.sessions {
                policy_of_session.insert(*session_id, policy);
            }
        }
        // `none` disables restore of the workspace's panes entirely: the
        // workspace itself still restores (empty), its sessions never do.
        let no_restore: std::collections::HashSet<u32> = policy_of_session
            .iter()
            .filter(|(_, policy)| **policy == crate::mux::config::RestorePolicy::NoRestore)
            .map(|(session_id, _)| *session_id)
            .collect();

        // Every saved directory is checked before any pane spawns, all at
        // once: a mount that does not answer must not keep the daemon from
        // starting, and checks in sequence would outlast the wait for it.
        let dirs = crate::mux::dir_check::check_dirs(
            state
                .sessions
                .iter()
                .filter(|session| !no_restore.contains(&session.id))
                .flat_map(|session| &session.windows)
                .flat_map(|window| &window.panes)
                .flat_map(saved_dirs)
                .map(Path::to_path_buf),
        );

        for session in &state.sessions {
            if no_restore.contains(&session.id) {
                continue;
            }
            // PM-030: the saved environment re-validates with the
            // set-environment name rule; a name the live door would
            // refuse (X=Y, control bytes, non-portable grammar) is
            // dropped with a WARN instead of reaching the pane child.
            let mut dropped_env = 0usize;
            let (env, dropped) = {
                let mut clean = session.env.clone();
                clean.retain(|name, _| {
                    let keep = crate::mux::command::validate_env_name(name, "restore").is_ok();
                    if !keep {
                        dropped_env += 1;
                    }
                    keep
                });
                (clean, dropped_env)
            };
            if dropped > 0 {
                log::warn!(
                    "par-mux: session {} had {dropped} invalid environment name(s); \
                     they are dropped (the live door would have refused them)",
                    session.id
                );
            }
            // The cleaned copy shadows the file's session for everything
            // below (MuxSession env, pane spawn env).
            let session = &{
                let mut cleaned = session.clone();
                cleaned.env = env;
                cleaned
            };
            let mut session_windows = Vec::with_capacity(session.windows.len());
            for window in &session.windows {
                // The state file is untrusted input: the window size feeds
                // the factory's grid allocation, so it is clamped before it
                // reaches one — the same bounds a live client's size
                // request is held to.
                let (cols, rows) = clamp_restored_window_size(window.cols, window.rows);
                for pane in &window.panes {
                    // One conversation resumes in one pane (card
                    // 01a256cf): a later pane claiming the same live
                    // conversation restores as a plain shell instead.
                    let demoted = match resumed_conversation(pane) {
                        Some(key) => match resumed_in.get(&key) {
                            Some(winner) => Some(demote_duplicate_claim(pane, *winner)),
                            None => {
                                resumed_in.insert(key, pane.id);
                                None
                            }
                        },
                        None => None,
                    };
                    // A claim persisted superseded (card 01a25c88) resumes
                    // nothing: `spawn_restored_pane` gates every resume
                    // path on the flag; this note tells the user the pane
                    // came back as a shell.
                    let superseded_note = claim_superseded(pane).then(|| {
                        "\r\npar-mux: this pane's agent claim was \
                         superseded by another pane; restored as a shell\r\n"
                            .to_string()
                    });
                    let late_note = [
                        demoted.as_ref().map(|(_, note)| note.as_str()),
                        superseded_note.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<String>();
                    let created = spawn_restored_pane(
                        factory.as_ref(),
                        session,
                        window.id,
                        demoted.as_ref().map_or(pane, |(demoted, _)| demoted),
                        (cols, rows),
                        policy_of_session.get(&session.id).copied(),
                        agent_append,
                        agent_resume_prompt,
                        &dirs,
                        &mut cwd_fallbacks,
                        &late_note,
                    );
                    let mut created = match created {
                        Ok(created) => created,
                        Err(err) => {
                            // Dropping a pane leaves the rest of its
                            // process group running.
                            for pane in panes.values_mut() {
                                let _ = pane.kill();
                            }
                            return Err(err);
                        }
                    };
                    let mut held_because = None;
                    if let Some(error) = created.restore_error.take() {
                        failures += 1;
                        let error = error.to_string();
                        log::warn!(
                            "par-mux: pane %{} could not be restored ({error}); it is held \
                             dead and its saved state is kept for the next start",
                            pane.id
                        );
                        let mut record = pane.clone();
                        record.terminal = None;
                        held_because = Some(error);
                        created.pane.unrestored = Some(std::sync::Arc::new(record));
                    }
                    if let Some((_, note)) = demoted {
                        cwd_fallbacks.entry(pane.id).or_default().push_str(&note);
                    }
                    if let Some(note) = superseded_note {
                        cwd_fallbacks.entry(pane.id).or_default().push_str(&note);
                    }
                    // The failure notice goes last: a screen that already
                    // ends with it gets no second copy of any note.
                    if let Some(error) = held_because {
                        if ends_with_retry_notice(pane) {
                            cwd_fallbacks.remove(&pane.id);
                        } else {
                            cwd_fallbacks.entry(pane.id).or_default().push_str(&format!(
                                "\r\npar-mux: this pane could not be restored ({}); its saved \
                                 state is kept and {RETRY_NOTICE_END}\r\n",
                                crate::mux::strip_controls(&error)
                            ));
                        }
                    }
                    if let Some(batches) = created.seeded.take() {
                        seeded.insert(PaneId(pane.id), batches);
                    }
                    panes.insert(PaneId(pane.id), created.pane);
                }
                for pane in &window.panes {
                    let restored = panes.get(&PaneId(pane.id)).expect("just inserted above");
                    note_batches.extend(match seeded.remove(&PaneId(pane.id)) {
                        Some(batches) => batches,
                        None => restore_pane_screen(restored, pane, &cwd_fallbacks),
                    });
                }
                session_windows.push(restored_window(window, cols, rows));
            }
            sessions.push((
                MuxSession {
                    id: SessionId(session.id),
                    name: crate::mux::strip_controls(&session.name).into_owned(),
                    windows: Vec::new(),
                    active: session.active_window_index,
                    env: {
                        let mut env = session.env.clone();
                        env.retain(|name, value| {
                            crate::mux::command::validate_env_size(name, value, "restore").is_ok()
                        });
                        env
                    },
                },
                session_windows,
            ));
        }

        let mut tree = MuxTree::new(factory);
        for batch in note_batches {
            tree.defer_observer_batch(batch);
        }
        // PM-009: a saved counter at or below a restored id would hand a
        // live id to the next new object — a new session resuming `$0`
        // while `$0` was live silently overwrote it, orphaned its pane
        // process, and persisted the duplicate. Clamp every counter above
        // every restored id of its kind.
        let max_workspace_id = state.workspaces.iter().map(|w| w.id).max().unwrap_or(0);
        let max_session_id = state.sessions.iter().map(|s| s.id).max().unwrap_or(0);
        let max_window_id = state
            .sessions
            .iter()
            .flat_map(|s| s.windows.iter().map(|w| w.id))
            .max()
            .unwrap_or(0);
        let max_pane_id = state
            .sessions
            .iter()
            .flat_map(|s| s.windows.iter().flat_map(|w| w.panes.iter().map(|p| p.id)))
            .max()
            .unwrap_or(0);
        // A counter that use cannot reach is damage, and resuming from it
        // would wrap onto live ids.
        let resume = |kind: &str, saved: u32, highest: u32| {
            let saved = if saved > MAX_SAVED_COUNTER {
                log::warn!("par-mux: ignoring the saved {kind} id counter {saved}");
                0
            } else {
                saved
            };
            saved.max(highest.saturating_add(1))
        };
        let saved = state.next_ids;
        tree.ids = IdAllocator::resume((
            resume("workspace", saved.0, max_workspace_id),
            resume("session", saved.1, max_session_id),
            resume("window", saved.2, max_window_id),
            resume("pane", saved.3, max_pane_id),
        ));
        tree.panes = panes;
        tree.restore_failures = failures;
        tree.buffers = state.buffers.clone();
        for (session, windows) in sessions {
            let session_id = session.id;
            tree.sessions.insert(session_id, session);
            for window in windows {
                tree.insert_window(session_id, window);
            }
        }
        tree.restore_workspaces(state);
        // Panes were spawned at their window's full extent, but the restored
        // layout divides that extent — re-fit every terminal (and PTY) to
        // its geometry, exactly as a live resize would have, so a restart
        // lands in the same state a running server would be in.
        for window_id in tree.windows.keys().copied().collect::<Vec<_>>() {
            tree.sync_pane_sizes(window_id);
        }
        let default_exit_action = if default_keeps_dead {
            crate::mux::config::ExitAction::Hold
        } else {
            crate::mux::config::ExitAction::Remove
        };
        tree.drop_restored_dead_entries(state, default_exit_action);
        // The tree is still owned here, behind no lock, so the notes' and
        // re-fits' observer events go out now rather than riding into the
        // server.
        for batch in tree.take_observer_batches() {
            batch.deliver();
        }
        // The boot restore marker: the snapshot's `restored` row (and the
        // attach client's "server was restarted" toast) reads it. Set on
        // every successful rebuild, dead-entry pruning included.
        tree.restored_at_boot = Some(std::time::Instant::now());
        Ok(tree)
    }

    /// Restore the workspaces after the sessions they reference; a session
    /// id absent from the sessions map (a hand-edited file) is skipped,
    /// and a workspace left referencing nothing still restores as an
    /// empty workspace — the same state `new-workspace` creates.
    fn restore_workspaces(&mut self, state: &PersistState) {
        let mut active_workspace = None;
        for workspace in &state.workspaces {
            let workspace_id = WorkspaceId(workspace.id);
            let sessions: Vec<SessionId> = workspace
                .sessions
                .iter()
                .filter(|id| self.sessions.contains_key(&SessionId(**id)))
                .map(|id| SessionId(*id))
                .collect();
            for session_id in &sessions {
                self.session_workspace.insert(*session_id, workspace_id);
            }
            // The saved index counts the sessions skipped above.
            let skipped_before = workspace
                .sessions
                .iter()
                .take(workspace.active_session_index)
                .filter(|id| !self.sessions.contains_key(&SessionId(**id)))
                .count();
            let active = (workspace.active_session_index - skipped_before)
                .min(sessions.len().saturating_sub(1));
            self.workspaces.insert(
                workspace_id,
                MuxWorkspace {
                    id: workspace_id,
                    name: crate::mux::strip_controls(&workspace.name).into_owned(),
                    sessions,
                    active,
                    respawn_last: workspace.respawn_last,
                    exit_action: workspace
                        .exit_action
                        .as_deref()
                        .and_then(crate::mux::config::ExitAction::parse),
                    restore_policy: workspace
                        .restore_policy
                        .as_deref()
                        .and_then(crate::mux::config::RestorePolicy::parse),
                    worktree: workspace
                        .worktree
                        .as_ref()
                        .map(crate::mux::tree::WorktreeLink::from),
                },
            );
            if state.active_workspace == Some(workspace.id) {
                active_workspace = Some(workspace_id);
            }
        }
        // An active pointer naming a workspace the file never carried
        // falls back to the first restored one.
        // Lowest id, not map order, when the file named no live workspace.
        self.active_workspace = active_workspace.or_else(|| self.workspaces.keys().min().copied());
    }

    /// Auto-remove: a persisted dead entry is dropped where the CURRENT exit
    /// action is `remove` at restore time. The
    /// kill-pane cascade does the pruning — window and session go with a
    /// pane that was their last — so the restored tree is exactly what a
    /// live daemon with the setting off would have held: the reaper's
    /// keep-one-tab rule applies here too, so a dead entry that is (or,
    /// after earlier drops, becomes) its workspace's last pane is kept
    /// held dead only when that workspace opted into keep-one-tab
    /// (`respawn_last`); every other last pane cascades closed. No PTY
    /// concern: a dead entry is processless.
    fn drop_restored_dead_entries(
        &mut self,
        state: &PersistState,
        default: crate::mux::config::ExitAction,
    ) {
        let dead_ids: Vec<PaneId> = state
            .sessions
            .iter()
            .flat_map(|s| s.windows.iter())
            .flat_map(|w| w.panes.iter())
            .filter(|pane| pane.dead)
            .map(|pane| PaneId(pane.id))
            .collect();
        for pane_id in dead_ids {
            let removes = self.workspace_exit_action_of(pane_id, default)
                == crate::mux::config::ExitAction::Remove;
            if removes && !self.respawns_as_workspace_last_pane(pane_id) {
                let _ = self.kill_pane(pane_id);
            }
        }
    }
}

/// The last words of the notice on a pane that could not be restored.
const RETRY_NOTICE_END: &str = "the next daemon start retries it";

/// Whether the saved screen of `pane` already ends with that notice. Rows are
/// joined, so a notice that wrapped still matches.
fn ends_with_retry_notice(pane: &PersistPane) -> bool {
    pane.terminal.as_ref().is_some_and(|snapshot| {
        let grid = if snapshot.alt_screen_active {
            &snapshot.alt_grid
        } else {
            &snapshot.grid
        };
        let text: String = grid.cells.iter().map(|cell| cell.c()).collect();
        text.trim_end_matches([' ', '\0'])
            .ends_with(RETRY_NOTICE_END)
    })
}

/// The highest saved id counter a restore resumes from.
const MAX_SAVED_COUNTER: u32 = 1 << 31;

/// The highest object id a restore accepts: far enough above
/// [`MAX_SAVED_COUNTER`] that ids handed out after it stay loadable.
const MAX_OBJECT_ID: u32 = MAX_SAVED_COUNTER + (1 << 30);

/// What a rebuild refuses in a tree, checked before anything spawns and
/// before a recovery tier is chosen.
///
/// PM-008: a window layout naming a pane absent from `panes[]` (or the
/// reverse) used to restore fine and then panic every post-command save
/// (`layout leaf ids are always live panes`), silently disabling persistence
/// for the daemon's lifetime.
fn check_tree(state: &PersistState) -> Result<(), PersistError> {
    for window in state
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
    {
        let leaves = window.layout.pane_ids();
        let panes: std::collections::HashSet<u32> =
            window.panes.iter().map(|pane| pane.id).collect();
        let mut leaf_seen = std::collections::HashSet::new();
        for id in &leaves {
            if !panes.contains(&id.0) {
                return Err(PersistError::CorruptTreeState {
                    detail: format!(
                        "window {} layout names pane {} absent from panes[]",
                        window.id, id.0
                    ),
                });
            }
            if !leaf_seen.insert(id.0) {
                return Err(PersistError::CorruptTreeState {
                    detail: format!("window {} layout duplicates pane {}", window.id, id.0),
                });
            }
        }
        for id in &panes {
            if !leaves.iter().any(|leaf| leaf.0 == *id) {
                return Err(PersistError::CorruptTreeState {
                    detail: format!("window {} pane {} is not in the layout tree", window.id, id),
                });
            }
        }
    }
    check_unique_ids(state)
}

/// Pane, window and session ids are unique across the file, and every
/// session is in exactly one workspace. The restore keys its maps by these
/// ids, so a repeat or an orphan builds a tree the daemon cannot serve.
pub(super) fn check_unique_ids(state: &PersistState) -> Result<(), PersistError> {
    use std::collections::HashSet;
    let corrupt = |detail: String| Err(PersistError::CorruptTreeState { detail });
    let windows_of = || state.sessions.iter().flat_map(|s| &s.windows);
    let highest = state
        .workspaces
        .iter()
        .map(|w| w.id)
        .chain(state.sessions.iter().map(|s| s.id))
        .chain(windows_of().map(|w| w.id))
        .chain(windows_of().flat_map(|w| w.panes.iter().map(|p| p.id)))
        .max();
    if let Some(id) = highest.filter(|&id| id > MAX_OBJECT_ID) {
        return corrupt(format!("id {id} is out of range"));
    }
    let (mut sessions, mut windows, mut panes) = (HashSet::new(), HashSet::new(), HashSet::new());
    for session in &state.sessions {
        if !sessions.insert(session.id) {
            return corrupt(format!("session {} appears twice", session.id));
        }
        for window in &session.windows {
            if !windows.insert(window.id) {
                return corrupt(format!("window {} appears twice", window.id));
            }
            for pane in &window.panes {
                if !panes.insert(pane.id) {
                    return corrupt(format!("pane {} appears twice", pane.id));
                }
            }
        }
    }
    let mut workspaces = HashSet::new();
    if let Some(w) = state.workspaces.iter().find(|w| !workspaces.insert(w.id)) {
        return corrupt(format!("workspace {} appears twice", w.id));
    }
    let mut members = HashSet::new();
    for id in state.workspaces.iter().flat_map(|w| &w.sessions) {
        if sessions.contains(id) && !members.insert(*id) {
            return corrupt(format!("session {id} is in two workspaces"));
        }
    }
    if let Some(id) = sessions.iter().find(|id| !members.contains(id)) {
        return corrupt(format!("session {id} is in no workspace"));
    }
    Ok(())
}

/// The conversation a live pane would resume: its agent and the explicit
/// session id or transcript path. A pane without an identity (a scrape-tier
/// claim, or a `--last`-style resume) names no conversation, so two of them
/// never collide. A claim persisted SUPERSEDED (card 01a25c88) resumes
/// nothing, so it never occupies the slot either — the owner pane wins the
/// duplicate key even when it appears later in the file.
fn resumed_conversation(never_resumes: &PersistPane) -> Option<(String, String)> {
    if never_resumes.dead {
        return None;
    }
    let claim = never_resumes.agent_session.as_ref()?;
    if claim.superseded {
        return None;
    }
    let id = claim
        .session_id
        .as_deref()
        .or(claim.session_path.as_deref())
        .filter(|id| !id.is_empty())?;
    Some((claim.agent.clone(), id.to_string()))
}

/// Whether the pane's persisted claim was displaced (card 01a25c88): its
/// conversation is owned by another pane, so the restore keeps the claim
/// visible but resumes nothing — no resume invocation, no per-agent table
/// shape, no saved start command, no `PAR_MUX_RESUME_SESSION_ID`, and no
/// preference for the displaced session's own cwd. The plain-shell spawn
/// gets a note (the loop in `from_persist_state_with_policy`).
fn claim_superseded(pane: &PersistPane) -> bool {
    pane.agent_session
        .as_ref()
        .is_some_and(|session| session.superseded)
}

/// `pane` restored as a plain live shell because pane `%winner` already
/// resumes its conversation: no claim, no resume wrapper, no saved start
/// command (it can itself carry a literal `--resume`). Layout, title,
/// colors, cwd and the saved screen stay. The second value is the note the
/// pane prints after its screen returns, saying where the session went.
fn demote_duplicate_claim(pane: &PersistPane, winner: u32) -> (PersistPane, String) {
    let mut demoted = pane.clone();
    demoted.agent_session = None;
    demoted.agent_launch_argv = None;
    demoted.spawn_command = None;
    demoted.restore_start_command = false;
    let note = format!(
        "\r\npar-mux: this pane's agent conversation was already resumed in %{winner}; \
         restored as a shell\r\n"
    );
    (demoted, note)
}

/// One restored pane and, when no process could be spawned for it, why.
struct Restored {
    pane: crate::mux::pane::MuxPane,
    restore_error: Option<crate::mux::pane::MuxError>,
    /// Set when the pane was restored before its process started: what that
    /// restore deferred.
    seeded: Option<Vec<ObserverDispatchBatch>>,
}

/// Whether a spawn failed for want of a host resource. Such a failure says
/// nothing about the command, so no other command is tried in its place.
fn is_resource_shortage(error: &crate::mux::pane::MuxError) -> bool {
    let text = error.to_string();
    matches!(error, crate::mux::pane::MuxError::FdReserveSpent)
        || [
            "Too many open files",
            "temporarily unavailable",
            "allocate memory",
        ]
        .iter()
        .any(|shortage| text.contains(shortage))
}

/// Spawn one persisted pane's replacement: a processless held-dead pane
/// for a dead entry (ARC-114), else a live process — the agent's resume
/// invocation when one builds, the original command otherwise — in the
/// persisted cwd. Then re-attach its agent identity, user title, and (for
/// a dead pane) its OSC 7 cwd. A cwd that vanished records a note in
/// `cwd_fallbacks` for [`restore_pane_screen`] to print.
#[allow(clippy::too_many_arguments)]
fn spawn_restored_pane(
    factory: &dyn PaneFactory,
    session: &PersistSession,
    window_id: u32,
    pane: &PersistPane,
    (cols, rows): (u16, u16),
    restore_policy: Option<crate::mux::config::RestorePolicy>,
    agent_append: &crate::mux::config::AgentAppend,
    agent_resume_prompt: &str,
    dirs: &HashMap<PathBuf, DirState>,
    cwd_fallbacks: &mut HashMap<u32, String>,
    late_note: &str,
) -> Result<Restored, PersistError> {
    // The effective command (D6.3): a resumable agent session rewrites
    // what the pane respawns as. The start-command choice (the pane's own
    // `--restore start-command` flag, or its workspace's
    // `start-command` policy) re-runs the ORIGINAL start command — every
    // flag — exporting the hook-reported session id as
    // PAR_MUX_RESUME_SESSION_ID, so a supervised wrapper passes --resume
    // itself. Otherwise the resume chain: the agent's launch arguments plus
    // the resume shape when the launch is the agent itself and can be read,
    // else the hook-reported invocation, else the per-agent table. It is
    // handed to the factory as STRUCTURED argv so Windows can spawn without
    // a cmd.exe string re-parse (the factory's string path POSIX-quotes,
    // which cmd treats
    // as literal characters), with the `[daemon.agent-append]` words
    // riding along, each flag-and-value unit skipped when the argv already
    // carries it. Every failure mode of that chain is an Option degrading to
    // the pane's original `spawn_command`, exactly Phase 3 behavior; no
    // retry and no probe (an agent that accepts a resume flag and starts
    // fresh is 6.4's after-the-fact question, not spawn time's). A chain
    // that BUILDS but fails at runtime (uninstalled binary, rejected
    // session id) renders with a fallback tail so the failure lands the
    // pane on a live shell rather than a reaper deletion.
    // A pane persisted held-dead has no process to resume or to land in a
    // cwd: it is rebuilt processless below, so neither the agent resume
    // invocation nor the cwd spawn logic runs for it (ARC-114).
    //
    // The respawn default never carries a GENERATED resume wrapper: a
    // pre-0.77.0 restore persisted the wrapper it spawned (frozen
    // `--resume <id>` inside) as the pane's spawn_command, so every later
    // fallback respawn re-ran a session that had exited long ago (card
    // 01a1a75c). Such a command is dropped here — the pane falls back to
    // the factory's default shell — and a fresh restore re-records the
    // pane's persisted ORIGINAL command, never the wrapper (below).
    let spawn_command = pane
        .spawn_command
        .as_deref()
        .filter(|cmd| !crate::mux::agent_resume::is_generated_resume_wrapper(cmd))
        .filter(|_| !claim_superseded(pane));
    let via_start_command = !pane.dead
        && !claim_superseded(pane)
        && (pane.restore_start_command
            || restore_policy == Some(crate::mux::config::RestorePolicy::StartCommand));
    let resume_argv = if via_start_command {
        None
    } else {
        pane.agent_session
            .as_ref()
            .filter(|_| !pane.dead)
            .filter(|session| !session.superseded)
            .map(|agent_session| {
                // The arguments the agent was launched with: the persisted
                // typed words (agent-start) first, else a quote-aware parse
                // of the pane's persisted command (a direct agent spawn).
                // The composition gates itself on the program word naming
                // the claimed agent, and every failure — no launch to
                // parse, a wrapper program, an agent neither the table nor
                // the hook can shape — degrades to the historical chain.
                let launch = pane
                    .agent_launch_argv
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
                    .or_else(|| {
                        spawn_command.and_then(crate::mux::agent_resume::parse_shell_words)
                    });
                let composed = launch.as_deref().and_then(|launch| {
                    crate::mux::agent_resume::compose_restore_argv(launch, agent_session)
                });
                composed
                    .or_else(|| resume_invocation(agent_session))
                    .map(|mut argv| {
                        // The continuation turn: a configured, agent-supported
                        // prompt follows the resume shape, ahead of the append
                        // words, where a flag that takes many values would read
                        // it as one of them.
                        argv.extend(crate::mux::agent_resume::resume_prompt(
                            agent_session,
                            agent_resume_prompt,
                        ));
                        crate::mux::agent_resume::argv_with_agent_append(
                            argv,
                            &agent_session.agent,
                            agent_append,
                            pane.cwd.as_deref(),
                            pane.id,
                        )
                    })
            })
            .and_then(|argv| argv)
    };
    // The spawn env: the captured agent exec-env snapshot as the base (a
    // resumed agent relaunches with the environment it originally ran
    // with, not the daemon's launch context), explicit session env entries
    // over it (the newer, deliberate mux-side decisions), and the stale
    // keys stripped — a hand-edited state file must not smuggle the
    // previous daemon's socket endpoint into the new process. The factory
    // re-exports the current `PAR_MUX_*` identity set AFTER the session
    // env, so the keys the capture stripped come back fresh; the
    // start-command path adds its resume hook on top of the same base.
    let mut spawn_env = pane
        .agent_session
        .as_ref()
        .and_then(|agent| agent.env.as_ref())
        .map(|env| super::format::strip_agent_env_for_persistence(env.clone()))
        .unwrap_or_default();
    spawn_env.extend(session.env.clone());
    // A NUL cannot cross exec, and one bad value must not fail the spawn.
    spawn_env.retain(|name, value| !name.contains('\0') && !value.contains('\0'));
    // Nor can one too long for it.
    spawn_env.retain(|name, value| {
        crate::mux::command::validate_env_size(name, value, "restore")
            .inspect_err(|err| log::warn!("par-mux: pane %{}: {err}; it is dropped", pane.id))
            .is_ok()
    });
    let resume_env = if via_start_command {
        pane.agent_session
            .as_ref()
            .and_then(|agent| agent.session_id.as_deref())
            .map(|id| {
                let mut env = spawn_env.clone();
                env.insert("PAR_MUX_RESUME_SESSION_ID".to_string(), id.to_string());
                env
            })
    } else {
        None
    };
    // Starting such a pane elsewhere would lose its place at the next save,
    // so it is held instead, like any pane that cannot be spawned.
    let unanswered =
        saved_dirs(pane).find(|dir| matches!(dirs.get(*dir), Some(DirState::NoAnswer)));
    let cwd = match unanswered {
        Some(_) => None,
        None => restored_spawn_cwd(pane, dirs, cwd_fallbacks),
    };
    let note = cwd_fallbacks.get(&pane.id).cloned().unwrap_or_default() + late_note;
    let seeded = RefCell::new(None);
    let seed = |terminal: &mut Terminal, granted: Option<usize>| {
        *seeded.borrow_mut() = Some(restore_terminal(terminal, pane, false, granted, &note));
    };
    let context = SpawnContext {
        session: Some((SessionId(session.id), &session.name)),
        window: Some(WindowId(window_id)),
        env: Some(resume_env.as_ref().unwrap_or(&spawn_env)),
        cwd: cwd.as_deref(),
        // No client can connect before the accept loop starts, so restore
        // wires after the tree is built (`MuxServer::bind_with_tree`); the
        // bytes land in the grid that clients seed from.
        output: None,
        seed: Some(TerminalSeed(&seed)),
    };
    // The pane's resumed agent had ended: it comes back as a shell.
    let shell_after_resume =
        !pane.dead && pane.resumed_agent && pane.agent_session.is_none() && !via_start_command;
    let resume_built = resume_argv.is_some();
    let mut resume_started = false;
    let mut restore_error = None;
    let mut created = if pane.dead {
        factory.create_dead_pane(PaneId(pane.id), cols, rows, spawn_command, pane.exit_code)?
    } else if let Some(dir) = unanswered {
        restore_error = Some(crate::mux::pane::MuxError::Pty(
            par_term_emu_core::pty_error::PtyError::ProcessSpawnError(format!(
                "the directory {} does not answer",
                dir.display()
            )),
        ));
        factory.create_dead_pane(PaneId(pane.id), cols, rows, spawn_command, None)?
    } else {
        let resumed = resume_argv.map(|argv| {
            factory
                .create_argv_pane(PaneId(pane.id), cols, rows, &argv, &context)
                .map(|mut created| {
                    // The factory records the GENERATED wrapper it executed as
                    // the pane's start command; the respawn default must stay
                    // the pane's persisted ORIGINAL command (sanitized above),
                    // so a later restart without a live claim respawns the
                    // shell instead of the wrapper's frozen `--resume` id
                    // (card 01a1a75c).
                    created.set_spawn_command(spawn_command.map(str::to_string));
                    created
                })
        });
        resume_started = matches!(resumed, Some(Ok(_)));
        let original = || {
            let command = spawn_command.filter(|_| !shell_after_resume);
            factory
                .create_pane(PaneId(pane.id), cols, rows, command, &context)
                .map(|mut created| {
                    if shell_after_resume {
                        created.set_spawn_command(spawn_command.map(str::to_string));
                    }
                    created
                })
        };
        let spawned = match resumed {
            None => original(),
            Some(Err(err)) if !is_resource_shortage(&err) => {
                log::warn!(
                    "par-mux: pane %{}'s agent could not be resumed ({err}); running its \
                     original command",
                    pane.id
                );
                // The failed attempt's terminal is gone with it.
                seeded.take();
                original()
            }
            Some(outcome) => outcome,
        };
        match spawned {
            Ok(created) => created,
            Err(err) => {
                restore_error = Some(err);
                seeded.take();
                factory.create_dead_pane(PaneId(pane.id), cols, rows, spawn_command, None)?
            }
        }
    };
    let held = pane.dead || restore_error.is_some();
    if let Some(agent_session) = &pane.agent_session {
        restore_agent_claim(&mut created, agent_session);
    } else if !pane.dead && !shell_after_resume {
        // A scrape-tier claim (adopt-pane, or an agent-start whose agent
        // never reported identity) saves no agent_session, so nothing
        // above restored its label. Re-derive it from what the pane
        // respawns as, under the same gate `adopt-pane` applies — a label
        // the tick cannot classify would sit on the pane inertly — and
        // the 1s tick writes the state and broadcasts from here.
        if let Some(kind) =
            agent_of_invocation(&crate::mux::scrape::ScrapeEngine::bundled(), spawn_command)
        {
            created.set_metadata("agent", &kind);
        }
    }
    // No Windows resume leaves a shell behind, so none is marked there.
    created.resumed_agent =
        shell_after_resume || (pane.dead && pane.resumed_agent) || (cfg!(unix) && resume_started);
    if resume_built && !held {
        if let Some(session) = &pane.agent_session {
            *created.kept_resume.lock() = Some(crate::mux::pane::KeptResume {
                session: session.clone(),
                launch_argv: pane.agent_launch_argv.clone(),
            });
        }
    }
    if let Some(title) = &pane.user_title {
        created.set_user_title(title);
    }
    if let Some(color) = &pane.border_color {
        // PM-030: the save is untrusted input — re-validate with the
        // select-pane -b rule so an ESC/OSC payload cannot ride
        // `#{pane_border_color}` back to a client's terminal.
        if crate::mux::config::parse_hex_color(color).is_some() {
            created.set_border_color(color);
        } else {
            log::warn!(
                "par-mux: restored pane {} had an invalid border_color {color:?}; \
                 it is dropped (the live door would have refused it)",
                pane.id
            );
        }
    }
    // The persisted launch words ride back onto the pane's metadata, so the
    // next save re-persists them and composition survives a second restart
    // (the same verbatim passthrough the claim's resume argv uses — a
    // malformed string stays raw rather than being silently dropped).
    // Without a claim the pane comes back without that agent.
    if let Some(raw) = pane
        .agent_launch_argv
        .as_deref()
        .filter(|_| pane.agent_session.is_some())
    {
        created.set_metadata("agent_launch_argv", raw);
    }
    // Without a command (a superseded or generated one was dropped) the
    // flag would keep a later agent in this pane from ever resuming.
    created.set_restore_start_command(pane.restore_start_command && spawn_command.is_some());
    // A re-restored pane keeps a cwd floor too: its spawn cwd is the
    // persisted cwd the restore just used (None only when the state had
    // none and the factory default answered).
    created.set_spawn_cwd(cwd.as_deref());
    if held {
        // `respawn-pane` picks the directory from `MuxPane::cwd_candidates`,
        // which reads the terminal's OSC 7 state (the dead pane has no child
        // to ask), and the next save
        // captures it from the same place — so the persisted cwd is
        // seeded there rather than lost with the process.
        if let Some(dir) = &pane.cwd {
            created.with_terminal_mut(|term| {
                let si = term.shell_integration_mut();
                si.set_cwd(dir.clone());
                si.set_hostname(pane.cwd_host.clone());
            });
        }
    }
    Ok(Restored {
        pane: created,
        restore_error,
        seeded: seeded.into_inner(),
    })
}

/// The agent kind a restored pane's invocation names, when the scrape
/// engine covers it. Reads only the first whitespace token's basename —
/// the persisted `spawn_command` is a shell-parsed string, and a fuller
/// parse would second-guess quoting for no roster gain. `None` leaves the
/// pane unlabeled: a plain shell, an editor editing `claude.md`, anything
/// the tier cannot classify stays off the roster exactly as a
/// hand-launched pane does until `adopt-pane` names it. Restore runs
/// before the server assigns the tree its engine, so tests and callers
/// pass the bundled set (what the daemon's engine degrades to without
/// `agent-patterns` overrides).
pub(super) fn agent_of_invocation(
    engine: &crate::mux::scrape::ScrapeEngine,
    invocation: Option<&str>,
) -> Option<String> {
    let first = invocation?.split_whitespace().next()?;
    let lowered = first.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
    let program = lowered.strip_suffix(".exe").unwrap_or(&lowered);
    engine.set_for(program).map(|_| program.to_string())
}

/// The directory the resume re-enters: the AGENT's own, when the save
/// captured one (card 01a1fb05c3): the pane's cwd tracks the shell, and a
/// worktree session resumed from the shell's directory lands fenced out of
/// its worktree. Live panes only — a dead pane has no process to resume, and
/// its cwd seeds the OSC 7 state from the pane's own.
fn saved_agent_dir(pane: &PersistPane) -> Option<&Path> {
    pane.agent_session
        .as_ref()
        .filter(|_| !pane.dead)
        .filter(|session| !session.superseded)
        .and_then(|session| session.agent_cwd.as_deref())
        .map(Path::new)
}

/// The pane's own saved directory, for a live pane. A path another host
/// reported names nothing here (SEC-128).
fn saved_pane_dir(pane: &PersistPane) -> Option<&Path> {
    pane.cwd.as_deref().map(Path::new).filter(|_| {
        !pane.dead
            && par_term_emu_core::shell_integration::osc7_host_is_local(pane.cwd_host.as_deref())
    })
}

/// Every directory restoring this pane may start a process in.
fn saved_dirs(pane: &PersistPane) -> impl Iterator<Item = &Path> {
    saved_agent_dir(pane)
        .into_iter()
        .chain(saved_pane_dir(pane))
}

/// The persisted cwd re-lands the pane where it left off. A directory
/// that vanished between save and restore would fail the spawn, so it
/// degrades to home — the spawn's success may not depend on a directory
/// this process cannot control — and the pane says so after its content
/// is restored (the note recorded in `cwd_fallbacks`). A dead pane spawns
/// nothing, so it gets no cwd.
fn restored_spawn_cwd(
    pane: &PersistPane,
    dirs: &HashMap<PathBuf, DirState>,
    cwd_fallbacks: &mut HashMap<u32, String>,
) -> Option<PathBuf> {
    let usable = |dir: &Path| matches!(dirs.get(dir), Some(DirState::Usable { .. }));
    // A vanished agent cwd (worktree removed before the restart) falls
    // through to the pane cwd below, not to $HOME.
    if let Some(dir) = saved_agent_dir(pane).filter(|dir| usable(dir)) {
        return Some(dir.to_path_buf());
    }
    match saved_pane_dir(pane) {
        Some(dir) if usable(dir) => Some(dir.to_path_buf()),
        Some(dir) => {
            let home = dirs::home_dir().unwrap_or_default();
            log::warn!(
                "par-mux: saved cwd {} of pane %{} is missing, restoring in {}",
                dir.display(),
                pane.id,
                home.display()
            );
            cwd_fallbacks.insert(
                pane.id,
                format!(
                    "\r\npar-mux: {} is gone; pane restored in {}\r\n",
                    dir.display(),
                    home.display()
                ),
            );
            home.is_dir().then_some(home)
        }
        None => None,
    }
}

/// Identity comes back through the typed claim (ARC-113c) so the format
/// round-trips and task 6.3's hook-first lookup reads it from the same
/// place it reads a live pane's. The last-known state rides back too, so
/// the restored pane is on the roster before its agent's next hook report;
/// the seq and the sweep's miss counters do not (the restored pane reports
/// its own from scratch).
fn restore_agent_claim(
    created: &mut crate::mux::pane::MuxPane,
    agent_session: &PersistAgentSession,
) {
    let mut claim = crate::mux::hooks::AgentClaim {
        agent: agent_session.agent.clone(),
        state: agent_session.state.clone(),
        state_source: agent_session.state_source.clone(),
        message: agent_session.message.clone(),
        session_id: agent_session.session_id.clone(),
        session_path: agent_session.session_path.clone(),
        source: agent_session.source.clone(),
        superseded: agent_session.superseded,
        ..Default::default()
    };
    // Verbatim argv passthrough: a malformed (hand-edited) argv string in
    // the state file cannot parse into the typed argv, so it is stored raw
    // rather than silently dropped — loading an old file never loses what
    // the file said. The identity stamp (agent_pid) is deliberately NOT
    // restored: it names a process from BEFORE the restart, and the
    // freshly spawned pane has no such process — a restored stamp would
    // mark the claim dead at the first save, before the resumed agent
    // re-reports. The resumed agent's own session report re-stamps.
    let mut raw_argv: Option<&str> = None;
    match agent_session
        .resume_argv
        .as_deref()
        .map(|raw| (raw, serde_json::from_str::<Vec<String>>(raw)))
    {
        Some((_, Ok(argv))) => claim.resume_argv = Some(argv),
        Some((raw, Err(_))) => raw_argv = Some(raw),
        None => {}
    }
    created.set_agent_claim(&claim);
    // Seed the agent-env cache with what the state file carried, keyed to
    // the same session identity the save side keys its fallback to — the
    // next save's env read covers a process that cannot be read then.
    if let Some(env) = &agent_session.env {
        created.set_agent_env_snapshot(crate::mux::pane::AgentEnvSnapshot {
            env: super::format::strip_agent_env_for_persistence(env.clone()),
            agent: agent_session.agent.clone(),
            session: agent_session
                .session_id
                .clone()
                .or_else(|| agent_session.session_path.clone()),
        });
    }
    if let Some(raw) = raw_argv {
        created.set_metadata("agent_resume_argv", raw);
    }
}

/// Restore a built pane's screen, for the panes not restored before their
/// process started; returns the deferred observer batches.
fn restore_pane_screen(
    restored_pane: &crate::mux::pane::MuxPane,
    pane: &PersistPane,
    cwd_fallbacks: &HashMap<u32, String>,
) -> Vec<ObserverDispatchBatch> {
    // Through the geometry-publishing path (QA-195): the restored cursor
    // and note are what `cursor_position()` serves before the new process
    // prints anything.
    restored_pane.with_terminal_mut(|restored| {
        restore_terminal(
            restored,
            pane,
            pane.dead || restored_pane.unrestored.is_some(),
            restored_pane.budgeted_scrollback(),
            cwd_fallbacks.get(&pane.id).map_or("", String::as_str),
        )
    })
}

/// Restore `restored` from the pane's snapshot, then print `note`; returns the
/// deferred observer batches. `frozen` is a pane with no new process.
fn restore_terminal(
    restored: &mut Terminal,
    pane: &PersistPane,
    frozen: bool,
    granted_scrollback: Option<usize>,
    note: &str,
) -> Vec<ObserverDispatchBatch> {
    // A pane whose grid file was missing at load (v4) carries no
    // snapshot: nothing to re-hang — the pane keeps its empty terminal
    // rather than failing the boot.
    restored.set_cell_borders(true);
    let Some(mut snapshot) = pane.terminal.clone() else {
        return Vec::new();
    };
    // ARC-113c2: the snapshot's grid dims are state-file input exactly
    // like the window size, so clamp them before
    // `restore_for_new_process` adopts them.
    clamp_restored_grid_dims(&mut snapshot);
    clamp_restored_cell_clusters(&mut snapshot);
    if frozen {
        // No new process to protect: the frozen screen returns exactly
        // as the client saw it, modes and alt screen included.
        restored.restore_from_snapshot(snapshot);
    } else {
        restored.restore_for_new_process(snapshot);
    }
    // The snapshot carries the depth the pane had when it was saved; the
    // daemon's scrollback budget granted this pane its own, and that
    // wins, so a restore cannot put every pane back at full depth
    // outside the budget. A pane no budget issued keeps the saved depth.
    if let Some(granted) = granted_scrollback {
        if restored.grid().max_scrollback() != granted {
            restored.set_max_scrollback(granted);
        }
    }
    // After the snapshot re-hangs, so the note is the last thing on
    // screen rather than scrolled away. Its observer events wait for
    // the terminal lock to drop and go out with the re-fits'.
    let mut batches: Vec<_> = (!note.is_empty())
        .then(|| restored.process_deferred(note.as_bytes()))
        .into_iter()
        .collect();
    if cfg!(windows) && !frozen {
        batches.push(move_screen_to_history(restored));
    }
    batches
}

/// Scroll the screen's text into the scrollback and home the cursor.
///
/// ConPTY keeps its own copy of the screen, blank for a new process, and
/// repaints every row from it as the process starts. A saved screen left in
/// place is erased by that repaint; the scrollback is out of its reach.
pub(super) fn move_screen_to_history(
    terminal: &mut par_term_emu_core::terminal::Terminal,
) -> par_term_emu_core::terminal::ObserverDispatchBatch {
    let grid = terminal.grid();
    let rows = grid.rows();
    let used = (0..rows)
        .rev()
        .find(|&row| !grid.row_text(row).trim().is_empty())
        .map_or(0, |row| row + 1);
    let scroll = format!("\x1b[{rows};1H{}\x1b[H", "\n".repeat(used));
    terminal.process_deferred(scroll.as_bytes())
}

/// A persisted window as a tree window at the clamped `cols` x `rows`.
fn restored_window(window: &PersistWindow, cols: u16, rows: u16) -> MuxWindow {
    MuxWindow {
        id: WindowId(window.id),
        name: crate::mux::strip_controls(&window.name).into_owned(),
        layout: window.layout.clone(),
        active: PaneId(window.active_pane),
        cols,
        rows,
        // Zoom is session state, not layout — restored windows start
        // unzoomed (tmux's behavior).
        zoomed: None,
        chrome: Default::default(),
    }
}

/// The newest snapshot that parses to a current pane-bearing state —
/// persistence's third recovery tier, after the state file and `.lastgood`.
fn load_newest_snapshot(target: &Path) -> Option<PersistState> {
    for path in kept_snapshots(target).into_iter().rev() {
        let Ok(bytes) = read_state_bytes(&path) else {
            continue;
        };
        let Ok(state) = parse_state_json::<PersistState>(&bytes) else {
            continue;
        };
        if RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version)
            && state_has_panes(&state)
            && check_tree(&state).is_ok()
        {
            log::info!(
                "par-mux: restoring the newest history snapshot {}",
                path.display()
            );
            return Some(state);
        }
    }
    None
}

/// What daemon startup found in the state file.
#[derive(Debug)]
pub enum Loaded {
    /// No state file exists — a fresh start.
    Fresh,
    /// A readable, current-version state a rebuild can start from.
    State(Box<PersistState>),
    /// An unusable state file could not be moved aside, so a daemon serving
    /// now would save over it.
    Unmovable {
        /// The state-file path.
        from: PathBuf,
        /// Why neither the read nor the move worked.
        reason: String,
    },
    /// A file existed but was corrupt or carried an unknown version; it has
    /// been renamed aside and the daemon starts fresh (D3.2: unreadable
    /// state never blocks startup — match tmux).
    Quarantined {
        /// The original state-file path.
        from: PathBuf,
        /// The path the file was renamed to.
        to: PathBuf,
    },
}

/// Merge `target`'s sidecar stores into a state the load tiers produced
/// (whichever tier it came from — the stores are anchored to the main
/// state path; the pane records' identity check pairs env, the revision
/// reference pairs grids).
fn with_env_sidecars(mut state: PersistState, target: &Path) -> PersistState {
    super::env_store::attach_env_sidecars(&mut state, target);
    super::grid_store::attach_grids(&mut state, target);
    state
}

/// Read the state file at `target`, quarantining a corrupt,
/// unknown-version, or unreadable file aside so the next save cannot
/// overwrite the evidence (D3.2). Every failure degrades to a fresh start;
/// nothing here can block daemon startup.
///
/// A readable but pane-less state falls back to the last-good snapshot
/// when one holds panes: a reboot/logout race kills the panes before the
/// daemon's stop, and the empty tree those deaths persisted is not the
/// layout the user should lose.
pub fn load_or_quarantine(target: &Path) -> Loaded {
    let bytes = match read_state_bytes(target) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Loaded::Fresh,
        // Unreadable is not absent: the file is evidence of a tree this
        // start must not overwrite, so it takes the corrupt file's path.
        Err(err) => return quarantine(target, PersistError::Io(err)),
    };

    let reason = match parse_state_json::<PersistState>(&bytes) {
        Ok(state) if RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version) => {
            if !state_has_panes(&state) {
                if let Some(good) = take_lastgood(target) {
                    log::info!(
                        "par-mux: state {} held no panes; restoring the last-good snapshot",
                        target.display()
                    );
                    return Loaded::State(Box::new(with_env_sidecars(good, target)));
                }
                if let Some(snapshot) = load_newest_snapshot(target) {
                    return Loaded::State(Box::new(with_env_sidecars(snapshot, target)));
                }
            }
            return Loaded::State(Box::new(with_env_sidecars(state, target)));
        }
        Ok(state) => PersistError::UnsupportedVersion {
            found: state.format_version,
            supported: FORMAT_VERSION,
        },
        Err(err) => PersistError::Serialize(err),
    };
    quarantine(target, reason)
}

/// Move the unusable state file at `target` aside under a
/// `.quarantine-<ms>` name and answer from the recovery tiers below it.
/// PM-008: quarantine the state file whose CONTENT parsed but whose tree
/// a rebuild could not honor, and answer from the recovery tiers below it
/// (`.lastgood`, then the newest snapshot), exactly like an unparsable
/// file.
pub fn quarantine_and_recover(target: &Path, reason: impl std::fmt::Display) -> Loaded {
    quarantine(target, reason)
}

fn quarantine(target: &Path, reason: impl std::fmt::Display) -> Loaded {
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(".quarantine-{}", unix_ms()));
    let to = PathBuf::from(name);
    match fs::rename(target, &to) {
        Ok(()) => {
            preserve_sidecars(target, &to);
            log::warn!(
                "par-mux: state {} was unreadable ({reason}); quarantined as {}",
                target.display(),
                to.display()
            );
            // The recovery tiers below the file itself: the last-good
            // sibling, then the newest history snapshot. Both were written
            // by earlier saves of this same daemon, so restoring from one
            // loses at most the interval since its last snapshot — far
            // less than a fresh start.
            if let Some(good) = take_lastgood(target) {
                log::info!("par-mux: restoring the last-good snapshot after the quarantine");
                return Loaded::State(Box::new(with_env_sidecars(good, target)));
            }
            if let Some(snapshot) = load_newest_snapshot(target) {
                return Loaded::State(Box::new(with_env_sidecars(snapshot, target)));
            }
            Loaded::Quarantined {
                from: target.to_path_buf(),
                to,
            }
        }
        Err(err) => {
            log::warn!(
                "par-mux: state {} was unreadable ({reason}) and could not be quarantined: {err}",
                target.display()
            );
            Loaded::Unmovable {
                from: target.to_path_buf(),
                reason: format!("{reason}; quarantine failed: {err}"),
            }
        }
    }
}

/// Keep the grid and env files a quarantined state refers to: the next
/// save's collection would delete them. Best-effort.
fn preserve_sidecars(target: &Path, quarantined: &Path) {
    let stores = [
        (
            super::grid_store::grid_store_dir(target),
            super::grid_store::grid_store_dir(quarantined),
        ),
        (
            super::env_store::env_store_dir(target),
            super::env_store::env_store_dir(quarantined),
        ),
    ];
    for (from, to) in stores {
        let Ok(entries) = fs::read_dir(&from) else {
            continue;
        };
        if let Err(err) = super::state_file::create_private_dir_all(&to) {
            log::warn!("par-mux: cannot preserve {}: {err}", from.display());
            continue;
        }
        for entry in entries.flatten() {
            // Every store write renames a new file into place, so a hard
            // link keeps these bytes.
            let kept = to.join(entry.file_name());
            if let Err(err) = fs::hard_link(entry.path(), &kept)
                .or_else(|_| fs::copy(entry.path(), &kept).map(drop))
            {
                log::warn!("par-mux: cannot preserve {}: {err}", entry.path().display());
            }
        }
    }
}

/// Move the last-good copy of `target` aside when a restore could not use it,
/// so later saves neither replace nor remove it.
pub fn preserve_lastgood(target: &Path) {
    let lastgood = lastgood_path(target);
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(".quarantine-{}.lastgood", unix_ms()));
    match fs::rename(&lastgood, &name) {
        Ok(()) => log::warn!(
            "par-mux: the unused last-good state is kept as {}",
            Path::new(&name).display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => log::warn!("par-mux: cannot set aside {}: {err}", lastgood.display()),
    }
}

/// The pane-bearing snapshot beside `target`, if a usable one exists. A
/// derived cache, not evidence: corrupt or missing degrades to `None`
/// silently rather than quarantining. Read-only.
fn load_lastgood(target: &Path) -> Option<PersistState> {
    read_lastgood(target).filter(|state| check_tree(state).is_ok())
}

/// [`load_lastgood`] for a start: a copy with a tree no rebuild accepts is
/// set aside, so later saves do not overwrite it.
fn take_lastgood(target: &Path) -> Option<PersistState> {
    let state = read_lastgood(target)?;
    match check_tree(&state) {
        Ok(()) => Some(state),
        Err(err) => {
            log::warn!("par-mux: skipping the last-good state ({err})");
            preserve_lastgood(target);
            None
        }
    }
}

fn read_lastgood(target: &Path) -> Option<PersistState> {
    let bytes = read_state_bytes(&lastgood_path(target)).ok()?;
    let state = parse_state_json::<PersistState>(&bytes).ok()?;
    (RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version) && state_has_panes(&state))
        .then_some(state)
}

/// What a read-only peek at the state file predicts the next daemon start
/// will restore. Mirrors [`load_or_quarantine`]'s conclusions (including
/// the last-good fallback) without any of its mutations — the `--restart`
/// pre-flight uses it to tell the caller, on the still-open terminal, what
/// the detached fresh daemon is about to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatePeek {
    /// No state file — the next daemon starts fresh.
    Missing,
    /// The state file exists but is not parseable current-version state —
    /// the next daemon quarantines it aside and starts fresh.
    Unreadable,
    /// Parseable but pane-less with no usable last-good snapshot — the next
    /// daemon restores nothing.
    Empty,
    /// Panes would be restored (from the state file itself or the
    /// last-good snapshot fallback).
    Populated,
}

/// The read-only half of [`load_or_quarantine`]: classify the state file
/// without quarantining or otherwise mutating it. A read or parse failure
/// here stays a classification, never an error.
pub fn peek_state(target: &Path) -> StatePeek {
    let bytes = match read_state_bytes(target) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return StatePeek::Missing,
        Err(_) => return StatePeek::Unreadable,
    };
    match parse_state_json::<PersistState>(&bytes) {
        Ok(state) if RESTORABLE_FORMAT_VERSIONS.contains(&state.format_version) => {
            if state_has_panes(&state) || load_lastgood(target).is_some() {
                StatePeek::Populated
            } else {
                StatePeek::Empty
            }
        }
        _ => StatePeek::Unreadable,
    }
}
