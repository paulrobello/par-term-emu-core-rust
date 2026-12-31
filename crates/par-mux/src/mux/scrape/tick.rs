//! Scrape heartbeat and immediate claim classification: liveness, metadata,
//! and state-transition notifications.

use super::{PaneSnapshot, ScrapeEngine};
use crate::mux::foreground::{Liveness, ProcessTable};
use crate::mux::hooks::clear_agent_claim;
use crate::mux::ids::PaneId;
use crate::mux::pane::MuxPane;
use crate::mux::tree::MuxTree;
use par_term_emu_core::tmux_control::TmuxNotification;
use parking_lot::Mutex;
use std::sync::Arc;

/// The metadata keys the scrape tier writes — and clears together when a
/// pattern stops matching.
const SCRAPE_KEYS: &[&str] = &["agent_state", "agent_state_source", "agent_state_rule"];

/// The rules the hook-screen override may DEMOTE a hook state on: each
/// asserts the turn was interrupted, on direct screen evidence. An idle
/// match alone proves only that no higher rule matched — prompts exist
/// that no rule reads, and demoting one hides it from `agent-prompt`
/// (card 01a22fa87e). Only codex ships a member today, which keeps the
/// demotion codex-scoped; the promotion arm (a matching question rule) is
/// agent-generic and unchanged.
const HOOK_DEMOTE_RULES: &[&str] = &["conversation_interrupted"];

/// One heartbeat pass over the tree: scrape every eligible pane, write
/// transitions into metadata, and return the notifications to broadcast.
///
/// The caller owns the broadcast and sends it after this returns — the
/// tree lock is released before any notification leaves, the discipline
/// `hooks.rs` set. Eligibility is claim-based membership plus structural
/// precedence: the pane must carry an `agent` label (hook report or
/// factory tag), must not be hook- or self-authoritative
/// (`agent_state_source` = `hook` or `self` — permanent once any hook or
/// self state report is accepted), and must have patterns for its agent.
/// The liveness sweep visits more panes than the scrape: an authoritative
/// claim, and any other label whose agent the process table has matched in
/// that pane before, is cleared and released once that agent provably left
/// the pane's process tree (see `foreground.rs`). A label never matched is
/// left alone.
pub fn scrape_tick(tree: &Arc<Mutex<MuxTree>>, engine: &ScrapeEngine) -> Vec<TmuxNotification> {
    // The snapshot reads the whole OS process table; a tree with no panes
    // has nothing to classify, and in-process servers (tests, embedders)
    // multiply this cost by their instance count.
    if tree.lock().pane_count() == 0 {
        return Vec::new();
    }
    scrape_tick_with(tree, engine, ProcessTable::snapshot().as_ref())
}

/// Whether a claim waits for the scrape that confirms its agent is gone:
/// the liveness sweep found the agent absent once, and only a second
/// mismatch clears it ([`LIVENESS_MISSES_TO_CLEAR`]). A dead agent produces
/// no output, so the cadence worker keeps a deadline for that second scrape
/// while this holds, and none otherwise.
pub(crate) fn liveness_confirm_pending(tree: &Arc<Mutex<MuxTree>>) -> bool {
    crate::mux::tree::with_tree(tree, |guard| {
        guard
            .sessions()
            .iter()
            .filter_map(|session| guard.session(*session))
            .flat_map(|session| session.windows.clone())
            .filter_map(|window| guard.window(window))
            .flat_map(|window| window.panes())
            .filter_map(|pane_id| guard.pane(pane_id))
            .any(|pane| {
                pane.agent_claim()
                    .is_some_and(|claim| claim.liveness_misses.is_some_and(|misses| misses > 0))
            })
    })
}

/// One labeled pane's classification (the tick's evaluate-or-fallback
/// step, shared with `adopt-pane`): a rule match from the live screen,
/// else the idle fallback. Returns `(state, rule)` as the tick reads
/// them, owned so the caller need not hold pattern-set borrows.
pub(crate) fn evaluate_pane(
    pane: &MuxPane,
    agent: &str,
    engine: &ScrapeEngine,
    table: Option<&ProcessTable>,
) -> Option<(String, String)> {
    let set = engine.set_for(agent)?;
    let snapshot = {
        let terminal = pane.terminal();
        let term = terminal.read();
        PaneSnapshot {
            title: term.title().to_string(),
            screen: term.content(),
        }
    };
    set.evaluate(&snapshot)
        .or_else(|| set.fallback(agent, pane.child_pid(), table))
        .map(|(state, rule)| (state.to_string(), rule.to_string()))
}

/// Mismatching scrapes (not interrupted by a proven match) before a hook
/// claim is cleared. One never clears: the probe runs while a pane's
/// process tree is in ordinary flux (a shell pipeline between execs, an
/// agent restarting itself), and provable absence held across two
/// scrapes at least a second apart is the death signal.
const LIVENESS_MISSES_TO_CLEAR: u8 = 2;

/// A tick that saw the agent alive drops the miss count: only unbroken
/// mismatches clear a claim. `Unknown` deliberately does NOT reset — a
/// measurement failure (argv unreadable mid-`exec`, the fresh-spawn
/// window) is not liveness, and erasing proof because the probe went
/// blind for a tick would let a dead agent's claim survive alternation.
fn reset_liveness_misses(pane: &mut MuxPane) {
    pane.update_agent_claim(|claim| {
        claim.liveness_misses = None;
        claim.liveness_misses_agent = None;
    });
}

/// Record one mismatching tick and return the count after the increment.
/// A count carried under a different agent label is the previous agent's;
/// restart from one under the current label.
fn bump_liveness_misses(pane: &mut MuxPane, agent: &str) -> u8 {
    pane.update_agent_claim(|claim| {
        let prior = if claim.liveness_misses_agent.as_deref() == Some(agent) {
            claim.liveness_misses.unwrap_or(0)
        } else {
            0
        };
        let misses = prior.saturating_add(1);
        claim.liveness_misses = Some(misses);
        claim.liveness_misses_agent = Some(agent.to_string());
        misses
    })
    .unwrap_or(0)
}

