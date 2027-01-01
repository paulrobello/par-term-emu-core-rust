//! Pane command handlers: list, send-keys, kill, split, select, title,
//! info, exited-replay, clear-history, resize, swap, break, join, respawn.

use super::*;
use crate::mux::ids::SessionId;
use crate::mux::layout::LayoutPreset;
use crate::mux::tree::MuxWindow;

/// The pane group's router; `route_command` sends only this group's
/// variants here. `issuer` is for `pane-exited-replay`, which answers on
/// the issuing client's own channel.
pub(super) fn route_pane_command(
    ctx: &Ctx<'_>,
    command: MuxCommand,
    issuer: Option<&Issuer<'_>>,
) -> Outcome {
    match command {
        MuxCommand::ListPanes { target, format } => cmd_list_panes(ctx, target, format),
        MuxCommand::SendKeys { pane, keys } => cmd_send_keys(ctx, pane, &keys),
        MuxCommand::KillPane { pane } => cmd_kill_pane(ctx, pane),
        MuxCommand::SplitWindow {
            target,
            direction,
            percent,
            before,
            detached,
            start_dir,
            command,
        } => cmd_split_window(
            ctx,
            target,
            direction,
            percent,
            before,
            detached,
            start_dir.as_deref(),
            command.as_deref(),
        ),
        MuxCommand::SelectPane {
            pane,
            title,
            border_color,
        } => cmd_select_pane(ctx, pane, title, border_color),
        MuxCommand::PaneTitle { pane } => cmd_pane_title(ctx, pane),
        MuxCommand::PaneInfo { pane, mirror } => cmd_pane_info(ctx, pane, mirror),
        MuxCommand::PaneExitedReplay => cmd_pane_exited_replay(ctx, issuer),
        MuxCommand::WindowAddReplay { session } => cmd_window_add_replay(ctx, session, issuer),
        MuxCommand::ClearHistory { pane } => cmd_clear_history(ctx, pane),
        MuxCommand::ResizePane { pane, adjustment } => cmd_resize_pane(ctx, pane, adjustment),
        MuxCommand::SwapPanes { target, source } => cmd_swap_panes(ctx, target, source),
        MuxCommand::SelectLayout { target, preset } => cmd_select_layout(ctx, target, preset),
        MuxCommand::BreakPane { source, name } => cmd_break_pane(ctx, source, name),
        MuxCommand::JoinPane {
            source,
            target,
            direction,
            percent,
        } => cmd_join_pane(ctx, source, target, direction, percent),
        MuxCommand::RespawnPane {
            pane,
            kill,
            start_dir,
            command,
        } => cmd_respawn_pane(ctx, pane, kill, start_dir.as_deref(), command),
        other => unreachable!("route_command sent a non-pane command: {other:?}"),
    }
}

/// The `list-panes -F` lifecycle tokens for one pane: `(pane_title,
/// pane_dead, pane_exit_code)`. `pane_dead` is `1` while the pane's
/// process is dead and the pane is held (remain-on-exit), `0` otherwise.
/// `pane_exit_code` rides the stored exit status as digits only for a
/// held-dead pane whose status was readable; every other pane reads `-`
/// (alive, or the daemon had no status to read — the same `?`/absent rule
/// `pane-info`'s `exited=` token follows).
fn pane_lifecycle_vars(guard: &MuxTree, pane: PaneId) -> (String, String, String) {
    let Some(target) = guard.pane(pane) else {
        return (String::new(), "0".to_string(), "-".to_string());
    };
    let title = target.effective_title().replace(['\r', '\n'], " ");
    let code = match target.dead() {
        true => target
            .exit_code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string()),
        false => "-".to_string(),
    };
    (
        title,
        if target.dead() { "1" } else { "0" }.to_string(),
        code,
    )
}

/// One pane's `list-panes -F` row: every variable both listing scopes
/// expand. `leaf` is the pane's index in layout order.
fn pane_format_row(
    guard: &MuxTree,
    window: &MuxWindow,
    leaf: usize,
    pane: PaneId,
    format: &str,
) -> String {
    let (session_id, session_name) = guard
        .session_of_window(window.id)
        .and_then(|s| guard.session(s))
        .map(|s| (s.id.to_string(), s.name.as_str()))
        .unwrap_or_default();
    let (window_id, pane_id, leaf) = (window.id.to_string(), pane.to_string(), leaf.to_string());
    let (pane_title, pane_dead, pane_exit_code) = pane_lifecycle_vars(guard, pane);
    // The size needs the pane's terminal lock, which a busy pane holds.
    let (cols, rows) = if format.contains("#{pane_width}") || format.contains("#{pane_height}") {
        guard
            .pane(pane)
            .map(|target| target.terminal().read().size())
            .map(|(cols, rows)| (cols.to_string(), rows.to_string()))
            .unwrap_or_default()
    } else {
        Default::default()
    };
    let flag = |on: bool| if on { "1" } else { "0" };
    super::format_expansion(
        format,
        &[
            ("session_id", session_id.as_str()),
            ("session_name", session_name),
            ("window_id", window_id.as_str()),
            ("window_name", window.name.as_str()),
            ("window_zoomed_flag", flag(window.zoomed.is_some())),
            ("pane_id", pane_id.as_str()),
            ("pane_active", flag(pane == window.active)),
            ("pane_leaf", leaf.as_str()),
            ("pane_index", leaf.as_str()),
            ("pane_width", cols.as_str()),
            ("pane_height", rows.as_str()),
            ("pane_dead", pane_dead.as_str()),
            ("pane_exit_code", pane_exit_code.as_str()),
            ("pane_title", pane_title.as_str()),
            ("pane_user_title", pane_user_title(guard, pane)),
            ("pane_border_color", pane_border_color(guard, pane)),
        ],
    )
}

