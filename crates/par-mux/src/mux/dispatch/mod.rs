//! Per-command dispatch: one handler per [`MuxCommand`] variant plus the
//! shared post-dispatch tail.
//!
//! Each handler is small and shape-identical: take the tree lock, run one
//! tree operation, and report an [`Outcome`] — the reply block, lifecycle
//! notifications, issuer-only notifications, and the window whose layout
//! changed. The tail then emits everything in wire order, saves state for
//! mutating commands (par-mux.md D3.3), and returns the reply. Adding a
//! tmux command is one `parse_<cmd>` in [`crate::mux::command`], one
//! [`MuxCommand`] variant, one `cmd_<name>` handler in its group file, the
//! variant in that group's or-pattern in `route_command`, and its arm in
//! the group's `route_<group>_command` router.
//!
//! [`crate::mux::server`] keeps the accept loop, client threads, and the
//! broadcast sinks this module calls into.

use crate::mux::command::{list_commands_body, MuxCommand, ResizeAdjustment, SendKeysPayload};
use crate::mux::emit::{emit, emit_block, emit_block_flags};
use crate::mux::foreground::ProcessTable;
use crate::mux::ids::{AnyTarget, PaneId, SessionId, Target, WindowId, WorkspaceId};
use crate::mux::layout::SplitDirection;
use crate::mux::pane::{MuxError, OutputSink, PaneFactory};
use crate::mux::persist::SaveOrigin;
use crate::mux::server::{
    broadcast_layout_change, capture_range, collect_save, layout_change_notification,
    pane_output_sink, record_and_broadcast, replay_pane_exited_lines, replay_window_add_lines,
    Clients, OutputEpoch, PersistTx, ShutdownSignal,
};
use crate::mux::tree::{MuxTree, SpawnPlan};
use base64::Engine as _;
use par_term_emu_core::tmux_control::TmuxNotification;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Default pane size for sessions and windows created without an explicit
/// size.
const DEFAULT_COLS: u16 = 80;
/// Default pane size for sessions and windows created without an explicit
/// size.
const DEFAULT_ROWS: u16 = 24;

/// The paste buffer's name (single-buffer, no numbered stack — D3 non-goal).
/// tmux's `set-buffer`/`show-buffer` grammar accepts an explicit `-b <name>`,
/// but Phase 2's client never sends one, so every buffer command targets
/// this one slot under the hood.
const DEFAULT_BUFFER: &str = "default";

// Handlers by command group (ARC-003); `dispatch_command` below routes to
// them by name.
mod agents;
mod buffers;
mod client;
mod layouts;
mod panes;
mod sessions;
#[cfg(all(test, unix))]
mod size_follow_tests;
mod uploads;
mod windows;
mod worktrees;
use agents::*;
use buffers::*;
use client::*;
// The ordered replay re-export (server/client.rs) rebuilds the seed reply
// through the same body builder and flag space as the dispatch handler, so
// the two export forms cannot drift (card 01a19947).
#[cfg(test)]
pub(super) use client::replay_reply_body;
pub(super) use client::{
    hidden_keyboard_token, program_colors, replay_reply_body_with_history, replay_reply_flags,
};
use layouts::*;
use panes::*;
use sessions::*;
pub(crate) use sessions::{workspace_roster_changed, workspace_roster_fingerprint};
use uploads::*;
use windows::*;
use worktrees::*;