/// The tick with the process table injected — the liveness sweep's test
/// seam; [`scrape_tick`] reads the real one.
pub(crate) fn scrape_tick_with(
    tree: &Arc<Mutex<MuxTree>>,
    engine: &ScrapeEngine,
    table: Option<&ProcessTable>,
) -> Vec<TmuxNotification> {
    let mut notifications = Vec::new();
    let kinds: Vec<&'static str> = engine.agent_kinds().collect();
    let mut guard = tree.lock();
    let panes: Vec<PaneId> = guard
        .sessions()
        .iter()
        .filter_map(|session| guard.session(*session))
        .flat_map(|session| session.windows.clone())
        .filter_map(|window| guard.window(window))
        .flat_map(|window| window.panes())
        .collect();

    for pane_id in panes {
        // The owning workspace for the push, read before the pane_mut
        // borrow; the same map roster_rows reads, so push and list-agents
        // agree.
        let ws = guard
            .workspace_of_pane(pane_id)
            .map(|w| w.to_string())
            .unwrap_or_default();
        let in_view = crate::mux::hooks::pane_in_view(&guard, pane_id);
        let Some(pane) = guard.pane_mut(pane_id) else {
            continue;
        };
        // A dead pane holds its last state the way a quiet hook does: the
        // frozen screen would only re-derive it, at regex cost.
        if !pane.is_running() {
            continue;
        }
        let mut agent = pane.metadata().get("agent").cloned();
        if agent.is_none() {
            // A pane nobody claimed yet: resolve the agent kind from its
            // process tree so a plain `new-session -- codex` lands on the
            // roster without hooks (card 01a19ec3 — the tick previously
            // refreshed only ALREADY-claimed panes, which is why a fresh
            // codex pane stayed invisible no matter how long it idled).
            // Probe labels are the bundled set kinds; the first process
            // match wins. The Unknown verdict (a present-but-unreadable
            // descendant) never claims — the same no-guesses rule the
            // liveness sweep runs under.
            if let (Some(table), Some(child)) = (table, pane.child_pid()) {
                if let Some(kind) = table.first_agent_kind(child, &kinds) {
                    pane.set_metadata("agent", kind);
                    pane.matched_agent = Some(kind.to_string());
                    agent = Some(kind.to_string());
                }
            }
        }
        if let Some(table) = table {
            pane.settle_kept_resume(table);
        }
        let Some(agent) = agent else {
            continue;
        };
        let prior_source = pane.metadata().get("agent_state_source").cloned();
        let authoritative = matches!(prior_source.as_deref(), Some("hook") | Some("self"));
        // A claim whose agent provably left the pane's process tree is
        // cleared here: a crashed agent's hook never sends
        // `pane.release_agent`, and an agent without hooks sends none. That
        // covers an authoritative claim, and any other label whose agent the
        // table has matched here before (`MuxPane::matched_agent`). A label
        // never matched is left alone. See `foreground.rs` for why the sweep
        // asks the descendant tree, not the foreground process.
        if let (Some(table), Some(child_pid)) = (table, pane.child_pid()) {
            match table.agent_alive(child_pid, &agent) {
                Liveness::Matches => {
                    pane.matched_agent = Some(agent.clone());
                    reset_liveness_misses(pane);
                }
                // Unknown keeps the current count: the probe went blind,
                // which is neither liveness nor death.
                Liveness::Unknown => {}
                Liveness::Mismatch => {
                    if (authoritative || pane.matched_agent.as_ref() == Some(&agent))
                        && bump_liveness_misses(pane, &agent) >= LIVENESS_MISSES_TO_CLEAR
                    {
                        clear_agent_claim(pane);
                        pane.clear_metadata(SCRAPE_KEYS);
                        notifications.push(TmuxNotification::AgentReleased {
                            pane_id: pane_id.to_string(),
                            agent,
                        });
                        continue;
                    }
                }
            }
        }
        if authoritative {
            // Hook and self authority are never scraped.
            if prior_source.as_deref() == Some("hook") {
                hook_screen_override(
                    pane,
                    engine,
                    &agent,
                    pane_id,
                    &ws,
                    in_view,
                    &mut notifications,
                );
            }
            continue;
        }
        let Some(set) = engine.set_for(&agent) else {
            continue;
        };
        let snapshot = {
            let terminal = pane.terminal();
            let term = terminal.read();
            PaneSnapshot {
                title: term.title().to_string(),
                screen: term.content(),
            }
        };
        let matched = set
            .evaluate(&snapshot)
            .or_else(|| set.fallback(&agent, pane.child_pid(), table));
        match matched {
            Some((state, rule)) => {
                let prior_state = pane.metadata().get("agent_state").map(String::as_str);
                let state = crate::mux::hooks::derive_state(prior_state, state, in_view);
                let unchanged =
                    prior_source.as_deref() == Some("scrape") && prior_state == Some(state);
                if !unchanged {
                    pane.set_metadata("agent_state", state);
                    pane.set_metadata("agent_state_source", "scrape");
                    pane.set_metadata("agent_state_rule", rule);
                    notifications.push(TmuxNotification::AgentStateChanged {
                        pane_id: pane_id.to_string(),
                        agent,
                        state: state.to_string(),
                        source: "scrape".to_string(),
                        ws,
                        msg: String::new(),
                    });
                }
            }
            None => {
                // No match is unknown, never idle: clear an earlier guess,
                // keep the push channel claim-only.
                if prior_source.as_deref() == Some("scrape") {
                    pane.clear_metadata(SCRAPE_KEYS);
                }
            }
        }
    }
    notifications
}

/// One claimed pane's immediate classification: the tick's evaluate-or-
/// fallback arm run once, off the tick's cadence. The session-report path
/// calls this right after a SessionStart identity report, because that
/// report carries no state and the roster shows only panes WITH state —
/// without this, a resumed agent stays invisible until its first state
/// event, which a quiet session may not fire for hours.
pub(crate) fn classify_claimed_pane(
    tree: &Arc<Mutex<MuxTree>>,
    pane_id: PaneId,
) -> Option<TmuxNotification> {
    let engine = {
        let guard = tree.lock();
        guard
            .scrape_engine
            .clone()
            .unwrap_or_else(ScrapeEngine::bundled)
    };
    // The process table reads the whole OS process list: off the lock, the
    // order the tick and adopt-pane keep.
    let table = ProcessTable::snapshot();
    let mut guard = tree.lock();
    let ws = guard
        .workspace_of_pane(pane_id)
        .map(|w| w.to_string())
        .unwrap_or_default();
    let in_view = crate::mux::hooks::pane_in_view(&guard, pane_id);
    let pane = guard.pane_mut(pane_id)?;
    if !pane.is_running() {
        return None;
    }
    let agent = pane.metadata().get("agent").cloned()?;
    if matches!(
        pane.metadata()
            .get("agent_state_source")
            .map(String::as_str),
        Some("hook") | Some("self")
    ) {
        // Hook and self authority are never scraped (the tick's rule): an
        // authoritative stateless pane's own next report re-establishes it.
        return None;
    }
    let snapshot = {
        let terminal = pane.terminal();
        let term = terminal.read();
        PaneSnapshot {
            title: term.title().to_string(),
            screen: term.content(),
        }
    };
    let set = engine.set_for(&agent)?;
    let Some((state, rule)) = set
        .evaluate(&snapshot)
        .or_else(|| set.fallback(&agent, pane.child_pid(), table.as_ref()))
    else {
        // No match is unknown, never idle: clear an earlier scrape guess,
        // keep the push channel claim-only (the tick's honesty rule).
        if pane
            .metadata()
            .get("agent_state_source")
            .map(String::as_str)
            == Some("scrape")
        {
            pane.clear_metadata(SCRAPE_KEYS);
        }
        return None;
    };
    let prior_state = pane.metadata().get("agent_state").map(String::as_str);
    let state = crate::mux::hooks::derive_state(prior_state, state, in_view);
    pane.set_metadata("agent_state", state);
    pane.set_metadata("agent_state_source", "scrape");
    pane.set_metadata("agent_state_rule", rule);
    Some(TmuxNotification::AgentStateChanged {
        pane_id: pane_id.to_string(),
        agent,
        state: state.to_string(),
        source: "scrape".to_string(),
        ws,
        msg: String::new(),
    })
}

