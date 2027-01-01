//! The session/window/pane tree: the server's single source of truth.

mod kill;
#[cfg(test)]
mod kill_tests;
mod layout_ops;
mod lifecycle;
mod lock;
#[cfg(test)]
mod selection_tests;
#[cfg(test)]
mod tests;
mod worktrees;

pub(crate) use kill::Kills;
pub(crate) use lock::{with_tree, with_tree_mut};

use crate::mux::ids::{AnyTarget, IdAllocator, PaneId, SessionId, Target, WindowId, WorkspaceId};
use crate::mux::layout::{LayoutTree, PaneChrome, SplitDirection};
use crate::mux::pane::{MuxError, MuxPane, PaneFactory, SpawnContext};
use par_term_emu_core::color::Color;
use par_term_emu_core::terminal::ObserverDispatchBatch;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// Deliver the observer batches `tree` parked during resizes and notes,
/// taking the lock only to drain them — the callbacks run with it
/// released. Every path that can re-fit panes or write a note under the
/// tree mutex calls this after its last guard drops.
pub(crate) fn deliver_pending_observer_events(tree: &Mutex<MuxTree>) {
    let batches = tree.lock().take_observer_batches();
    for batch in batches {
        batch.deliver();
    }
}

/// One connected render client's sizing contribution: the grid it reported
/// (`refresh-client -C`) and the window it is displaying. A window's extent
/// is the componentwise minimum over the clients displaying it; a client
/// that never reported a size (a plain control or hook connection) has no
/// entry and constrains nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientView {
    /// The reported grid width in columns.
    pub cols: u16,
    /// The reported grid height in rows.
    pub rows: u16,
    /// The window the client is displaying.
    pub window: WindowId,
    /// The window the size was reported for. A shared-selection follow
    /// moves [`Self::window`] only, and an attach TUI's size constrains
    /// nothing until it reports for the window it was moved to.
    pub sized_for: WindowId,
    /// The per-pane chrome the client declared (`refresh-client -I`);
    /// none for a client that declared nothing. The window reserves the
    /// merge over its viewers ([`PaneChrome::merge`]).
    pub chrome: PaneChrome,
}

/// What last placed a viewer's [`SeenFocus`], ordered by authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusSource {
    /// The target-less size report: the newest session's active window,
    /// a stand-in for what the client shows.
    Fallback,
    /// A targeted size report (`refresh-client -t <pane> -C`).
    Report,
    /// The client's own selection (`select-pane`/`select-window`/
    /// `switch-client`/`select-workspace`) or a shared-selection follow.
    Selection,
}

/// The window a viewer shows, as the seen rule reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeenFocus {
    /// The window shown.
    pub window: WindowId,
    /// What placed it.
    pub source: FocusSource,
}

/// One window: an interior split structure (Task 2.1) with one pane active.
///
/// `active` is a pane id, not an index — [`LayoutTree`] has no stable linear
/// order for a mutation (`split_pane`/`swap_pane`) to preserve, unlike the
/// flat `Vec<PaneId>` this replaced.
#[derive(Debug)]
pub struct MuxWindow {
    /// This window's identifier.
    pub id: WindowId,
    /// Display name.
    pub name: String,
    /// The window's interior pane structure.
    pub layout: LayoutTree,
    /// The currently active pane.
    pub active: PaneId,
    /// The window's width in columns — the extent the layout renders into
    /// and the base a resize delta converts against.
    pub cols: u16,
    /// The window's height in rows.
    pub rows: u16,
    /// `resize-pane -Z`: the pane currently zoomed to the full window
    /// grid, hiding the others. The layout tree is never touched while
    /// zoomed, so unzooming restores the exact prior geometry — zoom lives
    /// only in pane sizes. Every layout mutation goes through
    /// `MuxTree::mutate_layout`, which ends the zoom. Not persisted: a
    /// restored window starts unzoomed (tmux's behavior).
    pub zoomed: Option<PaneId>,
    /// The per-pane chrome the window's division reserves: each pane's
    /// PTY is its layout rect less this ([`PaneChrome::pty_size`]), while
    /// the rects themselves — and so the layout string — keep their full
    /// geometry. The merge over the render clients displaying the window;
    /// none (full-rect PTYs) until a declaring client views it. Not
    /// persisted: clients re-declare on attach.
    pub chrome: PaneChrome,
}

impl MuxWindow {
    /// Every pane id in this window's layout, in tree order.
    pub fn panes(&self) -> Vec<PaneId> {
        self.layout.pane_ids()
    }
}

/// One session: an ordered set of windows with one of them active.
#[derive(Debug)]
pub struct MuxSession {
    /// This session's identifier.
    pub id: SessionId,
    /// Display name.
    pub name: String,
    /// Windows in order.
    pub windows: Vec<WindowId>,
    /// Index into `windows` of the active window.
    pub active: usize,
    /// The session environment (`set-environment`, `new-session -e`),
    /// applied on top of the daemon's environment for every pane spawned
    /// into this session after it is set.
    pub env: BTreeMap<String, String>,
}

/// One workspace: an ordered set of sessions with one of them active —
/// the level above sessions in the daemon > workspace > session >
/// window > pane hierarchy. Workspaces are first-class (no migration
/// from the flat session world): a session belongs to exactly one
/// workspace for its whole life, and a workspace dies when its last
/// session dies (`kill-workspace` kills the sessions outright).
#[derive(Debug)]
pub struct MuxWorkspace {
    /// This workspace's identifier.
    pub id: WorkspaceId,
    /// Display name.
    pub name: String,
    /// Sessions in order.
    pub sessions: Vec<SessionId>,
    /// Index into `sessions` of the active session.
    pub active: usize,
    /// Keep-one-tab respawn (`set-workspace-respawn`): when the
    /// workspace's LAST pane exits on its own, the reaper restarts it in
    /// place (`respawn-pane` mechanics — same pane id, its stored command
    /// and cwd) instead of holding it dead. Off by default; persisted.
    pub respawn_last: bool,
    /// The workspace's explicit exit action (`set-exit-action`): what
    /// happens when any pane in it loses its child. `None` inherits the
    /// daemon's `exit-action` default (itself `hold` while the legacy
    /// `remain-on-exit` boolean is set). Persisted.
    pub exit_action: Option<crate::mux::config::ExitAction>,
    /// The workspace's restore policy (`set-workspace-restore-policy`):
    /// what a restart does with its panes. `None` = the `agent-resume`
    /// default. Persisted.
    pub restore_policy: Option<crate::mux::config::RestorePolicy>,
    /// The git worktree this workspace is backed by (`worktree-create` /
    /// `worktree-open`); `None` for an ordinary workspace. Persisted.
    pub worktree: Option<WorktreeLink>,
}