// QA-113 test hook: when set on the dispatching thread, `dispatch_command`
// panics before running the command, so the containment tests can drive a
// guaranteed panic. Thread-local (QA-222): the former process-global flag
// panicked commands every concurrently running test dispatched during the
// injection window, forcing the mux::server tests to run serially.
#[cfg(test)]
thread_local! {
    pub(crate) static PANIC_ON_COMMAND: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Queues one line on the issuing connection, charged to its reply bound;
/// false when the connection takes no more.
pub(crate) type Issuer<'a> = dyn Fn(String) -> bool + 'a;

/// The per-dispatch context every handler shares.
pub(super) struct Ctx<'a> {
    /// The issuing connection's id ([`CLIENT_SEQ`]'s counter) — the key the
    /// client's sizing contribution is recorded under. `None` for embedders
    /// and tests that dispatch without a running accept loop; their
    /// `refresh-client -C` then keeps the legacy direct-resize behavior.
    pub(super) client_id: Option<u64>,
    /// The whole pane tree behind its lock.
    pub(super) tree: &'a Arc<Mutex<MuxTree>>,
    /// Connected clients' broadcast senders.
    pub(super) clients: &'a Clients,
    /// The issuing client's per-connection command counter — the `%begin`/
    /// `%end` number the reply block carries.
    pub(super) command_number: u32,
    /// The server's shutdown request, for `kill-server`. `None` for
    /// embedders and tests that dispatch without a running accept loop.
    pub(super) shutdown: Option<&'a ShutdownSignal>,
    /// The daemon's applied settings copy, behind its lock — what
    /// `reload-config` compares a re-read file against and what it would
    /// update. `None` for embedders and tests that dispatch without a
    /// configured server: `reload-config` then reports every setting
    /// restart-required (there is no applied copy to diff or update).
    pub(super) config: Option<&'a Mutex<crate::mux::config::EffectiveConfig>>,
    /// The daemon's layouts dir — the state file's directory + `layouts`,
    /// set when the server runs persisting, so `--state-dir` relocates the
    /// named-layout store beside the state file. `None` for embedders and
    /// tests that dispatch without a persisting server: the store keeps
    /// the platform default (`persist::layouts_dir`).
    pub(super) layouts_dir: Option<&'a std::path::Path>,
    /// The daemon-wide output epoch — the pane-stream seed's race check
    /// (see [`crate::mux::server`]'s `pane_output_sink`).
    pub(super) output_epoch: &'a OutputEpoch,
    /// The daemon's in-flight dispatch counter (PM-013): raised while a
    /// command executes so the shutdown save can order itself after every
    /// acknowledged command, and read to refuse new mutating commands once
    /// the shutdown is requested. `None` for embedders and tests.
    pub(super) in_flight: Option<&'a std::sync::atomic::AtomicUsize>,
    /// The issuing client's socket fd, when the transport has one (PM-015):
    /// a parked wait-output probes it for a hang-up the registry-based
    /// check cannot see (a one-shot client never receives a push). `None`
    /// for embedders, tests, and fd-less transports. Unread on Windows,
    /// where the probe has no fd to peek.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) client_fd: Option<i32>,
}

/// What one handler produced: the reply block plus everything the shared
/// tail emits around it.
pub(super) struct Outcome {
    /// The `%begin`…`%end` block answering the command.
    pub(super) reply: String,
    /// Lifecycle notifications broadcast to every connected client.
    pub(super) notifications: Vec<TmuxNotification>,
    /// Notifications sent only to the issuing client (`%session-changed`).
    pub(super) issuer_only: Vec<TmuxNotification>,
    /// The windows a `%layout-change` is broadcast for, in order —
    /// usually one; a pane move touches both its windows.
    pub(super) layout_changed: Vec<WindowId>,
    /// Whether the handler's tree operation landed — gates persistence
    /// alongside [`MuxCommand::mutates`], so a mutating command that failed
    /// (`kill-pane` of an unknown pane) does not save.
    pub(super) succeeded: bool,
}

impl Outcome {
    /// A successful handler's reply block over `body`.
    fn ok(ctx: &Ctx<'_>, body: &str) -> Self {
        Self {
            reply: emit_block(ctx.command_number, body, true),
            notifications: Vec::new(),
            issuer_only: Vec::new(),
            layout_changed: Vec::new(),
            succeeded: true,
        }
    }

