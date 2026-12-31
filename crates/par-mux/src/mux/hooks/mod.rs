//! Hook reports: the agent layer's second grammar on the control socket.
//!
//! herdr's integration scripts (measured: `kimi/herdr-agent-state.sh`) open
//! the control socket, send ONE JSON line — `{"id":…,"method":…,
//! "params":{…}}` — read one reply, and close. par-mux accepts herdr's two
//! methods verbatim (`pane.report_agent`, `pane.report_agent_session`) so
//! those scripts port with an env-var rename (`HERDR_*` → `PAR_MUX_*`), plus
//! `pane.report_agent_telemetry` (display-only telemetry) and
//! `pane.release_agent` (claim teardown); the server's client loop routes
//! every line
//! [`parse_line`](crate::mux::command::parse_line) classifies as a hook
//! report here, and anything else remains a tmux control command.
//!
//! Authorization is the socket's own `0600` owner-only boundary: a hook
//! claiming another pane's id is same-user by construction, the same trust
//! model tmux control mode has (a recorded Phase 5 decision, not an
//! omission). Reports are answered with one JSON line on the same
//! connection; hook connections never join the broadcast set.
//!
//! Accepted reports write agent state into [`crate::mux::pane::MuxPane`'s
//! metadata] (seam S2) and broadcast `%agent-state-changed` (seam S3) —
//! except out-of-order reports, which herdr's monotonic-`seq` rule drops
//! with no write and no broadcast.

mod release;
mod report;
mod seen;
mod telemetry;
#[cfg(test)]
mod tests;

pub(crate) use seen::{derive_state, mark_viewed_done_seen, pane_in_view};
pub(crate) use telemetry::{fresh_telemetry_b64, StoredTelemetry, TELEMETRY_FRESHNESS_MS};

use release::handle_release_report;
use report::{handle_session_report, handle_session_report_cwd, handle_state_report};
use telemetry::handle_telemetry_report;

use crate::mux::foreground::ProcessTable;
use crate::mux::ids::PaneId;
use crate::mux::json_strict::StrictJsonError;
use crate::mux::pane::MuxPane;
use crate::mux::tree::MuxTree;
use par_term_emu_core::tmux_control::TmuxNotification;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

/// Dispatch one hook-report line.
///
/// Returns the JSON reply for the reporting connection and, when the report
/// was accepted AND carries a state worth announcing, the notification to
/// broadcast to control clients. The caller writes the reply directly and
/// owns the broadcast, so this function takes no client set and holds no
/// locks of its own — the tree lock is taken once, inside, and released
/// before the notification leaves.
pub fn handle_report(line: &str, tree: &Arc<Mutex<MuxTree>>) -> (String, Option<TmuxNotification>) {
    match parse_envelope(line) {
        Ok((id, report)) => dispatch_report(id, &report, tree, &ProcessTable::snapshot),
        Err(reply) => (reply, None),
    }
}

/// Where a report reads the process table: [`ProcessTable::snapshot`], or a
/// test's fixed one. Called off the tree lock.
type Snapshot = dyn Fn() -> Option<ProcessTable>;

/// [`handle_report`] with the process table injected.
#[cfg(test)]
fn handle_report_with(
    line: &str,
    tree: &Arc<Mutex<MuxTree>>,
    snapshot: &Snapshot,
) -> (String, Option<TmuxNotification>) {
    match parse_envelope(line) {
        Ok((id, report)) => dispatch_report(id, &report, tree, snapshot),
        Err(reply) => (reply, None),
    }
}

/// The request id as the sender wrote it: the raw JSON text of a string,
/// integer, or `null`, echoed byte-identical (a `serde_json::Value` would
/// turn an integer past `u64` into a float).
type ReplyId = Option<Box<serde_json::value::RawValue>>;

