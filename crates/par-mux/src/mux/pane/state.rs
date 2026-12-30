//! Pane identity, title, and agent metadata and activity.

use super::MuxPane;
use crate::mux::ids::PaneId;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Current time as epoch ms — the clock the roster's activity/staleness
/// tokens share.
pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// A cached agent-env snapshot: the pairs plus the session identity
/// (`session_id`, else `session_path`) they were read under, so a pane
/// RELABELED to a different session never inherits the old session's env.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentEnvSnapshot {
    pub(crate) agent: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) session: Option<String>,
}

impl MuxPane {
    /// This pane's identifier.
    pub fn id(&self) -> PaneId {
        self.id
    }

    /// The user-set title (`select-pane -T`), when one is set.
    pub fn user_title(&self) -> Option<&str> {
        self.user_title.as_deref()
    }

    /// Set or clear the user title (empty string = clear). Returns whether
    /// the stored value changed, so the dispatcher can skip broadcasting a
    /// no-op `%pane-title-changed`.
    pub fn set_user_title(&mut self, title: &str) -> bool {
        let title = crate::mux::strip_controls(title);
        let new = if title.is_empty() {
            None
        } else {
            Some(title.to_string())
        };
        if self.user_title == new {
            false
        } else {
            self.user_title = new;
            true
        }
    }

    /// The pane's own border color (`select-pane -b`), as `#rrggbb`, when
    /// one is set.
    pub fn border_color(&self) -> Option<&str> {
        self.border_color.as_deref()
    }

    /// Set or clear the pane's border color. `color` is a validated
    /// `#rrggbb` (the command parser checked it) or empty to clear.
    /// Returns whether the stored value changed, so the dispatcher can
    /// skip broadcasting a no-op `%pane-border-color`.
    pub fn set_border_color(&mut self, color: &str) -> bool {
        let new = if color.is_empty() {
            None
        } else {
            Some(color.to_ascii_lowercase())
        };
        if self.border_color == new {
            false
        } else {
            self.border_color = new;
            true
        }
    }

    /// The title clients should display for this pane: the user title when
    /// one is set, else the pane terminal's current OSC 0/2 title (empty
    /// when the program set neither). Control characters are stripped:
    /// the OSC title is pane output, and this value reaches `par-mux -c`
    /// stdout and every client's chrome.
    pub fn effective_title(&self) -> String {
        match &self.user_title {
            Some(title) => title.clone(),
            None => crate::mux::strip_controls(self.session.terminal().read().title()).into_owned(),
        }
    }

    /// Read-only view of this pane's metadata (seam S2).
    pub fn metadata(&self) -> &HashMap<String, String> {
        &self.metadata
    }

    /// Record a metadata entry (seam S2).
    pub fn set_metadata(&mut self, key: &str, value: &str) {
        if key == "agent_state" {
            self.note_agent_state(Some(value));
        }
        self.metadata.insert(key.to_string(), value.to_string());
    }

    /// The pane's agent-env cache handle, shared into a persist capture so
    /// the off-lock half can refresh it (the save path holds only capture
    /// handles, not the tree — see `resolve_agent_env` in persist/save.rs).
    pub(crate) fn agent_env_capture_handle(&self) -> Arc<Mutex<Option<AgentEnvSnapshot>>> {
        Arc::clone(&self.agent_env)
    }

    /// The pane's cached agent-env snapshot, if one was captured or seeded
    /// by a restore.
    #[cfg(test)]
    pub(crate) fn agent_env_snapshot(&self) -> Option<AgentEnvSnapshot> {
        self.agent_env.lock().clone()
    }

    /// Cache `snapshot` as the pane's last-known agent env (the restore
    /// seed: what the state file carried becomes the next save's fallback).
    pub(crate) fn set_agent_env_snapshot(&self, snapshot: AgentEnvSnapshot) {
        *self.agent_env.lock() = Some(snapshot);
    }

    /// Bump [`Self::agent_activity`] when the stored state is about to
    /// change into `working` or `blocked`.
    fn note_agent_state(&mut self, next: Option<&str>) {
        let prior = self.metadata.get("agent_state").map(String::as_str);
        if prior != next && matches!(next, Some("working" | "blocked")) {
            self.agent_activity = self.agent_activity.wrapping_add(1);
        }
    }

    /// Remove metadata entries (seam S2). The scrape tier's honesty rule:
    /// a pattern that stops matching must clear its earlier guess rather
    /// than leave a stale state on the pane.
    pub fn clear_metadata(&mut self, keys: &[&str]) {
        for key in keys {
            self.metadata.remove(*key);
        }
    }