/// A workspace's git-worktree backing. Workspaces sharing a [`Self::repo`]
/// form one group: the repo workspace (checkout == repo) and the linked
/// worktree workspaces under it. Paths are canonical, so they compare
/// across spellings of the same directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLink {
    /// The repo's main checkout — the group key.
    pub repo: std::path::PathBuf,
    /// This workspace's checkout: the main checkout itself for the repo
    /// workspace, a linked worktree otherwise.
    pub checkout: std::path::PathBuf,
    /// The checkout's branch when it was linked; `None` for a detached
    /// HEAD.
    pub branch: Option<String>,
}

impl WorktreeLink {
    /// Whether this is a linked worktree (not the repo's main checkout).
    pub fn is_linked(&self) -> bool {
        self.checkout != self.repo
    }
}

/// A pane spawn reserved under the tree lock but not yet run — the first
/// phase of two-phase spawning (ARC-022). `begin_*` reserves ids and
/// geometry; the caller then DROPS the tree lock, spawns through
/// [`MuxTree::factory`], and re-locks to `complete_*`, which inserts the
/// pane or — when the tree moved underneath the reservation — kills the
/// spawned pane and reports the error. Discarding a plan (spawn failed)
/// leaves only an id gap, the same residue a failed one-shot spawn leaves.
pub struct SessionSpawn {
    /// The reserved ids, visible to the caller for the factory call.
    pub session_id: SessionId,
    /// Reserved window id.
    pub window_id: WindowId,
    /// Reserved id of the first pane.
    pub pane_id: PaneId,
    /// Initial grid width in columns.
    pub cols: u16,
    /// Initial grid height in rows.
    pub rows: u16,
    /// Held by the plan alone: [`MuxTree::reserved_names`] sees it until the
    /// plan is dropped, so every failure path frees the name.
    name: Arc<str>,
    /// The first window's name; the session's own name when `None`.
    window_name: Option<String>,
    env: BTreeMap<String, String>,
    /// The first pane's working directory (`new-session -c`); `None`
    /// defers to the factory's cwd.
    cwd: Option<std::path::PathBuf>,
    /// The workspace the session links to in phase 3, resolved at begin
    /// (explicit target, else active, else the lazily created default).
    workspace_id: WorkspaceId,
    /// `-d`: link the session without making it its workspace's active one.
    detached: bool,
}

/// A pane restart reserved under the tree lock but not yet run —
/// `respawn-pane`'s phase 1, the same two-phase shape session, window,
/// and split spawns use (ARC-022).
pub struct RespawnSpawn {
    /// The pane being restarted — the replacement keeps this id, so the
    /// window and layout never change.
    pub pane_id: PaneId,
    /// The pane's window when the restart was reserved, exported to the new
    /// process; the insert looks the pane up again.
    pub window_id: WindowId,
    /// The owning session's identity, re-exported to the new process.
    pub session_id: SessionId,
    session_name: String,
    env: BTreeMap<String, String>,
    /// The pane's current grid size — the fresh terminal starts here,
    /// not at a construction default.
    pub cols: u16,
    /// The pane grid height in rows.
    pub rows: u16,
    /// The command to run: the explicit override, else the pane's stored
    /// spawn command.
    pub command: Option<String>,
    /// The restart's working directory, as the caller chose it; `None`
    /// defers to the factory's cwd.
    pub cwd: Option<std::path::PathBuf>,
    /// The old pane's user title, carried to the replacement.
    user_title: Option<String>,
    /// The old pane's own border color, carried to the replacement.
    border_color: Option<String>,
    /// The old pane's restore-start-command choice, carried to the
    /// replacement — a respawn is a new process, not a new pane.
    restore_start_command: bool,
}

impl RespawnSpawn {
    /// The factory-facing context — the same fields a fresh spawn passes.
    pub fn context(&self) -> SpawnContext<'_> {
        SpawnContext {
            session: Some((self.session_id, &self.session_name)),
            window: Some(self.window_id),
            env: Some(&self.env),
            cwd: self.cwd.as_deref(),
            output: None,
            seed: None,
        }
    }
}

impl SessionSpawn {
    /// Name the first window `name` instead of after the session.
    pub fn with_window_name(mut self, name: &str) -> Self {
        self.window_name = Some(crate::mux::strip_controls(name).into_owned());
        self
    }

    /// Leave the displayed session where it is (`new-session -d`).
    pub fn with_detached(mut self, detached: bool) -> Self {
        self.detached = detached;
        self
    }

    /// Start the first pane in `cwd` (`new-session -c`).
    pub fn with_cwd(mut self, cwd: Option<std::path::PathBuf>) -> Self {
        self.cwd = cwd;
        self
    }

    /// The factory-facing context — the same fields the one-shot path passes.
    pub fn context(&self) -> SpawnContext<'_> {
        SpawnContext {
            session: Some((self.session_id, &self.name)),
            window: Some(self.window_id),
            env: Some(&self.env),
            cwd: self.cwd.as_deref(),
            output: None,
            seed: None,
        }
    }
}

/// [`SessionSpawn`] for `new-window`: a second window in an existing
/// session, so completion depends on that session surviving the spawn.
pub struct WindowSpawn {
    /// Reserved window id.
    pub window_id: WindowId,
    /// Reserved id of the new window's first pane.
    pub pane_id: PaneId,
    session_id: SessionId,
    /// Initial grid width in columns.
    pub cols: u16,
    /// Initial grid height in rows.
    pub rows: u16,
    name: String,
    session_name: String,
    env: BTreeMap<String, String>,
    cwd: Option<PathBuf>,
    /// `new-window -t @N`/`-t %N`: the window the new one sits
    /// immediately after at completion; `None` (the `$N`/name/bare
    /// forms) appends.
    insert_after: Option<WindowId>,
}

