//! Runtime tests for the shipped claude hook asset: the v4 nested-claude
//! guard, the identity stamp on state reports, and the release ownership
//! proof, executed against the real script over a real unix socket.
//!
//! Every hook run is detached with a double fork, so the hook's ancestry
//! ends at launchd: a gate run from inside an agent pane otherwise sits
//! under claude processes itself, and the guard would (correctly) silence
//! the top-level control run. Nested runs route the hook through two
//! claude-named wrapper scripts — two ancestry matches, so the walk must
//! classify them nested.

use super::claude_hook_asset;
use super::temp_root;
use serde_json::Value as JsonValue;
use std::fs;
use std::io::BufRead;
use std::path::Path;
use std::time::{Duration, Instant};

fn python3_or_skip() -> bool {
    std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// The claude wrapper chain: each stand-in is a shell script named exactly
/// `claude`, records its pid beside itself, and stays above its command.
fn write_claude_wrappers(root: &Path) {
    for name in ["outer", "inner"] {
        let dir = root.join(name);
        fs::create_dir(&dir).expect("wrapper dir");
        write_script(
            &dir.join("claude"),
            "#!/bin/sh\necho $$ > \"${0%/*}/pid\"\n\"$@\"\n:\n",
        );
    }
}

fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).expect("script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("exec bit");
}

/// Bind the fake control socket the hook reports through.
fn bind_bench_socket(root: &Path) -> (std::os::unix::net::UnixListener, std::path::PathBuf) {
    let sock = root.join("control.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind");
    (listener, sock)
}

/// The double-fork launcher: forks, detaches its session, forks again, and
/// runs the hook in the grandchild (ancestry: launchd), with the pane env
/// contract set. The middle process exits immediately, so the walk never
/// sees the test harness; the launcher records the hook's exit code and
/// stderr in a result file the test polls for.
const LAUNCHER_PY: &str = r#"import json, os, subprocess, sys
hook, action, payload_path, sock, mode, result_path = sys.argv[1:7]
if os.fork() > 0:
    sys.exit(0)
os.setsid()
if os.fork() > 0:
    sys.exit(0)
env = dict(os.environ)
env["PAR_MUX_ENV"] = "1"
env["PAR_MUX_SOCKET"] = sock
env["PAR_MUX_PANE_ID"] = "%0"
with open(payload_path, "rb") as stdin_file:
    if mode == "nested":
        base = os.path.dirname(hook)
        cmd = [
            os.path.join(base, "outer", "claude"),
            os.path.join(base, "inner", "claude"),
            "sh", hook, action,
        ]
        exe = cmd[0]
    elif mode == "top":
        cmd = ["sh", hook, action]
        exe = "/bin/sh"
    else:
        with open(mode) as spec_file:
            spec = json.load(spec_file)
        cmd, exe = spec["argv"], spec["exe"]
    proc = subprocess.run(cmd, executable=exe, stdin=stdin_file, env=env, capture_output=True, timeout=float(sys.argv[7]))
tmp_path = result_path + ".part"
with open(tmp_path, "w") as out:
    out.write(json.dumps({"code": proc.returncode, "err": proc.stderr.decode()}))
os.replace(tmp_path, result_path)
"#;

/// Run the hook once, fully detached, and resolve with the run's exit code
/// and stderr once it has finished.
fn run_hook_detached(
    root: &Path,
    tag: &str,
    action: &str,
    payload: &str,
    sock: &Path,
    nested: bool,
) -> JsonValue {
    run_hook_mode(
        root,
        tag,
        action,
        payload,
        sock,
        if nested { "nested" } else { "top" },
    )
}

