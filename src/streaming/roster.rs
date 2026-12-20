//! Parser for the par-mux `list-agents` roster output.

use super::protocol::AgentEntry;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::collections::BTreeMap;

/// Parses `list-agents` output into roster entries sorted by pane id.
///
/// Each line is `%N agent state hook|scrape|self [key=value ...]`. Lines without four
/// well-formed positional tokens are skipped. Only `reason=` (padded base64) is
/// consumed; an undecodable reason becomes empty and unknown keys are ignored.
pub fn parse_agents_output(raw: &str) -> Vec<AgentEntry> {
    let mut entries: Vec<AgentEntry> = raw.lines().filter_map(parse_line).collect();
    entries.sort_by_key(|e| e.pane_id);
    entries
}

/// Strip control characters from text relayed to viewers (ST-031): the
/// daemon validates agent labels, states and message length, but a blocked
/// reason may still carry OSC 52 (clipboard write/query), OSC 0 (title) or
/// CSI bytes, which execute in a viewer that prints roster rows into a
/// terminal. Defence in depth beside the daemon-side validation; the same
/// rule the tree watcher applies to names (ST-013).
fn sanitize_relayed(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// A roster change derived from a single par-mux control notification.
// AgentEntry's v0.72 activity/presence stats widened the size gap the lint
// measures; the delta lives for the length of one cache merge, so boxing
// would buy nothing.
//
// Static size (measured with `size_of`, 64-bit, 2026-11-22): `RosterDelta` is
// 224 bytes, the same as `AgentEntry` (`Upsert`'s payload), so the enum adds no
// tag overhead (`Release` is a bare `u32`, 4 bytes, and the tag rides a niche).
// Every `Release` still moves 224 bytes. Whether boxing `Upsert` pays is a
// measurement question at production roster scale, not settled here.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum RosterDelta {
    /// Insert or replace an agent entry.
    Upsert(AgentEntry),
    /// Remove the agent entry for the given pane.
    Release {
        /// Pane whose agent entry is removed.
        pane_id: u32,
    },
}

/// Translates one control-mode notification line into a roster delta.
///
/// Returns `None` for every notification that does not affect the roster.
pub fn translate_notification(line: &str) -> Option<RosterDelta> {
    let (verb, rest) = line.trim_start().split_once(char::is_whitespace)?;
    match verb {
        "%agent-state-changed" => parse_state_changed(rest).map(RosterDelta::Upsert),
        "%agent-released" | "%pane-exited" => {
            let pane_id = rest
                .split_whitespace()
                .next()?
                .trim_start_matches('%')
                .parse::<u32>()
                .ok()?;
            Some(RosterDelta::Release { pane_id })
        }
        _ => None,
    }
}

/// Parses the notification body `<pane_id> <agent> <state>[ key=value ...]`.
///
/// The source rides as an optional `source=` tail token (`hook`, `scrape`,
/// or the control verb's `self`) and is absent when the daemon has no
/// provenance. The blocked reason rides `msg=` as the standard padded
/// base64 of the whitespace-collapsed text when the claim holds one; a
/// notification without it means the reason is cleared or absent — the
/// same set-or-cleared state the roster row's `reason=` token mirrors.
fn parse_state_changed(rest: &str) -> Option<AgentEntry> {
    let mut tokens = rest.split_whitespace();
    let pane_id = tokens.next()?.trim_start_matches('%').parse::<u32>().ok()?;
    let agent = tokens.next()?;
    let state = tokens.next()?;
    let mut source = "";
    let mut workspace = "";
    let mut reason = String::new();
    for token in tokens {
        if let Some((key, value)) = token.split_once('=') {
            match key {
                "source" => {
                    if value != "hook" && value != "scrape" && value != "self" {
                        return None;
                    }
                    source = value;
                }
                "ws" => workspace = value,
                "msg" => {
                    reason = STANDARD
                        .decode(value)
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                }
                _ => {}
            }
        }
    }
    Some(AgentEntry {
        pane_id,
        agent: sanitize_relayed(agent),
        state: sanitize_relayed(state),
        source: sanitize_relayed(source),
        reason: sanitize_relayed(&reason),
        workspace: sanitize_relayed(workspace),
        ..Default::default()
    })
}

