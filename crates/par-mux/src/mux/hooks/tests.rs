use super::telemetry::parse_telemetry_object;
use super::*;
use crate::mux::foreground::ProcessTable;
use crate::mux::pane::ShellPaneFactory;
use base64::Engine as _;

/// A tree with one session and its first pane, wrapped the way the
/// server holds one.
fn tree_with_pane() -> (Arc<Mutex<MuxTree>>, PaneId) {
    let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    let session = tree
        .new_session("hooks", 80, 24)
        .expect("test session spawns");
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

/// The pane's stored telemetry decoded back to the canonical JSON
/// object the roster token carries.
fn stored_telemetry_json(pane: &MuxPane, expect: &str) -> serde_json::Value {
    let stored = pane.telemetry.as_ref().expect(expect);
    let raw = base64::engine::general_purpose::STANDARD
        .decode(&stored.canonical_b64)
        .expect("the token is standard base64");
    serde_json::from_slice(&raw).expect("the token is canonical JSON")
}

fn state_report(pane: PaneId, agent: &str, state: &str, seq: u64) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"{agent}","state":"{state}","seq":{seq},"source":"par-mux:test"}}}}"#
    )
}

/// A pi/omp-shaped state report: same grammar, plus the optional
/// blocked-reason `message` field both send.
fn state_report_with_message(
    pane: PaneId,
    agent: &str,
    state: &str,
    message: &str,
    seq: u64,
) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"{agent}","state":"{state}","message":"{message}","seq":{seq},"source":"par-mux:test"}}}}"#
    )
}

#[test]
fn a_blocked_reason_is_stored_collapsed_and_cleared_by_the_next_bare_report() {
    let (tree, pane_id) = tree_with_pane();

    // The JSON carries the reason with an escaped newline — how the
    // wire form of a multi-line reason arrives — which the endpoint
    // collapses at the door.
    let (reply, _) = handle_report(
        &state_report_with_message(
            pane_id,
            "pi",
            "blocked",
            "permission needed\\n  for  rm -rf build/",
            1_000,
        ),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_message").map(String::as_str),
            Some("permission needed for rm -rf build/"),
            "stored, whitespace collapsed to one line"
        );
    }

    // The next report carries no message: the stale reason must not
    // survive into the working state.
    handle_report(&state_report(pane_id, "pi", "working", 2_000), &tree);
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_state").map(String::as_str),
        Some("working")
    );
    assert!(
        !pane.metadata().contains_key("agent_message"),
        "the blocked reason left with the blocked state: {:?}",
        pane.metadata()
    );
}

#[test]
fn state_report_writes_metadata_and_returns_the_broadcast() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, notification) =
        handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);

    assert!(
        reply.contains(r#""id":"t-1000""#) && reply.contains(r#""result":"ok""#),
        "the reply echoes the id and reports ok: {reply}"
    );
    assert_eq!(
        notification,
        Some(TmuxNotification::AgentStateChanged {
            pane_id: pane_id.to_string(),
            agent: "kimi".to_string(),
            state: "working".to_string(),
            source: "hook".to_string(),
            ws: tree
                .lock()
                .workspace_of_pane(pane_id)
                .map(|w| w.to_string())
                .unwrap_or_default(),
            msg: String::new(),
        })
    );

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("kimi")
    );
    assert_eq!(
        pane.metadata().get("agent_state").map(String::as_str),
        Some("working")
    );
    assert_eq!(
        pane.metadata()
            .get("agent_state_source")
            .map(String::as_str),
        Some("hook"),
        "a hook report marks the pane hook-authoritative"
    );
    assert_eq!(
        pane.metadata().get("agent_seq").map(String::as_str),
        Some("1000")
    );
    assert_eq!(
        pane.metadata().get("agent_source").map(String::as_str),
        Some("par-mux:test")
    );
}

#[test]
fn session_report_records_identity_without_a_broadcast() {
    let (tree, pane_id) = tree_with_pane();
    let report = format!(
        r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"kimi","seq":500,"agent_session_id":"s-1","session_start_source":"startup","source":"par-mux:test"}}}}"#
    );
    let (reply, notification) = handle_report(&report, &tree);

    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    assert_eq!(notification, None, "no state to broadcast yet");

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_session_id").map(String::as_str),
        Some("s-1")
    );
    assert_eq!(
        pane.metadata()
            .get("agent_session_start_source")
            .map(String::as_str),
        Some("startup")
    );
    assert_eq!(
        pane.metadata().get("agent_seq").map(String::as_str),
        Some("500")
    );
}

/// A nested agent's fresh-start session report (the `claude -p` a sub-agent
/// shells out to fires SessionStart with the CHILD's session id under the
/// PARENT pane's env) must not re-key the pane's claim. Such a fresh start
/// is dropped when a nested agent process is found, or, as here (the pane
/// runs only a shell), when no process table can tell: a silent ok no-op —
/// no identity change, no seq stamp, no broadcast.
#[test]
fn a_fresh_session_report_that_would_replace_a_live_identity_is_dropped() {
    let (tree, pane_id) = tree_with_pane();
    let claim_report = format!(
        r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"agent_session_id":"s-parent","session_start_source":"startup","source":"par-mux:claude"}}}}"#
    );
    let (reply, _) = handle_report(&claim_report, &tree);
    assert!(
        reply.contains(r#""result":"ok""#),
        "the claim lands: {reply}"
    );

    // The nested child's report: same pane, same agent, fresh start, a
    // DIFFERENT session id.
    let hijack = format!(
        r#"{{"id":"t-2","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"agent_session_id":"s-child","session_start_source":"startup","source":"par-mux:claude"}}}}"#
    );
    let (reply, notification) = handle_report(&hijack, &tree);
    assert!(reply.contains(r#""result":"ok""#), "silent no-op: {reply}");
    assert!(notification.is_none(), "nothing is broadcast");
    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_session_id").map(String::as_str),
            Some("s-parent"),
            "the parent's identity survives the child's report"
        );
        assert_eq!(
            pane.metadata().get("agent_seq").map(String::as_str),
            Some("1000"),
            "the dropped report leaves no seq stamp"
        );
    }
}

/// The guard is keyed to FRESH starts only: a resume-source report
/// legitimately re-keys identity (`claude --resume <id>` after a hard kill
/// left the old claim in place), so it must still land.
#[test]
fn a_resume_session_report_may_replace_a_live_identity() {
    let (tree, pane_id) = tree_with_pane();
    let claim_report = format!(
        r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"agent_session_id":"s-old","session_start_source":"startup","source":"par-mux:claude"}}}}"#
    );
    let (reply, _) = handle_report(&claim_report, &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");

    let resume = format!(
        r#"{{"id":"t-2","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"agent_session_id":"s-resumed","session_start_source":"resume","source":"par-mux:claude"}}}}"#
    );
    let (reply, _) = handle_report(&resume, &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let guard = tree.lock();
    assert_eq!(
        guard
            .pane(pane_id)
            .expect("pane")
            .metadata()
            .get("agent_session_id")
            .map(String::as_str),
        Some("s-resumed"),
        "a resume legitimately re-keys the pane"
    );
}

/// An identity report that carries no start source is no fresh start, so it
/// re-keys a live claim — the shape the agy hook sends ahead of its working
/// and idle states. agy starts another conversation inside one process, and
/// where the daemon finds no agy process to tell that from a nested agent
/// (this fixture's pane runs only a shell) the SessionStart it fires is
/// dropped, so the refresh is what stores the new conversation's own argv. A
/// state report alone re-keys the id and drops the argv that named the first
/// conversation, which the resume path would otherwise run (Paul, 2026-12-08: agy came back on its first conversation
/// after every daemon restart).
#[test]
fn an_identity_refresh_without_a_start_source_re_keys_the_resume_argv() {
    use crate::mux::agent_resume::resume_invocation;
    use crate::mux::persist::PersistAgentSession;

    let (tree, pane_id) = tree_with_pane();
    let argv = |parts: &[&str]| Some(parts.iter().map(|part| part.to_string()).collect());
    let resume_of = |tree: &Arc<Mutex<MuxTree>>| {
        let guard = tree.lock();
        let claim = guard
            .pane(pane_id)
            .expect("pane exists")
            .agent_claim()
            .expect("claimed");
        resume_invocation(&PersistAgentSession {
            agent: claim.agent.clone(),
            session_id: claim.session_id.clone(),
            session_path: claim.session_path.clone(),
            source: claim.source.clone(),
            resume_argv: claim
                .resume_argv
                .clone()
                .map(|argv| serde_json::to_string(&argv).expect("the argv is JSON")),
            agent_pid: None,
            superseded: claim.superseded,
            agent_cwd: None,
            state: None,
            state_source: None,
            message: None,
            env: None,
        })
    };
    let session_report = |seq: u64, id: &str, start: Option<&str>| {
        let start = start
            .map(|value| format!(r#""session_start_source":"{value}","#))
            .unwrap_or_default();
        format!(
            r#"{{"id":"t-{seq}","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"agy","seq":{seq},{}"agent_session_id":"{id}","session_resume_argv":["agy","--conversation","{id}"],"source":"par-mux:agy"}}}}"#,
            start
        )
    };

    let (reply, _) = handle_report(&session_report(1_000, "c-1", Some("startup")), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert_eq!(
        resume_of(&tree),
        argv(&["agy", "--conversation", "c-1"]),
        "precondition: the first conversation is the pane's identity"
    );

    // The SessionStart agy fires for its next conversation arrives first,
    // while the pane still holds the first one: a fresh start under a live
    // identity, dropped because no process can show whose it is.
    let (reply, _) = handle_report(&session_report(2_000, "c-2", Some("startup")), &tree);
    assert!(reply.contains(r#""result":"ok""#), "silent no-op: {reply}");
    assert_eq!(
        resume_of(&tree),
        argv(&["agy", "--conversation", "c-1"]),
        "the fresh start under a live identity is dropped"
    );

    // What the hook used to send for a turn in that conversation: the state
    // alone.
    let state_only = format!(
        r#"{{"id":"t-3","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"agy","seq":3000,"agent_session_id":"c-2","state":"working","source":"par-mux:agy"}}}}"#
    );
    handle_report(&state_only, &tree);
    {
        let guard = tree.lock();
        let claim = guard
            .pane(pane_id)
            .expect("pane exists")
            .agent_claim()
            .expect("claimed");
        assert_eq!(
            claim.session_id.as_deref(),
            Some("c-2"),
            "the state report re-keys the id"
        );
    }
    assert_eq!(
        tree.lock()
            .pane(pane_id)
            .expect("pane exists")
            .agent_claim()
            .expect("claimed")
            .resume_argv,
        None,
        "and drops the argv that named the first conversation"
    );

    // The refresh the hook now sends ahead of the state.
    let (reply, _) = handle_report(&session_report(4_000, "c-2", None), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert_eq!(
        resume_of(&tree),
        argv(&["agy", "--conversation", "c-2"]),
        "the resume follows the conversation the pane is on"
    );
}

/// The release proof: a `pane.release_agent` carrying a session id that is
/// not the claim's is a nested agent's exit — it must NOT clear the
/// parent's claim, so the parent stays on the roster and its session id
/// (the state file's resume identity) survives the child's whole run.
#[test]
fn a_release_with_a_mismatched_session_proof_leaves_the_claim() {
    let (tree, pane_id) = tree_with_pane();
    let claim_report = format!(
        r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"agent_session_id":"s-parent","session_start_source":"startup","source":"par-mux:claude"}}}}"#
    );
    handle_report(&claim_report, &tree);

    let release = format!(
        r#"{{"id":"t-2","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"agent_session_id":"s-child","source":"par-mux:claude"}}}}"#
    );
    let (reply, notification) = handle_report(&release, &tree);
    assert!(reply.contains(r#""result":"ok""#), "silent no-op: {reply}");
    assert!(notification.is_none(), "nothing is broadcast");
    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent").map(String::as_str),
            Some("claude"),
            "the roster entry survives the child's release"
        );
        assert_eq!(
            pane.metadata().get("agent_session_id").map(String::as_str),
            Some("s-parent"),
            "the state file's resume identity survives"
        );
    }

    // The parent's own release — proof matching the claim — still clears.
    let own = format!(
        r#"{{"id":"t-3","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":3000,"agent_session_id":"s-parent","source":"par-mux:claude"}}}}"#
    );
    let (reply, notification) = handle_report(&own, &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert!(
        matches!(notification, Some(TmuxNotification::AgentReleased { .. })),
        "the parent's own release clears and broadcasts"
    );
    let guard = tree.lock();
    assert!(
        guard
            .pane(pane_id)
            .expect("pane")
            .metadata()
            .get("agent")
            .is_none(),
        "the matching-proof release cleared the claim"
    );
}

/// Claim recovery (scope (b)): after any claim-losing event, the parent's
/// next state report — which the v4 hook stamps with the session id and
/// transcript path — re-establishes the persisted identity without waiting
/// for a SessionStart. The resume invocation itself is NOT persisted by a
/// state report; restore rebuilds `claude --resume <id>` from the session
/// id via the per-agent table, so the id alone keeps the parent resumable.
#[test]
fn a_state_report_with_identity_re_establishes_a_released_claim() {
    let (tree, pane_id) = tree_with_pane();
    let claim_report = format!(
        r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"agent_session_id":"s-parent","agent_session_path":"/tmp/parent.jsonl","session_start_source":"startup","source":"par-mux:claude"}}}}"#
    );
    handle_report(&claim_report, &tree);
    // A legacy (pre-proof) release clears the claim.
    let release = format!(
        r#"{{"id":"t-2","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"source":"par-mux:claude"}}}}"#
    );
    handle_report(&release, &tree);
    {
        let guard = tree.lock();
        assert!(
            guard
                .pane(pane_id)
                .expect("pane")
                .metadata()
                .get("agent")
                .is_none(),
            "the legacy release cleared the claim"
        );
    }

    // The parent's next UserPromptSubmit: a state report carrying identity.
    let recovery = format!(
        r#"{{"id":"t-3","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":3000,"state":"working","agent_session_id":"s-parent","agent_session_path":"/tmp/parent.jsonl","source":"par-mux:claude"}}}}"#
    );
    let (reply, notification) = handle_report(&recovery, &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert!(
        matches!(
            notification,
            Some(TmuxNotification::AgentStateChanged { .. })
        ),
        "the re-established claim is announced"
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("claude"),
        "the roster entry is back"
    );
    assert_eq!(
        pane.metadata().get("agent_session_id").map(String::as_str),
        Some("s-parent"),
        "the resume identity is restored"
    );
    assert_eq!(
        pane.metadata()
            .get("agent_session_path")
            .map(String::as_str),
        Some("/tmp/parent.jsonl"),
        "the transcript ref is restored"
    );
}

/// The daemon-side clock the freshness window compares against.
fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_millis() as u64
}