/// The `list-panes -F` `#{pane_user_title}` value: the pane's sticky user
/// title (`select-pane -T`) alone, empty when none is set — unlike
/// `#{pane_title}`, a program's OSC title never shows through.
fn pane_user_title(guard: &MuxTree, pane: PaneId) -> &str {
    guard
        .pane(pane)
        .and_then(|target| target.user_title())
        .unwrap_or("")
}

/// The `list-panes -F` `#{pane_border_color}` value: the pane's own
/// border color (`select-pane -b`) as `#rrggbb`, empty when none is set.
fn pane_border_color(guard: &MuxTree, pane: PaneId) -> &str {
    guard
        .pane(pane)
        .and_then(|target| target.border_color())
        .unwrap_or("")
}

pub(super) fn cmd_list_panes(
    ctx: &Ctx<'_>,
    target: Option<AnyTarget>,
    format: Option<String>,
) -> Outcome {
    // Wire contract: the bare form replies one line per pane, globally,
    // each just the pane id (`%N`) — the shape every existing client
    // parses. Geometry arrives via %layout-change pushes.
    //
    // `list-panes -t <window|session|pane>` (the attach card's criterion
    // 2, widened by R7 to every scope): a window lists its own panes, a
    // session its active window's, a pane its owning window's — one line
    // per pane in layout leaf order, the same left-to-right/top-to-bottom
    // order `LayoutTree::render` emits leaves in, so `leaf` is the index
    // a client maps tmux layout-string leaves to pane ids by. Fixed
    // positional shape (T4.E): `%N <leaf> <marker>` where marker `*` is
    // the window's active pane and `-` is every other pane.
    //
    // `-F <format>` replaces the row shape: one expansion per pane
    // (`#{session_id}`, `#{session_name}`, `#{window_id}`,
    // `#{window_name}`, `#{pane_id}`, `#{pane_active}`,
    // … — the full set is [`pane_format_row`]'s).
    // ARC-005: the whole listing runs under one scoped lock; the closure
    // extent is the old guard's scope.
    crate::mux::tree::with_tree(ctx.tree, |guard| {
        let Some(target) = target else {
            let mut lines: Vec<String> = Vec::new();
            for s in guard.sessions().iter().filter_map(|s| guard.session(*s)) {
                for w in s.windows.iter().filter_map(|w| guard.window(*w)) {
                    for (leaf, pane) in w.panes().into_iter().enumerate() {
                        lines.push(match &format {
                            Some(format) => pane_format_row(guard, w, leaf, pane, format),
                            None => pane.to_string(),
                        });
                    }
                }
            }
            let body = lines.join("\n");
            return Outcome::ok(ctx, &body);
        };
        // R7: any target kind narrows to a window — a window directly, a
        // session through its active window, a pane through its owner, a
        // name through the window-then-session rule.
        let window_id = match guard.resolve_pane_listing_target(target) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        let Some(window) = guard.window(window_id) else {
            return Outcome::err(ctx, &MuxError::NoSuchWindow(window_id).to_string());
        };
        let body = window
            .panes()
            .into_iter()
            .enumerate()
            .map(|(leaf, pane)| {
                let marker = if pane == window.active { '*' } else { '-' };
                match &format {
                    Some(format) => pane_format_row(guard, window, leaf, pane, format),
                    None => format!("{pane} {leaf} {marker}"),
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        Outcome::ok(ctx, &body)
    })
}

pub(super) fn cmd_send_keys(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    keys: &SendKeysPayload,
) -> Outcome {
    // QA-225 (the paste-buffer shape): a PTY write can block on a full
    // kernel buffer, so it must not run under the tree mutex. Snapshot
    // the terminal (key encoding reads live modes) and the input handle
    // under the lock, then encode and write with the lock released.
    let (terminal, input, pane_id) = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => Ok(id),
            Err(err) => Err(err.to_string()),
        }?;
        let target = match guard.pane(pane) {
            Some(target) => target,
            None => return Err(format!("no such pane: {pane}")),
        };
        match target.input_handle() {
            Ok(handle) => Ok((target.terminal(), handle, pane)),
            Err(err) => Err(err.to_string()),
        }
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    // Navigation/function keys encode against the pane's live modes
    // (DECCKM, kitty flags); the read guard drops before the write.
    let bytes = keys.encode(|| terminal.read());
    match input.write(&bytes) {
        Ok(()) => {
            // Every door a client's keystrokes or pastes enter through —
            // attach chunks, the streamer bridge, control clients — lands
            // on this verb, so this is the human-presence stamp (D35).
            // The pane may have closed on its own output since the write;
            // nothing to stamp then. Off the tree lock, per QA-225.
            crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
                if let Some(target) = tree.pane_mut(pane_id) {
                    target.note_client_input_now();
                }
            });
            Outcome::ok(ctx, "")
        }
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_kill_pane(ctx: &Ctx<'_>, pane: Target<PaneId>) -> Outcome {
    // The agent claim reads BEFORE the kill: the pane (and its claim with
    // it) is gone afterwards, and a claimed pane's removal must reach
    // roster consumers as `%agent-released` — the reaper's own-death path
    // answers through `%pane-exited`, but this explicit kill has no other
    // notice, so its row ghosts in every later roster snapshot otherwise.
    let (pane, claimed) = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        let id = guard.resolve_pane_target(pane).map_err(|e| e.to_string())?;
        let claim = guard.pane(id).and_then(|p| p.agent_claim());
        Ok::<_, String>((id, claim))
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    // kill_pane resolves and returns the owning window: afterwards the
    // pane (and its window membership) is gone and cannot be looked up.
    // The lock guard is let-bound so it is gone before the successor
    // lookup below takes the tree again (parking_lot is not reentrant).
    let workspace_fingerprint = workspace_roster_fingerprint(ctx.tree);
    let outcome = crate::mux::tree::with_tree_mut(ctx.tree, |tree| tree.kill_pane(pane));
    match outcome {
        Ok((window_id, removed_session)) => {
            // The claim's removal notice queues first — the reaper's
            // death-notice-before-removal-geometry order, through the
            // same helper the window/session/workspace cascades use.
            let claims: Vec<(String, String)> = claimed
                .map(|claim| (pane.to_string(), claim.agent))
                .into_iter()
                .collect();
            let mut outcome = notify_agent_releases(Outcome::ok(ctx, ""), &claims);
            // A window whose last pane was killed is REMOVED by
            // tree.kill_pane (an emptied session goes with it) — its
            // clients learn that through %window-close, the same
            // notification kill-window sends. A surviving window keeps
            // an active pane to name, and gets the layout push.
            // Let-bound (not an `if let` scrutinee) so the lock guard is
            // gone before the else branch's workspace re-lock — the
            // scrutinee temporary would otherwise live through the whole
            // if/else (parking_lot is not reentrant).
            let active = crate::mux::tree::with_tree(ctx.tree, |tree| {
                tree.window(window_id).map(|w| w.active)
            });
            if let Some(active) = active {
                outcome
                    .with_layout(window_id)
                    .notifying(TmuxNotification::WindowPaneChanged {
                        window_id: window_id.to_string(),
                        pane_id: active.to_string(),
                    })
            } else {
                outcome = outcome.notifying(TmuxNotification::WindowClose {
                    window_id: window_id.to_string(),
                });
                if removed_session.is_some() {
                    // The window's closure emptied the session: the set of
                    // sessions changed, and tmux says so argument-less.
                    outcome = outcome.notifying(TmuxNotification::SessionsChanged);
                    if workspace_roster_changed(ctx.tree, &workspace_fingerprint) {
                        outcome = outcome.notifying(TmuxNotification::WorkspacesChanged);
                    }
                }
                outcome
            }
        }
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// Resolve a `split-window -c` / `new-window -c` start directory: an
/// existing directory is used as-is; one that does not exist degrades to
/// home — the command's success may not depend on a directory this
/// process does not control (the restore path's rule for a gone persisted
/// cwd) — and the returned note names both so the pane says where it
/// landed instead of silently starting elsewhere.
pub(super) fn resolve_start_dir(start_dir: Option<&str>) -> (Option<PathBuf>, Option<String>) {
    let Some(raw) = start_dir else {
        return (None, None);
    };
    let dir = Path::new(raw);
    if dir.is_dir() {
        return (Some(dir.to_path_buf()), None);
    }
    let home = dirs::home_dir().unwrap_or_default();
    let note = home.is_dir().then(|| {
        format!(
            "\r\npar-mux: {raw} is gone; pane started in {}\r\n",
            home.display()
        )
    });
    (home.is_dir().then_some(home), note)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cmd_split_window(
    ctx: &Ctx<'_>,
    target: AnyTarget,
    direction: SplitDirection,
    percent: u32,
    before: bool,
    detached: bool,
    start_dir: Option<&str>,
    command: Option<&str>,
) -> Outcome {
    let mode = ctx
        .config
        .map(|config| config.lock().split_start_dir.clone())
        .unwrap_or_default();
    let (cwd, note) = resolve_start_dir(start_dir);
    // Two-phase spawn (ARC-022): resolve + reserve under the lock, fork/exec
    // off it, re-lock to insert, wire, and shape the layout. A target killed
    // while the pane spawned fails the insert (the pane is killed tree-side).
    // The start directory is picked between two locks: a mount that does not
    // answer must hold up this command only.
    let (pane, candidates) = match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        // %N splits that pane, @N its window's active pane, $N the
        // session's active window's active pane, a name the pane-title match.
        let pane = guard
            .resolve_split_target(target)
            .map_err(|err| Outcome::err(ctx, &err.to_string()))?;
        // No `-c`: the daemon's split-start-dir setting picks the start
        // directory (an explicit `-c` always wins; `home-dir` and an
        // unknown spelling keep the factory default).
        let candidates: Vec<PathBuf> = match mode.as_str() {
            _ if cwd.is_some() => Vec::new(),
            "previous-pane-dir" => guard
                .pane(pane)
                .map(|p| p.cwd_candidates())
                .unwrap_or_default(),
            "workspace-dir" => guard
                .workspace_of_pane(pane)
                .and_then(|ws| guard.workspace(ws))
                .and_then(|ws| ws.worktree.as_ref())
                .map(|link| link.checkout.clone())
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        Ok((pane, candidates))
    }) {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    // A setting source that is gone (a stale pane cwd, a workspace without a
    // launch folder) keeps the factory default.
    let cwd = cwd.or_else(|| crate::mux::dir_check::first_usable_dir(candidates));
    let (plan, factory) = match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        match guard.begin_split(
            pane,
            direction,
            percent as f32 / 100.0,
            cwd.as_deref(),
            before,
        ) {
            Ok(plan) => Ok((plan.with_detached(detached), guard.factory())),
            Err(err) => Err(Outcome::err(ctx, &err.to_string())),
        }
    }) {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    match spawn_and_wire(ctx, &*factory, plan, command, note.as_deref()) {
        Ok((new_pane, window_id)) => {
            let result = Outcome::ok(ctx, &new_pane.to_string()).with_layout(window_id);
            if detached {
                return result;
            }
            // split-window focuses the new pane (tmux semantics).
            result.notifying(TmuxNotification::WindowPaneChanged {
                window_id: window_id.to_string(),
                pane_id: new_pane.to_string(),
            })
        }
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_select_pane(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    title: Option<String>,
    border_color: Option<String>,
) -> Outcome {
    // ARC-005: resolve, title, color, and select run under one scoped
    // lock; the closure extent is the old guard's scope.
    crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        // The title and the border color land first under the same lock: a
        // failed select reports the pane error and nothing else changed.
        let mut title_notification = None;
        if let Some(title) = title {
            let pane_mut = match guard.pane_mut(pane) {
                Some(p) => p,
                None => return Outcome::err(ctx, &MuxError::NoSuchPane(pane).to_string()),
            };
            if pane_mut.set_user_title(&title) {
                // The notification carries the new USER title (empty = cleared);
                // the display title remains user-or-OSC per the precedence rule.
                title_notification = Some(TmuxNotification::PaneTitleChanged {
                    pane_id: pane.to_string(),
                    title: pane_mut.user_title().unwrap_or("").to_string(),
                });
            }
        }
        let mut color_notification = None;
        if let Some(color) = border_color {
            let pane_mut = match guard.pane_mut(pane) {
                Some(p) => p,
                None => return Outcome::err(ctx, &MuxError::NoSuchPane(pane).to_string()),
            };
            if pane_mut.set_border_color(&color) {
                // The notification carries the stored spelling: empty =
                // cleared, else the lower-case `#rrggbb`.
                color_notification = Some(TmuxNotification::PaneBorderColor {
                    pane_id: pane.to_string(),
                    color: pane_mut.border_color().unwrap_or("").to_string(),
                });
            }
        }
        match guard.select_pane(pane) {
            Ok(window_id) => {
                let mut outcome = Outcome::ok(ctx, "").with_layout(window_id).notifying(
                    TmuxNotification::WindowPaneChanged {
                        window_id: window_id.to_string(),
                        pane_id: pane.to_string(),
                    },
                );
                if let Some(notification) = title_notification {
                    outcome = outcome.notifying(notification);
                }
                if let Some(notification) = color_notification {
                    outcome = outcome.notifying(notification);
                }
                outcome
            }
            Err(err) => Outcome::err(ctx, &err.to_string()),
        }
    })
}

pub(super) fn cmd_pane_title(ctx: &Ctx<'_>, pane: Target<PaneId>) -> Outcome {
    // Wire contract: the reply body is exactly one line — the effective
    // title (user `-T` title when set, else the pane terminal's current
    // OSC 0/2 title). An empty body means neither is set.
    // ARC-005: scoped lock; the closure extent is the old guard's scope.
    crate::mux::tree::with_tree(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Outcome::err(ctx, &err.to_string()),
        };
        match guard.pane(pane) {
            Some(pane) => Outcome::ok(ctx, &pane.effective_title()),
            None => Outcome::err(ctx, &MuxError::NoSuchPane(pane).to_string()),
        }
    })
}

pub(super) fn cmd_pane_info(ctx: &Ctx<'_>, pane: Target<PaneId>, mirror: bool) -> Outcome {
    // Wire contract: one line, `%N @W COLSxROWS [cmd=<base64>]
    // [exited=<code|?>]` — the pane's window, its terminal's current grid
    // size, and, when knowable, the pane's foreground command name
    // (deepest descendant of its child process) for close-confirmation
    // prompts. The cmd token may be absent (Windows table, unreadable
    // argv, a name with control characters or over the cap, or a reaped
    // child). `exited=` rides only for a held-dead pane — `?` when the exit
    // code was unreadable — so a client that connects after `%pane-exited`
    // can still render the remain-on-exit state (ARC-095). Both are
    // whitespace-free `key=value` tail tokens, so older clients keep
    // parsing the fixed prefix.
    // `reflow=1` rides when the pane terminal runs xterm-style resize
    // reflow (ENH-045) — the lockstep signal a streaming mirror gates its
    // own reflow mode on.
    // `cell=WxH` is the pane terminal's cell pixel size, which decides how
    // many rows an image takes there.
    // A `-M` reply has no `cmd=` and no `cpu_ms=`: a mirror asks once a
    // second, reads neither, and both cost a read of the OS process list.
    let mut resized = Vec::new();
    let (
        pane,
        window,
        cols,
        rows,
        child_pid,
        dead,
        exit_code,
        status,
        viewer_count,
        tui_viewers,
        last_viewed,
        last_input,
        reflow,
        parts,
        cell,
        label,
    ) = match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Err(Outcome::err(ctx, &err.to_string())),
        };
        if mirror {
            if let Some(id) = ctx.client_id {
                guard.streaming_mirrors.insert(id, pane);
                ctx.output_epoch.show_only(id, pane);
                resized = guard.move_mirror_view(id, pane);
            }
        }
        let (Some(target), Some(window)) = (guard.pane(pane), guard.window_of_pane(pane)) else {
            return Err(Outcome::err(ctx, &MuxError::NoSuchPane(pane).to_string()));
        };
        let ((cols, rows), cell) = {
            let term = target.terminal();
            let term = term.read();
            (term.size(), term.cell_dimensions())
        };
        let viewer_count = guard.viewer_counts().get(&pane).copied().unwrap_or(0);
        let tui_viewers = guard.tui_viewer_count(pane);
        // Reported fresh while someone watches; the stored stamp serves
        // once the last viewer is gone (that is when it froze).
        let last_viewed = if viewer_count > 0 {
            crate::mux::pane::now_epoch_ms()
        } else {
            target.last_viewed_at()
        };
        Ok((
            pane,
            window,
            cols,
            rows,
            target.child_pid(),
            target.dead(),
            target.exit_code(),
            guard.viewer_status_tokens(window),
            viewer_count,
            tui_viewers,
            last_viewed,
            target.last_client_input_at(),
            target.terminal().read().xterm_resize(),
            target.snapshot_capture_parts(),
            cell,
            target.user_title().is_some(),
        ))
    }) {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    // The process table snapshots read the whole OS process list; taking
    // them outside the tree lock keeps a slow read from stalling clients.
    let probed = child_pid.filter(|_| !mirror);
    let cmd = probed
        .and_then(|pid| ProcessTable::snapshot().and_then(|table| table.foreground_command(pid)))
        .map(|name| base64::engine::general_purpose::STANDARD.encode(name));
    let cpu_ms = probed.and_then(crate::mux::process_cpu::group_cpu_ms);
    // The pane's logical cwd and its OSC 7 host (OSC 7 first, child kernel
    // cwd, spawn floor). A remote report keeps its path and host here, which
    // a save of a live pane does not. Both are carried as tail tokens so a streaming mirror can name
    // the pane's directory without an OSC 7 report of its own (card
    // 01a1ce6a). Kernel/spawn-floor cwds carry no host — local by
    // construction; the token stays absent then.
    let (cwd, cwdhost) = {
        let cwd = parts
            .cwd()
            .map(|p| base64::engine::general_purpose::STANDARD.encode(p.display().to_string()));
        let cwdhost = parts
            .cwd_host()
            .map(|h| base64::engine::general_purpose::STANDARD.encode(h));
        (cwd, cwdhost)
    };
    // The row's Display is the wire line, so the attach client's
    // `PaneInfoRow::parse` cannot drift from it (ARC-141).
    let row = crate::mux::ipc::PaneInfoRow {
        pane: pane.to_string(),
        window: window.to_string(),
        size: (cols, rows),
        cmd,
        exited: dead.then_some(exit_code),
        cwd,
        cwdhost,
        label,
    };
    // The presence tail (D35): all whitespace-free key=value tokens, so
    // older clients keep parsing the fixed prefix, and a timestamp with
    // nothing to show stays absent.
    let mut presence = vec![
        format!("viewer_count={viewer_count}"),
        format!("tui_viewers={tui_viewers}"),
    ];
    if last_viewed > 0 {
        presence.push(format!("last_viewed_at={last_viewed}"));
    }
    if last_input > 0 {
        presence.push(format!("last_input_at={last_input}"));
    }
    if let Some(ms) = cpu_ms {
        presence.push(format!("cpu_ms={ms}"));
    }
    if reflow {
        presence.push("reflow=1".to_string());
    }
    presence.push(format!("cell={}x{}", cell.0, cell.1));
    let reply = Outcome::ok(ctx, &format!("{row} {status} {}", presence.join(" ")));
    resized.into_iter().fold(reply, Outcome::with_layout)
}