/// Parse a hook line into its echoed id and JSON body, or the finished
/// error reply. A line that is not JSON has no id to echo, and an id that
/// is not a string, integer, or `null` is refused without being echoed.
fn parse_envelope(line: &str) -> Result<(ReplyId, serde_json::Value), String> {
    let report: serde_json::Value = match crate::mux::json_strict::parse_value(line) {
        Ok(value) => value,
        Err(StrictJsonError::DuplicateKey(key)) => {
            // IMP-002: last-key-wins is a parser-differential surface — a
            // duplicated pane_id must not let the door and the dispatcher
            // bind different values. Nothing here can be echoed: the id
            // itself may be the duplicated key.
            let reply = error_reply(None, &format!("duplicate key: {key}"));
            log_report_outcome("?", "duplicate-key", &reply);
            return Err(reply);
        }
        Err(StrictJsonError::Syntax(err)) => {
            let reply = error_reply(None, &format!("invalid JSON: {err}"));
            log_report_outcome("?", "invalid-json", &reply);
            return Err(reply);
        }
    };
    // Through a raw map: an `Option<RawValue>` field would read `null` as
    // absent and drop it from the echo.
    let id = serde_json::from_str::<
        std::collections::HashMap<&str, Box<serde_json::value::RawValue>>,
    >(line)
    .ok()
    .and_then(|mut envelope| envelope.remove("id"));
    if let Some(raw) = &id {
        let text = raw.get();
        let integer = text.starts_with(|c: char| c.is_ascii_digit() || c == '-')
            && !text.contains(['.', 'e', 'E']);
        if !(text == "null" || text.starts_with('"') || integer) {
            let reply = error_reply(None, "invalid id: must be a string, integer, or null");
            log_report_outcome("?", "invalid-id", &reply);
            return Err(reply);
        }
    }
    Ok((id, report))
}