impl WindowSpawn {
    /// The factory-facing context — the same fields the one-shot path passes.
    pub fn context(&self) -> SpawnContext<'_> {
        SpawnContext {
            session: Some((self.session_id, &self.session_name)),
            window: Some(self.window_id),
            env: Some(&self.env),
            cwd: self.cwd.as_deref(),
            output: None,
            seed: None,
        }
    }
}

/// [`SessionSpawn`] for `split-window`: completion depends on the target
/// pane still being a live leaf of the same window after the spawn.
pub struct SplitSpawn {
    /// Reserved id of the new pane.
    pub pane_id: PaneId,
    window_id: WindowId,
    target: PaneId,
    direction: SplitDirection,
    new_share: f32,
    /// `-b`: the new pane takes `first` (left/top) of the new split
    /// instead of `second` (right/bottom).
    before: bool,
    /// `-d`: the window's active pane stays the active one.
    detached: bool,
    /// Initial grid width in columns.
    pub cols: u16,
    /// Initial grid height in rows.
    pub rows: u16,
    session: Option<(SessionId, String)>,
    env: Option<BTreeMap<String, String>>,
    cwd: Option<PathBuf>,
}

impl SplitSpawn {
    /// Keep the window's active pane (`split-window -d`).
    pub fn with_detached(mut self, detached: bool) -> Self {
        self.detached = detached;
        self
    }

    /// The factory-facing context — the same fields the one-shot path passes.
    pub fn context(&self) -> SpawnContext<'_> {
        SpawnContext {
            session: self.session.as_ref().map(|(id, name)| (*id, name.as_str())),
            window: Some(self.window_id),
            env: self.env.as_ref(),
            cwd: self.cwd.as_deref(),
            output: None,
            seed: None,
        }
    }
}

/// A reserved spawn the dispatcher runs through one spawn-and-wire helper
/// (ARC-103): the four `begin_*` plans share phases 2 and 3, so they share
/// this seam instead of four copies of the wiring.
pub(crate) trait SpawnPlan {
    /// What a successful completion returns.
    type Done;
    /// The reserved pane id.
    fn pane_id(&self) -> PaneId;
    /// The pane's initial grid size.
    fn size(&self) -> (u16, u16);
    /// The factory-facing context.
    fn spawn_context(&self) -> SpawnContext<'_>;
    /// Phase 3: insert the spawned pane, or kill it and report why not.
    fn complete(self, tree: &mut MuxTree, pane: MuxPane) -> Result<Self::Done, MuxError>;
}

impl SpawnPlan for SessionSpawn {
    type Done = SessionId;
    fn pane_id(&self) -> PaneId {
        self.pane_id
    }
    fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    fn spawn_context(&self) -> SpawnContext<'_> {
        SessionSpawn::context(self)
    }
    fn complete(self, tree: &mut MuxTree, pane: MuxPane) -> Result<SessionId, MuxError> {
        tree.complete_session(self, pane)
    }
}

impl SpawnPlan for WindowSpawn {
    type Done = WindowId;
    fn pane_id(&self) -> PaneId {
        self.pane_id
    }
    fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    fn spawn_context(&self) -> SpawnContext<'_> {
        WindowSpawn::context(self)
    }
    fn complete(self, tree: &mut MuxTree, pane: MuxPane) -> Result<WindowId, MuxError> {
        tree.complete_window(self, pane)
    }
}

impl SpawnPlan for SplitSpawn {
    type Done = (PaneId, WindowId);
    fn pane_id(&self) -> PaneId {
        self.pane_id
    }
    fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    fn spawn_context(&self) -> SpawnContext<'_> {
        SplitSpawn::context(self)
    }
    fn complete(self, tree: &mut MuxTree, pane: MuxPane) -> Result<(PaneId, WindowId), MuxError> {
        tree.complete_split(self, pane)
    }
}

impl SpawnPlan for RespawnSpawn {
    type Done = PaneId;
    fn pane_id(&self) -> PaneId {
        self.pane_id
    }
    fn size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }
    fn spawn_context(&self) -> SpawnContext<'_> {
        RespawnSpawn::context(self)
    }
    fn complete(self, tree: &mut MuxTree, pane: MuxPane) -> Result<PaneId, MuxError> {
        tree.complete_respawn(self, pane)
    }
}