    /// [`Self::ok`] with non-default closing flags — the replay reply's
    /// `gen=<N>` fence token (card 01a205ba) rides the closing line,
    /// never the body: the body is the seed byte stream every consumer
    /// feeds to an emulator verbatim.
    fn ok_flags(ctx: &Ctx<'_>, body: &str, flags: &str) -> Self {
        Self {
            reply: emit_block_flags(ctx.command_number, body, true, flags),
            notifications: Vec::new(),
            issuer_only: Vec::new(),
            layout_changed: Vec::new(),
            succeeded: true,
        }
    }

    /// A failed handler's error block over `message`.
    fn err(ctx: &Ctx<'_>, message: &str) -> Self {
        Self {
            reply: emit_block(ctx.command_number, message, false),
            notifications: Vec::new(),
            issuer_only: Vec::new(),
            layout_changed: Vec::new(),
            succeeded: false,
        }
    }

    /// Queue a lifecycle broadcast.
    fn notifying(mut self, notification: TmuxNotification) -> Self {
        self.notifications.push(notification);
        self
    }

    /// Queue a notification for the issuing client only.
    fn telling_issuer(mut self, notification: TmuxNotification) -> Self {
        self.issuer_only.push(notification);
        self
    }

    /// Queue a `%layout-change` window.
    fn with_layout(mut self, window_id: WindowId) -> Self {
        self.layout_changed.push(window_id);
        self
    }
}

/// Dispatch one parsed command: run its handler, then the shared tail.
///
/// `persist` (the daemon always passes one): when a mutating command
/// succeeded, the state is captured under the tree lock and handed to the
/// server's persist worker, which writes it off the lock (ARC-003;
/// par-mux.md D3.3 — D3.3 accepts losing the last window on `kill -9`, so
/// per-command synchronous durability is not required). `issuer` is the
/// channel of the client that sent the command, for notifications that
/// concern that client specifically; lifecycle broadcasts go to everyone
/// via `ctx.clients`.
///
/// The tail emits in the pre-decomposition wire order — `%layout-change`
/// first (it carries the geometry the pane-changed notification is read
/// against), then lifecycle broadcasts, then the issuer-only notifications.
pub(super) fn dispatch_command(
    command: MuxCommand,
    ctx: &Ctx<'_>,
    persist: Option<&PersistTx>,
    issuer: Option<&Issuer<'_>>,
) -> String {
    // QA-113 test hook: force a dispatcher panic to exercise the client
    // thread's containment (see `dispatch_contained`).
    #[cfg(test)]
    if crate::mux::dispatch::PANIC_ON_COMMAND.with(std::cell::Cell::get) {
        panic!("injected dispatcher panic (QA-113)");
    }
    let mutates = command.mutates();
    // PM-013: once a shutdown is requested, no new mutating command
    // executes — a reply that says "created" after the shutdown save
    // snapshot is a lie the client cannot discover. Read-only commands
    // keep working during teardown.
    if mutates && ctx.shutdown.is_some_and(|shutdown| shutdown.is_raised()) {
        return emit_block(ctx.command_number, "server shutting down", false);
    }
    let reloads_settings = matches!(
        command,
        MuxCommand::ReloadConfig | MuxCommand::SetOption { .. }
    );
    // Count the dispatch as in-flight for the shutdown save's ordering
    // (PM-013); the guard also covers the containment path.
    struct InFlightGuard<'a>(&'a std::sync::atomic::AtomicUsize);
    impl Drop for InFlightGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let _guard = ctx.in_flight.map(|counter| {
        counter.fetch_add(1, Ordering::Relaxed);
        InFlightGuard(counter)
    });
    let outcome = route_command(command, ctx, issuer);
    emit_outcome(&outcome, ctx, issuer);
    let seen = crate::mux::hooks::mark_viewed_done_seen(&mut ctx.tree.lock());
    for notification in &seen {
        record_and_broadcast(ctx.tree, ctx.clients, notification);
    }
    let changed = mutates && outcome.succeeded;
    if changed {
        persist_state(ctx, persist);
    }
    crate::mux::tree::deliver_pending_observer_events(ctx.tree);
    // The cadence worker sleeps between its passes (IMP-004), so whatever a
    // command changed reaches it through a wake rather than its next
    // deadline: a mutated tree may have a pane to scrape, or be empty and
    // start exit-when-empty; a reloaded setting is read fresh by the
    // workers that park on it (badges, exit-when-empty).
    if changed || reloads_settings {
        crate::mux::background::wake();
    }
    outcome.reply
}