fn telemetry_report(pane: PaneId, agent: &str, seq: u64, telemetry_json: &str) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent_telemetry","params":{{"pane_id":"{pane}","agent":"{agent}","seq":{seq},"source":"par-mux:test","telemetry":{telemetry_json}}}}}"#
    )
}

/// The hub-normalizer output shape, verbatim: version, data source,
/// sample time, and the bounded optional fields.
fn sample_telemetry(sampled_at: u64) -> String {
    format!(
        r#"{{"version":1,"source":"claude_code","sampled_at_unix_ms":{sampled_at},"model":"GLM-5.3","effort":"high","thinking_enabled":true,"context_used_percent":63,"context_remaining_percent":37,"five_hour_remaining_percent":80,"seven_day_remaining_percent":95,"five_hour_resets_at_unix_ms":{},"seven_day_resets_at_unix_ms":{}}}"#,
        sampled_at + 3_600_000,
        sampled_at + 86_400_000
    )
}

/// The valid sample with one field's raw JSON swapped for the
/// malformed variant under test.
fn sample_with(field: &str, raw_value: &str) -> String {
    let mut sample = sample_telemetry(now_unix_ms() - 1_000);
    let needle = format!("\"{field}\":");
    let start = sample
        .find(&needle)
        .unwrap_or_else(|| panic!("{field} present in the sample"));
    let value_start = start + needle.len();
    let value_end = sample[value_start..]
        .find([',', '}'])
        .map(|offset| value_start + offset)
        .unwrap_or(sample.len());
    sample.replace_range(value_start..value_end, raw_value);
    sample
}

#[test]
fn telemetry_report_stores_the_bounded_object() {
    let (tree, pane_id) = tree_with_pane();
    let sampled_at = now_unix_ms() - 60_000;
    let (reply, notification) = handle_report(
        &telemetry_report(pane_id, "claude", 1_000, &sample_telemetry(sampled_at)),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    assert_eq!(
        notification,
        Some(TmuxNotification::AgentTelemetryChanged {
            pane_id: pane_id.to_string(),
            agent: "claude".to_string(),
        }),
        "an accepted write pushes the identity-only telemetry signal"
    );

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("claude")
    );
    assert_eq!(
        pane.metadata().get("agent_seq").map(String::as_str),
        Some("1000")
    );
    assert!(
        !pane.metadata().contains_key("agent_state"),
        "telemetry alone never claims roster state"
    );
    let stored: serde_json::Value = stored_telemetry_json(pane, "the canonical object is stored");
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["source"], "claude_code");
    assert_eq!(stored["sampled_at_unix_ms"], sampled_at);
    assert_eq!(stored["model"], "GLM-5.3");
    assert_eq!(stored["effort"], "high");
    assert_eq!(stored["thinking_enabled"], true);
    assert_eq!(stored["context_used_percent"], 63);
    assert_eq!(stored["context_remaining_percent"], 37);
    assert_eq!(stored["five_hour_remaining_percent"], 80);
    assert_eq!(stored["seven_day_remaining_percent"], 95);
    assert_eq!(
        stored["five_hour_resets_at_unix_ms"],
        sampled_at + 3_600_000
    );
    assert_eq!(
        stored["seven_day_resets_at_unix_ms"],
        sampled_at + 86_400_000
    );

    // A replay at the same seq is dropped by the ordering rule — the
    // stored sample is unchanged even though the replay's sample time
    // would be newer.
    drop(guard);
    handle_report(
        &telemetry_report(pane_id, "claude", 1_000, &sample_telemetry(now_unix_ms())),
        &tree,
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    let stored: serde_json::Value = stored_telemetry_json(pane, "still stored");
    assert_eq!(
        stored["sampled_at_unix_ms"], sampled_at,
        "same-seq replay dropped"
    );
}

#[test]
fn stale_telemetry_sample_is_dropped_absent_beats_stale() {
    let (tree, pane_id) = tree_with_pane();
    // Two hours old — past the 55-minute freshness window.
    let (reply, notification) = handle_report(
        &telemetry_report(
            pane_id,
            "claude",
            1_000,
            &sample_telemetry(now_unix_ms() - 2 * 3_600_000),
        ),
        &tree,
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "dropped silently, like a stale seq: {reply}"
    );
    assert_eq!(notification, None, "a dropped report broadcasts nothing");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        pane.telemetry.is_none(),
        "absent is served instead of stale"
    );
    assert!(
        !pane.metadata().contains_key("agent_seq"),
        "a dropped report writes nothing, not even the sequence stamp"
    );
}

#[test]
fn future_dated_telemetry_sample_is_rejected() {
    let (tree, pane_id) = tree_with_pane();
    // A minute into the future — the freshness subtraction would
    // saturate to 0 and read as maximally fresh (QA-156).
    let (reply, notification) = handle_report(
        &telemetry_report(
            pane_id,
            "claude",
            1_000,
            &sample_telemetry(now_unix_ms() + 60_000),
        ),
        &tree,
    );
    assert!(
        reply.contains("sampled_at_unix_ms is in the future"),
        "error-replied as malformed: {reply}"
    );
    assert_eq!(notification, None, "a rejected report broadcasts nothing");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        pane.telemetry.is_none(),
        "future-dated telemetry must not be stored"
    );
    assert!(
        !pane.metadata().contains_key("agent_seq"),
        "a rejected report writes nothing, not even the sequence stamp"
    );
}

/// ENH-029: the typed schema's canonical blob is byte-identical to
/// the hand-rolled validator's output. The literal was captured from
/// the pre-change code (full-field sample, fixed sampled_at).
#[test]
fn telemetry_canonical_blob_is_byte_identical() {
    let params: serde_json::Value = serde_json::from_str(
        r#"{"telemetry":{"version":1,"source":"claude_code","sampled_at_unix_ms":1700000000000,"model":"GLM-5.3","effort":"high","thinking_enabled":true,"context_used_percent":63,"context_remaining_percent":37,"five_hour_remaining_percent":80,"seven_day_remaining_percent":95,"five_hour_resets_at_unix_ms":1700003600000,"seven_day_resets_at_unix_ms":1700086400000}}"#,
    )
    .unwrap();
    let (canonical, sampled_at) = parse_telemetry_object(&params).unwrap();
    assert_eq!(sampled_at, 1_700_000_000_000);
    assert_eq!(
        canonical,
        r#"{"context_remaining_percent":37,"context_used_percent":63,"effort":"high","five_hour_remaining_percent":80,"five_hour_resets_at_unix_ms":1700003600000,"model":"GLM-5.3","sampled_at_unix_ms":1700000000000,"seven_day_remaining_percent":95,"seven_day_resets_at_unix_ms":1700086400000,"source":"claude_code","thinking_enabled":true,"version":1}"#
    );
}

/// ENH-029: unknown keys are ignored, not rejected — the hub may add
/// fields before a version bump, so the wire contract tolerates them.
#[test]
fn telemetry_unknown_keys_are_ignored() {
    let base = sample_telemetry(now_unix_ms() - 1_000);
    let mut object: serde_json::Value = serde_json::from_str(&base).unwrap();
    object
        .as_object_mut()
        .unwrap()
        .insert("new_hub_field".to_string(), serde_json::Value::from("x"));
    let params = serde_json::json!({ "telemetry": object });
    let (canonical, _) =
        parse_telemetry_object(&params).expect("unknown keys do not reject the report");
    let (without, _) = parse_telemetry_object(&serde_json::json!({
        "telemetry": serde_json::from_str::<serde_json::Value>(&base).unwrap()
    }))
    .unwrap();
    assert_eq!(canonical, without);
    assert!(!canonical.contains("new_hub_field"));
}

#[test]
fn telemetry_older_than_the_stored_sample_is_dropped() {
    let (tree, pane_id) = tree_with_pane();
    let newer = now_unix_ms() - 30_000;
    let older = now_unix_ms() - 120_000;
    handle_report(
        &telemetry_report(pane_id, "claude", 1_000, &sample_telemetry(newer)),
        &tree,
    );
    let (reply, _) = handle_report(
        &telemetry_report(pane_id, "claude", 2_000, &sample_telemetry(older)),
        &tree,
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "backward step dropped silently: {reply}"
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    let stored: serde_json::Value = stored_telemetry_json(pane, "still stored");
    assert_eq!(stored["sampled_at_unix_ms"], newer, "the newer sample wins");
    assert_eq!(
        pane.metadata().get("agent_seq").map(String::as_str),
        Some("1000"),
        "a dropped report writes nothing, seq included"
    );
}

/// IMP-002: a frame that repeats a key error-replies `duplicate key: <name>`
/// instead of silently keeping the last value — the repro's duplicated
/// pane_id must not leave the door and the dispatcher free to bind
/// different panes.
#[test]
fn duplicate_keys_refuse_instead_of_last_key_wins() {
    let (tree, pane_id) = tree_with_pane();
    let frame = format!(
        r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"%1","pane_id":"{pane_id}","agent":"claude","seq":1,"state":"blocked","message":"AAA"}}}}"#
    );
    let (reply, notification) = handle_report(&frame, &tree);
    assert!(
        reply.contains("\"error\":\"duplicate key: pane_id\""),
        "dup-key reply: {reply}"
    );
    assert!(notification.is_none(), "a refused frame broadcasts nothing");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        !pane.metadata().contains_key("agent"),
        "the refused frame filed nothing"
    );
}

