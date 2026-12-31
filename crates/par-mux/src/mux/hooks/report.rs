//! `pane.report_agent` and `pane.report_agent_session`: agent state and
//! session identity. `pane.report_agent_session_cwd` is the muse arm's
//! variant for agents whose hooks run with a cleared environment.

use super::{
    check_identity_value, check_source_room, check_value_len, error_reply, is_stale, ok_reply,
    parse_header, record_seq, stale_reply, AgentClaim, ReplyId, Snapshot,
};
use crate::mux::dir_check::{check_dirs, DirState};
use crate::mux::foreground::ProcessTable;
use crate::mux::pane::MuxPane;
use crate::mux::tree::MuxTree;
use par_term_emu_core::tmux_control::TmuxNotification;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `pane.report_agent`: state (working/blocked/done/idle), plus whatever session
/// identity the hook happens to know. `state_source` is the provenance the
/// accepted report stores and broadcasts: `"hook"` for the hook method,
/// `"self"` for the control verb's own report (`report-state`) — both are
/// authoritative claims the scrape tier never overwrites.
pub(super) fn handle_state_report(
    id: ReplyId,
    params: &serde_json::Value,
    state_source: &str,
    tree: &Arc<Mutex<MuxTree>>,
    snapshot: &Snapshot,
) -> (String, Option<TmuxNotification>) {
    let header = match parse_header(params) {
        Ok(header) => header,
        Err(message) => return (error_reply(id, &message), None),
    };
    let Some(state) = params
        .get("state")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|state| !state.is_empty())
    else {
        return (error_reply(id, "missing state"), None);
    };
    // herdr's fixed set plus its derived `done` and the scrape tier's
    // `question` (a dialog asking the user to choose): anything else
    // would ride the roster and broadcast lines as a word consumers
    // cannot parse (or, with a newline, forge whole ones).
    if !matches!(
        state,
        "working" | "blocked" | "question" | "done" | "idle" | "unknown"
    ) {
        return (
            error_reply(
                id,
                &format!(
                    "invalid state: {state} (working, blocked, question, done, idle, or unknown)"
                ),
            ),
            None,
        );
    }
    // `unknown` is the absence of a hook claim, not a state — never written,
    // never broadcast (the Phase 5 ruling that keeps an agent without hooks
    // out of the roster rather than misreporting it).
    // The pane is resolved first, so an `unknown` report for a pane that
    // does not exist errors like every other state does.
    if crate::mux::tree::with_tree(tree, |t| t.pane(header.pane_id).is_none()) {
        return (
            error_reply(id, &format!("no such pane: {}", header.pane_id)),
            None,
        );
    }
    if state == "unknown" {
        return (ok_reply(id), None);
    }

    // Free-text length validation happens before the tree lock: a rejection
    // must write nothing — not even the sequence stamp — or a rejected
    // report would poison the pane's ordering for its seq (SEC-105).
    for field in ["agent_session_id", "agent_session_path", "message"] {
        if let Some(value) = params.get(field).and_then(serde_json::Value::as_str) {
            let check = if field == "message" {
                check_value_len
            } else {
                check_identity_value
            };
            if let Err(message) = check(field, value) {
                return (error_reply(id, &message), None);
            }
        }
    }

    // `report-state` is the user's override; only a hook can be a nested
    // agent's.
    let hook = state_source == "hook";
    let reported = |field: &str| params.get(field).and_then(serde_json::Value::as_str);
    let session = (reported("agent_session_id"), reported("agent_session_path"));
    let table = table_for(tree, header.pane_id, snapshot, |claim, process| {
        hook && (process.is_none()
            || claim.is_none_or(|claim| {
                claim.agent != header.agent || names_another_session(claim, session)
            }))
    });

    let notification = {
        let mut guard = tree.lock();
        // The owning workspace for the push, read before the pane_mut
        // borrow; the same map roster_rows reads, so push and list-agents
        // agree.
        let ws = guard
            .workspace_of_pane(header.pane_id)
            .map(|w| w.to_string())
            .unwrap_or_default();
        let in_view = super::pane_in_view(&guard, header.pane_id);
        let Some(pane) = guard.pane_mut(header.pane_id) else {
            return (
                error_reply(id, &format!("no such pane: {}", header.pane_id)),
                None,
            );
        };
        // A dead pane holds no live agent, and the scrape tick skips it, so
        // a claim written here would never be swept: refused like
        // agent-start and adopt-pane refuse it.
        if pane.dead() {
            return (
                error_reply(id, &format!("pane {} has exited", header.pane_id)),
                None,
            );
        }
        // herdr's out-of-order rule: a report at or below the last accepted
        // sequence number from the same source is dropped — no metadata
        // write, no broadcast.
        if is_stale(pane, header.source.as_deref(), header.seq) {
            return (stale_reply(id), None);
        }
        if let Err(message) = check_source_room(pane, header.source.as_deref()) {
            return (error_reply(id, message), None);
        }
        if hook && from_a_nested_agent(pane, &header.agent, session, None, table.as_ref()) {
            return (ok_reply(id), None);
        }

        // The whole claim renders through the typed claim (ARC-113c): the
        // report's fields overwrite, everything it omits survives from the
        // prior claim — except the blocked reason, which is stored when
        // present and CLEARED when a later report omits it, so a stale
        // reason cannot survive into a new state.
        let mut claim = pane.agent_claim().unwrap_or_default();
        let prior_resume = resume_key(&claim);
        let state = super::derive_state(claim.state.as_deref(), state, in_view);
        if claim.agent != header.agent {
            pane.claimed_process = None;
        }
        claim.agent = header.agent.clone();
        claim.state = Some(state.to_string());
        // The state report makes this pane authoritative under the report's
        // own provenance from now on: the scrape tier skips both a hook's
        // and a self report's state forever after (the structural
        // precedence rule — a claim is never overwritten by a guess).
        claim.state_source = Some(state_source.to_string());
        claim.seq = Some(header.seq);
        if let Some(source) = &header.source {
            claim.source = Some(source.clone());
        }
        // Identity fields ride state reports too: the kimi script attaches
        // agent_session_id whenever it knows one, state report or not.
        let prior_session_id = claim.session_id.clone();
        let prior_session_path = claim.session_path.clone();
        if let Some(value) = params
            .get("agent_session_id")
            .and_then(serde_json::Value::as_str)
        {
            claim.session_id = Some(value.to_string());
        }
        if let Some(value) = params
            .get("agent_session_path")
            .and_then(serde_json::Value::as_str)
        {
            claim.session_path = Some(value.to_string());
        }
        // The identity stamp names the process that owns the CURRENT
        // identity: a state report that re-keys the session invalidates
        // it (the stamped pid belongs to the OLD session process), so it
        // clears — the claim falls back to label liveness until the new
        // owner sends its own session report. Same rule the resume argv
        // follows on the session-report path.
        if claim.session_id != prior_session_id || claim.session_path != prior_session_path {
            claim.agent_pid = None;
        }
        // The argv names the session it was reported with. A path added to
        // the same id is no change of session.
        let rekeyed = match &prior_session_id {
            Some(_) => claim.session_id != prior_session_id,
            None => prior_session_path.is_some() && claim.session_path != prior_session_path,
        };
        if rekeyed {
            claim.resume_argv = None;
        }
        // A report that TOOK an identity the pane did not hold before is a
        // taking: the pane is the fresh owner, so its duplicate marker (if
        // any) clears. A re-report of the identity it already holds is
        // routine traffic — the marker survives (card 01a25c88: the
        // displaced pane's hook chatter must not resurrect a competing
        // claim on the id).
        let identity_took =
            claim.session_id != prior_session_id || claim.session_path != prior_session_path;
        if identity_took {
            claim.superseded = false;
        }
        // The blocked reason pi and omp attach to their reports (the
        // scannability field the roster exists for). Whitespace is collapsed
        // at the door — the roster line is one line.
        claim.message = params
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map(|message| message.split_whitespace().collect::<Vec<_>>().join(" "))
            // It joins the resume argv, which a control character breaks.
            .map(|message| crate::mux::strip_controls(&message).into_owned())
            .filter(|message| !message.is_empty());
        pane.set_agent_claim(&claim);
        remember_claimed_process(pane, &claim, table.as_ref());
        record_seq(pane, header.source.as_deref(), header.seq);
        // The report path is the `last_report_at` half of the roster's
        // activity signal: an accepted report IS the agent's liveness.
        pane.note_report_now();
        if resume_key(&claim) != prior_resume {
            guard.claims_unsaved.insert(header.pane_id);
        }
        // The taking is only complete when the rivals are marked: under
        // the same lock, so no reader (roster, save) ever sees the new
        // owner without the displaced claims beside it.
        if identity_took {
            supersede_duplicate_claims(&mut guard, header.pane_id, &claim);
        }

        Some(TmuxNotification::AgentStateChanged {
            pane_id: header.pane_id.to_string(),
            agent: header.agent.clone(),
            state: state.to_string(),
            source: state_source.to_string(),
            ws,
            msg: claim.message.clone().unwrap_or_default(),
        })
    };
    (ok_reply(id), notification)
}