    /// The pane's agent claim, typed ([`crate::mux::hooks::AgentClaim`],
    /// ARC-113c) — or `None` when no hook or factory has claimed this pane.
    pub(crate) fn agent_claim(&self) -> Option<crate::mux::hooks::AgentClaim> {
        crate::mux::hooks::AgentClaim::from_metadata(&self.metadata)
    }

    /// Replace the pane's whole agent claim: every field renders to its
    /// stringly key and every cleared field's key is removed, so a stale
    /// value cannot survive a write that did not carry it.
    pub(crate) fn set_agent_claim(&mut self, claim: &crate::mux::hooks::AgentClaim) {
        self.note_agent_state(claim.state.as_deref());
        claim.write_to_metadata(&mut self.metadata);
    }

    /// Drop the kept resume identity once the process table shows its
    /// agent, or the pane's claimed one, running here.
    pub(crate) fn settle_kept_resume(&self, table: &crate::mux::foreground::ProcessTable) {
        let Some(child) = self.child_pid() else {
            return;
        };
        let mut kept = self.kept_resume.lock();
        let Some(agent) = kept.as_ref().map(|kept| kept.session.agent.clone()) else {
            return;
        };
        let claimed = self.metadata.get("agent").map(String::as_str);
        if [Some(agent.as_str()), claimed]
            .into_iter()
            .flatten()
            .any(|agent| {
                table.agent_alive(child, agent) == crate::mux::foreground::Liveness::Matches
            })
        {
            *kept = None;
        }
    }

    /// The agent released its claim: drop the kept identity unless the
    /// release is another agent's or another session's.
    pub(crate) fn release_kept_resume(&self, agent: &str, session_id: Option<&str>) {
        let mut kept = self.kept_resume.lock();
        let released = kept.as_ref().is_some_and(|kept| {
            kept.session.agent == agent
                && match (session_id, kept.session.session_id.as_deref()) {
                    (Some(proof), Some(claimed)) => proof == claimed,
                    _ => true,
                }
        });
        if released {
            *kept = None;
        }
    }

    /// The last accepted hook report's epoch ms (0 = none). Written by every
    /// accepted state, session, and telemetry report; read by the roster's
    /// `last_report_at` and `last_activity_at` tokens.
    pub(crate) fn last_report_at(&self) -> u64 {
        self.last_report_at
    }

    /// Stamp the pane as hook-reported NOW — the accepted state, session,
    /// and telemetry report paths all call this after their claim write.
    pub(crate) fn note_report_now(&mut self) {
        // An agent that reports is up: the claim is its own from here.
        *self.kept_resume.lock() = None;
        self.last_report_at = now_epoch_ms();
    }

    /// Overwrite the report stamp — the tests' way to fake an old report
    /// without waiting five minutes.
    #[cfg(all(test, unix))]
    pub(crate) fn set_last_report_at_for_test(&mut self, at_ms: u64) {
        self.last_report_at = at_ms;
    }

    /// The epoch ms of the last client-sent input written to this pane's
    /// PTY (0 = none). pane-info's and the roster's `last_input_at` tokens
    /// read it.
    pub(crate) fn last_client_input_at(&self) -> u64 {
        self.last_client_input_at
    }

    /// Stamp the pane as client-input-received NOW — the `send-keys` and
    /// `paste-buffer` handlers call this after a successful PTY write.
    pub(crate) fn note_client_input_now(&mut self) {
        self.last_client_input_at = now_epoch_ms();
    }

    /// The epoch ms the pane last had a viewer (0 = never). pane-info's
    /// `last_viewed_at` token reads it.
    pub(crate) fn last_viewed_at(&self) -> u64 {
        self.last_viewed_at
    }

    /// Stamp the pane as viewed NOW — the per-dispatch viewed pass
    /// ([`crate::mux::hooks::mark_viewed_done_seen`]) refreshes every
    /// currently-viewed pane.
    pub(crate) fn note_viewed_now(&mut self) {
        self.last_viewed_at = now_epoch_ms();
    }

    /// The pane's last activity, epoch ms (0 = none observed): the latest
    /// of the last processed PTY output read, the last accepted hook
    /// report, and the last progress the agent showed without either (its
    /// transcript growing, its process tree burning CPU). The roster's
    /// `last_activity_at` token and the `stalled` derivation both read this.
    pub(crate) fn last_activity_at(&self) -> u64 {
        self.last_report_at
            .max(self.session.last_output_epoch_ms())
            .max(self.progress.last_progress_at)
    }