/// ENH-042: queue the held panes' `%pane-exited` lines on the issuing
/// client's own channel — ahead of this command's (empty) reply, the same
/// framing registration replay uses. Nothing is broadcast.
pub(super) fn cmd_pane_exited_replay(ctx: &Ctx<'_>, issuer: Option<&Issuer<'_>>) -> Outcome {
    let lines = crate::mux::tree::with_tree(ctx.tree, replay_pane_exited_lines);
    if let Some(issue) = issuer {
        for line in lines {
            if !issue(line) {
                break;
            }
        }
    }
    Outcome::ok(ctx, "")
}

/// `window-add-replay -t <session>`: the session's live windows as
/// `%window-add` lines on the issuing client's push stream (card
/// 01a1981a — a ring eviction can permanently lose a created session's
/// `%window-add`, so first-attach adoption must be recoverable from the
/// tree, not the ring). Sorted by window id; the reply body is empty.
pub(super) fn cmd_window_add_replay(
    ctx: &Ctx<'_>,
    session: Target<SessionId>,
    issuer: Option<&Issuer<'_>>,
) -> Outcome {
    let lines = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        match guard.resolve_session_target(session) {
            Ok(id) => Ok(replay_window_add_lines(guard, id)),
            Err(err) => Err(err.to_string()),
        }
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    if let Some(issue) = issuer {
        for line in lines {
            if !issue(line) {
                break;
            }
        }
    }
    Outcome::ok(ctx, "")
}