/// `pane.report_agent_session`: session identity for the resume path
/// (Phase 6). Carries no state, so it broadcasts only what a prior state
/// report already established.
///
/// A session is identified by EITHER its id or its transcript path: herdr's
/// `session_ref_from_report` accepts both, and the shipped pi/omp assets
/// prefer the path and drop the id when one exists — requiring the id
/// error-replies every path-carrying session report those two send.
pub(super) fn handle_session_report(
    id: ReplyId,
    params: &serde_json::Value,
    tree: &Arc<Mutex<MuxTree>>,
    snapshot: &Snapshot,
) -> (String, Option<TmuxNotification>) {
    let header = match parse_header(params) {
        Ok(header) => header,
        Err(message) => return (error_reply(id, &message), None),
    };
    let session_id = params
        .get("agent_session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let session_path = params
        .get("agent_session_path")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if session_id.is_none() && session_path.is_none() {
        return (
            error_reply(id, "missing agent_session_id or agent_session_path"),
            None,
        );
    }
    if let Some(value) = session_id {
        if let Err(message) = check_identity_value("agent_session_id", value) {
            return (error_reply(id, &message), None);
        }
    }
    if let Some(value) = session_path {
        if let Err(message) = check_identity_value("agent_session_path", value) {
            return (error_reply(id, &message), None);
        }
    }
    let start_source = params
        .get("session_start_source")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    if let Some(start) = start_source {
        if let Err(message) = check_value_len("session_start_source", start) {
            return (error_reply(id, &message), None);
        }
    }
    // Hook v5's identity stamp: the reporting agent process's pid. Parsed
    // leniently (an absent or malformed value reads as unstamped, never an
    // error — v4 hooks and other agents simply do not send it) and
    // validated against the pane's process tree below: a stamp naming a
    // process outside the pane never lands.
    let reported_pid = params
        .get("agent_pid")
        .and_then(serde_json::Value::as_i64)
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0);
    let resume_argv = match parse_resume_argv(params) {
        Ok(argv) => argv,
        Err(message) => return (error_reply(id, &message), None),
    };

    // A SessionStart report carries identity only. The claim it writes has
    // no state, and the roster lists only panes WITH state — so without a
    // classification here, a resumed agent stays invisible until its first
    // state event, which a quiet session may not fire for hours.
    let fresh_start = matches!(start_source, Some("startup") | Some("new"));
    // Read for every session report: it also finds the claimed process.
    let table = snapshot();
    let needs_classify;
    let notification = {
        let mut guard = tree.lock();
        // The owning workspace for the push, read before the pane_mut
        // borrow; the same map roster_rows reads, so push and list-agents
        // agree.
        let ws = guard
            .workspace_of_pane(header.pane_id)
            .map(|w| w.to_string())
            .unwrap_or_default();
        let Some(pane) = guard.pane_mut(header.pane_id) else {
            return (
                error_reply(id, &format!("no such pane: {}", header.pane_id)),
                None,
            );
        };
        // As for a state report: an ended program's late report would claim
        // the held pane and supersede the claim of the pane that runs the
        // conversation now.
        if pane.dead() {
            return (
                error_reply(id, &format!("pane {} has exited", header.pane_id)),
                None,
            );
        }
        if is_stale(pane, header.source.as_deref(), header.seq) {
            return (stale_reply(id), None);
        }
        if let Err(message) = check_source_room(pane, header.source.as_deref()) {
            return (error_reply(id, message), None);
        }
        if from_a_nested_agent(
            pane,
            &header.agent,
            (session_id, session_path),
            reported_pid,
            table.as_ref(),
        ) {
            return (ok_reply(id), None);
        }

        // The whole claim renders through the typed claim (ARC-113c), read
        // first so the writes below can compare against the prior identity.
        let mut claim = pane.agent_claim().unwrap_or_default();
        let mut prior_resume = resume_key(&claim);
        let mut prior_session_id = claim.session_id.clone();
        let mut prior_session_path = claim.session_path.clone();

        // A FRESH session report (`startup`, `new`) that would REPLACE a
        // live identity under the same agent label: a nested agent's was
        // dropped above, so with the claimed process still running this is
        // that process's next conversation (grok's `/new`), and with it
        // gone the next agent in the pane. Where neither can be shown (no
        // process table, or no process of the agent in it) a `startup` may
        // still be a nested agent's and is dropped. A claim-less pane, a
        // same-id re-report, and the resume/fork/compact/clear start
        // sources never come here.
        let identity_change = match (session_id, session_path) {
            (Some(id), _) => prior_session_id.as_deref() != Some(id),
            (None, Some(path)) => prior_session_path.as_deref() != Some(path),
            (None, None) => false,
        };
        if fresh_start
            && claim.agent == header.agent
            && prior_session_id.is_some()
            && identity_change
        {
            // Unless the claimed process is provably gone: then this is the
            // next agent in the pane, and nothing of the dead claim is its.
            let known = claim.agent_pid.or(pane.claimed_process);
            let gone = match (known, pane.child_pid(), &table) {
                (Some(pid), Some(child), Some(table)) => {
                    table.pid_in_tree(child, pid) == Some(false)
                }
                _ => false,
            };
            if gone {
                super::clear_agent_claim(pane);
                claim = AgentClaim::default();
                prior_resume = resume_key(&claim);
                prior_session_id = None;
                prior_session_path = None;
            } else {
                let running = match (pane.child_pid(), &table) {
                    (Some(child), Some(table)) => {
                        table.agent_process(child, &claim.agent, known).is_some()
                    }
                    _ => false,
                };
                if !running && start_source != Some("new") {
                    return (ok_reply(id), None);
                }
            }
        }

        // A report that moves the pane to a DIFFERENT agent ends the
        // previous agent's claim: its state, hook authority, and blocked
        // reason must not survive — and above all must not be rebroadcast
        // under the new label as though the new agent had claimed it (the
        // rebroadcast below reads `claim.state`, which this just cleared).
        // A fresh claim for a new agent is not displaced by anything, so
        // the duplicate marker clears with the rest of the old claim.
        if claim.agent != header.agent {
            pane.claimed_process = None;
            claim.state = None;
            claim.state_source = None;
            claim.message = None;
            claim.superseded = false;
        }

        claim.agent = header.agent.clone();
        claim.seq = Some(header.seq);
        if let Some(source) = &header.source {
            claim.source = Some(source.clone());
        }
        if let Some(session_id) = &session_id {
            claim.session_id = Some((*session_id).to_string());
        }
        if let Some(session_path) = &session_path {
            claim.session_path = Some((*session_path).to_string());
        }
        // The resume path's provenance (startup vs resume), recorded now
        // because the wire carries it now — Phase 6 persists it.
        if let Some(start) = params
            .get("session_start_source")
            .and_then(serde_json::Value::as_str)
        {
            claim.session_start_source = Some(start.to_string());
        }
        // The agent's own resume invocation, stored as a JSON argv string:
        // Phase 6 spawns it verbatim (hook-first; the per-agent table is the
        // fallback for agents that cannot report one). Absent on a report
        // that also moves to a different session means the stored argv is
        // the OLD session's — clear it rather than resume the wrong session.
        match &resume_argv {
            Some(argv) => claim.resume_argv = Some(argv.clone()),
            None => {
                let changed = session_id
                    .is_some_and(|value| prior_session_id.as_deref() != Some(value))
                    || session_path
                        .is_some_and(|value| prior_session_path.as_deref() != Some(value));
                if changed {
                    claim.resume_argv = None;
                }
            }
        }
        // The v5 identity stamp, REPLACED whole like the argv above: it
        // lands only when the pane's process tree actually contains the
        // reported pid (the hook's parent is the agent process in the
        // direct-spawn case) — a stamp naming a process outside the pane
        // never lands, so a wrapper-shaped ancestry cannot poison identity
        // liveness. Absent, malformed, out-of-tree, or under an unwalkable
        // tree (Windows) the stamp clears, and the save gate falls back to
        // label liveness exactly as before v5.
        claim.agent_pid = match (reported_pid, pane.child_pid()) {
            (Some(pid), Some(child)) => table
                .as_ref()
                .and_then(|table| table.pid_in_tree(child, pid))
                .and_then(|in_tree| in_tree.then_some(pid)),
            _ => None,
        };
        // A report that TOOK an identity the pane did not hold before is
        // a taking (card 01a25c88): the pane is the fresh owner, so its
        // own duplicate marker clears before the claim lands, and the
        // rivals of the same agent holding that identity are marked
        // superseded under the same lock. A re-report of the identity it
        // already holds is routine traffic — no taking, no rival marking
        // (the displaced pane's hook chatter must not displace the owner
        // back).
        let identity_took =
            claim.session_id != prior_session_id || claim.session_path != prior_session_path;
        if identity_took {
            claim.superseded = false;
        }
        pane.set_agent_claim(&claim);
        remember_claimed_process(pane, &claim, table.as_ref());
        record_seq(pane, header.source.as_deref(), header.seq);
        // Same activity stamp as a state report: identity refreshes are
        // liveness too.
        pane.note_report_now();
        needs_classify = claim.state.is_none();
        if resume_key(&claim) != prior_resume {
            guard.claims_unsaved.insert(header.pane_id);
        }
        if identity_took {
            supersede_duplicate_claims(&mut guard, header.pane_id, &claim);
        }

        // The rebroadcast keeps the state's OWN provenance: a claude-shaped
        // pane (identity by hook, state by scrape) must not relabel a
        // scrape guess as a hook claim on its session reports.
        claim
            .state
            .clone()
            .map(|state| TmuxNotification::AgentStateChanged {
                pane_id: header.pane_id.to_string(),
                agent: header.agent.clone(),
                state,
                source: claim
                    .state_source
                    .clone()
                    .unwrap_or_else(|| "hook".to_string()),
                ws,
                msg: claim.message.clone().unwrap_or_default(),
            })
    };
    let notification = notification.or_else(|| {
        if needs_classify {
            crate::mux::scrape::classify_claimed_pane(tree, header.pane_id)
        } else {
            None
        }
    });
    (ok_reply(id), notification)
}

