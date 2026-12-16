//! The Phase 5 agent-layer arc (Task 5.5), end to end over a live daemon:
//! a pane exists, herdr's own integration script (env-renamed) drives it
//! working then blocked, a second client observes both
//! `%agent-state-changed` broadcasts, `list-agents` agrees — and a restart
//! keeps the IDENTITY but none of the state: task 6.1 persists the
//! hook-reported agent session (id/path/argv) while state, its provenance,
//! seq, message, and start source stay deliberately out of the save
//! format. This file exists to keep that boundary tested, not assumed.
//!
//! Unix-only: the daemon is stopped with SIGTERM and the ported script is
//! POSIX sh + python3.

#![cfg(all(feature = "mux", unix))]

// ARC-106: cargo sets CARGO_BIN_EXE_par-mux even when the bin's
// required-features are unmet, so a plain-`mux` build would silently exec a
// stale target/debug/par-mux. Fail loudly instead.
#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use base64::Engine as _;
use common::{sigterm_clean, spawn_daemon, wait_listening, MuxFixture};
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// A control client: writer + buffered reader halves of one socket.
struct Control(UnixStream, BufReader<UnixStream>);

impl Control {
    fn connect(path: &std::path::Path) -> Self {
        let stream = UnixStream::connect(path).expect("daemon accepts control client");
        // A poll slice, not a latency assertion: on expiry the reads below
        // treat WouldBlock as "retry until the deadline", the shared
        // harness's positive-wait discipline. A fixed 5 s budget expired on
        // the daemon's `%agent-telemetry-changed` push at host load 35-47
        // and the bare expect turned it into a WouldBlock panic.
        stream
            .set_read_timeout(Some(Duration::from_millis(250)))
            .expect("timeout installs");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        Control(stream, reader)
    }

    /// Run one command and drain its `%begin`…`%end` block.
    fn command(&mut self, line: &str) -> Vec<String> {
        writeln!(self.0, "{line}").expect("write command");
        self.0.flush().expect("flush");
        let deadline = Instant::now() + common::CEILING;
        let mut out = Vec::new();
        loop {
            let mut buf = String::new();
            match self.1.read_line(&mut buf) {
                Ok(0) => panic!("server closed while answering {line:?}"),
                Ok(_) => {
                    let done = buf.starts_with("%end") || buf.starts_with("%error");
                    out.push(buf);
                    if done {
                        return out;
                    }
                }
                Err(err) if timed_out(&err) => {}
                Err(err) => panic!("read error: {err}"),
            }
            assert!(
                Instant::now() < deadline,
                "{line:?} never completed within {deadline:?}: {out:?}"
            );
        }
    }

    /// The next line satisfying `ready`, skipping everything else.
    fn line_until(&mut self, ready: impl Fn(&str) -> bool, what: &str) -> String {
        let deadline = Instant::now() + common::CEILING;
        loop {
            let mut buf = String::new();
            match self.1.read_line(&mut buf) {
                Ok(0) => panic!("server closed while waiting for {what}"),
                Ok(_) => {
                    if ready(buf.trim_end()) {
                        return buf;
                    }
                    assert!(Instant::now() < deadline, "never saw {what}: {buf}");
                }
                Err(err) if timed_out(&err) => {
                    assert!(
                        Instant::now() < deadline,
                        "never saw {what} within {deadline:?}"
                    );
                }
                Err(err) => panic!("read error: {err}"),
            }
        }
    }

    /// The reply block's body lines, with protocol framing and interleaved
    /// `%output` pushes stripped.
    fn body_lines(&mut self, line: &str) -> Vec<String> {
        body_lines_of(&self.command(line).join(""))
    }
}

