//! The on-disk envelope: the serde schema types (field order is the wire
//! format), the version constant, the error type, and the restore bounds
//! that validate an untrusted state file's sizes.

use crate::mux::layout::LayoutTree;
use crate::mux::pane::MuxError;
use par_term_emu_core::cell::Cell;
use par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot;
use par_term_emu_core::terminal::MAX_COMBINING_MARKS;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The envelope version this build writes, and the only one it accepts.
/// A file carrying any other version is quarantined at the load site and the
/// server starts fresh (D3.2).
///
/// v2 (Phase 6, task 6.1): `PersistPane` gained the optional
/// `agent_session` — a compatible serde read, but the bump keeps the
/// boundary explicit instead of silently partial-reading a v1 file.
///
/// v3 (workspaces): the hierarchy gained the workspace level above
/// sessions — `PersistState` carries `workspaces` + `active_workspace`,
/// and `next_ids` grew the workspace counter. Not backward compatible BY
/// DESIGN (workspaces are first-class, no migration): a v2 file fails the
/// version check and is quarantined, and the daemon starts fresh.
///
/// v4 (card 01a1fa94ce7a): pane terminal snapshots left the file. The
/// state file is now pane metadata only — a reader gets cwd, session
/// identity, and layout in O(panes) bytes — and each pane's grid lives in
/// its own content-addressed file beside it (`grid_store`), rewritten only
/// when that pane's content changed. Unlike v3, v4 READS v3: a v3 file
/// (terminals inline) loads as-is, and the next save externalizes it —
/// an upgrade keeps the tree instead of quarantining it. A v3 daemon
/// reading a v4 file fails the (now-required) `terminal` field's parse
/// and quarantines, the same posture the v2→v3 bump took.
pub const FORMAT_VERSION: u32 = 4;

/// On-disk format versions this build can RESTORE. v3 rides along until a
/// release cycle decides to drop it; the writer always writes
/// [`FORMAT_VERSION`].
pub const RESTORABLE_FORMAT_VERSIONS: [u32; 2] = [4, 3];

/// Ceiling on the scrollback cells one pane contributes to the state file
/// — a persistence bound only; the in-memory pane keeps its full history.
/// Cells dominate the file (~170 serialized bytes each, measured
/// 2026-09-22), so an uncapped 10 000-line pane at 80 cols serializes to a
/// 136 MB state whose final shutdown save held SIGTERM exit for two
/// minutes. 100 000 cells (~1 250 lines at 80 cols, ~17 MB) keeps the
/// newest context while bounding the save far below the exit budget.
/// cap: Scrollback cells restored per pane from an untrusted on-disk state file.
pub(super) const MAX_PERSISTED_SCROLLBACK_CELLS: usize = 100_000;

/// Restore bounds for a state file's window size — the same floor and
/// ceiling the streaming layer enforces on a client's terminal-size request
/// (`crate::streaming::server::{MIN_COLS, MAX_COLS, MIN_ROWS, MAX_ROWS}`),
/// mirrored here because the `mux` feature does not enable `streaming`
/// (ARC-113b).
pub(super) const MIN_RESTORED_COLS: u16 = 2;
pub(super) const MIN_RESTORED_ROWS: u16 = 1;
/// cap: Columns one restored window may claim from an untrusted state file.
pub(super) const MAX_RESTORED_COLS: u16 = 1_000;
/// cap: Rows one restored window may claim from an untrusted state file.
pub(super) const MAX_RESTORED_ROWS: u16 = 500;

/// Truncate oversized cell clusters in a saved snapshot: one written by an
/// older build or edited by hand is otherwise copied into every viewer's
/// seed. The rest of the cell is kept.
pub(super) fn clamp_restored_cell_clusters(snapshot: &mut TerminalSnapshot) {
    for grid in [&mut snapshot.grid, &mut snapshot.alt_grid] {
        for cell in grid.cells.iter_mut().chain(&mut grid.scrollback_cells) {
            if cell.combining().len() <= MAX_COMBINING_MARKS {
                continue;
            }
            // `Cell` has no public way to drop marks; its serde shape does.
            let Ok(mut value) = serde_json::to_value(&*cell) else {
                continue;
            };
            if let Some(marks) = value.get_mut("combining").and_then(|m| m.as_array_mut()) {
                marks.truncate(MAX_COMBINING_MARKS);
            }
            if let Ok(clamped) = serde_json::from_value(value) {
                *cell = clamped;
            }
        }
    }
}