fn parse_line(line: &str) -> Option<AgentEntry> {
    let mut tokens = line.split_whitespace();
    let pane_id = tokens.next()?.trim_start_matches('%').parse::<u32>().ok()?;
    let agent = tokens.next()?;
    let state = tokens.next()?;
    let source = tokens.next()?;
    if source != "hook" && source != "scrape" && source != "self" {
        return None;
    }
    let mut reason = String::new();
    let mut workspace = "";
    let mut project = String::new();
    let mut last_activity_at = 0u64;
    let mut last_report_at = 0u64;
    let mut last_input_at = 0u64;
    let mut viewer_count = 0u32;
    let mut last_viewed_at = 0u64;
    let mut cpu_ms = 0u64;
    let mut stalled = false;
    for token in tokens {
        if let Some((key, value)) = token.split_once('=') {
            match key {
                "reason" => {
                    reason = STANDARD
                        .decode(value)
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok())
                        .unwrap_or_default();
                }
                "ws" => workspace = value,
                "host_telemetry" => {
                    project = project_from_host_telemetry(value);
                }
                "last_activity_at" => last_activity_at = value.parse().unwrap_or(0),
                "last_report_at" => last_report_at = value.parse().unwrap_or(0),
                "last_input_at" => last_input_at = value.parse().unwrap_or(0),
                "viewer_count" => viewer_count = value.parse().unwrap_or(0),
                "last_viewed_at" => last_viewed_at = value.parse().unwrap_or(0),
                "cpu_ms" => cpu_ms = value.parse().unwrap_or(0),
                "stalled" => stalled = value == "1",
                _ => {}
            }
        }
    }
    Some(AgentEntry {
        pane_id,
        agent: sanitize_relayed(agent),
        state: sanitize_relayed(state),
        source: sanitize_relayed(source),
        reason: sanitize_relayed(&reason),
        workspace: sanitize_relayed(workspace),
        project: sanitize_relayed(&project),
        last_activity_at,
        last_report_at,
        last_input_at,
        viewer_count,
        last_viewed_at,
        cpu_ms,
        stalled,
        ..Default::default()
    })
}