/// The body lines of one reply block: protocol framing and interleaved
/// pushes stripped. The daemon writes pushes into the open stream as they
/// happen, so one can land between a reply's `%begin` and `%end` — a
/// pane's first `%pane-damage` ahead of its `list-agents` row once failed
/// a full gate (card 01a258b4a7bf7425ab0387a005e8a185). Only whole known
/// names are dropped: a body row that starts with `%` is an id (`%0 kimi
/// …`), and pane text may print any percent word.
fn body_lines_of(reply: &str) -> Vec<String> {
    reply
        .lines()
        .filter(|line| !is_framing_or_push(line))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether `line` is a reply's framing or a pushed notification: `%` and
/// one of the wire's names, ending there or at a space.
fn is_framing_or_push(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('%') else {
        return false;
    };
    let name = rest.split_whitespace().next().unwrap_or("");
    FRAMING_AND_PUSHES.contains(&name)
}

/// The wire's framing words and every notification name the daemon pushes
/// (`TmuxNotification::notification_type`'s spellings).
const FRAMING_AND_PUSHES: &[&str] = &[
    "begin",
    "end",
    "error",
    "output",
    "pane-damage",
    "pane-mode-changed",
    "window-pane-changed",
    "window-close",
    "window-add",
    "window-renamed",
    "unlinked-window-close",
    "unlinked-window-add",
    "unlinked-window-renamed",
    "session-changed",
    "client-session-changed",
    "session-renamed",
    "sessions-changed",
    "workspaces-changed",
    "config-changed",
    "session-window-changed",
    "client-detached",
    "client-attached",
    "client-left",
    "exit",
    "pause",
    "extended-output",
    "continue",
    "subscription-changed",
    "layout-change",
    "paste-buffer-changed",
    "paste-buffer-deleted",
    "agent-state-changed",
    "agent-released",
    "agent-telemetry-changed",
    "pane-title-changed",
    "pane-border-color",
    "pane-exited",
    "pane-respawned",
    "notification",
];

#[cfg(test)]
mod body_lines_tests {
    use super::body_lines_of;

    /// The shape that failed a full gate: a push inside the reply block
    /// ahead of the roster row. Only the row comes back.
    #[test]
    fn a_push_inside_the_reply_block_is_not_a_body_line() {
        let reply = "%begin 7 1 1\n%pane-damage %0 0\n%0 kimi working hook\n%end 7 1 1\n";
        assert_eq!(
            body_lines_of(reply),
            vec!["%0 kimi working hook".to_string()]
        );
    }

    /// Framing, the usual `%output` pushes and the other pushes go; id rows
    /// and text that starts with a percent word that is no push name stay.
    #[test]
    fn framing_and_pushes_go_and_rows_stay() {
        let reply = concat!(
            "%begin 1 1 1\n",
            "%output %1 hello\n",
            "%layout-change @0 0000,80x24,0,0\n",
            "%agent-telemetry-changed %0 kimi\n",
            "%1 kimi working hook\n",
            "%done: printed by the pane itself\n",
            "  spaced row  \n",
            "\n",
            "%end 1 1 1\n",
        );
        assert_eq!(
            body_lines_of(reply),
            vec![
                "%1 kimi working hook".to_string(),
                "%done: printed by the pane itself".to_string(),
                "spaced row".to_string(),
            ]
        );
        assert_eq!(
            body_lines_of("%begin 2 1 1\n%end 2 1 1\n"),
            Vec::<String>::new()
        );
    }
}

/// The read timeout's expiry, handled as "keep polling" by every read loop
/// above instead of panicking.
fn timed_out(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

/// Run the env-renamed herdr kimi script for one action, optionally
/// feeding it a session id the way the real host would (stdin payload).
fn script_reports(path: &std::path::Path, pane: &str, action: &str, session_id: Option<&str>) {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/assets/par-mux-agent-state.sh");
    let payload = session_id
        .map(|id| format!("{{\"session_id\":\"{id}\"}}"))
        .unwrap_or_default();
    let out = std::process::Command::new("sh")
        .arg(&script)
        .arg(action)
        .env("PAR_MUX_ENV", "1")
        .env("PAR_MUX_SOCKET", path)
        .env("PAR_MUX_PANE_ID", pane)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write as _;
            child
                .stdin
                .as_mut()
                .expect("piped stdin")
                .write_all(payload.as_bytes())?;
            child.wait_with_output()
        })
        .expect("script runs");
    assert!(out.status.success(), "the ported script exits 0: {out:?}");
}

/// Whether any object in `value` carries one of the state-shaped keys the
/// save format still deliberately omits: task 6.1 persists agent-session
/// IDENTITY only — state, its provenance, the ordering seq, the blocked
/// reason, and the start source all stay out (a restored pane reports them
/// anew or holds none). Proven on the actual bytes written.
fn any_state_key(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.keys()
                .any(|key| key == "agent_seq" || key == "agent_session_start_source")
                || map.values().any(any_state_key)
        }
        serde_json::Value::Array(items) => items.iter().any(any_state_key),
        _ => false,
    }
}

