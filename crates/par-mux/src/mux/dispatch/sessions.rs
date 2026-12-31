//! Session, workspace, and server command handlers, plus the workspace
//! roster fingerprint the server's change detection reads.

use super::*;
use crate::mux::pane::MuxError;

/// The session/workspace/server group's router; `route_command` sends only
/// this group's variants here.
pub(super) fn route_session_command(ctx: &Ctx<'_>, command: MuxCommand) -> Outcome {
    match command {
        MuxCommand::NewSession {
            name,
            env,
            workspace,
            window_name,
            start_dir,
            cols,
            rows,
            command,
            restore_start_command,
            detached,
        } => cmd_new_session(
            ctx,
            name,
            env,
            workspace,
            window_name,
            start_dir,
            cols,
            rows,
            command,
            restore_start_command,
            detached,
        ),
        MuxCommand::RenameSession { session, name } => cmd_rename_session(ctx, session, name),
        MuxCommand::KillSession { session } => cmd_kill_session(ctx, session),
        MuxCommand::ListSessions { workspace, format } => cmd_list_sessions(ctx, workspace, format),
        MuxCommand::HasSession { session } => cmd_has_session(ctx, session),
        MuxCommand::ShowOptions => cmd_show_options(ctx),
        MuxCommand::DaemonEnvironment => Outcome::ok(
            ctx,
            &crate::mux::command::encode_environment(std::env::vars_os()),
        ),
        MuxCommand::SetOption { key, value } => cmd_set_option(ctx, &key, &value),
        MuxCommand::NewWorkspace {
            name,
            session_name,
            detached,
        } => cmd_new_workspace(ctx, name, session_name, detached),
        MuxCommand::ListWorkspaces { format } => cmd_list_workspaces(ctx, format),
        MuxCommand::SelectWorkspace { workspace } => cmd_select_workspace(ctx, workspace),
        MuxCommand::SwitchClient { target } => cmd_switch_client(ctx, target),
        MuxCommand::RenameWorkspace { workspace, name } => {
            cmd_rename_workspace(ctx, workspace, name)
        }
        MuxCommand::KillWorkspace { workspace, group } => cmd_kill_workspace(ctx, workspace, group),
        MuxCommand::SetWorkspaceRespawn { workspace, change } => {
            cmd_set_workspace_respawn(ctx, workspace, change)
        }
        MuxCommand::SetExitAction { workspace, action } => {
            cmd_set_exit_action(ctx, workspace, action)
        }
        MuxCommand::SetWorkspaceRestorePolicy { workspace, policy } => {
            cmd_set_workspace_restore_policy(ctx, workspace, policy)
        }
        MuxCommand::KillServer => cmd_kill_server(ctx),
        other => unreachable!("route_command sent a non-session command: {other:?}"),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cmd_new_session(
    ctx: &Ctx<'_>,
    name: Option<String>,
    env: Vec<(String, String)>,
    workspace: Option<Target<WorkspaceId>>,
    window_name: Option<String>,
    start_dir: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    command: Option<String>,
    restore_start_command: bool,
    detached: bool,
) -> Outcome {
    let env: std::collections::BTreeMap<String, String> = env.into_iter().collect();
    let (cwd, note) = resolve_start_dir(start_dir.as_deref());
    // Two-phase spawn (ARC-022): reserve ids under the lock, run the
    // fork/exec OFF it — a slow spawn must not stall every other client —
    // then re-lock to insert and wire. The in-flight session is invisible
    // until the insert lands. The workspace target resolves here (under
    // the lock, against the tree): an unknown one fails the command before
    // anything spawns.
    let (plan, factory, lazy_workspace) = {
        let mut guard = ctx.tree.lock();
        // A nameless new-session takes the lowest unused numeric name
        // (tmux's default), so repeated nameless creates keep working
        // under the unique-names rule.
        let name = name.unwrap_or_else(|| guard.next_session_name());
        let lazy = workspace.is_none() && guard.active_workspace().is_none();
        let workspace_id = match guard.resolve_new_session_workspace(workspace) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        // `-x`/`-y` set the initial grid; absent keeps the construction
        // default (the first client size report re-sizes anyway).
        let cols = cols.unwrap_or(DEFAULT_COLS);
        let rows = rows.unwrap_or(DEFAULT_ROWS);
        let mut plan = match guard.begin_session_at(workspace_id, &name, cols, rows, &env) {
            Ok(plan) => plan,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        if let Some(window_name) = window_name.as_deref() {
            plan = plan.with_window_name(window_name);
        }
        let plan = plan.with_cwd(cwd).with_detached(detached);
        (plan, guard.factory(), lazy.then_some(workspace_id))
    };
    let window_id = plan.window_id;
    let first_pane_id = plan.pane_id;
    let outcome = spawn_and_wire(ctx, &*factory, plan, command.as_deref(), note.as_deref())
        .map(|session_id| (session_id, vec![window_id]));
    match outcome {
        Ok((session_id, window_ids)) => {
            if restore_start_command {
                // Record the pane's restore choice; it persists with the
                // tree and a restart re-runs the start command for it.
                if let Some(pane) = ctx.tree.lock().pane_mut(first_pane_id) {
                    pane.set_restore_start_command(true);
                }
            }
            let mut result = Outcome::ok(ctx, &session_id.to_string());
            for window in window_ids {
                result = result.notifying(window_add_notification(ctx.tree, window));
            }
            // The session set changed on the create side too — one cue for
            // both directions, so a client's "re-query list-sessions"
            // handling is written once.
            result = result.notifying(TmuxNotification::SessionsChanged);
            // `%session-changed` tells the issuer its session is now this
            // one, which a detached create did not do.
            let displayed = crate::mux::tree::with_tree(ctx.tree, |tree| tree.active_session());
            if detached && displayed != Some(session_id) {
                return result;
            }
            // What the tree stored, which is what every later listing shows.
            let stored = crate::mux::tree::with_tree(ctx.tree, |tree| {
                tree.session(session_id).map(|session| session.name.clone())
            });
            result.telling_issuer(TmuxNotification::SessionChanged {
                session_id: session_id.to_string(),
                name: stored.unwrap_or_default(),
            })
        }
        Err(err) => {
            if let Some(id) = lazy_workspace {
                crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
                    tree.discard_empty_workspace(id, None)
                });
            }
            Outcome::err(ctx, &err.to_string())
        }
    }
}

/// `has-session -t <session>`: the existence probe — ok when the target
/// resolves to a live session, `%error` naming it when it does not.
pub(super) fn cmd_has_session(ctx: &Ctx<'_>, session: Target<SessionId>) -> Outcome {
    let guard = ctx.tree.lock();
    match guard.resolve_session_target(session) {
        // Typed `$N` ids pass the resolver through unchecked (its
        // documented contract), so the probe checks the map itself.
        Ok(id) if guard.session(id).is_some() => Outcome::ok(ctx, ""),
        Ok(id) => Outcome::err(ctx, &MuxError::NoSuchSession(id).to_string()),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// `show-options`: the applied settings, one `key=value` line per field.
/// Booleans print as `on`/`off` (tmux's spelling).
pub(super) fn cmd_show_options(ctx: &Ctx<'_>) -> Outcome {
    let Some(config) = ctx.config else {
        return Outcome::err(ctx, "show-options: no applied config on this server");
    };
    // Read before the config lock: the two are never held together.
    let save_error =
        crate::mux::tree::with_tree(ctx.tree, |t| std::sync::Arc::clone(&t.save_error));
    let save_error = save_error.lock().clone();
    let guard = config.lock();
    let on = |b: bool| if b { "on" } else { "off" };
    let mut body = vec![
        format!("exit-empty={}", on(guard.exit_empty)),
        format!("remain-on-exit={}", on(guard.remain_on_exit)),
        format!("mode={}", guard.mode),
        format!("prefix={}", guard.prefix),
        format!("reload={}", guard.reload),
        format!("socket={}", guard.socket),
        format!("state-dir={}", guard.state_dir),
        format!("pane-endpoints={}", on(guard.pane_endpoints)),
        format!("expose-control-socket={}", on(guard.expose_control_socket)),
    ];
    // What an empty `state-dir` stands for in THIS daemon's environment,
    // which a later `--restart` need not share. One line per value, so a
    // directory with a control character is left out.
    if let Some(dir) = crate::mux::config::EffectiveConfig::startup_platform_state_dir()
        .and_then(std::path::Path::to_str)
        .filter(|dir| !dir.chars().any(char::is_control))
    {
        body.push(format!("platform-state-dir={dir}"));
    }
    // Present only while saves fail.
    if let Some(reason) = save_error {
        body.push(format!(
            "last-save-error={}",
            reason.replace(['\r', '\n'], " ")
        ));
    }
    Outcome::ok(ctx, &body.join("\n"))
}

/// `set-option <key> <value>`: the two live daemon booleans. Everything
/// else is restart-required; the file (or `reload-config`) is the durable
/// record, so a set here is deliberately volatile.
pub(super) fn cmd_set_option(ctx: &Ctx<'_>, key: &str, value: &str) -> Outcome {
    let parse_bool = |value: &str| match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Some(true),
        "off" | "false" | "0" => Some(false),
        _ => None,
    };
    let Some(config) = ctx.config else {
        return Outcome::err(ctx, "set-option: no applied config on this server");
    };
    let mut guard = config.lock();
    match key {
        "exit-empty" => match parse_bool(value) {
            Some(on) => {
                guard.exit_empty = on;
                Outcome::ok(ctx, "")
            }
            None => Outcome::err(ctx, "set-option: exit-empty expects on or off"),
        },
        "remain-on-exit" => match parse_bool(value) {
            Some(on) => {
                guard.remain_on_exit = on;
                // The derived exit action follows the legacy boolean so the
                // reaper never acts on a stale fold after a set-option flip.
                guard.exit_action = if on {
                    crate::mux::config::ExitAction::Hold
                } else {
                    crate::mux::config::ExitAction::Remove
                };
                Outcome::ok(ctx, "")
            }
            None => Outcome::err(ctx, "set-option: remain-on-exit expects on or off"),
        },
        other => Outcome::err(
            ctx,
            &format!(
                "set-option: {other:?} is restart-required — set it in the config file and \
                 reload-config; the live keys are exit-empty and remain-on-exit"
            ),
        ),
    }
}

pub(super) fn cmd_kill_server(ctx: &Ctx<'_>) -> Outcome {
    // The same path SIGTERM takes: raise the flag and wake the loops, which
    // ends the accept loop and so runs the final state save and sends
    // `%exit` to every client. The server returns only once this reply is
    // written, or after a bound for a client that does not read.
    match ctx.shutdown {
        Some(signal) => {
            signal.request();
            Outcome::ok(ctx, "")
        }
        None => Outcome::err(ctx, "kill-server: no running server to stop"),
    }
}

pub(super) fn cmd_rename_session(
    ctx: &Ctx<'_>,
    session: Target<SessionId>,
    name: String,
) -> Outcome {
    // Refused at the door rather than silently stripped: the name rides
    // `%session-renamed` to every client, which must carry what was asked.
    if name.chars().any(char::is_control) {
        return Outcome::err(ctx, "name must not contain control characters");
    }
    let session = {
        let guard = ctx.tree.lock();
        match guard.resolve_session_target(session) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        }
    };
    // What the tree stored, which is what every later listing shows.
    let stored = crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
        tree.rename_session(session, &name)?;
        Ok::<_, MuxError>(tree.session(session).map(|s| s.name.clone()))
    });
    match stored {
        Ok(stored) => Outcome::ok(ctx, "").notifying(TmuxNotification::SessionRenamed {
            session_id: session.to_string(),
            name: stored.unwrap_or_default(),
        }),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_kill_session(ctx: &Ctx<'_>, session: Target<SessionId>) -> Outcome {
    let killed = match kill_target(
        ctx,
        session,
        MuxTree::resolve_session_target,
        MuxTree::kill_session,
        |tree, id| {
            let windows = tree
                .session(id)
                .map(|s| s.windows.clone())
                .unwrap_or_default();
            tree.agent_claims_for_windows(&windows)
        },
    ) {
        Ok(killed) => killed,
        Err(outcome) => return outcome,
    };
    // The workspace cue only when the session's death emptied its
    // workspace away.
    notify_kill_cascade(
        notify_agent_releases(Outcome::ok(ctx, ""), &killed.claims),
        &killed.removed,
        killed.workspaces_changed,
    )
}

pub(super) fn cmd_list_sessions(
    ctx: &Ctx<'_>,
    workspace: Option<Target<WorkspaceId>>,
    format: Option<String>,
) -> Outcome {
    // Wire contract: bare `list-sessions` lists EVERY workspace's sessions,
    // one line each, extended from the old `$N: name` shape with a
    // workspace prefix: `+W: wname: $N: name`. A consumer finds the
    // session id at the LAST ` $<digits>:` marker; the workspace fields
    // precede it. `list-sessions -t <workspace>` (id or name) restricts
    // the listing to that one workspace, same line shape. Sessions are
    // listed in workspace order, sessions in workspace-list order.
    // `list-sessions -F <format>` replaces the row shape: one expansion
    // per session (`#{workspace_id}`, `#{workspace_name}`,
    // `#{session_id}`, `#{session_name}`).
    let guard = ctx.tree.lock();
    let workspace_id = match workspace {
        Some(target) => match guard.resolve_workspace_target(target) {
            Ok(id) if guard.workspace(id).is_some() => Some(id),
            Ok(id) => return Outcome::err(ctx, &MuxError::NoSuchWorkspace(id).to_string()),
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        },
        None => None,
    };
    let mut lines: Vec<String> = Vec::new();
    let mut workspaces = guard.workspaces();
    workspaces.sort();
    for ws_id in workspaces {
        let Some(ws) = guard.workspace(ws_id) else {
            continue;
        };
        if let Some(filter) = workspace_id {
            if filter != ws_id {
                continue;
            }
        }
        for session_id in &ws.sessions {
            let Some(session) = guard.session(*session_id) else {
                continue;
            };
            match &format {
                Some(format) => lines.push(super::format_expansion(
                    format,
                    &[
                        ("workspace_id", ws.id.to_string().as_str()),
                        ("workspace_name", ws.name.as_str()),
                        ("session_id", session.id.to_string().as_str()),
                        ("session_name", session.name.as_str()),
                        (
                            "session_active",
                            if ws.sessions.get(ws.active) == Some(session_id) {
                                "1"
                            } else {
                                "0"
                            },
                        ),
                    ],
                )),
                None => lines.push(
                    crate::mux::ipc::SessionRow {
                        workspace: Some((ws.id.to_string(), ws.name.clone())),
                        id: session.id.to_string(),
                        name: session.name.clone(),
                    }
                    .to_string(),
                ),
            }
        }
    }
    Outcome::ok(ctx, &lines.join("\n"))
}

/// `new-workspace [-n name] [--session-name name]`: create the workspace,
/// select it, and reply
/// with its `+N` id. `%workspaces-changed` is the roster cue — one
/// argument-less broadcast covering add, close, select, and rename, the
/// same re-query convention `%sessions-changed` set (clients re-run
/// `list-workspaces` rather than parse a diff).
pub(super) fn cmd_new_workspace(
    ctx: &Ctx<'_>,
    name: Option<String>,
    session_name: Option<String>,
    detached: bool,
) -> Outcome {
    let ws_name = name.unwrap_or_else(|| "main".to_string());
    // A workspace with no sessions cannot be landed on — the panel's
    // ` new ` chip must create a USABLE one: the workspace plus its
    // first session/window spawning the default shell, so the
    // select+land the client runs after the create has something to
    // land on (the manual-pass report: a created workspace highlighted
    // in the side panel while the view stayed on the old one's tabs).
    let (id, previous, plan, factory) = {
        let mut guard = ctx.tree.lock();
        // Workspace names and session names are different namespaces: the
        // workspace always keeps the requested name, and only the first
        // session's name is resolved against the GLOBAL session roster —
        // BEFORE the workspace row exists, so a refusal never leaves a
        // half-created workspace. The default name (the workspace's name)
        // auto-disambiguates tmux-style (`main`, `main-2`, `main-3`, …),
        // so a session holding that name anywhere in the daemon no longer
        // fails the create; an explicit `--session-name` keeps the hard
        // fail — the user asked for that exact name.
        let first_session = match &session_name {
            Some(explicit) => {
                if guard.session_name_taken(explicit) {
                    return Outcome::err(
                        ctx,
                        &MuxError::DuplicateSessionName(explicit.clone()).to_string(),
                    );
                }
                explicit.clone()
            }
            None => {
                let mut candidate = ws_name.clone();
                let mut suffix = 1usize;
                while guard.session_name_taken(&candidate) {
                    let Some(next) = suffix.checked_add(1) else {
                        return Outcome::err(ctx, "new-workspace: session name space exhausted");
                    };
                    suffix = next;
                    candidate = format!("{ws_name}-{suffix}");
                }
                candidate
            }
        };
        let previous = guard.active_workspace();
        let id = if detached {
            guard.new_workspace_detached(&ws_name)
        } else {
            guard.new_workspace(&ws_name)
        };
        (
            id,
            previous,
            guard
                .begin_session_at(
                    id,
                    &first_session,
                    DEFAULT_COLS,
                    DEFAULT_ROWS,
                    &Default::default(),
                )
                .expect("first-session name verified free under the held lock")
                .with_window_name("1")
                .with_detached(detached),
            guard.factory(),
        )
    };
    let window_id = plan.window_id;
    let outcome = spawn_and_wire(ctx, &*factory, plan, None, None)
        .map(|session_id| (session_id, vec![window_id]));
    match outcome {
        Ok((_session_id, window_ids)) => {
            // The reply stays the WORKSPACE id (the wire contract the
            // client's landing parses); the session/window cues ride the
            // notifications.
            let mut result = Outcome::ok(ctx, &id.to_string())
                .notifying(TmuxNotification::WorkspacesChanged)
                .notifying(TmuxNotification::SessionsChanged);
            for window in window_ids {
                result = result.notifying(window_add_notification(ctx.tree, window));
            }
            result
        }
        Err(err) => {
            crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
                tree.discard_empty_workspace(id, previous)
            });
            Outcome::err(ctx, &err.to_string())
        }
    }
}