/// The process table for judging a report, read off the tree lock and only
/// when the pane's current claim calls for it.
fn table_for(
    tree: &Arc<Mutex<MuxTree>>,
    pane_id: crate::mux::ids::PaneId,
    snapshot: &Snapshot,
    needed: impl Fn(Option<&AgentClaim>, Option<i32>) -> bool,
) -> Option<ProcessTable> {
    let wanted = crate::mux::tree::with_tree(tree, |t| {
        t.pane(pane_id)
            .is_some_and(|pane| needed(pane.agent_claim().as_ref(), pane.claimed_process))
    });
    wanted.then(snapshot).flatten()
}

/// Keep the claimed agent's process, so a later report can tell whether it
/// has ended. Without a table the last finding stands.
fn remember_claimed_process(pane: &mut MuxPane, claim: &AgentClaim, table: Option<&ProcessTable>) {
    if let (Some(table), Some(child)) = (table, pane.child_pid()) {
        let known = claim.agent_pid.or(pane.claimed_process);
        pane.claimed_process = table.agent_process(child, &claim.agent, known);
    }
}

/// Whether a hook report's session id and path name another conversation
/// than the claim's: the id decides, and the path only for a claim without one.
fn names_another_session(claim: &AgentClaim, (id, path): (Option<&str>, Option<&str>)) -> bool {
    match &claim.session_id {
        Some(held) => id.is_some_and(|id| id != held),
        None => claim
            .session_path
            .as_deref()
            .is_some_and(|held| path.is_some_and(|path| path != held)),
    }
}