/// The server's whole state: every session, window, and pane.
///
/// Flat maps keyed by id rather than a nested ownership tree, because panes are
/// addressed directly by the protocol (`%3`) far more often than they are
/// walked to from a session.
pub struct MuxTree {
    // pub(crate): the persistence conversions (mux::persist) read and rebuild
    // the tree wholesale; the field set IS the save format's source.
    pub(crate) workspaces: HashMap<WorkspaceId, MuxWorkspace>,
    pub(crate) sessions: HashMap<SessionId, MuxSession>,
    /// Names of sessions planned and not inserted yet.
    pub(crate) reserved_names: Vec<std::sync::Weak<str>>,
    pub(crate) windows: HashMap<WindowId, MuxWindow>,
    pub(crate) panes: HashMap<PaneId, MuxPane>,
    pub(crate) ids: IdAllocator,
    factory: Arc<dyn PaneFactory>,
    /// Panes whose agent claim changed what a restart resumes and is not
    /// saved yet. The cadence worker takes them.
    pub(crate) claims_unsaved: std::collections::BTreeSet<PaneId>,
    /// Where removed panes go to be killed.
    pub(crate) kills: Arc<Kills>,
    /// Named paste buffers (`set-buffer`/`show-buffer`). A single value per
    /// name, not tmux's numbered stack — the Phase 2 non-goal in par-mux.md D3.
    pub(crate) buffers: HashMap<String, String>,
    /// The daemon's active workspace — the one a bare `new-session`
    /// targets, and what `select-workspace` moves. `None` until the
    /// lazily created default (`main`) or the first explicit
    /// `new-workspace` exists.
    pub(crate) active_workspace: Option<WorkspaceId>,
    /// The client's per-cell pixel size (`refresh-client -p`), the one
    /// renderer metric every pane shares. Latest report wins, the same
    /// policy the grid-size report (`-C`) uses — par-mux has no other
    /// client-metrics input. `None` until a client reports, so panes keep
    /// the 10×20 construction default. Never persisted: a reconnecting
    /// client re-reports on attach.
    pub(crate) client_cell_pixels: Option<(u16, u16)>,
    /// The client's theme colors (`set-client-colors`), held daemon-wide
    /// for the same reason the cell pixels are: the daemon's terminals
    /// answer OSC 10/11 queries programs make, and the honest answer is
    /// what the client actually renders, not the core's built-in theme.
    /// Each half is independently optional. Never persisted — re-reported
    /// on attach.
    pub(crate) client_fg: Option<Color>,
    pub(crate) client_bg: Option<Color>,
    client_cell_borders: HashMap<
        u64,
        (
            SessionId,
            par_term_emu_core::cell_borders::CellBorderFeatures,
        ),
    >,
    /// Control connections that reported inline graphics off
    /// (`set-client-graphics`), each for one session. Never persisted.
    client_graphics_off: HashMap<u64, SessionId>,
    /// The sessions whose panes have inline graphics off now, as
    /// [`Self::refresh_client_graphics`] last applied it.
    graphics_off_sessions: std::collections::HashSet<SessionId>,
    /// Reverse index pane → window (ARC-096), so [`Self::window_of_pane`]
    /// is a map lookup instead of a scan of every window's layout under
    /// the tree lock. Maintained where a window's pane set changes: in
    /// [`Self::mutate_layout`] for layout edits, and in
    /// [`Self::insert_window`] / [`Self::remove_window`] for window
    /// lifetimes. Nothing else writes it.
    pane_window: HashMap<PaneId, WindowId>,
    /// Reverse index window → session (ARC-096), for
    /// [`Self::session_of_window`]. Maintained only by
    /// [`Self::link_window`] and [`Self::unlink_window`], the only code
    /// that changes which session a window belongs to. Reordering a
    /// session's windows keeps membership and needs no update.
    window_session: HashMap<WindowId, SessionId>,
    /// Reverse index session → workspace, for
    /// [`Self::workspace_of_session`]. Maintained only by
    /// [`Self::link_session`] and [`Self::unlink_session`], the only code
    /// that changes which workspace a session belongs to — a session is
    /// immutable in this respect for its whole life.
    pub(crate) session_workspace: HashMap<SessionId, WorkspaceId>,
    /// Windows `new-window --transient` made, each with its one pane. A save
    /// leaves such a window out while that pane is its only one.
    transient_windows: HashMap<WindowId, PaneId>,
    /// Panes the restore that built this tree held dead because they could
    /// not be started.
    pub(crate) restore_failures: usize,
    /// Why the persist worker's last save failed; `None` once one succeeds.
    pub(crate) save_error: Arc<parking_lot::Mutex<Option<String>>>,
    /// When this tree was rebuilt from persisted state at boot (a daemon
    /// restart's restore): the attach client's `restored` snapshot row
    /// and its "server was restarted" toast read it. `None` on a fresh
    /// tree. Never persisted — the next boot's restore sets it again.
    pub(crate) restored_at_boot: Option<std::time::Instant>,
    /// This tree's persistence nonce — one value per tree (per daemon
    /// life), mixed into every pane's grid revision token
    /// (`persist::grid_store`) so two daemon lives never reuse a
    /// revision name for different content. Derived from the boot wall
    /// clock and the pid; uniqueness within one state store is all it
    /// needs, not cryptographic.
    pub(crate) persist_nonce: String,
    /// Per-connection sizing state behind the smallest-attached-client
    /// window rule ([`ClientView`]). Never persisted: a reconnecting
    /// client re-reports through the attach handshake.
    pub(crate) client_views: HashMap<u64, ClientView>,
    /// The extent each window held while nobody viewed it, snapshotted the
    /// moment its first viewer lands — what a last-viewer exit restores
    /// (IMP-005), so a transient controller's `control --size` cannot pin
    /// a window nobody displays. Removed on restore; never persisted.
    pub(crate) pre_viewer_extents: HashMap<WindowId, (u16, u16, PaneChrome)>,
    /// Control connections representing streaming mirrors, each keyed to
    /// the pane it mirrors (`pane-info -t <pane> -M`): a mirror shows that
    /// one pane, never its window's active pane.
    pub(crate) streaming_mirrors: HashMap<u64, PaneId>,
    /// Control connections that declared themselves the attach TUI
    /// (`refresh-client -T`): the viewers `pane-info`'s `tui_viewers=`
    /// counts.
    pub(crate) attach_tuis: std::collections::HashSet<u64>,
    /// Per-connection seen focus: the window each viewer shows, for the
    /// `done` -> `idle` seen rule (`hooks::seen`). Kept apart from
    /// [`Self::client_views`], whose window a late size report may move.
    pub(crate) client_focus: HashMap<u64, SeenFocus>,
    /// Observer events from pane resizes and daemon notes, held until the
    /// tree lock drops. A layout mutation re-fits pane terminals under the
    /// tree mutex, and a spawn writes its start-dir note there; an observer
    /// callback run there could block on (or re-enter) that mutex, so
    /// [`Self::sync_pane_sizes`], [`Self::apply_cell_pixels`], and
    /// [`Self::write_pane_note`] park their batches here and every lock
    /// holder that can trigger one drains them through
    /// [`deliver_pending_observer_events`] after releasing it. Only
    /// non-empty batches are kept.
    pending_observer_batches: Vec<ObserverDispatchBatch>,
    /// The daemon's loaded scrape engine (bundled + overrides), set by the
    /// server loop so `agent-explain` and `agent-start` read the same rules
    /// the scrape tick runs. `None` for embedders and tests, which fall
    /// back to [`crate::mux::scrape::ScrapeEngine::bundled`].
    pub(crate) scrape_engine: Option<Arc<crate::mux::scrape::ScrapeEngine>>,
    /// The replayable lifecycle event ring (par-director's needs): every
    /// broadcast lifecycle notification is recorded here under a
    /// monotonically increasing sequence number, so a reconnecting client
    /// replays what its disconnected interval dropped. In-memory only —
    /// never persisted, cleared on restart. See [`crate::mux::events`].
    pub(crate) events: crate::mux::events::EventRing,
}