pub(super) fn cmd_list_workspaces(ctx: &Ctx<'_>, format: Option<String>) -> Outcome {
    // Wire contract: one `+N: name` line per workspace, in id order; the
    // daemon's active workspace's line ends with a space and `active`. A
    // name may end that way too, so `-F` carries `#{workspace_active}`.
    let guard = ctx.tree.lock();
    let active = guard.active_workspace();
    let mut ids = guard.workspaces();
    ids.sort();
    let body = ids
        .iter()
        .filter_map(|id| guard.workspace(*id))
        .map(|ws| {
            let (id, active) = (ws.id.to_string(), Some(ws.id) == active);
            match &format {
                Some(format) => super::format_expansion(
                    format,
                    &[
                        ("workspace_id", id.as_str()),
                        ("workspace_name", ws.name.as_str()),
                        ("workspace_active", if active { "1" } else { "0" }),
                    ],
                ),
                None => crate::mux::ipc::WorkspaceRow {
                    id,
                    name: ws.name.clone(),
                    active,
                }
                .to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    Outcome::ok(ctx, &body)
}

pub(super) fn cmd_select_workspace(ctx: &Ctx<'_>, workspace: Target<WorkspaceId>) -> Outcome {
    let (workspace, session, window, moved, resized) = {
        let mut guard = ctx.tree.lock();
        let workspace = match guard.resolve_workspace_target(workspace) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        let previous = guard.active_workspace();
        let was_session = guard.active_session();
        let was_window = was_session
            .and_then(|s| guard.session(s))
            .and_then(|s| s.windows.get(s.active).copied());
        if let Err(err) = guard.select_workspace(workspace) {
            return Outcome::err(ctx, &err.to_string());
        }
        let session = guard.active_session();
        let window = session
            .and_then(|s| guard.session(s))
            .and_then(|s| s.windows.get(s.active).copied());
        // Shared-selection sync: when the switch moves the displayed view,
        // render clients attached to the left workspace's sessions follow
        // to the new displayed window and `%client-session-changed` tells
        // them so — the `client` field carries the workspace the display
        // moved to, since par-mux has no per-client names. Re-selecting
        // the active workspace (same displayed session and window) is a
        // no-op.
        let moved = was_window != window;
        let resized = match (moved, window) {
            (true, Some(window)) => match previous {
                Some(previous) => guard.follow_workspace_views(previous, window),
                None => guard.follow_workspace_views(workspace, window),
            },
            _ => Vec::new(),
        };
        if let Some(window) = window {
            super::client::pin_issuer_focus(ctx, &mut guard, window);
        }
        (workspace, session, window, moved, resized)
    };
    let mut result = Outcome::ok(ctx, "").notifying(TmuxNotification::WorkspacesChanged);
    if moved {
        if let (Some(session), Some(_)) = (session, window) {
            result = result.notifying(TmuxNotification::ClientSessionChanged {
                client: workspace.to_string(),
                session_id: session.to_string(),
                name: ctx
                    .tree
                    .lock()
                    .session(session)
                    .map(|s| s.name.clone())
                    .unwrap_or_default(),
            });
        }
    }
    for window_id in resized {
        result = result.with_layout(window_id);
    }
    result
}

/// `switch-client [-t <session|window|pane>]`: the displayed-session
/// pointer's read and write. Bare, the reply is the displayed session's
/// `$N` (empty when nothing exists) — what a no-target attach lands on.
/// With a target, the target's session becomes the displayed one (and a
/// window/pane target's window its active window), so a client landing on
/// a sibling session moves the pointer every other path reads — the
/// no-target attach, `select-workspace`'s resume, the follow broadcasts,
/// and the persisted state. A target in the already-displayed session is
/// exactly `select-window` (same `%session-window-changed` /
/// `%window-pane-changed` tab-switch cues). A cross-session switch sends
/// `%client-session-changed` when the displayed window moved — render
/// clients viewing the previously displayed workspace follow, the same
/// cue `select-workspace` sends — plus `%workspaces-changed` when the
/// workspace moved and `%window-pane-changed` for a targeted window.
pub(super) fn cmd_switch_client(ctx: &Ctx<'_>, target: Option<AnyTarget>) -> Outcome {
    let Some(target) = target else {
        let guard = ctx.tree.lock();
        let body = guard
            .active_session()
            .map(|s| s.to_string())
            .unwrap_or_default();
        return Outcome::ok(ctx, &body);
    };
    let switched = {
        let mut guard = ctx.tree.lock();
        let (session, window) = match guard.resolve_new_window_target(target) {
            Ok(resolved) => resolved,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        // Already the displayed session: a window target is exactly a
        // select-window (its %session-window-changed / %window-pane-changed
        // are what tab-switch consumers track); a session target is a no-op.
        if guard.active_session() == Some(session) {
            drop(guard);
            return match window {
                Some(window) => cmd_select_window(ctx, Target::Id(window)),
                None => Outcome::ok(ctx, ""),
            };
        }
        let previous_workspace = guard.active_workspace();
        let was_window = guard
            .active_session()
            .and_then(|s| guard.session(s))
            .and_then(|s| s.windows.get(s.active).copied());
        if let Some(window) = window {
            if let Err(err) = guard.select_window(window) {
                return Outcome::err(ctx, &err.to_string());
            }
        }
        if let Err(err) = guard.display_session(session) {
            return Outcome::err(ctx, &err.to_string());
        }
        let workspace = guard.active_workspace();
        let shown = guard
            .session(session)
            .and_then(|s| s.windows.get(s.active).copied());
        let moved = was_window != shown;
        let resized = match (moved, shown, previous_workspace) {
            (true, Some(shown), Some(previous)) => guard.follow_workspace_views(previous, shown),
            _ => Vec::new(),
        };
        if let Some(shown) = shown {
            super::client::pin_issuer_focus(ctx, &mut guard, shown);
        }
        let name = guard
            .session(session)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        let pane_changed = window.and_then(|w| guard.window(w).map(|win| (w, win.active)));
        (
            session,
            name,
            workspace,
            moved && shown.is_some(),
            workspace != previous_workspace,
            resized,
            pane_changed,
            shown,
        )
    };
    let (session, name, workspace, moved, workspace_moved, resized, pane_changed, shown) = switched;
    // The body names the landed window, the same contract select-window
    // just gained: the render client's roster-click landing reads it (one
    // round trip replaces the pane-info + landing switch chain, card
    // 01a1995a6).
    let mut result = Outcome::ok(ctx, &shown.map(|w| w.to_string()).unwrap_or_default());
    for window_id in resized {
        result = result.with_layout(window_id);
    }
    if workspace_moved {
        result = result.notifying(TmuxNotification::WorkspacesChanged);
    }
    if moved {
        result = result.notifying(TmuxNotification::ClientSessionChanged {
            client: workspace.map(|w| w.to_string()).unwrap_or_default(),
            session_id: session.to_string(),
            name,
        });
    }
    if let Some((window, pane)) = pane_changed {
        result = result.notifying(TmuxNotification::WindowPaneChanged {
            window_id: window.to_string(),
            pane_id: pane.to_string(),
        });
    }
    result
}

pub(super) fn cmd_rename_workspace(
    ctx: &Ctx<'_>,
    workspace: Target<WorkspaceId>,
    name: String,
) -> Outcome {
    let workspace = {
        let guard = ctx.tree.lock();
        match guard.resolve_workspace_target(workspace) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        }
    };
    match ctx.tree.lock().rename_workspace(workspace, &name) {
        // Renames change what list-workspaces renders; same cue.
        Ok(()) => Outcome::ok(ctx, "").notifying(TmuxNotification::WorkspacesChanged),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// `set-workspace-respawn`: apply the change (if any) and reply the
/// flag's resulting state, `on` or `off`.
pub(super) fn cmd_set_workspace_respawn(
    ctx: &Ctx<'_>,
    workspace: Target<WorkspaceId>,
    change: Option<crate::mux::command::RespawnChange>,
) -> Outcome {
    use crate::mux::command::RespawnChange;
    let mut guard = ctx.tree.lock();
    let workspace = match guard.resolve_workspace_target(workspace) {
        Ok(id) => id,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    let current = guard
        .workspace(workspace)
        .map(|ws| ws.respawn_last)
        .unwrap_or(false);
    let next = match change {
        None => current,
        Some(RespawnChange::On) => true,
        Some(RespawnChange::Off) => false,
        Some(RespawnChange::Toggle) => !current,
    };
    if next != current {
        if let Err(err) = guard.set_workspace_respawn(workspace, next) {
            return Outcome::err(ctx, &err.to_string());
        }
    }
    Outcome::ok(ctx, if next { "on" } else { "off" })
}

/// `set-exit-action`: apply the choice (if any) and reply the resulting
/// EFFECTIVE action — the workspace's own when it has chosen one, the
/// daemon's folded `exit-action` default when it has not (`hold` while
/// the legacy `remain-on-exit` boolean stands; `hold` too for an
/// embedded server with no published config).
pub(super) fn cmd_set_exit_action(
    ctx: &Ctx<'_>,
    workspace: Target<WorkspaceId>,
    action: Option<crate::mux::config::ExitAction>,
) -> Outcome {
    let mut guard = ctx.tree.lock();
    let workspace = match guard.resolve_workspace_target(workspace) {
        Ok(id) => id,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    if let Some(next) = action {
        if let Err(err) = guard.set_workspace_exit_action(workspace, Some(next)) {
            return Outcome::err(ctx, &err.to_string());
        }
    }
    let effective = guard
        .workspace(workspace)
        .and_then(|ws| ws.exit_action)
        .unwrap_or_else(|| {
            ctx.config
                .map(|config| config.lock().exit_action)
                .unwrap_or(crate::mux::config::ExitAction::Hold)
        });
    Outcome::ok(ctx, effective.name())
}

/// `set-workspace-restore-policy`: apply the choice (if any) and reply the
/// resulting effective policy — the workspace's own when it has chosen
/// one, `agent-resume` (the historical resume-invocation behavior) when it
/// has not.
pub(super) fn cmd_set_workspace_restore_policy(
    ctx: &Ctx<'_>,
    workspace: Target<WorkspaceId>,
    policy: Option<crate::mux::config::RestorePolicy>,
) -> Outcome {
    let mut guard = ctx.tree.lock();
    let workspace = match guard.resolve_workspace_target(workspace) {
        Ok(id) => id,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    if let Some(next) = policy {
        if let Err(err) = guard.set_workspace_restore_policy(workspace, Some(next)) {
            return Outcome::err(ctx, &err.to_string());
        }
    }
    let effective = guard
        .workspace(workspace)
        .and_then(|ws| ws.restore_policy)
        .unwrap_or(crate::mux::config::RestorePolicy::AgentResume);
    Outcome::ok(ctx, effective.name())
}

pub(super) fn cmd_kill_workspace(
    ctx: &Ctx<'_>,
    workspace: Target<WorkspaceId>,
    group: bool,
) -> Outcome {
    let killed = match kill_target(
        ctx,
        workspace,
        MuxTree::resolve_workspace_target,
        |tree, id| tree.kill_workspace_grouped(id, group),
        |tree, id| {
            // The group rule kills the linked worktree members too
            // (`kill_workspace_grouped` computes the same list), so their
            // claimed panes must snapshot before the kill as well.
            let mut workspaces = vec![id];
            workspaces.extend(tree.linked_worktrees_of(id));
            let mut windows = Vec::new();
            for ws_id in workspaces {
                for session_id in tree
                    .workspace(ws_id)
                    .map(|ws| ws.sessions.clone())
                    .unwrap_or_default()
                {
                    if let Some(session) = tree.session(session_id) {
                        windows.extend(session.windows.iter().copied());
                    }
                }
            }
            tree.agent_claims_for_windows(&windows)
        },
    ) {
        Ok(killed) => killed,
        Err(outcome) => return outcome,
    };
    // The workspace-roster cue is unconditional: the killed workspace
    // itself left the roster.
    notify_kill_cascade(
        notify_agent_releases(Outcome::ok(ctx, ""), &killed.claims),
        &killed.removed,
        true,
    )
}

/// Snapshot the workspace roster for [`workspace_roster_changed`]: the
/// sorted id set plus the active pointer, enough to tell "the workspace
/// set (or its selection) changed" from "it did not".
pub(crate) fn workspace_roster_fingerprint(
    tree: &Arc<Mutex<MuxTree>>,
) -> (Vec<WorkspaceId>, Option<WorkspaceId>) {
    let guard = tree.lock();
    let mut ids = guard.workspaces();
    ids.sort();
    (ids, guard.active_workspace())
}

/// True when the workspace roster's fingerprint changed across a kill
/// cascade — a session's death can empty and remove its workspace, and
/// that removal is the workspace-roster cue clients re-query on.
pub(crate) fn workspace_roster_changed(
    tree: &Arc<Mutex<MuxTree>>,
    before: &(Vec<WorkspaceId>, Option<WorkspaceId>),
) -> bool {
    &workspace_roster_fingerprint(tree) != before
}