/// Whether a hook report naming `agent` comes from an agent that the pane's
/// claimed agent runs: such a child inherits the pane id and must not take
/// its parent's claim. A child of the claimed agent's own kind shows only
/// when its report names another conversation; `reporter` is the pid it
/// stamped, if any.
fn from_a_nested_agent(
    pane: &MuxPane,
    agent: &str,
    session: (Option<&str>, Option<&str>),
    reporter: Option<i32>,
    table: Option<&ProcessTable>,
) -> bool {
    let (Some(claim), Some(table), Some(child)) = (pane.agent_claim(), table, pane.child_pid())
    else {
        return false;
    };
    if claim.agent == agent {
        if !names_another_session(&claim, session) {
            return false;
        }
        if let (Some(stamp), Some(reporter)) = (claim.agent_pid, reporter) {
            // The claimed process itself, whatever runs below it (an MCP
            // server in a directory named after the agent).
            if reporter == stamp {
                return false;
            }
            // A stamped pid below the claim's stamp is a child even when its
            // arguments repeat the parent's.
            if table.pid_in_tree(stamp as u32, reporter) == Some(true) {
                return true;
            }
        }
    }
    table
        .agent_process(
            child,
            &claim.agent,
            claim.agent_pid.or(pane.claimed_process),
        )
        .is_some_and(|parent| table.runs_nested(parent, agent, claim.agent == agent))
}