/// Route a command to its handler group. Wildcard-free on purpose: a new
/// [`MuxCommand`] variant fails to compile here until it is assigned a
/// group, and the group router then needs its arm.
fn route_command(command: MuxCommand, ctx: &Ctx<'_>, issuer: Option<&Issuer<'_>>) -> Outcome {
    match command {
        command @ (MuxCommand::NewSession { .. }
        | MuxCommand::RenameSession { .. }
        | MuxCommand::KillSession { .. }
        | MuxCommand::ListSessions { .. }
        | MuxCommand::HasSession { .. }
        | MuxCommand::ShowOptions
        | MuxCommand::DaemonEnvironment
        | MuxCommand::SetOption { .. }
        | MuxCommand::NewWorkspace { .. }
        | MuxCommand::ListWorkspaces { .. }
        | MuxCommand::SelectWorkspace { .. }
        | MuxCommand::SwitchClient { .. }
        | MuxCommand::RenameWorkspace { .. }
        | MuxCommand::KillWorkspace { .. }
        | MuxCommand::SetWorkspaceRespawn { .. }
        | MuxCommand::SetExitAction { .. }
        | MuxCommand::SetWorkspaceRestorePolicy { .. }
        | MuxCommand::KillServer) => route_session_command(ctx, command),
        command @ (MuxCommand::NewWindow { .. }
        | MuxCommand::SelectWindow { .. }
        | MuxCommand::KillWindow { .. }
        | MuxCommand::RenameWindow { .. }
        | MuxCommand::ListWindows { .. }
        | MuxCommand::MoveWindow { .. }
        | MuxCommand::SwapWindows { .. }) => route_window_command(ctx, command),
        command @ (MuxCommand::ListPanes { .. }
        | MuxCommand::SendKeys { .. }
        | MuxCommand::KillPane { .. }
        | MuxCommand::SplitWindow { .. }
        | MuxCommand::SelectPane { .. }
        | MuxCommand::PaneTitle { .. }
        | MuxCommand::PaneInfo { .. }
        | MuxCommand::PaneExitedReplay
        | MuxCommand::WindowAddReplay { .. }
        | MuxCommand::ClearHistory { .. }
        | MuxCommand::ResizePane { .. }
        | MuxCommand::SwapPanes { .. }
        | MuxCommand::SelectLayout { .. }
        | MuxCommand::BreakPane { .. }
        | MuxCommand::JoinPane { .. }
        | MuxCommand::RespawnPane { .. }) => route_pane_command(ctx, command, issuer),
        command @ (MuxCommand::CapturePane { .. }
        | MuxCommand::WaitOutput { .. }
        | MuxCommand::SetBuffer { .. }
        | MuxCommand::SetClientColors { .. }
        | MuxCommand::SetClientCellBorders { .. }
        | MuxCommand::SetClientGraphics { .. }
        | MuxCommand::SetEnvironment { .. }
        | MuxCommand::ShowBuffer
        | MuxCommand::PasteBuffer { .. }
        | MuxCommand::Version
        | MuxCommand::Doctor
        | MuxCommand::ReloadConfig
        | MuxCommand::ShowNotification { .. }
        | MuxCommand::ListCommands { .. }) => route_buffer_command(ctx, command),
        command @ (MuxCommand::UploadBegin { .. }
        | MuxCommand::UploadChunk { .. }
        | MuxCommand::UploadCommit { .. }
        | MuxCommand::UploadAbort { .. }) => route_upload_command(ctx, command),
        command @ (MuxCommand::RefreshClient { .. }
        | MuxCommand::ListAgents
        | MuxCommand::Events { .. }
        | MuxCommand::ClientSnapshot { .. }
        | MuxCommand::PaneStream { .. }) => route_client_command(ctx, command),
        command @ (MuxCommand::WorktreeCreate { .. }
        | MuxCommand::WorktreeOpen { .. }
        | MuxCommand::WorktreeRemove { .. }
        | MuxCommand::ListWorktrees) => route_worktree_command(ctx, command),
        command @ (MuxCommand::SaveLayout { .. }
        | MuxCommand::LoadLayout { .. }
        | MuxCommand::ListLayouts
        | MuxCommand::KillLayout { .. }) => route_layout_command(ctx, command),
        command @ (MuxCommand::AgentStart { .. }
        | MuxCommand::AgentPrompt { .. }
        | MuxCommand::AgentExplain { .. }
        | MuxCommand::AdoptPane { .. }
        | MuxCommand::ReportState { .. }) => route_agent_command(ctx, command),
    }
}