/// Clamp a state file's window size to the restore bounds: the size feeds
/// the factory's grid allocation, so a corrupt or hostile `cols`/`rows`
/// pair must not reach one unchecked.
pub(super) fn clamp_restored_window_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(MIN_RESTORED_COLS, MAX_RESTORED_COLS),
        rows.clamp(MIN_RESTORED_ROWS, MAX_RESTORED_ROWS),
    )
}

/// Clamp a restored snapshot's grid dimensions (ARC-113c2): each pane's
/// persisted grids ride the state file beside the window size, and
/// `Grid::restore_from_snapshot` adopts their `cols`/`rows`, `cells`, and
/// `wrapped` wholesale — so a hostile snapshot drives the grid's row-major
/// math and allocation the same way a hostile window size does. Hold each
/// grid to the same bounds, reshaping `cells` and `wrapped` to the clamped
/// shape so the restored grid keeps its invariants.
pub(super) fn clamp_restored_grid_dims(snapshot: &mut TerminalSnapshot) {
    for grid in [&mut snapshot.grid, &mut snapshot.alt_grid] {
        let cols = grid.cols.clamp(
            usize::from(MIN_RESTORED_COLS),
            usize::from(MAX_RESTORED_COLS),
        );
        let rows = grid.rows.clamp(
            usize::from(MIN_RESTORED_ROWS),
            usize::from(MAX_RESTORED_ROWS),
        );
        grid.cells.resize(rows * cols, Cell::default());
        grid.wrapped.resize(rows, false);
        grid.cols = cols;
        grid.rows = rows;
    }
}

/// Errors raised while saving or rebuilding persisted mux state.
#[derive(Debug)]
pub enum PersistError {
    /// The state was written under a `format_version` this build does not
    /// know — migrate or refuse, never guess.
    UnsupportedVersion {
        /// `format_version` found in the file.
        found: u32,
        /// `format_version` this build supports.
        supported: u32,
    },
    /// Spawning a restored pane's replacement process failed.
    Mux(MuxError),
    /// Writing the state file failed.
    Io(std::io::Error),
    /// Encoding the state failed.
    Serialize(serde_json::Error),
    /// A layout name outside `[A-Za-z0-9._-]{1,200}`, or one starting with
    /// `.` or `-`.
    InvalidLayoutName {
        /// The rejected name.
        name: String,
    },
    /// The state file violates tree invariants a rebuild cannot honor
    /// (PM-008): a window layout's pane leaf is missing from `panes[]` (or
    /// a pane never appears as a leaf, or an id is duplicated). The file
    /// quarantines and the recovery tiers answer, like a parse failure.
    CorruptTreeState {
        /// What the validation found.
        detail: String,
    },
    /// Capturing a pane's bounded scrollback could not reserve its buffers.
    /// The capture is abandoned whole, so nothing reaches the state file and
    /// the previous good state stays as it was.
    CaptureAlloc {
        /// The pane whose capture failed.
        pane: u32,
        /// The refused reservation.
        source: std::collections::TryReserveError,
    },
}

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PersistError::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported state format_version {found} (supported: {supported})"
                )
            }
            PersistError::Mux(err) => write!(f, "restore failed: {err}"),
            PersistError::Io(err) => write!(f, "state file I/O failed: {err}"),
            PersistError::Serialize(err) => write!(f, "state encoding failed: {err}"),
            PersistError::CaptureAlloc { pane, source } => write!(
                f,
                "state capture abandoned: pane {pane}'s bounded scrollback could not be \
                 reserved ({source}); the previous saved state is kept"
            ),
            // A name valid everywhere else: only a save refuses it.
            PersistError::InvalidLayoutName { name } if super::valid_layout_name(name) => {
                write!(
                    f,
                    "cannot save layout {name:?}: a name ending in .state shares its saved \
                     screens with the name without it"
                )
            }
            PersistError::InvalidLayoutName { name } => {
                write!(
                    f,
                    "invalid layout name {name:?} (allowed: A-Z a-z 0-9 . _ -, up to 200 characters, not starting with . or -)"
                )
            }
            PersistError::CorruptTreeState { detail } => {
                write!(f, "state file violates tree invariants: {detail}")
            }
        }
    }
}