/// IMP-009: the report's exact triggers answer with the real problem — a
/// duplicated envelope key refuses as `duplicate key: id` (no echoed id:
/// the id itself was duplicated), and the report's lone-surrogate frame
/// names the surrogate instead of "unexpected end of hex escape".
#[test]
fn a_dup_key_envelope_and_a_lone_surrogate_name_the_problem() {
    let (tree, _pane_id) = tree_with_pane();
    let (reply, _) = handle_report(
        r#"{"id":1,"id":2,"method":"version","method":"x","params":{}}"#,
        &tree,
    );
    assert_eq!(reply, "{\"error\":\"duplicate key: id\"}\n");
    let (reply, _) = handle_report(
        r#"{"id":7,"method":"pane.report_agent","params":{"pane_id":"%0","agent":"claude","seq":1,"state":"working"},"note":"\ud800"}"#,
        &tree,
    );
    assert!(
        reply.contains(r#"lone surrogate in \\u escape"#),
        "named the surrogate: {reply}"
    );
}

#[test]
fn malformed_telemetry_is_error_replied_and_writes_nothing() {
    let (tree, pane_id) = tree_with_pane();
    let sampled_at = now_unix_ms() - 1_000;
    let long_model = "m".repeat(129);
    let bad_payloads: Vec<(String, &str)> = vec![
        (
            telemetry_report(pane_id, "claude", 1_000, r#""not an object""#),
            "telemetry must be an object",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                r#"{"source":"claude_code","sampled_at_unix_ms":1}"#,
            ),
            "missing version",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &format!(
                    r#"{{"version":2,"source":"claude_code","sampled_at_unix_ms":{sampled_at}}}"#
                ),
            ),
            "unsupported telemetry version: 2",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &format!(r#"{{"version":1,"sampled_at_unix_ms":{sampled_at}}}"#),
            ),
            "missing source",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                r#"{"version":1,"source":"claude_code"}"#,
            ),
            "missing sampled_at_unix_ms",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &sample_with("context_used_percent", "150"),
            ),
            "must be between 0 and 100",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &sample_with("context_used_percent", "-1"),
            ),
            "must be between 0 and 100",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &sample_with("thinking_enabled", r#""yes""#),
            ),
            "must be a boolean",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                &format!(
                    r#"{{"version":1,"source":"claude_code","sampled_at_unix_ms":{sampled_at},"model":"{long_model}"}}"#
                ),
            ),
            "exceeds 128",
        ),
        (
            telemetry_report(
                pane_id,
                "claude",
                1_000,
                // The wire form of a control-carried source: the JSON
                // escape parses to a real newline at the door. PM-040
                // renamed the refusal (control or invisible format
                // characters) but must keep refusing controls.
                r#"{"version":1,"source":"claude\ncode","sampled_at_unix_ms":1}"#,
            ),
            "must not contain control or invisible format characters",
        ),
        (
            // No telemetry object at all.
            format!(
                r#"{{"id":"t-1","method":"pane.report_agent_telemetry","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1000,"source":"par-mux:test"}}}}"#
            ),
            "missing telemetry",
        ),
    ];
    for (line, expected) in bad_payloads {
        let (reply, _) = handle_report(&line, &tree);
        assert!(reply.contains("error"), "error-replied: {reply}");
        assert!(
            reply.contains(expected),
            "expected `{expected}` in: {reply}"
        );
    }
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        !pane.metadata().contains_key("agent"),
        "rejection writes nothing"
    );
    assert!(pane.telemetry.is_none());
    assert!(
        !pane.metadata().contains_key("agent_seq"),
        "not even the sequence stamp — a rejection must not poison ordering (SEC-105)"
    );
}

#[test]
fn telemetry_percents_round_to_integers_like_the_hub() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, _) = handle_report(
        &telemetry_report(
            pane_id,
            "claude",
            1_000,
            &sample_with("context_used_percent", "63.6"),
        ),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    let stored: serde_json::Value = stored_telemetry_json(pane, "stored");
    assert_eq!(
        stored["context_used_percent"], 64,
        "63.6 rounds away from zero, hub-style"
    );
}

#[test]
fn release_clears_telemetry_with_the_claim() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "claude", "working", 1_000), &tree);
    handle_report(
        &telemetry_report(
            pane_id,
            "claude",
            2_000,
            &sample_telemetry(now_unix_ms() - 60_000),
        ),
        &tree,
    );
    let release = format!(
        r#"{{"id":"t-9","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":3000,"source":"par-mux:test"}}}}"#
    );
    let (reply, _) = handle_report(&release, &tree);
    assert!(reply.contains(r#""result":"ok""#), "released: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        pane.telemetry.is_none(),
        "a dead agent's telemetry left with its claim"
    );
}

#[test]
fn telemetry_from_a_different_agent_never_takes_over_the_claim() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "pi", "working", 1_000), &tree);
    let (reply, notification) = handle_report(
        &telemetry_report(
            pane_id,
            "claude",
            2_000,
            &sample_telemetry(now_unix_ms() - 60_000),
        ),
        &tree,
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "mismatched agent dropped silently, like the release guard: {reply}"
    );
    assert_eq!(notification, None, "a dropped report broadcasts nothing");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("pi"),
        "the live claim keeps its label"
    );
    assert!(
        pane.telemetry.is_none(),
        "a foreign agent's telemetry never attaches"
    );
}

/// The roster reader's half of absent-beats-stale: a stored sample
/// aged past the window serves nothing, so the row loses its telemetry
/// token without any write (fabricated state — the write side would
/// never let this sample land).
#[test]
fn fresh_telemetry_serving_drops_aged_samples() {
    let (tree, pane_id) = tree_with_pane();
    {
        let mut guard = tree.lock();
        let pane = guard.pane_mut(pane_id).expect("pane exists");
        pane.set_metadata("agent", "kimi");
        pane.telemetry = Some(StoredTelemetry::new(
            r#"{"version":1,"source":"claude_code"}"#,
            now_unix_ms() - 2 * 3_600_000,
        ));
    }
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        fresh_telemetry_b64(pane.telemetry.as_ref()),
        None,
        "an aged sample is served as absent"
    );
}

/// ARC-113: the roster token is encoded once, when the report is
/// accepted. A fresh read serves the stored string itself — no JSON
/// parse, no re-encode — and it is the canonical blob's base64.
#[test]
fn telemetry_token_is_encoded_once() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, _) = handle_report(
        &telemetry_report(pane_id, "claude", 1_000, &sample_telemetry(now_unix_ms())),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    let stored = pane.telemetry.as_ref().expect("stored");
    let served = fresh_telemetry_b64(Some(stored)).expect("fresh");
    assert!(
        std::ptr::eq(served, stored.canonical_b64.as_str()),
        "the roster serves the stored token, not a fresh encoding"
    );
    let params: serde_json::Value = serde_json::from_str(&format!(
        r#"{{"telemetry":{}}}"#,
        sample_telemetry(stored.sampled_at_unix_ms)
    ))
    .unwrap();
    let (canonical, _) = parse_telemetry_object(&params).unwrap();
    assert_eq!(
        served,
        base64::engine::general_purpose::STANDARD.encode(canonical),
        "the token is the canonical blob's base64, byte-identical to before"
    );
}

#[test]
fn telemetry_report_for_a_missing_pane_errors() {
    let (tree, _) = tree_with_pane();
    let (reply, _) = handle_report(
        &telemetry_report(PaneId(99), "claude", 1, &sample_telemetry(now_unix_ms())),
        &tree,
    );
    assert!(reply.contains("no such pane"), "{reply}");
}

/// A state report from a named source — the shape every shipped
/// reporter uses (`par-mux:claude:session-hook`, `par-mux:pi`, …).
fn sourced_state_report(pane: PaneId, agent: &str, state: &str, seq: u64, source: &str) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"{agent}","state":"{state}","seq":{seq},"source":"{source}"}}}}"#
    )
}

#[test]
fn a_report_from_a_new_source_is_not_stale_against_another_sources_clock() {
    let (tree, pane_id) = tree_with_pane();

    // The two clocks the shipped reporters actually send: the
    // claude/codex/grok session hooks stamp `time.time_ns()`
    // (~1.8e18) while the pi/omp extensions stamp `Date.now()*1000`
    // (~1.8e15) — three orders of magnitude apart. Against one
    // per-pane stamp the pi report is always `<=` stored and dies.
    let claude_seq = 1_790_000_000_000_000_000_u64;
    let (_, first) = handle_report(
        &sourced_state_report(
            pane_id,
            "claude",
            "working",
            claude_seq,
            "par-mux:claude:session-hook",
        ),
        &tree,
    );
    assert!(first.is_some(), "the claude report broadcasts");

    let pi_seq = 1_790_000_000_000_000_u64;
    let (reply, second) = handle_report(
        &sourced_state_report(pane_id, "pi", "blocked", pi_seq, "par-mux:pi"),
        &tree,
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "accepted, not error-replied: {reply}"
    );
    assert_eq!(
        second,
        Some(TmuxNotification::AgentStateChanged {
            pane_id: pane_id.to_string(),
            agent: "pi".to_string(),
            state: "blocked".to_string(),
            source: "hook".to_string(),
            ws: tree
                .lock()
                .workspace_of_pane(pane_id)
                .map(|w| w.to_string())
                .unwrap_or_default(),
            msg: String::new(),
        }),
        "the pi report took the pane despite the smaller clock"
    );
    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent").map(String::as_str),
            Some("pi"),
            "pi owns the pane: {:?}",
            pane.metadata()
        );
    }

    // Staleness still orders reports WITHIN a source: the same pi
    // seq again is a duplicate, and the smaller of two pi seqs is
    // old news.
    for stale_pi in [pi_seq, pi_seq - 1] {
        let (_, duplicate) = handle_report(
            &sourced_state_report(pane_id, "pi", "working", stale_pi, "par-mux:pi"),
            &tree,
        );
        assert_eq!(duplicate, None, "pi seq {stale_pi} must not broadcast");
    }
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_state").map(String::as_str),
        Some("blocked"),
        "the duplicate pi reports wrote nothing"
    );

    // And the claude bucket survived the pi interlude: a fresh claude
    // report above its own last seq is still accepted.
    drop(guard);
    let (_, third) = handle_report(
        &sourced_state_report(
            pane_id,
            "claude",
            "idle",
            claude_seq + 1,
            "par-mux:claude:session-hook",
        ),
        &tree,
    );
    assert!(third.is_some(), "the claude bucket was not reset by pi");
}

#[test]
fn reports_with_an_invalid_state_or_label_are_rejected_without_broadcast() {
    let (tree, pane_id) = tree_with_pane();

    // A state outside herdr's fixed set — stored today, misparsed by
    // every consumer of the space-split roster line.
    let (reply, notification) =
        handle_report(&state_report(pane_id, "kimi", "waiting", 1_000), &tree);
    assert!(
        reply.contains("invalid state"),
        "a state outside the set is an error: {reply}"
    );
    assert_eq!(notification, None);

    // A label containing whitespace breaks the broadcast shape the
    // same way.
    let (reply, notification) = handle_report(
        &state_report(pane_id, "claude code", "working", 1_000),
        &tree,
    );
    assert!(
        reply.contains("invalid agent label") && reply.contains("error"),
        "a label with inner whitespace is an error: {reply}"
    );
    assert_eq!(notification, None);

    // SEC-212: a bidi override in the label would reorder the roster
    // text every render client paints.
    let (reply, notification) = handle_report(
        &state_report(pane_id, "kimi\u{202E}", "working", 1_000),
        &tree,
    );
    assert!(
        reply.contains("error") && reply.contains("invalid agent label"),
        "a label with a bidi override is an error: {reply}"
    );
    assert_eq!(notification, None);

    // The injection shape: agent, state, and source are interpolated
    // verbatim into `%agent-state-changed`, so a newline in any of
    // them forges a control-mode line every attached client parses.
    // The JSON wire form carries the newline escaped (\\n in the raw
    // line, a real \n once decoded).
    let forged = [
        format!(
            r#"{{"id":"f1","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"x\n%exit","state":"working","seq":1000,"source":"par-mux:test"}}}}"#
        ),
        format!(
            r#"{{"id":"f2","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working\n%exit","seq":1000,"source":"par-mux:test"}}}}"#
        ),
        format!(
            r#"{{"id":"f3","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working","seq":1000,"source":"par-mux:pi\n%exit"}}}}"#
        ),
    ];
    for report in &forged {
        let (reply, notification) = handle_report(report, &tree);
        assert!(
            reply.contains("error") && !reply.contains("\"result\":\"ok\""),
            "a forged field is an error, not a silent ok: {reply}"
        );
        assert_eq!(
            notification, None,
            "no notification — nothing that could carry a forged line to a client"
        );
    }

    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert!(
            !pane.metadata().contains_key("agent"),
            "the rejected reports wrote nothing: {:?}",
            pane.metadata()
        );
    }

    // The pane is not poisoned: a valid report at the same seq is
    // still accepted afterward.
    let (_, notification) = handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);
    assert!(notification.is_some(), "a valid report still lands");

    // ZWJ is invisible: an agent label has no emoji or Indic text to join,
    // and `a<ZWJ>b` would read as `ab` in the roster (PM-057).
    let (reply, notification) = handle_report(
        &state_report(pane_id, "a\u{200D}b", "working", 2_000),
        &tree,
    );
    assert!(
        reply.contains("invalid agent label"),
        "a ZWJ label is refused: {reply}"
    );
    assert_eq!(notification, None, "a ZWJ label is not broadcast");
}

/// SEC-105: free-text report values are bounded — an oversized label,
/// source, identity field, blocked reason, or resume argv is rejected
/// with an error and writes nothing, keeping pane metadata and the
/// persisted state file bounded per pane.
#[test]
fn oversized_report_values_are_rejected_without_broadcast() {
    let (tree, pane_id) = tree_with_pane();
    let oversized = "x".repeat(MAX_REPORT_VALUE_LEN + 1);

    // Every persisted free-text field, one report per field.
    let oversized_reports = [
        format!(
            r#"{{"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"{oversized}","state":"working","seq":1000}}}}"#
        ),
        format!(
            r#"{{"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working","seq":1000,"source":"{oversized}"}}}}"#
        ),
        format!(
            r#"{{"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working","seq":1000,"agent_session_id":"{oversized}"}}}}"#
        ),
        format!(
            r#"{{"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"blocked","seq":1000,"message":"{oversized}"}}}}"#
        ),
        format!(
            r#"{{"method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"kimi","seq":1000,"agent_session_path":"{oversized}"}}}}"#
        ),
        format!(
            r#"{{"method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"kimi","seq":1000,"agent_session_id":"ok","session_resume_argv":["pi","{oversized}"]}}}}"#
        ),
    ];
    for report in &oversized_reports {
        let (reply, notification) = handle_report(report, &tree);
        assert!(
            reply.contains("error") && reply.contains("exceeds"),
            "an oversized value is an error naming the budget: {reply}"
        );
        assert_eq!(notification, None, "nothing is broadcast for a rejection");
    }

    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert!(
            !pane.metadata().contains_key("agent"),
            "the rejected reports wrote nothing: {:?}",
            pane.metadata()
        );
    }

    // The pane is not poisoned: a valid report at the same seq still
    // lands.
    let (_, notification) = handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);
    assert!(notification.is_some(), "a valid report still lands");
}