/// What of a claim decides what a restart resumes.
fn resume_key(claim: &AgentClaim) -> impl PartialEq {
    (
        claim.agent.clone(),
        claim.session_id.clone(),
        claim.session_path.clone(),
        claim.resume_argv.clone(),
    )
}

/// One conversation belongs to one pane: when an accepted report has
/// TAKEN a session identity (id or transcript path) for `owner`, every
/// other pane of the same agent still holding that identity has its claim
/// marked `superseded` (card 01a25c88). The displaced pane keeps its
/// label, state, identity, and roster row — its agent may still be
/// running in it — but the claim resumes nothing after a restart: the
/// restore gates on the flag (`persist/restore.rs`), a routine re-report
/// of the same identity from the displaced pane is not a new taking, and
/// the pane re-keying to a genuinely different identity clears the
/// marker. Called under the tree lock, after the owner's claim landed.
fn supersede_duplicate_claims(
    guard: &mut MuxTree,
    owner: crate::mux::ids::PaneId,
    claim: &AgentClaim,
) {
    let holds_the_same = |other: &AgentClaim| {
        other.agent == claim.agent
            && (claim
                .session_id
                .as_deref()
                .is_some_and(|id| other.session_id.as_deref() == Some(id))
                || claim
                    .session_path
                    .as_deref()
                    .is_some_and(|path| other.session_path.as_deref() == Some(path)))
    };
    let rivals: Vec<crate::mux::ids::PaneId> = guard
        .panes
        .iter()
        .filter(|(id, pane)| {
            **id != owner
                && pane
                    .agent_claim()
                    .is_some_and(|other| holds_the_same(&other))
        })
        .map(|(id, _)| *id)
        .collect();
    for rival in rivals {
        let Some(pane) = guard.pane_mut(rival) else {
            continue;
        };
        let Some(mut other) = pane.agent_claim() else {
            continue;
        };
        other.superseded = true;
        pane.set_agent_claim(&other);
        log::info!(
            "par-mux: pane {rival}'s agent claim on session {} was superseded by pane {owner}",
            claim
                .session_id
                .as_deref()
                .or(claim.session_path.as_deref())
                .unwrap_or("?")
        );
    }
}