/// The bounded screen-is-truth overrides of hook authority (cards
/// 01a22f740617 / 01a22f740b42): codex fires no hook event for its
/// request_user_input menu and no Stop when Escape interrupts a turn, so a
/// hook state can outlive the screen it described while remaining
/// permanently authoritative over the scrape tier. The screen breaks the
/// tie, bounded twice: the override only ever raises to `question` (from
/// `working`, on any matching question rule), and it only ever lowers to
/// the seen rule's `idle`/`done` on an allowlisted interrupt rule
/// (`HOOK_DEMOTE_RULES`) — direct evidence this turn was interrupted. A
/// title or fallback idle match is never enough: prompts exist that no
/// rule reads. Provenance stays `hook`; the
/// stale `agent_message` clears; `agent_state_rule` records the screen
/// evidence as `hook+scrape:<rule>`.
fn hook_screen_override(
    pane: &mut MuxPane,
    engine: &ScrapeEngine,
    agent: &str,
    pane_id: PaneId,
    ws: &str,
    in_view: bool,
    notifications: &mut Vec<TmuxNotification>,
) {
    let Some(set) = engine.set_for(agent) else {
        return;
    };
    let prior_state = pane.metadata().get("agent_state").map(String::as_str);
    let snapshot = {
        let terminal = pane.terminal();
        let term = terminal.read();
        PaneSnapshot {
            title: term.title().to_string(),
            screen: term.content(),
        }
    };
    let outcome: Option<(&str, &str, bool)> = if prior_state == Some("working") {
        // A matching question rule raises the state (the menu pattern is
        // tight enough that the top-rule priority does not matter); the
        // demotion alternative accepts only an allowlisted interrupt rule
        // (HOOK_DEMOTE_RULES) — never a title match or the idle fallback,
        // which cannot tell an open prompt the rules do not read.
        set.matches_state(&snapshot, "question")
            .map(|(state, rule)| (state, rule, false))
            .or_else(|| {
                set.evaluate(&snapshot)
                    .filter(|(state, rule)| *state == "idle" && HOOK_DEMOTE_RULES.contains(rule))
                    .map(|(state, rule)| (state, rule, true))
            })
    } else if matches!(prior_state, Some("working" | "question")) {
        set.evaluate(&snapshot)
            .filter(|(state, rule)| *state == "idle" && HOOK_DEMOTE_RULES.contains(rule))
            .map(|(state, rule)| (state, rule, true))
    } else {
        None
    };
    let Some((state, rule, needs_seen_derive)) = outcome else {
        return;
    };
    let final_state = if needs_seen_derive {
        crate::mux::hooks::derive_state(prior_state, "idle", in_view)
    } else {
        state
    };
    pane.set_metadata("agent_state", final_state);
    pane.set_metadata("agent_state_rule", &format!("hook+scrape:{rule}"));
    pane.clear_metadata(&["agent_message"]);
    notifications.push(TmuxNotification::AgentStateChanged {
        pane_id: pane_id.to_string(),
        agent: agent.to_string(),
        state: final_state.to_string(),
        source: "hook+scrape".to_string(),
        ws: ws.to_string(),
        msg: String::new(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::pane::ShellPaneFactory;
    #[cfg(unix)]
    use crate::mux::scrape::IDLE_FALLBACK_RULE;

    fn tree_with_pane() -> (Arc<Mutex<MuxTree>>, PaneId) {
        // These tests paint the title and screen they classify, so the pane
        // runs a silent child where there is one: a login shell's prompt can
        // set a title of its own (Debian's bash does), which replaces the fed
        // one.
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory {
            default_command: cfg!(unix).then(|| "sleep 300".to_string()),
            ..Default::default()
        }));
        let session = tree.new_session("scrape", 80, 24).expect("session spawns");
        let pane_id = tree
            .session(session)
            .expect("session exists")
            .windows
            .iter()
            .filter_map(|window| tree.window(*window))
            .flat_map(|window| window.panes())
            .next()
            .expect("a new session has a pane");
        (Arc::new(Mutex::new(tree)), pane_id)
    }

    /// Feed bytes into the pane's terminal the way the PTY reader would.
    fn feed(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId, bytes: &[u8]) {
        let terminal = tree.lock().pane(pane_id).expect("pane exists").terminal();
        terminal.write().process(bytes);
    }

    /// A scraped finish (working -> idle) on a pane no client views is
    /// `done`, and later ticks that keep matching idle hold it quietly
    /// rather than re-broadcasting every tick.
    #[test]
    fn a_scraped_finish_out_of_view_is_done_and_holds_quietly() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "claude");
        let engine = ScrapeEngine::load(None);
        feed(&tree, pane_id, b"\x1b]0;\xe2\xa0\x8b Thinking hard\x07");
        assert_eq!(scrape_tick(&tree, &engine).len(), 1, "working");
        feed(&tree, pane_id, "\x1b]0;\u{2733} ready\x07".as_bytes());
        let finished = scrape_tick(&tree, &engine);
        assert!(
            matches!(
                finished.as_slice(),
                [TmuxNotification::AgentStateChanged { state, source, .. }]
                    if state == "done" && source == "scrape"
            ),
            "{finished:?}"
        );
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "a held done does not re-broadcast"
        );
        assert_eq!(
            tree.lock()
                .pane(pane_id)
                .expect("pane exists")
                .metadata()
                .get("agent_state")
                .map(String::as_str),
            Some("done")
        );
    }

    #[test]
    fn tick_reads_title_state_and_clears_it_when_nothing_matches() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "claude");
        let engine = ScrapeEngine::load(None);

        // A claude working title through the real OSC 0 path.
        feed(&tree, pane_id, b"\x1b]0;\xe2\xa0\x8b Thinking hard\x07");
        let notifications = scrape_tick(&tree, &engine);
        assert_eq!(notifications.len(), 1, "one transition broadcast");
        assert_eq!(
            notifications[0],
            TmuxNotification::AgentStateChanged {
                pane_id: pane_id.to_string(),
                agent: "claude".to_string(),
                state: "working".to_string(),
                source: "scrape".to_string(),
                ws: tree
                    .lock()
                    .workspace_of_pane(pane_id)
                    .map(|w| w.to_string())
                    .unwrap_or_default(),
                msg: String::new(),
            }
        );
        {
            let guard = tree.lock();
            let pane = guard.pane(pane_id).expect("pane exists");
            assert_eq!(
                pane.metadata().get("agent_state").map(String::as_str),
                Some("working")
            );
            assert_eq!(
                pane.metadata()
                    .get("agent_state_source")
                    .map(String::as_str),
                Some("scrape")
            );
            assert_eq!(
                pane.metadata().get("agent_state_rule").map(String::as_str),
                Some("osc_title_working")
            );
        }

        // A second identical tick is quiet — transitions only.
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "unchanged state does not re-broadcast"
        );

        // A title that matches nothing clears the guess and stays off the
        // push channel: unknown, never idle.
        feed(&tree, pane_id, b"\x1b]0;plain shell\x07");
        let notifications = scrape_tick(&tree, &engine);
        assert!(
            notifications.is_empty(),
            "a cleared guess is not broadcast (claim-only push)"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        for key in SCRAPE_KEYS {
            assert!(
                !pane.metadata().contains_key(*key),
                "{key} cleared: {:?}",
                pane.metadata()
            );
        }
    }

    #[test]
    fn a_hook_report_wins_over_the_scrape_tier() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "claude");
            // The state a hook claimed, with hook provenance.
            pane.set_metadata("agent_state", "blocked");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);

        // The screen screams "working" by scrape rules; the claim stands.
        feed(&tree, pane_id, b"\x1b]0;\xe2\xa0\x8b Thinking hard\x07");
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "hook authority is never overwritten"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("blocked"),
            "the hook's state survives the scrape"
        );
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("hook")
        );
    }

    #[test]
    fn panes_without_an_agent_label_are_never_scraped() {
        let (tree, pane_id) = tree_with_pane();
        let engine = ScrapeEngine::load(None);
        // No metadata at all — a plain shell pane.
        feed(&tree, pane_id, b"\x1b]0;\xe2\xa0\x8b Thinking hard\x07");
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "claim-based membership: no label, no scrape"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert!(!pane.metadata().contains_key("agent_state"));
    }

    // ---- the hook-screen overrides (cards 01a22f740617 / 01a22f740b42) ----

    /// The request_user_input menu on screen raises a hook `working` state
    /// to `question`, provenance intact. Codex fires no hook event for this
    /// menu, so without the override the pane read `working` forever.
    #[test]
    fn a_codex_menu_screen_promotes_hook_working_to_question() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "working");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(
            &tree,
            pane_id,
            b"\x1b]0;codex\x07Question 1/1 (1 unanswered)\r\n",
        );
        let notifications = scrape_tick(&tree, &engine);
        assert_eq!(notifications.len(), 1, "one transition");
        assert_eq!(
            notifications[0],
            TmuxNotification::AgentStateChanged {
                pane_id: pane_id.to_string(),
                agent: "codex".to_string(),
                state: "question".to_string(),
                source: "hook+scrape".to_string(),
                ws: tree
                    .lock()
                    .workspace_of_pane(pane_id)
                    .map(|w| w.to_string())
                    .unwrap_or_default(),
                msg: String::new(),
            }
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "the menu promotes working to question"
        );
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("hook"),
            "provenance stays hook"
        );
        assert_eq!(
            pane.metadata().get("agent_state_rule").map(String::as_str),
            Some("hook+scrape:request_user_input_menu")
        );
    }

    /// The demotion arm: a hook `question` from a since-cancelled approval
    /// prompt, with the interrupted screen showing, falls to the seen
    /// rule's verdict — `done` here, because no client views the pane.
    #[test]
    fn an_interrupted_screen_demotes_a_stale_hook_question_to_done() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(
            &tree,
            pane_id,
            b"Conversation interrupted\x1b\\\r\n\xE2\x80\xBA \r\n",
        );
        let notifications = scrape_tick(&tree, &engine);
        assert_eq!(notifications.len(), 1, "one transition");
        assert_eq!(
            notifications[0],
            TmuxNotification::AgentStateChanged {
                pane_id: pane_id.to_string(),
                agent: "codex".to_string(),
                state: "done".to_string(),
                source: "hook+scrape".to_string(),
                ws: tree
                    .lock()
                    .workspace_of_pane(pane_id)
                    .map(|w| w.to_string())
                    .unwrap_or_default(),
                msg: String::new(),
            }
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("done"),
            "unviewed interrupt demotes to done"
        );
        assert_eq!(
            pane.metadata().get("agent_state_rule").map(String::as_str),
            Some("hook+scrape:conversation_interrupted")
        );
    }

    /// Guards. An approval prompt still open (the `weak_blocker` screen)
    /// never demotes a hook state: the blocked rule outranks every idle
    /// rule, so the top match is not idle (card 01a22f740b42 criterion 3).
    #[test]
    fn an_open_prompt_screen_never_demotes_hook_state() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(
            &tree,
            pane_id,
            b"do you want to continue? (y) yes (n) no\r\n",
        );
        assert!(scrape_tick(&tree, &engine).is_empty());
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "an open prompt holds the hook state"
        );
    }

    /// An actively working title (the spinner) outranks the idle rules, so
    /// the top match is not idle and the override stays out.
    #[test]
    fn a_working_title_screen_never_demotes_hook_state() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "working");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(&tree, pane_id, b"\x1b]0;\xe2\xa0\x8b Thinking hard\x07");
        assert!(scrape_tick(&tree, &engine).is_empty());
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("working"),
            "a spinner title holds the hook state"
        );
    }

    /// The peer's scenario (card 01a22fa87e, criterion 1): a Claude
    /// AskUserQuestion menu matches no question/blocked/working rule, and
    /// claude's osc_title_idle matches any "✳ " title — d5ae110e demoted
    /// the hook question to done/idle off that title alone. The
    /// allowlist keeps the hook's state.
    #[test]
    fn a_claude_menu_screen_holds_the_hook_question_despite_an_idle_title() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "claude");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(
            &tree,
            pane_id,
            b"\x1b]0;\xe2\x9c\xb3 Asking\x07Which colour do you prefer?\r\n\xe2\x9d\xaf 1. Red\r\n  2. Blue\r\nEnter to select\r\n",
        );
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "an idle title alone never demotes a hook question"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "the unrecognised menu holds the hook state"
        );
    }

    /// Stale interrupt text above an open prompt must not demote (card
    /// 01a22fa87e, criterion 2): the interrupt message has scrolled above
    /// the bottom window where the unrecognized prompt and its empty
    /// composer now sit.
    #[test]
    fn stale_interrupt_text_above_an_open_prompt_never_demotes() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(
            &tree,
            pane_id,
            b"Conversation interrupted\r\nChoose mode:\r\n[A] fast  [B] safe  [C] custom\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\nl8\r\nl9\r\nl10\r\nl11\r\n\xe2\x80\xba\r\n",
        );
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "interrupt text above the prompt window is not evidence"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "the unrecognized prompt holds the hook state"
        );
    }

    /// The REAL recorded screen after Escape cancels a codex approval
    /// (card 01a2300ba4, verbatim bottom 12 non-empty lines): the fresh
    /// interrupt message sits directly above the PLACEHOLDER composer
    /// ("Ask Codex to do anything"), with an older interrupt and an old
    /// ›-prefixed prompt echo also in the window. The adjacency +
    /// placeholder rule demotes; 0407644b's bare-composer rule did not.
    #[test]
    fn a_real_interrupted_screen_demotes_through_the_placeholder_composer() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(&tree, pane_id, b"\xE2\x80\xA2 I\xE2\x80\x99ll open the shape picker.\x0D\x0A\xE2\x96\xA0 Conversation interrupted - use /feedback if something went wrong\x0D\x0A\xE2\x80\xA2 Model changed to gpt-6.2-sol high for Default mode.\x0D\x0A\xE2\x80\xBA Run exactly this one shell command, and request approval to run it outside the sandbox: touch /tmp/test/d.txt  Do nothing else.\x0D\x0A\xE2\x80\xA2 I\xE2\x80\x99ll request approval to run the specified command outside the sandbox.\x0D\x0A\xE2\x9C\x97 You canceled the request to run touch /tmp/test/d.txt\x0D\x0A\xE2\x80\xA2 Exited (status 1) touch /tmp/test/d.txt\x0D\x0A  \xE2\x94\x94 (no output)\x0D\x0A\xE2\x96\xA0 Conversation interrupted - use /feedback if something went wrong\x0D\x0A\xE2\x80\xBA Ask Codex to do anything\x0D\x0A  GPT-6.2-Sol high \xC2\xB7 /tmp/test \xC2\xB7 Ready \xC2\xB7 Context 90% left \xC2\xB7 Context 10% used \xC2\xB7 weekly 56% left \xC2\xB7 828K window\x0D\x0A  \xE2\x86\x90 for agents \xC2\xB7 ? for shortcuts      \xE2\x9A\xA0 6 warnings \xC2\xB7 f2 to view\x0D\x0A");
        let notifications = scrape_tick(&tree, &engine);
        assert_eq!(notifications.len(), 1, "one transition");
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("done"),
            "the real cancelled screen demotes (unviewed -> done)"
        );
        assert_eq!(
            pane.metadata().get("agent_state_rule").map(String::as_str),
            Some("hook+scrape:conversation_interrupted")
        );
    }

    /// The peer's feared composition (card 01a2300ba4 criterion 2): an
    /// older interrupt message AND an old ›-prefixed prompt echo sit
    /// INSIDE the bottom window while an unrecognized prompt is open. The
    /// adjacency rule cannot anchor: the PICK-MODE lines sit between each
    /// interrupt message and the composer, so the composer is never
    /// directly below an interrupt message.
    #[test]
    fn an_unrecognized_prompt_with_old_interrupt_text_in_the_window_holds() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(&tree, pane_id, b"\xE2\x96\xA0 Conversation interrupted - use /feedback if something went wrong\x0D\x0A\xE2\x80\xBA Run exactly this one shell command: touch /tmp/x  Do nothing else.\x0D\x0A\xE2\x80\xA2 Exited (status 1) touch /tmp/x\x0D\x0A\xE2\x96\xA0 Conversation interrupted - use /feedback if something went wrong\x0D\x0APICK-MODE: [A] fast [B] safe\x0D\x0AEnter choice below:\x0D\x0A\xE2\x80\xBA\x0D\x0A");
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "old text inside the window is not interruption evidence"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "the unrecognized prompt holds the hook state"
        );
    }

    /// The peer's point-3 composition (no real screen shows it): an
    /// unrecognized prompt drawn BELOW the placeholder composer, with no
    /// › and no approval marker. The two-space-indent tail rejects
    /// col-0 prompt lines, so the rule cannot match. (parmux6)
    #[test]
    fn a_prompt_drawn_below_the_placeholder_composer_holds() {
        let (tree, pane_id) = tree_with_pane();
        {
            let mut guard = tree.lock();
            let pane = guard.pane_mut(pane_id).expect("pane exists");
            pane.set_metadata("agent", "codex");
            pane.set_metadata("agent_state", "question");
            pane.set_metadata("agent_state_source", "hook");
        }
        let engine = ScrapeEngine::load(None);
        feed(&tree, pane_id, b"\xE2\x96\xA0 Conversation interrupted - use /feedback if something went wrong\x0D\x0A\xE2\x80\xBA Ask Codex to do anything\x0D\x0APICK-MODE: [A] fast [B] safe\x0D\x0AEnter choice below:\x0D\x0A");
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "a prompt below the composer is not interruption evidence"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("question"),
            "the below-composer prompt holds the hook state"
        );
    }

    // ---- the liveness sweep (foreground.rs) over hook claims ----

    fn argv(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|p| p.to_string()).collect())
    }

    /// A hook-authoritative claim carrying the full identity the sweep
    /// must clear: label, state, session ref, and resume argv.
    fn hook_claim(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId, agent: &str) {
        let mut guard = tree.lock();
        let pane = guard.pane_mut(pane_id).expect("pane exists");
        pane.set_metadata("agent", agent);
        pane.set_metadata("agent_state", "working");
        pane.set_metadata("agent_state_source", "hook");
        pane.set_metadata("agent_session_id", "sess-1");
        pane.set_metadata("agent_resume_argv", r#"["pi","--session","/tmp/s.json"]"#);
    }

    fn claim_intact(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId) -> bool {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        pane.metadata()
            .get("agent_state_source")
            .map(String::as_str)
            == Some("hook")
    }

    #[test]
    fn a_dead_agent_loses_its_hook_claim_after_two_mismatching_ticks() {
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = tree
            .lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child");
        let agent_pid = child as i32 + 8000; // synthetic; no OS lookup happens
        let alive = ProcessTable::with_fixed_argv(&[
            (child as i32, 1, argv(&["-bash"])),
            (
                agent_pid,
                child as i32,
                argv(&["/usr/local/bin/pi", "--session", "/tmp/s.json"]),
            ),
        ]);
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);

        // Alive: the claim stands and no miss count accumulates.
        assert!(scrape_tick_with(&tree, &engine, Some(&alive)).is_empty());
        assert!(claim_intact(&tree, pane_id));
        {
            let guard = tree.lock();
            let pane = guard.pane(pane_id).expect("pane exists");
            assert!(
                !pane.metadata().contains_key("agent_liveness_misses"),
                "a matching tick stores no miss count"
            );
        }

        // Dead, tick one of two: recorded, not yet acted on.
        assert!(scrape_tick_with(&tree, &engine, Some(&dead)).is_empty());
        assert!(claim_intact(&tree, pane_id), "one mismatch never clears");

        // Dead, tick two: the claim — label, state, session identity,
        // resume argv, and the miss count — is cleared and the release
        // broadcast, exactly as a `pane.release_agent` report would.
        let notifications = scrape_tick_with(&tree, &engine, Some(&dead));
        assert_eq!(
            notifications,
            vec![TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "pi".to_string(),
            }],
            "the sweep broadcasts the release"
        );
        {
            let guard = tree.lock();
            let pane = guard.pane(pane_id).expect("pane exists");
            for key in crate::mux::hooks::AGENT_CLAIM_KEYS {
                assert!(
                    !pane.metadata().contains_key(*key),
                    "{key} cleared: {:?}",
                    pane.metadata()
                );
            }
            assert!(
                pane.seq_by_source.is_empty() && pane.telemetry.is_none(),
                "the typed half of the claim is cleared too"
            );
        }

        // A cleared claim is nobody's pane: further ticks are quiet.
        assert!(scrape_tick_with(&tree, &engine, Some(&dead)).is_empty());
    }

    #[test]
    fn a_live_agent_keeps_its_claim_and_a_transient_miss_resets() {
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = tree
            .lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child");
        let agent_pid = child as i32 + 8000;
        let alive = ProcessTable::with_fixed_argv(&[
            (child as i32, 1, argv(&["-bash"])),
            (agent_pid, child as i32, argv(&["pi"])),
        ]);
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);

        // Alive across ticks: no clear ever.
        for _ in 0..3 {
            assert!(scrape_tick_with(&tree, &engine, Some(&alive)).is_empty());
        }
        assert!(claim_intact(&tree, pane_id));

        // One mismatch, then alive again: the count resets, so a LATER
        // run of mismatches must start from one again.
        scrape_tick_with(&tree, &engine, Some(&dead));
        scrape_tick_with(&tree, &engine, Some(&alive));
        assert!(
            scrape_tick_with(&tree, &engine, Some(&dead)).is_empty(),
            "first mismatch after a reset does not clear"
        );
        assert!(claim_intact(&tree, pane_id));
    }

    #[test]
    fn an_unreadable_descendant_keeps_the_claim() {
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = tree
            .lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child");
        let table = ProcessTable::with_fixed_argv(&[
            (child as i32, 1, argv(&["-bash"])),
            (child as i32 + 8000, child as i32, None), // present, argv unreadable
        ]);
        for _ in 0..3 {
            assert!(scrape_tick_with(&tree, &engine, Some(&table)).is_empty());
        }
        assert!(
            claim_intact(&tree, pane_id),
            "Unknown keeps the claim — the sweep only acts on proof"
        );
    }

    #[test]
    fn a_relabelled_claim_starts_a_fresh_miss_count() {
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = tree
            .lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child");
        let dead_for_pi = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);

        // One miss under pi, then the hook relabels to claude.
        scrape_tick_with(&tree, &engine, Some(&dead_for_pi));
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "claude");

        // The new label must not inherit pi's miss: first claude mismatch
        // does not clear…
        assert!(scrape_tick_with(&tree, &engine, Some(&dead_for_pi)).is_empty());
        assert!(claim_intact(&tree, pane_id));
        // …the second does, naming claude.
        let notifications = scrape_tick_with(&tree, &engine, Some(&dead_for_pi));
        assert_eq!(
            notifications,
            vec![TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "claude".to_string(),
            }]
        );
    }

    #[test]
    fn a_probe_blind_tick_preserves_the_miss_count() {
        // Unknown is a measurement failure, not liveness: a mismatch must
        // not be erased by an interleaved unreadable-argv tick (the
        // fresh-spawn window where macOS cannot read a mid-exec argv).
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = tree
            .lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child");
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);
        let blind = ProcessTable::with_fixed_argv(&[
            (child as i32, 1, argv(&["-bash"])),
            (child as i32 + 8000, child as i32, None),
        ]);

        scrape_tick_with(&tree, &engine, Some(&dead)); // miss 1
        scrape_tick_with(&tree, &engine, Some(&blind)); // Unknown: count kept
        let notifications = scrape_tick_with(&tree, &engine, Some(&dead)); // miss 2
        assert_eq!(
            notifications,
            vec![TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "pi".to_string(),
            }],
            "the blind tick did not reset the miss count"
        );
    }

    #[test]
    fn an_unknown_first_scrape_records_no_miss_and_arms_no_confirm_deadline() {
        // The CI flake of the confirm-scrape test (card 01a277ff), forced:
        // the FIRST scrape answering Unknown records no liveness miss, so
        // liveness_confirm_pending stays false and the cadence worker arms
        // no confirm deadline — the claim then waits for the scrape
        // backstop instead of clearing one interval later. Both probe
        // paths that answer Unknown are forced through the fixed-argv
        // seam: the child's argv unreadable (the fresh-spawn mid-exec
        // state) and the child absent from the table.
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "pi");
        let engine = ScrapeEngine::load(None);
        let child = fixture_child(&tree, pane_id);

        // Cause 1: present in the table, argv unreadable (mid-exec).
        let blind_child = ProcessTable::with_fixed_argv(&[(child as i32, 1, None)]);
        assert!(scrape_tick_with(&tree, &engine, Some(&blind_child)).is_empty());
        {
            let guard = tree.lock();
            let claim = guard
                .pane(pane_id)
                .expect("pane exists")
                .agent_claim()
                .expect("Unknown keeps the claim");
            assert_eq!(claim.liveness_misses, None, "Unknown records no miss");
        }
        assert!(
            !liveness_confirm_pending(&tree),
            "no miss anywhere, so the worker arms no confirm deadline"
        );

        // Cause 2: the child missing from the table entirely.
        let absent_child = ProcessTable::with_fixed_argv(&[]);
        assert!(scrape_tick_with(&tree, &engine, Some(&absent_child)).is_empty());
        {
            let guard = tree.lock();
            let claim = guard
                .pane(pane_id)
                .expect("pane exists")
                .agent_claim()
                .expect("Unknown keeps the claim");
            assert_eq!(claim.liveness_misses, None, "still no miss recorded");
        }
        assert!(
            !liveness_confirm_pending(&tree),
            "still no deadline input after the absent-child tick"
        );

        // The contrast that makes the deadline: one readable, proving
        // tick records the first miss and turns the flag on, and the
        // next readable tick confirms and clears.
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);
        assert!(scrape_tick_with(&tree, &engine, Some(&dead)).is_empty());
        assert!(
            liveness_confirm_pending(&tree),
            "a recorded miss is the confirm deadline's input"
        );
        assert_eq!(
            scrape_tick_with(&tree, &engine, Some(&dead)),
            vec![TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "pi".to_string(),
            }],
            "two proving scrapes clear the claim exactly as without the blind ticks"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_real_table_clears_a_claim_no_process_can_match() {
        // End-to-end over the REAL process table: a hook claim whose agent
        // is provably not in the pane's tree (the pane's shell is the only
        // descendant) is cleared. The real table intermittently returns
        // Unknown right after spawn (argv unreadable mid-exec), which keeps
        // — not resets — the count, so poll a bounded number of ticks
        // instead of asserting an exact tick count.
        let (tree, pane_id) = tree_with_pane();
        hook_claim(&tree, pane_id, "zz-no-such-agent-cli");
        let engine = ScrapeEngine::load(None);
        assert!(
            scrape_tick(&tree, &engine).is_empty(),
            "the first mismatching tick never clears"
        );
        let mut released = Vec::new();
        // 10 s budget (200 x 50 ms): the release itself lands in a couple of
        // ticks; the bound only has to absorb parallel-load stretches.
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            released = scrape_tick(&tree, &engine);
            if !released.is_empty() {
                break;
            }
        }
        assert_eq!(
            released,
            vec![TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "zz-no-such-agent-cli".to_string(),
            }],
            "the real probe proves absence and the sweep clears"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_real_table_keeps_a_claim_for_a_process_in_the_pane_tree() {
        // A pane whose child tree really does contain the claimed "agent"
        // — here a sleep command standing in for the CLI — keeps its claim
        // across the real table's ticks.
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        let session = tree.new_session("real", 80, 24).expect("session spawns");
        let root = tree
            .session(session)
            .expect("session exists")
            .windows
            .iter()
            .filter_map(|window| tree.window(*window))
            .flat_map(|window| window.panes())
            .next()
            .expect("a new session has a pane");
        let sleeper = split_pane_with_command(&mut tree, root, "sleep 300");
        let tree = Arc::new(Mutex::new(tree));
        hook_claim(&tree, sleeper, "sleep");
        let engine = ScrapeEngine::load(None);
        // The split's `sleep 300` is exec'd asynchronously: under parallel
        // load a real-table tick can run before exec lands, which reads as a
        // provable mismatch and would clear the claim before the stand-in is
        // ever visible. Wait for the probe to prove it first, bounded.
        let child = tree
            .lock()
            .pane(sleeper)
            .expect("pane exists")
            .child_pid()
            .expect("the split spawned a child");
        let visible_by = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            match ProcessTable::snapshot().map(|table| table.agent_alive(child, "sleep")) {
                Some(Liveness::Matches) => break,
                _ if std::time::Instant::now() >= visible_by => {
                    panic!("the sleep stand-in never became visible to the real process table");
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(50)),
            }
        }
        for _ in 0..5 {
            assert!(
                scrape_tick(&tree, &engine).is_empty(),
                "a live stand-in agent is never released"
            );
        }
        assert!(claim_intact(&tree, sleeper));
    }

    #[cfg(unix)]
    fn split_pane_with_command(tree: &mut MuxTree, root: PaneId, command: &str) -> PaneId {
        use crate::mux::layout::SplitDirection;
        tree.split_pane(root, SplitDirection::Vertical, 0.5, Some(command))
            .expect("split spawns")
    }

    /// The pane's labelled state after one tick against `table`:
    /// (agent_state, agent_state_rule).
    fn tick_state(
        tree: &Arc<Mutex<MuxTree>>,
        pane_id: PaneId,
        table: Option<&ProcessTable>,
    ) -> (Option<String>, Option<String>) {
        scrape_tick_with(tree, &ScrapeEngine::load(None), table);
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        (
            metadata.get("agent_state").cloned(),
            metadata.get("agent_state_rule").cloned(),
        )
    }

    /// A table where the pane's shell runs `agent_argv` as its child.
    fn table_running(child: u32, agent_argv: &[&str]) -> ProcessTable {
        ProcessTable::with_fixed_argv(&[
            (child as i32, 1, argv(&["-bash"])),
            (child as i32 + 8000, child as i32, argv(agent_argv)),
        ])
    }

    /// The fixture pane's real child pid (the tick's detection and the
    /// fallback's liveness both walk from it).
    fn fixture_child(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId) -> u32 {
        tree.lock()
            .pane(pane_id)
            .expect("pane exists")
            .child_pid()
            .expect("spawned pane has a child")
    }

    /// A label the process sweep itself wrote goes once the process is
    /// gone for two ticks, so the pane is free again.
    #[test]
    #[cfg(unix)]
    fn a_scraped_label_is_released_after_its_process_is_gone() {
        let (tree, pane_id) = tree_with_pane();
        let child = fixture_child(&tree, pane_id);
        let engine = ScrapeEngine::load(None);
        let alive = table_running(child, &["codex"]);
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);
        let label = || {
            let guard = tree.lock();
            let metadata = guard.pane(pane_id).expect("pane exists").metadata();
            metadata.get("agent").cloned()
        };
        scrape_tick_with(&tree, &engine, Some(&alive));
        assert_eq!(label().as_deref(), Some("codex"));

        // One miss, then alive again: the count starts over.
        scrape_tick_with(&tree, &engine, Some(&dead));
        scrape_tick_with(&tree, &engine, Some(&alive));
        scrape_tick_with(&tree, &engine, Some(&dead));
        assert_eq!(label().as_deref(), Some("codex"), "one miss keeps it");

        let out = scrape_tick_with(&tree, &engine, Some(&dead));
        assert_eq!(label(), None);
        assert!(
            out.contains(&TmuxNotification::AgentReleased {
                pane_id: pane_id.to_string(),
                agent: "codex".to_string(),
            }),
            "{out:?}"
        );
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        for key in SCRAPE_KEYS {
            assert!(!metadata.contains_key(*key), "{key} left behind");
        }
    }

    /// An agent behind ssh, a wrapper, or not yet started never matches the
    /// table: its label stays.
    #[test]
    #[cfg(unix)]
    fn a_label_the_table_never_matched_stays() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "codex");
        let child = fixture_child(&tree, pane_id);
        let dead = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);
        for _ in 0..3 {
            scrape_tick_with(&tree, &ScrapeEngine::load(None), Some(&dead));
        }
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        assert_eq!(metadata.get("agent").map(String::as_str), Some("codex"));
    }

    /// A fresh pane nobody claimed (card 01a19ec3): the tick resolves the
    /// agent kind from its process tree and the codex set's idle_fallback
    /// lands the roster row, so a plain `new-session -- codex` is visible
    /// without hooks and without a first turn. The pane is a quiet `sleep`
    /// stand-in, not the shell fixture: a spawned shell can carry an OSC
    /// title (runner .bashrc), and any non-empty title matches codex's
    /// `osc_title_idle` rule (`\S`, priority 100), which outranks the
    /// fallback this test pins (measured on the ubuntu CI runner, run
    /// 41934128317).
    #[test]
    #[cfg(unix)]
    fn a_fresh_pane_running_codex_enrolls_through_the_tick_without_hooks() {
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        let session = tree.new_session("scrape", 80, 24).expect("session spawns");
        let root = tree
            .session(session)
            .expect("session exists")
            .windows
            .iter()
            .filter_map(|window| tree.window(*window))
            .flat_map(|window| window.panes())
            .next()
            .expect("a new session has a pane");
        let pane_id = split_pane_with_command(&mut tree, root, "sleep 300");
        let tree = Arc::new(Mutex::new(tree));
        let child = fixture_child(&tree, pane_id);
        let table = table_running(child, &["codex"]);
        let (state, rule) = tick_state(&tree, pane_id, Some(&table));
        assert_eq!(state.as_deref(), Some("idle"), "the fallback lands idle");
        assert_eq!(rule.as_deref(), Some(IDLE_FALLBACK_RULE));
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        assert_eq!(
            metadata.get("agent").map(String::as_str),
            Some("codex"),
            "the detection rides the same tick"
        );
    }

    /// A fresh pane running `agy` (the Antigravity CLI) enrolls from its
    /// process tree the same way codex does, landing on the idle fallback.
    #[test]
    #[cfg(unix)]
    fn a_fresh_pane_running_agy_enrolls_through_the_tick_without_hooks() {
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        let session = tree.new_session("scrape", 80, 24).expect("session spawns");
        let root = tree
            .session(session)
            .expect("session exists")
            .windows
            .iter()
            .filter_map(|window| tree.window(*window))
            .flat_map(|window| window.panes())
            .next()
            .expect("a new session has a pane");
        let pane_id = split_pane_with_command(&mut tree, root, "sleep 300");
        let tree = Arc::new(Mutex::new(tree));
        let child = fixture_child(&tree, pane_id);
        let table = table_running(child, &["agy"]);
        let (state, rule) = tick_state(&tree, pane_id, Some(&table));
        assert_eq!(state.as_deref(), Some("idle"), "the fallback lands idle");
        assert_eq!(rule.as_deref(), Some(IDLE_FALLBACK_RULE));
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        assert_eq!(metadata.get("agent").map(String::as_str), Some("agy"));
    }

    /// A fresh pane whose tree runs nothing known stays unclaimed — the
    /// detection probes only the bundled agent kinds.
    #[test]
    fn a_fresh_pane_running_nothing_known_stays_unenrolled() {
        let (tree, pane_id) = tree_with_pane();
        let child = fixture_child(&tree, pane_id);
        let table = table_running(child, &["vim"]);
        tick_state(&tree, pane_id, Some(&table));
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        assert!(metadata.get("agent").is_none(), "no kind, no claim");
        assert!(metadata.get("agent_state").is_none(), "no state");
    }

    /// An unprovable tree (a present-but-unreadable descendant) never
    /// claims a fresh pane — the Unknown verdict is no claim, the same
    /// no-guesses rule the liveness sweep runs under.
    #[test]
    fn an_unprovable_tree_never_claims_a_fresh_pane() {
        let (tree, pane_id) = tree_with_pane();
        let child = fixture_child(&tree, pane_id);
        let table = ProcessTable::with_fixed_argv(&[(child as i32, 1, None)]);
        tick_state(&tree, pane_id, Some(&table));
        let guard = tree.lock();
        let metadata = guard.pane(pane_id).expect("pane exists").metadata();
        assert!(metadata.get("agent").is_none(), "Unknown claims nothing");
    }

    #[test]
    #[cfg(unix)]
    fn idle_fallback_needs_the_agents_process_and_loses_to_a_rule() {
        let engine = ScrapeEngine::load(None);
        for agent in ["droid", "copilot", "cursor", "codex", "agy"] {
            assert!(engine.set_for(agent).unwrap().idle_fallback(), "{agent}");
        }
        for agent in ["claude", "grok", "muse"] {
            assert!(!engine.set_for(agent).unwrap().idle_fallback(), "{agent}");
        }

        // The quiet `sleep` stand-in, not the shell fixture: a spawned
        // shell can carry an OSC title, and a title match (osc_title_idle,
        // priority 100) would outrank the fallback tuple this test pins —
        // the exact CI-runner failure mode the codex test documents.
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        let session = tree.new_session("scrape", 80, 24).expect("session spawns");
        let root = tree
            .session(session)
            .expect("session exists")
            .windows
            .iter()
            .filter_map(|window| tree.window(*window))
            .flat_map(|window| window.panes())
            .next()
            .expect("a new session has a pane");
        let pane_id = split_pane_with_command(&mut tree, root, "sleep 300");
        let tree = Arc::new(Mutex::new(tree));
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "droid");
        let child = tree.lock().pane(pane_id).unwrap().child_pid().unwrap();
        let alive = table_running(child, &["node", "/opt/factory/bin/droid"]);
        let shell_only = ProcessTable::with_fixed_argv(&[(child as i32, 1, argv(&["-bash"]))]);

        // No table (Windows) and a table without droid prove nothing.
        assert_eq!(tick_state(&tree, pane_id, None), (None, None));
        assert_eq!(tick_state(&tree, pane_id, Some(&shell_only)), (None, None));

        // droid alive, no rule matching: idle under the fallback rule id.
        assert_eq!(
            tick_state(&tree, pane_id, Some(&alive)),
            (Some("idle".into()), Some(IDLE_FALLBACK_RULE.into()))
        );

        // A matching rule outranks the fallback. The leading newline puts
        // the spinner glyph at column 0 of its own row: the pane is a live
        // spawned shell, whose prompt lands asynchronously and would
        // otherwise share the row (and break the rule's `^\s*[⠀-⣿]`
        // anchor) on hosts whose shell prints before this feed runs.
        feed(
            &tree,
            pane_id,
            b"\r\n\xE2\xA0\x8B Thinking\xE2\x80\xA6 (esc to stop)\r\n",
        );
        assert_eq!(
            tick_state(&tree, pane_id, Some(&alive)),
            (Some("working".into()), Some("spinner_stop_working".into()))
        );

        // droid gone: the fallback stops and the guess is cleared.
        feed(&tree, pane_id, b"\x1b[2J\x1b[H");
        assert_eq!(tick_state(&tree, pane_id, Some(&shell_only)), (None, None));
    }

    #[test]
    fn idle_fallback_probes_the_set_id_under_an_alias_label() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "github-copilot");
        let child = tree.lock().pane(pane_id).unwrap().child_pid().unwrap();
        let alive = table_running(child, &["/usr/local/bin/copilot"]);
        assert_eq!(
            tick_state(&tree, pane_id, Some(&alive)).0.as_deref(),
            Some("idle")
        );
    }

    #[test]
    fn a_set_without_idle_fallback_stays_unknown_on_no_match() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock()
            .pane_mut(pane_id)
            .expect("pane exists")
            .set_metadata("agent", "claude");
        let child = tree.lock().pane(pane_id).unwrap().child_pid().unwrap();
        let alive = table_running(child, &["claude"]);
        assert_eq!(tick_state(&tree, pane_id, Some(&alive)), (None, None));
    }

    /// A SessionStart report carries identity only, and the roster lists
    /// only panes WITH state — so the session-report path now runs the
    /// tick's evaluate arm once before replying, making a resumed agent
    /// roster-visible on its resume hook alone.
    #[test]
    fn a_session_report_classifies_a_stateless_claim_immediately() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock().scrape_engine = Some(ScrapeEngine::load(None).into());

        // Claude's idle title matches the bundled `osc_title_idle` rule.
        feed(&tree, pane_id, b"\x1b]2;\xe2\x9c\xb3 resuming\x07");
        let report = format!(
            r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"source":"hook","agent_session_id":"resume-1"}}}}"#
        );
        let (reply, notification) = crate::mux::hooks::handle_report(&report, &tree);
        assert!(
            reply.contains(r#""result":"ok""#),
            "the session report is accepted: {reply}"
        );
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent").map(String::as_str),
            Some("claude"),
            "the claim is set"
        );
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("idle"),
            "the report's classify made the pane roster-visible"
        );
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("scrape"),
            "scrape provenance, never a fake hook state"
        );
        let TmuxNotification::AgentStateChanged { state, source, .. } =
            notification.expect("the classify broadcasts")
        else {
            panic!("expected an AgentStateChanged push");
        };
        assert_eq!(state, "idle");
        assert_eq!(source, "scrape");
    }

    /// A claim that already carries hook state is not re-classified by its
    /// own session reports: hook authority is never scraped.
    #[test]
    fn a_session_report_never_reclassifies_a_hook_stated_claim() {
        let (tree, pane_id) = tree_with_pane();
        tree.lock().scrape_engine = Some(ScrapeEngine::load(None).into());

        // The hook speaks first: a working state report, then the resume's
        // identity report. The state and its provenance survive untouched.
        crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":"t-1","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"claude","state":"working","seq":1000,"source":"par-mux:test"}}}}"#
            ),
            &tree,
        );
        crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":"t-2","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"source":"hook","agent_session_id":"resume-2"}}}}"#
            ),
            &tree,
        );

        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_state").map(String::as_str),
            Some("working"),
            "the hook state survives the identity report"
        );
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("hook"),
            "hook authority is never scraped"
        );
    }
}