pub(super) fn cmd_clear_history(ctx: &Ctx<'_>, pane: Target<PaneId>) -> Outcome {
    // ARC-005: scoped lock; the closure extent is the old guard's scope.
    let injector = crate::mux::tree::with_tree(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Err(Outcome::err(ctx, &err.to_string())),
        };
        match guard.pane(pane) {
            Some(target) => Ok(target.output_injector()),
            None => Err(Outcome::err(ctx, &MuxError::NoSuchPane(pane).to_string())),
        }
    });
    match injector {
        // The clear joins the pane's output as ED 3, so every terminal that
        // follows the pane clears where this one does. The tree lock is
        // dropped first: output delivery runs callbacks under its own lock.
        Ok(injector) => {
            injector.inject(crate::mux::host_stream::CLEAR_HISTORY);
            Outcome::ok(ctx, "")
        }
        Err(outcome) => outcome,
    }
}

pub(super) fn cmd_resize_pane(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    adjustment: ResizeAdjustment,
) -> Outcome {
    let outcome = match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        let pane = match guard.resolve_pane_target(pane) {
            Ok(id) => id,
            Err(err) => return Err(Outcome::err(ctx, &err.to_string())),
        };
        Ok(match adjustment {
            ResizeAdjustment::Relative { direction, cells } => {
                guard.resize_pane(pane, direction, cells)
            }
            ResizeAdjustment::Absolute { cols, rows } => {
                guard.resize_pane_absolute(pane, cols, rows)
            }
            ResizeAdjustment::Zoom => guard.zoom_pane(pane),
        })
    }) {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    match outcome {
        Ok(window_id) => Outcome::ok(ctx, "").with_layout(window_id),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_swap_panes(
    ctx: &Ctx<'_>,
    target: Target<PaneId>,
    source: Target<PaneId>,
) -> Outcome {
    let (target, source) = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        match (
            guard.resolve_pane_target(target),
            guard.resolve_pane_target(source),
        ) {
            (Ok(target), Ok(source)) => Ok((target, source)),
            (Err(err), _) | (_, Err(err)) => Err(err.to_string()),
        }
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    match crate::mux::tree::with_tree_mut(ctx.tree, |tree| tree.swap_panes(target, source)) {
        Ok(window_id) => Outcome::ok(ctx, "").with_layout(window_id),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_select_layout(ctx: &Ctx<'_>, target: AnyTarget, preset: LayoutPreset) -> Outcome {
    // ARC-005: scoped lock; the closure extent is the old guard's scope
    // (its explicit drop before the match is the closure's end).
    let outcome = crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        guard
            .resolve_pane_listing_target(target)
            .and_then(|window| guard.apply_layout_preset(window, preset))
    });
    match outcome {
        Ok(window_id) => Outcome::ok(ctx, "").with_layout(window_id),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_break_pane(
    ctx: &Ctx<'_>,
    source: Target<PaneId>,
    name: Option<String>,
) -> Outcome {
    let source = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        guard.resolve_pane_target(source).map_err(|e| e.to_string())
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    let name = name.unwrap_or_else(|| "0".to_string());
    let broken = crate::mux::tree::with_tree_mut(ctx.tree, |tree| tree.break_pane(source, &name));
    match broken {
        Ok((window_id, source_window, source_closed)) => {
            // The new window is announced like new-window's; the source's
            // frame only exists while the source does.
            let mut outcome = Outcome::ok(ctx, &window_id.to_string())
                .notifying(window_add_notification(ctx.tree, window_id));
            if source_closed {
                outcome = outcome.notifying(TmuxNotification::WindowClose {
                    window_id: source_window.to_string(),
                });
            } else {
                outcome = outcome.with_layout(source_window);
            }
            outcome
        }
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

pub(super) fn cmd_join_pane(
    ctx: &Ctx<'_>,
    source: Target<PaneId>,
    target: Target<PaneId>,
    direction: SplitDirection,
    percent: u32,
) -> Outcome {
    let (source, target) = match crate::mux::tree::with_tree(ctx.tree, |guard| {
        match (
            guard.resolve_pane_target(source),
            guard.resolve_pane_target(target),
        ) {
            (Ok(source), Ok(target)) => Ok((source, target)),
            (Err(err), _) | (_, Err(err)) => Err(err.to_string()),
        }
    }) {
        Ok(v) => v,
        Err(msg) => return Outcome::err(ctx, &msg),
    };
    let workspace_fingerprint = workspace_roster_fingerprint(ctx.tree);
    let joined = crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
        tree.join_pane(source, target, direction, percent as f32 / 100.0)
    });
    match joined {
        Ok((target_window, source_window, source_closed, removed_session)) => {
            // Both windows' layouts changed — the destination grew a pane
            // and the source lost one (or closed outright).
            let mut outcome = Outcome::ok(ctx, "").with_layout(target_window);
            if source_closed {
                outcome = outcome.notifying(TmuxNotification::WindowClose {
                    window_id: source_window.to_string(),
                });
            } else {
                outcome = outcome.with_layout(source_window);
            }
            if removed_session.is_some() {
                // The same argument-less cue kill-pane's cascade sends.
                outcome = outcome.notifying(TmuxNotification::SessionsChanged);
                if workspace_roster_changed(ctx.tree, &workspace_fingerprint) {
                    outcome = outcome.notifying(TmuxNotification::WorkspacesChanged);
                }
            }
            outcome
        }
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// How long `respawn-pane -k` waits, past the kill itself, for the old
/// program to have ended before it starts the new one.
const HELD_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

#[cfg(test)]
thread_local! {
    /// Replaces [`HELD_EXIT_WAIT`] for this thread's respawns.
    pub(super) static HELD_EXIT_WAIT_OVERRIDE: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// `respawn-pane -t %N [-k] [-c dir] [command]`: restart the pane's
/// process in place — same pane id, window, and layout; a fresh
/// terminal. Two-phase (ARC-022): resolve and refuse a live pane without
/// `-k` under the lock, spawn off it, re-lock to swap. `%pane-respawned`
/// is the cue clients clear their exited-state chrome on.
///
/// With `-k` the old process of a live pane ends before the new one starts,
/// so a port or a lock it held is free. A dead placeholder stands in the
/// tree meanwhile. When the spawn fails, the old pane returns, held dead
/// with its screen, for a plain `respawn-pane` to retry.
pub(super) fn cmd_respawn_pane(
    ctx: &Ctx<'_>,
    pane: Target<PaneId>,
    kill: bool,
    start_dir: Option<&str>,
    command: Option<String>,
) -> Outcome {
    let (cwd, note) = resolve_start_dir(start_dir);
    // Pick the directory first, off the tree lock and before the old process
    // is touched: a mount that does not answer must hold up this command only.
    let (pane, candidates) = match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
        let pane = guard
            .resolve_pane_target(pane)
            .map_err(|err| Outcome::err(ctx, &err.to_string()))?;
        let candidates = guard
            .pane(pane)
            .filter(|_| cwd.is_none())
            .map(|p| p.cwd_candidates())
            .unwrap_or_default();
        Ok((pane, candidates))
    }) {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    let cwd = cwd.or_else(|| crate::mux::dir_check::first_usable_dir(candidates));
    // Phase 1: refuse a live pane, snapshot the restart plan.
    let (plan, factory, mut old, stand_in, kills) =
        match crate::mux::tree::with_tree_mut(ctx.tree, |guard| {
            let plan = guard
                .begin_respawn(pane, kill, command, cwd.as_deref())
                .map_err(|err| Outcome::err(ctx, &err.to_string()))?;
            let factory = guard.factory();
            let live = kill && guard.pane(plan.pane_id).is_some_and(|old| !old.dead());
            let placeholder = live
                .then(|| {
                    factory.create_dead_pane(
                        plan.pane_id,
                        plan.cols,
                        plan.rows,
                        plan.command.as_deref(),
                        None,
                    )
                })
                .transpose()
                .map_err(|err| Outcome::err(ctx, &err.to_string()))?;
            // Nothing the old process still says may mix with the replacement's
            // output (ARC-089). A failed respawn re-attaches.
            if let Some(old) = guard.pane_mut(plan.pane_id) {
                old.detach_output();
                ctx.output_epoch.cut_output(plan.pane_id);
            }
            // The placeholder's terminal says later whether it is still there.
            let stand_in = placeholder.as_ref().map(|held| held.terminal());
            let old = placeholder.and_then(|held| guard.panes.insert(plan.pane_id, held));
            Ok((plan, factory, old, stand_in, Arc::clone(&guard.kills)))
        }) {
            Ok(v) => v,
            Err(outcome) => return outcome,
        };
    let pane_id = plan.pane_id;
    let command = plan.command.clone();
    // Off the tree lock: the kill waits for the process to end.
    if let Some(old) = old.as_mut() {
        let limit = HELD_EXIT_WAIT;
        #[cfg(test)]
        let limit = HELD_EXIT_WAIT_OVERRIDE.get().unwrap_or(limit);
        kills.kill_held(old, limit);
    }
    // Phases 2 and 3: spawn the replacement off the tree lock with its sink
    // live, then swap it in.
    let outcome = spawn_and_wire(ctx, &*factory, plan, command.as_deref(), note.as_deref());
    // The old pane held dead again, when it was ended and nothing replaced it.
    let mut held_exit = None;
    if let Some(mut old) = old {
        if outcome.is_ok() {
            // Drops it off this thread: that can wait for its reader.
            kills.kill(old);
        } else {
            old.mark_dead();
            let exit_code = old.exit_code();
            crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
                // Killed, respawned or replaced by a layout meanwhile.
                let untouched = tree.pane(pane_id).is_some_and(|held| {
                    stand_in
                        .as_ref()
                        .is_some_and(|stand_in| Arc::ptr_eq(stand_in, &held.terminal()))
                });
                if !untouched {
                    kills.kill(old);
                    return;
                }
                if let Some(placeholder) = tree.panes.insert(pane_id, old) {
                    kills.kill(placeholder);
                }
                if let Some(window) = tree.window_of_pane(pane_id) {
                    tree.sync_pane_sizes(window);
                }
                held_exit = Some(exit_code);
            });
        }
    }
    if outcome.is_err() {
        // The spawn or the swap failed: the pane under this id (if it still
        // exists) resumes forwarding as before the command.
        crate::mux::tree::with_tree_mut(ctx.tree, |tree| {
            if let Some(pane) = tree.pane_mut(pane_id) {
                pane.on_output_sink(OutputSink(Arc::new(pane_output_sink(
                    ctx.clients,
                    pane_id,
                    ctx.output_epoch,
                ))));
                ctx.output_epoch.restore_output(pane_id);
            }
        });
    }
    match outcome {
        Ok(pane_id) => Outcome::ok(ctx, "").notifying(TmuxNotification::PaneRespawned {
            pane_id: pane_id.to_string(),
        }),
        Err(err) => {
            let failed = Outcome::err(ctx, &err.to_string());
            match held_exit {
                Some(exit_code) => failed.notifying(TmuxNotification::PaneExited {
                    pane_id: pane_id.to_string(),
                    exit_code,
                }),
                None => failed,
            }
        }
    }
}