/// `session_resume_argv`: the agent's own resume invocation as argv —
/// `["pi","--session","<path>"]`, the shapes herdr's per-agent table encodes,
/// reported by the agents that know theirs so par-mux needs no table entry
/// for them (card 01a0c766bc567c30bc429c4e380554d3; the key this function
/// settles is the one Phase 6 task 6.2 keys its override arm on). Absent is
/// fine; present-but-malformed is an error so a broken script hears about
/// it instead of silently losing its resume path.
fn parse_resume_argv(params: &serde_json::Value) -> Result<Option<Vec<String>>, String> {
    let Some(value) = params.get("session_resume_argv") else {
        return Ok(None);
    };
    let argv: Vec<String> = value
        .as_array()
        .ok_or("session_resume_argv must be an array of strings")?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .ok_or_else(|| "session_resume_argv must be an array of strings".to_string())
        })
        .collect::<Result<_, _>>()?;
    if argv.is_empty() {
        return Err("session_resume_argv must not be empty".to_string());
    }
    // The length budget applies to the form that persists — the compact
    // JSON rendering the claim stores under `agent_resume_argv`.
    let encoded =
        serde_json::to_string(&argv).map_err(|err| format!("session_resume_argv: {err}"))?;
    check_value_len("session_resume_argv", &encoded)?;
    for part in &argv {
        check_identity_value("session_resume_argv", part)?;
    }
    Ok(Some(argv))
}