#[test]
#[ignore = "load-sensitive: real-daemon hook-broadcast waits need a quiet host — 90s timeouts on both tries on 2-vCPU ubuntu-latest (run 44324333732); green on macdaddy/minimac. Runs via make test-rust-sensitive."]
fn the_agent_arc_lives_and_dies_with_the_daemon() {
    let fixture = MuxFixture::new("arc");
    let path = fixture.socket();
    let state_path = fixture.state_path();

    // First daemon: a pane, driven by the ported herdr script. The pane's
    // child wears the claimed agent's argv (`exec -a kimi`): the save-side
    // resurrect gate persists a hook claim only when the process table
    // proves the agent alive in the pane's tree, and the save below asserts
    // the identity travels.
    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command("new-session -s agents -- /bin/bash -c 'exec -a kimi sleep 300'");
    let pane = control
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();

    for (action, session_id) in [("working", Some("kimi-arc-1")), ("blocked", None)] {
        script_reports(path, &pane, action, session_id);
        let broadcast = control.line_until(
            |line| line.starts_with("%agent-state-changed"),
            &format!("the {action} broadcast"),
        );
        // Read once the row exists (the first report created it), so the
        // push and the roster are asserted to agree (ENH-061).
        let ws = roster_ws(&mut control, &pane);
        assert_eq!(
            broadcast,
            format!("%agent-state-changed {pane} kimi {action} source=hook ws={ws}\n"),
            "the second client observed the lifecycle, provenance included"
        );
    }

    let roster = control.body_lines("list-agents");
    assert_eq!(roster.len(), 1, "one row: {roster:?}");
    assert!(
        roster[0].starts_with(&format!("{pane} kimi blocked hook ws=+0")),
        "list-agents agrees with the last report, provenance + workspace included: {roster:?}"
    );
    // The activity tokens ride additively (par-director's card): the
    // accepted reports stamped them.
    assert!(
        roster[0].contains(" last_activity_at=") && roster[0].contains(" last_report_at="),
        "the activity timestamps surface: {roster:?}"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut first);

    // The save carries the pane's agent-session IDENTITY — the resume
    // path's data — plus the last-known state, provenance, and blocked
    // message, so the roster survives the restart. Asserted on the actual
    // bytes on disk, not the struct definition. The process-local
    // bookkeeping (seq, start source) still does not travel.
    let saved = std::fs::read_to_string(&state_path).expect("the clean stop saved state");
    let parsed: serde_json::Value = serde_json::from_str(&saved).expect("the save is JSON");
    assert!(
        saved.contains(r#""agent_session""#) && saved.contains(r#""kimi-arc-1""#),
        "the reported session identity travels in the save (task 6.1): {saved}"
    );
    assert!(
        saved.contains(r#""state":"blocked""#) && saved.contains(r#""state_source":"hook""#),
        "the last-known state travels in the save: {saved}"
    );
    assert!(
        !any_state_key(&parsed),
        "seq and start source must not travel: {saved}"
    );

    // The second daemon serves the layout back AND the roster: the
    // restored pane is on list-agents with its last-known state before
    // the agent's next hook report.
    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    let panes = control.body_lines("list-panes");
    assert!(
        panes.contains(&pane),
        "the pane itself survived the restart: {panes:?}"
    );
    let roster = control.body_lines("list-agents");
    assert_eq!(roster.len(), 1, "one row: {roster:?}");
    assert!(
        roster[0].starts_with(&format!("{pane} kimi blocked hook ws=+0")),
        "the restored pane stays on the roster with its last-known state: {roster:?}"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut second);
}

/// Task 6.4: a restart RESUMES an agent pane rather than respawning it
/// fresh. The fake agent (`tests/assets/par-mux-fake-agent.sh`) is a pane
/// process that reports its own session identity — with a resume
/// invocation pointing back at itself — and announces its mode on stdout.
/// The restarted pane must come back running that invocation: the screen
/// shows the resume marker with the SAME session id, and the resumed
/// process's mode-tagged report lands in the second save. A build that
/// spawns fresh shows no resume marker at all and fails here.
#[test]
fn a_restart_resumes_the_agent_session_rather_than_starting_fresh() {
    let fixture = MuxFixture::new("resume");
    let path = fixture.socket();
    let state_path = fixture.state_path();
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/assets/par-mux-fake-agent.sh");

    // First daemon: the fake agent runs inside the pane's default shell,
    // reports identity + resume invocation, and announces startup.
    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command("new-session -s agents");
    let pane = control
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();
    control.command(&format!(
        "send-keys -t {pane} 'sh {} fx-42' Enter",
        script.display()
    ));

    // Positive wait on the hang ceiling: the marker's arrival is delayed,
    // not owed, by host load.
    let deadline = Instant::now() + common::CEILING;
    let mut startup_seen = false;
    while Instant::now() < deadline {
        let screen = control
            .body_lines(&format!("capture-pane -t {pane}"))
            .join("\n");
        if screen.contains("FAKE-AGENT startup fx-42") {
            startup_seen = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        startup_seen,
        "the fake agent's first instance announced itself (its report precedes the marker)"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut first);

    let saved = std::fs::read_to_string(&state_path).expect("the clean stop saved state");
    assert!(
        saved.contains("fx-42") && saved.contains("resume_argv"),
        "identity + reported invocation travel in the save: {saved}"
    );

    // Second daemon: the pane must come back as the RESUME invocation —
    // the marker's id comes from the argv the daemon built out of the
    // PERSISTED identity, and only a --resume invocation prints it.
    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    let mut resume_line = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let screen = control
            .body_lines(&format!("capture-pane -t {pane}"))
            .join("\n");
        if let Some(line) = screen.lines().find(|l| l.contains("FAKE-AGENT resume")) {
            resume_line = line.trim().to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        resume_line, "FAKE-AGENT resume fx-42",
        "the restarted pane runs the resume invocation with the SAME session id"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut second);

    // The resumed process's own report was accepted: only the resumed
    // instance tags its source par-mux:fx:resume (the identity restored
    // from save #1 carried par-mux:fx:startup), so its presence in the
    // second save is the same-id + start_source=resume report landing,
    // not the restore echoing the old identity back.
    let saved2 = std::fs::read_to_string(&state_path).expect("the second stop saved state");
    assert!(
        saved2.contains("par-mux:fx:resume"),
        "the post-restart hook report (same id, start_source=resume) was accepted: {saved2}"
    );
}

/// A restart keeps the SCRAPE door too: a pane adopted onto the roster by
/// `adopt-pane` (agent label + scraped state, no hook-reported identity —
/// the save carries no agent_session) must come back labeled, because
/// restore re-derives the agent kind from what the pane respawns as. A
/// build that only restores identity-carrying claims drops adopted panes
/// off the roster at the first restart and keeps this test red.
#[test]
fn a_restart_relabels_an_adopted_pane_from_its_invocation() {
    let fixture = MuxFixture::new("adopt-restart");
    let path = fixture.socket();
    // Restore classifies the spawn command's FIRST token, so the fixture
    // must be invoked as the agent itself: a copy named for the agent in
    // the fixture dir, executable, shebang'd.
    let fake_bin = fixture.dir().join("claude");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/assets/par-mux-scrape-agent.sh"),
        &fake_bin,
    )
    .expect("copy the scrape fixture");
    std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755))
        .expect("make the fixture executable");

    // First daemon: the fixture's screen matches claude's blocked rule,
    // so adopt-pane labels the pane through the scrape tier — no hook
    // ever reports, no session identity exists.
    let mut first = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command(&format!("new-session -s agents -- {}", fake_bin.display()));
    let pane = control
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();
    control.command(&format!("adopt-pane -t {pane} claude"));

    let row = format!("{pane} claude blocked scrape ws=+0");
    common::wait_daemon(
        path,
        "list-agents",
        |text| text.contains(&row),
        Duration::from_secs(10),
        "the adopted pane joined the roster before the restart",
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut first);

    // Second daemon: restore re-labels from the respawned command and the
    // 1s tick rewrites the scraped state — the pane is off the roster for
    // at most one tick.
    let mut second = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    common::wait_daemon(
        path,
        "list-agents",
        |text| text.contains(&row),
        Duration::from_secs(15),
        "the restored pane rejoined the roster via its invocation",
    );
    let roster = control.body_lines("list-agents");
    assert_eq!(roster.len(), 1, "one row: {roster:?}");
    assert!(
        roster[0].starts_with(&row),
        "the restored pane is re-labeled from its invocation and back on the roster: {roster:?}"
    );
    // A scrape claim never stamps the report clock (no hook reported), but
    // the pane's own output feeds last_activity_at.
    assert!(
        roster[0].contains(" last_activity_at=") && !roster[0].contains(" last_report_at="),
        "output-only activity, no report stamp: {roster:?}"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut second);
}

