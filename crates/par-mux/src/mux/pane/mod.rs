//! Panes: PTY ownership, output plumbing, and the factory seam.
//!
//! Layout: the [`MuxPane`] struct lives here; `state` holds its identity,
//! titles, agent claim, and activity stamps, `lifecycle` the spawn record,
//! process liveness, and the [`PaneFactory`] seam, `output` terminal access,
//! PTY input and resize, and the [`OutputSink`] forwarders, `snapshot` the
//! persistence capture, and `error` [`MuxError`]. Each sibling carries the
//! tests for its own methods. Every item the rest of the crate reaches at
//! the historical `crate::mux::pane::` path is re-exported below.

mod error;
#[cfg(windows)]
mod exit_wait;
mod lifecycle;
mod output;
mod snapshot;
mod state;

use crate::mux::ids::PaneId;
pub use error::MuxError;
#[cfg(test)]
pub(crate) use lifecycle::test_support;
pub use lifecycle::{
    AgentPaneFactory, PaneFactory, ScrollbackBudget, ShellPaneFactory, SpawnContext, TerminalSeed,
    DEFAULT_SCROLLBACK, DEFAULT_SCROLLBACK_BUDGET_CELLS,
};
pub use output::OutputSink;
use par_term_emu_core::pty_session::PtySession;
use parking_lot::Mutex;
use snapshot::SnapshotCacheEntry;
pub(crate) use snapshot::{capped_snapshot_from_parts, process_cwd, PaneSnapshotParts};
pub(crate) use state::{now_epoch_ms, AgentEnvSnapshot};
use std::collections::HashMap;
use std::sync::Arc;

/// See [`MuxPane::kept_resume`].
#[derive(Clone)]
pub(crate) struct KeptResume {
    pub session: crate::mux::persist::PersistAgentSession,
    pub launch_argv: Option<String>,
}

/// Shared with a save, which finishes off the tree lock.
pub(crate) type KeptResumeSlot = Arc<Mutex<Option<KeptResume>>>;

