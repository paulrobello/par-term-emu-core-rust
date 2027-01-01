//! Named-layout handlers: save-layout, load-layout, list-layouts,
//! kill-layout. The store itself lives in `mux::persist`; `load-layout` is
//! the one handler that replaces the live tree.

use super::*;
use crate::mux::persist;
use std::path::PathBuf;

/// The layouts store this daemon serves: beside the state file when the
/// server runs persisting, so `--state-dir` relocates the store; the
/// platform default for embedders and tests that dispatch without a
/// persisting server.
fn layouts_dir(ctx: &Ctx<'_>) -> PathBuf {
    ctx.layouts_dir
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(persist::layouts_dir)
}

/// The layout group's router; `route_command` sends only this group's
/// variants here.
pub(super) fn route_layout_command(ctx: &Ctx<'_>, command: MuxCommand) -> Outcome {
    match command {
        MuxCommand::SaveLayout { name } => cmd_save_layout(ctx, &name),
        MuxCommand::LoadLayout { name, force } => cmd_load_layout(ctx, &name, force),
        MuxCommand::ListLayouts => Outcome::ok(
            ctx,
            &persist::list_layouts_in_dir(&layouts_dir(ctx)).join("\n"),
        ),
        MuxCommand::KillLayout { name } => cmd_kill_layout(ctx, &name),
        other => unreachable!("route_command sent a non-layout command: {other:?}"),
    }
}