#[test]
fn stale_sequence_reports_are_dropped_without_write_or_broadcast() {
    let (tree, pane_id) = tree_with_pane();
    let (_, first) = handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);
    assert!(first.is_some(), "the in-order report broadcasts");

    // An older report and an equal one: both dropped.
    for stale_seq in [999_u64, 1_000] {
        let (reply, notification) =
            handle_report(&state_report(pane_id, "kimi", "blocked", stale_seq), &tree);
        assert!(
            reply.contains(r#""result":"stale""#),
            "dropped is not an error, and names itself: {reply}"
        );
        assert_eq!(notification, None, "seq {stale_seq} must not broadcast");
    }

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_state").map(String::as_str),
        Some("working"),
        "the stale reports wrote nothing"
    );
    assert_eq!(
        pane.metadata().get("agent_seq").map(String::as_str),
        Some("1000"),
        "the sequence stamp did not move backwards"
    );
}

#[test]
fn unknown_state_is_never_written_or_broadcast() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, notification) =
        handle_report(&state_report(pane_id, "kimi", "unknown", 1_000), &tree);

    assert!(
        reply.contains(r#""result":"ok""#),
        "not an error either: {reply}"
    );
    assert_eq!(notification, None, "'unknown' is the absence of a claim");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        !pane.metadata().contains_key("agent_state"),
        "'unknown' must not be written: {:?}",
        pane.metadata()
    );
}

#[test]
fn malformed_reports_and_unknown_methods_error() {
    let (tree, pane_id) = tree_with_pane();

    let (reply, _) = handle_report("this is not json", &tree);
    assert!(reply.contains("invalid JSON"), "{reply}");

    let (reply, _) = handle_report(
        &format!(r#"{{"id":2,"method":"pane.no_such","params":{{"pane_id":"{pane_id}"}}}}"#),
        &tree,
    );
    assert!(reply.contains("unknown method"), "{reply}");

    let (reply, _) = handle_report(
        &state_report(PaneId(9_999), "kimi", "working", 1_000),
        &tree,
    );
    assert!(reply.contains("no such pane"), "{reply}");

    // A pane id herdr-shaped but unparsable, and a missing seq.
    let (reply, _) = handle_report(
        r#"{"id":3,"method":"pane.report_agent","params":{"pane_id":"zero","agent":"kimi","state":"working","seq":1}}"#,
        &tree,
    );
    assert!(reply.contains("bad pane_id"), "{reply}");
    let (reply, _) = handle_report(
        &format!(
            r#"{{"id":4,"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working"}}}}"#
        ),
        &tree,
    );
    assert!(reply.contains("missing seq"), "{reply}");
}

/// PM-058: pane existence is checked before the `unknown` short-circuit.
#[test]
fn an_unknown_state_report_for_a_missing_pane_errors_like_any_other_state() {
    let (tree, _) = tree_with_pane();
    for state in ["unknown", "working"] {
        let (reply, notification) =
            handle_report(&state_report(PaneId(9_999), "kimi", state, 1_000), &tree);
        assert!(reply.contains("no such pane"), "{state}: {reply}");
        assert_eq!(notification, None);
    }
}

/// PM-059: a state report never lands a claim on a held-dead pane.
#[test]
fn a_state_report_for_a_dead_pane_is_refused() {
    let (tree, pane_id) = tree_with_pane();
    tree.lock().pane_mut(pane_id).expect("pane").mark_dead();
    let (reply, notification) =
        handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);
    assert!(reply.contains("has exited"), "{reply}");
    assert_eq!(notification, None);
    assert!(
        tree.lock()
            .pane(pane_id)
            .expect("pane")
            .agent_claim()
            .is_none(),
        "no claim was written"
    );
}

/// PM-017: a report dropped for a stale seq says so, so a hook that sent
/// a clock too coarse to order two reports can see the drop.
#[test]
fn a_stale_state_report_replies_stale_and_writes_nothing() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, _) = handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let (reply, notification) =
        handle_report(&state_report(pane_id, "kimi", "blocked", 1_000), &tree);
    assert!(reply.contains(r#""result":"stale""#), "{reply}");
    assert_eq!(notification, None);
    assert_eq!(
        tree.lock()
            .pane(pane_id)
            .expect("pane")
            .metadata()
            .get("agent_state")
            .map(String::as_str),
        Some("working"),
        "the dropped report wrote nothing"
    );
}

/// PM-049: the request id is echoed byte-identical through both entry
/// points, and an id that is not a string, integer, or null is refused.
#[test]
fn the_request_id_echoes_byte_identical_and_non_scalar_ids_are_refused() {
    let (tree, pane_id) = tree_with_pane();
    let bound = pane_id;
    let body = format!(
        r#""method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working","seq":1}}"#
    );
    for id in ["18446744073709551616", "-3", "null", r#""a-1""#, "0"] {
        let line = format!(r#"{{"id":{id},{body}}}"#);
        for (entry, reply) in [
            ("handle_report", handle_report(&line, &tree).0),
            (
                "handle_report_for",
                handle_report_for(bound, &line, &tree).0,
            ),
        ] {
            assert!(
                reply.contains(&format!(r#""id":{id},"#))
                    || reply.contains(&format!(r#""id":{id}}}"#)),
                "{entry}: id {id} must echo verbatim: {reply}"
            );
        }
    }
    for id in ["{}", r#"{"a":1}"#, "[1]", "1.5", "true"] {
        let line = format!(r#"{{"id":{id},{body}}}"#);
        for (entry, reply) in [
            ("handle_report", handle_report(&line, &tree).0),
            (
                "handle_report_for",
                handle_report_for(bound, &line, &tree).0,
            ),
        ] {
            assert!(
                reply.contains("invalid id") && !reply.contains(r#""result""#),
                "{entry}: id {id} must be refused: {reply}"
            );
        }
    }
}

/// PM-057: invisible format characters and id-like text are refused as an
/// agent label, as the error text promises.
#[test]
fn an_agent_label_with_invisible_or_id_like_text_is_refused() {
    let (tree, pane_id) = tree_with_pane();
    for cp in [
        '\u{00AD}',
        '\u{034F}',
        '\u{180E}',
        '\u{2060}',
        '\u{200C}',
        '\u{200D}',
        '\u{3164}',
        '\u{E0041}',
    ] {
        let label = format!("clau{cp}de");
        let (reply, notification) =
            handle_report(&state_report(pane_id, &label, "working", 1_000), &tree);
        assert!(
            reply.contains("invalid agent label"),
            "U+{:04X} must be refused: {reply}",
            cp as u32
        );
        assert_eq!(notification, None);
    }
    for label in ["%1", "$0", "@2", "+3"] {
        let (reply, _) = handle_report(&state_report(pane_id, label, "working", 1_000), &tree);
        assert!(reply.contains("agent label"), "{label}: {reply}");
    }
    assert!(
        tree.lock()
            .pane(pane_id)
            .expect("pane")
            .agent_claim()
            .is_none(),
        "no refused label wrote a claim"
    );
    // Ordinary labels still land. PM-025's shared allow-list refuses a
    // sigil anywhere in the label (a%1), not just at the start.
    for label in ["claude", "claude-code"] {
        let (reply, _) = handle_report(&state_report(pane_id, label, "working", 2_000), &tree);
        assert!(
            reply.contains(r#""result""#) && !reply.contains("error"),
            "{label}: {reply}"
        );
    }
}

/// PM-048: a present-but-wrongly-typed `seq` names the received value and
/// says integer; only an absent `seq` reads as missing.
#[test]
fn a_wrongly_typed_seq_is_not_reported_as_missing() {
    let (tree, pane_id) = tree_with_pane();
    for raw in ["-1", "1.5", "\"7\"", "18446744073709551616", "null", "[1]"] {
        let (reply, _) = handle_report(
            &format!(
                r#"{{"id":4,"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"kimi","state":"working","seq":{raw}}}}}"#
            ),
            &tree,
        );
        assert!(
            reply.contains("seq") && reply.contains("integer") && !reply.contains("missing"),
            "seq {raw}: {reply}"
        );
        assert!(
            reply.contains("got"),
            "the reply names the received value for seq {raw}: {reply}"
        );
    }
}

#[test]
fn session_report_after_a_state_report_broadcasts_the_known_state() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "kimi", "working", 1_000), &tree);

    let report = format!(
        r#"{{"id":"t-2","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"kimi","seq":2000,"agent_session_id":"s-2"}}}}"#
    );
    let (_, notification) = handle_report(&report, &tree);
    assert_eq!(
        notification,
        Some(TmuxNotification::AgentStateChanged {
            pane_id: pane_id.to_string(),
            agent: "kimi".to_string(),
            state: "working".to_string(),
            source: "hook".to_string(),
            ws: tree
                .lock()
                .workspace_of_pane(pane_id)
                .map(|w| w.to_string())
                .unwrap_or_default(),
            msg: String::new(),
        })
    );
}

/// The pi/omp session-report shape: path-preferred, id dropped — what
/// the shipped par-term assets actually send (`currentSessionRef`).
fn session_report(
    pane: PaneId,
    agent: &str,
    session_path: &str,
    resume_argv: Option<&str>,
    seq: u64,
) -> String {
    let argv = match resume_argv {
        Some(argv) => format!(r#","session_resume_argv":{argv}"#),
        None => String::new(),
    };
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent_session","params":{{"pane_id":"{pane}","agent":"{agent}","seq":{seq},"source":"par-mux:test","session_start_source":"startup","agent_session_path":"{session_path}"{argv}}}}}"#
    )
}

#[test]
fn a_path_only_session_report_is_accepted() {
    let (tree, pane_id) = tree_with_pane();

    let (reply, _) = handle_report(
        &session_report(pane_id, "pi", "/tmp/pi-session.jsonl", None, 1_000),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata()
            .get("agent_session_path")
            .map(String::as_str),
        Some("/tmp/pi-session.jsonl")
    );
    assert_eq!(
        pane.metadata()
            .get("agent_session_start_source")
            .map(String::as_str),
        Some("startup"),
        "the fields only a session report carries must land"
    );
    assert!(
        !pane.metadata().contains_key("agent_session_id"),
        "a path-only report writes no id: {:?}",
        pane.metadata()
    );
}

#[test]
fn a_session_report_with_neither_ref_errors() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, _) = handle_report(
        &format!(
            r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"pi","seq":1000}}}}"#
        ),
        &tree,
    );
    assert!(
        reply.contains("missing agent_session_id or agent_session_path"),
        "{reply}"
    );
}

