//! Session, window, and pane lifecycle: creation (one-shot and two-phase),
//! respawn, renames, the session environment, and the kill cascades.

use super::{
    MuxSession, MuxTree, MuxWindow, MuxWorkspace, RespawnSpawn, SessionSpawn, WindowSpawn,
};
use crate::mux::ids::{PaneId, SessionId, WindowId, WorkspaceId};
use crate::mux::layout::LayoutTree;
use crate::mux::pane::{MuxError, MuxPane, SpawnContext};
use crate::mux::strip_controls;
use std::sync::Arc;
use std::collections::BTreeMap;
use std::path::Path;

impl MuxTree {
    /// Create a workspace, making it the daemon's active one — the wire
    /// `new-workspace` (tmux has no workspace concept; this is par-mux's
    /// own level above sessions). The reply-side caller announces the new
    /// id; the session set is untouched.
    pub fn new_workspace(&mut self, name: &str) -> WorkspaceId {
        let id = self.new_workspace_detached(name);
        self.active_workspace = Some(id);
        id
    }

    /// [`Self::new_workspace`] without selecting it (`new-workspace -d`). The
    /// first workspace of an empty daemon is active either way.
    pub fn new_workspace_detached(&mut self, name: &str) -> WorkspaceId {
        let id = self.ids.next_workspace();
        self.workspaces.insert(
            id,
            MuxWorkspace {
                id,
                name: strip_controls(name).into_owned(),
                sessions: Vec::new(),
                active: 0,
                respawn_last: false,
                exit_action: None,
                restore_policy: None,
                worktree: None,
            },
        );
        self.active_workspace.get_or_insert(id);
        id
    }