/// `save-layout <name>`: capture under the tree lock, write with it
/// released (the file write must not stall every other client).
fn cmd_save_layout(ctx: &Ctx<'_>, name: &str) -> Outcome {
    if let Err(err) = persist::check_layout_save_name(name) {
        return Outcome::err(ctx, &err.to_string());
    }
    let capture = ctx.tree.lock().collect_persist_capture();
    let state = match capture.try_capture() {
        Ok(state) => state,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    match persist::save_layout_state_in_dir(&layouts_dir(ctx), &state, name) {
        Ok(_) => Outcome::ok(ctx, &format!("layout saved: {name}")),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// A missing layout file is the common mistake (a typo); name the layout
/// instead of surfacing the raw I/O text. A decode failure means the file
/// is not a layout at all, so name it corrupt instead of quoting serde's
/// encoding text. Other errors keep their Display.
fn layout_error_message(err: &persist::PersistError, name: &str) -> String {
    match err {
        persist::PersistError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
            format!("no such layout: {name}")
        }
        persist::PersistError::Serialize(_) => format!("corrupt layout: {name}"),
        other => other.to_string(),
    }
}

fn cmd_kill_layout(ctx: &Ctx<'_>, name: &str) -> Outcome {
    match persist::kill_layout_in_dir(&layouts_dir(ctx), name) {
        Ok(()) => Outcome::ok(ctx, &format!("layout killed: {name}")),
        Err(err) => Outcome::err(ctx, &layout_error_message(&err, name)),
    }
}

/// `load-layout [-f] <name>`: replace the live tree with the stored layout.
/// Refuses while any pane is alive unless `force`, because the swap kills
/// their processes.
fn cmd_load_layout(ctx: &Ctx<'_>, name: &str, force: bool) -> Outcome {
    let mut state = match persist::load_layout_in_dir(&layouts_dir(ctx), name) {
        Ok(state) => state,
        Err(err) => return Outcome::err(ctx, &layout_error_message(&err, name)),
    };
    // Lock order: the config lock is taken and released on its own, then
    // the tree lock. The two are never held together here, so no ordering
    // against the other handlers can invert.
    let (keeps_dead_panes, agent_append) = match ctx.config {
        Some(config) => {
            let config = config.lock();
            (
                config.exit_action != crate::mux::config::ExitAction::Remove,
                config.agent_append.clone(),
            )
        }
        None => (false, crate::mux::config::AgentAppend::default()),
    };
    let factory = {
        let guard = ctx.tree.lock();
        let live = guard.panes.values().filter(|pane| !pane.dead()).count();
        if live > 0 && !force {
            return Outcome::err(
                ctx,
                &format!("load-layout: {live} live pane(s) would be killed; pass -f to replace"),
            );
        }
        guard.factory()
    };
    // Restore policy `none` says what a restart does. This load asks for the
    // stored panes, so they come up as under the default policy, and the
    // workspaces get the policy back before the swap.
    let no_restore = crate::mux::config::RestorePolicy::NoRestore;
    let mut skipped_at_restart = Vec::new();
    for workspace in &mut state.workspaces {
        let policy = workspace
            .restore_policy
            .as_deref()
            .and_then(crate::mux::config::RestorePolicy::parse);
        if policy == Some(no_restore) {
            workspace.restore_policy = None;
            skipped_at_restart.push(crate::mux::ids::WorkspaceId(workspace.id));
        }
    }
    // Spawning the stored panes runs off the tree lock. Their programs are
    // held until the ones they replace have ended, so they can take what
    // those hold (a port, a lock file). Declared before `fresh`, so an
    // unwind drops it last.
    let held = HeldPrograms::default();
    let mut fresh = match MuxTree::from_persist_state_with_policy(
        &state,
        Box::new(SharedFactory {
            factory,
            held: held.clone(),
        }),
        keeps_dead_panes,
        &agent_append,
        &crate::mux::config::daemon_agent_resume_prompt(),
    ) {
        Ok(tree) => tree,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    // The restore holds a pane it cannot spawn as a dead placeholder, the
    // right thing at boot. Here the live panes would be killed for it, so keep
    // the live tree.
    let unstarted = fresh.restore_failures;
    if unstarted > 0
        && crate::mux::tree::with_tree(ctx.tree, |tree| {
            tree.panes.values().any(|pane| !pane.dead())
        })
    {
        // The live tree's: a stop waits for its kills, not `fresh`'s.
        let kills = crate::mux::tree::with_tree(ctx.tree, |tree| Arc::clone(&tree.kills));
        // SIGKILL ends a stopped group, so they are not run first.
        held.forget();
        kill_replaced(&kills, fresh);
        return Outcome::err(
            ctx,
            &format!(
                "load-layout: {unstarted} pane(s) could not be started beside the running \
                 ones; nothing was changed (the daemon log says why)"
            ),
        );
    }
    for workspace in skipped_at_restart {
        if let Err(err) = fresh.set_workspace_restore_policy(workspace, Some(no_restore)) {
            log::warn!("par-mux: load-layout: restore policy of {workspace} lost: {err}");
        }
    }
    // The new panes reuse ids: nothing owed for the old ones may lead them.
    // A killed pane's id can be among the new ones, so cut both sets.
    let mut outgoing: Vec<_> =
        crate::mux::tree::with_tree(ctx.tree, |tree| tree.panes.keys().copied().collect());
    outgoing.extend(fresh.panes.keys().copied());
    for &pane_id in &outgoing {
        ctx.output_epoch.cut_output(pane_id);
    }
    for pane_id in fresh.panes.keys().copied().collect::<Vec<_>>() {
        if let Some(pane) = fresh.pane_mut(pane_id) {
            pane.on_output_sink(OutputSink(Arc::new(pane_output_sink(
                ctx.clients,
                pane_id,
                ctx.output_epoch,
            ))));
        }
    }
    let old = {
        let mut guard = ctx.tree.lock();
        fresh.inherit_daemon_state(&mut guard);
        // The clients' grids are unchanged, so none of them reports again.
        fresh.refit_viewed_windows();
        // Silence the outgoing panes so their last bytes cannot reach
        // clients under ids the new tree reuses.
        for pane_id in guard.panes.keys().copied().collect::<Vec<_>>() {
            if let Some(pane) = guard.pane_mut(pane_id) {
                pane.detach_output();
            }
        }
        for &pane_id in &outgoing {
            ctx.output_epoch.restore_output(pane_id);
        }
        std::mem::replace(&mut *guard, fresh)
    };
    let old_panes: Vec<PaneId> = old.panes.keys().copied().collect();
    let old_windows: Vec<WindowId> = old.windows.keys().copied().collect();
    let kills = Arc::clone(&old.kills);
    kill_replaced(&kills, old);
    // Windows cannot hold a program, so there the two overlap.
    #[cfg(unix)]
    {
        let limit = REPLACED_EXIT_WAIT;
        #[cfg(test)]
        let limit = REPLACED_EXIT_WAIT_OVERRIDE.get().unwrap_or(limit);
        kills.wait(limit);
    }
    drop(held);
    // Read after the wait: another client's change has gone out by now, and
    // an older layout must not follow it.
    let notifications = crate::mux::tree::with_tree(ctx.tree, |new| {
        replacement_notifications(&old_panes, old_windows, new)
    });
    // The inherited cell size re-fit the new panes under the lock.
    crate::mux::tree::deliver_pending_observer_events(ctx.tree);
    let reply = Outcome::ok(ctx, &format!("layout loaded: {name}"));
    notifications.into_iter().fold(reply, Outcome::notifying)
}

/// What clients are told after `new` replaced a tree holding `old_panes` and
/// `old_windows`, in an order a viewer can
/// follow. A pane id in both runs a new program, and its respawn line gives a
/// mirror its new window before the old window's line arrives. The exits
/// follow, since a respawn line clears a client's exit cue. A layout change
/// queues here, not through `with_layout`, which would send it first.
fn replacement_notifications(
    old_panes: &[PaneId],
    mut old_windows: Vec<WindowId>,
    new: &MuxTree,
) -> Vec<TmuxNotification> {
    let mut panes: Vec<PaneId> = new.panes.keys().copied().collect();
    panes.sort_unstable();
    let mut notifications: Vec<_> = panes
        .iter()
        .filter(|id| old_panes.contains(id))
        .map(|id| TmuxNotification::PaneRespawned {
            pane_id: id.to_string(),
        })
        .collect();
    notifications.extend(panes.iter().filter_map(|id| {
        let pane = new.panes.get(id).filter(|pane| pane.dead())?;
        Some(TmuxNotification::PaneExited {
            pane_id: id.to_string(),
            exit_code: pane.exit_code(),
        })
    }));
    old_windows.sort_unstable();
    notifications.extend(old_windows.into_iter().map(|id| {
        layout_change_notification(new, id).unwrap_or_else(|| TmuxNotification::WindowClose {
            window_id: id.to_string(),
        })
    }));
    notifications.push(TmuxNotification::SessionsChanged);
    notifications.push(TmuxNotification::WorkspacesChanged);
    notifications
}

/// Kill the panes of a tree the swap gave up, as `kill-pane` does: their
/// drop alone would leave the rest of each pane's process group running.
/// Off the reply's path, since a pane that traps SIGHUP is slow to die.
fn kill_replaced(kills: &Arc<crate::mux::tree::Kills>, mut tree: MuxTree) {
    for (_, pane) in tree.panes.drain() {
        kills.kill(pane);
    }
}

/// How long a load waits for the replaced programs before it lets the new
/// ones run.
#[cfg(unix)]
const REPLACED_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(all(test, unix))]
thread_local! {
    /// Replaces [`REPLACED_EXIT_WAIT`] for this thread's loads.
    static REPLACED_EXIT_WAIT_OVERRIDE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The process groups a load has started and stopped. Dropping it lets them
/// run, on every path out of the load.
#[derive(Clone, Default)]
struct HeldPrograms(Arc<HeldGroups>);

#[derive(Default)]
struct HeldGroups(Arc<parking_lot::Mutex<Vec<u32>>>);

impl HeldPrograms {
    /// Stop `pane`'s program. The pane's child leads its process group.
    fn hold(&self, pane: &crate::mux::pane::MuxPane) {
        if let Some(group) = pane.child_pid() {
            if signal_group(group, Held::Stop) {
                let mut groups = (self.0).0.lock();
                groups.push(group);
                #[cfg(unix)]
                if groups.len() == 1 {
                    keep_stopped(Arc::clone(&(self.0).0));
                }
            }
        }
    }

    /// Leave them stopped, for a caller that kills them.
    fn forget(&self) {
        (self.0).0.lock().clear();
    }
}

impl Drop for HeldGroups {
    fn drop(&mut self) {
        for group in self.0.lock().drain(..) {
            signal_group(group, Held::Run);
        }
    }
}

/// Repeat the stop until the list is emptied, which [`HeldPrograms::forget`]
/// and the release do. macOS can undo a stop that lands while the program is
/// in `exec`: the process stops, then runs again a few milliseconds later.
/// The list's lock orders each repeat before the release's `SIGCONT`.
#[cfg(unix)]
fn keep_stopped(groups: Arc<parking_lot::Mutex<Vec<u32>>>) {
    let spawned = std::thread::Builder::new()
        .name("par-mux-load-hold".into())
        .spawn(move || loop {
            {
                let mut groups = groups.lock();
                // A group that is gone is dropped: its id can be reused.
                groups.retain(|&group| {
                    signal_group(group, Held::Stop)
                        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
                });
                if groups.is_empty() {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        });
    if let Err(err) = spawned {
        log::warn!("par-mux: load-layout: a held program may run early: {err}");
    }
}

#[derive(Clone, Copy)]
enum Held {
    Stop,
    Run,
}

#[cfg(unix)]
fn signal_group(leader: u32, state: Held) -> bool {
    let Some(group) = libc::pid_t::try_from(leader).ok().filter(|&id| id > 1) else {
        return false;
    };
    let signal = match state {
        Held::Stop => libc::SIGSTOP,
        Held::Run => libc::SIGCONT,
    };
    // SAFETY: `group` is a pane child's own group, id above 1.
    unsafe { libc::killpg(group, signal) == 0 }
}

#[cfg(not(unix))]
fn signal_group(_leader: u32, _state: Held) -> bool {
    false
}

/// Lets the swap reuse the live tree's `Arc<dyn PaneFactory>` where
/// `from_persist_state_with_policy` wants a `Box`, holding each program it
/// starts.
struct SharedFactory {
    factory: Arc<dyn PaneFactory>,
    held: HeldPrograms,
}

impl PaneFactory for SharedFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &crate::mux::pane::SpawnContext<'_>,
    ) -> Result<crate::mux::pane::MuxPane, MuxError> {
        let pane = self.factory.create_pane(id, cols, rows, command, context)?;
        self.held.hold(&pane);
        Ok(pane)
    }

    fn create_argv_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        argv: &[String],
        context: &crate::mux::pane::SpawnContext<'_>,
    ) -> Result<crate::mux::pane::MuxPane, MuxError> {
        let pane = self
            .factory
            .create_argv_pane(id, cols, rows, argv, context)?;
        self.held.hold(&pane);
        Ok(pane)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<crate::mux::pane::MuxPane, MuxError> {
        self.factory
            .create_dead_pane(id, cols, rows, command, exit_code)
    }
}

#[cfg(all(test, unix))]
mod tests;