impl std::error::Error for PersistError {}

impl From<MuxError> for PersistError {
    fn from(err: MuxError) -> Self {
        PersistError::Mux(err)
    }
}

impl From<std::io::Error> for PersistError {
    fn from(err: std::io::Error) -> Self {
        PersistError::Io(err)
    }
}

impl From<serde_json::Error> for PersistError {
    fn from(err: serde_json::Error) -> Self {
        PersistError::Serialize(err)
    }
}

/// Current wall clock in Unix milliseconds; `0` if the clock reads before
/// the epoch.
pub(super) fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The whole server's persisted state — the file's top level.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistState {
    /// Envelope version; see [`FORMAT_VERSION`].
    pub format_version: u32,
    /// When this state was captured, Unix milliseconds.
    pub saved_at_unix_ms: u64,
    /// The id allocator's counters at capture — `(workspace, session,
    /// window, pane)`, the next id each kind hands out.
    pub next_ids: (u32, u32, u32, u32),
    /// Every live session, in id order.
    pub sessions: Vec<PersistSession>,
    /// Every live workspace, in id order. A session appears in exactly
    /// one workspace's `sessions` list; a session id absent from
    /// `sessions` above is skipped at restore (defensive against a
    /// hand-edited file, not a migration path).
    pub workspaces: Vec<PersistWorkspace>,
    /// The `+N` number of the daemon's active workspace, when one exists.
    pub active_workspace: Option<u32>,
    /// Named paste buffers (`set-buffer`/`show-buffer`).
    pub buffers: HashMap<String, String>,
    /// The tree's per-boot nonce (`grid_store` mixes it into every grid
    /// revision), riding the in-memory capture so the write can name a
    /// revision for a pane whose snapshot is materialized at write time
    /// (PM-014). `None` on a loaded state and never serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) persist_nonce: Option<String>,
}

/// One persisted workspace: the level above sessions.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistWorkspace {
    /// The workspace's `+N` number.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// The member sessions' `$N` numbers, in workspace order.
    pub sessions: Vec<u32>,
    /// Index into `sessions` of the workspace's active session.
    pub active_session_index: usize,
    /// Keep-one-tab respawn ([`crate::mux::tree::MuxWorkspace::respawn_last`]).
    /// Absent (off) in files written before the option existed, and
    /// omitted while off so those files keep their shape.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub respawn_last: bool,
    /// The workspace's explicit exit action
    /// ([`crate::mux::tree::MuxWorkspace::exit_action`], the
    /// `set-exit-action` choice). Absent in files written before the
    /// option existed, and omitted while unset so those files keep
    /// their shape.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub exit_action: Option<String>,
    /// The workspace's git-worktree backing
    /// ([`crate::mux::tree::MuxWorkspace::worktree`]). Absent in files
    /// written before worktree workspaces existed and omitted for an
    /// ordinary workspace, so the envelope version stays put.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub worktree: Option<PersistWorktreeLink>,
    /// The workspace's restore policy
    /// ([`crate::mux::config::RestorePolicy`], the
    /// `set-workspace-restore-policy` choice), stored as its spelled
    /// name. Absent (the `agent-resume` default) in files written before
    /// the option existed, and omitted while unset so those files keep
    /// their shape.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub restore_policy: Option<String>,
}

/// A persisted [`crate::mux::tree::WorktreeLink`]. Paths are stored the
/// way pane cwds are (lossy UTF-8 strings).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistWorktreeLink {
    /// The repo's main checkout — the group key.
    pub repo: String,
    /// This workspace's checkout.
    pub checkout: String,
    /// The checkout's branch; `None` for a detached HEAD.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub branch: Option<String>,
}

impl From<&crate::mux::tree::WorktreeLink> for PersistWorktreeLink {
    fn from(link: &crate::mux::tree::WorktreeLink) -> Self {
        Self {
            repo: link.repo.to_string_lossy().into_owned(),
            checkout: link.checkout.to_string_lossy().into_owned(),
            branch: link.branch.clone(),
        }
    }
}

impl From<&PersistWorktreeLink> for crate::mux::tree::WorktreeLink {
    fn from(link: &PersistWorktreeLink) -> Self {
        Self {
            repo: PathBuf::from(&link.repo),
            checkout: PathBuf::from(&link.checkout),
            branch: link.branch.clone(),
        }
    }
}