/// Emit an outcome's notifications in the pre-decomposition wire order:
/// `%layout-change` first (it carries the geometry the pane-changed
/// notification is read against), then lifecycle broadcasts, then the
/// issuer-only notifications.
fn emit_outcome(outcome: &Outcome, ctx: &Ctx<'_>, issuer: Option<&Issuer<'_>>) {
    for window_id in &outcome.layout_changed {
        broadcast_layout_change(ctx.tree, ctx.clients, *window_id);
    }
    for notification in &outcome.notifications {
        record_and_broadcast(ctx.tree, ctx.clients, notification);
        // The reaper can close a new window before this announces it, and
        // the tree lock cannot be held across the broadcast: say the close
        // again, so the last line a client reads is right.
        if let TmuxNotification::WindowAdd { window_id, .. } = notification {
            let gone = window_id.parse().is_ok_and(|id| {
                !crate::mux::tree::with_tree(ctx.tree, |t| t.windows.contains_key(&id))
            });
            if gone {
                record_and_broadcast(
                    ctx.tree,
                    ctx.clients,
                    &TmuxNotification::WindowClose {
                        window_id: window_id.clone(),
                    },
                );
            }
        }
    }
    if let Some(issue) = issuer {
        for notification in &outcome.issuer_only {
            // `session-changed` reports a change and goes to this client
            // alone, so its plugin hooks run here. The other issuer-only
            // line, a size report's `%layout-change`, reports no change.
            if issue(emit(notification))
                && matches!(notification, TmuxNotification::SessionChanged { .. })
            {
                crate::mux::plugins::dispatch_notification(notification);
            }
        }
    }
}

/// Expand a `-F` format string against `vars`: every `#{name}` occurrence
/// substitutes its value, an unknown name expands to nothing, and text
/// outside the braces rides verbatim (tmux's contract, minus the
/// conditionals — a caller who needs logic composes it client-side). An
/// unterminated `#{` ends the expansion with the literal remainder.
pub(super) fn format_expansion(format: &str, vars: &[(&str, &str)]) -> String {
    let Some(first) = format.find("#{") else {
        return format.to_string();
    };
    let mut out = format[..first].to_string();
    let mut rest = &format[first + 2..];
    while let Some(close) = rest.find('}') {
        let name = &rest[..close];
        out.push_str(
            vars.iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| *value)
                .unwrap_or(""),
        );
        rest = &rest[close + 1..];
        match rest.find("#{") {
            Some(next) => {
                out.push_str(&rest[..next]);
                rest = &rest[next + 2..];
            }
            None => {
                out.push_str(rest);
                return out;
            }
        }
    }
    // Unterminated `#{`: keep the literal rather than dropping it.
    if !rest.is_empty() {
        out.push_str("#{");
        out.push_str(rest);
    }
    out
}