fn dispatch_report(
    id: ReplyId,
    report: &serde_json::Value,
    tree: &Arc<Mutex<MuxTree>>,
    snapshot: &Snapshot,
) -> (String, Option<TmuxNotification>) {
    let method = report
        .get("method")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let Some(params) = report.get("params") else {
        let reply = error_reply(id, "missing params");
        log_report_outcome("?", method, &reply);
        return (reply, None);
    };

    let (reply, notification) = match method {
        "pane.report_agent" => handle_state_report(id, params, "hook", tree, snapshot),
        "pane.report_agent_session" => handle_session_report(id, params, tree, snapshot),
        "pane.report_agent_session_cwd" => handle_session_report_cwd(id, params, tree, snapshot),
        "pane.report_agent_telemetry" => handle_telemetry_report(id, params, tree),
        "pane.release_agent" => handle_release_report(id, params, tree),
        other => (error_reply(id, &format!("unknown method: {other}")), None),
    };
    log_report_outcome(
        params
            .get("pane_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("?"),
        method,
        &reply,
    );
    (reply, notification)
}

/// The control verb's state report (`report-state`): the SAME write path a
/// hook's `pane.report_agent` takes — validation, derive-state, per-source
/// staleness, claim write, activity stamp, broadcast — with provenance
/// `self` so the roster tells a pane's own claim from a hook's. `params`
/// carries `pane_id`, `agent`, `state`, and optionally `message`; the seq
/// and source tag are filled here, stamping the verb's own epoch-nanos
/// order into its own staleness bucket (the hooks stamp `time.time_ns()`,
/// so sharing a bucket would see one side's clock drop the other's
/// reports).
pub(crate) fn handle_self_state_report(
    mut params: serde_json::Value,
    tree: &Arc<Mutex<MuxTree>>,
) -> Result<Option<TmuxNotification>, String> {
    params["seq"] = serde_json::json!(epoch_nanos());
    params["source"] = serde_json::json!("self");
    let (reply, notification) =
        report::handle_state_report(None, &params, "self", tree, &ProcessTable::snapshot);
    // The reply is the hook path's JSON: surface its error message as the
    // verb's %error body instead of discarding it.
    match serde_json::from_str::<serde_json::Value>(reply.trim()) {
        Ok(value) if value.get("error").is_some() => Err(value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("report rejected")
            .to_string()),
        _ => Ok(notification),
    }
}

/// Epoch nanos: the self report's seq — the same wall clock and scale the
/// hook scripts stamp, so interleaved hook/self reports order correctly
/// wherever a consumer compares them.
fn epoch_nanos() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// The fields every report carries: the pane it claims, the agent label,
/// and the monotonic sequence number that orders reports.
struct ReportHeader {
    pane_id: PaneId,
    agent: String,
    seq: u64,
    source: Option<String>,
}

/// Free-text report values are bounded (SEC-105): every one of them
/// persists into pane metadata and the on-disk state file, and the label
/// also rides broadcast lines, so an unvalidated value otherwise pins up
/// to the full SEC-104 line budget per field per pane. 4 KiB clears any
/// legitimate label, path, or blocked reason with orders of magnitude to
/// spare.
/// cap: Bytes accepted for one hook or agent report value sent from a pane.
const MAX_REPORT_VALUE_LEN: usize = 4096;
/// cap: Report `source` tags one pane holds sequence stamps for; a new one past it is refused.
const MAX_REPORT_SOURCES: usize = 32;

fn check_value_len(field: &str, value: &str) -> Result<(), String> {
    if value.len() > MAX_REPORT_VALUE_LEN {
        Err(format!(
            "{field} exceeds {MAX_REPORT_VALUE_LEN} bytes, report rejected"
        ))
    } else {
        Ok(())
    }
}

/// [`check_value_len`] plus no control characters: these values reach a
/// resume command line and the saved state, where a NUL fails the spawn.
fn check_identity_value(field: &str, value: &str) -> Result<(), String> {
    check_value_len(field, value)?;
    if value.chars().any(char::is_control) {
        return Err(format!(
            "{field} carries control characters, report rejected"
        ));
    }
    Ok(())
}

fn parse_header(params: &serde_json::Value) -> Result<ReportHeader, String> {
    let pane_id = params
        .get("pane_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "missing pane_id".to_string())
        .and_then(|raw| PaneId::from_str(raw).map_err(|err| format!("bad pane_id: {err}")))?;
    // PM-025: one label grammar for every entry point — adopt-pane's
    // allow-list, applied WITHOUT trimming: a label with surrounding
    // whitespace is refused, not silently rewritten into a different
    // agent, and 'CLAUDE' is not a different agent from 'claude'. The
    // allow-list also refuses every control, invisible-format, and sigil
    // character the deny-list covered: the label is interpolated verbatim
    // into the space-split `%agent-state-changed` and roster lines, and
    // any process in any pane can reach this endpoint.
    let agent_raw = params
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .filter(|label| !label.is_empty())
        .ok_or_else(|| "missing agent".to_string())?;
    let agent = agent_raw.trim();
    check_value_len("agent label", agent)?;
    if agent != agent_raw || !crate::mux::command::valid_agent_kind(agent) {
        return Err(format!(
            "invalid agent label {agent_raw:?} (lowercase letters, digits, '-', '_', '.')"
        ));
    }
    let agent = agent.to_string();
    let seq = match params.get("seq") {
        None => return Err("missing seq".to_string()),
        Some(value) => value.as_u64().ok_or_else(|| {
            let shown: String = value.to_string().chars().take(40).collect();
            format!("seq must be a non-negative integer <= 2^64-1 (got {shown})")
        })?,
    };
    let source = params
        .get("source")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    // The source tag shares the metadata-and-emission surface; control
    // characters are rejected for the same forging reason (colons and
    // other printable punctuation are fine — real tags read
    // `par-mux:claude:session-hook`).
    if source
        .as_deref()
        .is_some_and(|source| source.chars().any(char::is_control))
    {
        return Err("source must not contain control characters".to_string());
    }
    if let Some(source) = source.as_deref() {
        check_value_len("source", source)?;
    }
    Ok(ReportHeader {
        pane_id,
        agent,
        seq,
        source,
    })
}

/// Every metadata key that constitutes an agent claim — roster label,
/// state, hook authority, session identity, the supersession marker, and
/// the liveness miss counter the sweep keeps. The typed parts of the
/// claim (telemetry, host telemetry, per-source sequence stamps) live on
/// [`MuxPane`] fields; [`clear_agent_claim`] clears both as one unit.
pub(crate) const AGENT_CLAIM_KEYS: &[&str] = &[
    "agent",
    "agent_state",
    "agent_state_source",
    "agent_message",
    "agent_source",
    "agent_seq",
    "agent_session_id",
    "agent_session_path",
    "agent_session_start_source",
    "agent_resume_argv",
    "agent_pid",
    "agent_superseded",
    "agent_liveness_misses",
    "agent_liveness_misses_agent",
];

/// The agent claim on a pane, typed (ARC-113c): roster label, reported
/// state, hook authority, session identity, and the liveness sweep's miss
/// counter — the thirteen metadata keys [`AGENT_CLAIM_KEYS`] lists, read
/// and written through one definition instead of a dozen `set_metadata`
/// calls.
///
/// Storage stays the pane's stringly metadata map, because the map IS the
/// wire-and-disk contract: the roster reader and `agent_session_from_metadata`
/// key off these exact strings, and the save format copies named identity
/// fields from them. The claim is therefore a typed VIEW — [`Self::from_metadata`]
/// parses, [`Self::write_to_metadata`] renders — and unparseable numeric or
/// argv values read as absent (a corrupted counter disappears on the next
/// legitimate claim write rather than poisoning it). The serde form below is
/// the migration-friendly representation for a future claim-shaped block in
/// the state file; nothing writes it yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AgentClaim {
    /// The roster label — the claim's anchor: a pane is claimed iff the
    /// `agent` key is present.
    pub agent: String,
    /// The stored state (working/blocked/done/idle).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Who authored the state: `"hook"` (permanent once set) or `"scrape"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_source: Option<String>,
    /// The blocked reason, whitespace-collapsed at the report door.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The reporting script's source tag (`par-mux:claude:session-hook`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The most recent accepted report's sequence number, whatever its source.
    #[serde(rename = "agent_seq", skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The agent's session id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The agent's transcript path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_path: Option<String>,
    /// Startup-vs-resume provenance, recorded when the wire carries it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_start_source: Option<String>,
    /// The agent's own resume invocation, the JSON argv string the report
    /// stored verbatim (`["pi","--session","<path>"]`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_argv: Option<Vec<String>>,
    /// The reporting agent process's pid, validated against the pane's
    /// tree at report time (hook v5). The save gate's IDENTITY-liveness
    /// probe: a stamp whose pid is provably gone from the pane's tree
    /// marks the claimed session dead even when another same-label agent
    /// runs in the pane (card 01a1a765).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<i32>,
    /// The claim was displaced (card 01a25c88): a later pane of the same
    /// agent took the session this claim still names, so this claim
    /// resumes nothing after a restart. The pane keeps its label, state,
    /// identity, and roster row — only the conversation's ownership
    /// moved. Cleared when the pane re-keys to an identity nobody else
    /// displaced it from, or when the claim is released entirely.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
    /// Unbroken liveness mismatches before the sweep clears the claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liveness_misses: Option<u8>,
    /// The agent label the miss count belongs to; a relabel starts fresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liveness_misses_agent: Option<String>,
}

impl AgentClaim {
    /// Parse the claim out of a pane's metadata map, or `None` when the
    /// pane carries no `agent` label. Numeric and argv fields parse
    /// leniently: a value that does not decode reads as absent.
    pub(crate) fn from_metadata(metadata: &HashMap<String, String>) -> Option<Self> {
        let mut claim = Self {
            agent: metadata.get("agent")?.clone(),
            ..Self::default()
        };
        let get = |key: &str| metadata.get(key).map(String::as_str);
        claim.state = get("agent_state").map(str::to_string);
        claim.state_source = get("agent_state_source").map(str::to_string);
        claim.message = get("agent_message").map(str::to_string);
        claim.source = get("agent_source").map(str::to_string);
        claim.seq = get("agent_seq").and_then(|value| value.parse().ok());
        claim.session_id = get("agent_session_id").map(str::to_string);
        claim.session_path = get("agent_session_path").map(str::to_string);
        claim.session_start_source = get("agent_session_start_source").map(str::to_string);
        claim.resume_argv = get("agent_resume_argv").and_then(|value| {
            serde_json::from_str::<Vec<String>>(value)
                .ok()
                .filter(|argv| !argv.is_empty())
        });
        claim.agent_pid = get("agent_pid").and_then(|value| value.parse().ok());
        claim.superseded = get("agent_superseded") == Some("1");
        claim.liveness_misses = get("agent_liveness_misses").and_then(|value| value.parse().ok());
        claim.liveness_misses_agent = get("agent_liveness_misses_agent").map(str::to_string);
        Some(claim)
    }

    /// Render the claim back into a pane's metadata map: the label and every
    /// present field are written under their stringly keys, every absent
    /// field's key is REMOVED — a whole-claim write, so a field the caller
    /// cleared cannot survive as a stale string.
    pub(crate) fn write_to_metadata(&self, metadata: &mut HashMap<String, String>) {
        fn put(metadata: &mut HashMap<String, String>, key: &str, value: &Option<String>) {
            match value {
                Some(value) => metadata.insert(key.to_string(), value.clone()),
                None => metadata.remove(key),
            };
        }
        metadata.insert("agent".to_string(), self.agent.clone());
        put(metadata, "agent_state", &self.state);
        put(metadata, "agent_state_source", &self.state_source);
        put(metadata, "agent_message", &self.message);
        put(metadata, "agent_source", &self.source);
        match &self.seq {
            Some(seq) => metadata.insert("agent_seq".to_string(), seq.to_string()),
            None => metadata.remove("agent_seq"),
        };
        put(metadata, "agent_session_id", &self.session_id);
        put(metadata, "agent_session_path", &self.session_path);
        put(
            metadata,
            "agent_session_start_source",
            &self.session_start_source,
        );
        match &self.resume_argv {
            Some(argv) => metadata.insert(
                "agent_resume_argv".to_string(),
                serde_json::to_string(argv).unwrap_or_default(),
            ),
            None => metadata.remove("agent_resume_argv"),
        };
        match &self.agent_pid {
            Some(pid) => metadata.insert("agent_pid".to_string(), pid.to_string()),
            None => metadata.remove("agent_pid"),
        };
        if self.superseded {
            metadata.insert("agent_superseded".to_string(), "1".to_string());
        } else {
            metadata.remove("agent_superseded");
        }
        match &self.liveness_misses {
            Some(misses) => {
                metadata.insert("agent_liveness_misses".to_string(), misses.to_string())
            }
            None => metadata.remove("agent_liveness_misses"),
        };
        put(
            metadata,
            "agent_liveness_misses_agent",
            &self.liveness_misses_agent,
        );
    }
}

/// Clear a pane's whole agent claim — the metadata keys and the typed
/// telemetry and sequence state — as `pane.release_agent` and the scrape
/// tick's liveness sweep (`scrape/tick.rs`) both do. The host probe's sample
/// survives the clear: its project/branch fields attribute the PANE's
/// directory, not the agent's claim, and wiping them blanked the roster's
/// project line for a probe cycle on every claim clear (claude's /clear
/// fires SessionEnd(reason=clear) → release → re-claim within moments).
pub(crate) fn clear_agent_claim(pane: &mut MuxPane) {
    pane.clear_metadata(AGENT_CLAIM_KEYS);
    // Not a claim key (it is absent from the typed claim), but it describes
    // the departing agent's launch and must not reach the next one.
    pane.clear_metadata(&["agent_launch_argv"]);
    pane.telemetry = None;
    pane.seq_by_source.clear();
    pane.matched_agent = None;
    pane.claimed_process = None;
    // The progress baselines belong to the claim's session and process
    // tree; a fresh claim starts from fresh ones.
    pane.progress = Default::default();
}

/// Whether `seq` is at or below the last accepted report from the same
/// source — the stale side of herdr's ordering rule. Freshness is tracked
/// per reporting source because the sources do not share a clock: the
/// claude/codex/grok hooks stamp `time.time_ns()` while the pi/omp
/// extensions stamp `Date.now()*1000`, three orders of magnitude apart —
/// one per-pane stamp would drop every pi/omp report filed after any
/// claude/codex/grok report.
fn is_stale(pane: &MuxPane, source: Option<&str>, seq: u64) -> bool {
    match pane.seq_by_source.get(source.unwrap_or("")) {
        Some(&stored) => seq <= stored,
        // No accepted report from this source yet means nothing to be
        // stale against.
        None => false,
    }
}

/// Refuse a source the pane has no room to stamp. Refusing, not evicting:
/// a forgotten stamp would let that source's stale reports win. Each shipped
/// integration sends one fixed tag, so the cap is far above what one pane's
/// agents use; releasing the claim frees every slot. `self`, the control
/// verb's own report, always has one.
fn check_source_room(pane: &MuxPane, source: Option<&str>) -> Result<(), &'static str> {
    let source = source.unwrap_or("");
    if source == "self"
        || pane.seq_by_source.contains_key(source)
        || pane.seq_by_source.len() < MAX_REPORT_SOURCES
    {
        Ok(())
    } else {
        Err("too many report sources on this pane")
    }
}