/// One persisted session.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistSession {
    /// The session's `$N` number.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Index into `windows` of the active window.
    pub active_window_index: usize,
    /// The session's windows, in order.
    pub windows: Vec<PersistWindow>,
    /// The session environment. May hold secrets, so it never rides the
    /// state file: the writer lands it as an env sidecar
    /// (`env_store::write_env_records`) and a load merges it back
    /// (`env_store::attach_env_sidecars`). The field stays readable —
    /// files written before the split embedded it inline — but a save
    /// skips it when empty, so a fresh file carries no env at all. Absent
    /// in files written before the field existed, which load with an
    /// empty environment.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")
    )]
    pub env: std::collections::BTreeMap<String, String>,
}

/// One persisted window: its layout tree plus the panes that tree references.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistWindow {
    /// The window's `@N` number.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Window width in columns.
    pub cols: u16,
    /// Window height in rows.
    pub rows: u16,
    /// The `@N`-style number of the active pane — a plain number, like `id`,
    /// so the envelope carries no newtype coupling.
    pub active_pane: u32,
    /// The interior pane structure; its leaf ids reference `panes` below.
    pub layout: LayoutTree,
    /// The window's panes. Carried beside the layout (D3.2) so restore can
    /// spawn each live pane's replacement process (or build a held-dead
    /// pane, ARC-114) before re-hanging content.
    pub panes: Vec<PersistPane>,
}

/// One persisted pane: its captured terminal and how to respawn its process.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistPane {
    /// The pane's `%N` number.
    pub id: u32,
    /// The pane's full terminal state — screen, scrollback, modes. In a
    /// v4 file this is `None`: the grid rides its own content-addressed
    /// file beside the state file, named by [`Self::grid_rev`], and a
    /// load merges it back before the rebuild (`grid_store`). In-memory
    /// captures always carry it; a v3 file carries it inline (the
    /// migration-on-read source). A load whose grid file is missing
    /// leaves it `None` — the pane restores structure and process without
    /// its saved screen, never a failed boot.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub terminal: Option<TerminalSnapshot>,
    /// The grid file's revision token — `<daemon-nonce>-<pane-instance>-<generation>x<cols>x<rows>`,
    /// the snapshot cache's own validity key under a per-boot nonce. The
    /// writer lands `<grid_store>/pane-<id>-<rev>.grid.json` only when
    /// that exact name does not exist (same rev ⇒ same cached snapshot ⇒
    /// same bytes), so an unchanged pane's grid is never rewritten. Absent
    /// on v3 files (the terminal is inline there) and on panes whose
    /// capture held no terminal.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub grid_rev: Option<String>,
    /// The under-lock capture handle (ARC-032, PM-014): the save worker
    /// materializes this pane's bounded snapshot from it at write time,
    /// one pane at a time, so a flooded tree's save peaks at one
    /// materialized grid instead of every pane's at once. `Some` only
    /// between `collect_persist_capture` and the write that consumes it —
    /// never serialized and never set on a load. While it is set,
    /// `terminal` is `None` and `grid_rev` is filled by that write from
    /// the capture's snapshot key. The name can lag the write-time
    /// screen by one save when output lands between capture and write;
    /// the name is still a valid cache key, because a pane's generation
    /// only advances when its content does — the same name always
    /// implies the same bytes.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) snapshot_parts: Option<crate::mux::pane::PaneSnapshotParts>,
    /// The command the pane ran (`None` = the default shell).
    pub spawn_command: Option<String>,
    /// The pane's user title (`select-pane -T`), when set. Skipped when
    /// absent (an untitled pane serializes byte-identically to the older
    /// format) and defaulted on load, so pre-title save files still
    /// restore.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub user_title: Option<String>,
    /// The pane's own border color (`select-pane -b`), `#rrggbb`, when
    /// set. Skipped when absent and defaulted on load, on the same terms
    /// as `user_title`.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub border_color: Option<String>,
    /// Agent session identity, when a hook claimed this pane (Phase 6,
    /// task 6.1). Skipped when absent so a non-agent pane serializes
    /// byte-identically to the pre-change format.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub agent_session: Option<PersistAgentSession>,
    /// The pane's last cwd, so a restore re-lands the pane — and a resumed
    /// agent — where it left off instead of in the daemon's start
    /// directory. Skipped when absent and defaulted on load, so pre-cwd
    /// save files still restore. It is captured from the shell's OSC 7
    /// report (for a live pane only when that names this machine), else the
    /// child's live cwd, else the directory the pane was spawned in.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub cwd: Option<String>,
    /// The OSC 7 hostname that came with [`Self::cwd`], only when the cwd
    /// was an OSC 7 report (a remote shell's report names its host). Restore
    /// seeds it beside the cwd on a held-dead pane so `respawn-pane` still
    /// rejects a remote directory (SEC-128). Skipped when absent and
    /// defaulted on load, so older save files restore as before. A live pane
    /// is saved without a remote host, and a restore ignores the cwd of a
    /// live pane in an older file whose host is not local.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub cwd_host: Option<String>,
    /// The pane was held dead (its process observed exited) at save time
    /// (ARC-114). A restore brings it back held-dead — processless, its
    /// frozen screen intact, `respawn-pane` available — instead of
    /// respawning it. Skipped when false and defaulted on load, so older
    /// save files (and older daemons reading newer ones) treat every pane
    /// as live, which is the pre-ARC-114 respawn behavior.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub dead: bool,
    /// The held-dead pane's recorded exit code; meaningful only with
    /// [`Self::dead`]. Skipped when absent, defaulted on load.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub exit_code: Option<i32>,
    /// The pane was created with `--restore start-command`: a restore
    /// re-runs its start command — every flag — instead of an agent
    /// resume invocation, handing the hook-reported session id to the
    /// command as `PAR_MUX_RESUME_SESSION_ID` so a wrapper can pass
    /// `--resume` itself. Skipped when false and defaulted on load, so
    /// pre-flag save files restore exactly as before (and an older
    /// daemon reading a newer file ignores the field).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub restore_start_command: bool,
    /// The agent's ORIGINAL launch arguments, verbatim JSON argv — the
    /// typed words an `agent-start` sent the pane (the `[daemon.agent-append]`
    /// words excluded; config re-derives and dedupes them at restore), so a
    /// restore composes the resume from what the agent was actually launched
    /// with instead of the hook's minimal resume shape. Only meaningful with
    /// a persisted `agent_session`; restore parses it (a malformed string
    /// degrades to the historical chain) and gates on the program word
    /// naming the claimed agent before trusting the tail. Skipped when
    /// absent and defaulted on load.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub agent_launch_argv: Option<String>,
    /// The pane was started through an agent resume and that agent has
    /// ended: a restore gives it a shell, not the launch command, which
    /// would submit the first prompt again. The start-command choice and an
    /// `agent_session` both outrank it. Skipped when false.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub resumed_agent: bool,
}