#[test]
fn resume_argv_is_stored_verbatim_and_held_while_the_session_holds() {
    let (tree, pane_id) = tree_with_pane();

    let (reply, _) = handle_report(
        &session_report(
            pane_id,
            "pi",
            "/tmp/pi-session.jsonl",
            Some(r#"["pi","--session","/tmp/pi-session.jsonl"]"#),
            1_000,
        ),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    {
        let guard = tree.lock();
        let pane = guard.pane(pane_id).expect("pane exists");
        assert_eq!(
            pane.metadata().get("agent_resume_argv").map(String::as_str),
            Some(r#"["pi","--session","/tmp/pi-session.jsonl"]"#),
            "stored verbatim as a JSON argv"
        );
    }

    // A later report for the SAME session without one keeps the stored
    // invocation — the asset resent everything it knows, minus this.
    handle_report(
        &session_report(pane_id, "pi", "/tmp/pi-session.jsonl", None, 2_000),
        &tree,
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_resume_argv").map(String::as_str),
        Some(r#"["pi","--session","/tmp/pi-session.jsonl"]"#),
        "same session, no fresh invocation: the stored one holds"
    );
}

#[test]
fn a_new_session_without_an_invocation_clears_the_stale_one() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(
        &session_report(
            pane_id,
            "pi",
            "/tmp/pi-old.jsonl",
            Some(r#"["pi","--session","/tmp/pi-old.jsonl"]"#),
            1_000,
        ),
        &tree,
    );

    // The pane moved to a different session and reported no invocation
    // for it: resuming the OLD session's argv would resume the wrong
    // session — the failure mode worse than no entry.
    handle_report(
        &session_report(pane_id, "pi", "/tmp/pi-new.jsonl", None, 2_000),
        &tree,
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata()
            .get("agent_session_path")
            .map(String::as_str),
        Some("/tmp/pi-new.jsonl")
    );
    assert!(
        !pane.metadata().contains_key("agent_resume_argv"),
        "the old session's invocation left with the old session: {:?}",
        pane.metadata()
    );
}

#[test]
fn malformed_resume_argv_errors_without_writing() {
    let (tree, pane_id) = tree_with_pane();
    let (reply, _) = handle_report(
        &session_report(
            pane_id,
            "pi",
            "/tmp/pi-session.jsonl",
            Some(r#""pi --session x""#),
            1_000,
        ),
        &tree,
    );
    assert!(
        reply.contains("session_resume_argv must be an array of strings"),
        "{reply}"
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        !pane.metadata().contains_key("agent_resume_argv"),
        "a rejected report writes nothing: {:?}",
        pane.metadata()
    );
}

/// A release report (`pane.release_agent`, herdr's SessionEnd shape):
/// the agent that claimed the pane announces it is gone. The claim —
/// state, hook authority, blocked reason, and session identity — is
/// cleared and the removal is broadcast, so the roster drops the pane
/// instead of showing a dead agent "working" forever.
#[test]
fn a_release_clears_state_identity_and_authority_and_broadcasts_the_removal() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "pi", "working", 1_000), &tree);
    handle_report(
        &session_report(pane_id, "pi", "/tmp/pi-session.jsonl", None, 1_100),
        &tree,
    );

    let release = format!(
        r#"{{"id":"t-3","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"pi","seq":1200,"source":"par-mux:test"}}}}"#
    );
    let (reply, notification) = handle_report(&release, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    assert_eq!(
        notification,
        Some(TmuxNotification::AgentReleased {
            pane_id: pane_id.to_string(),
            agent: "pi".to_string(),
        }),
        "the removal is broadcast"
    );

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    for key in [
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
    ] {
        assert!(
            !pane.metadata().contains_key(key),
            "release cleared {key}: {:?}",
            pane.metadata()
        );
    }
    assert!(
        pane.seq_by_source.is_empty(),
        "release cleared the per-source sequence stamps"
    );
}

/// A release keeps the host probe's project attribution: the project is
/// the pane's own directory, not the agent's claim, so a /clear-shaped
/// SessionEnd→release→SessionStart(clear) cycle must not blank the roster
/// project for a probe cycle (Paul's 2026-11-27 report — every /clear
/// blanked the side panel's project line until the next 30s sweep).
#[test]
fn a_release_keeps_the_host_probe_project() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "claude", "working", 1_000), &tree);
    {
        let mut guard = tree.lock();
        let pane = guard.pane_mut(pane_id).expect("pane exists");
        // Current-time stamps: the roster token ages fields older than the
        // freshness window, so a probe-fresh sample is what survives.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0);
        pane.host_telemetry = Some(crate::mux::host_probe::HostTelemetry {
            disk_free_percent: Some(crate::mux::host_probe::Stamped {
                value: 42,
                sampled_at_unix_ms: now,
            }),
            git_branch: None,
            git_dirty: None,
            project: Some(crate::mux::host_probe::Stamped {
                value: "par-term-emu-core-rust".to_string(),
                sampled_at_unix_ms: now,
            }),
        });
    }

    let release = format!(
        r#"{{"id":"t-2","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1200,"source":"par-mux:test"}}}}"#
    );
    let (reply, notification) = handle_report(&release, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    assert_eq!(
        notification,
        Some(TmuxNotification::AgentReleased {
            pane_id: pane_id.to_string(),
            agent: "claude".to_string(),
        }),
        "the release itself still broadcasts"
    );

    // The full /clear cycle: the SessionStart(clear) report re-keys the
    // claim right after the release.
    let rekey = format!(
        r#"{{"id":"t-3","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1300,"session_start_source":"clear","agent_session_id":"s-2","session_resume_argv":["claude","--resume","s-2"]}}}}"#
    );
    let (rekey_reply, _) = handle_report(&rekey, &tree);
    assert!(
        rekey_reply.contains(r#""result":"ok""#),
        "re-keyed: {rekey_reply}"
    );

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    let project = pane
        .host_telemetry
        .as_ref()
        .and_then(|telemetry| telemetry.project.as_ref())
        .map(|stamped| stamped.value.as_str());
    assert_eq!(
        project,
        Some("par-term-emu-core-rust"),
        "the host-attributed project survives a release and re-claim"
    );
    // The wire level the roster row actually serves: the fresh
    // host_telemetry token carries the project the client renders.
    let token = crate::mux::host_probe::fresh_host_telemetry_b64(pane.host_telemetry.as_ref())
        .expect("the fresh token survives too");
    use base64::Engine as _;
    let json: serde_json::Value = serde_json::from_slice(
        &base64::engine::general_purpose::STANDARD
            .decode(token)
            .expect("the token is standard base64"),
    )
    .expect("the token is canonical JSON");
    assert_eq!(
        json["project"]["value"].as_str(),
        Some("par-term-emu-core-rust"),
        "the roster row's host_telemetry token carries the project"
    );
}

/// A release naming a different agent than the pane's claim is a no-op:
/// a stale claude hook must not wipe a live pi claim (herdr's authority
/// match, on the label).
#[test]
fn a_release_from_a_different_agent_is_a_no_op() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "pi", "working", 1_000), &tree);

    let release = format!(
        r#"{{"id":"t-2","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"claude","seq":2000,"source":"par-mux:test"}}}}"#
    );
    let (reply, notification) = handle_report(&release, &tree);
    assert!(
        reply.contains(r#""result":"ok""#),
        "politely accepted: {reply}"
    );
    assert_eq!(notification, None, "nothing was released");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent_state").map(String::as_str),
        Some("working"),
        "the live claim is intact"
    );
}

/// A release below the last accepted sequence number is dropped by the
/// same monotonic rule as every other report — a late release must not
/// wipe a newer claim.
#[test]
fn a_stale_release_is_dropped() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "pi", "working", 1_000), &tree);

    let release = format!(
        r#"{{"id":"t-2","method":"pane.release_agent","params":{{"pane_id":"{pane_id}","agent":"pi","seq":900,"source":"par-mux:test"}}}}"#
    );
    let (reply, notification) = handle_report(&release, &tree);
    assert!(
        reply.contains(r#""result":"ok""#),
        "dropped, not errored: {reply}"
    );
    assert_eq!(notification, None);
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        pane.metadata().contains_key("agent_state"),
        "the claim survives a stale release"
    );
}

/// A session report that moves the pane to a DIFFERENT agent clears the
/// previous agent's state instead of rebroadcasting it under the new
/// label — pi's idle must not become claude's hook claim.
#[test]
fn a_session_report_that_relabels_the_pane_clears_the_previous_agents_state() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(&state_report(pane_id, "pi", "idle", 1_000), &tree);

    let (reply, notification) = handle_report(
        &session_report(pane_id, "claude", "/tmp/claude-session", None, 1_100),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    assert_eq!(
        notification, None,
        "the previous agent's state is not rebroadcast under the new label"
    );

    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("claude"),
        "the new label is recorded"
    );
    for key in ["agent_state", "agent_state_source", "agent_message"] {
        assert!(
            !pane.metadata().contains_key(key),
            "pi's {key} did not survive the relabel: {:?}",
            pane.metadata()
        );
    }
}

// --- pane.report_agent_session_cwd: the muse arm's cwd-resolved reports ---

#[cfg(unix)]
use crate::mux::layout::SplitDirection;

/// A live pane whose OSC 7 report names `dir` locally — the cwd a muse
/// hook would carry. The report must name an existing directory for the
/// daemon's resolution to see it.
#[cfg(unix)]
fn tree_with_pane_in_cwd(dir: &std::path::Path) -> (Arc<Mutex<MuxTree>>, PaneId) {
    let (tree, pane_id) = tree_with_pane();
    // audit SEC-005: OSC 7 tracking is opt-in by default; this fixture opts in
    tree.lock()
        .pane(pane_id)
        .expect("pane exists")
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.lock()
        .pane(pane_id)
        .expect("pane exists")
        .terminal()
        .write()
        .process(format!("\x1b]7;file://{}\x1b\\", dir.display()).as_bytes());
    (tree, pane_id)
}

/// The muse reporter's wire form: no pane_id anywhere — the daemon
/// resolves the pane from `cwd`.
#[cfg(unix)]
fn cwd_report(cwd: &std::path::Path, agent: &str, session: &str, seq: u64) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent_session_cwd","params":{{"agent":"{agent}","agent_session_id":"{session}","cwd":"{}","source":"par-mux:muse","seq":{seq}}}}}"#,
        cwd.display()
    )
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_claims_the_pane_running_in_that_directory() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, pane_id) = tree_with_pane_in_cwd(dir.path());

    let (reply, notification) = handle_report(&cwd_report(dir.path(), "muse", "m-1", 1_000), &tree);

    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("muse")
    );
    assert_eq!(
        pane.metadata().get("agent_session_id").map(String::as_str),
        Some("m-1")
    );
    // Session reports carry no state, so a pane without a prior state
    // report broadcasts nothing (the rebroadcast reads claim.state).
    assert!(notification.is_none());
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_without_a_matching_pane_is_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    // No OSC 7: the pane's cwd is the test process's cwd, not the report's.
    let (tree, _pane_id) = tree_with_pane();

    let (reply, notification) = handle_report(&cwd_report(dir.path(), "muse", "m-1", 1_000), &tree);

    assert!(reply.contains(r#""error""#), "no pane, no claim: {reply}");
    assert!(reply.contains("no pane running in"), "{reply}");
    assert!(notification.is_none());
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_never_steals_a_different_agents_claim() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, pane_id) = tree_with_pane_in_cwd(dir.path());
    // The pane is kimi's: a muse report on the same directory must not
    // touch it, through any tier.
    handle_report(
        &format!(
            r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"kimi","agent_session_id":"k-1","seq":100,"source":"par-mux:test"}}}}"#
        ),
        &tree,
    );

    let (reply, _) = handle_report(&cwd_report(dir.path(), "muse", "m-1", 1_000), &tree);

    assert!(
        reply.contains(r#""error""#),
        "claimed panes are not candidates: {reply}"
    );
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(
        pane.metadata().get("agent").map(String::as_str),
        Some("kimi")
    );
    assert_eq!(
        pane.metadata().get("agent_session_id").map(String::as_str),
        Some("k-1")
    );
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_prefers_the_pane_already_claimed_by_the_agent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, first) = tree_with_pane_in_cwd(dir.path());
    let second = {
        let mut guard = tree.lock();
        guard
            .split_pane(first, SplitDirection::Vertical, 0.5, Some("echo muse"))
            .expect("split spawns")
    };
    // Feed the second pane's OSC 7 too, so both live in the report's
    // directory.
    tree.lock()
        .pane(second)
        .expect("pane exists")
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.lock()
        .pane(second)
        .expect("pane exists")
        .terminal()
        .write()
        .process(format!("\x1b]7;file://{}\x1b\\", dir.path().display()).as_bytes());
    handle_report(
        &format!(
            r#"{{"id":"t-1","method":"pane.report_agent_session","params":{{"pane_id":"{first}","agent":"muse","agent_session_id":"m-old","seq":100,"source":"par-mux:test"}}}}"#
        ),
        &tree,
    );

    // A fresh session id resolves to the pane muse already owns, not the
    // unclaimed muse-named sibling.
    let (reply, _) = handle_report(&cwd_report(dir.path(), "muse", "m-new", 1_000), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");

    let guard = tree.lock();
    assert_eq!(
        guard
            .pane(first)
            .expect("first")
            .metadata()
            .get("agent_session_id")
            .map(String::as_str),
        Some("m-new")
    );
    assert!(
        guard
            .pane(second)
            .expect("second")
            .metadata()
            .get("agent")
            .is_none(),
        "the unclaimed sibling stays unclaimed"
    );
}

#[cfg(unix)]
#[test]
fn an_agent_named_spawn_wins_over_an_unclaimed_shell_pane_in_the_same_cwd() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, shell) = tree_with_pane_in_cwd(dir.path());
    let muse_pane = {
        let mut guard = tree.lock();
        guard
            .split_pane(shell, SplitDirection::Vertical, 0.5, Some("echo muse"))
            .expect("split spawns")
    };
    tree.lock()
        .pane(muse_pane)
        .expect("pane exists")
        .terminal()
        .write()
        .set_accept_osc7(true);
    tree.lock()
        .pane(muse_pane)
        .expect("pane exists")
        .terminal()
        .write()
        .process(format!("\x1b]7;file://{}\x1b\\", dir.path().display()).as_bytes());

    let (reply, _) = handle_report(&cwd_report(dir.path(), "muse", "m-1", 1_000), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");

    let guard = tree.lock();
    assert_eq!(
        guard
            .pane(muse_pane)
            .expect("muse pane")
            .metadata()
            .get("agent")
            .map(String::as_str),
        Some("muse"),
        "the spawn command naming the agent wins tier 2"
    );
    assert!(
        guard
            .pane(shell)
            .expect("shell pane")
            .metadata()
            .get("agent")
            .is_none(),
        "the bare shell pane stays unclaimed"
    );
}