impl MuxTree {
    /// Create an empty tree that builds panes with `factory` (seam S1).
    pub fn new(factory: Box<dyn PaneFactory>) -> Self {
        Self {
            workspaces: HashMap::new(),
            active_workspace: None,
            sessions: HashMap::new(),
            windows: HashMap::new(),
            panes: HashMap::new(),
            ids: IdAllocator::new(),
            factory: Arc::from(factory),
            claims_unsaved: Default::default(),
            kills: Arc::default(),
            buffers: HashMap::new(),
            reserved_names: Vec::new(),
            client_cell_pixels: None,
            client_fg: None,
            client_bg: None,
            client_cell_borders: HashMap::new(),
            client_graphics_off: HashMap::new(),
            graphics_off_sessions: Default::default(),
            pane_window: HashMap::new(),
            window_session: HashMap::new(),
            session_workspace: HashMap::new(),
            restore_failures: 0,
            save_error: Arc::default(),
            restored_at_boot: None,
            transient_windows: HashMap::new(),
            persist_nonce: std::format!(
                "{:x}-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or_default(),
                std::process::id()
            ),
            client_views: HashMap::new(),
            pre_viewer_extents: HashMap::new(),
            streaming_mirrors: HashMap::new(),
            attach_tuis: std::collections::HashSet::new(),
            client_focus: HashMap::new(),
            pending_observer_batches: Vec::new(),
            scrape_engine: None,
            events: crate::mux::events::EventRing::default(),
        }
    }

    /// Take over from `old`, the tree this one replaces in a running daemon
    /// (`load-layout`), everything the stored layout does not carry:
    /// the pane factory, connection state, client metrics, the event sequence, and the id
    /// counters, which never go back.
    pub(crate) fn inherit_daemon_state(&mut self, old: &mut MuxTree) {
        let (live, stored) = (old.ids.next_ids(), self.ids.next_ids());
        self.ids = IdAllocator::resume((
            live.0.max(stored.0),
            live.1.max(stored.1),
            live.2.max(stored.2),
            live.3.max(stored.3),
        ));
        self.reserved_names = std::mem::take(&mut old.reserved_names);
        // A layout holds no paste buffers, so a load keeps the live ones.
        self.buffers = std::mem::take(&mut old.buffers);
        // `self` was built with a factory that holds its programs back.
        self.factory = Arc::clone(&old.factory);
        self.events = std::mem::take(&mut old.events);
        self.kills = Arc::clone(&old.kills);
        // The persist worker holds this one.
        self.save_error = Arc::clone(&old.save_error);
        self.restored_at_boot = old.restored_at_boot;
        self.client_views = std::mem::take(&mut old.client_views);
        self.streaming_mirrors = std::mem::take(&mut old.streaming_mirrors);
        self.attach_tuis = std::mem::take(&mut old.attach_tuis);
        self.client_focus = std::mem::take(&mut old.client_focus);
        self.scrape_engine = old.scrape_engine.clone();
        // These also apply to the panes already spawned.
        self.set_client_colors(old.client_fg, old.client_bg);
        if let Some((cell_w, cell_h)) = old.client_cell_pixels {
            self.set_client_cell_pixels(cell_w, cell_h);
        }
        for (client_id, report) in std::mem::take(&mut old.client_cell_borders) {
            self.set_client_cell_borders(client_id, Some(report));
        }
        self.client_graphics_off = std::mem::take(&mut old.client_graphics_off);
        self.refresh_client_graphics();
    }

    /// Seconds since this tree was rebuilt from persisted state at boot,
    /// `None` on a fresh tree (a daemon that started empty or whose
    /// restore failed). The snapshot's `restored` row serves it.
    pub fn restored_age_secs(&self) -> Option<u64> {
        self.restored_at_boot.map(|at| at.elapsed().as_secs())
    }

    /// Park a resize's or note's observer batch for delivery after the tree lock
    /// drops. Empty batches (no observers, or no events) are dropped here.
    pub(crate) fn defer_observer_batch(&mut self, batch: ObserverDispatchBatch) {
        if !batch.is_empty() {
            self.pending_observer_batches.push(batch);
        }
    }

    /// Write a daemon note into `pane_id`'s terminal ([`MuxPane::write_note`])
    /// with its observer events parked for delivery after the tree lock
    /// drops. A pane that no longer exists is skipped.
    pub(crate) fn write_pane_note(&mut self, pane_id: PaneId, bytes: &[u8]) {
        let Some(pane) = self.panes.get(&pane_id) else {
            return;
        };
        let batch = pane.write_note_deferred(bytes);
        self.defer_observer_batch(batch);
    }

    /// Drain the observer batches parked by pane resizes and notes, for delivery
    /// once the tree lock is released. An embedder that drives the tree
    /// directly (no [`crate::mux::MuxServer`]) calls this after its own
    /// mutations and delivers each batch itself.
    pub fn take_observer_batches(&mut self) -> Vec<ObserverDispatchBatch> {
        std::mem::take(&mut self.pending_observer_batches)
    }

    /// Append `window` to `session_id`'s window list and index it and its
    /// panes — every window creation (new-session, new-window, break-pane,
    /// restore) goes through here. The session must exist.
    pub(crate) fn insert_window(&mut self, session_id: SessionId, window: MuxWindow) {
        let window_id = window.id;
        for pane in window.panes() {
            self.pane_window.insert(pane, window_id);
            if let Some(pane) = self.panes.get(&pane) {
                self.configure_pane_client_state(pane, Some(session_id));
            }
        }
        self.windows.insert(window_id, window);
        self.link_window(session_id, window_id);
    }

    /// Remove `window_id` from the tree, its session's window list and the
    /// indexes, returning it. A pane the window held stays indexed only if
    /// it already moved to another window (break-pane re-homes before the
    /// source closes). The caller disposes of the returned window's panes.
    fn remove_window(&mut self, window_id: WindowId) -> Option<MuxWindow> {
        let window = self.windows.remove(&window_id);
        if let Some(window) = &window {
            for pane in window.panes() {
                if self.pane_window.get(&pane) == Some(&window_id) {
                    self.pane_window.remove(&pane);
                }
            }
        }
        self.unlink_window(window_id);
        // A view of the window no longer attaches its client to the session.
        self.refresh_client_graphics();
        window
    }