    /// Fold one progress tick's sample for this pane in
    /// ([`crate::mux::progress`]).
    pub(crate) fn apply_progress(
        &mut self,
        sample: crate::mux::progress::ProgressSample,
        now_ms: u64,
    ) {
        self.progress.observe(sample, now_ms);
    }

    /// Overwrite the progress stamp — the tests' way to fake old progress
    /// without waiting five minutes.
    #[cfg(all(test, unix))]
    pub(crate) fn set_last_progress_at_for_test(&mut self, at_ms: u64) {
        self.progress.last_progress_at = at_ms;
    }

    /// Mutate the pane's existing agent claim in place. No-op on an
    /// unclaimed pane — every caller runs behind an `agent`-label guard
    /// (a claim exists wherever the claim is edited).
    pub(crate) fn update_agent_claim<R>(
        &mut self,
        f: impl FnOnce(&mut crate::mux::hooks::AgentClaim) -> R,
    ) -> Option<R> {
        let mut claim = self.agent_claim()?;
        let result = f(&mut claim);
        self.set_agent_claim(&claim);
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::pane::{PaneFactory, ShellPaneFactory, SpawnContext};

    #[test]
    fn metadata_starts_empty_and_accepts_entries() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(3), 80, 24, None, &SpawnContext::default())
            .unwrap();
        assert!(
            pane.metadata().is_empty(),
            "metadata starts empty (seam S2)"
        );
        pane.set_metadata("agent", "claude");
        assert_eq!(
            pane.metadata().get("agent").map(String::as_str),
            Some("claude")
        );
    }

    /// ARC-113c: the typed claim renders to exactly the stringly keys the
    /// roster and the save format read — including the agent_seq rename and
    /// the compact JSON argv — and parses back losslessly.
    #[test]
    fn agent_claim_round_trips_through_the_stringly_map() {
        use crate::mux::hooks::{AgentClaim, AGENT_CLAIM_KEYS};

        let full = AgentClaim {
            agent: "pi".to_string(),
            state: Some("blocked".to_string()),
            state_source: Some("hook".to_string()),
            message: Some("need approval".to_string()),
            source: Some("par-mux:pi".to_string()),
            seq: Some(1000),
            session_id: Some("s-1".to_string()),
            session_path: Some("/tmp/pi-session.jsonl".to_string()),
            session_start_source: Some("startup".to_string()),
            resume_argv: Some(vec!["pi".to_string(), "--session".to_string()]),
            agent_pid: Some(4242),
            superseded: true,
            liveness_misses: Some(2),
            liveness_misses_agent: Some("pi".to_string()),
        };
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(30), 80, 24, None, &SpawnContext::default())
            .unwrap();
        pane.set_agent_claim(&full);

        // The wire-and-disk shape: the claim's stringly rendering is the
        // legacy metadata spelling, byte for byte.
        assert_eq!(pane.metadata().len(), AGENT_CLAIM_KEYS.len());
        for key in AGENT_CLAIM_KEYS {
            assert!(
                pane.metadata().contains_key(*key),
                "full claim write must spell {key}"
            );
        }
        assert_eq!(
            pane.metadata().get("agent_seq").map(String::as_str),
            Some("1000"),
            "seq renders under the legacy agent_seq key"
        );
        assert_eq!(
            pane.metadata().get("agent_resume_argv").map(String::as_str),
            Some(r#"["pi","--session"]"#),
            "argv renders as the compact JSON string the report path stores"
        );
        assert_eq!(pane.agent_claim().as_ref(), Some(&full));

        // A cleared field's key is REMOVED, not empty-stringed.
        let mut cleared = full.clone();
        cleared.state = None;
        cleared.message = None;
        cleared.liveness_misses = None;
        pane.set_agent_claim(&cleared);
        assert!(!pane.metadata().contains_key("agent_state"));
        assert!(!pane.metadata().contains_key("agent_message"));
        assert!(!pane.metadata().contains_key("agent_liveness_misses"));
        assert_eq!(
            pane.metadata()
                .get("agent_state_source")
                .map(String::as_str),
            Some("hook"),
            "untouched fields survive the whole-claim write"
        );
    }

    /// The typed view is lenient by design: a pane whose claim carries a
    /// corrupt counter or argv reads those fields as absent instead of
    /// failing the whole claim.
    #[test]
    fn unparseable_numeric_and_argv_values_read_as_absent() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(31), 80, 24, None, &SpawnContext::default())
            .unwrap();
        pane.set_metadata("agent", "omp");
        pane.set_metadata("agent_seq", "not-a-number");
        pane.set_metadata("agent_liveness_misses", "99999");
        pane.set_metadata("agent_resume_argv", "[not json");
        let claim = pane.agent_claim().expect("the agent label is present");
        assert_eq!(claim.agent, "omp");
        assert_eq!(claim.seq, None);
        assert_eq!(claim.liveness_misses, None, "99999 overflows u8");
        assert_eq!(claim.resume_argv, None);
    }

    /// The serde form is the migration representation for a future
    /// claim-shaped block in the state file: agent_seq's rename is spelled
    /// once, on the field, and absent Options are skipped.
    #[test]
    fn agent_claim_serializes_to_the_migration_representation() {
        use crate::mux::hooks::AgentClaim;

        let minimal = AgentClaim {
            agent: "claude".to_string(),
            ..AgentClaim::default()
        };
        let json = serde_json::to_value(&minimal).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"agent": "claude"}),
            "absent fields are skipped so the representation stays stable"
        );

        let with_seq = AgentClaim {
            seq: Some(7),
            ..minimal
        };
        let json = serde_json::to_value(&with_seq).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"agent": "claude", "agent_seq": 7}),
            "seq travels under its legacy key name"
        );
    }

    /// Drive the pane terminal's OSC title directly (the same bytes the
    /// pane's program would emit) so the precedence tests do not depend on
    /// PTY scheduling.
    fn set_osc_title(pane: &MuxPane, title: &str) {
        pane.terminal()
            .write()
            .process(format!("\x1b]2;{title}\x07").as_bytes());
    }

    #[test]
    fn without_a_user_title_the_osc_title_is_reported() {
        let factory = ShellPaneFactory::default();
        let pane = factory
            .create_pane(PaneId(7), 80, 24, None, &SpawnContext::default())
            .unwrap();
        set_osc_title(&pane, "prog title");
        assert_eq!(pane.effective_title(), "prog title");
        assert!(
            pane.user_title().is_none(),
            "an OSC title is not a user title"
        );
    }

    #[test]
    fn a_user_title_survives_a_later_osc_title() {
        // The documented divergence from tmux: -T is sticky; the program
        // cannot overwrite it.
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(8), 80, 24, None, &SpawnContext::default())
            .unwrap();
        assert!(pane.set_user_title("user title"));
        set_osc_title(&pane, "later prog title");
        assert_eq!(pane.effective_title(), "user title");

        // And clearing the user title falls back to the OSC title again.
        assert!(pane.set_user_title(""));
        assert_eq!(pane.effective_title(), "later prog title");
        assert!(pane.user_title().is_none());
    }

    /// SEC-209: a user title carrying an OSC 52 clipboard write is stored
    /// with no ESC or BEL, so echoing it cannot reach a viewer's terminal.
    #[test]
    fn user_title_strips_control_characters() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(10), 80, 24, None, &SpawnContext::default())
            .unwrap();
        assert!(pane.set_user_title("A\x1b]52;c;aGk=\x07B"));
        let title = pane.user_title().expect("set");
        assert!(!title.contains('\x1b') && !title.contains('\x07'));
        assert_eq!(title, "A]52;c;aGk=B");
        // A title of only control characters clears, like an empty one.
        assert!(pane.set_user_title("\x1b\x07"));
        assert!(pane.user_title().is_none());
    }

    /// SEC-209: the OSC 0/2 title is pane output; `effective_title` (the
    /// `pane-title` reply `par-mux -c` prints and every client's chrome
    /// reads) strips its control characters.
    #[test]
    fn effective_title_strips_control_characters_from_the_osc_title() {
        let factory = ShellPaneFactory::default();
        let pane = factory
            .create_pane(PaneId(11), 80, 24, None, &SpawnContext::default())
            .unwrap();
        pane.terminal()
            .write()
            .set_title("p\x1b]52;c;aGk=\x07\u{9b}\x7fq".to_string());
        assert_eq!(pane.effective_title(), "p]52;c;aGk=q");
    }

    #[test]
    fn strip_controls_borrows_clean_input() {
        assert!(matches!(
            crate::mux::strip_controls("plain"),
            std::borrow::Cow::Borrowed("plain")
        ));
        assert_eq!(crate::mux::strip_controls("a\u{85}b\u{9c}"), "ab");
    }

    #[test]
    fn setting_the_same_title_twice_reports_no_change() {
        let factory = ShellPaneFactory::default();
        let mut pane = factory
            .create_pane(PaneId(9), 80, 24, None, &SpawnContext::default())
            .unwrap();
        assert!(pane.set_user_title("same"));
        assert!(
            !pane.set_user_title("same"),
            "an identical title is not a change"
        );
        assert!(pane.set_user_title(""), "clearing a set title is a change");
        assert!(
            !pane.set_user_title(""),
            "clearing an already-clear pane is not a change"
        );
    }
}