/// The probe-attributed project a row's `host_telemetry=` token carries:
/// padded base64 JSON, `{"project":{"sampled_at_unix_ms":N,"value":...}}`.
/// Any malformed or project-less payload leaves the field empty — absent
/// beats guessed.
fn project_from_host_telemetry(raw: &str) -> String {
    STANDARD
        .decode(raw)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| {
            value
                .get("project")
                .and_then(|project| project.get("value"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// Parses `list-panes -F '#{pane_id} #{pane_title}'` output into a
/// pane-id → title map. Rows whose first token is not a well-formed pane
/// id are skipped; a later duplicate row wins.
// Only the mux-gated roster_watcher consumes this outside tests, so the
// streaming-only clippy gate sees it as dead unless the allow rides along.
#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub fn parse_titles_output(raw: &str) -> BTreeMap<u32, String> {
    raw.lines()
        .filter_map(|line| {
            let (id, title) = line.split_once(' ')?;
            Some((
                id.trim_start_matches('%').parse::<u32>().ok()?,
                title.to_owned(),
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_positional_and_keyvalue_fields() {
        let raw = "12 claude-code working hook\n\
                   15 claude-code blocked scrape reason=SGVsbG8=\n\
                   3 zed idle hook\n";
        let got = parse_agents_output(raw);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].pane_id, 3); // pane-id ascending
        assert_eq!(got[0].agent, "zed");
        assert_eq!(got[0].state, "idle");
        assert_eq!(got[0].source, "hook");
        assert_eq!(got[1].pane_id, 12);
        assert_eq!(got[1].reason, "");
        assert_eq!(got[2].pane_id, 15);
        assert_eq!(got[2].reason, "Hello"); // base64-decoded
    }

    /// ST-031: control characters (OSC 52, OSC 0, CSI) in a blocked
    /// reason are stripped before the entry reaches a viewer.
    #[test]
    fn hostile_reason_controls_are_stripped() {
        use base64::Engine as _;
        let hostile = "\u{1b}]52;c;QUJD\u{7} \u{1b}]0;pwned\u{7} \u{1b}[31mRED";
        let line = format!(
            "7 claude blocked hook reason={}",
            base64::engine::general_purpose::STANDARD.encode(hostile)
        );
        let got = parse_agents_output(&line);
        let reason = &got[0].reason;
        assert!(
            !reason.chars().any(char::is_control),
            "no control character may reach the viewer: {reason:?}"
        );
    }

    #[test]
    fn ws_tokens_fill_the_workspace_field() {
        // list-agents row: the ws= extra rides beside the reason token.
        let got = parse_agents_output(
            "12 claude working hook ws=+0\n\
             15 kimi blocked scrape reason=SGVsbG8= ws=+2\n",
        );
        assert_eq!(got[0].workspace, "+0");
        assert_eq!(got[1].workspace, "+2");
        assert_eq!(got[1].reason, "Hello", "the reason token still decodes");
        // Notification path: %agent-state-changed carries source= and ws=.
        let delta =
            translate_notification("%agent-state-changed %7 claude blocked source=hook ws=+1")
                .expect("a roster delta");
        match delta {
            RosterDelta::Upsert(entry) => assert_eq!(entry.workspace, "+1"),
            RosterDelta::Release { .. } => panic!("expected an upsert"),
        }
        // Absent ws stays empty, never guessed.
        let got = parse_agents_output("12 claude working hook\n");
        assert_eq!(got[0].workspace, "");
    }

    /// The v0.72 activity/presence tokens parse into the entry additively —
    /// the streamer frame carries what the mux CLI serves (pardeck card
    /// 01a18d2825be73b3bb07e89898e6816f).
    #[test]
    fn presence_tokens_fill_the_activity_and_presence_fields() {
        let got = parse_agents_output(
            "12 claude working hook last_activity_at=1700000000000 last_report_at=1700000000500 \
             last_input_at=1700000001000 viewer_count=2 last_viewed_at=1700000002000 cpu_ms=42000 stalled=1\n\
             15 kimi idle scrape stalled=0\n\
             16 zed working hook stalled=yes\n",
        );
        let e = &got[0];
        assert_eq!(e.last_activity_at, 1_700_000_000_000);
        assert_eq!(e.last_report_at, 1_700_000_000_500);
        assert_eq!(e.last_input_at, 1_700_000_001_000);
        assert_eq!(e.viewer_count, 2);
        assert_eq!(e.last_viewed_at, 1_700_000_002_000);
        assert_eq!(e.cpu_ms, 42_000);
        assert!(e.stalled);
        // Absent tokens stay zero/false; stalled=0 parses false.
        let idle = &got[1];
        assert_eq!(idle.last_activity_at, 0);
        assert!(!idle.stalled);
        // A non-numeric value is ignored, never guessed.
        let zed = &got[2];
        assert!(!zed.stalled, "stalled=yes does not parse as true");
        assert_eq!(zed.last_input_at, 0);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let raw = "not-a-number claude working hook\n\
                   12 claude\n\
                   12 claude working\n\
                   12 claude working reason=SGVsbG8=\n\
                   \n\
                   12 claude working hook\n";
        let got = parse_agents_output(raw);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].pane_id, 12);
    }

    #[test]
    fn bad_base64_reason_drops_reason_not_the_row() {
        let raw = "12 claude blocked hook reason=!!!not-base64!!!\n";
        let got = parse_agents_output(raw);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].reason, ""); // undecodable reason → empty, row kept
    }

    #[test]
    fn unknown_keyvalue_tokens_are_ignored() {
        let raw = "12 claude working hook host_telemetry=e30= telemetry=e30=\n";
        let got = parse_agents_output(raw);
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn host_telemetry_token_attributes_the_project() {
        // {"project":{"sampled_at_unix_ms":1,"value":"pardeck"}} in padded
        // base64.
        let got = parse_agents_output(
            "3 zed idle hook host_telemetry=eyJwcm9qZWN0Ijp7InNhbXBsZWRfYXRfdW5peF9tcyI6MSwidmFsdWUiOiJwYXJkZWNrIn19\n",
        );
        assert_eq!(got[0].project, "pardeck");
        // A payload without a project key stays empty — absent beats
        // guessed.
        let got = parse_agents_output("3 zed idle hook host_telemetry=e30=\n");
        assert_eq!(got[0].project, "");
        // A malformed payload never fails the row.
        let got = parse_agents_output("3 zed idle hook host_telemetry=!!!\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].project, "");
    }

    #[test]
    fn parse_titles_output_maps_pane_ids_to_titles() {
        let titles =
            parse_titles_output("%15 build: par-term\n%3 zed — the idle pane\n\nnot-a-pane\n");
        assert_eq!(titles.get(&15).map(String::as_str), Some("build: par-term"));
        assert_eq!(
            titles.get(&3).map(String::as_str),
            Some("zed — the idle pane")
        );
        assert_eq!(titles.len(), 2);
    }

    #[test]
    fn state_changed_line_upserts_with_source() {
        let line = "%agent-state-changed %12 claude-code blocked source=hook";
        match translate_notification(line) {
            Some(RosterDelta::Upsert(e)) => {
                assert_eq!(e.pane_id, 12);
                assert_eq!(e.agent, "claude-code");
                assert_eq!(e.state, "blocked");
                assert_eq!(e.source, "hook");
                assert_eq!(e.reason, "");
            }
            other => panic!("expected upsert, got {other:?}"),
        }
    }

    #[test]
    fn state_changed_line_without_source_has_empty_source() {
        match translate_notification("%agent-state-changed %12 claude-code working") {
            Some(RosterDelta::Upsert(e)) => {
                assert_eq!(e.state, "working");
                assert_eq!(e.source, "");
            }
            other => panic!("expected upsert, got {other:?}"),
        }
    }

    #[test]
    fn state_changed_with_bogus_source_or_short_is_none() {
        assert!(
            translate_notification("%agent-state-changed %12 claude blocked source=bogus")
                .is_none()
        );
        assert!(translate_notification("%agent-state-changed %12 claude").is_none());
    }

    /// The control verb's `report-state` claim (`source=self`) rides the
    /// same delta path as a hook claim, and its blocked reason rides the
    /// `msg=` base64 token (the mux-xr report-state fault: the delta used
    /// to be dropped wholesale, taking the reason with it).
    #[test]
    fn self_source_delta_upserts_and_carries_the_msg_reason() {
        let line = "%agent-state-changed %0 claude blocked source=self msg=YXBwcm92ZQ==";
        match translate_notification(line) {
            Some(RosterDelta::Upsert(e)) => {
                assert_eq!(e.pane_id, 0);
                assert_eq!(e.agent, "claude");
                assert_eq!(e.state, "blocked");
                assert_eq!(e.source, "self");
                assert_eq!(e.reason, "approve");
            }
            other => panic!("expected upsert, got {other:?}"),
        }
    }

    /// A `report-state` without `-m` (and every state push of an
    /// agent with no reason) emits no `msg=` token: the reason reads
    /// empty, which is the set-or-cleared state the daemon holds.
    #[test]
    fn self_source_delta_without_msg_has_empty_reason() {
        match translate_notification("%agent-state-changed %0 claude working source=self") {
            Some(RosterDelta::Upsert(e)) => {
                assert_eq!(e.state, "working");
                assert_eq!(e.source, "self");
                assert_eq!(e.reason, "");
            }
            other => panic!("expected upsert, got {other:?}"),
        }
    }

    /// The full-fetch path carries `self` rows too: a report-state claim
    /// made before the watcher's first connect rides `list-agents` into
    /// the snapshot instead of being dropped as an unknown source.
    #[test]
    fn self_source_rows_parse_from_list_agents() {
        let got = parse_agents_output("0 claude blocked self reason=SGVsbG8= ws=+1\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].source, "self");
        assert_eq!(got[0].reason, "Hello");
        assert_eq!(got[0].workspace, "+1");
    }

    #[test]
    fn released_and_exited_lines_release() {
        assert!(matches!(
            translate_notification("%agent-released %12 claude-code"),
            Some(RosterDelta::Release { pane_id: 12 })
        ));
        assert!(matches!(
            translate_notification("%pane-exited %12 0"),
            Some(RosterDelta::Release { pane_id: 12 })
        ));
    }

    #[test]
    fn non_agent_notifications_are_none() {
        assert!(translate_notification("%output %12 AbCd").is_none());
        assert!(translate_notification("%layout-change ...").is_none());
        assert!(translate_notification("%begin 1 1 1").is_none());
    }
}