/// One hook report over its own one-line connection — the send-one-JSON,
/// read-one-reply, close shape herdr's scripts use (`parse_line` routes a
/// `{` line from any connection to the hook layer).
fn hook_report(path: &std::path::Path, json: &str) -> String {
    let mut stream = UnixStream::connect(path).expect("hook connection accepted");
    stream
        .set_read_timeout(Some(common::CEILING))
        .expect("timeout installs");
    writeln!(stream, "{json}").expect("write report");
    stream.flush().expect("flush");
    let mut reply = String::new();
    BufReader::new(stream.try_clone().expect("clone"))
        .read_line(&mut reply)
        .expect("one reply line");
    reply
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock past epoch")
        .as_millis() as u64
}

/// Card 01a0e3f11e287f038dadcf332a1af961: telemetry serves on the roster
/// as one whitespace-free base64 token (fresh sample only) and the push
/// is identity-only — a broadcast client sees `%agent-telemetry-changed`
/// and re-queries `list-agents` for the values.
#[test]
fn telemetry_serves_on_the_roster_and_pushes_identity_only() {
    let fixture = MuxFixture::new("telemetry");
    let path = fixture.socket();

    let mut daemon = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command("new-session -s agents");
    let pane = control
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();

    // Claim the pane, then push fresh telemetry from a separate hook
    // connection — both through the same one-line grammar.
    let reply = hook_report(
        path,
        &format!(
            r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"kimi","state":"working","seq":1,"source":"par-mux:test"}}}}"#
        ),
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "state accepted: {reply}"
    );
    let _ = control.line_until(
        |line| line.starts_with("%agent-state-changed"),
        "the state broadcast",
    );

    let sampled_at = unix_now_ms() - 60_000;
    let reply = hook_report(
        path,
        &format!(
            r#"{{"id":2,"method":"pane.report_agent_telemetry","params":{{"pane_id":"{pane}","agent":"kimi","seq":2,"source":"par-mux:test","telemetry":{{"version":1,"source":"claude_code","sampled_at_unix_ms":{sampled_at},"model":"GLM 5.3","effort":"high","context_used_percent":63}}}}}}"#
        ),
    );
    assert!(
        reply.contains(r#""result":"ok""#),
        "telemetry accepted: {reply}"
    );

    // The push carries identity only — no values on the wire.
    let push = control.line_until(
        |line| line.starts_with("%agent-telemetry-changed"),
        "the telemetry broadcast",
    );
    assert_eq!(
        push,
        format!("%agent-telemetry-changed {pane} kimi\n"),
        "the push is identity-only; clients re-query the roster"
    );

    // The roster row carries the fresh blob as one decodable token.
    let roster = control.body_lines("list-agents");
    assert_eq!(roster.len(), 1, "one rostered pane: {roster:?}");
    let row = &roster[0];
    let prefix = format!("{pane} kimi working hook ");
    assert!(
        row.starts_with(&prefix),
        "the row keeps its pre-telemetry shape up to the token: {row}"
    );
    let tokens: Vec<&str> = row[prefix.len()..].split_whitespace().collect();
    let encoded = tokens
        .iter()
        .find_map(|t| t.strip_prefix("telemetry="))
        .expect("the row carries a telemetry=<b64> token");
    assert!(
        tokens.contains(&"ws=+0"),
        "the roster row names the pane's workspace: {tokens:?}"
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("the token is standard base64");
    let parsed: serde_json::Value =
        serde_json::from_slice(&decoded).expect("the token decodes to the canonical JSON");
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["source"], "claude_code");
    assert_eq!(parsed["model"], "GLM 5.3", "spaces survive the token");
    assert_eq!(parsed["context_used_percent"], 63);
    assert!(
        !encoded.contains(char::is_whitespace),
        "the encoded token is whitespace-free even though the payload is not"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut daemon);
}