/// `pane.report_agent_session_cwd` — the muse arm's session report. Muse
/// clears its hook environment (only MUSE_SESSION_ID/MUSE_THREAD_ID
/// survive, verified live against muse 1.4.9), so a hook inside a par-mux
/// pane cannot carry `PAR_MUX_PANE_ID` the way the claude/codex/grok
/// reporters do. The reporter sends the session's working directory
/// instead; the daemon resolves the pane, then applies the report through
/// the pane-addressed path unchanged — same validation, staleness, claim,
/// and broadcast semantics by construction.
///
/// Resolution is deliberately conservative (a wrong pane must never
/// receive a claim): live local panes only (a remote OSC 7 cwd never
/// matches), in the order of [`resolve_pane_for_cwd`].
///
/// No match is an error reply, which is what daemons without a match return
/// and the reporter ignores.
pub(super) fn handle_session_report_cwd(
    id: ReplyId,
    params: &serde_json::Value,
    tree: &Arc<Mutex<MuxTree>>,
    snapshot: &Snapshot,
) -> (String, Option<TmuxNotification>) {
    let Some(cwd) = params
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
    else {
        return (error_reply(id, "missing cwd"), None);
    };
    if let Err(message) = check_value_len("cwd", cwd) {
        return (error_reply(id, &message), None);
    }
    let Some(agent_raw) = params
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .filter(|agent| !agent.is_empty())
    else {
        return (error_reply(id, "missing agent"), None);
    };
    // PM-025: the shared label grammar, untrimmed — see parse_header.
    let agent = agent_raw.trim();
    if let Err(message) = check_value_len("agent label", agent) {
        return (error_reply(id, &message), None);
    }
    if agent != agent_raw || !crate::mux::command::valid_agent_kind(agent) {
        return (
            error_reply(
                id,
                &format!(
                    "invalid agent label {agent_raw:?} (lowercase letters, digits, '-', '_', '.')"
                ),
            ),
            None,
        );
    }

    let reported = |field: &str| {
        params
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let session = (reported("agent_session_id"), reported("agent_session_path"));
    let resolved = resolve_pane_for_cwd(tree, agent, cwd, session, snapshot, check_dirs);
    let pane_id = match resolved {
        Ok(Some(pane_id)) => pane_id,
        Ok(None) => return (error_reply(id, &format!("no pane running in {cwd}")), None),
        Err(Ambiguous) => {
            return (
                error_reply(id, &format!("several {agent} panes in {cwd}")),
                None,
            )
        }
    };

    // The pane-addressed path re-locks and re-validates; injecting the
    // resolved pane_id keeps every downstream rule identical by construction.
    let mut injected = params.clone();
    injected["pane_id"] = serde_json::json!(pane_id.to_string());
    handle_session_report(id, &injected, tree, snapshot)
}

/// Several panes are claimed by the agent and none holds the reported
/// conversation: any pick could move another pane's claim.
#[derive(Debug, PartialEq, Eq)]
struct Ambiguous;

/// The pane a cwd-keyed report belongs to. Among the live panes in the
/// directory:
/// 1. the pane whose claim already holds the reported conversation,
/// 2. a pane whose process tree runs the agent and which holds no
///    conversation (unclaimed, or labelled with no session), those whose
///    spawn command names it first,
/// 3. the pane claimed by the agent, when there is exactly one; several are
///    [`Ambiguous`],
/// 4. an unclaimed pane whose spawn command names the agent as a word
///    (`muse`, `muse-code`, but not `mymuse`), then any unclaimed pane.
///
/// Each resolves to the lowest pane id so the pick is deterministic. Without
/// a process table (Windows) tiers 1 and 2 do not apply and tier 3 takes the
/// lowest claimed pane. A pane claimed by another agent is never chosen.
///
/// `check` asks the file system about every distinct directory once, and
/// `snapshot` reads the process table, both with the tree lock free: a mount
/// that does not answer must not stop the daemon. The tiers are decided under
/// a second lock, from the panes and claims as they are then.
fn resolve_pane_for_cwd(
    tree: &Arc<Mutex<MuxTree>>,
    agent: &str,
    cwd: &str,
    session: (Option<&str>, Option<&str>),
    snapshot: &Snapshot,
    check: impl FnOnce(HashSet<PathBuf>) -> HashMap<PathBuf, DirState>,
) -> Result<Option<crate::mux::ids::PaneId>, Ambiguous> {
    let payload = PathBuf::from(cwd);
    // Tree-wide pane walk: every session's every window, mirroring
    // roster_rows' iteration shape.
    let panes: Vec<_> = {
        let guard = tree.lock();
        guard
            .sessions()
            .iter()
            .filter_map(|sid| guard.session(*sid))
            .flat_map(|session| {
                session
                    .windows
                    .iter()
                    .filter_map(|w| guard.window(*w))
                    .flat_map(|window| window.panes())
            })
            // cwd_candidates names local directories only — an OSC 7 report
            // naming a remote host (SEC-128) never matches.
            .filter_map(|id| Some((id, guard.pane(id)?.cwd_candidates())))
            .collect()
    };
    let found = check(
        panes
            .iter()
            .flat_map(|(_, dirs)| dirs.iter().cloned())
            .chain([payload.clone()])
            .collect(),
    );
    let canonical = |dir: &Path| match found.get(dir) {
        Some(DirState::Usable { canonical }) => Some(canonical),
        _ => None,
    };
    let table = snapshot();
    let mut holding: Option<(bool, crate::mux::ids::PaneId)> = None;
    let mut running_named: Option<crate::mux::ids::PaneId> = None;
    let mut running: Option<crate::mux::ids::PaneId> = None;
    let mut claimed_count = 0;
    let mut claimed: Option<crate::mux::ids::PaneId> = None;
    let mut agent_named: Option<crate::mux::ids::PaneId> = None;
    let mut unclaimed: Option<crate::mux::ids::PaneId> = None;
    let guard = tree.lock();
    for (id, dirs) in panes {
        // The pane's directory is the first candidate that is one. Direct
        // spelling first, then resolved paths — macOS spellings like /tmp
        // vs /private/tmp of one directory must match.
        let Some((dir, resolved)) = dirs.iter().find_map(|dir| Some((dir, canonical(dir)?))) else {
            continue;
        };
        if *dir != payload && Some(resolved) != canonical(&payload) {
            continue;
        }
        let Some(pane) = guard.pane(id).filter(|pane| !pane.dead()) else {
            continue;
        };
        let named = || {
            pane.spawn_command()
                .is_some_and(|command| names_agent(command, agent))
        };
        let runs_here = || {
            table
                .as_ref()
                .zip(pane.child_pid())
                .is_some_and(|(table, child)| table.agent_runs(child, agent))
        };
        match pane.agent_claim() {
            Some(claim) if claim.agent == agent => {
                claimed_count += 1;
                take_lowest(&mut claimed, id);
                let (session_id, session_path) = session;
                let holds = session_id.is_some() && claim.session_id.as_deref() == session_id
                    || session_path.is_some() && claim.session_path.as_deref() == session_path;
                // A displaced duplicate of the conversation yields to its owner.
                if holds && holding.is_none_or(|best| (claim.superseded, id) < best) {
                    holding = Some((claim.superseded, id));
                }
                // A label the scrape tick gave holds no conversation yet:
                // such a pane is as good as unclaimed.
                if claim.session_id.is_none() && claim.session_path.is_none() && runs_here() {
                    take_lowest(&mut running, id);
                    if named() {
                        take_lowest(&mut running_named, id);
                    }
                }
            }
            None => {
                if named() {
                    take_lowest(&mut agent_named, id);
                }
                take_lowest(&mut unclaimed, id);
                if runs_here() {
                    take_lowest(&mut running, id);
                    if named() {
                        take_lowest(&mut running_named, id);
                    }
                }
            }
            // A pane claimed by a different agent is never a candidate: no
            // claim stealing, in any tier.
            Some(_) => {}
        }
    }
    if table.is_some() {
        if let Some(id) = holding.map(|(_, id)| id).or(running_named).or(running) {
            return Ok(Some(id));
        }
        if claimed_count > 1 {
            return Err(Ambiguous);
        }
    }
    Ok(claimed.or(agent_named).or(unclaimed))
}

/// Lowest-id tracking for the resolution tiers: iteration order must not
/// decide between same-tier candidates.
fn take_lowest(slot: &mut Option<crate::mux::ids::PaneId>, id: crate::mux::ids::PaneId) {
    if slot.is_none_or(|best| id < best) {
        *slot = Some(id);
    }
}

#[cfg(all(test, unix))]
mod cwd_resolution_tests {
    use super::*;
    use crate::mux::pane::ShellPaneFactory;

    /// The directory checks run with the tree lock free, so list-windows and
    /// every other command answer while one of them blocks.
    #[test]
    fn directories_are_checked_with_the_tree_lock_free() {
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        tree.new_session("t", 80, 24)
            .expect("the test session spawns");
        let pane_id = "%0".parse().expect("parses");
        let dir = tree
            .pane(pane_id)
            .expect("pane")
            .cwd_candidates()
            .pop()
            .expect("the shell has a cwd");
        let tree = Arc::new(Mutex::new(tree));

        let cwd = dir.to_str().expect("utf-8");
        let session = (Some("m-1"), None);
        let resolved = resolve_pane_for_cwd(
            &tree,
            "muse",
            cwd,
            session,
            &ProcessTable::snapshot,
            |dirs| {
                assert!(tree.try_lock().is_some(), "checked under the tree lock");
                check_dirs(dirs)
            },
        );
        assert_eq!(resolved, Ok(Some(pane_id)));

        // A pane removed during the check is not chosen.
        let gone = resolve_pane_for_cwd(
            &tree,
            "muse",
            cwd,
            session,
            &ProcessTable::snapshot,
            |dirs| {
                tree.lock().kill_pane(pane_id).expect("the pane dies");
                check_dirs(dirs)
            },
        );
        assert_eq!(gone, Ok(None));
    }
}

/// Whether a spawn command names the agent as a word: "muse" and
/// "muse-code" match, "mymuse" does not — bounded by non-alphanumeric on
/// both sides.
pub(super) fn names_agent(command: &str, agent: &str) -> bool {
    command.match_indices(agent).any(|(index, _)| {
        let before = command[..index].chars().next_back();
        let after = command[index + agent.len()..].chars().next();
        before.is_none_or(|c| !c.is_alphanumeric() && c != '_')
            && after.is_none_or(|c| !c.is_alphanumeric() && c != '_')
    })
}