#[test]
fn the_spawn_command_names_the_agent_as_a_word() {
    for command in [
        "muse",
        "/usr/local/bin/muse",
        "env RUST_BACKTRACE=1 muse",
        "muse-code",
    ] {
        assert!(
            super::report::names_agent(command, "muse"),
            "`{command}` names muse"
        );
    }
    for command in ["mymuse", "museum ticket", "amuse"] {
        assert!(
            !super::report::names_agent(command, "muse"),
            "`{command}` does not name muse"
        );
    }
}

/// A session report's v5 identity stamp (`agent_pid`) lands on the claim
/// only when the pid sits in the pane's real process tree — here the
/// pane's own child, which the tree walk always contains.
#[test]
#[cfg(unix)]
fn a_session_report_stamps_an_in_tree_agent_pid() {
    let (tree, pane_id) = tree_with_pane();
    let child = tree
        .lock()
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child") as i32;
    let report = format!(
        r#"{{"id":"t-v5a","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"pi","seq":3000,"source":"par-mux:test","agent_session_id":"s-v5","agent_pid":{child}}}}}"#
    );
    let (reply, _) = handle_report(&report, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let claim = guard.pane(pane_id).unwrap().agent_claim().expect("claimed");
    assert_eq!(claim.agent_pid, Some(child), "the in-tree stamp lands");
}

/// A stamp naming a process OUTSIDE the pane's tree never lands: the
/// daemon drops it, so a wrapper-shaped or forged ancestry cannot poison
/// identity liveness (the save gate falls back to label liveness).
#[test]
#[cfg(unix)]
fn a_session_report_drops_an_out_of_tree_agent_pid() {
    let (tree, pane_id) = tree_with_pane();
    let report = format!(
        r#"{{"id":"t-v5b","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"pi","seq":3001,"source":"par-mux:test","agent_session_id":"s-v5","agent_pid":999999}}}}"#
    );
    let (reply, _) = handle_report(&report, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let claim = guard.pane(pane_id).unwrap().agent_claim().expect("claimed");
    assert_eq!(claim.agent_pid, None, "the out-of-tree stamp never lands");
}

/// The stamp names the process owning the CURRENT identity: a state
/// report that re-keys the session id (the claude hook attaches it to
/// every prompt/notify/stop) clears the stamp — the pid belongs to the
/// old identity's process, and keeping it would mark the re-keyed claim
/// dead at the next save (card 01a1a765, reviewer finding F2).
#[test]
#[cfg(unix)]
fn a_state_report_that_rekeys_identity_clears_the_stamp() {
    let (tree, pane_id) = tree_with_pane();
    let child = tree
        .lock()
        .pane(pane_id)
        .unwrap()
        .child_pid()
        .expect("live pane child") as i32;
    let session_report = format!(
        r#"{{"id":"t-v5c","method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"pi","seq":3002,"source":"par-mux:test","agent_session_id":"s-old","agent_pid":{child}}}}}"#
    );
    let (reply, _) = handle_report(&session_report, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    {
        let guard = tree.lock();
        let claim = guard.pane(pane_id).unwrap().agent_claim().expect("claimed");
        assert_eq!(claim.agent_pid, Some(child), "control: the stamp landed");
    }
    // The state report re-keys the session id the claude hook attaches to
    // every state report.
    let state_report = format!(
        r#"{{"id":"t-v5d","method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"pi","seq":3003,"source":"par-mux:test","state":"working","agent_session_id":"s-new"}}}}"#
    );
    let (reply, _) = handle_report(&state_report, &tree);
    assert!(reply.contains(r#""result":"ok""#), "accepted: {reply}");
    let guard = tree.lock();
    let pane = guard.pane(pane_id).unwrap();
    let claim = pane.agent_claim().expect("claimed");
    assert_eq!(claim.session_id.as_deref(), Some("s-new"));
    assert_eq!(
        claim.agent_pid, None,
        "the stamp cleared with the identity it belonged to"
    );
}

/// PM-025: one label grammar for every entry point — the hook refuses
/// 'CLAUDE' (not a different agent from 'claude') and refuses
/// 'claude\n' instead of silently trimming it into a different label.
#[test]
fn hook_agent_labels_use_adopt_panes_grammar() {
    let (tree, pane_id) = tree_with_pane();
    for label in ["CLAUDE", " claude", "claude "] {
        let (reply, notification) =
            handle_report(&state_report(pane_id, label, "working", 3_000), &tree);
        assert!(
            reply.contains("invalid agent label"),
            "{label:?} must be refused by the grammar: {reply}"
        );
        assert_eq!(notification, None, "{label:?} is not broadcast");
    }
    // A trailing newline arrives JSON-escaped from a real hook; decoded,
    // it is refused rather than trimmed into a different label.
    {
        let label = "claude\\n";
        let (reply, notification) =
            handle_report(&state_report(pane_id, label, "working", 3_000), &tree);
        assert!(
            reply.contains("invalid agent label"),
            "{label:?} must be refused by the grammar: {reply}"
        );
        assert_eq!(notification, None, "{label:?} is not broadcast");
    }
    // The canonical spelling still works.
    let (reply, _) = handle_report(&state_report(pane_id, "claude", "working", 3_001), &tree);
    assert!(reply.contains(r#""result""#), "{reply}");
}

/// A tree with one session and two live panes, wrapped the way the server
/// holds one.
fn tree_with_two_panes() -> (Arc<Mutex<MuxTree>>, PaneId, PaneId) {
    let mut tree = MuxTree::new(Box::new(ShellPaneFactory::default()));
    let session = tree
        .new_session("hooks", 80, 24)
        .expect("test session spawns");
    let window = tree.session(session).expect("session exists").windows[0];
    let first = tree.window(window).expect("window exists").panes()[0];
    let second = tree
        .split_pane(
            first,
            crate::mux::layout::SplitDirection::Vertical,
            0.5,
            None,
        )
        .expect("test split spawns");
    (Arc::new(Mutex::new(tree)), first, second)
}

/// A session-report line carrying an explicit id: the resumed claude
/// shape (`session_start_source: resume` — a legitimate re-key).
fn session_report_id(pane: PaneId, agent: &str, id: &str, seq: u64) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent_session","params":{{"pane_id":"{pane}","agent":"{agent}","seq":{seq},"agent_session_id":"{id}","session_start_source":"resume","source":"par-mux:test"}}}}"#
    )
}

/// A state-report line that also carries a session id — the kimi shape
/// (identity rides state reports whenever the script knows one).
fn state_report_with_session(pane: PaneId, agent: &str, state: &str, id: &str, seq: u64) -> String {
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"{agent}","state":"{state}","seq":{seq},"agent_session_id":"{id}","source":"par-mux:test"}}}}"#
    )
}

/// The claim's `superseded` marker as the pane's metadata holds it — the
/// storage contract both the roster token and the persistence read.
fn claim_superseded_meta(guard: &MuxTree, pane: PaneId) -> Option<&str> {
    guard
        .pane(pane)
        .expect("pane exists")
        .metadata()
        .get("agent_superseded")
        .map(String::as_str)
}