/// Record `seq` as accepted: the plain `agent_seq` stamp through the typed
/// claim and the reporting source's own bucket in
/// [`MuxPane::seq_by_source`]. Every caller writes the `agent` label before
/// this, so the claim exists (a telemetry-only claim included). Volatile
/// like everything state-shaped — the save format copies named identity
/// fields only, so the buckets never reach disk.
fn record_seq(pane: &mut MuxPane, source: Option<&str>, seq: u64) {
    pane.update_agent_claim(|claim| claim.seq = Some(seq));
    pane.seq_by_source
        .insert(source.unwrap_or("").to_string(), seq);
}

/// `{"id":…,"result":"ok"}` — the reply shape herdr's scripts expect (and
/// ignore), echoed id included.
fn ok_reply(id: ReplyId) -> String {
    result_reply(id, "ok")
}

/// `{"id":…,"result":"stale"}` — the reply for a report the per-source seq
/// rule dropped, so a reporter can tell the drop from a write. Scripts that
/// ignore the reply see no difference.
fn stale_reply(id: ReplyId) -> String {
    result_reply(id, "stale")
}

fn result_reply(id: ReplyId, result: &str) -> String {
    match id {
        Some(id) => format!("{{\"id\":{},\"result\":\"{result}\"}}\n", id.get()),
        None => format!("{{\"result\":\"{result}\"}}\n"),
    }
}