/// ENH-043: `client-snapshot -t <window>` over a live daemon agrees with
/// the individual queries it replaces, row kind by row kind.
#[test]
fn client_snapshot_matches_the_individual_queries() {
    let fixture = MuxFixture::new("snapshot");
    let path = fixture.socket();

    let mut daemon = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command("new-session -s a");
    control.command("new-session -s b");
    let sessions = control.body_lines("list-sessions");
    let b = {
        let line = sessions
            .iter()
            .find(|l| l.ends_with(": b"))
            .expect("session b listed");
        let (_, rest) = line.rsplit_once(" $").expect("session id marker");
        format!("${}", rest.split(':').next().unwrap())
    };
    control.command(&format!("new-window -t {b}"));
    let b_windows = control.body_lines(&format!("list-windows -t {b}"));
    assert_eq!(b_windows.len(), 2, "{b_windows:?}");
    let window = b_windows[1].split(' ').next().unwrap().to_string();
    let first_pane = control
        .body_lines(&format!("list-panes -t {window}"))
        .first()
        .expect("the window has a pane")
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    control.command(&format!("split-window -t {first_pane}"));
    control.command(&format!("select-pane -t {first_pane} -T 'my build'"));
    let reply = hook_report(
        path,
        &format!(
            r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{first_pane}","agent":"claude","state":"working","seq":1,"source":"par-mux:test"}}}}"#
        ),
    );
    assert!(reply.contains(r#""result":"ok""#), "claimed: {reply}");
    let _ = control.line_until(
        |line| line.starts_with("%agent-state-changed"),
        "the claim broadcast",
    );

    // The split pane's shell titles itself at its first prompt (a Debian
    // bashrc PROMPT_COMMAND), and the emission is asynchronous: a snapshot
    // taken before it lands disagrees with the pane-title read after it
    // (measured on e2b Linux: "user@e2b: ~" arrived between the two reads).
    // Settle the split pane's title before capturing — poll until two
    // consecutive reads agree or the bound expires; a shell that never
    // titles keeps both reads empty.
    let split_pane = control
        .body_lines(&format!("list-panes -t {window}"))
        .iter()
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .find(|p| *p != first_pane)
        .expect("the split pane");
    let mut title_of = |pane: &str| -> String {
        control
            .body_lines(&format!("pane-title -t {pane}"))
            .join(" ")
    };
    let settle_deadline = Instant::now() + Duration::from_secs(3);
    let mut prev = title_of(&split_pane);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = title_of(&split_pane);
        if now == prev || Instant::now() > settle_deadline {
            break;
        }
        prev = now;
    }

    let snapshot = control.body_lines(&format!("client-snapshot -t {window}"));
    // Position-independent header lookup: %output/%pane-damage pushes from
    // the live panes can race the reply and land ahead of the header, and
    // first() then sees a push (measured on ubuntu CI, both retry attempts).
    let header = snapshot
        .iter()
        .find(|l| l.starts_with("snapshot "))
        .expect("the snapshot reply carries a header");
    assert_eq!(header, "snapshot 1", "snapshot header: {snapshot:?}");
    let rows = |kind: &str| -> Vec<String> {
        snapshot
            .iter()
            .filter_map(|l| l.strip_prefix(&format!("{kind} ")).map(str::to_string))
            .collect()
    };

    // workspace +W <*|-> <name>  <->  `+W: name[ active]`
    let workspaces: Vec<String> = control
        .body_lines("list-workspaces")
        .iter()
        .map(|l| {
            let (id, rest) = l.split_once(": ").unwrap();
            match rest.strip_suffix(" active") {
                Some(name) => format!("{id} * {name}"),
                None => format!("{id} - {rest}"),
            }
        })
        .collect();
    assert_eq!(rows("workspace"), workspaces);

    // session $N <*|-> +W <name>  <->  `+W: wname: $N: name`
    let expected_sessions: Vec<String> = control
        .body_lines("list-sessions")
        .iter()
        .map(|l| {
            let (ws, rest) = l.split_once(": ").unwrap();
            let (_, tail) = rest.rsplit_once(" $").unwrap();
            let (n, name) = tail.split_once(": ").unwrap();
            let marker = if format!("${n}") == b { '*' } else { '-' };
            format!("${n} {marker} {ws} {name}")
        })
        .collect();
    assert_eq!(rows("session"), expected_sessions);
    assert_eq!(
        rows("session").iter().filter(|r| r.contains(" * ")).count(),
        1
    );

    // window rows == list-windows -t <b>
    let b_windows = control.body_lines(&format!("list-windows -t {b}"));
    assert_eq!(rows("window"), b_windows);

    // pane rows' titles == pane-title per pane of list-panes -t <window>
    let panes: Vec<String> = control
        .body_lines(&format!("list-panes -t {window}"))
        .iter()
        .map(|l| l.split_whitespace().next().unwrap().to_string())
        .collect();
    assert_eq!(panes.len(), 2, "{panes:?}");
    let expected_panes: Vec<String> = panes
        .iter()
        .map(|pane| {
            let title = control
                .body_lines(&format!("pane-title -t {pane}"))
                .join(" ");
            if title.is_empty() {
                pane.clone()
            } else {
                format!("{pane} {title}")
            }
        })
        .collect();
    assert_eq!(rows("pane"), expected_panes);
    assert!(rows("pane").contains(&format!("{first_pane} my build")));

    // agent rows == list-agents
    let roster = control.body_lines("list-agents");
    assert_eq!(roster.len(), 1, "{roster:?}");
    assert_eq!(rows("agent"), roster);

    let error = control.command("client-snapshot -t @999");
    assert!(
        error.last().is_some_and(|l| l.starts_with("%error")),
        "{error:?}"
    );
    assert!(control
        .body_lines("list-commands")
        .contains(&"client-snapshot v1".to_string()));

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut daemon);
}