/// Hand the post-command state to the persist worker, when there is one.
///
/// Collect under the lock (cheap clones and field reads), then capture OFF
/// it — the grid walks and cwd syscalls a cache miss triggers must not
/// stall every client (ARC-032) — and hand off to the worker, which
/// serializes and fsyncs off the lock (ARC-003). A send fails only if the
/// worker is gone; the shutdown save is the durability backstop.
fn persist_state(ctx: &Ctx<'_>, persist: Option<&PersistTx>) {
    if let Some(tx) = persist {
        let (number, capture) = collect_save(ctx.tree);
        // A failed capture sends nothing: the worker keeps the last good
        // state on disk rather than publishing a partial one.
        match capture.try_capture() {
            Ok(state) => {
                let _ = tx.send((number, SaveOrigin::Command, state));
            }
            Err(err) => log::warn!("par-mux: command save skipped: {err}"),
        }
    }
}

/// Phases 2 and 3 of a two-phase spawn (ARC-022/ARC-103): spawn OFF the
/// tree lock with the output sink already in the context — the pane's
/// first bytes are forwarded, not lost before a later wire-up — then
/// re-lock to complete, re-install the same sink (for factories that
/// ignore [`crate::mux::pane::SpawnContext::output`]), and write any
/// start-dir note through the geometry-publishing path (QA-195).
///
/// With the sink live from the first byte, `%output %N` can reach clients
/// before the command's reply and before `%window-add`/`%layout-change`;
/// clients drop output for a pane they have not mapped, which loses at
/// most what was lost before, and the daemon grid always has the bytes.
///
/// The sink takes `clients.lock()` from the PTY reader thread, so this
/// never holds the clients lock while taking the tree lock.
fn spawn_and_wire<P: SpawnPlan>(
    ctx: &Ctx<'_>,
    factory: &dyn PaneFactory,
    plan: P,
    command: Option<&str>,
    note: Option<&str>,
) -> Result<P::Done, MuxError> {
    let pane_id = plan.pane_id();
    let (cols, rows) = plan.size();
    // The request names itself once. The spawn's own `[PTY_SPAWN]` line
    // carries no client, so two of them for one command line cannot say
    // whether one request ran twice or two requests arrived (card
    // 01a257fc96e2: it was two).
    par_term_emu_core::debug_info!(
        "MUX",
        "command #{} from client {} spawning pane {}",
        ctx.command_number,
        ctx.client_id
            .map_or_else(|| "-".to_string(), |id| id.to_string()),
        pane_id
    );
    let sink = OutputSink(Arc::new(pane_output_sink(
        ctx.clients,
        pane_id,
        ctx.output_epoch,
    )));
    let pane = {
        let mut context = plan.spawn_context();
        context.output = Some(&sink);
        factory.create_pane(pane_id, cols, rows, command, &context)?
    };
    let mut guard = ctx.tree.lock();
    let done = plan.complete(&mut guard, pane)?;
    // A respawned pane forwards again; a new id was never cut.
    ctx.output_epoch.restore_output(pane_id);
    if let Some(pane) = guard.pane_mut(pane_id) {
        pane.on_output_sink(sink);
    }
    if let Some(note) = note {
        // Same visibility rule as a restore's gone cwd: the pane says
        // where it landed instead of silently starting elsewhere.
        guard.write_pane_note(pane_id, note.as_bytes());
    }
    Ok(done)
}

/// Build the `%window-add` for a window this dispatch just created, with
/// its layout triple formatted exactly as [`broadcast_layout_change`]
/// renders a `%layout-change` (card 01a0ef3b) — clients lay the new
/// window out without a follow-up notification. A window that vanished
/// between creation and this read degrades to the bare-id form.
fn window_add_notification(tree: &Arc<Mutex<MuxTree>>, window_id: WindowId) -> TmuxNotification {
    let guard = tree.lock();
    crate::mux::server::window_add_notification(&guard, window_id)
        // A window that vanished between creation and this read degrades
        // to the bare-id form.
        .unwrap_or_else(|| TmuxNotification::WindowAdd {
            window_id: window_id.to_string(),
            window_layout: String::new(),
            window_visible_layout: String::new(),
            window_raw_flags: String::new(),
        })
}