fn error_reply(id: ReplyId, message: &str) -> String {
    let message = serde_json::Value::String(message.to_string());
    match id {
        Some(id) => format!("{{\"error\":{message},\"id\":{}}}\n", id.get()),
        None => format!("{{\"error\":{message}}}\n"),
    }
}

/// One debug line per hook report (card 01a1764da374): pane, method, and
/// accepted/rejected — the restart-roster forensics trail the 2026-10-26
/// investigation lacked. Outcome reads the reply's `error` key, the shape
/// every rejection in this module returns.
fn log_report_outcome(pane: &str, method: &str, reply: &str) {
    if !log::log_enabled!(log::Level::Debug) {
        return;
    }
    let outcome = if json_reply_is_error(reply) {
        "rejected"
    } else {
        "accepted"
    };
    log::debug!("par-mux: hook report pane {pane} method {method}: {outcome}");
}

/// Whether one of this module's JSON replies carries an `error` key.
/// Unparseable reads as rejected — a malformed reply is never an accept.
/// Named for the JSON shape it inspects, distinct from
/// `server::protocol::reply_is_error`, which checks the `%error` line
/// prefix of control-socket replies.
fn json_reply_is_error(reply: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(reply.trim())
        .map(|value| value.get("error").is_some())
        .unwrap_or(true)
}