/// [`run_hook_detached`] with the launcher mode spelled out: `top`,
/// `nested`, or the path of a `{"exe", "argv"}` spec for the chain to run.
fn run_hook_mode(
    root: &Path,
    tag: &str,
    action: &str,
    payload: &str,
    sock: &Path,
    mode: &str,
) -> JsonValue {
    let payload_path = root.join(format!("{tag}.payload"));
    fs::write(&payload_path, payload).expect("payload");
    let result_path = root.join(format!("{tag}.result"));
    let launcher_path = root.join(format!("{tag}.launcher.py"));
    fs::write(&launcher_path, LAUNCHER_PY).expect("launcher");
    std::process::Command::new("python3")
        .arg(&launcher_path)
        .arg(root.join("par-mux-claude-session-hook.sh"))
        .arg(action)
        .arg(&payload_path)
        .arg(sock)
        .arg(mode)
        .arg(&result_path)
        .arg(crate::mux::test_wait::CEILING.as_secs().to_string())
        .spawn()
        .expect("launcher spawns")
        // The launcher's top process exits as soon as it forks; the hook
        // itself runs in the detached grandchild.
        .wait()
        .expect("launcher wait");
    let deadline = Instant::now() + crate::mux::test_wait::CEILING;
    while !result_path.exists() {
        assert!(Instant::now() < deadline, "{tag}: the hook never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
    serde_json::from_str(&fs::read_to_string(&result_path).expect("result")).expect("result JSON")
}

/// Drain connections until `want` request lines arrive or `timeout` passes
/// — `want: 0` waits the whole window to prove nothing ever connected. The
/// accepted streams inherit the listener's nonblocking mode, so reads poll
/// with WouldBlock instead of `set_read_timeout` (EINVAL on macOS for a
/// socket accepted nonblocking).
fn collect_requests(
    listener: &std::os::unix::net::UnixListener,
    want: usize,
    timeout: Duration,
) -> Vec<String> {
    listener.set_nonblocking(true).expect("nonblocking");
    let deadline = Instant::now() + timeout;
    let mut requests = Vec::new();
    // The loop drains the FULL window when want is 0 — a satisfied-count
    // early exit would never poll, and a silence assertion would pass
    // without waiting.
    while Instant::now() < deadline {
        if want > 0 && requests.len() >= want {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let mut reader = std::io::BufReader::new(stream);
                let mut line = String::new();
                let read_deadline = Instant::now() + crate::mux::test_wait::CEILING;
                loop {
                    match reader.read_line(&mut line) {
                        Ok(0) | Ok(_) => break,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            if Instant::now() >= read_deadline {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                if !line.trim().is_empty() {
                    requests.push(line);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => panic!("accept failed: {err}"),
        }
    }
    requests
}

/// The v4 nested-claude guard, executed for real: the shipped script speaks
/// for a top-level claude and stays silent when the claude it serves was
/// spawned by another claude — both the SessionStart report that used to
/// re-key the parent's claim and the SessionEnd release that used to wipe
/// it. Acceptance criteria 1 and 2, hook side: nothing leaves the nested
/// run, so the pane's claim, roster entry, and resume identity are untouched.
///
/// Load-sensitive: the test asserts on the hook's recorded wire calls
/// inside a bounded collect window, and under full-gate parallel load
/// the scripted claude wrapper's output landed after the window (a late
/// release recorded, measured 2026-11-01 at 8.0s vs the solo 4.4s run),
/// so it joins the deferred set like the PTY/attach suites.
#[cfg(unix)]
#[test]
#[ignore = "load-sensitive: bounded wire-collect window flaked under full-gate parallel load (2026-11-01)"]
fn the_hook_speaks_at_top_level_and_stays_silent_for_a_nested_claude() {
    if !python3_or_skip() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let root = temp_root();
    let hook = root.path().join("par-mux-claude-session-hook.sh");
    fs::write(&hook, claude_hook_asset()).expect("hook asset");
    write_claude_wrappers(root.path());
    let (listener, sock) = bind_bench_socket(root.path());

    // Top-level: the SessionStart identity report goes out.
    let done = run_hook_detached(
        root.path(),
        "top-session",
        "session",
        r#"{"session_id":"s-parent","transcript_path":"/tmp/parent.jsonl","source":"startup"}"#,
        &sock,
        false,
    );
    assert_eq!(done["code"], 0, "the hook exits clean: {done}");
    let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
    assert_eq!(requests.len(), 1, "exactly one request: {requests:?}");
    let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
    assert_eq!(request["method"], "pane.report_agent_session", "{request}");
    assert_eq!(
        request["params"]["agent_session_id"], "s-parent",
        "{request}"
    );
    assert_eq!(
        request["params"]["agent_session_path"], "/tmp/parent.jsonl",
        "{request}"
    );
    assert_eq!(
        request["params"]["session_start_source"], "startup",
        "{request}"
    );
    assert_eq!(
        request["params"]["session_resume_argv"][2], "s-parent",
        "the resume argv is intact: {request}"
    );
    // No agent_pid here, BY DESIGN: the double-fork launcher severs the
    // hook's ancestry (launchd above it), so the v5 stamp's ancestry walk
    // finds no claude parent and the hook correctly sends none — the
    // daemon falls back to label liveness, the documented degradation.
    // The stamp itself is pinned by
    // `only_a_claude_program_counts_as_a_claude_ancestor`.
    assert!(
        request["params"].get("agent_pid").is_none(),
        "a severed ancestry sends no stamp: {request}"
    );

    // Nested: the child's SessionStart sends nothing (the report that used
    // to re-key the parent's claim to the child's session).
    run_hook_detached(
        root.path(),
        "nested-session",
        "session",
        r#"{"session_id":"s-child","transcript_path":"/tmp/child.jsonl","source":"startup"}"#,
        &sock,
        true,
    );
    let requests = collect_requests(&listener, 0, Duration::from_millis(800));
    assert!(
        requests.is_empty(),
        "a nested claude sends nothing: {requests:?}"
    );

    // Nested release: the child's SessionEnd sends nothing (the half that
    // used to wipe the parent's claim outright).
    run_hook_detached(
        root.path(),
        "nested-release",
        "release",
        r#"{"session_id":"s-child","reason":"clear"}"#,
        &sock,
        true,
    );
    let requests = collect_requests(&listener, 0, Duration::from_millis(800));
    assert!(
        requests.is_empty(),
        "a nested claude releases nothing: {requests:?}"
    );
}

/// Every v4 report carries the session id: a UserPromptSubmit state report
/// re-establishes a claim that lost its identity without waiting for a
/// SessionStart, and the SessionEnd release carries the ownership proof the
/// daemon's release guard checks.
#[cfg(unix)]
#[test]
fn the_hook_stamps_identity_on_state_reports_and_a_proof_on_its_release() {
    if !python3_or_skip() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let root = temp_root();
    let hook = root.path().join("par-mux-claude-session-hook.sh");
    fs::write(&hook, claude_hook_asset()).expect("hook asset");
    let (listener, sock) = bind_bench_socket(root.path());

    let done = run_hook_detached(
        root.path(),
        "top-prompt",
        "prompt",
        r#"{"session_id":"s-parent","transcript_path":"/tmp/parent.jsonl","prompt":"hi"}"#,
        &sock,
        false,
    );
    assert_eq!(done["code"], 0, "{done}");
    let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
    assert_eq!(request["method"], "pane.report_agent", "{request}");
    assert_eq!(request["params"]["state"], "working", "{request}");
    assert_eq!(
        request["params"]["agent_session_id"], "s-parent",
        "{request}"
    );
    assert_eq!(
        request["params"]["agent_session_path"], "/tmp/parent.jsonl",
        "{request}"
    );

    let done = run_hook_detached(
        root.path(),
        "top-release",
        "release",
        r#"{"session_id":"s-parent","reason":"prompt_input_exit"}"#,
        &sock,
        false,
    );
    assert_eq!(done["code"], 0, "{done}");
    let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
    assert_eq!(request["method"], "pane.release_agent", "{request}");
    assert_eq!(
        request["params"]["agent_session_id"], "s-parent",
        "{request}"
    );
}

/// Claude fires SessionEnd with reason "clear" when the user runs /clear
/// (and "resume"/"fork" for the re-key fires) — those are re-keys, not
/// exits: the agent keeps running, and SessionStart(source=clear)
/// re-registers the SAME pane's claim moments later. A release there
/// blanked the roster's host-probed project line for a probe cycle on
/// every /clear (the daemon's release wipes the pane's host telemetry;
/// Paul's 2026-11-27 report with screenshot). The release arm therefore
/// releases on real end reasons and stays silent on "clear".
#[cfg(unix)]
#[test]
fn a_clear_reason_session_end_does_not_release_the_claim() {
    if !python3_or_skip() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let root = temp_root();
    let hook = root.path().join("par-mux-claude-session-hook.sh");
    fs::write(&hook, claude_hook_asset()).expect("hook asset");
    let (listener, sock) = bind_bench_socket(root.path());

    // The /clear fire: SessionEnd, reason "clear" — nothing leaves.
    let done = run_hook_detached(
        root.path(),
        "clear-release",
        "release",
        r#"{"session_id":"s-parent","reason":"clear"}"#,
        &sock,
        false,
    );
    assert_eq!(done["code"], 0, "{done}");
    let requests = collect_requests(&listener, 0, Duration::from_millis(800));
    assert!(
        requests.is_empty(),
        "a reason=clear SessionEnd is a re-key, not an exit: {requests:?}"
    );

    // Positive control: a real end reason still releases, with the proof.
    let done = run_hook_detached(
        root.path(),
        "exit-release",
        "release",
        r#"{"session_id":"s-parent","reason":"prompt_input_exit"}"#,
        &sock,
        false,
    );
    assert_eq!(done["code"], 0, "{done}");
    let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
    assert_eq!(request["method"], "pane.release_agent", "{request}");
    assert_eq!(
        request["params"]["agent_session_id"], "s-parent",
        "{request}"
    );
}

/// Only a process whose PROGRAM is claude counts in the ancestry. A shell
/// holding claude in its `-c` text (fish or sh as the login shell, a start
/// command the shell stays above), a `claude-wrapper` script and a claude
/// named in an argument are not a second claude, so the hook still reports
/// and stamps the real claude's pid; a claude below a claude stays silent.
#[cfg(unix)]
#[test]
fn only_a_claude_program_counts_as_a_claude_ancestor() {
    if !python3_or_skip() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let root = temp_root();
    let at = |name: &str| root.path().join(name).to_string_lossy().into_owned();
    let hook = at("par-mux-claude-session-hook.sh");
    // The shipped hook gives ps 2 s and reads a timeout as no ancestry, which
    // a loaded machine reaches: every case here asserts on the ancestry, so
    // this copy waits for ps as long as the test waits for anything.
    let asset = claude_hook_asset();
    assert_eq!(asset.matches("timeout=2,").count(), 1, "the ps limit moved");
    let limit = format!("timeout={},", crate::mux::test_wait::CEILING.as_secs());
    fs::write(&hook, asset.replace("timeout=2,", &limit)).expect("hook asset");
    write_claude_wrappers(root.path());
    write_script(
        &root.path().join("claude-wrapper"),
        "#!/bin/sh\n\"$@\"\n:\n",
    );
    write_script(
        &root.path().join("serve.js"),
        "\"$1\" sh \"$2\" \"$3\"\n:\n",
    );
    let (listener, sock) = bind_bench_socket(root.path());

    let claude = at("outer/claude");
    let inner = at("inner/claude");
    let run = |tag: &str, argv: Vec<&str>| {
        let spec = root.path().join(format!("{tag}.spec"));
        // The shells are all played by /bin/sh under the argv[0] the case
        // names: the hook reads nothing but the ps command line.
        fs::write(
            &spec,
            serde_json::json!({"exe": "/bin/sh", "argv": argv}).to_string(),
        )
        .expect("spec");
        let done = run_hook_mode(
            root.path(),
            tag,
            "session",
            r#"{"session_id":"s-parent","source":"startup"}"#,
            &sock,
            &spec.to_string_lossy(),
        );
        assert_eq!(done["code"], 0, "{tag}: {done}");
    };

    let through = r#""$0" sh "$1" "$2"; :"#;
    let reporting: [(&str, Vec<&str>); 6] = [
        (
            "fish-c",
            vec!["fish", "-c", through, &claude, &hook, "session"],
        ),
        (
            "login-sh-c",
            vec!["-sh", "-c", through, &claude, &hook, "session"],
        ),
        (
            "dash-ic",
            vec!["dash", "-ic", through, &claude, &hook, "session"],
        ),
        (
            "bash-compound",
            vec![
                "bash",
                "-c",
                r#": claude --model opus; "$0" sh "$1" "$2"; :"#,
                &claude,
                &hook,
                "session",
            ],
        ),
        (
            "claude-wrapper",
            vec!["sh", "claude-wrapper", &claude, "sh", &hook, "session"],
        ),
        (
            "claude-argument",
            vec![
                "node",
                "serve.js",
                &claude,
                &hook,
                "session",
                "--settings",
                "/x/claude-cfg/s.json",
            ],
        ),
    ];
    for (tag, mut argv) in reporting {
        // Script operands are named relative to the temp root.
        let script = at(argv[1]);
        if matches!(tag, "claude-wrapper" | "claude-argument") {
            argv[1] = &script;
        }
        run(tag, argv);
        let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
        assert_eq!(requests.len(), 1, "{tag}: the hook reports: {requests:?}");
        let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
        let pid: u64 = fs::read_to_string(root.path().join("outer/pid"))
            .expect("claude pid")
            .trim()
            .parse()
            .expect("pid");
        assert_eq!(request["params"]["agent_pid"], pid, "{tag}: {request}");
    }

    let cli = at("node_modules/@anthropic-ai/claude-code/cli.js");
    fs::create_dir_all(Path::new(&cli).parent().expect("parent")).expect("package dir");
    fs::copy(root.path().join("serve.js"), &cli).expect("cli.js");
    let node = at("node");
    std::os::unix::fs::symlink("/bin/sh", &node).expect("node stand-in");
    let shell_between = r#""$0" bash -c '"$0" sh "$1" "$2"; :' "$1" "$2" "$3"; :"#;
    let node_between = r#""$0" "$1" "$2" "$3" "$4" "$5"; :"#;
    let silent: [(&str, Vec<&str>); 2] = [
        (
            "claude-shell-claude",
            vec!["sh", "-c", shell_between, &claude, &inner, &hook, "session"],
        ),
        (
            "node-claude-below-claude",
            vec![
                "sh",
                "-c",
                node_between,
                &node,
                &cli,
                &inner,
                &hook,
                "session",
                "",
            ],
        ),
    ];
    for (tag, argv) in silent {
        run(tag, argv);
        let requests = collect_requests(&listener, 0, Duration::from_millis(800));
        assert!(requests.is_empty(), "{tag}: nested: {requests:?}");
    }

    // claude's native install: the resolved program path ends
    // `claude/versions/<version>`, so its base name names no claude. ps shows
    // that path only as the program word, so it is the argv[0] of the /bin/sh
    // that runs the chain.
    let native = at("claude/versions/2.1.358");
    let pid_file = at("native.pid");
    let native_alone = format!(r#"echo $$ > "{pid_file}"; sh "$1" "$2"; :"#);
    run(
        "native-install",
        vec![&native, "-c", &native_alone, "sh", &hook, "session"],
    );
    let requests = collect_requests(&listener, 1, crate::mux::test_wait::CEILING);
    assert_eq!(
        requests.len(),
        1,
        "native-install: the hook reports: {requests:?}"
    );
    let request: JsonValue = serde_json::from_str(requests[0].trim()).expect("JSON line");
    let pid: u64 = fs::read_to_string(&pid_file)
        .expect("native pid")
        .trim()
        .parse()
        .expect("pid");
    assert_eq!(
        request["params"]["agent_pid"], pid,
        "native-install: {request}"
    );

    run(
        "native-below-claude",
        vec![
            "sh",
            "-c",
            r#""$0" bash -c 'exec -a "$0" /bin/sh -c "sh \"\$1\" \"\$2\"; :" sh "$1" "$2"' "$1" "$2" "$3"; :"#,
            &claude,
            &native,
            &hook,
            "session",
        ],
    );
    let requests = collect_requests(&listener, 0, Duration::from_millis(800));
    assert!(requests.is_empty(), "native-below-claude: {requests:?}");
}