/// The pane's owning-workspace token from `list-agents`, so a push and the
/// roster are asserted to agree (ENH-061).
fn roster_ws(control: &mut Control, pane: &str) -> String {
    control
        .command("list-agents")
        .into_iter()
        .find(|line| line.split_whitespace().next() == Some(pane))
        .and_then(|line| {
            line.split_whitespace()
                .rev()
                .find_map(|token| token.strip_prefix("ws="))
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// par-director's replay contract: a pane exit that lands while no client
/// is connected is not lost. Pushed notifications are (`--cmd` discards
/// them; a control client is evicted at 4096 queued lines), so the ring is
/// the durable path — a client that connects AFTER the exit replays it via
/// `events --since 0`, and resumes from the head the reply names.
#[test]
fn pane_exits_replay_through_the_event_ring_after_a_reconnect() {
    let fixture = MuxFixture::new("events");
    let path = fixture.socket();

    let mut daemon = spawn_daemon(&fixture);
    wait_listening(path);
    let mut control = Control::connect(path);
    control.command("new-session -s ev");
    let pane = control
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();
    // A short-lived second pane: its exit is what the ring must keep.
    control.command("new-window -t ev -- sleep 0.3");
    let dying = control
        .body_lines("list-panes")
        .into_iter()
        .find(|id| *id != pane)
        .expect("the second pane");

    // Disconnect BEFORE the exit lands: the push has no listener, exactly
    // the gap the card closes.
    drop(control.0.shutdown(Shutdown::Both));

    // Reconnect repeatedly until the exit is in the ring; the pane may
    // need a reap tick to die and another to be recorded.
    let mut exited = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let mut probe = Control::connect(path);
        let lines = probe.body_lines("events --since 0");
        drop(probe.0.shutdown(Shutdown::Both));
        // A ring event line leads with its numeric seq — this filters out
        // the registration replay's bare `%pane-exited` line (held-dead
        // panes replay one ahead of the first reply), which carries no seq.
        if let Some(line) = lines.iter().find(|l| {
            l.split_whitespace()
                .next()
                .is_some_and(|t| t.parse::<u64>().is_ok())
                && l.contains(&format!(" %pane-exited {dying}"))
        }) {
            exited = Some(line.clone());
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let exited = exited.expect("the pane-exited event was recorded while nobody listened");
    let head: u64 = exited
        .split_whitespace()
        .next()
        .expect("event lines lead with their seq")
        .parse()
        .expect("the seq is a number");
    assert!(
        exited.contains(&format!(" %pane-exited {dying}")),
        "the event carries the wire line a live client would have received: {exited}"
    );

    // A fresh client resumes from head: nothing it has not seen. (The
    // held pane's registration-replay `%pane-exited` arrives ahead of the
    // reply on any fresh connection — the assertions below read the reply
    // body's own lines: `head ...` or `<seq> <at-ms> <wire line>`.)
    let is_event_line = |l: &str| {
        l.split_whitespace()
            .next()
            .is_some_and(|t| t.parse::<u64>().is_ok())
    };
    let mut control = Control::connect(path);
    let tail = control.body_lines(&format!("events --since {head}"));
    assert!(
        tail.iter().any(|l| l == &format!("head {head}")),
        "--since head is the resume point: {tail:?}"
    );
    assert!(
        !tail.iter().any(|l| is_event_line(l)),
        "no event rides after the head watermark: {tail:?}"
    );

    // An out-of-range `--since` is a legal empty resync to the head, and
    // the bare form reads the whole ring.
    let empty = control.body_lines("events --since 999999");
    assert!(
        empty.iter().any(|l| l == &format!("head {head}"))
            && !empty.iter().any(|l| is_event_line(l)),
        "past-head resumes at the head: {empty:?}"
    );
    assert!(
        control
            .body_lines("events")
            .iter()
            .any(|l| l.contains(&format!(" %pane-exited {dying}"))),
        "the bare form reads the ring"
    );

    drop(control.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut daemon);
}

/// The control verb's self report rides the hook pipeline end to end over
/// a live daemon: the parked state lands in the roster (state, message,
/// source `self`), a second control client observes the
/// `%agent-state-changed` broadcast, the bare form clears through the same
/// path (derived `done` for a pane no viewer shows), and a later hook
/// report re-takes the state column. The tree's sessions map is
/// HashMap-ordered — every assertion goes through the pane id, never a
/// positional index.
#[test]
fn report_state_rides_the_hook_pipeline_over_a_live_daemon() {
    let fixture = MuxFixture::new("report-state");
    let path = fixture.socket();

    let mut daemon = spawn_daemon(&fixture);
    wait_listening(path);
    let mut observer = Control::connect(path);
    let mut actor = Control::connect(path);
    // A client joins the broadcast set on its FIRST control command, not on
    // connect — the observer registers with a query before the park.
    observer.command("list-sessions");
    actor.command("new-session -s park");
    let pane = actor
        .body_lines("list-panes")
        .first()
        .expect("new-session created a pane")
        .clone();

    // The park: working with a message, provenance self.
    let reply = actor.command(&format!(
        "report-state -t {pane} -a claude -s working -m 'awaiting 2 background agents'"
    ));
    assert!(
        reply
            .iter()
            .any(|l| l.contains(&format!("{pane} claude working self"))),
        "the set reply mirrors the roster row: {reply:?}"
    );
    let broadcast = observer.line_until(
        |line| line.starts_with("%agent-state-changed"),
        "the parked-state broadcast",
    );
    // Read once the row exists, so the push and the roster are asserted to
    // agree (the ENH-061 shape the hook arc pins).
    let ws = roster_ws(&mut actor, &pane);
    let message_b64 =
        base64::engine::general_purpose::STANDARD.encode("awaiting 2 background agents");
    assert_eq!(
        broadcast,
        format!(
            "%agent-state-changed {pane} claude working source=self ws={ws} msg={message_b64}\n"
        ),
        "the observer saw the park, provenance and message included"
    );
    let roster = actor.body_lines("list-agents");
    let row = roster
        .iter()
        .find(|l| l.starts_with(&pane))
        .expect("the roster row");
    assert!(
        row.starts_with(&format!(
            "{pane} claude working self reason={message_b64} ws={ws}"
        )),
        "state, message, and source=self on the roster: {roster:?}"
    );
    assert!(
        roster[0].contains(" last_report_at="),
        "the accepted self report stamped the activity: {roster:?}"
    );

    // The clear: the bare form reports idle through the same path — done,
    // because no viewer shows the pane — and the message drops.
    let reply = actor.command(&format!("report-state -t {pane}"));
    assert!(
        reply
            .iter()
            .any(|l| l.contains(&format!("{pane} claude done scrape"))),
        "the clear reply (a never-hooked pane returns to scrape): {reply:?}"
    );
    let broadcast = observer.line_until(
        |line| line.starts_with("%agent-state-changed"),
        "the clear broadcast",
    );
    assert_eq!(
        broadcast,
        format!("%agent-state-changed {pane} claude done source=scrape ws={ws}\n"),
        "the observer saw the clear, message token gone"
    );

    // Hook authority wins back the column.
    script_reports(path, &pane, "working", None);
    let broadcast = observer.line_until(
        |line| line.starts_with("%agent-state-changed"),
        "the hook reclaim broadcast",
    );
    assert_eq!(
        broadcast,
        format!("%agent-state-changed {pane} kimi working source=hook ws={ws}\n"),
        "the hook report re-took the state"
    );
    let roster = actor.body_lines("list-agents");
    let row = roster
        .iter()
        .find(|l| l.starts_with(&pane))
        .expect("the roster row after the reclaim");
    assert!(
        row.starts_with(&format!("{pane} kimi working hook ws={ws}")),
        "the roster shows the hook provenance again: {roster:?}"
    );

    drop(actor.0.shutdown(Shutdown::Both));
    drop(observer.0.shutdown(Shutdown::Both));
    sigterm_clean(&mut daemon);
}