/// Dispatch one hook-report line against a per-pane endpoint bound to
/// `bound` (ENH-039). Identical to [`handle_report`] except the binding: a
/// report naming another pane is refused (`pane_id does not match this
/// endpoint`) and a report omitting `pane_id` is filed for the bound pane,
/// so a minimal hook script needs no pane id at all. The full control
/// socket keeps [`handle_report`]'s unbound behavior — embedders and
/// par-term's own control connection still report for any pane.
pub fn handle_report_for(
    bound: PaneId,
    line: &str,
    tree: &Arc<Mutex<MuxTree>>,
) -> (String, Option<TmuxNotification>) {
    let (id, mut report) = match parse_envelope(line) {
        Ok(parsed) => parsed,
        Err(reply) => return (reply, None),
    };
    let method = report
        .get("method")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("invalid-json")
        .to_string();
    match report
        .get("params")
        .and_then(|params| params.get("pane_id"))
    {
        // No pane named: the endpoint IS the pane.
        None | Some(serde_json::Value::Null) => {
            if let Some(params) = report.get_mut("params").and_then(|p| p.as_object_mut()) {
                params.insert(
                    "pane_id".to_string(),
                    serde_json::Value::String(bound.to_string()),
                );
            }
        }
        // A pane named that is not this endpoint's: refused before anything
        // is looked up or written.
        Some(value) => {
            let named = value.as_str().and_then(|raw| PaneId::from_str(raw).ok());
            if named != Some(bound) {
                let reply = error_reply(id, "pane_id does not match this endpoint");
                log_report_outcome(value.as_str().unwrap_or("?"), &method, &reply);
                return (reply, None);
            }
        }
    }
    // The (possibly pane-filled) report goes through the unbound dispatch:
    // same method table, same validation, same per-source seq rule.
    dispatch_report(id, &report, tree, &ProcessTable::snapshot)
}