    /// Rename a workspace.
    pub fn rename_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        name: &str,
    ) -> Result<(), MuxError> {
        let workspace = self
            .workspaces
            .get_mut(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?;
        workspace.name = strip_controls(name).into_owned();
        Ok(())
    }

    /// Set a workspace's keep-one-tab respawn flag
    /// ([`MuxWorkspace::respawn_last`]).
    pub fn set_workspace_respawn(
        &mut self,
        workspace_id: WorkspaceId,
        on: bool,
    ) -> Result<(), MuxError> {
        self.workspaces
            .get_mut(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?
            .respawn_last = on;
        Ok(())
    }

    /// Set a workspace's exit action ([`MuxWorkspace::exit_action`]) —
    /// `set-exit-action`'s write. The verb offers the three spellings;
    /// `None` (inherit the daemon default) is not a verb value, so the
    /// setter takes the option for the tree-level completeness the
    /// restore path needs.
    pub fn set_workspace_exit_action(
        &mut self,
        workspace_id: WorkspaceId,
        action: Option<crate::mux::config::ExitAction>,
    ) -> Result<(), MuxError> {
        self.workspaces
            .get_mut(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?
            .exit_action = action;
        Ok(())
    }

    /// Set a workspace's restore policy
    /// ([`MuxWorkspace::restore_policy`]) — `set-workspace-restore-policy`'s
    /// write. The verb always names a concrete policy; `None` (the
    /// `agent-resume` default) is not a verb value, so the setter takes the
    /// option only for the tree-level completeness the restore path needs.
    pub fn set_workspace_restore_policy(
        &mut self,
        workspace_id: WorkspaceId,
        policy: Option<crate::mux::config::RestorePolicy>,
    ) -> Result<(), MuxError> {
        self.workspaces
            .get_mut(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?
            .restore_policy = policy;
        Ok(())
    }

    /// The effective exit action for `pane`'s workspace: the workspace's
    /// explicit `set-exit-action` choice, else `default` — the daemon's
    /// folded `[daemon] exit-action` the caller resolves (the reaper
    /// passes the applied config's value, restore the config file's).
    pub fn workspace_exit_action_of(
        &self,
        pane: PaneId,
        default: crate::mux::config::ExitAction,
    ) -> crate::mux::config::ExitAction {
        self.workspace_of_pane(pane)
            .and_then(|id| self.workspaces.get(&id))
            .and_then(|ws| ws.exit_action)
            .unwrap_or(default)
    }

    /// Whether `pane` is its workspace's last pane AND that workspace
    /// restarts its last pane on exit — the reaper's respawn test.
    pub fn respawns_as_workspace_last_pane(&self, pane: PaneId) -> bool {
        self.is_workspace_last_pane(pane)
            && self
                .workspace_of_pane(pane)
                .and_then(|id| self.workspaces.get(&id))
                .is_some_and(|ws| ws.respawn_last)
    }

    /// Make `workspace_id` the daemon's active workspace. The workspace's
    /// own active-session index is untouched — `select-workspace` resumes
    /// whichever session was active there when last selected.
    pub fn select_workspace(&mut self, workspace_id: WorkspaceId) -> Result<(), MuxError> {
        if !self.workspaces.contains_key(&workspace_id) {
            return Err(MuxError::NoSuchWorkspace(workspace_id));
        }
        self.active_workspace = Some(workspace_id);
        Ok(())
    }

    /// Make `session_id` the displayed session — the `switch-client`
    /// landing point: its workspace becomes the daemon's active workspace
    /// and the session that workspace's active one. This is the pointer a
    /// no-target attach, `select-workspace`, and the shared-selection
    /// follow all read, so a client that lands on a sibling session writes
    /// it here instead of leaving it on the session it last displayed.
    pub fn display_session(&mut self, session_id: SessionId) -> Result<(), MuxError> {
        let workspace_id = self
            .session_workspace
            .get(&session_id)
            .copied()
            .ok_or(MuxError::NoSuchSession(session_id))?;
        let workspace = self
            .workspaces
            .get_mut(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?;
        let index = workspace
            .sessions
            .iter()
            .position(|s| *s == session_id)
            .ok_or(MuxError::NoSuchSession(session_id))?;
        workspace.active = index;
        self.active_workspace = Some(workspace_id);
        Ok(())
    }

    /// Kill a workspace and every session, window, and pane in it. The Ok
    /// value lists the killed windows, so the caller can emit one
    /// `%window-close` per window before the roster cues — the same line
    /// order `kill-session`'s cascade produces.
    pub fn kill_workspace(&mut self, workspace_id: WorkspaceId) -> Result<Vec<WindowId>, MuxError> {
        let workspace = self
            .workspaces
            .remove(&workspace_id)
            .ok_or(MuxError::NoSuchWorkspace(workspace_id))?;
        let mut killed = Vec::new();
        for session_id in workspace.sessions {
            let Some(session) = self.sessions.remove(&session_id) else {
                continue;
            };
            self.session_workspace.remove(&session_id);
            for window_id in session.windows {
                let Some(window) = self.remove_window(window_id) else {
                    continue;
                };
                for pane_id in window.panes() {
                    if let Some(pane) = self.panes.remove(&pane_id) {
                        self.kills.kill(pane);
                    }
                }
                killed.push(window_id);
            }
        }
        if self.active_workspace == Some(workspace_id) {
            // Lowest surviving id, not map order, so the fallback is
            // deterministic.
            self.active_workspace = self.workspaces.keys().min().copied();
        }
        Ok(killed)
    }

    /// Undo the workspace a failed create made: remove it, unless something
    /// else put a session in it meanwhile, and make `previous` active again
    /// if the removed one still was.
    pub(crate) fn discard_empty_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        previous: Option<WorkspaceId>,
    ) {
        if !self
            .workspaces
            .get(&workspace_id)
            .is_some_and(|workspace| workspace.sessions.is_empty())
        {
            return;
        }
        let was_active = self.active_workspace == Some(workspace_id);
        if self.kill_workspace(workspace_id).is_ok() && was_active {
            if let Some(previous) = previous.filter(|id| self.workspaces.contains_key(id)) {
                self.active_workspace = Some(previous);
            }
        }
    }

    /// Create a session, with one window holding one pane — tmux's shape.
    pub fn new_session(&mut self, name: &str, cols: u16, rows: u16) -> Result<SessionId, MuxError> {
        self.new_session_with_env(name, cols, rows, BTreeMap::new())
    }

    /// [`Self::new_session`] with an initial session environment
    /// (`new-session -e`), applied to the first pane as well.
    ///
    /// One-shot form of the two-phase flow for callers that already hold
    /// the tree exclusively (tests, embedders): reserve, spawn, complete.
    pub fn new_session_with_env(
        &mut self,
        name: &str,
        cols: u16,
        rows: u16,
        env: BTreeMap<String, String>,
    ) -> Result<SessionId, MuxError> {
        let plan = self.begin_session(name, cols, rows, &env, None)?;
        let pane = self.spawn_from(&plan.pane_id, plan.cols, plan.rows, None, &plan.context());
        self.complete_session(plan, pane?)
    }

    /// The lowest unused numeric session name (`"0"`, `"1"`, …) — tmux's
    /// `new-session` default, so nameless creates keep working under the
    /// unique-names rule.
    pub fn next_session_name(&self) -> String {
        let mut n = 0u64;
        loop {
            let name = n.to_string();
            if !self.session_name_taken(&name) {
                return name;
            }
            n += 1;
        }
    }

    /// Whether a live session, or one being created, holds `name`.
    pub fn session_name_taken(&self, name: &str) -> bool {
        let name = strip_controls(name);
        self.sessions.values().any(|s| s.name == name) || self.session_name_reserved(&name)
    }

    fn session_name_reserved(&self, name: &str) -> bool {
        self.reserved_names
            .iter()
            .any(|reserved| reserved.upgrade().is_some_and(|held| *held == *name))
    }

    /// Phase 1 of `new-session` (ARC-022): resolve the workspace, then
    /// reserve the ids. The session links to the workspace the explicit
    /// `-t` target resolves to, else the active workspace, else the
    /// lazily created default (`main`). Errs when another live session
    /// already holds the name.
    pub fn begin_session(
        &mut self,
        name: &str,
        cols: u16,
        rows: u16,
        env: &BTreeMap<String, String>,
        workspace: Option<crate::mux::ids::Target<WorkspaceId>>,
    ) -> Result<SessionSpawn, MuxError> {
        let workspace_id = self
            .resolve_new_session_workspace(workspace)
            .unwrap_or_else(|_| self.ensure_default_workspace());
        self.begin_session_at(workspace_id, name, cols, rows, env)
    }

    /// [`Self::begin_session`] with the workspace already resolved — the
    /// dispatcher's form, so an unknown explicit target fails the command
    /// before any id is reserved. Errs when another live session already
    /// holds the name.
    pub fn begin_session_at(
        &mut self,
        workspace_id: WorkspaceId,
        name: &str,
        cols: u16,
        rows: u16,
        env: &BTreeMap<String, String>,
    ) -> Result<SessionSpawn, MuxError> {
        let name = strip_controls(name).into_owned();
        if self.session_name_taken(&name) {
            return Err(MuxError::DuplicateSessionName(name));
        }
        let name: Arc<str> = name.into();
        self.reserved_names.retain(|held| held.strong_count() > 0);
        self.reserved_names.push(Arc::downgrade(&name));
        Ok(SessionSpawn {
            session_id: self.ids.next_session(),
            window_id: self.ids.next_window(),
            pane_id: self.ids.next_pane(),
            cols,
            rows,
            name,
            window_name: None,
            env: env.clone(),
            cwd: None,
            workspace_id,
            detached: false,
        })
    }

    /// Phase 3 of `new-session`: insert the spawned pane and its window and
    /// session. A layout loaded while the pane spawned may hold the name by
    /// now; the pane is then killed and the create refused.
    pub fn complete_session(
        &mut self,
        plan: SessionSpawn,
        pane: MuxPane,
    ) -> Result<SessionId, MuxError> {
        let SessionSpawn {
            session_id,
            window_id,
            pane_id,
            cols,
            rows,
            name,
            window_name,
            env,
            // Consumed at spawn time (`context()`); the insert has no
            // use for it.
            cwd: _,
            workspace_id,
            detached,
        } = plan;
        let name = name.to_string();
        if self.sessions.values().any(|s| s.name == name) {
            self.kills.kill(pane);
            return Err(MuxError::DuplicateSessionName(name));
        }
        let window_name = window_name.unwrap_or_else(|| name.clone());
        self.configure_pane_borders(&pane, Some(session_id));
        self.panes.insert(pane_id, pane);
        self.apply_cell_pixels(pane_id, cols, rows);
        self.sessions.insert(
            session_id,
            MuxSession {
                id: session_id,
                name: name.clone(),
                windows: Vec::new(),
                active: 0,
                env,
            },
        );
        self.insert_window(
            session_id,
            MuxWindow {
                id: window_id,
                name: window_name,
                layout: LayoutTree::leaf(pane_id),
                active: pane_id,
                cols,
                rows,
                zoomed: None,
                chrome: Default::default(),
            },
        );
        // The workspace may have been killed while the pane spawned off the
        // lock; a session always belongs to exactly one workspace, so the
        // fallback re-anchors to the lazily created default.
        if !self.link_session(workspace_id, session_id, detached) {
            let fallback = self.ensure_default_workspace();
            self.link_session(fallback, session_id, detached);
        }
        // Detached means "keep what is displayed"; with nothing displayed
        // (an empty daemon, or the shown session died during the spawn) the
        // new session has to be it.
        if detached && self.active_session().is_none() {
            self.display_session(session_id)?;
        }
        Ok(session_id)
    }

    pub(super) fn spawn_from(
        &self,
        pane_id: &PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        self.factory
            .create_pane(*pane_id, cols, rows, command, context)
    }

    /// Add a window to a session.
    pub fn new_window(
        &mut self,
        session_id: SessionId,
        name: &str,
        cols: u16,
        rows: u16,
    ) -> Result<WindowId, MuxError> {
        self.new_window_with_cwd(session_id, name, cols, rows, None)
    }

    /// [`Self::new_window`] with a start directory for the new pane — the
    /// `new-window -c` path. `None` keeps the factory-wide default; the
    /// caller (dispatch) owns the gone-directory degrade-to-home rule.
    ///
    /// One-shot form of the two-phase flow for callers that already hold
    /// the tree exclusively.
    pub fn new_window_with_cwd(
        &mut self,
        session_id: SessionId,
        name: &str,
        cols: u16,
        rows: u16,
        cwd: Option<&Path>,
    ) -> Result<WindowId, MuxError> {
        let plan = self.begin_window(session_id, name, cols, rows, cwd, None)?;
        let pane = self.spawn_from(&plan.pane_id, plan.cols, plan.rows, None, &plan.context());
        self.complete_window(plan, pane?)
    }

    /// Phase 1 of `new-window`: validate the session and reserve the ids.
    pub fn begin_window(
        &mut self,
        session_id: SessionId,
        name: &str,
        cols: u16,
        rows: u16,
        cwd: Option<&Path>,
        insert_after: Option<WindowId>,
    ) -> Result<WindowSpawn, MuxError> {
        let session = self
            .sessions
            .get(&session_id)
            .ok_or(MuxError::NoSuchSession(session_id))?;
        Ok(WindowSpawn {
            window_id: self.ids.next_window(),
            pane_id: self.ids.next_pane(),
            session_id,
            cols,
            rows,
            name: strip_controls(name).into_owned(),
            session_name: session.name.clone(),
            env: session.env.clone(),
            cwd: cwd.map(Path::to_owned),
            insert_after,
        })
    }

    /// Phase 3 of `new-window`: insert the pane and window. The session may
    /// have been killed while the pane spawned off the lock; the pane is
    /// killed and the error reported rather than leaking a live PTY.
    pub fn complete_window(
        &mut self,
        plan: WindowSpawn,
        pane: MuxPane,
    ) -> Result<WindowId, MuxError> {
        let WindowSpawn {
            window_id,
            pane_id,
            session_id,
            cols,
            rows,
            name,
            session_name: _,
            env: _,
            cwd: _,
            insert_after,
        } = plan;
        if !self.sessions.contains_key(&session_id) {
            self.kills.kill(pane);
            return Err(MuxError::NoSuchSession(session_id));
        }
        self.configure_pane_borders(&pane, Some(session_id));
        self.panes.insert(pane_id, pane);
        self.apply_cell_pixels(pane_id, cols, rows);
        self.insert_window(
            session_id,
            MuxWindow {
                id: window_id,
                name,
                layout: LayoutTree::leaf(pane_id),
                active: pane_id,
                cols,
                rows,
                zoomed: None,
                chrome: Default::default(),
            },
        );
        // @N/%N `new-window` targets: the new window takes the slot right
        // after its target instead of appending, the session's active index
        // following the shift so the same window stays active (par-mux's
        // new-window never selects the new one). A target window killed
        // during the off-lock spawn is gone from the list: the append
        // stands.
        if let Some(after) = insert_after {
            if let Some(session) = self.sessions.get_mut(&session_id) {
                if let Some(pos) = session.windows.iter().position(|w| *w == after) {
                    session.windows.remove(session.windows.len() - 1);
                    session.windows.insert(pos + 1, window_id);
                    if session.active > pos {
                        session.active += 1;
                    }
                }
            }
        }
        Ok(window_id)
    }

    /// Set (`Some`) or remove (`None`) one variable in a session's
    /// environment. Running panes are untouched.
    pub fn set_session_env(
        &mut self,
        session_id: SessionId,
        name: &str,
        value: Option<&str>,
    ) -> Result<(), MuxError> {
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(MuxError::NoSuchSession(session_id))?;
        match value {
            Some(value) => {
                session.env.insert(name.to_string(), value.to_string());
            }
            None => {
                session.env.remove(name);
            }
        }
        Ok(())
    }

    /// Remove `window_id` from the tree and its session's window list,
    /// closing the session when it was the last window — the one cascade
    /// `kill-pane`, `kill-window`, `break-pane` and `join-pane` share.
    /// Returns the removed session, when the cascade reached it. The
    /// caller guarantees the window exists and every pane it held has
    /// already been re-homed or killed.
    pub(super) fn drop_empty_window(&mut self, window_id: WindowId) -> Option<SessionId> {
        let session_id = self.session_of_window(window_id);
        self.remove_window(window_id);
        let session_id = session_id?;
        let emptied = self
            .sessions
            .get(&session_id)
            .is_some_and(|session| session.windows.is_empty());
        emptied.then(|| {
            self.sessions.remove(&session_id);
            // A session's death also leaves its workspace — and a workspace
            // left with no sessions dies with it (the exit-when-empty
            // contract's workspace-level expression).
            self.unlink_session(session_id);
            session_id
        })
    }

    /// Whether every pane in the tree has been observed dead — the
    /// exit-when-empty daemon's "nothing left to serve" test alongside an
    /// empty tree. A tree holding only dead panes contains frozen screens
    /// (remain-on-exit); with no client connected either, the daemon
    /// collects itself instead of lingering on them. `false` for an empty
    /// tree — the caller tests emptiness separately.
    pub fn all_panes_dead(&self) -> bool {
        !self.panes.is_empty() && self.panes.values().all(|pane| pane.dead())
    }

    /// Whether `pane` is the only pane left in its workspace: the last pane
    /// of the last window of the last session. Dead and live panes count
    /// alike. The auto-remove reaper's keep-one-tab test — an app exit
    /// never empties a workspace, so this pane is held dead instead of
    /// removed. `false` for a pane the tree does not hold.
    pub fn is_workspace_last_pane(&self, pane: PaneId) -> bool {
        let Some(workspace) = self
            .workspace_of_pane(pane)
            .and_then(|id| self.workspaces.get(&id))
        else {
            return false;
        };
        let [session] = workspace.sessions.as_slice() else {
            return false;
        };
        let Some([window]) = self.sessions.get(session).map(|s| s.windows.as_slice()) else {
            return false;
        };
        self.windows
            .get(window)
            .is_some_and(|w| w.layout == LayoutTree::leaf(pane))
    }

    /// Phase 1 of `respawn-pane`: resolve the pane, refuse a live one
    /// without `kill`, and snapshot everything the restart needs. The
    /// caller DROPS the tree lock, spawns through the factory, and
    /// re-locks for [`Self::complete_respawn`]. `cwd` is the directory to
    /// start in, chosen by the caller off the lock.
    pub fn begin_respawn(
        &mut self,
        pane: PaneId,
        kill: bool,
        command: Option<String>,
        cwd: Option<&Path>,
    ) -> Result<RespawnSpawn, MuxError> {
        let window_id = self
            .window_of_pane(pane)
            .ok_or(MuxError::NoSuchPane(pane))?;
        let (session_id, session_name, env) = {
            let session = self
                .session_of_window(window_id)
                .and_then(|id| self.sessions.get(&id))
                .ok_or(MuxError::NoSuchWindow(window_id))?;
            (session.id, session.name.clone(), session.env.clone())
        };
        let (
            cols,
            rows,
            stored_command,
            user_title,
            border_color,
            restore_start_command,
            alive,
        ) = {
            let pane = self
                .panes
                .get_mut(&pane)
                .expect("window_of_pane only returns live windows");
            let (cols, rows) = pane.terminal().read().size();
            (
                cols as u16,
                rows as u16,
                pane.spawn_command().map(str::to_string),
                pane.user_title().map(str::to_string),
                pane.border_color().map(str::to_string),
                pane.restore_start_command(),
                pane.poll_running(),
            )
        };
        if alive && !kill {
            return Err(MuxError::PaneAlive(pane));
        }
        Ok(RespawnSpawn {
            pane_id: pane,
            window_id,
            session_id,
            session_name,
            env,
            cols,
            rows,
            command: command.or(stored_command),
            // `None` lets the factory's cwd apply, then the spawn's `$HOME`
            // fallback — where a fresh pane lands (SEC-128).
            cwd: cwd.map(Path::to_owned),
            user_title,
            border_color,
            restore_start_command,
        })
    }

    /// Phase 3 of `respawn-pane`: swap the freshly spawned pane in for
    /// the old one — same id, so window and layout are untouched. The
    /// old pane's process is killed off the tree's books. The pane may have
    /// moved to another window while the spawn ran, and is re-fitted where
    /// it is now; one killed meanwhile takes the new pane with it, and the
    /// error is reported.
    pub fn complete_respawn(
        &mut self,
        plan: RespawnSpawn,
        pane: MuxPane,
    ) -> Result<PaneId, MuxError> {
        let Some(window_id) = self.window_of_pane(plan.pane_id) else {
            self.kills.kill(pane);
            return Err(MuxError::NoSuchPane(plan.pane_id));
        };
        self.configure_pane_borders(&pane, self.session_of_window(window_id));
        let user_title = plan.user_title.clone();
        let old = self
            .panes
            .insert(plan.pane_id, pane)
            .expect("begin_respawn resolved a live pane, and only complete_respawn removes it");
        self.kills.kill(old);
        if let Some(title) = user_title {
            if let Some(pane) = self.panes.get_mut(&plan.pane_id) {
                pane.set_user_title(&title);
            }
        }
        // The pane's own border color rides the respawn on the same terms.
        if let Some(color) = plan.border_color {
            if let Some(pane) = self.panes.get_mut(&plan.pane_id) {
                pane.set_border_color(&color);
            }
        }
        // The restore-start-command choice rides the respawn too: a
        // respawned pane keeps the restore behavior it was created with.
        if let Some(pane) = self.panes.get_mut(&plan.pane_id) {
            pane.set_restore_start_command(plan.restore_start_command);
        }
        self.sync_pane_sizes(window_id);
        Ok(plan.pane_id)
    }

    /// Kill a pane, closing its window when it was the last one, and return
    /// the window that held it — resolved BEFORE the kill, because the pane's
    /// window membership is gone afterwards. The dispatcher's
    /// `%layout-change` target; a window closing entirely reports its own
    /// `%window-close` instead. The second element names the session the
    /// cascade removed, when the window's closure emptied it — the caller's
    /// cue to broadcast `%sessions-changed`.
    ///
    /// Cascading matches tmux: a window with no panes and a session with no
    /// windows do not linger. A surviving pane is resized to the extent the
    /// killed pane freed.
    pub fn kill_pane(
        &mut self,
        pane_id: PaneId,
    ) -> Result<(WindowId, Option<SessionId>), MuxError> {
        let affected_window = self
            .window_of_pane(pane_id)
            .ok_or(MuxError::NoSuchPane(pane_id))?;
        let pane = self
            .panes
            .remove(&pane_id)
            .ok_or(MuxError::NoSuchPane(pane_id))?;
        self.kills.kill(pane);
        let only_pane = self
            .windows
            .get(&affected_window)
            .is_some_and(|window| window.layout == LayoutTree::leaf(pane_id));

        let removed_session = if only_pane {
            // The window's only pane — the window itself closes.
            self.drop_empty_window(affected_window)
        } else {
            // A surviving pane takes the freed extent; the choke point
            // ends any zoom (the killed pane's own included), drops the
            // pane from the index, and re-fits the terminals. The pane is
            // already gone from `panes`, so this cannot fail the kill.
            self.mutate_layout(affected_window, |window| {
                if window.layout.remove_pane(pane_id).is_ok() && window.active == pane_id {
                    // The tree always has a pane left here, so the first
                    // surviving leaf is a reasonable new active pane.
                    // tmux's own choice of successor is more elaborate
                    // (last-focused history).
                    window.active = window.layout.pane_ids()[0];
                }
                Ok(())
            })?;
            None
        };

        Ok((affected_window, removed_session))
    }

    /// Rename a window.
    pub fn rename_window(&mut self, window_id: WindowId, name: &str) -> Result<(), MuxError> {
        let window = self
            .windows
            .get_mut(&window_id)
            .ok_or(MuxError::NoSuchWindow(window_id))?;
        window.name = strip_controls(name).into_owned();
        Ok(())
    }

    /// Kill a window and every pane it holds, closing its session when it
    /// was the last window — the same cascade [`Self::kill_pane`] uses. The
    /// Ok value names that removed session, when the cascade reached it, so
    /// the caller can broadcast `%sessions-changed`.
    pub fn kill_window(&mut self, window_id: WindowId) -> Result<Option<SessionId>, MuxError> {
        let pane_ids = self
            .windows
            .get(&window_id)
            .ok_or(MuxError::NoSuchWindow(window_id))?
            .panes();
        for pane_id in pane_ids {
            if let Some(pane) = self.panes.remove(&pane_id) {
                self.kills.kill(pane);
            }
        }
        Ok(self.drop_empty_window(window_id))
    }

    /// Rename a session. The tree's name is what future pane spawns export
    /// as `PAR_MUX_SESSION`; panes already running keep the name they were
    /// spawned with (the fixed-at-spawn contract, MUX.md).
    pub fn rename_session(&mut self, session_id: SessionId, name: &str) -> Result<(), MuxError> {
        let name = strip_controls(name).into_owned();
        let kept = self
            .sessions
            .get(&session_id)
            .is_some_and(|session| session.name == name);
        if !kept && self.session_name_taken(&name) {
            return Err(MuxError::DuplicateSessionName(name));
        }
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(MuxError::NoSuchSession(session_id))?;
        session.name = name;
        Ok(())
    }

    /// Test support: stage a duplicate session name, bypassing the
    /// create/rename guards — the ambiguity answers stay live for legacy
    /// persisted trees, and only tests can build that state now.
    #[cfg(test)]
    pub fn stage_legacy_duplicate_name(&mut self, session: SessionId, name: &str) {
        self.sessions.get_mut(&session).unwrap().name = strip_controls(name).into_owned();
    }

    /// Kill a session and every window and pane in it. The Ok value lists
    /// the windows killed, so the caller can emit a `%window-close` per
    /// window before the `%sessions-changed` cue — the same line order
    /// `kill-window`'s cascade produces.
    pub fn kill_session(&mut self, session_id: SessionId) -> Result<Vec<WindowId>, MuxError> {
        let session = self
            .sessions
            .remove(&session_id)
            .ok_or(MuxError::NoSuchSession(session_id))?;
        self.unlink_session(session_id);
        let mut killed = Vec::new();
        for window_id in session.windows {
            // The session is already gone, so this only clears the window
            // and its indexes; no list to unlink from.
            let Some(window) = self.remove_window(window_id) else {
                continue;
            };
            for pane_id in window.panes() {
                if let Some(pane) = self.panes.remove(&pane_id) {
                    self.kills.kill(pane);
                }
            }
            killed.push(window_id);
        }
        Ok(killed)
    }

    /// The `(pane_id, agent)` pairs of every claimed pane under the given
    /// windows, in window order — the kill cascades' pre-kill claim
    /// snapshot. The caller queues `%agent-released` for each BEFORE the
    /// removal geometry (`%window-close` / `%sessions-changed`), the same
    /// contract [`Self::kill_pane`]'s caller implements, or the claimed
    /// rows ghost in every later roster snapshot.
    pub fn agent_claims_for_windows(&self, window_ids: &[WindowId]) -> Vec<(String, String)> {
        window_ids
            .iter()
            .filter_map(|w| self.windows.get(w))
            .flat_map(|w| w.panes())
            .filter_map(|p| {
                self.panes
                    .get(&p)
                    .and_then(|pane| pane.agent_claim().map(|claim| (p.to_string(), claim.agent)))
            })
            .collect()
    }
}