/// The agent-session identity hooks write into pane metadata, persisted so
/// the resume path (Phase 6 tasks 6.2/6.3) survives a restart — live
/// metadata dies with the process. The wire contract is id-OR-path (the
/// shipped pi/omp extensions send path-only refs), so neither field alone
/// gates the capture: whichever the metadata holds travels. `resume_argv`
/// is the agent's own reported invocation, stored verbatim as a JSON argv
/// string — the hook-first override the per-agent table falls back from.
///
/// The last-known state rides along (`state`/`state_source`/`message`) so
/// a restored pane stays on the roster without waiting for its agent's
/// next hook report. Staleness is bounded twice: the liveness sweep clears
/// a claim whose agent is provably out of the pane's process tree (the
/// resumed invocation counts — restore spawns it), and the agent's next
/// accepted report rewrites the state. Absent on older state files
/// (`serde(default)`), where the post-restart roster is simply empty.
///
/// Deliberately absent: `agent_session_start_source` (stale and misleading
/// after a restart; task 6.4 reads it from the post-restore report instead)
/// and the sweep's liveness-miss counters and `agent_seq` (process-local
/// bookkeeping: a restored pane reports its own sequence from scratch).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PersistAgentSession {
    /// The agent label (`metadata["agent"]`).
    pub agent: String,
    /// The session id, when the metadata holds one.
    pub session_id: Option<String>,
    /// The transcript path, when the metadata holds one.
    pub session_path: Option<String>,
    /// The reporting script's own source tag.
    pub source: Option<String>,
    /// The reported resume invocation, verbatim JSON argv.
    pub resume_argv: Option<String>,
    /// The reporting agent process's pid, tree-validated at report time
    /// (hook v5) — the save gate's identity-liveness probe (card
    /// 01a1a765). Absent on v4-era saves and unstamped reports.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub agent_pid: Option<i32>,
    /// The claim was displaced (card 01a25c88): another pane of the same
    /// agent took the session this claim still names, so the restore
    /// keeps the claim on the roster marked superseded but resumes
    /// nothing — no resume invocation, no per-agent table shape, no
    /// saved start command, no PAR_MUX_RESUME_SESSION_ID. Absent (false)
    /// in files written before the option existed.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "std::ops::Not::not")
    )]
    pub superseded: bool,
    /// The agent process's own working directory at save time — the
    /// directory the resume spawn should re-enter. The pane's cwd tracks
    /// the SHELL (OSC 7, child cwd, spawn floor), but an agent that moved
    /// itself into a worktree leaves the shell behind in the main
    /// checkout; resuming from the shell's directory lands the session
    /// fenced out of its worktree (card 01a1fb05c3).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub agent_cwd: Option<String>,
    /// The last-known agent state (`metadata["agent_state"]`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub state: Option<String>,
    /// Who authored the state: `"hook"` or `"scrape"`
    /// (`metadata["agent_state_source"]`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub state_source: Option<String>,
    /// The blocked reason, whitespace-collapsed at the report door
    /// (`metadata["agent_message"]`).
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub message: Option<String>,
    /// The agent process's exec-time environment, captured at save time
    /// (macOS `KERN_PROCARGS2`, Linux `/proc/<pid>/environ`) so a restore
    /// relaunches the resume invocation with it instead of the daemon's
    /// launch context. Mux-managed keys (`PAR_MUX_*`, `COLUMNS`, `LINES`)
    /// are stripped at capture (`agent_env_key_stale_for_spawn`); the
    /// identity set is re-exported fresh at every spawn. Absent on Windows
    /// and whenever the process env was unreadable at every save since the
    /// pane's identity was claimed.
    ///
    /// Never rides the state file (card 01a1fa94a26c): the capture sweeps
    /// up every secret the agent ran with, so the writer lands it in the
    /// env sidecar store (`0600`, owner-only, identity-paired) beside the
    /// state file and a load merges it back before the rebuild. The field
    /// stays readable — files written before the split embedded it inline,
    /// and in-memory captures carry it — but no fresh file serializes it.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub env: Option<BTreeMap<String, String>>,
}