/// The two-pane duplicate-claim setup: pane `a` claims claude session
/// `s-dup` with a `working` state, then pane `b` takes the same session
/// (`claude --resume s-dup` reported by its hooks).
fn duplicate_claim_tree() -> (Arc<Mutex<MuxTree>>, PaneId, PaneId) {
    let (tree, a, b) = tree_with_two_panes();
    let (reply, _) = handle_report(&state_report(a, "claude", "working", 1_000), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let (reply, _) = handle_report(&session_report_id(a, "claude", "s-dup", 1_100), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let (reply, _) = handle_report(&state_report(b, "claude", "idle", 1_200), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let (reply, _) = handle_report(&session_report_id(b, "claude", "s-dup", 1_300), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    (tree, a, b)
}

/// Card 01a25c88: a second pane taking a session id another live pane of
/// the same agent holds displaces the OLDER pane's claim — marked
/// superseded, never hidden or cleared. The displaced pane keeps its
/// label, state, identity, and its process; only the conversation's
/// ownership moved.
#[test]
fn a_second_pane_taking_a_session_supersedes_the_older_panes_claim() {
    let (tree, a, b) = duplicate_claim_tree();
    let guard = tree.lock();
    let a_claim = guard
        .pane(a)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(a_claim.agent, "claude", "still listed under its agent");
    assert_eq!(
        a_claim.state.as_deref(),
        Some("working"),
        "still on the roster"
    );
    assert_eq!(
        a_claim.session_id.as_deref(),
        Some("s-dup"),
        "identity kept, not cleared"
    );
    assert_eq!(
        claim_superseded_meta(&guard, a),
        Some("1"),
        "the displaced claim is marked superseded"
    );
    let b_claim = guard
        .pane(b)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(b_claim.session_id.as_deref(), Some("s-dup"));
    assert_eq!(
        claim_superseded_meta(&guard, b),
        None,
        "the taker is the owner"
    );
    assert!(
        guard.pane(a).expect("pane exists").is_running(),
        "the displaced pane's process is untouched"
    );
}

/// Card 01a25c88: routine reports from the displaced pane — a state
/// report re-attaching the session id, or a session report re-asserting
/// the same identity — are not a new taking. The claim stays superseded
/// and the owner is untouched, so no competing claim can be resurrected
/// by the pane's own hook traffic.
#[test]
fn a_superseded_panes_routine_reports_do_not_displace_the_owner() {
    let (tree, a, b) = duplicate_claim_tree();
    let (reply, _) = handle_report(
        &state_report_with_session(a, "claude", "blocked", "s-dup", 2_000),
        &tree,
    );
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let (reply, _) = handle_report(&session_report_id(a, "claude", "s-dup", 2_100), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let guard = tree.lock();
    let a_claim = guard
        .pane(a)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(
        claim_superseded_meta(&guard, a),
        Some("1"),
        "the displaced claim stays superseded"
    );
    assert_eq!(a_claim.session_id.as_deref(), Some("s-dup"));
    let b_claim = guard
        .pane(b)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(
        b_claim.session_id.as_deref(),
        Some("s-dup"),
        "the owner is untouched"
    );
    assert_eq!(claim_superseded_meta(&guard, b), None);
}

/// Card 01a25c88: the displaced pane legitimately re-keying — a resume
/// report for a DIFFERENT conversation — ends its supersession: it
/// becomes the owner of the new id, and its duplicate marker clears.
#[test]
fn a_superseded_pane_taking_a_different_session_becomes_the_owner() {
    let (tree, a, b) = duplicate_claim_tree();
    let (reply, _) = handle_report(&session_report_id(a, "claude", "s-new", 3_000), &tree);
    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    let guard = tree.lock();
    let a_claim = guard
        .pane(a)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(
        a_claim.session_id.as_deref(),
        Some("s-new"),
        "re-keyed to a new conversation"
    );
    assert_eq!(
        claim_superseded_meta(&guard, a),
        None,
        "owner again: the duplicate marker cleared"
    );
    let b_claim = guard
        .pane(b)
        .expect("pane exists")
        .agent_claim()
        .expect("claimed");
    assert_eq!(b_claim.session_id.as_deref(), Some("s-dup"));
    assert_eq!(
        claim_superseded_meta(&guard, b),
        None,
        "s-dup's owner is untouched by s-new"
    );
}

/// RC-008: the identity values reach a resume command line and the saved
/// state, where a control character (a NUL fails the spawn) has no place.
#[test]
fn identity_values_with_control_characters_are_refused_and_not_stored() {
    let (tree, pane_id) = tree_with_pane();
    let reports = [
        (
            "pane.report_agent",
            r#""state":"working","agent_session_id":"a\u0000b""#,
        ),
        (
            "pane.report_agent",
            r#""state":"working","agent_session_path":"a\u0007b""#,
        ),
        (
            "pane.report_agent_session",
            r#""agent_session_id":"a\u0000b""#,
        ),
        (
            "pane.report_agent_session",
            r#""agent_session_path":"a\u001bb""#,
        ),
        (
            "pane.report_agent_session",
            r#""agent_session_id":"ok","session_resume_argv":["pi","a\u0000b"]"#,
        ),
    ];
    for (seq, (method, fields)) in (1_000u64..).zip(reports) {
        let (reply, _) = handle_report(
            &format!(
                r#"{{"id":"t","method":"{method}","params":{{"pane_id":"{pane_id}","agent":"pi","seq":{seq},{fields},"source":"par-mux:pi"}}}}"#
            ),
            &tree,
        );
        assert!(
            reply.contains("carries control characters"),
            "{method} {fields}: {reply}"
        );
    }
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert!(
        !pane
            .metadata()
            .values()
            .any(|value| value.chars().any(char::is_control)),
        "{:?}",
        pane.metadata()
    );
    assert!(!pane.metadata().contains_key("agent_session_id"));
}

#[test]
fn distinct_sources_do_not_grow_a_panes_stamps_without_limit() {
    let (tree, pane_id) = tree_with_pane();
    let report = |method: &str, source: &str, seq: u64| {
        let report = format!(
            r#"{{"id":1,"method":"{method}","params":{{"pane_id":"{pane_id}","agent":"pi","state":"working","seq":{seq},"source":"{source}"}}}}"#
        );
        handle_report(&report, &tree).0
    };
    let stamps = || tree.lock().pane(pane_id).unwrap().seq_by_source.len();

    report("pane.report_agent", "par-mux:pi", 1_000);
    for n in 0..10_000 {
        report("pane.report_agent", &format!("junk-{n}"), 1);
    }
    assert!(stamps() <= 33, "{} sources held", stamps());
    // Nothing was forgotten to make room, so a stale report still loses.
    assert!(report("pane.report_agent", "par-mux:pi", 999).contains("stale"));
    assert!(report("pane.report_agent", "par-mux:pi", 1_001).contains("\"ok\""));
    assert!(report("pane.report_agent", "another", 1).contains("too many"));
    // The control verb's own report is never shut out.
    assert!(report("pane.report_agent", "self", 1).contains("\"ok\""));
    // A release clears the stamps, whoever sends it.
    assert!(report("pane.release_agent", "another", 1).contains("\"ok\""));
    assert!(report("pane.report_agent", "another", 1).contains("\"ok\""));
}

/// r5-daemon-09: a report that changes what a restart resumes marks the pane
/// for a save; hook chatter and a release do not.
#[test]
fn only_a_changed_identity_asks_for_a_save() {
    let (tree, pane_id) = tree_with_pane();
    let report = |method: &str, seq: u64, extra: &str| {
        let line = format!(
            r#"{{"id":"t-{seq}","method":"pane.{method}","params":{{"pane_id":"{pane_id}","agent":"claude","seq":{seq},"source":"par-mux:claude"{extra}}}}}"#
        );
        let (reply, _) = handle_report(&line, &tree);
        assert!(reply.contains(r#""ok""#), "{line}: {reply}");
        std::mem::take(&mut tree.lock().claims_unsaved)
    };
    let session = r#","agent_session_id":"s-1","session_start_source":"resume""#;
    let marked = std::collections::BTreeSet::from([pane_id]);
    assert_eq!(report("report_agent_session", 1, session), marked);
    assert!(report("report_agent_session", 2, session).is_empty());
    let same = r#","state":"working","agent_session_id":"s-1""#;
    assert!(report("report_agent", 3, same).is_empty());
    let argv = r#","agent_session_id":"s-1","session_resume_argv":["claude","-r","s-1"]"#;
    assert_eq!(report("report_agent_session", 4, argv), marked);
    let moved = r#","state":"idle","agent_session_path":"/tmp/s.jsonl""#;
    assert_eq!(report("report_agent", 5, moved), marked);
    assert!(report("release_agent", 6, "").is_empty());
}

/// r5-daemon-02: the message joins the resume argv, which no NUL can.
#[test]
fn a_control_character_never_reaches_the_stored_message() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(
        &state_report_with_message(pane_id, "claude", "blocked", r"need\u0000 input", 1),
        &tree,
    );
    let claim = tree.lock().pane(pane_id).unwrap().agent_claim().unwrap();
    assert_eq!(claim.message.as_deref(), Some("need input"));
    handle_report(
        &state_report_with_message(pane_id, "claude", "blocked", r"\u0000", 2),
        &tree,
    );
    let claim = tree.lock().pane(pane_id).unwrap().agent_claim().unwrap();
    assert_eq!(claim.message, None);
}

/// A claude session report as the shipped hook sends it.
fn claude_session(pane: PaneId, id: &str, start: &str, pid: Option<i32>, seq: u64) -> String {
    let pid = pid.map_or(String::new(), |pid| format!(r#","agent_pid":{pid}"#));
    format!(
        r#"{{"id":"t-{seq}","method":"pane.report_agent_session","params":{{"pane_id":"{pane}","agent":"claude","seq":{seq},"source":"par-mux:claude","agent_session_id":"{id}","session_start_source":"{start}"{pid}}}}}"#
    )
}

fn child_of(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId) -> i32 {
    let guard = tree.lock();
    let child = guard.pane(pane_id).expect("pane exists").child_pid();
    child.expect("the pane has a child") as i32
}

/// The pane's shell running `below` as `(pid offset, parent offset, argv0)`;
/// offset 0 is the shell.
fn table_below(child: i32, below: &[(i32, i32, &str)]) -> impl Fn() -> Option<ProcessTable> {
    let mut entries = vec![(child, 1, Some(vec!["-bash".to_string()]))];
    entries.extend(below.iter().map(|(pid, parent, argv0)| {
        let argv = argv0.split_whitespace().map(str::to_string).collect();
        (child + pid, child + parent, Some(argv))
    }));
    move || Some(ProcessTable::with_fixed_argv(&entries))
}

fn meta(tree: &Arc<Mutex<MuxTree>>, pane_id: PaneId, key: &str) -> Option<String> {
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    pane.metadata().get(key).cloned()
}

#[test]
fn a_state_report_that_rekeys_the_session_drops_the_old_resume_argv() {
    let (tree, pane_id) = tree_with_pane();
    let argv = r#"["claude","--resume","AAAA"]"#;
    handle_report(
        &format!(
            r#"{{"id":1,"method":"pane.report_agent_session","params":{{"pane_id":"{pane_id}","agent":"claude","seq":1,"agent_session_id":"AAAA","session_resume_argv":{argv}}}}}"#
        ),
        &tree,
    );
    let state = |extra: &str, seq: u64| {
        format!(
            r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"claude","state":"working","seq":{seq}{extra}}}}}"#
        )
    };
    handle_report(
        &state(
            r#","agent_session_id":"AAAA","agent_session_path":"/t/a""#,
            2,
        ),
        &tree,
    );
    assert!(
        meta(&tree, pane_id, "agent_resume_argv").is_some(),
        "a path added to the same id keeps the argv"
    );
    handle_report(&state(r#","agent_session_id":"BBBB""#, 3), &tree);
    assert_eq!(
        meta(&tree, pane_id, "agent_session_id").as_deref(),
        Some("BBBB")
    );
    assert_eq!(meta(&tree, pane_id, "agent_resume_argv"), None);
}

#[test]
fn a_state_report_that_moves_a_path_only_session_drops_the_old_resume_argv() {
    let (tree, pane_id) = tree_with_pane();
    handle_report(
        &session_report(
            pane_id,
            "pi",
            "/t/a",
            Some(r#"["pi","--session","/t/a"]"#),
            1,
        ),
        &tree,
    );
    handle_report(
        &format!(
            r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{pane_id}","agent":"pi","state":"idle","seq":2,"source":"par-mux:test","agent_session_path":"/t/b"}}}}"#
        ),
        &tree,
    );
    assert_eq!(meta(&tree, pane_id, "agent_resume_argv"), None);
}

/// The pid stamp tells a killed agent's claim from a running one's.
#[test]
fn a_fresh_start_replaces_a_claim_only_when_its_stamped_process_is_gone() {
    let (tree, pane_id) = tree_with_pane();
    let child = child_of(&tree, pane_id);
    let first = table_below(child, &[(10, 0, "claude")]);
    handle_report_with(
        &claude_session(pane_id, "AAAA", "startup", Some(child + 10), 1),
        &tree,
        &first,
    );
    tree.lock()
        .pane_mut(pane_id)
        .expect("pane exists")
        .set_metadata("agent_launch_argv", r#"["claude","--old-flag"]"#);

    // A nested `claude -p` while the claimed process lives.
    let nested = table_below(child, &[(10, 0, "claude"), (11, 10, "claude")]);
    handle_report_with(
        &claude_session(pane_id, "CHILD", "startup", Some(child + 11), 2),
        &tree,
        &nested,
    );
    assert_eq!(
        meta(&tree, pane_id, "agent_session_id").as_deref(),
        Some("AAAA")
    );

    let second = table_below(child, &[(20, 0, "claude")]);
    handle_report_with(
        &claude_session(pane_id, "BBBB", "startup", Some(child + 20), 3),
        &tree,
        &second,
    );
    assert_eq!(
        meta(&tree, pane_id, "agent_session_id").as_deref(),
        Some("BBBB")
    );
    assert_eq!(meta(&tree, pane_id, "agent_launch_argv"), None);
    assert_eq!(
        meta(&tree, pane_id, "agent_pid"),
        Some((child + 20).to_string())
    );
}

fn codex_report(pane: PaneId, method: &str, seq: u64) -> String {
    format!(
        r#"{{"id":"c-{seq}","method":"{method}","params":{{"pane_id":"{pane}","agent":"codex","seq":{seq},"source":"par-mux:codex","state":"working","agent_session_id":"CCCC","session_start_source":"startup"}}}}"#
    )
}

/// A pane claude claims, with the launch flags a restart replays.
fn claude_claimed_pane() -> (Arc<Mutex<MuxTree>>, PaneId, i32) {
    let (tree, pane_id) = tree_with_pane();
    let child = child_of(&tree, pane_id);
    handle_report_with(
        &claude_session(pane_id, "AAAA", "startup", Some(child + 10), 1),
        &tree,
        &table_below(child, &[(10, 0, "claude")]),
    );
    tree.lock()
        .pane_mut(pane_id)
        .expect("pane exists")
        .set_metadata("agent_launch_argv", r#"["claude","--flag"]"#);
    (tree, pane_id, child)
}

/// The codex that claude runs from a tool inherits the pane id.
#[test]
fn an_agent_run_by_the_claimed_agent_does_not_take_the_claim() {
    let (tree, pane_id, child) = claude_claimed_pane();
    let nested = table_below(child, &[(10, 0, "claude"), (11, 10, "codex")]);
    let before = tree
        .lock()
        .pane(pane_id)
        .expect("pane exists")
        .metadata()
        .clone();
    for (method, seq) in [
        ("pane.report_agent_session", 5),
        ("pane.report_agent", 6),
        ("pane.release_agent", 7),
    ] {
        let (reply, notification) =
            handle_report_with(&codex_report(pane_id, method, seq), &tree, &nested);
        assert!(reply.contains(r#""result":"ok""#), "{method}: {reply}");
        assert!(notification.is_none(), "{method}");
    }
    let guard = tree.lock();
    let pane = guard.pane(pane_id).expect("pane exists");
    assert_eq!(pane.metadata(), &before);
    assert!(!pane.seq_by_source.contains_key("par-mux:codex"));
}

/// Not nested: the claimed agent is suspended beside it, or has ended.
#[test]
fn an_agent_beside_or_after_the_claimed_one_takes_the_claim() {
    for below in [
        &[(10, 0, "claude"), (11, 0, "codex")][..],
        &[(11, 0, "codex")][..],
    ] {
        for method in ["pane.report_agent_session", "pane.report_agent"] {
            let (tree, pane_id, child) = claude_claimed_pane();
            handle_report_with(
                &codex_report(pane_id, method, 5),
                &tree,
                &table_below(child, below),
            );
            assert_eq!(meta(&tree, pane_id, "agent").as_deref(), Some("codex"));
        }
    }
}

/// `report-state` is an explicit override.
#[test]
fn a_self_report_from_a_nested_agent_still_takes_the_claim() {
    let (tree, pane_id, child) = claude_claimed_pane();
    let params = serde_json::json!({
        "pane_id": pane_id.to_string(), "agent": "codex", "state": "working",
        "seq": 5, "source": "self",
    });
    report::handle_state_report(
        None,
        &params,
        "self",
        &tree,
        &table_below(child, &[(10, 0, "claude"), (11, 10, "codex")]),
    );
    assert_eq!(meta(&tree, pane_id, "agent").as_deref(), Some("codex"));
}

/// A second pane beside `first`, naming `dir` in its OSC 7 like the first.
#[cfg(unix)]
fn split_in_cwd(
    tree: &Arc<Mutex<MuxTree>>,
    first: PaneId,
    command: Option<&str>,
    dir: &std::path::Path,
) -> PaneId {
    let mut guard = tree.lock();
    let second = guard
        .split_pane(first, SplitDirection::Vertical, 0.5, command)
        .expect("split spawns");
    let terminal = guard.pane(second).expect("pane exists").terminal();
    terminal.write().set_accept_osc7(true);
    terminal
        .write()
        .process(format!("\x1b]7;file://{}\x1b\\", dir.display()).as_bytes());
    second
}

/// A late report from an ended program must not take the conversation from
/// the pane that runs it now.
#[test]
fn a_session_report_for_a_dead_pane_is_refused_and_supersedes_nothing() {
    let (tree, live) = tree_with_pane();
    let held = tree
        .lock()
        .split_pane(
            live,
            crate::mux::layout::SplitDirection::Vertical,
            0.5,
            None,
        )
        .expect("split spawns");
    handle_report(&claude_session(live, "AAAA", "startup", None, 1), &tree);
    tree.lock().pane_mut(held).expect("pane").mark_dead();

    let (reply, notification) =
        handle_report(&claude_session(held, "AAAA", "resume", None, 2), &tree);

    assert!(
        reply.contains(&format!("pane {held} has exited")),
        "{reply}"
    );
    assert!(notification.is_none());
    assert_eq!(meta(&tree, held, "agent"), None);
    let claim = tree.lock().pane(live).expect("pane").agent_claim();
    assert!(!claim.expect("the live claim stays").superseded);
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_skips_a_dead_pane() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, held) = tree_with_pane_in_cwd(dir.path());
    let live = split_in_cwd(&tree, held, None, dir.path());
    handle_report(&cwd_report(dir.path(), "muse", "m-1", 1), &tree);
    assert_eq!(meta(&tree, held, "agent").as_deref(), Some("muse"));
    tree.lock().pane_mut(held).expect("pane").mark_dead();

    let (reply, _) = handle_report(&cwd_report(dir.path(), "muse", "m-2", 2), &tree);

    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert_eq!(
        meta(&tree, live, "agent_session_id").as_deref(),
        Some("m-2")
    );
}

fn agent_report(
    pane: PaneId,
    method: &str,
    agent: &str,
    id: &str,
    start: &str,
    seq: u64,
) -> String {
    let start = match start {
        "" => String::new(),
        start => format!(r#","session_start_source":"{start}""#),
    };
    format!(
        r#"{{"id":"a-{seq}","method":"{method}","params":{{"pane_id":"{pane}","agent":"{agent}","seq":{seq},"source":"par-mux:{agent}","state":"working","agent_session_id":"{id}"{start}}}}}"#
    )
}

/// A pane whose one `agent` process holds session AAAA, with the flags and
/// the resume argv of that run.
fn agent_claimed_pane(agent: &str) -> (Arc<Mutex<MuxTree>>, PaneId, i32) {
    let (tree, pane_id) = tree_with_pane();
    let child = child_of(&tree, pane_id);
    handle_report_with(
        &agent_report(
            pane_id,
            "pane.report_agent_session",
            agent,
            "AAAA",
            "startup",
            1,
        ),
        &tree,
        &table_below(child, &[(10, 0, agent)]),
    );
    {
        let mut guard = tree.lock();
        let pane = guard.pane_mut(pane_id).expect("pane exists");
        pane.set_metadata("agent_launch_argv", r#"["x","--flag"]"#);
        pane.set_metadata("agent_resume_argv", r#"["x","--resume","AAAA"]"#);
    }
    (tree, pane_id, child)
}

#[test]
fn an_agent_run_by_its_own_kind_does_not_take_the_claim() {
    for (method, start) in [
        ("pane.report_agent_session", "startup"),
        ("pane.report_agent_session", ""),
        ("pane.report_agent_session", "resume"),
        ("pane.report_agent", ""),
    ] {
        let (tree, pane_id, child) = agent_claimed_pane("agy");
        // The hook's own forked shell repeats the arguments of the child.
        let nested = table_below(
            child,
            &[
                (10, 0, "agy"),
                (11, 10, "agy -p review"),
                (12, 11, "agy -p review"),
            ],
        );
        let before = tree.lock().pane(pane_id).expect("pane").metadata().clone();
        let (reply, notification) = handle_report_with(
            &agent_report(pane_id, method, "agy", "CHILD", start, 2),
            &tree,
            &nested,
        );
        assert!(reply.contains(r#""result":"ok""#), "{method}: {reply}");
        assert!(notification.is_none(), "{method} {start}");
        let guard = tree.lock();
        assert_eq!(guard.pane(pane_id).expect("pane").metadata(), &before);
    }
}

#[test]
fn one_agent_process_or_its_launcher_pair_may_rekey_the_claim() {
    for below in [
        &[(10, 0, "agy")][..],
        &[
            (10, 0, "node /x/agy/cli.js -y"),
            (11, 10, "/x/agy-linux -y"),
        ][..],
        &[(10, 0, "bash /x/agy"), (11, 10, "bash /x/agy")][..],
    ] {
        for method in ["pane.report_agent_session", "pane.report_agent"] {
            let (tree, pane_id, child) = agent_claimed_pane("agy");
            handle_report_with(
                &agent_report(pane_id, method, "agy", "BBBB", "", 2),
                &tree,
                &table_below(child, below),
            );
            assert_eq!(
                meta(&tree, pane_id, "agent_session_id").as_deref(),
                Some("BBBB"),
                "{method} {below:?}"
            );
        }
    }
}

/// Restarted before any sweep: the ended run's claim goes whole.
#[test]
fn a_fresh_start_after_the_claimed_process_ended_drops_its_launch_flags() {
    let (tree, pane_id, child) = agent_claimed_pane("droid");
    handle_report_with(
        &agent_report(
            pane_id,
            "pane.report_agent_session",
            "droid",
            "BBBB",
            "startup",
            2,
        ),
        &tree,
        &table_below(child, &[(20, 0, "droid")]),
    );
    assert_eq!(
        meta(&tree, pane_id, "agent_session_id").as_deref(),
        Some("BBBB")
    );
    assert_eq!(meta(&tree, pane_id, "agent_launch_argv"), None);
    assert_eq!(meta(&tree, pane_id, "agent_resume_argv"), None);
}

#[test]
fn a_new_conversation_of_the_claimed_process_keeps_its_launch_flags() {
    for start in ["new", "startup"] {
        let (tree, pane_id, child) = agent_claimed_pane("grok");
        handle_report_with(
            &agent_report(
                pane_id,
                "pane.report_agent_session",
                "grok",
                "BBBB",
                start,
                2,
            ),
            &tree,
            &table_below(child, &[(10, 0, "grok")]),
        );
        assert_eq!(
            meta(&tree, pane_id, "agent_session_id").as_deref(),
            Some("BBBB"),
            "{start}"
        );
        assert!(meta(&tree, pane_id, "agent_launch_argv").is_some());
        assert_eq!(meta(&tree, pane_id, "agent_resume_argv"), None);
    }
}

#[test]
fn a_new_from_a_grok_below_the_claimed_grok_is_dropped() {
    let (tree, pane_id, child) = agent_claimed_pane("grok");
    handle_report_with(
        &agent_report(
            pane_id,
            "pane.report_agent_session",
            "grok",
            "CHILD",
            "new",
            2,
        ),
        &tree,
        &table_below(child, &[(10, 0, "grok"), (11, 10, "grok -p x")]),
    );
    assert_eq!(
        meta(&tree, pane_id, "agent_session_id").as_deref(),
        Some("AAAA")
    );
}

/// Without a process table (Windows) a `startup` stays dropped.
#[test]
fn without_a_process_table_only_new_replaces_a_live_identity() {
    for (start, held) in [("startup", "AAAA"), ("new", "BBBB")] {
        let (tree, pane_id, _) = agent_claimed_pane("grok");
        handle_report_with(
            &agent_report(
                pane_id,
                "pane.report_agent_session",
                "grok",
                "BBBB",
                start,
                2,
            ),
            &tree,
            &|| None,
        );
        assert_eq!(
            meta(&tree, pane_id, "agent_session_id").as_deref(),
            Some(held),
            "{start}"
        );
    }
}

/// Each pane's shell, the panes named in `muse` also running a muse.
#[cfg(unix)]
fn shells_running_muse(
    tree: &Arc<Mutex<MuxTree>>,
    panes: &[PaneId],
    muse: &[PaneId],
) -> impl Fn() -> Option<ProcessTable> {
    let mut entries = Vec::new();
    for pane in panes {
        let child = child_of(tree, *pane);
        entries.push((child, 1, Some(vec!["-bash".to_string()])));
        if muse.contains(pane) {
            entries.push((child + 10_000_000, child, Some(vec!["muse".to_string()])));
        }
    }
    move || Some(ProcessTable::with_fixed_argv(&entries))
}

/// Two muse-claimed panes in one directory, holding m-1 and m-2.
#[cfg(unix)]
fn two_muse_panes(dir: &std::path::Path) -> (Arc<Mutex<MuxTree>>, PaneId, PaneId) {
    let (tree, first) = tree_with_pane_in_cwd(dir);
    let second = split_in_cwd(&tree, first, None, dir);
    for (pane, id) in [(first, "m-1"), (second, "m-2")] {
        handle_report(
            &agent_report(pane, "pane.report_agent_session", "muse", id, "", 1),
            &tree,
        );
    }
    (tree, first, second)
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_goes_to_the_pane_holding_its_conversation() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, first, second) = two_muse_panes(dir.path());
    let table = shells_running_muse(&tree, &[first, second], &[first, second]);

    let (reply, _) = handle_report_with(&cwd_report(dir.path(), "muse", "m-2", 7), &tree, &table);

    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert_eq!(
        meta(&tree, first, "agent_session_id").as_deref(),
        Some("m-1")
    );
    assert_eq!(meta(&tree, second, "agent_seq").as_deref(), Some("7"));
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_goes_to_the_unclaimed_pane_running_the_agent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, first) = tree_with_pane_in_cwd(dir.path());
    handle_report(&cwd_report(dir.path(), "muse", "m-1", 1), &tree);
    let shell = split_in_cwd(&tree, first, None, dir.path());
    let second = split_in_cwd(&tree, first, None, dir.path());
    let table = shells_running_muse(&tree, &[first, shell, second], &[first, second]);

    handle_report_with(&cwd_report(dir.path(), "muse", "m-2", 2), &tree, &table);

    assert_eq!(
        meta(&tree, first, "agent_session_id").as_deref(),
        Some("m-1")
    );
    assert_eq!(meta(&tree, shell, "agent"), None);
    assert_eq!(
        meta(&tree, second, "agent_session_id").as_deref(),
        Some("m-2")
    );
}

#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_changes_nothing_among_several_claimed_panes() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, first, second) = two_muse_panes(dir.path());
    let table = shells_running_muse(&tree, &[first, second], &[first, second]);

    let (reply, _) = handle_report_with(&cwd_report(dir.path(), "muse", "m-3", 9), &tree, &table);

    assert!(reply.contains("several muse panes"), "{reply}");
    assert_eq!(
        meta(&tree, first, "agent_session_id").as_deref(),
        Some("m-1")
    );
    assert_eq!(
        meta(&tree, second, "agent_session_id").as_deref(),
        Some("m-2")
    );

    // Without a process table the lowest claimed pane still takes it.
    handle_report_with(&cwd_report(dir.path(), "muse", "m-3", 10), &tree, &|| None);
    assert_eq!(
        meta(&tree, first, "agent_session_id").as_deref(),
        Some("m-3")
    );
}

/// An MCP server from a directory named after the agent runs below it.
#[test]
fn a_report_from_the_stamped_process_itself_is_never_nested() {
    let (tree, pane_id) = tree_with_pane();
    let child = child_of(&tree, pane_id);
    let below = table_below(
        child,
        &[(10, 0, "claude"), (11, 10, "node /x/claude-mem/server.js")],
    );
    for (id, start, seq) in [("AAAA", "startup", 1), ("BBBB", "compact", 2)] {
        handle_report_with(
            &claude_session(pane_id, id, start, Some(child + 10), seq),
            &tree,
            &below,
        );
        assert_eq!(
            meta(&tree, pane_id, "agent_session_id").as_deref(),
            Some(id)
        );
    }
}

/// The scrape tick can label the second muse's pane before its hook reports.
#[cfg(unix)]
#[test]
fn a_cwd_keyed_report_takes_a_running_pane_that_is_only_labelled() {
    let dir = tempfile::tempdir().expect("temp dir");
    let (tree, first) = tree_with_pane_in_cwd(dir.path());
    handle_report(&cwd_report(dir.path(), "muse", "m-1", 1), &tree);
    let second = split_in_cwd(&tree, first, None, dir.path());
    tree.lock()
        .pane_mut(second)
        .expect("pane exists")
        .set_metadata("agent", "muse");
    let table = shells_running_muse(&tree, &[first, second], &[first, second]);

    let (reply, _) = handle_report_with(&cwd_report(dir.path(), "muse", "m-2", 2), &tree, &table);

    assert!(reply.contains(r#""result":"ok""#), "{reply}");
    assert_eq!(
        meta(&tree, first, "agent_session_id").as_deref(),
        Some("m-1")
    );
    assert_eq!(
        meta(&tree, second, "agent_session_id").as_deref(),
        Some("m-2")
    );
}

/// Codex runs its code mode host, a helper named after it, as its child.
#[test]
fn an_agents_own_helper_is_not_a_nested_agent() {
    for (method, start) in [
        ("pane.report_agent_session", "new"),
        ("pane.report_agent", ""),
    ] {
        let (tree, pane_id, child) = agent_claimed_pane("codex");
        handle_report_with(
            &agent_report(pane_id, method, "codex", "BBBB", start, 2),
            &tree,
            &table_below(
                child,
                &[
                    (10, 0, "codex"),
                    (11, 10, "codex-code-mode-host --listen x"),
                ],
            ),
        );
        assert_eq!(
            meta(&tree, pane_id, "agent_session_id").as_deref(),
            Some("BBBB"),
            "{method}"
        );
    }
}