    /// Append `window_id` to `session_id`'s window list.
    fn link_window(&mut self, session_id: SessionId, window_id: WindowId) {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.windows.push(window_id);
            self.window_session.insert(window_id, session_id);
        }
    }

    /// Take `window_id` out of its session's window list. The
    /// active window stays active; removing it selects its successor.
    fn unlink_window(&mut self, window_id: WindowId) {
        let Some(session_id) = self.window_session.remove(&window_id) else {
            return;
        };
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if let Some(pos) = session.windows.iter().position(|w| *w == window_id) {
            session.windows.remove(pos);
            if pos < session.active {
                session.active -= 1;
            }
        }
        if session.active >= session.windows.len() && !session.windows.is_empty() {
            session.active = session.windows.len() - 1;
        }
    }

    /// Brute-force the two reverse indexes from the layouts and window
    /// lists and assert they match the maintained ones (ARC-096). O(n) —
    /// tests only.
    #[cfg(test)]
    pub(crate) fn assert_indexes_consistent(&self) {
        let mut pane_window = HashMap::new();
        for (window_id, window) in &self.windows {
            for pane in window.panes() {
                pane_window.insert(pane, *window_id);
            }
        }
        let mut window_session = HashMap::new();
        for (session_id, session) in &self.sessions {
            for window_id in &session.windows {
                window_session.insert(*window_id, *session_id);
            }
        }
        assert_eq!(self.pane_window, pane_window, "pane → window index drifted");
        assert_eq!(
            self.window_session, window_session,
            "window → session index drifted"
        );
        let mut session_workspace = HashMap::new();
        for (workspace_id, workspace) in &self.workspaces {
            for session_id in &workspace.sessions {
                session_workspace.insert(*session_id, *workspace_id);
            }
        }
        assert_eq!(
            self.session_workspace, session_workspace,
            "session → workspace index drifted"
        );
    }

    /// Store `content` under `name`, overwriting any existing value.
    pub fn set_buffer(&mut self, name: &str, content: String) {
        self.buffers.insert(name.to_string(), content);
    }

    /// Look up a named buffer's content.
    pub fn get_buffer(&self, name: &str) -> Option<&str> {
        self.buffers.get(name).map(String::as_str)
    }

    /// Every session id currently live.
    pub fn sessions(&self) -> Vec<SessionId> {
        self.sessions.keys().copied().collect()
    }

    /// How many panes the tree holds, dead panes included (remain-on-exit
    /// holds and keep-one-tab are pane counts a dashboard wants to see).
    pub fn pane_count(&self) -> usize {
        self.panes.len()
    }

    /// Mark a window just made by `new-window --transient`.
    pub(crate) fn mark_transient(&mut self, window: WindowId) {
        let windows = &self.windows;
        self.transient_windows
            .retain(|id, _| windows.contains_key(id));
        if let Some(pane) = windows.get(&window).map(|window| window.active) {
            self.transient_windows.insert(window, pane);
        }
    }

    /// Whether `window` is a transient one that still holds only the pane it
    /// was made with, so no pane of the user's is left out of a save.
    pub(crate) fn is_transient(&self, window: WindowId) -> bool {
        self.transient_windows.get(&window).is_some_and(|pane| {
            self.windows
                .get(&window)
                .is_some_and(|window| window.layout.pane_ids() == [*pane])
        })
    }

    /// Look up a session.
    pub fn session(&self, id: SessionId) -> Option<&MuxSession> {
        self.sessions.get(&id)
    }

    /// Look up a window.
    pub fn window(&self, id: WindowId) -> Option<&MuxWindow> {
        self.windows.get(&id)
    }

    /// Look up a pane.
    pub fn pane(&self, id: PaneId) -> Option<&MuxPane> {
        self.panes.get(&id)
    }

    /// Look up a pane mutably.
    pub fn pane_mut(&mut self, id: PaneId) -> Option<&mut MuxPane> {
        self.panes.get_mut(&id)
    }

    /// Resolve a pane target: typed `%N` ids pass through untouched (the
    /// caller's pane lookup reports unknown ids as before), any other
    /// value matches the pane's sticky user title exactly — the OSC 0/2
    /// program title never matches, it changes with the running program
    /// and would make name targets flaky.
    ///
    /// A title held by more than one pane is an error listing the
    /// candidate ids, never a silent pick.
    pub fn resolve_pane_target(&self, target: Target<PaneId>) -> Result<PaneId, MuxError> {
        let name = match target {
            Target::Id(id) => return Ok(id),
            Target::Name(name) => name,
        };
        match match_name(
            self.panes
                .iter()
                .filter_map(|(id, pane)| (pane.user_title() == Some(name.as_str())).then_some(*id)),
        ) {
            Match::None => Err(MuxError::NoSuchPaneNamed(name)),
            Match::One(id) => Ok(id),
            Match::Many(ids) => Err(MuxError::AmbiguousPaneTarget(name, ids)),
        }
    }

    /// Resolve a window target: typed `@N` ids pass through; a name
    /// matches window names exactly, across every session (no command
    /// pairs a window target with a session scope today). Ambiguous names
    /// error with the candidates.
    pub fn resolve_window_target(&self, target: Target<WindowId>) -> Result<WindowId, MuxError> {
        let name = match target {
            Target::Id(id) => return Ok(id),
            Target::Name(name) => name,
        };
        match match_name(
            self.windows
                .iter()
                .filter_map(|(id, window)| (window.name == name).then_some(*id)),
        ) {
            Match::None => Err(MuxError::NoSuchWindowNamed(name)),
            Match::One(id) => Ok(id),
            Match::Many(ids) => Err(MuxError::AmbiguousWindowTarget(name, ids)),
        }
    }

    /// Resolve a session target: typed `$N` ids pass through; a name
    /// matches session names exactly. Ambiguous names error with the
    /// candidates.
    pub fn resolve_session_target(&self, target: Target<SessionId>) -> Result<SessionId, MuxError> {
        let name = match target {
            Target::Id(id) => return Ok(id),
            Target::Name(name) => name,
        };
        match match_name(
            self.sessions
                .iter()
                .filter_map(|(id, session)| (session.name == name).then_some(*id)),
        ) {
            Match::None => Err(MuxError::NoSuchSessionNamed(name)),
            Match::One(id) => Ok(id),
            Match::Many(ids) => Err(MuxError::AmbiguousSessionTarget(name, ids)),
        }
    }

    /// Resolve a `split-window` target to the pane it splits: `%N` is the
    /// pane itself (whose existence `begin_split` reports), `@N` that
    /// window's active pane, `$N` the session's active window's active
    /// pane, and a name falls through pane title, then window name, then
    /// session name — the ladder [`Self::resolve_pane_listing_target`]
    /// established (PT-028: a session name now resolves, like
    /// `new-window -t <session>` already did).
    pub fn resolve_split_target(&self, target: AnyTarget) -> Result<PaneId, MuxError> {
        match target {
            AnyTarget::Pane(pane) => Ok(pane),
            AnyTarget::Window(window) => self
                .window(window)
                .map(|w| w.active)
                .ok_or(MuxError::NoSuchWindow(window)),
            AnyTarget::Session(session) => {
                let active = self
                    .session(session)
                    .and_then(|s| s.windows.get(s.active))
                    .copied()
                    .ok_or(MuxError::NoSuchSession(session))?;
                self.window(active)
                    .map(|w| w.active)
                    .ok_or(MuxError::NoSuchSession(session))
            }
            AnyTarget::Name(name) => {
                // PT-028: a NAME falls through the same ladder the list
                // verbs use — pane title first (the legacy rule), then a
                // window name's active pane, then a session name's active
                // window's active pane — so `split-window -t <session>`
                // resolves like `new-window -t <session>` does. Error only
                // when all three miss.
                // Only a miss moves to the next rung: an ambiguous name
                // answers with its candidates.
                match self.resolve_pane_target(Target::Name(name.clone())) {
                    Err(MuxError::NoSuchPaneNamed(_)) => {}
                    resolved => return resolved,
                }
                match self.resolve_window_target(Target::Name(name.clone())) {
                    Err(MuxError::NoSuchWindowNamed(_)) => {}
                    resolved => {
                        let window = resolved?;
                        return self
                            .window(window)
                            .map(|w| w.active)
                            .ok_or(MuxError::NoSuchWindow(window));
                    }
                }
                let session = self.resolve_session_target(Target::Name(name))?;
                self.sessions
                    .get(&session)
                    .and_then(|s| s.windows.get(s.active).copied())
                    .ok_or(MuxError::NoSuchSession(session))
                    .and_then(|window| {
                        self.window(window)
                            .map(|w| w.active)
                            .ok_or(MuxError::NoSuchWindow(window))
                    })
            }
        }
    }

    /// Resolve a `list-panes` target to the window whose panes are
    /// listed (R7's one-rule grammar): `@N` the window itself, `$N` the
    /// session's active window, `%N` the pane's owning window, a name a
    /// window name first (the legacy rule) then a session name's active
    /// window — every scope a client can name lists something.
    pub fn resolve_pane_listing_target(&self, target: AnyTarget) -> Result<WindowId, MuxError> {
        match target {
            AnyTarget::Window(window) => self
                .windows
                .get(&window)
                .map(|w| w.id)
                .ok_or(MuxError::NoSuchWindow(window)),
            AnyTarget::Pane(pane) => self.window_of_pane(pane).ok_or(MuxError::NoSuchPane(pane)),
            AnyTarget::Session(session) => self
                .sessions
                .get(&session)
                .and_then(|s| s.windows.get(s.active).copied())
                .ok_or(MuxError::NoSuchSession(session)),
            AnyTarget::Name(name) => match self.resolve_window_target(Target::Name(name.clone())) {
                Ok(window) => Ok(window),
                Err(MuxError::NoSuchWindowNamed(_)) => {
                    let session = self.resolve_session_target(Target::Name(name))?;
                    self.sessions
                        .get(&session)
                        .and_then(|s| s.windows.get(s.active).copied())
                        .ok_or(MuxError::NoSuchSession(session))
                }
                Err(err) => Err(err),
            },
        }
    }

    /// Resolve a `new-window` target to its session and — when the target
    /// names a window or a pane — the window the new one sits immediately
    /// after at completion (`$N`, names, and the bare form append). A pane
    /// target names the window holding it; unknown ids error per kind.
    pub fn resolve_new_window_target(
        &self,
        target: AnyTarget,
    ) -> Result<(SessionId, Option<WindowId>), MuxError> {
        match target {
            AnyTarget::Session(session) => Ok((session, None)),
            AnyTarget::Window(window) => self
                .session_of_window(window)
                .map(|session| (session, Some(window)))
                .ok_or(MuxError::NoSuchWindow(window)),
            AnyTarget::Pane(pane) => {
                let window = self
                    .window_of_pane(pane)
                    .ok_or(MuxError::NoSuchPane(pane))?;
                self.session_of_window(window)
                    .map(|session| (session, Some(window)))
                    .ok_or(MuxError::NoSuchPane(pane))
            }
            AnyTarget::Name(name) => {
                // Session names first, so a name that is both keeps
                // appending to the session; only a miss moves on.
                let miss = match self.resolve_session_target(Target::Name(name.clone())) {
                    Err(err @ MuxError::NoSuchSessionNamed(_)) => err,
                    resolved => return resolved.map(|session| (session, None)),
                };
                match self.resolve_window_target(Target::Name(name.clone())) {
                    Err(MuxError::NoSuchWindowNamed(_)) => {}
                    resolved => {
                        return self.resolve_new_window_target(AnyTarget::Window(resolved?))
                    }
                }
                match self.resolve_pane_target(Target::Name(name)) {
                    Err(MuxError::NoSuchPaneNamed(_)) => Err(miss),
                    resolved => self.resolve_new_window_target(AnyTarget::Pane(resolved?)),
                }
            }
        }
    }

    /// The factory this tree spawns panes with (seam S1), handed out so the
    /// dispatcher can run phase 2 — the spawn itself — OFF the tree lock.
    pub fn factory(&self) -> Arc<dyn PaneFactory> {
        self.factory.clone()
    }

    /// The session whose window list holds `window`, if any. A map lookup
    /// (ARC-096).
    pub fn session_of_window(&self, window: WindowId) -> Option<SessionId> {
        self.window_session.get(&window).copied()
    }

    /// The window whose layout holds `pane`, if any. A map lookup
    /// (ARC-096).
    pub fn window_of_pane(&self, pane: PaneId) -> Option<WindowId> {
        self.pane_window.get(&pane).copied()
    }

    /// Every workspace id currently live.
    pub fn workspaces(&self) -> Vec<WorkspaceId> {
        self.workspaces.keys().copied().collect()
    }

    /// Look up a workspace.
    pub fn workspace(&self, id: WorkspaceId) -> Option<&MuxWorkspace> {
        self.workspaces.get(&id)
    }

    /// The daemon's active workspace — the one a bare `new-session`
    /// targets. `None` when no workspace exists yet.
    pub fn active_workspace(&self) -> Option<WorkspaceId> {
        self.active_workspace
    }

    /// The workspace a session belongs to, if any. A map lookup.
    pub fn workspace_of_session(&self, session: SessionId) -> Option<WorkspaceId> {
        self.session_workspace.get(&session).copied()
    }

    /// The workspace owning `pane` (pane → window → session → workspace).
    /// The same `session_workspace` map `roster_rows` reads, so a
    /// `%agent-state-changed` push and `list-agents` cannot disagree
    /// (ENH-061).
    pub fn workspace_of_pane(&self, pane: PaneId) -> Option<WorkspaceId> {
        let window = self.window_of_pane(pane)?;
        let session = self.session_of_window(window)?;
        self.workspace_of_session(session)
    }

    /// The active session of the daemon's active workspace, if any.
    pub fn active_session(&self) -> Option<SessionId> {
        let workspace = self.active_workspace()?;
        let ws = self.workspaces.get(&workspace)?;
        ws.sessions.get(ws.active).copied()
    }

    /// Resolve a workspace target: typed `+N` ids pass through; a name
    /// matches workspace names exactly, across every workspace. Ambiguous
    /// names error with the candidates.
    pub fn resolve_workspace_target(
        &self,
        target: Target<WorkspaceId>,
    ) -> Result<WorkspaceId, MuxError> {
        let name = match target {
            Target::Id(id) => return Ok(id),
            Target::Name(name) => name,
        };
        match match_name(
            self.workspaces
                .iter()
                .filter_map(|(id, workspace)| (workspace.name == name).then_some(*id)),
        ) {
            Match::None => Err(MuxError::NoSuchWorkspaceNamed(name)),
            Match::One(id) => Ok(id),
            Match::Many(ids) => Err(MuxError::AmbiguousWorkspaceTarget(name, ids)),
        }
    }

    /// Append `session_id` to `workspace_id`'s session list and index the
    /// membership. `false` when the workspace no longer exists (the
    /// caller — [`Self::complete_session`]'s phase-3 path — re-anchors to
    /// the default). `detached` keeps the workspace's active session, when it
    /// has one.
    pub(crate) fn link_session(
        &mut self,
        workspace_id: WorkspaceId,
        session_id: SessionId,
        detached: bool,
    ) -> bool {
        if !self.workspaces.contains_key(&workspace_id) {
            return false;
        }
        let workspace = self
            .workspaces
            .get_mut(&workspace_id)
            .expect("checked above");
        workspace.sessions.push(session_id);
        // The newly created session becomes the workspace's active one —
        // the same newest-wins rule the flat world applied to bare
        // new-window targeting.
        if !detached || workspace.sessions.len() == 1 {
            workspace.active = workspace.sessions.len() - 1;
        }
        self.session_workspace.insert(session_id, workspace_id);
        true
    }

    /// Take `session_id` out of its workspace's session list. The active
    /// session stays active; removing it selects its successor. A workspace left
    /// with no sessions is REMOVED entirely (its last session died, so the
    /// user closed everything in it) — a workspace born empty
    /// (`new-workspace` before any session joins) is untouched by this
    /// path, since nothing was unlinked from it.
    fn unlink_session(&mut self, session_id: SessionId) {
        let Some(workspace_id) = self.session_workspace.remove(&session_id) else {
            return;
        };
        let Some(workspace) = self.workspaces.get_mut(&workspace_id) else {
            return;
        };
        if let Some(pos) = workspace.sessions.iter().position(|s| *s == session_id) {
            workspace.sessions.remove(pos);
            if pos < workspace.active {
                workspace.active -= 1;
            }
        }
        if workspace.active >= workspace.sessions.len() && !workspace.sessions.is_empty() {
            workspace.active = workspace.sessions.len() - 1;
        }
        if workspace.sessions.is_empty() {
            self.workspaces.remove(&workspace_id);
            if self.active_workspace == Some(workspace_id) {
                // Lowest surviving id, not map order, so the fallback is
                // deterministic.
                self.active_workspace = self.workspaces.keys().min().copied();
            }
        }
    }

    /// The workspace a bare `new-session` lands in: the explicit target
    /// resolved when given, else the active workspace, else a lazily
    /// created default named `main` (selected on creation). Names the
    /// workspace the session will link to in phase 3.
    pub(crate) fn resolve_new_session_workspace(
        &mut self,
        target: Option<Target<WorkspaceId>>,
    ) -> Result<WorkspaceId, MuxError> {
        match target {
            Some(target) => {
                let id = self.resolve_workspace_target(target)?;
                if !self.workspaces.contains_key(&id) {
                    return Err(MuxError::NoSuchWorkspace(id));
                }
                Ok(id)
            }
            None => Ok(self.ensure_default_workspace()),
        }
    }

    /// The lazily created default workspace: `main` with the next id when
    /// no workspace exists, else the current active one.
    pub(crate) fn ensure_default_workspace(&mut self) -> WorkspaceId {
        if let Some(id) = self.active_workspace {
            return id;
        }
        let id = self.ids.next_workspace();
        self.workspaces.insert(
            id,
            MuxWorkspace {
                id,
                name: "main".to_string(),
                sessions: Vec::new(),
                active: 0,
                respawn_last: false,
                exit_action: None,
                restore_policy: None,
                worktree: None,
            },
        );
        self.active_workspace = Some(id);
        id
    }
}

/// The outcome of matching a name against the tree: the resolvers above
/// turn each case into its id-pass-through, not-found, or ambiguity error.
enum Match<I> {
    None,
    One(I),
    Many(Vec<I>),
}

/// Reduce a name's candidate ids to zero/one/many, sorted so an ambiguity
/// error lists candidates in id order regardless of map iteration order.
fn match_name<I: Ord + Copy>(candidates: impl Iterator<Item = I>) -> Match<I> {
    let mut ids: Vec<I> = candidates.collect();
    match ids.len() {
        0 => Match::None,
        1 => Match::One(ids.remove(0)),
        _ => {
            ids.sort_unstable();
            Match::Many(ids)
        }
    }
}