/// Environment keys that never ride an agent-env capture into the state
/// file or a restore spawn, listed EXPLICITLY rather than by the
/// `PAR_MUX_*` prefix: the mux contract/identity set (re-exported fresh
/// by every spawn — a captured socket endpoint belongs to the daemon that
/// is gone) and the terminal-size pair (stale at restore by definition;
/// the PTY is sized at spawn and apps read the winsize, not the env), so
/// a user's mux CONFIG overrides (`PAR_MUX_CONFIG`, `PAR_MUX_CONTROL`)
/// survive capture and restore like any other environment setting.
pub(super) fn agent_env_key_stale_for_spawn(name: &str) -> bool {
    matches!(
        name,
        "COLUMNS"
            | "LINES"
            | "PAR_MUX_PANE_ID"
            | "PAR_MUX_SOCKET"
            | "PAR_MUX_CONTROL_SOCKET"
            | "PAR_MUX_ENV"
            | "PAR_MUX_SESSION_ID"
            | "PAR_MUX_SESSION"
            | "PAR_MUX_WINDOW_ID"
            | "PAR_MUX_BIN"
            | "PAR_MUX_RESUME_SESSION_ID"
            | "CLAUDECODE"
            | "CLAUDE_CODE_SESSION_ID"
            | "CLAUDE_CODE_CHILD_SESSION"
            | "CLAUDE_CODE_MESSAGING_TOKEN"
            | "OMPCODE"
            | "CODEX_THREAD_ID"
            | "KITTY_PID"
            | "KITTY_WINDOW_ID"
    )
}

/// `env` without the [`agent_env_key_stale_for_spawn`] keys.
pub(super) fn strip_agent_env_for_persistence(
    env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    env.into_iter()
        .filter(|(name, _)| !agent_env_key_stale_for_spawn(name))
        .collect()
}