/// What [`kill_target`] reports for a kill that landed.
struct Killed<I, T> {
    /// The resolved id of the killed target.
    id: I,
    /// The tree's kill result: the cascaded-away session for kill-window,
    /// the killed windows for kill-session and kill-workspace.
    removed: T,
    /// Whether the workspace roster (set or selection) differs from its
    /// pre-kill snapshot.
    workspaces_changed: bool,
    /// The `(pane_id, agent)` pairs of every claimed pane under the killed
    /// target, snapshotted before the kill — each queues an
    /// `%agent-released` ahead of the removal geometry.
    claims: Vec<(String, String)>,
}

/// The resolve-then-kill step shared by the kill-window, kill-session, and
/// kill-workspace handlers: resolve the target under its own lock (released
/// before the kill), snapshot the killed target's agent claims and the
/// workspace roster, run the tree's kill, and report the roster delta. A
/// resolve failure, then a kill failure, becomes the command's error reply;
/// each handler keeps only its notifications.
fn kill_target<I: Copy, T>(
    ctx: &Ctx<'_>,
    target: Target<I>,
    resolve: impl FnOnce(&MuxTree, Target<I>) -> Result<I, MuxError>,
    kill: impl FnOnce(&mut MuxTree, I) -> Result<T, MuxError>,
    claims: impl FnOnce(&MuxTree, I) -> Vec<(String, String)>,
) -> Result<Killed<I, T>, Outcome> {
    let resolved = resolve(&ctx.tree.lock(), target);
    let id = resolved.map_err(|err| Outcome::err(ctx, &err.to_string()))?;
    let claims = claims(&ctx.tree.lock(), id);
    let fingerprint = workspace_roster_fingerprint(ctx.tree);
    let killed = kill(&mut ctx.tree.lock(), id);
    let removed = killed.map_err(|err| Outcome::err(ctx, &err.to_string()))?;
    Ok(Killed {
        id,
        removed,
        workspaces_changed: workspace_roster_changed(ctx.tree, &fingerprint),
        claims,
    })
}

/// Queue one `%agent-released` per claimed pane — kill-pane's ghost-row
/// rule generalized to the cascade kills: the notices queue AHEAD of the
/// removal geometry (`%window-close` / `%sessions-changed`), so roster
/// consumers empty the claimed row before the window/session it lived in
/// disappears (otherwise the row ghosts in every later snapshot).
fn notify_agent_releases(mut outcome: Outcome, claims: &[(String, String)]) -> Outcome {
    for (pane_id, agent) in claims {
        outcome = outcome.notifying(TmuxNotification::AgentReleased {
            pane_id: pane_id.clone(),
            agent: agent.clone(),
        });
    }
    outcome
}

/// Queue one `%window-close` per killed window, in kill order.
fn notify_window_closes(mut outcome: Outcome, windows: &[WindowId]) -> Outcome {
    for window in windows {
        outcome = outcome.notifying(TmuxNotification::WindowClose {
            window_id: window.to_string(),
        });
    }
    outcome
}

/// The kill cascade's notification tail, shared by kill-window,
/// kill-session, and kill-workspace (QA-242): one `%window-close` per
/// killed window, then the session-set cue, then the workspace-roster cue
/// when the roster changed — the one line order every kill emits.
fn notify_kill_cascade(
    outcome: Outcome,
    windows: &[WindowId],
    workspaces_changed: bool,
) -> Outcome {
    let outcome =
        notify_window_closes(outcome, windows).notifying(TmuxNotification::SessionsChanged);
    if workspaces_changed {
        outcome.notifying(TmuxNotification::WorkspacesChanged)
    } else {
        outcome
    }
}

// Unit tests live outside the src tree (QA-003); `#[path]` keeps them in
// this crate's `cfg(test)` build with the module path and test names
// unchanged. The `tests/unit/` subdirectory is not auto-discovered by
// cargo, so the file is not an integration target.
#[cfg(test)]
#[path = "../../../tests/unit/dispatch_tests.rs"]
pub(crate) mod tests;