#[cfg(test)]
mod pane_binding_tests {
    use super::*;
    use crate::mux::pane::ShellPaneFactory;

    /// A tree with one pane (`%0`).
    fn pane_tree() -> Arc<Mutex<MuxTree>> {
        let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
        tree.new_session("t", 80, 24)
            .expect("the test session spawns");
        Arc::new(Mutex::new(tree))
    }

    /// A report naming another pane never passes the binding — checked
    /// before anything is looked up or written, even for a pane that does
    /// not exist.
    #[test]
    fn a_report_for_another_pane_is_refused() {
        let tree = pane_tree();
        let bound: PaneId = "%0".parse().expect("parses");
        let (reply, broadcast) = handle_report_for(
            bound,
            r#"{"id":1,"method":"pane.report_agent","params":{"pane_id":"%9","agent":"a","seq":1,"state":"working"}}"#,
            &tree,
        );
        assert!(
            reply.contains("pane_id does not match this endpoint"),
            "{reply}"
        );
        assert!(broadcast.is_none());
    }

    /// A report that omits pane_id is filed for the bound pane.
    #[test]
    fn an_omitted_pane_id_is_filled_with_the_bound_pane() {
        let tree = pane_tree();
        let bound: PaneId = "%0".parse().expect("parses");
        let (reply, broadcast) = handle_report_for(
            bound,
            r#"{"id":2,"method":"pane.report_agent","params":{"agent":"a","seq":1,"state":"working"}}"#,
            &tree,
        );
        assert!(reply.contains("\"result\":\"ok\""), "{reply}");
        assert!(broadcast.is_some(), "an accepted state report broadcasts");
        assert_eq!(
            tree.lock()
                .pane(bound)
                .expect("pane")
                .metadata()
                .get("agent_state")
                .map(String::as_str),
            Some("working"),
            "the pane-less report landed on the bound pane"
        );
    }

    /// A `question` report is a valid state: the scrape tier's dialog
    /// rules store it and the roster carries it.
    #[test]
    fn a_question_state_report_is_accepted() {
        let tree = pane_tree();
        let bound: PaneId = "%0".parse().expect("parses");
        let (reply, broadcast) = handle_report_for(
            bound,
            r#"{"id":3,"method":"pane.report_agent","params":{"agent":"a","seq":1,"state":"question"}}"#,
            &tree,
        );
        assert!(reply.contains("\"result\":\"ok\""), "{reply}");
        assert!(broadcast.is_some(), "an accepted state report broadcasts");
        assert_eq!(
            tree.lock()
                .pane(bound)
                .expect("pane")
                .metadata()
                .get("agent_state")
                .map(String::as_str),
            Some("question"),
            "the question state landed on the bound pane"
        );
    }
}