/// One pane: a PTY, its terminal emulator, and its metadata.
///
/// `metadata` is extension seam S2 — empty in the base server, and the place an
/// agent layer later records `agent`, `agent_status`, and session identity
/// without changing this struct.
pub struct MuxPane {
    id: PaneId,
    /// Unique among every pane this process built. A respawn keeps the pane
    /// id and restarts the PTY generation, so the grid revision needs it.
    instance: u64,
    /// The saved record of a pane a restore could not spawn. The pane is
    /// held dead, and saves write this record back so a later start retries.
    pub(crate) unrestored: Option<std::sync::Arc<crate::mux::persist::PersistPane>>,
    /// The pane was started through a resume invocation, or as the shell
    /// that replaces one. Saved while the pane holds no session, so a
    /// restart gives it a shell and not the launch command again.
    pub(crate) resumed_agent: bool,
    /// The identity a restore resumed, until the agent is seen running.
    /// Saves write it when the claim is gone, so a resume that could not
    /// run is retried at the next start.
    pub(crate) kept_resume: KeptResumeSlot,
    /// Windows: the threadpool wait that reports the session's exit, which
    /// the ConPTY reader never does. Declared before `session` so it is
    /// released first: the wait needs its handle of the process open until
    /// it is unregistered.
    #[cfg(windows)]
    #[expect(dead_code, reason = "held only for its Drop (releasing the wait)")]
    exit_wait: Option<exit_wait::ExitWait>,
    session: PtySession,
    /// The command this pane's process was spawned with (`None` = default
    /// shell), recorded at spawn so a save/restore cycle (par-mux.md D3.5)
    /// can respawn the same program.
    spawn_command: Option<String>,
    /// The cwd this pane was SPAWNED in, recorded at creation as the
    /// persistence floor: when neither the shell's OSC 7 report nor the
    /// child's live cwd is available at capture time (agent panes running
    /// a TUI never emit OSC 7, and a churn-killed or load-stalled child
    /// has no readable cwd), the save still names the directory a restore
    /// should re-land the pane in. The OSC 7 report supersedes it the
    /// moment a shell publishes one.
    spawn_cwd: Option<std::path::PathBuf>,
    /// The user-set pane title (`select-pane -T`): sticky — the program's
    /// OSC 0/2 title never overwrites it, the documented divergence from
    /// tmux recorded in par-mux.md. `None` = no user title;
    /// [`MuxPane::effective_title`] falls back to the terminal's live OSC
    /// title instead.
    user_title: Option<String>,
    /// The pane's own border color (`select-pane -b`), `#rrggbb`: the
    /// render-mode client paints this pane's border in it whatever the
    /// client's border colors are. `None` = the client's colors. Persisted;
    /// carried across a respawn like the user title.
    border_color: Option<String>,
    /// The pane was created with `--restore start-command`: a restore
    /// re-runs its start command instead of an agent resume invocation,
    /// handing the hook-reported session id to the command as
    /// `PAR_MUX_RESUME_SESSION_ID`. Persisted; carried across a respawn
    /// like the user title.
    restore_start_command: bool,
    /// The process has been observed dead by a liveness pass. The pane is
    /// HELD in this state (remain-on-exit): its frozen screen stays for
    /// `respawn-pane` to restart in place.
    dead: bool,
    /// The recorded exit code, valid once `dead` — `None` when the OS had
    /// no exit status to report as the death was observed.
    exit_code: Option<i32>,
    /// When this pane's process was spawned (a respawn is a new pane) —
    /// the keep-one-tab respawn's crash-loop guard reads its age.
    spawned_at: std::time::Instant,
    metadata: HashMap<String, String>,
    /// The agent label the process table has matched in this pane. Only such
    /// a label is swept from a pane without hook authority: an agent behind
    /// ssh or a wrapper, or one not started yet, never matches. Ephemeral,
    /// cleared with the claim.
    pub(crate) matched_agent: Option<String>,
    /// The claimed agent's process as the last accepted hook report found
    /// it. Not the claim's `agent_pid` stamp, which the save gate reads.
    /// Ephemeral, cleared with the claim.
    pub(crate) claimed_process: Option<i32>,
    /// The hook-reported telemetry, parsed and encoded once on write so the
    /// roster reads it without re-parsing JSON under the tree lock
    /// (ARC-113). Ephemeral like the rest of the claim: never persisted,
    /// cleared with it ([`crate::mux::hooks::clear_agent_claim`]).
    pub(crate) telemetry: Option<crate::mux::hooks::StoredTelemetry>,
    /// The host probe's typed sample, each field stamped (ARC-113).
    pub(crate) host_telemetry: Option<crate::mux::host_probe::HostTelemetry>,
    /// The last accepted report `seq` per reporting source (herdr's
    /// `hook_report_sequences`; ARC-113). Reports without a source share
    /// the empty-string bucket.
    pub(crate) seq_by_source: HashMap<String, u64>,
    /// Transitions of the stored agent state INTO `working` or `blocked`,
    /// from any writer (hook, scrape). `agent-prompt -w` reads it as its
    /// anti-stall evidence: a counter, not the current state, so a
    /// working→idle bounce between two polls still counts, and the seen
    /// flip (`done`→`idle`) never does. Ephemeral, never persisted.
    pub(crate) agent_activity: u64,
    /// Epoch ms of the last accepted hook report (state, session, or
    /// telemetry), 0 = none. The report half of the roster's
    /// `last_activity_at` (output is the other half); the roster's
    /// `last_report_at` token reads it directly. Ephemeral, never persisted.
    last_report_at: u64,
    /// Epoch ms of the last CLIENT-sent input written to this pane's PTY
    /// (`send-keys` and `paste-buffer` — attach chunks, the streamer
    /// bridge, and control clients all land there), 0 = none. Deliberately
    /// separate from the agent-hook `last_report_at` clock: a supervisor
    /// must tell a human's keystrokes from an agent's own reports (D35).
    /// Ephemeral, never persisted.
    last_client_input_at: u64,
    /// Epoch ms the pane last had a viewer — the seen rule's slot (some
    /// client's focused window shows it zoomed-or-active), 0 = never. The
    /// per-dispatch viewed pass refreshes it while a viewer holds the pane,
    /// so it freezes when the last viewer leaves, never before. Ephemeral,
    /// never persisted.
    last_viewed_at: u64,
    /// What the agent showed of itself beyond output and reports — its
    /// transcript growing, its process tree burning CPU, its print-mode
    /// argv (`crate::mux::progress`). The third input of the roster's
    /// `last_activity_at`, and the one a headless worker has. Ephemeral,
    /// never persisted; cleared with the claim.
    pub(crate) progress: crate::mux::progress::AgentProgress,
    /// Last persistence snapshot, valid while the terminal has not changed
    /// since it was taken — see [`MuxPane::persisted_snapshot`]. Shared
    /// handle so a capture started under the tree lock can finish OFF it
    /// (ARC-032).
    snapshot_cache: Arc<Mutex<Option<SnapshotCacheEntry>>>,
    /// The last env read from the pane's claimed agent process, keyed to
    /// the session identity it was read under — the save's fallback when
    /// the read fails (see `capture_agent_env` in `persist/save.rs`), and
    /// the seed a restore plants so the next save retains what the state
    /// file carried. Interior-mutable so the save path can refresh it from
    /// its `&self` capture walk.
    agent_env: Arc<Mutex<Option<AgentEnvSnapshot>>>,
    /// The pane's own hook-only endpoint (ENH-039), bound by the factory
    /// when the daemon runs with `--pane-endpoints`. `Drop` removes the
    /// endpoint's socket file when the pane is killed or respawned; a crash
    /// leaves the remnant for the daemon's startup sweep. Held for its
    /// `Drop` side effect only — nothing reads the value.
    #[expect(dead_code, reason = "held only for its Drop (endpoint teardown)")]
    pub(crate) pane_endpoint: Option<std::sync::Arc<crate::mux::server::PaneEndpoint>>,
    /// This pane's slice of the daemon-wide scrollback budget, returned
    /// when the pane drops (a kill, a respawn's replaced pane, a removed
    /// window). Held for its `Drop` only.
    pub(crate) _scrollback_grant: lifecycle::ScrollbackGrant,
}
