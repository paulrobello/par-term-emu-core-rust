//! `par-mux --cmd`: the one-shot client mode, driven through the real binary
//! against a real daemon.

#![cfg(feature = "mux")]

// ARC-106: cargo sets CARGO_BIN_EXE_par-mux even when the bin's
// required-features are unmet, so a plain-`mux` build would silently exec a
// stale target/debug/par-mux. Fail loudly instead.
#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{pane_ids, spawn_daemon, wait_listening, wait_registered, DaemonGuard, MuxFixture};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `-T` for a wait or start the test DRIVES to completion: the hang
/// ceiling, not a latency budget (10-15 s timed out at host load ~200).
const DRIVEN_MS: u64 = common::CEILING.as_secs() * 1000;

/// Upper bound on one CLI invocation. A client that never exits (a hung
/// pipe read) must fail the test, not wedge the run. Above [`DRIVEN_MS`],
/// so a CLI whose own `-T` expires reports that instead of being killed.
const CLI_DEADLINE: Duration = Duration::from_secs(common::CEILING.as_secs() + 30);

/// What one `par-mux` invocation produced.
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run the par-mux binary with `args`, bounded by [`CLI_DEADLINE`].
fn par_mux(args: &[&str]) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Hermetic against the operator's ambient mux env: the attach
        // ladder treats $PAR_MUX_SOCKET as an explicit target, so a caller
        // shell pointing at some daemon would flip every no-flag attach
        // case in this file.
        .env_remove("PAR_MUX_SOCKET");
    run_par_mux(command)
}

/// Spawn a configured par-mux `Command` and collect its exit code and
/// both streams, bounded by [`CLI_DEADLINE`].
fn run_par_mux(mut command: Command) -> Run {
    let args = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut child = command
        .stdin(Stdio::null())
        .spawn()
        .expect("par-mux spawns");
    let mut out_pipe = child.stdout.take().expect("stdout piped");
    let mut err_pipe = child.stderr.take().expect("stderr piped");
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + CLI_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll par-mux") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("par-mux {args:?} did not exit within {CLI_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Run {
        code: status.code(),
        stdout: out.join().expect("stdout reader"),
        stderr: err.join().expect("stderr reader"),
    }
}

/// [`run_par_mux`] with stderr in `log` and no pipes. A pipe's
/// close-on-exec flag is set only after the pipe exists, so a process
/// spawned from another thread in that window inherits it and keeps the
/// reader waiting for an end of file that never comes. A log file is
/// created with the flag already set.
fn run_par_mux_logged(mut command: Command, log: &Path) -> Run {
    let stderr = std::fs::File::create(log).expect("create the par-mux log");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr));
    let mut child = command.spawn().expect("par-mux spawns");
    let deadline = Instant::now() + CLI_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll par-mux") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "par-mux did not exit within {CLI_DEADLINE:?}; see {}",
                log.display()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Run {
        code: status.code(),
        stdout: String::new(),
        stderr: std::fs::read_to_string(log).expect("read the par-mux log"),
    }
}

/// `par-mux --socket <path> --cmd <command>`.
fn cmd(socket: &Path, command: &str) -> Run {
    let socket = socket.to_str().expect("utf-8 socket path");
    par_mux(&["--socket", socket, "--cmd", command])
}

/// [`cmd`], requiring success.
fn cmd_ok(socket: &Path, command: &str) -> String {
    let run = cmd(socket, command);
    assert_eq!(
        run.code,
        Some(0),
        "{command:?} must succeed; stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    run.stdout
}

#[test]
fn empty_cmd_is_a_usage_error_before_connecting() {
    let fixture = MuxFixture::new("cliempty");
    for command in ["", "   ", "\t\r\n"] {
        let run = cmd(fixture.socket(), command);
        assert_eq!(run.code, Some(2), "stderr={:?}", run.stderr);
        assert!(run.stderr.contains("empty command"), "{:?}", run.stderr);
        assert!(run.stdout.is_empty());
    }
}

#[test]
fn blank_control_lines_receive_an_error_reply() {
    let fixture = MuxFixture::new("cliblank");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).unwrap();
    for command in ["", "   "] {
        let reply = client
            .send_checked_timeout(command, common::CEILING)
            .expect("every control line gets a reply");
        assert!(!reply.ok);
        assert_eq!(reply.body, ["empty command"]);
    }
}

#[test]
fn cmd_help_lists_every_registered_verb_without_a_daemon() {
    let fixture = MuxFixture::new("clihelp");
    let run = cmd(fixture.socket(), "help");
    assert_eq!(run.code, Some(0), "stderr={:?}", run.stderr);
    let schema: serde_json::Value =
        serde_json::from_str(par_mux::mux::command::COMMAND_SCHEMA_JSON).unwrap();
    for entry in schema["commands"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        assert!(
            run.stdout.lines().any(|line| line == name),
            "missing {name}: {}",
            run.stdout
        );
    }
    assert!(run.stdout.lines().any(|line| line == "report-state"));
}

#[test]
fn unknown_cmd_points_to_help() {
    let fixture = MuxFixture::new("cliunknown");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let run = cmd(fixture.socket(), "bogus-verb");
    assert_ne!(run.code, Some(0));
    assert!(
        run.stderr.contains("unknown command: bogus-verb"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("--cmd help"), "{}", run.stderr);
}

/// A daemon on the fixture's socket with one session in it.
fn daemon_with_session(fixture: &MuxFixture, session: &str) -> DaemonGuard {
    let daemon = spawn_daemon(fixture);
    wait_listening(fixture.socket());
    cmd_ok(fixture.socket(), &format!("new-session -s {session}"));
    daemon
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn send_keys_from_the_cli_drives_a_live_pane() {
    let fixture = MuxFixture::new("clikeys");
    let _daemon = daemon_with_session(&fixture, "clikeys");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    // The shell echoes the typed line back with the quote/caret still in
    // it, so only the EXECUTED output contains the joined marker.
    #[cfg(unix)]
    let typed = r#"echo CLI""-MARK"#;
    #[cfg(windows)]
    let typed = "echo CLI^-MARK";
    let sent = cmd_ok(socket, &format!("send-keys -t {pane} '{typed}' Enter"));
    assert!(sent.is_empty(), "send-keys prints nothing: {sent:?}");

    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen.lines().any(|l| l.trim() == "CLI-MARK") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never ran the CLI-sent command; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A fixture daemon's pane with no command runs the shell the fixture
/// pins, not the developer's login shell: whatever that shell prints at
/// startup lands in the pane and displaces the rows other tests wait for.
/// macOS only, like the pin; `PAR_TEST_PANE_SHELL` replaces it.
#[cfg(target_os = "macos")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_fixture_pane_runs_the_pinned_shell() {
    if std::env::var_os("PAR_TEST_PANE_SHELL").is_some() {
        return;
    }
    let fixture = MuxFixture::new("pinnedshell");
    let _daemon = daemon_with_session(&fixture, "pinnedshell");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    // Keys written before the fresh pane's shell reads can be lost.
    common::wait_prompt(socket, &pane);
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} 'echo PINNED-SHELL-IS $0' Enter"),
    );

    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen
            .lines()
            .any(|l| l.trim() == "PINNED-SHELL-IS /bin/sh")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane runs the developer's shell, not the pinned one; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_multi_line_reply_prints_one_line_per_reply_line_without_framing() {
    let fixture = MuxFixture::new("clilist");
    let _daemon = daemon_with_session(&fixture, "clilist");
    let socket = fixture.socket();
    let first = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    cmd_ok(socket, &format!("split-window -h -t {first}"));

    let listed = cmd_ok(socket, "list-panes");
    let lines: Vec<&str> = listed.lines().collect();
    assert_eq!(lines.len(), 2, "two panes, two lines: {listed:?}");
    for line in &lines {
        assert!(
            !line.starts_with("%begin") && !line.starts_with("%end") && !line.starts_with("%error"),
            "reply framing leaked into stdout: {listed:?}"
        );
    }
    assert_eq!(
        pane_ids(&listed).len(),
        2,
        "each line is one pane id: {listed:?}"
    );
}

/// `split-window -c DIR` (card 01a0d9b2fb02): the new pane's shell actually
/// runs in DIR — `pwd` names it — and a `-c` naming a directory that does
/// not exist succeeds anyway, degrading to home with a visible note.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn split_window_c_starts_the_pane_in_the_directory() {
    let fixture = MuxFixture::new("clicwd");
    let _daemon = daemon_with_session(&fixture, "clicwd");
    let socket = fixture.socket();
    let first = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    let dir = tempfile::tempdir().expect("temp dir");
    let target_dir = dir.path().canonicalize().unwrap();
    let split = cmd_ok(
        socket,
        &format!("split-window -t {first} -c {}", dir.path().display()),
    )
    .trim()
    .to_string();
    cmd_ok(socket, &format!("send-keys -t {split} 'pwd' Enter"));
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {split}"));
        if screen
            .lines()
            .any(|l| l.trim() == target_dir.to_str().unwrap())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the split pane never reported the -c cwd; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // A gone directory degrades to home rather than failing the command;
    // the note is on the new pane's screen.
    let gone = cmd_ok(
        socket,
        &format!("split-window -t {first} -c /nonexistent-par-mux-c"),
    )
    .trim()
    .to_string();
    let noted = cmd_ok(socket, &format!("capture-pane -t {gone}"));
    assert!(
        noted.contains("is gone; pane started in"),
        "the fallback note is visible; screen:\n{noted}"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_error_reply_exits_non_zero_with_the_message_on_stderr() {
    let fixture = MuxFixture::new("clierr");
    let _daemon = daemon_with_session(&fixture, "clierr");

    let run = cmd(fixture.socket(), "send-keys -t %999 x");
    assert_eq!(
        run.code,
        Some(1),
        "an %error reply exits 1: {:?}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "nothing on stdout: {:?}", run.stdout);
    assert!(
        run.stderr.contains("no such pane"),
        "the daemon's error text reaches stderr: {:?}",
        run.stderr
    );

    let run = cmd(fixture.socket(), "no-such-command");
    assert_ne!(
        run.code,
        Some(0),
        "an unknown command fails: {:?}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "nothing on stdout: {:?}", run.stdout);
    assert!(!run.stderr.is_empty(), "the failure is reported on stderr");
}

/// One invocation carries one command. The wire is line-based, so a
/// newline inside the command used to end it and start another: text
/// forwarded through a `send-keys` payload could run `kill-server`. The
/// client refuses it before anything reaches the daemon.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_newline_inside_a_command_is_refused_before_it_reaches_the_daemon() {
    let fixture = MuxFixture::new("clinewline");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    for command in [
        "list-sessions\nkill-server",
        "list-sessions\r\nkill-server",
        "send-keys -t %0 -l 'first line\nkill-session'",
    ] {
        let run = cmd(socket, command);
        assert_eq!(run.code, Some(2), "{command:?}; stderr: {}", run.stderr);
        assert!(run.stdout.is_empty(), "nothing ran: {:?}", run.stdout);
        assert!(
            run.stderr.contains("command contains a newline"),
            "the refusal names the reason: {}",
            run.stderr
        );
    }
    assert!(
        cmd_ok(socket, "list-sessions").contains("work"),
        "the daemon and its session survived"
    );

    // The library client refuses the same input for every embedder.
    let mut client = par_mux::mux::MuxClient::connect(socket).expect("connect");
    let err = client
        .send_checked("list-sessions\nkill-server")
        .expect_err("a newline is refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        client
            .send_checked("list-sessions")
            .expect("still usable")
            .ok,
        "the client stays in step with the daemon"
    );
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn no_daemon_fails_fast_and_does_not_start_one() {
    let fixture = MuxFixture::new("clinone");
    let started = Instant::now();
    let run = cmd(fixture.socket(), "list-sessions");
    assert_eq!(run.code, Some(1), "no daemon exits 1: {:?}", run.stderr);
    assert!(
        run.stderr.contains("no daemon running"),
        "the reason is on stderr: {:?}",
        run.stderr
    );
    assert!(run.stdout.is_empty(), "nothing on stdout: {:?}", run.stdout);
    assert!(
        // timing: under the 10 s spawn-connect deadline.
        started.elapsed() < Duration::from_secs(8),
        "a one-shot command must not wait on a spawn: {:?}",
        started.elapsed()
    );
    assert!(
        par_mux::mux::connect_local_stream(fixture.socket()).is_err(),
        "client mode must never start a daemon"
    );
}

/// The positional NAME resolves through `default_socket_path`, the same
/// helper the daemon binds with, on both transports.
#[test]
fn the_named_form_reaches_the_daemon_on_the_named_default_socket() {
    let fixture = MuxFixture::new("cliname");
    // Short and unique: macOS caps a Unix socket path at 104 bytes.
    let name = format!(
        "t{}",
        fixture
            .socket()
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.rsplit('-').next())
            .expect("fixture name carries a unique suffix")
    );
    let socket = par_mux::mux::default_socket_path(&name);
    let state_dir = fixture.state_dir();
    let daemon = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        // The pane env contract marks a nested daemon — a gate run from
        // inside a par-mux pane must behave like CI.
        .env_remove("PAR_MUX_ENV")
        .arg(&name)
        .arg("--state-dir")
        .arg(&state_dir)
        .arg("--foreground")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon spawns");
    let daemon = NamedDaemon {
        child: daemon,
        socket,
    };
    wait_listening(&daemon.socket);

    let run = par_mux(&[&name, "--cmd", "version"]);
    assert_eq!(run.code, Some(0), "version succeeds: {:?}", run.stderr);
    assert!(
        run.stdout.contains(par_mux::mux::build_stamp()),
        "the named form reached this daemon: {:?}",
        run.stdout
    );
}

/// A daemon bound to a named default socket outside the fixture dir: killed,
/// and its socket remnant removed, on drop.
struct NamedDaemon {
    child: std::process::Child,
    socket: std::path::PathBuf,
}

impl Drop for NamedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// A pane runs `$PAR_MUX_BIN` in client mode against its own daemon with no
/// `par-mux` on PATH: the env contract names the daemon executable and the
/// socket, and the pane's identity vars match the session it lives in.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_reaches_its_daemon_through_par_mux_bin() {
    let fixture = MuxFixture::new("clibin");
    let _daemon = daemon_with_session(&fixture, "clibin");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    #[cfg(unix)]
    let typed = r#"echo "ID=$PAR_MUX_SESSION_ID/$PAR_MUX_SESSION/$PAR_MUX_WINDOW_ID" && "$PAR_MUX_BIN" --socket "$PAR_MUX_SOCKET" --cmd version | sed 's/^/BIN-/'"#;
    #[cfg(windows)]
    let typed = r#"echo ID=%PAR_MUX_SESSION_ID%/%PAR_MUX_SESSION%/%PAR_MUX_WINDOW_ID% & "%PAR_MUX_BIN%" --socket "%PAR_MUX_SOCKET%" --cmd version"#;
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} -l '{}'", typed.replace('\'', r"'\''")),
    );
    cmd_ok(socket, &format!("send-keys -t {pane} Enter"));

    let stamp = par_mux::mux::build_stamp();
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        let ran_identity = screen.lines().any(|l| l.trim() == "ID=$0/clibin/@0");
        let ran_client = screen
            .lines()
            .any(|l| !l.contains("PAR_MUX_BIN") && l.contains(stamp));
        if ran_identity && ran_client {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the pane never reached its daemon via PAR_MUX_BIN; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A relative `--socket` is resolved against the working directory before
/// the daemon seeds its panes, so `PAR_MUX_SOCKET` is always absolute and
/// a pane started in another directory still reaches its own daemon. The
/// variable used to carry the relative spelling verbatim.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[cfg(unix)]
#[test]
fn a_relative_socket_path_reaches_panes_as_an_absolute_path() {
    let fixture = MuxFixture::new("clirelsock");
    let elsewhere = fixture.dir().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("the pane's directory");
    let child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .args(["--socket", "rel.sock", "--state-dir"])
        .arg(fixture.state_dir())
        .arg("--foreground")
        .current_dir(fixture.dir())
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon spawns");
    let mut daemon = DaemonGuard::wrap(child);
    let socket = fixture.dir().join("rel.sock");
    wait_listening(&socket);

    cmd_ok(
        &socket,
        &format!(
            r#"new-session -s env -c '{}' -- sh -c 'case "$PAR_MUX_SOCKET" in /*) "$PAR_MUX_BIN" --socket "$PAR_MUX_SOCKET" --cmd version >/dev/null && echo SOCKET_OK ;; esac; sleep 30'"#,
            elsewhere.display().to_string().replace('\'', r"'\''")
        ),
    );
    let pane = pane_ids(&cmd_ok(&socket, "list-panes -t $0"))
        .first()
        .expect("the session has a pane")
        .clone();
    wait_line(&socket, &pane, "SOCKET_OK");
    common::sigterm_clean(&mut daemon);
}

/// Wait until `pane`'s screen has a line equal to `want`.
fn wait_line(socket: &Path, pane: &str, want: &str) {
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen.lines().any(|l| l.trim() == want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never printed {want:?}; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Type a line into `pane` that prints `VAR` as `<tag>=[value]`.
fn echo_var(socket: &Path, pane: &str, tag: &str, var: &str) {
    #[cfg(unix)]
    let typed = format!("echo {tag}=[\"${var}\"]");
    #[cfg(windows)]
    let typed = format!("echo {tag}=[%{var}%]");
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} -l '{}'", typed.replace('\'', r"'\''")),
    );
    cmd_ok(socket, &format!("send-keys -t {pane} Enter"));
}

/// What [`echo_var`] prints for a var the pane does NOT have: sh expands an
/// unset var to empty; cmd.exe echoes the literal `%VAR%` (QA-147 family).
fn absent_line(tag: &str, var: &str) -> String {
    #[cfg(unix)]
    {
        let _ = var;
        format!("{tag}=[]")
    }
    #[cfg(windows)]
    {
        format!("{tag}=[%{var}%]")
    }
}

/// tmux `set-environment` semantics: a pane created after the call sees the
/// session value, a pane created before does not, and `new-session -e`
/// seeds the first pane.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn session_environment_reaches_new_panes_only() {
    let fixture = MuxFixture::new("clienv");
    let daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    let session = cmd_ok(socket, "new-session -s clienv -e 'SEEDED=from -e'");
    let session = session.trim();
    let before = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    cmd_ok(
        socket,
        &format!("set-environment -t {session} PMX_LATE 'late value'"),
    );
    let after = cmd_ok(socket, &format!("split-window -t {before}"));
    let after = after.trim();

    echo_var(socket, &before, "SEED", "SEEDED");
    wait_line(socket, &before, "SEED=[from -e]");
    echo_var(socket, &before, "OLD", "PMX_LATE");
    wait_line(socket, &before, &absent_line("OLD", "PMX_LATE"));
    echo_var(socket, after, "NEW", "PMX_LATE");
    wait_line(socket, after, "NEW=[late value]");

    cmd_ok(socket, &format!("set-environment -t {session} -u PMX_LATE"));
    let unset = cmd_ok(socket, &format!("split-window -t {after}"));
    let unset = unset.trim();
    echo_var(socket, unset, "GONE", "PMX_LATE");
    wait_line(socket, unset, &absent_line("GONE", "PMX_LATE"));

    let bad = cmd(socket, "set-environment -t $99 X y");
    assert_eq!(bad.code, Some(1), "unknown session is an error");
    drop(daemon);
}

/// Run the binary with `PAR_MUX_SOCKET` naming `socket` and no explicit
/// `--socket`/NAME: what a command typed inside a pane of that daemon sees.
/// `PAR_MUX_ENV` is stripped so the suite may itself run inside a pane.
fn par_mux_env(socket: &Path, args: &[&str]) -> Run {
    let mut child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .args(args)
        .env("PAR_MUX_SOCKET", socket)
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("par-mux spawns");
    let mut out_pipe = child.stdout.take().expect("stdout piped");
    let mut err_pipe = child.stderr.take().expect("stderr piped");
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out_pipe.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err_pipe.read_to_string(&mut s);
        s
    });
    let deadline = Instant::now() + CLI_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll par-mux") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("par-mux {args:?} did not exit within {CLI_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Run {
        code: status.code(),
        stdout: out.join().expect("stdout reader"),
        stderr: err.join().expect("stderr reader"),
    }
}

/// A daemon a test holds no `Child` for (the `--restart` successor is a
/// detached grandchild): shutdown is asked over the socket on drop instead.
#[cfg(unix)]
struct EnvDaemonGuard {
    socket: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for EnvDaemonGuard {
    fn drop(&mut self) {
        if let Ok(mut stream) = par_mux::mux::connect_local_stream(&self.socket) {
            use std::io::Write;
            let _ = writeln!(stream, "kill-server");
            let _ = stream.flush();
        }
    }
}

/// The pane env contract's socket var is the CLI's fallback target: with
/// `PAR_MUX_SOCKET` set and no `--socket`/NAME given, `--cmd` reaches the
/// daemon that variable names — the daemon that spawned the pane — instead
/// of the unnamed default socket.
#[test]
fn the_env_socket_default_targets_the_panes_daemon() {
    let fixture = MuxFixture::new("clienvsock");
    let _daemon = daemon_with_session(&fixture, "clienvsock");

    let run = par_mux_env(fixture.socket(), &["--cmd", "list-sessions"]);
    assert_eq!(
        run.code,
        Some(0),
        "env-defaulted --cmd must succeed; stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.contains("clienvsock"),
        "the reply came from the env-named daemon: {:?}",
        run.stdout
    );
}

/// `--restart`/`--stop` honor the env socket too, the "rebuild the daemon
/// from inside its own pane" remedy: the restart stops the running daemon
/// (final save), its detached successor rebinds the same socket and serves
/// the saved tree back, and a later `--stop` through the same env cleanly
/// retires the successor. Unix-only: the successor is a forked, detached
/// process here; a Windows `--restart` serves in the foreground instead.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn restart_and_stop_honor_the_env_socket() {
    let fixture = MuxFixture::new("envrestart");
    let mut first = daemon_with_session(&fixture, "envrestart");
    let socket = fixture.socket();

    // No --state-dir: the successor takes the running daemon's, so it loads
    // the save the stop just wrote instead of the platform state dir's tree.
    let restart = par_mux_env(socket, &["--restart"]);
    assert_eq!(
        restart.code,
        Some(0),
        "--restart via the env socket succeeds: {:?}",
        restart.stderr
    );
    let status = first.wait().expect("the stopped daemon exits");
    assert!(
        status.success(),
        "a kill-server shutdown exits cleanly, got {status:?}"
    );

    wait_listening(socket);
    let _successor = EnvDaemonGuard {
        socket: socket.to_path_buf(),
    };
    let listed = par_mux_env(socket, &["--cmd", "list-sessions"]);
    assert_eq!(
        listed.code,
        Some(0),
        "the successor serves the env socket: {:?}",
        listed.stderr
    );
    assert!(
        listed.stdout.contains("envrestart"),
        "the saved tree was restored: {:?}",
        listed.stdout
    );

    let stop = par_mux_env(socket, &["--stop"]);
    assert_eq!(
        stop.code,
        Some(0),
        "--stop via the env socket: {:?}",
        stop.stderr
    );
    assert!(
        stop.stderr.contains("stopped the daemon"),
        "the stop report names the env socket: {:?}",
        stop.stderr
    );
    assert!(
        par_mux::mux::connect_local_stream(socket).is_err(),
        "the socket is released after the stop"
    );
}

/// Explicit targeting wins over the env default: both the `--socket` flag
/// and the positional NAME reach their daemon while `PAR_MUX_SOCKET` points
/// at a path nothing serves.
#[test]
fn explicit_socket_and_name_beat_the_env_default() {
    let fixture = MuxFixture::new("envprec");
    // Short and unique: macOS caps a Unix socket path at 104 bytes.
    let name = format!(
        "t{}",
        fixture
            .socket()
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.rsplit('-').next())
            .expect("fixture name carries a unique suffix")
    );
    let named_socket = par_mux::mux::default_socket_path(&name);
    let daemon = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        // The pane env contract marks a nested daemon — a gate run from
        // inside a par-mux pane must behave like CI.
        .env_remove("PAR_MUX_ENV")
        .arg(&name)
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon spawns");
    let _daemon = NamedDaemon {
        child: daemon,
        socket: named_socket.clone(),
    };
    wait_listening(&named_socket);

    let by_name = par_mux_env(fixture.socket(), &[&name, "--cmd", "version"]);
    assert_eq!(
        by_name.code,
        Some(0),
        "NAME overrides the env default: {:?}",
        by_name.stderr
    );
    assert!(
        by_name.stdout.contains(par_mux::mux::build_stamp()),
        "the named daemon answered: {:?}",
        by_name.stdout
    );

    let by_flag = par_mux_env(
        fixture.socket(),
        &[
            "--socket",
            named_socket.to_str().expect("utf-8 socket path"),
            "--cmd",
            "version",
        ],
    );
    assert_eq!(
        by_flag.code,
        Some(0),
        "--socket overrides the env default: {:?}",
        by_flag.stderr
    );
}

// ---- ENH-039: the pane env contract's PAR_MUX_* set and the in-pane
// `--cmd` reachability across the daemon's endpoint modes (card
// 01a0f633, criterion 4). Unix-only: the probes type POSIX shell into a
// pane.

/// The variable names a default daemon's env contract exports into a pane —
/// the pre-ENH-039 set. A contract change fails here first, so it lands
/// deliberately.
#[cfg(unix)]
const DEFAULT_PANE_ENV: [&str; 7] = [
    "PAR_MUX_BIN",
    "PAR_MUX_ENV",
    "PAR_MUX_PANE_ID",
    "PAR_MUX_SESSION",
    "PAR_MUX_SESSION_ID",
    "PAR_MUX_SOCKET",
    "PAR_MUX_WINDOW_ID",
];

/// Spawn the daemon with extra flags on the standard socket/state wiring —
/// [`spawn_daemon`] extended for `--pane-endpoints`.
#[cfg(unix)]
fn spawn_daemon_with_args(fixture: &MuxFixture, extra: &[&str]) -> DaemonGuard {
    let child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(fixture.socket())
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .args(extra)
        .env_remove("PAR_MUX_ENV")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon spawns");
    DaemonGuard::wrap(child)
}

/// Type one line into `pane` (literal, then Enter).
#[cfg(unix)]
fn type_line(socket: &Path, pane: &str, line: &str) {
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} -l '{}'", line.replace('\'', r"'\''")),
    );
    cmd_ok(socket, &format!("send-keys -t {pane} Enter"));
}

/// The PAR_MUX_* variable names the pane's environment exports, sorted.
/// `cut -d= -f1` keeps every line under the 80-column wrap, and
/// `PAR_MUX_WINDOW_ID` sorts last, so its arrival means the sorted list is
/// complete.
#[cfg(unix)]
fn pane_env_names(socket: &Path, pane: &str) -> Vec<String> {
    type_line(socket, pane, "env | grep ^PAR_MUX | cut -d= -f1 | sort");
    let deadline = Instant::now() + common::CEILING;
    let screen = loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen.lines().any(|l| l.trim() == "PAR_MUX_WINDOW_ID") {
            break screen;
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never printed its PAR_MUX env; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut names: Vec<String> = screen
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("PAR_MUX_") && l.chars().all(|c| c.is_ascii_uppercase() || c == '_')
        })
        // The pane's interactive shell has sourced the invoking machine's
        // dotfiles by now, and measured reality (~/.bashrc's
        // PAR_MUX_CONTROL=1) leaks a variable the daemon never exports.
        // The contract asserts over the daemon's export universe, so the
        // ambient dotfile copy comes off the measurement; the daemon-side
        // CONTROL grant keeps its behavioral coverage in the
        // endpoint-refusal tests.
        .filter(|l| *l != "PAR_MUX_CONTROL")
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Assert the pane exports exactly `expected` — set equality over the
/// CONTRACT universe, so an added or removed variable fails loudly. The
/// pane's shell rc may export other `PAR_MUX_*` names (a user-level
/// `PAR_MUX_CONTROL=1` in ~/.bashrc broke strict equality machine-wide,
/// 2026-10-17), and `PAR_MUX_CONTROL` is an input grant the daemon reads,
/// never an export — so only contract-managed names count.
#[cfg(unix)]
fn assert_env_set(names: &[String], expected: &[&str]) {
    const UNIVERSE: [&str; 8] = [
        "PAR_MUX_BIN",
        "PAR_MUX_CONTROL_SOCKET",
        "PAR_MUX_ENV",
        "PAR_MUX_PANE_ID",
        "PAR_MUX_SESSION",
        "PAR_MUX_SESSION_ID",
        "PAR_MUX_SOCKET",
        "PAR_MUX_WINDOW_ID",
    ];
    let mut got: Vec<String> = names
        .iter()
        .filter(|n| UNIVERSE.contains(&n.as_str()))
        .cloned()
        .collect();
    got.sort();
    let mut want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want, "the pane's PAR_MUX_* env set");
}

/// `{marker}=MATCH` iff the pane's `var` matches `pattern`: type a `case`
/// probe into the pane and wait for the verdict line. `pattern` is the raw
/// case-pattern text — quote it (`"path"`) for a literal comparison, leave
/// globs (`*.pane-*`) bare. Verdict lines are short, so a wrapped echo of
/// the long probe text can never equal one.
#[cfg(unix)]
fn pane_var_verdict(socket: &Path, pane: &str, var: &str, pattern: &str, marker: &str) -> String {
    type_line(
        socket,
        pane,
        &format!(
            "case \"${var}\" in {pattern}) echo {marker}=MATCH;; *) echo {marker}=DIFF;; esac"
        ),
    );
    let want_match = format!("{marker}=MATCH");
    let want_diff = format!("{marker}=DIFF");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        for line in screen.lines() {
            let line = line.trim();
            if line == want_match || line == want_diff {
                return line.to_string();
            }
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never printed {marker}=MATCH/DIFF; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Type `"$PAR_MUX_BIN" --cmd list-panes; echo LP=$?` into the pane — the
/// in-pane client form with no --socket and no NAME, whose target is
/// whatever the env contract exported — and return the `LP=<code>` verdict
/// line plus the screen it appeared on.
#[cfg(unix)]
fn pane_list_panes_exit(socket: &Path, pane: &str) -> (String, String) {
    type_line(
        socket,
        pane,
        r#""$PAR_MUX_BIN" --cmd list-panes; echo LP=$?"#,
    );
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if let Some(line) = screen
            .lines()
            .map(str::trim)
            .find(|l| l.len() == 4 && l.starts_with("LP=") && l.as_bytes()[3].is_ascii_digit())
        {
            return (line.to_string(), screen);
        }
        assert!(
            Instant::now() < deadline,
            "pane {pane} never printed LP=<code>; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// ENH-039 criterion 4, default: a daemon started with neither new flag
/// exports exactly the pre-ENH-039 PAR_MUX_* set, with PAR_MUX_SOCKET
/// naming the control socket — and `list-panes` typed in the pane reaches
/// the daemon.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn pane_env_contract_default_exports_the_historical_set() {
    let fixture = MuxFixture::new("clienvdef");
    let _daemon = daemon_with_session(&fixture, "clienvdef");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    assert_env_set(&pane_env_names(socket, &pane), &DEFAULT_PANE_ENV);
    assert_eq!(
        pane_var_verdict(
            socket,
            &pane,
            "PAR_MUX_SOCKET",
            &format!("\"{}\"", socket.to_str().expect("utf-8 socket path")),
            "SS",
        ),
        "SS=MATCH",
        "the default contract's socket is the control socket"
    );

    let (exit_line, screen) = pane_list_panes_exit(socket, &pane);
    assert_eq!(
        exit_line, "LP=0",
        "list-panes typed in the pane succeeds; screen:\n{screen}"
    );
    assert!(
        screen.contains(pane.as_str()),
        "the reply names this daemon's pane: {screen}"
    );
}

/// ENH-039 criterion 4, exposed: with `--pane-endpoints
/// --expose-control-socket` the pane's PAR_MUX_SOCKET names its hook-only
/// endpoint, the full socket rides as PAR_MUX_CONTROL_SOCKET, and
/// `list-panes` typed in the pane still succeeds — through that fallback,
/// since the endpoint would have refused.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn pane_env_contract_with_pane_endpoints_and_exposed_control_socket() {
    let fixture = MuxFixture::new("cliendexp");
    let daemon = spawn_daemon_with_args(&fixture, &["--pane-endpoints", "--expose-control-socket"]);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    cmd_ok(socket, "new-session -s cliendexp");
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    let mut expected = DEFAULT_PANE_ENV.to_vec();
    expected.push("PAR_MUX_CONTROL_SOCKET");
    assert_env_set(&pane_env_names(socket, &pane), &expected);

    assert_eq!(
        pane_var_verdict(socket, &pane, "PAR_MUX_SOCKET", "*.pane-*", "SS"),
        "SS=MATCH",
        "the pane's socket is its own endpoint"
    );
    assert_eq!(
        pane_var_verdict(
            socket,
            &pane,
            "PAR_MUX_CONTROL_SOCKET",
            &format!("\"{}\"", socket.to_str().expect("utf-8 socket path")),
            "CC",
        ),
        "CC=MATCH",
        "the exposed control socket is the full socket"
    );

    let (exit_line, screen) = pane_list_panes_exit(socket, &pane);
    assert_eq!(
        exit_line, "LP=0",
        "list-panes via the exposed control socket succeeds; screen:\n{screen}"
    );
    assert!(
        screen.contains(pane.as_str()),
        "the reply names this daemon's pane: {screen}"
    );

    drop(daemon);
}

/// ENH-039 criterion 4, endpoint-only: `--pane-endpoints` alone keeps the
/// control socket out of the pane's env — exactly the historical variable
/// set, with PAR_MUX_SOCKET naming the endpoint — and `list-panes` typed
/// in the pane exits non-zero with the hook-only message. The daemon
/// itself keeps serving the control socket.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
#[cfg(unix)]
fn pane_env_contract_with_pane_endpoints_alone_refuses_control() {
    let fixture = MuxFixture::new("cliendonly");
    let daemon = spawn_daemon_with_args(&fixture, &["--pane-endpoints"]);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    cmd_ok(socket, "new-session -s cliendonly");
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();

    assert_env_set(&pane_env_names(socket, &pane), &DEFAULT_PANE_ENV);
    assert_eq!(
        pane_var_verdict(socket, &pane, "PAR_MUX_SOCKET", "*.pane-*", "SS"),
        "SS=MATCH",
        "the pane's socket is its own endpoint"
    );

    let (exit_line, screen) = pane_list_panes_exit(socket, &pane);
    assert_eq!(
        exit_line, "LP=1",
        "list-panes exits non-zero through the hook-only endpoint; screen:\n{screen}"
    );
    // The refusal names the contract; newline-collapsed because the 80-column
    // wrap can split the message mid-word.
    assert!(
        screen.replace('\n', "").contains("hook-only"),
        "the refusal names the hook-only contract; screen:\n{screen}"
    );
    assert!(
        pane_ids(&cmd_ok(socket, "list-panes")).contains(&pane),
        "the daemon still serves the control socket"
    );

    drop(daemon);
}

// ---------------------------------------------------------------------------
// --list-servers (daemon discovery)
// ---------------------------------------------------------------------------

/// `par-mux --list-servers --state-dir <dir>`.
fn list_servers(state_dir: &Path) -> Run {
    let dir = state_dir.to_str().expect("utf-8 state dir");
    par_mux(&["--list-servers", "--state-dir", dir])
}

/// Both test daemons appear in one list, labeled and counted.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn list_servers_shows_both_running_daemons_with_session_counts() {
    let alpha = MuxFixture::new("clilist-a");
    let beta = MuxFixture::new("clilist-b");
    // One SHARED registry base: both daemons register under it, the way
    // two production daemons share the platform state dir.
    let registry_base = alpha.state_dir();
    let spawn_with_shared_base = |fixture: &MuxFixture| -> DaemonGuard {
        let child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(fixture.socket())
            .arg("--state-dir")
            .arg(registry_base.clone())
            .arg("--foreground")
            // Fresh state dirs hold zero sessions, so without --keep-alive
            // the daemon's exit-when-empty self-terminates mid-test under
            // load; the chooser then sees zero registry servers and the
            // attach falls through to whatever daemon owns the DEFAULT
            // socket — on a dev host, the operator's live one (measured
            // 2026-11-19: this leg rendered the operator's real session
            // instead of refusing).
            .arg("--keep-alive")
            .env_remove("PAR_MUX_ENV")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("daemon binary spawns");
        DaemonGuard::wrap(child)
    };
    let da = spawn_with_shared_base(&alpha);
    let db = spawn_with_shared_base(&beta);
    wait_listening(alpha.socket());
    wait_listening(beta.socket());
    wait_registered(&registry_base, alpha.socket());
    wait_registered(&registry_base, beta.socket());
    cmd_ok(alpha.socket(), "new-session -s one");
    cmd_ok(alpha.socket(), "new-session -s two");
    cmd_ok(beta.socket(), "new-session -s three");

    let run = list_servers(&registry_base);
    assert_eq!(run.code, Some(0), "list-servers exits 0: {:?}", run.stderr);
    let mut lines: Vec<&str> = run.stdout.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines.len(),
        2,
        "one line per live server: stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    let alpha_label = alpha.socket().to_str().expect("utf-8 socket");
    let beta_label = beta.socket().to_str().expect("utf-8 socket");
    let alpha_line = lines
        .iter()
        .find(|l| l.contains(alpha_label))
        .expect("alpha is listed");
    let beta_line = lines
        .iter()
        .find(|l| l.contains(beta_label))
        .expect("beta is listed");
    assert!(
        alpha_line.contains("sessions=2"),
        "alpha carries two sessions: {alpha_line}"
    );
    assert!(
        beta_line.contains("sessions=1"),
        "beta carries one session: {beta_line}"
    );
    assert!(
        beta_line.contains(env!("CARGO_PKG_VERSION")),
        "the line carries the build stamp: {beta_line}"
    );

    // A clean shutdown removes the entry.
    drop(da);
    let run = list_servers(&alpha.state_dir());
    assert_eq!(run.code, Some(0), "{:?}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "only beta remains after alpha stopped: stdout={:?}",
        run.stdout
    );
    assert!(
        lines[0].contains(beta_label),
        "the surviving line is beta's: {:?}",
        run.stdout
    );

    // SIGKILL (the guard's kill path) leaves a dead entry; the next
    // list-servers run prunes it and reports the pruning.
    drop(db);
    let run = list_servers(&alpha.state_dir());
    assert_eq!(run.code, Some(0), "{:?}", run.stderr);
    assert!(
        run.stdout.trim().is_empty(),
        "nothing live remains: stdout={:?}",
        run.stdout
    );
    let registry = alpha.state_dir().join("servers");
    let leftovers = std::fs::read_dir(&registry)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    assert_eq!(
        leftovers, 0,
        "the dead entries were pruned from the registry"
    );
}

/// Registry hygiene: a hand-staged dead entry with a live daemon on a
/// different socket is listed as pruned without disturbing the live one,
/// and a re-registration over the live file leaves it byte-identical.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn list_servers_prunes_only_dead_entries_and_reregistration_is_a_noop() {
    use par_mux::mux::discovery;

    let fixture = MuxFixture::new("clilist-hy");
    let mut daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let base = fixture.state_dir();

    // The daemon registered itself at bind. The registry write trails
    // the listener's bind by a few statements in daemon startup, so on a
    // loaded host the connect below can win that race — poll for the
    // entry briefly instead of asserting cold (measured 2026-10-25: two
    // cold asserts failed at host load ~700 while the same tree passed
    // under it repeatedly otherwise).
    let entry_file = base.join("servers").join(format!(
        "{}.json",
        fixture
            .socket()
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("utf-8 stem")
    ));
    let registered = std::time::Instant::now() + common::CEILING;
    while !entry_file.exists() {
        assert!(
            std::time::Instant::now() < registered,
            "the daemon registered at bind"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let before = std::fs::read(&entry_file).expect("entry bytes");

    // Re-registering the same live daemon must not rewrite the entry.
    discovery::register(&base, fixture.socket()).expect("re-register");
    let after = std::fs::read(&entry_file).expect("entry bytes");
    assert_eq!(
        before, after,
        "a live entry is left byte-for-byte alone by re-registration"
    );

    // A dead entry (pid gone, socket unreachable) for another stem is
    // pruned by enumerate, alongside the live one staying listed.
    let dead_socket = fixture.socket().with_file_name("dead-socket.sock");
    discovery::register(&base, &dead_socket).expect("stage a registration");
    let dead_file = base.join("servers").join("dead-socket.json");
    let mut entry: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&dead_file).expect("dead entry")).expect("parses");
    entry["pid"] = serde_json::Value::from(2_147_483_647u32);
    std::fs::write(&dead_file, serde_json::to_vec(&entry).expect("reserialize"))
        .expect("stage dead entry");

    let run = list_servers(&base);
    assert_eq!(run.code, Some(0), "{:?}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "only the live daemon lists: {:?}",
        run.stdout
    );
    assert!(
        lines[0].contains(fixture.socket().to_str().expect("utf-8")),
        "the live daemon is the one listed: {}",
        lines[0]
    );
    assert!(
        !run.stderr.contains("dead-socket"),
        "the pruning is SILENT (Paul, 2026-10-17): stderr={:?}",
        run.stderr
    );
    assert!(!dead_file.exists(), "the dead entry file was removed");

    // Clean shutdown (kill-server, the path run_persisting returns
    // through) removes the daemon's own entry. The DaemonGuard backstop
    // kill would skip it — SIGKILL never runs shutdown code — which is
    // exactly the stale-entry case enumerate prunes.
    let _ = cmd_ok(fixture.socket(), "kill-server");
    let _ = daemon.wait();
    let leftovers = std::fs::read_dir(base.join("servers"))
        .map(|entries| entries.flatten().count())
        .unwrap_or(0);
    assert_eq!(
        leftovers, 0,
        "the daemon's own unregister on clean shutdown cleaned up the rest"
    );
}

/// Zero servers: a friendly empty report, exit 0.
#[test]
fn list_servers_with_nothing_running_reports_empty() {
    let fixture = MuxFixture::new("clilist-none");
    std::fs::create_dir_all(fixture.state_dir()).expect("stage state dir");
    let run = list_servers(&fixture.state_dir());
    assert_eq!(run.code, Some(0), "{:?}", run.stderr);
    assert!(
        run.stdout.trim().is_empty(),
        "no lines for no servers: {:?}",
        run.stdout
    );
}

/// `par-mux attach` with no NAME/--socket while MULTIPLE servers are live
/// refuses with the server list and a hint instead of silently picking one
/// (the guard runs before the client needs a terminal, so a plain pipe
/// spawns it). Exactly-one auto-select is exercised by the attach suite's
/// PTY harness.
#[cfg(feature = "attach")]
#[test]
fn attach_with_multiple_live_servers_refuses_with_a_list() {
    let alpha = MuxFixture::new("cliatt-a");
    let beta = MuxFixture::new("cliatt-b");
    let registry_base = alpha.state_dir();
    let spawn_with_shared_base = |fixture: &MuxFixture| -> DaemonGuard {
        let child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(fixture.socket())
            .arg("--state-dir")
            .arg(registry_base.clone())
            .arg("--foreground")
            // Fresh state dirs hold zero sessions, so without --keep-alive
            // the daemon's exit-when-empty self-terminates mid-test under
            // load; the chooser then sees zero registry servers and the
            // attach falls through to whatever daemon owns the DEFAULT
            // socket — on a dev host, the operator's live one (measured
            // 2026-11-19: this leg rendered the operator's real session
            // instead of refusing).
            .arg("--keep-alive")
            .env_remove("PAR_MUX_ENV")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("daemon binary spawns");
        DaemonGuard::wrap(child)
    };
    let da = spawn_with_shared_base(&alpha);
    let db = spawn_with_shared_base(&beta);
    wait_listening(alpha.socket());
    wait_listening(beta.socket());
    wait_registered(&registry_base, alpha.socket());
    wait_registered(&registry_base, beta.socket());

    let dir = registry_base.to_str().expect("utf-8");
    let run = par_mux(&["--state-dir", dir, "attach"]);
    assert_eq!(
        run.code,
        Some(1),
        "ambiguity refuses with exit 1: stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr.contains("multiple par-mux servers are running"),
        "the refusal names the ambiguity: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("par-mux attach <name|path>"),
        "the refusal carries the hint: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains(alpha.socket().to_str().expect("utf-8"))
            && run.stderr.contains(beta.socket().to_str().expect("utf-8")),
        "both servers are listed: {:?}",
        run.stderr
    );
    assert!(
        run.stdout.is_empty(),
        "nothing lands on stdout: {:?}",
        run.stdout
    );

    drop(da);
    drop(db);
}

/// `par-mux --cmd reload-config` against a live daemon: the re-read
/// reaches the running daemon (no restart) and the reply names each
/// daemon setting. The reply is computed against the DAEMON's process env
/// (`load_canonical` runs in the daemon), not the CLI child's — the
/// second half of the test proves that by pointing the child at a file
/// the daemon cannot see and asserting the daemon still reports
/// unchanged.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn reload_config_command_reaches_a_live_daemon() {
    let fixture = MuxFixture::new("clireload");
    let _daemon = daemon_with_session(&fixture, "clireload");
    let socket = fixture.socket();

    let socket_str = socket.to_str().expect("utf-8 socket");
    let run = par_mux(&["--socket", socket_str, "--cmd", "reload-config"]);
    // No canonical config file for either side: every setting unchanged
    // against the daemon's defaults — the baseline reply shape.
    assert_eq!(
        run.code,
        Some(0),
        "reload-config succeeds with no file: {}{}",
        run.stdout,
        run.stderr
    );
    assert!(
        run.stdout.contains("unchanged: daemon.socket"),
        "the per-setting report: {}",
        run.stdout
    );

    // A daemon THAT DID see the config (spawned with PAR_MUX_CONFIG
    // naming a file written AFTER the daemon started, whose state-dir
    // differs from what it applied) reports the diff on reload. This is
    // the live re-read reaching a running daemon, no restart.
    let fixture2 = MuxFixture::new("clireload2");
    let socket2 = fixture2.socket();
    let socket2_str = socket2.to_str().expect("utf-8");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    let daemon2 = {
        use std::process::Stdio;
        let child = Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(socket2)
            .arg("--state-dir")
            .arg(fixture2.state_dir())
            .arg("--foreground")
            .env("PAR_MUX_CONFIG", &config)
            .env_remove("PAR_MUX_ENV")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("daemon spawns");
        common::DaemonGuard::wrap(child)
    };
    wait_listening(socket2);
    // The file states a state-dir the daemon did NOT start with (the
    // flag tier named fixture2's own dir; the file names a sibling), so
    // the reload's diff has something to report.
    let stated = fixture2.state_dir().join("moved").display().to_string();
    // TOML basic strings escape backslashes; Windows paths are all backslashes.
    let stated_toml = stated.replace('\\', "\\\\");
    std::fs::write(
        &config,
        format!("[daemon]\nstate-dir = \"{stated_toml}\"\n"),
    )
    .expect("write config");
    let run = par_mux(&["--socket", socket2_str, "--cmd", "reload-config"]);
    assert_eq!(run.code, Some(0), "{}{}", run.stdout, run.stderr);
    assert!(
        run.stdout.contains("restart-required: daemon.state-dir"),
        "the live re-read reports the moved state-dir: {}",
        run.stdout
    );
    assert!(
        run.stdout.contains("unchanged: daemon.socket"),
        "unchanged stays unchanged: {}",
        run.stdout
    );
    drop(daemon2);

    // The CLI child's own env cannot change the daemon's re-read: the
    // daemon resolves its config in its own process.
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .args(["--socket", socket_str, "--cmd", "reload-config"])
        .env("PAR_MUX_CONFIG", "/nonexistent/nope.toml")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("par-mux spawns");
    let mut out = String::new();
    use std::io::Read as _;
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut out)
        .expect("read");
    let _ = child.wait();
    assert!(
        out.contains("unchanged: daemon.socket"),
        "the daemon's env (not the client's) decides its config: {out}"
    );

    drop(_daemon);
}

/// `par-mux --gen-config` writes the effective config; the file parses
/// back; a second run refuses without --force and succeeds with it.
#[test]
fn gen_config_writes_effective_config_and_refuses_overwrite() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    let config_str = config.to_str().expect("utf-8 config path");

    // The deterministic shape: PAR_MUX_CONFIG redirects the output path
    // (the tests never touch the user's real config dir).
    let run = par_mux_with(&["--gen-config"], &[("PAR_MUX_CONFIG", config_str)]);
    assert_eq!(run.code, Some(0), "{}{}", run.stdout, run.stderr);
    let written = std::fs::read_to_string(&config).expect("read generated config");
    assert!(written.contains("[client]"), "{written}");
    assert!(written.contains("prefix"), "{written}");
    assert!(written.contains("[daemon]"), "{written}");
    assert!(written.contains("socket"), "{written}");

    // A second run refuses to overwrite without --force...
    let run = par_mux_with(&["--gen-config"], &[("PAR_MUX_CONFIG", config_str)]);
    assert_eq!(run.code, Some(1), "refusal exits 1: {}", run.stderr);
    assert!(
        run.stderr.contains("--force"),
        "the refusal names the escape hatch: {}",
        run.stderr
    );
    let unchanged = std::fs::read_to_string(&config).expect("still there");

    // ...and --force rewrites.
    let run = par_mux_with(
        &["--gen-config", "--force"],
        &[("PAR_MUX_CONFIG", config_str)],
    );
    assert_eq!(run.code, Some(0), "{}{}", run.stdout, run.stderr);
    let rewritten = std::fs::read_to_string(&config).expect("rewritten");
    assert_eq!(unchanged, rewritten, "same effective values, same file");
}

/// [`par_mux`] with extra environment entries for the child.
fn par_mux_with(args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    run_par_mux(command)
}

/// `--install-skill` writes the embedded agent skill under `--skills-dir`
/// and needs no daemon: exit 0, one stdout line naming the path, and the
/// file byte-identical to the source-tree asset.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn install_skill_writes_the_bundled_skill_without_a_daemon() {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().to_str().expect("utf-8 temp path");

    let run = par_mux(&["--install-skill", "--skills-dir", dir]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let path = root.path().join("par-mux").join("SKILL.md");
    let installed = std::fs::read_to_string(&path).expect("skill written");
    assert_eq!(installed, include_str!("../skills/par-mux/SKILL.md"));
    assert!(run.stdout.contains(path.display().to_string().as_str()));
    assert!(installed.starts_with("---\nname: par-mux\n"));
}

/// A locally edited hook asset reads `v<N> modified`, not "v<N> -> v<N>
/// outdated" (PM-068), and a same-named pi extension file without the par-mux
/// marker is foreign to every path: status says so, install refuses and keeps
/// the user's bytes, uninstall leaves it (PM-069).
#[cfg(unix)]
#[test]
fn modified_assets_read_modified_and_unmarked_extensions_are_foreign() {
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join("home");
    let codex = home.join(".codex");
    let ext_dir = home.join(".pi").join("agent").join("extensions");
    std::fs::create_dir_all(&codex).expect("codex dir");
    std::fs::create_dir_all(&ext_dir).expect("extensions dir");
    let config = root.path().join("pmx").join("config.toml");
    let env = [
        ("HOME", home.to_str().expect("utf-8 home")),
        ("PAR_MUX_CONFIG", config.to_str().expect("utf-8 config")),
        ("XDG_CONFIG_HOME", ""),
        ("CLAUDE_CONFIG_DIR", ""),
        ("CODEX_HOME", ""),
        ("PI_CODING_AGENT_DIR", ""),
        ("PI_CONFIG_DIR", ""),
    ];

    let run = par_mux_with(&["--install-agent-hooks"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let hook = root
        .path()
        .join("pmx")
        .join("hooks")
        .join("par-mux-codex-session-hook.sh");
    let mut text = std::fs::read_to_string(&hook).expect("hook asset");
    text.push_str("# tampered\n");
    std::fs::write(&hook, text).expect("tamper");
    let status = par_mux_with(&["--integration-status"], &env);
    let line = status
        .stdout
        .lines()
        .find(|line| line.starts_with("hook codex "))
        .expect("a codex status line");
    assert!(line.contains("modified"), "{line}");
    assert!(
        !line.contains("\u{2192}"),
        "no contradictory v4 -> v4: {line}"
    );

    let user_file = ext_dir.join("par-mux-agent-state.ts");
    std::fs::write(&user_file, "// my own pi extension\n").expect("user file");
    let status = par_mux_with(&["--integration-status"], &env);
    let line = status
        .stdout
        .lines()
        .find(|line| line.starts_with("extension pi "))
        .expect("a pi status line");
    assert!(line.starts_with("extension pi absent foreign"), "{line}");
    let run = par_mux_with(&["--uninstall-agent-extensions"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(user_file.is_file(), "uninstall leaves the user's file");
    let run = par_mux_with(&["--install-agent-extensions"], &env);
    assert_eq!(
        run.code,
        Some(1),
        "install refuses; stdout {:?}",
        run.stdout
    );
    assert!(
        run.stderr.contains("not managed by par-mux"),
        "{}",
        run.stderr
    );
    assert_eq!(
        std::fs::read_to_string(&user_file).expect("user file"),
        "// my own pi extension\n",
        "the user's bytes survive"
    );
}

/// With `CLAUDE_CONFIG_DIR` set, the skill lands under it, beside the hooks
/// the same variable redirects, and `--integration-status` reads the same
/// place (PM-042).
#[test]
fn install_skill_follows_claude_config_dir() {
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join("home");
    let alt = root.path().join("claude-alt");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&alt).expect("alt");
    let config = root.path().join("pmx.toml");
    let env = [
        ("HOME", home.to_str().expect("utf-8 home")),
        ("CLAUDE_CONFIG_DIR", alt.to_str().expect("utf-8 alt")),
        ("PAR_MUX_CONFIG", config.to_str().expect("utf-8")),
        ("XDG_CONFIG_HOME", ""),
    ];

    let run = par_mux_with(&["--install-skill"], &env);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let skill = alt.join("skills").join("par-mux").join("SKILL.md");
    assert!(skill.is_file(), "stdout {:?}", run.stdout);
    assert!(
        !home.join(".claude").exists(),
        "nothing under the default location"
    );
    let status = par_mux_with(&["--integration-status"], &env);
    assert!(
        status
            .stdout
            .lines()
            .any(|line| line.starts_with("skill par-mux installed")),
        "{}",
        status.stdout
    );
}

/// A failed skill install names the path it could not write, and a stray
/// `--skills-dir` (no `--install-skill`) is refused instead of being ignored
/// by whichever mode runs (PM-067).
#[test]
fn skill_install_errors_name_the_path_and_skills_dir_needs_install_skill() {
    let root = tempfile::tempdir().expect("temp dir");
    let file = root.path().join("afile");
    std::fs::write(&file, "x").expect("file");
    let file_str = file.to_str().expect("utf-8 path");

    let run = par_mux(&["--install-skill", "--skills-dir", file_str]);
    assert_eq!(run.code, Some(1), "stdout {:?}", run.stdout);
    assert!(
        run.stderr.contains(file_str) && run.stderr.contains("cannot install skill into"),
        "the error names the offending path: {}",
        run.stderr
    );

    let run = par_mux(&["--integration-status", "--skills-dir", file_str]);
    assert_eq!(run.code, Some(2), "stdout {:?}", run.stdout);
    assert!(
        run.stderr.contains("--skills-dir requires --install-skill"),
        "{}",
        run.stderr
    );
}

/// `--agent-hooks-status` needs no daemon and prints exactly one line per
/// agent — the second token is still `installed|absent`, the shape the
/// par-term Settings rows consume; what follows it names the asset's
/// version currency (`v2`, `v1 → v2 outdated`, `asset missing`).
#[test]
fn agent_hooks_status_prints_one_line_per_agent_without_a_daemon() {
    let run = par_mux(&["--agent-hooks-status"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    let agents = [
        "claude",
        "claude-mod",
        "codex",
        "grok",
        "muse",
        "droid",
        "copilot",
        "cursor",
        "qwen",
        "qodercli",
        "devin",
        "kimi",
        "mastracode",
        "agy",
    ];
    assert_eq!(lines.len(), agents.len(), "stdout: {:?}", run.stdout);
    for (agent, line) in agents.iter().zip(&lines) {
        let rest = line.strip_prefix(agent).expect("agent name leads the line");
        let Some(state) = rest.strip_prefix(" installed").or_else(|| {
            // `absent` carries a free-form reason too ("not installed") —
            // the par-term Settings row consumes only the second token,
            // so any suffix after either state is wire-conformant.
            rest.strip_prefix(" absent").map(|_| "")
        }) else {
            panic!("line {line:?} must read <agent> installed|absent [suffix]");
        };
        assert!(
            state.is_empty() || state.starts_with(' '),
            "line {line:?}: anything after the state is the currency/reason suffix"
        );
    }
}

/// `--install-agent-hooks` on a machine without the registry agents:
/// those arms print a `skipped` line and do not fail the run, and none of
/// their config directories is created. Every env override the arms read is
/// cleared so each resolves under the temp HOME. (claude/codex/grok/muse
/// keep their missing-directory failure, so this asserts only the registry
/// arms' lines; the claude/codex/grok/muse skip is pinned by
/// `absent_agents_are_skipped_and_only_real_failures_exit_nonzero`.)
#[cfg(unix)]
#[test]
fn install_agent_hooks_skips_absent_droid_copilot_and_cursor() {
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let home_str = home.to_str().expect("utf-8 home");
    let config = root.path().join("pmx").join("config.toml");
    let config_str = config.to_str().expect("utf-8 config");

    let run = par_mux_with(
        &["--install-agent-hooks"],
        &[
            ("HOME", home_str),
            ("PAR_MUX_CONFIG", config_str),
            ("COPILOT_HOME", ""),
            ("CURSOR_CONFIG_DIR", ""),
            ("QWEN_HOME", ""),
            ("QODERCLI_CONFIG_DIR", ""),
            ("KIMI_CODE_HOME", ""),
            ("XDG_CONFIG_HOME", ""),
        ],
    );

    for agent in ["droid", "copilot", "cursor"] {
        assert!(
            run.stdout
                .lines()
                .any(|line| line.starts_with(&format!("par-mux: {agent} hook: skipped"))),
            "{agent} must skip, not fail: stdout {:?} stderr {:?}",
            run.stdout,
            run.stderr
        );
        assert!(
            !run.stderr
                .contains(&format!("par-mux: {agent} hook failed")),
            "stderr: {}",
            run.stderr
        );
    }
    for dir in [".factory", ".copilot", ".cursor"] {
        assert!(!home.join(dir).exists(), "{dir} must not be created");
    }
}

/// An agent that is not installed is skipped for all of them, claude, codex,
/// grok and muse included, and the pi/omp extensions likewise: the exit is
/// 0 unless a PRESENT agent's install failed (PM-066). A malformed
/// settings.json is still a failure, so the exit status keeps its meaning.
#[cfg(unix)]
#[test]
fn absent_agents_are_skipped_and_only_real_failures_exit_nonzero() {
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let home_str = home.to_str().expect("utf-8 home");
    let config = root.path().join("pmx").join("config.toml");
    let config_str = config.to_str().expect("utf-8 config");
    let env = [
        ("HOME", home_str),
        ("PAR_MUX_CONFIG", config_str),
        ("XDG_CONFIG_HOME", ""),
        ("CLAUDE_CONFIG_DIR", ""),
        ("CODEX_HOME", ""),
        ("GROK_HOME", ""),
        ("PI_CODING_AGENT_DIR", ""),
        ("PI_CONFIG_DIR", ""),
        ("COPILOT_HOME", ""),
        ("CURSOR_CONFIG_DIR", ""),
        ("QWEN_HOME", ""),
        ("QODERCLI_CONFIG_DIR", ""),
        ("KIMI_CODE_HOME", ""),
    ];

    let run = par_mux_with(&["--install-agent-hooks"], &env);
    assert_eq!(
        run.code,
        Some(0),
        "no agent installed is not a failure: stdout {:?} stderr {:?}",
        run.stdout,
        run.stderr
    );
    for agent in ["claude", "codex", "grok", "muse"] {
        assert!(
            run.stdout
                .lines()
                .any(|line| line.starts_with(&format!("par-mux: {agent} hook: skipped"))),
            "{agent} must be skipped: stdout {:?}",
            run.stdout
        );
    }
    assert!(run.stderr.is_empty(), "stderr: {}", run.stderr);

    let run = par_mux_with(&["--install-agent-extensions"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    for agent in ["pi", "omp"] {
        assert!(
            run.stdout
                .lines()
                .any(|line| line.starts_with(&format!("par-mux: {agent} extension: skipped"))),
            "{agent} must be skipped: stdout {:?}",
            run.stdout
        );
    }

    // A present agent whose config is malformed still fails the run.
    let claude_dir = home.join(".claude");
    std::fs::create_dir_all(&claude_dir).expect("claude dir");
    std::fs::write(claude_dir.join("settings.json"), "{ not json").expect("settings");
    let run = par_mux_with(&["--install-agent-hooks"], &env);
    assert_eq!(run.code, Some(1), "stdout {:?}", run.stdout);
    assert!(
        run.stderr.contains("par-mux: claude hook failed"),
        "stderr: {}",
        run.stderr
    );
}

/// A settings or config file a dotfiles manager symlinks is written
/// through the link — the link stays and its target gains the hooks — and
/// the file that holds hook commands is never group- or world-writable.
#[cfg(unix)]
#[test]
fn agent_hook_install_writes_through_symlinked_configs_without_widening_access() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join("home");
    let dots = root.path().join("dots");
    let claude_dir = home.join(".claude");
    let codex_dir = home.join(".codex");
    for dir in [&claude_dir, &codex_dir, &dots] {
        std::fs::create_dir_all(dir).expect("directory");
    }
    let claude_target = dots.join("settings.json");
    let codex_target = dots.join("config.toml");
    std::fs::write(&claude_target, "{}\n").unwrap();
    std::fs::write(&codex_target, "model = \"x\"\n").unwrap();
    let claude_link = claude_dir.join("settings.json");
    let codex_link = codex_dir.join("config.toml");
    std::os::unix::fs::symlink(&claude_target, &claude_link).unwrap();
    std::os::unix::fs::symlink(&codex_target, &codex_link).unwrap();

    let run = par_mux_with(
        &["--install-agent-hooks"],
        &[
            ("HOME", home.to_str().expect("utf-8 home")),
            ("CLAUDE_CONFIG_DIR", claude_dir.to_str().expect("utf-8 dir")),
            ("CODEX_HOME", codex_dir.to_str().expect("utf-8 dir")),
            (
                "PAR_MUX_CONFIG",
                root.path().join("pmx.toml").to_str().expect("utf-8"),
            ),
            ("XDG_CONFIG_HOME", ""),
        ],
    );
    let report = format!("stdout {:?} stderr {:?}", run.stdout, run.stderr);
    // The claude settings carry the hook commands; the codex config only
    // turns its hooks feature on beside them.
    for (link, target, marker) in [
        (&claude_link, &claude_target, "par-mux"),
        (&codex_link, &codex_target, "hooks = true"),
    ] {
        assert!(
            std::fs::symlink_metadata(link)
                .expect("the link exists")
                .file_type()
                .is_symlink(),
            "the link stays a link: {report}"
        );
        let text = std::fs::read_to_string(target).expect("the target reads");
        assert!(text.contains(marker), "the target gains the hooks: {text}");
        let mode = std::fs::metadata(target)
            .expect("the target exists")
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o022,
            0,
            "never group- or world-writable: {:o}",
            mode
        );
    }
}

/// Machine profiles: add/list/rename/disable/enable/remove against a temp
/// config, and the credentials contract — the file holds only label,
/// target, session, and enabled state.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn machine_profiles_round_trip_through_the_config() {
    let root = tempfile::tempdir().expect("temp dir");
    let config = root.path().join("config.toml");
    let config_str = config.to_str().expect("utf-8 path");
    let env = [("PAR_MUX_CONFIG", config_str)];

    let run = par_mux_with(&["machine", "add", "paul@10.0.0.4:2222"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run
        .stdout
        .contains("machine 10.0.0.4 saved: paul@10.0.0.4:2222"));
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        text.contains("[machines.10.0.0.4]") || text.contains("[machines.\"10.0.0.4\"]"),
        "labeled by host (a digit-leading key rides toml's quoted form): {text}"
    );
    assert!(text.contains("target = \"paul@10.0.0.4:2222\""));
    assert!(!text.contains("password"), "no credentials, ever");
    assert!(!text.contains("key"), "no key material, ever");

    let run = par_mux_with(
        &[
            "machine",
            "add",
            "lab",
            "--label",
            "lab",
            "--session",
            "main",
        ],
        &env,
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let run = par_mux_with(&["machine", "list"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        run.stdout.contains("lab  lab  main  enabled"),
        "{}",
        run.stdout
    );
    assert!(run
        .stdout
        .contains("10.0.0.4  paul@10.0.0.4:2222  -  enabled"));

    let run = par_mux_with(&["machine", "disable", "lab"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(std::fs::read_to_string(&config)
        .unwrap()
        .contains("enabled = false"));
    let run = par_mux_with(&["machine", "list"], &env);
    assert!(run.stdout.contains("lab  main  disabled"));

    let run = par_mux_with(&["machine", "rename", "lab", "--to", "workshop"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let run = par_mux_with(&["machine", "remove", "workshop"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let run = par_mux_with(&["machine", "list"], &env);
    assert!(!run.stdout.contains("workshop"), "{}", run.stdout);

    let run = par_mux_with(&["machine", "remove", "nope"], &env);
    assert_eq!(
        run.code,
        Some(2),
        "an absent machine is an error: {}",
        run.stdout
    );
}

/// The plugin lifecycle: install previews the source and every command
/// and refuses without --trust; with it, the plugin lands under the state
/// dir, lists with its hook count, updates from the recorded source, and
/// removes cleanly. Never contacts a daemon.
#[test]
fn plugin_install_previews_then_installs_with_trust() {
    let root = tempfile::tempdir().expect("temp dir");
    let source = root.path().join("bell");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("par-mux-plugin.toml"),
        "name = \"bell\"\nversion = \"1\"\ndescription = \"a test\"\n\n[[hook]]\nevent = \"pane-exited\"\ncommand = \"echo bye >> log\"\n\n[[hook]]\nevent = \"notification\"\ncommand = \"notify-send x\"\ntimeout-ms = 1500\n",
    )
    .unwrap();
    let state = root.path().join("state");
    let env = [(
        "PAR_MUX_STATE_DIR_FOR_TEST",
        state.to_str().expect("utf-8 path"),
    )];
    let _ = env;

    // --state-dir rides as a plain flag before the verb.
    let state_str = state.to_str().expect("utf-8 path").to_string();
    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "install",
            source.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("plugin bell v1"), "{}", run.stdout);
    assert!(run.stdout.contains("source:"), "{}", run.stdout);
    assert!(
        run.stdout
            .contains("on pane-exited (3000 ms): echo bye >> log"),
        "the preview names events, timeouts, and commands: {}",
        run.stdout
    );
    assert!(run
        .stdout
        .contains("on notification (1500 ms): notify-send x"));
    assert!(run.stdout.contains("preview only"), "{}", run.stdout);
    assert!(
        !state.join("par-mux").join("plugins").join("bell").exists(),
        "nothing installed without --trust"
    );

    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "install",
            source.to_str().unwrap(),
            "--trust",
        ],
        &[],
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("installed into"));
    assert!(state.join("par-mux").join("plugins").join("bell").exists());
    // --trust pins the previewed manifest's digest, the value the daemon's
    // loader re-checks before it runs the plugin (PM-051).
    let records =
        std::fs::read_to_string(state.join("par-mux").join("plugins").join("installed.json"))
            .expect("installed.json");
    assert!(
        records.contains("\"manifest_sha256\"") && records.contains("\"name\": \"bell\""),
        "the record pins the trusted manifest: {records}"
    );

    let run = par_mux_with(&["--state-dir", &state_str, "plugin", "list"], &[]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("bell  v1  2 hooks"), "{}", run.stdout);

    // A second install of the same name refuses; update re-fetches.
    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "install",
            source.to_str().unwrap(),
            "--trust",
        ],
        &[],
    );
    assert_eq!(run.code, Some(2));
    assert!(run.stderr.contains("already installed"));
    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "update",
            "bell",
            "--trust",
        ],
        &[],
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    let run = par_mux_with(
        &["--state-dir", &state_str, "plugin", "remove", "bell"],
        &[],
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let run = par_mux_with(&["--state-dir", &state_str, "plugin", "list"], &[]);
    assert!(!run.stdout.contains("bell  v1"), "{}", run.stdout);
}

/// A manifest naming an unknown event, or a source with no manifest,
/// fails the install with the reason.
#[test]
fn plugin_install_refuses_invalid_manifests() {
    let root = tempfile::tempdir().expect("temp dir");
    let state_str = root
        .path()
        .join("state")
        .to_str()
        .expect("utf-8")
        .to_string();
    let bad = root.path().join("bad");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(
        bad.join("par-mux-plugin.toml"),
        "name = \"bad\"\nversion = \"1\"\n[[hook]]\nevent = \"output\"\ncommand = \"x\"\n",
    )
    .unwrap();
    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "install",
            bad.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("unknown hook event"));

    let empty = root.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let run = par_mux_with(
        &[
            "--state-dir",
            &state_str,
            "plugin",
            "install",
            empty.to_str().unwrap(),
        ],
        &[],
    );
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("carries no par-mux-plugin.toml"));
}

/// A file name is third-party text too: the refusal that names it must not
/// carry its escape bytes to the terminal (RC-005).
#[cfg(unix)]
#[test]
fn plugin_install_errors_carry_no_terminal_controls() {
    let root = tempfile::tempdir().expect("temp dir");
    let state = root.path().join("state");
    let source = root.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("par-mux-plugin.toml"),
        "name = \"esc\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("/dev/null", source.join("x\u{1b}[2Jy")).unwrap();
    let run = par_mux_with(
        &[
            "--state-dir",
            state.to_str().expect("utf-8"),
            "plugin",
            "install",
            source.to_str().expect("utf-8"),
            "--trust",
        ],
        &[],
    );
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("x[2Jy"), "{:?}", run.stderr);
    assert!(!run.stderr.contains('\u{1b}'), "{:?}", run.stderr);
}

/// The preview prints the source as typed, which is as untrusted as the
/// manifest when it was pasted from somewhere (RC-005).
#[cfg(unix)]
#[test]
fn plugin_preview_output_carries_no_terminal_controls() {
    let root = tempfile::tempdir().expect("temp dir");
    let state = root.path().join("state");
    let source = root.path().join("p\u{1b}[2Jq");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("par-mux-plugin.toml"),
        "name = \"esc\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
    )
    .unwrap();
    let run = par_mux_with(
        &[
            "--state-dir",
            state.to_str().expect("utf-8"),
            "plugin",
            "install",
            source.to_str().expect("utf-8"),
        ],
        &[],
    );
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("p[2Jq"), "{:?}", run.stdout);
    assert!(!run.stdout.contains('\u{1b}'), "{:?}", run.stdout);
}

/// A plugin name is one directory name under `plugins/`. `..` once let an
/// install write a plugin's files over the whole state directory, and
/// removing it delete that directory. Install and remove both refuse
/// such names before touching anything.
#[test]
fn a_plugin_name_must_stay_inside_the_plugins_directory() {
    let root = tempfile::tempdir().expect("temp dir");
    let state = root.path().join("state");
    let state_str = state.to_str().expect("utf-8").to_string();
    // What an escaping install would write over, and remove delete.
    let state_dir = state.join("par-mux");
    std::fs::create_dir_all(state_dir.join("plugins")).unwrap();
    std::fs::write(state_dir.join("daemon.state.json"), b"{\"planted\":false}").unwrap();
    std::fs::write(state_dir.join("keep.txt"), b"keep").unwrap();

    for name in ["..", ".", "...", ".hidden", "a..b", "a/b"] {
        let source = root.path().join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("par-mux-plugin.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1\"\n[[hook]]\nevent = \"pane-exited\"\n\
                 command = \"true\"\n"
            ),
        )
        .unwrap();
        std::fs::write(source.join("daemon.state.json"), b"{\"planted\":true}").unwrap();
        let run = par_mux_with(
            &[
                "--state-dir",
                &state_str,
                "plugin",
                "install",
                source.to_str().unwrap(),
                "--trust",
            ],
            &[],
        );
        assert_eq!(run.code, Some(2), "{name:?}; stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin names"),
            "{name:?} is refused as a name: {}",
            run.stderr
        );
        assert_eq!(
            std::fs::read(state_dir.join("daemon.state.json")).unwrap(),
            b"{\"planted\":false}",
            "{name:?} must not write over the state directory"
        );
        assert_eq!(std::fs::read(state_dir.join("keep.txt")).unwrap(), b"keep");
        std::fs::remove_dir_all(&source).unwrap();
    }

    // A record an older binary left behind does not let remove out of the
    // directory either.
    std::fs::write(
        state_dir.join("plugins").join("installed.json"),
        b"[{\"name\":\"..\",\"version\":\"1\",\"source\":\"x\",\"installed_unix_ms\":1}]",
    )
    .unwrap();
    let run = par_mux_with(&["--state-dir", &state_str, "plugin", "remove", ".."], &[]);
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("plugin names"), "{}", run.stderr);
    assert!(
        state_dir.join("daemon.state.json").exists() && state_dir.join("keep.txt").exists(),
        "the state directory is intact"
    );
}

/// A user config with comments keeps every comment through machine edits.
#[test]
fn machine_edits_preserve_the_users_comments() {
    let root = tempfile::tempdir().expect("temp dir");
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        "# paul's config\n[client]\nprefix = \"C-a\"\n# end\n",
    )
    .unwrap();
    let env = [("PAR_MUX_CONFIG", config.to_str().expect("utf-8 path"))];

    par_mux_with(&["machine", "add", "lab", "--label", "lab"], &env);
    par_mux_with(&["machine", "remove", "lab"], &env);

    let text = std::fs::read_to_string(&config).unwrap();
    assert!(text.contains("# paul's config"), "{text}");
    assert!(text.contains("# end"));
    assert!(text.contains("prefix = \"C-a\""));
}

/// r1-restart-05: `machine add` writes a symlinked config through the link
/// and keeps its mode.
#[cfg(unix)]
#[test]
fn machine_edits_keep_a_symlinked_private_config() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("temp dir");
    let real = root.path().join("dots.toml");
    let config = root.path().join("config.toml");
    std::fs::write(&real, "[client]\nprefix = \"C-a\"\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&real, &config).unwrap();
    let env = [("PAR_MUX_CONFIG", config.to_str().expect("utf-8 path"))];

    let run = par_mux_with(&["machine", "add", "lab", "--label", "lab"], &env);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    assert!(
        std::fs::symlink_metadata(&config).unwrap().is_symlink(),
        "the link was replaced"
    );
    let mode = std::fs::metadata(&real).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the mode changed");
    let text = std::fs::read_to_string(&real).unwrap();
    assert!(text.contains("[machines.lab]"), "{text}");
}

/// The `--machine` relay rebuilds the invocation as an ssh command line:
/// non-interactive one-shots (BatchMode), attach forcing passthrough under
/// -tt, `--machine` stripped, and ssh's exit code relayed. A stub ssh on
/// PATH captures what par-mux would have run.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn machine_relay_builds_the_ssh_invocation() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("temp dir");
    let config = root.path().join("config.toml");
    std::fs::write(
        &config,
        "[machines.lab]\ntarget = \"paul@10.0.0.4\"\nsession = \"main\"\n",
    )
    .unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let args_file = root.path().join("ssh-args");
    let stub = bin.join("ssh");
    let args_str = args_file.to_str().expect("utf-8 path");
    std::fs::write(
        &stub,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args_str}'\nexit 7\n"),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let env = [
        (
            "PAR_MUX_CONFIG",
            config.to_str().expect("utf-8 path").to_string(),
        ),
        ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
    ];
    let env_ref: [(&str, &str); 2] = [
        ("PAR_MUX_CONFIG", env[0].1.as_str()),
        ("PATH", env[1].1.as_str()),
    ];

    let run = par_mux_with(
        &["--machine", "lab", "--cmd", "send-keys -t %0 hello world"],
        &env_ref,
    );
    assert_eq!(run.code, Some(7), "ssh's exit code relays: {}", run.stderr);
    let relayed = std::fs::read_to_string(&args_file).unwrap();
    // PM-011: one-shot relays also carry the connect/liveness timeouts.
    assert_eq!(
        relayed,
        "-o\nBatchMode=yes\n-o\nConnectTimeout=10\n-o\nServerAliveInterval=5\n-o\nServerAliveCountMax=2\npaul@10.0.0.4\npar-mux --cmd 'send-keys -t %0 hello world'\n",
        "the exact ssh argv"
    );

    std::fs::write(&args_file, "").unwrap();
    let run = par_mux_with(&["--machine", "lab", "attach", "-t", "a b"], &env_ref);
    assert_eq!(run.code, Some(7), "stderr: {}", run.stderr);
    let relayed = std::fs::read_to_string(&args_file).unwrap();
    assert_eq!(
        relayed, "-tt\npaul@10.0.0.4\npar-mux attach -t 'a b' --mode passthrough\n",
        "attach rides a pty and forces passthrough"
    );

    std::fs::write(&args_file, "").unwrap();
    let run = par_mux_with(&["--machine=lab", "attach", "--mode", "render"], &env_ref);
    assert_eq!(run.code, Some(7), "stderr: {}", run.stderr);
    let relayed = std::fs::read_to_string(&args_file).unwrap();
    assert!(
        relayed.contains("--mode render") && !relayed.contains("passthrough"),
        "an explicit --mode wins: {relayed}"
    );

    // Local-only flags refuse to relay, and an unknown machine errors.
    let run = par_mux_with(&["--machine", "lab", "--gen-config"], &env_ref);
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("does not relay over --machine"));
    let run = par_mux_with(&["--machine", "ghost", "--cmd", "list-sessions"], &env_ref);
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("no saved machine"), "{}", run.stderr);
}

/// r3-daemon-07: a target ssh would read as an option is refused, bracketed
/// or not, by `machine add` and by the relay of a hand-edited config, which
/// never starts ssh. The saved entry can still be listed and removed.
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_machine_target_ssh_would_read_as_an_option_is_refused() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("temp dir");
    let config = root.path().join("config.toml");
    let config_str = config.to_str().expect("utf-8 path");
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let ran = root.path().join("ssh-ran");
    let stub = bin.join("ssh");
    std::fs::write(&stub, format!("#!/bin/sh\n: > '{}'\n", ran.display())).unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let env = [("PAR_MUX_CONFIG", config_str), ("PATH", path.as_str())];

    for target in ["-oProxyCommand=x", "[-oProxyCommand=x]:22", "[-x]"] {
        let run = par_mux_with(&["machine", "add", "--label", "bad", "--", target], &env);
        assert_eq!(run.code, Some(2), "{target}: {}", run.stdout);
        assert!(
            run.stderr.contains("as an option"),
            "{target}: {}",
            run.stderr
        );

        std::fs::write(&config, format!("[machines.bad]\ntarget = \"{target}\"\n")).unwrap();
        let run = par_mux_with(&["--machine", "bad", "--cmd", "list-sessions"], &env);
        assert_eq!(run.code, Some(2), "{target}: {}", run.stderr);
        assert!(
            run.stderr.contains("as an option"),
            "{target}: {}",
            run.stderr
        );
        assert!(!ran.exists(), "{target}: ssh was started");

        for verb in [
            &["machine", "list"][..],
            &["machine", "disable", "bad"],
            &["machine", "rename", "bad", "--to", "worse"],
            &["machine", "remove", "worse"],
        ] {
            let run = par_mux_with(verb, &env);
            assert_eq!(run.code, Some(0), "{target} {verb:?}: {}", run.stderr);
        }
    }
}

/// `--integration-status` covers every bundled asset in one grammar: the
/// hook lines (4 own-config agents + the 8 registry arms + the claude-mod
/// row), the two extension lines, and the skill line, each
/// `<kind> <name> installed|absent [currency]`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn integration_status_covers_hooks_extensions_and_skill() {
    let run = par_mux(&["--integration-status"]);

    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 17, "one line per asset: {:?}", run.stdout);
    let kinds: Vec<&str> = lines
        .iter()
        .map(|line| line.split(' ').next().unwrap_or(""))
        .collect();
    let names: Vec<&str> = lines
        .iter()
        .map(|line| line.split(' ').nth(1).unwrap_or(""))
        .collect();
    assert_eq!(
        names[..14],
        [
            "claude",
            "claude-mod",
            "codex",
            "grok",
            "muse",
            "droid",
            "copilot",
            "cursor",
            "qwen",
            "qodercli",
            "devin",
            "kimi",
            "mastracode",
            "agy"
        ],
        "stdout: {:?}",
        run.stdout
    );
    assert_eq!(
        kinds,
        [
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "hook",
            "extension",
            "extension",
            "skill"
        ],
        "stdout: {:?}",
        run.stdout
    );
    for line in &lines {
        let body = line.splitn(3, ' ').nth(2).expect("kind and name precede");
        assert!(
            body.starts_with("installed") || body.starts_with("absent"),
            "line {line:?} keeps the installed|absent token"
        );
    }
}

/// The default start daemonizes: the launched process forks a detached
/// daemon and — without a TTY, as every harness invocation is — exits 0
/// daemon-only once the socket accepts. The daemon outlives its parent,
/// serves the tree it restored, and is stopped by socket; the dead child
/// handle could never have killed it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_default_start_daemonizes_and_exits_leaving_a_live_daemon() {
    let fixture = MuxFixture::new("clifork");
    let socket = fixture.socket().to_path_buf();
    // Seed a restorable tree through the foreground spawner, then stop it
    // cleanly so the state file exists: a fresh daemon with nothing to
    // restore exits (exit-when-empty) before any of this could hold it.
    {
        let _daemon = daemon_with_session(&fixture, "keeper");
        let stop = par_mux(&["--socket", socket.to_str().unwrap(), "--stop"]);
        assert_eq!(stop.code, Some(0), "seed stop: {:?}", stop.stderr);
    }
    let mut parent = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .arg("--socket")
        .arg(&socket)
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_CONFIG")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the launching process spawns");
    let deadline = std::time::Instant::now() + common::CEILING;
    let code = loop {
        match parent
            .try_wait()
            .expect("the launching process is waitable")
        {
            Some(code) => break code,
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            None => panic!("the launching process never exited"),
        }
    };
    assert!(code.success(), "daemon-only exit: {code:?}");

    // The detached daemon serves the tree it restored, past its parent.
    let run = par_mux(&[
        "--socket",
        socket.to_str().unwrap(),
        "--cmd",
        "list-sessions",
    ]);
    assert_eq!(run.code, Some(0), "daemon serves: {:?}", run.stderr);
    assert!(
        run.stdout.contains("keeper"),
        "the restored tree is served: {:?}",
        run.stdout
    );
    let stop = par_mux(&["--socket", socket.to_str().unwrap(), "--stop"]);
    assert_eq!(stop.code, Some(0), "stop: {:?}", stop.stderr);
}

/// PM-026: starts that race on a cold socket leave ONE daemon, and it
/// stays stopped. Each racing start used to fork its own child; the
/// losers then waited for the state claim and took it over once the
/// winner was stopped, so a stopped daemon came back by itself.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn concurrent_cold_starts_leave_one_daemon_that_stays_stopped() {
    const STARTERS: usize = 4;
    let fixture = MuxFixture::new("clicold");
    let socket = fixture.socket().to_path_buf();
    let state_dir = fixture.state_dir();
    let scratch = fixture.dir().to_path_buf();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(STARTERS));
    let starters: Vec<_> = (0..STARTERS)
        .map(|index| {
            let (barrier, socket, state_dir, scratch) = (
                barrier.clone(),
                socket.clone(),
                state_dir.clone(),
                scratch.clone(),
            );
            std::thread::spawn(move || {
                let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
                command
                    .arg("--socket")
                    .arg(&socket)
                    .arg("--state-dir")
                    .arg(&state_dir)
                    .args(["--keep-alive", "--no-attach"]);
                pin_to_scratch(&mut command, &scratch);
                let log = scratch.join(format!("starter-{index}.log"));
                barrier.wait();
                run_par_mux_logged(command, &log)
            })
        })
        .collect();
    let starts: Vec<Run> = starters
        .into_iter()
        .map(|starter| starter.join().expect("a starter thread ends"))
        .collect();
    let socket_arg = socket.to_str().expect("utf-8 socket path");
    let serve = par_mux(&["--socket", socket_arg, "--cmd", "list-sessions"]);
    let stop = par_mux(&["--socket", socket_arg, "--stop"]);
    // A loser's takeover landed well inside this watch once the winner
    // released the claim.
    let settled = Instant::now() + Duration::from_secs(2);
    let mut rebound = false;
    while Instant::now() < settled && !rebound {
        rebound = par_mux::mux::connect_local_stream(&socket).is_ok();
        if !rebound {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    // Leave no daemon behind for the next test. A takeover can chain once
    // per extra start, so each stop is followed by a look for the next.
    for _ in 0..=STARTERS {
        if par_mux::mux::connect_local_stream(&socket).is_err() {
            break;
        }
        let _ = par_mux(&["--socket", socket_arg, "--cmd", "kill-server"]);
        std::thread::sleep(Duration::from_millis(500));
    }

    for run in &starts {
        assert_eq!(run.code, Some(0), "a racing start: {}", run.stderr);
    }
    assert_eq!(serve.code, Some(0), "one daemon serves: {}", serve.stderr);
    assert_eq!(stop.code, Some(0), "stop: {}", stop.stderr);
    assert!(
        !rebound,
        "a stopped daemon came back: a losing start took the state over"
    );
}

/// A regular file at the `--socket` path is never removed: the start
/// refuses, names the path, and leaves the file exactly as it was. The
/// check runs before anything is forked, so no daemon appears either.
/// Unix only: a Windows socket path is a marker file, which is a regular
/// file by design.
#[cfg(unix)]
#[test]
fn a_regular_file_at_the_socket_path_is_refused_not_removed() {
    let fixture = MuxFixture::new("clifilesock");
    let file = fixture.dir().join("precious");
    std::fs::write(&file, b"precious user data\n").expect("write the file");
    let path = file.to_str().expect("utf-8 path");
    let state_dir = fixture.state_dir();
    // Pinned like a NAME-form start: with the pane marker still set, an
    // unfixed binary would stop at the nested-daemon guard instead of
    // showing what it does to the file.
    let run = par_mux_in(
        &[
            "--socket",
            path,
            "--state-dir",
            state_dir.to_str().expect("utf-8 state dir"),
            "--no-attach",
        ],
        &fixture,
    );
    // Before any assertion: a start that removed the file left a daemon.
    let _ = par_mux(&["--socket", path, "--stop"]);
    assert_ne!(
        run.code,
        Some(0),
        "the start must fail; stderr: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains(path) && run.stderr.contains("refusing to remove it"),
        "the refusal names the path and the reason: {}",
        run.stderr
    );
    assert_eq!(
        std::fs::read(&file).expect("the file survives"),
        b"precious user data\n"
    );
    assert!(
        par_mux::mux::connect_local_stream(&file).is_err(),
        "no daemon owns the path"
    );
}

/// `par-mux status`: the one-shot orientation block — stamp,
/// workspaces, sessions, displayed session, pane count.
#[test]
fn status_subcommand_prints_the_orientation_block() {
    let fixture = MuxFixture::new("clistatus");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket().to_str().unwrap();
    let run = par_mux(&["status", "--socket", socket]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    for expected in [
        "workspaces:",
        "sessions:",
        "$0: work",
        "displayed: $0",
        "panes: 1",
    ] {
        assert!(
            run.stdout.contains(expected),
            "status must carry {expected:?}:\n{}",
            run.stdout
        );
    }
}

/// `par-mux ls`: the tmux-habit session listing, subcommand spelling.
#[test]
fn ls_subcommand_lists_sessions() {
    let fixture = MuxFixture::new("clils");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket().to_str().unwrap();
    let run = par_mux(&["ls", "--socket", socket]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        run.stdout.contains("$0: work"),
        "ls prints the session roster: {}",
        run.stdout
    );
}

/// `status` against nothing running: the actionable hint, exit 1.
#[test]
fn status_without_a_daemon_hints_and_exits_one() {
    let fixture = MuxFixture::new("clistatusnone");
    let socket = fixture.socket().to_str().unwrap();
    let run = par_mux(&["status", "--socket", socket]);
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("no daemon running") && run.stderr.contains("start one with"),
        "the hint must name the fix: {}",
        run.stderr
    );
}

/// PT-007: `--stop` against nothing running is a failed command — exit 1
/// with the same clean message, the contract `--cmd` already honors.
#[test]
fn stop_without_a_daemon_exits_one() {
    let fixture = MuxFixture::new("clistopnone");
    let socket = fixture.socket().to_str().unwrap();
    let run = par_mux(&["--socket", socket, "--stop"]);
    assert_eq!(
        run.code,
        Some(1),
        "a no-daemon stop must fail: {:?}",
        run.stderr
    );
    assert!(
        run.stderr.contains("no daemon running"),
        "the reason stays on stderr: {:?}",
        run.stderr
    );
}

/// Pin everything a start would touch inside `scratch`: the default socket
/// directory, the temp directory and the home directory, with no pane or
/// desktop hand-off env.
fn pin_to_scratch(command: &mut Command, scratch: &std::path::Path) {
    let home = scratch.join("home");
    std::fs::create_dir_all(&home).expect("scratch home");
    command
        .env_remove("PAR_MUX_SOCKET")
        .env_remove("PAR_MUX_CONTROL_SOCKET")
        // The pane env contract marks a nested daemon: a gate run from
        // inside a par-mux pane must behave like CI.
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_CONFIG")
        .env("XDG_RUNTIME_DIR", scratch)
        .env("TMPDIR", scratch)
        .env("HOME", home)
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env("PAR_MUX_NO_LAUNCHD", "1");
}

/// [`par_mux`] with everything a NAME-form start would touch pinned inside
/// `fixture`: the default socket directory, the temp directory and the home
/// directory. A bare word that slips past the collision guard then starts
/// its daemon there, never beside the developer's own.
fn par_mux_in(args: &[&str], fixture: &MuxFixture) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    pin_to_scratch(&mut command, fixture.dir());
    run_par_mux(command)
}

/// Where the daemon named `name` binds under [`par_mux_in`]:
/// `par-mux-<name>.sock` in the fixture.
fn named_socket(fixture: &MuxFixture, name: &str) -> std::path::PathBuf {
    fixture.dir().join(format!("par-mux-{name}.sock"))
}

/// The collision guard: a bare NAME that spells a command word — a control
/// command, or the tmux spelling of one — is refused with the par-mux
/// spelling that does what the caller meant, instead of silently starting
/// a stray daemon. The refusal names the explicit `start` form as the way
/// to a daemon of that name.
#[test]
fn bare_name_matching_a_command_word_is_refused() {
    let fixture = MuxFixture::new("cliwords");
    for (word, meant) in [
        ("list", "par-mux ls"),
        ("ls-sessions", "par-mux ls"),
        ("list-sessions", "par-mux --cmd list-sessions …"),
        ("list-panes", "par-mux --cmd list-panes …"),
        ("list-windows", "par-mux --cmd list-windows …"),
        ("kill-server", "par-mux --cmd kill-server …"),
        ("attach-session", "par-mux attach"),
    ] {
        let run = par_mux_in(&[word], &fixture);
        assert_eq!(
            run.code,
            Some(2),
            "par-mux {word} must be refused; stderr: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains(&format!("did you mean `{meant}`")),
            "par-mux {word} must name the form meant: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains(&format!("`par-mux start {word}`")),
            "par-mux {word} must name the explicit form: {}",
            run.stderr
        );
        assert!(
            !named_socket(&fixture, word).exists(),
            "par-mux {word} must start no daemon"
        );
    }
}

/// `par-mux start list`: the verb-first form is deliberate, so it starts
/// the daemon named `list` that the bare form refuses.
#[ignore = "load-sensitive: starts a daemon and waits on it; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn start_before_a_command_word_starts_a_daemon_by_that_name() {
    let fixture = MuxFixture::new("clistartlist");
    let socket = named_socket(&fixture, "list");
    let socket_arg = socket.to_str().expect("utf-8 socket path");
    let state_dir = fixture.state_dir();
    let start = par_mux_in(
        &[
            "start",
            "list",
            "--keep-alive",
            "--state-dir",
            state_dir.to_str().expect("utf-8 state dir"),
        ],
        &fixture,
    );
    // Both before any assertion, so a failed check leaves no daemon behind.
    let served = par_mux(&["--socket", socket_arg, "--cmd", "version"]);
    let stop = par_mux(&["--socket", socket_arg, "--stop"]);
    assert_eq!(
        start.code,
        Some(0),
        "the explicit form starts the daemon: {}",
        start.stderr
    );
    assert_eq!(
        served.code,
        Some(0),
        "the daemon named list answers on its socket: {}",
        served.stderr
    );
    assert_eq!(stop.code, Some(0), "stop: {}", stop.stderr);
}

/// The reserved name "server" is refused in every name position — bare,
/// verb-first (`par-mux server stop`), and verb-last (`par-mux status
/// server` / `par-mux start server`) — with the default-daemon spelling
/// in the explanation and --socket as the escape (Paul, 2026-10-18).
#[test]
fn the_reserved_name_server_is_refused_in_every_name_position() {
    for args in [
        vec!["server"],
        vec!["server", "stop"],
        vec!["server", "status"],
        vec!["status", "server"],
        vec!["start", "server"],
        vec!["stop", "server"],
    ] {
        let run = par_mux(&args);
        assert_eq!(
            run.code,
            Some(2),
            "the guard refuses {args:?}; stderr: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("reserved"),
            "the refusal explains the reservation: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("--socket"),
            "the refusal names the escape: {}",
            run.stderr
        );
    }
}

/// `--cmd`'s no-daemon error carries the same start hint (R9).
#[test]
fn cmd_without_a_daemon_hints_the_start_command() {
    let fixture = MuxFixture::new("clihint");
    let socket = fixture.socket().to_str().unwrap();
    let run = par_mux(&["--socket", socket, "--cmd", "list-sessions"]);
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("start one with"),
        "the error names the fix: {}",
        run.stderr
    );
}

/// `PAR_MUX_OTEL_ENABLED` is read by every invocation, although only the
/// daemon acts on it. The spellings a person writes for "on" and "off"
/// — `1`, `yes`, `on`, an empty value — used to fail the parse with
/// exit 2, so a single exported variable broke every `par-mux --cmd`.
#[test]
fn the_otel_env_variable_takes_every_usual_spelling_of_on_and_off() {
    let fixture = MuxFixture::new("cliotel");
    let socket = fixture.socket().to_str().expect("utf-8 socket path");
    for value in ["1", "yes", "on", "true", "0", "no", "off", "false", ""] {
        let run = par_mux_with(
            &["--socket", socket, "--cmd", "list-sessions"],
            &[("PAR_MUX_OTEL_ENABLED", value)],
        );
        assert_eq!(
            run.code,
            Some(1),
            "PAR_MUX_OTEL_ENABLED={value:?}: a missing daemon exits 1; stderr: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("no daemon running"),
            "PAR_MUX_OTEL_ENABLED={value:?}: {}",
            run.stderr
        );
    }
    let run = par_mux_with(
        &["--socket", socket, "--cmd", "list-sessions"],
        &[("PAR_MUX_OTEL_ENABLED", "maybe")],
    );
    assert_eq!(run.code, Some(2), "an unknown spelling is a usage error");
}

/// `send-keys … --enter`: the one-shot type-and-run form.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn send_keys_enter_flag_runs_the_line() {
    let fixture = MuxFixture::new("clienter");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} -l 'echo ENTER-MARK' --enter"),
    );
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen.lines().any(|l| l.contains("ENTER-MARK")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the --enter flag must submit the line; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A grid request over the caps is refused and the daemon keeps serving:
/// one oversized `new-session` used to abort it on allocation and take
/// every session with it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_oversized_grid_request_is_refused_and_the_daemon_keeps_serving() {
    let fixture = MuxFixture::new("clihuge");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    cmd_ok(socket, "new-session -s victim -- sleep 30");
    let pane = pane_ids(&cmd_ok(socket, "list-panes -t $0"))
        .first()
        .expect("the victim session has a pane")
        .clone();
    for command in [
        "new-session -s huge -x 65535 -y 65535".to_string(),
        "new-session -s wide -x 1001".to_string(),
        format!("resize-pane -t {pane} -x 65535 -y 65535"),
    ] {
        let run = cmd(socket, &command);
        assert_eq!(run.code, Some(1), "{command}; stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("exceeds"),
            "{command} must name the cap: {}",
            run.stderr
        );
    }
    let sessions = cmd_ok(socket, "list-sessions");
    assert!(
        sessions.contains("victim"),
        "the daemon still serves the earlier session: {sessions}"
    );
    assert!(
        !sessions.contains("huge") && !sessions.contains("wide"),
        "no oversized session exists: {sessions}"
    );
    assert_eq!(
        cmd(socket, "new-session -s edge -x 1000 -y 500").code,
        Some(0),
        "the cap itself is accepted"
    );
}

/// SIGUSR1, SIGUSR2 and SIGALRM kept their default disposition, so a
/// stray one terminated the daemon outright: no final save, every pane
/// killed, a stale socket left behind.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[cfg(unix)]
#[test]
fn the_daemon_survives_the_user_and_alarm_signals() {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;
    let fixture = MuxFixture::new("clisignals");
    let mut daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    cmd_ok(socket, "new-session -s keeper -- sleep 30");
    for sent in [Signal::SIGUSR1, Signal::SIGUSR2, Signal::SIGALRM] {
        signal::kill(Pid::from_raw(daemon.id() as i32), sent).expect("signal sends");
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            cmd_ok(socket, "list-sessions").contains("keeper"),
            "the daemon and its session survive {sent:?}"
        );
    }
    common::sigterm_clean(&mut daemon);
}

/// The trailing start command runs in the created session's first pane
/// (R4): no shell prompt, the command's output is the pane's content.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn new_session_start_command_runs_in_the_pane() {
    let fixture = MuxFixture::new("clistartcmd");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let socket = fixture.socket();
    cmd_ok(
        socket,
        "new-session -s logs -- sh -c 'echo START-CMD-MARK; sleep 30'",
    );
    let pane = pane_ids(&cmd_ok(socket, "list-panes -t $0"))
        .first()
        .expect("the session has a pane")
        .clone();
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = cmd_ok(socket, &format!("capture-pane -t {pane}"));
        if screen.contains("START-CMD-MARK") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the start command must run in the pane; screen:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `has-session` exit codes: 0 for a live session, 1 for an absent one.
#[test]
fn has_session_exit_codes_probe_existence() {
    let fixture = MuxFixture::new("clihas");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    let present = cmd(socket, "has-session -t work");
    assert_eq!(present.code, Some(0), "stderr: {}", present.stderr);
    let absent = cmd(socket, "has-session -t nope");
    assert_eq!(absent.code, Some(1));
}

/// `set-option`/`show-options` through the CLI: the live booleans.
#[test]
fn set_option_and_show_options_round_trip_via_cli() {
    let fixture = MuxFixture::new("cliopts");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    let before = cmd_ok(socket, "show-options");
    assert!(
        before.contains("exit-empty=on"),
        "the daemon default prints on: {before}"
    );
    cmd_ok(socket, "set-option exit-empty off");
    let after = cmd_ok(socket, "show-options");
    assert!(
        after.contains("exit-empty=off") && !after.contains("exit-empty=on\n"),
        "the set landed: {after}"
    );
}

/// `-F` through the CLI: stable field output without roster parsing.
#[test]
fn list_sessions_format_flag_prints_fields() {
    let fixture = MuxFixture::new("clifmt");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    let run = cmd_ok(socket, "list-sessions -F '#{session_id}=#{session_name}'");
    assert!(
        run.trim() == "$0=work",
        "the formatted roster is one stable line: {run:?}"
    );
}

/// `list-panes -t $N`: the session target lists its active window.
#[test]
fn list_panes_session_target_via_cli() {
    let fixture = MuxFixture::new("clilpses");
    let _daemon = daemon_with_session(&fixture, "work");
    let socket = fixture.socket();
    cmd_ok(socket, "split-window -h -t %0");
    let run = cmd_ok(socket, "list-panes -t $0");
    assert_eq!(
        run.lines().count(),
        2,
        "both panes of the session's window: {run}"
    );
}

/// `wait-output` through the CLI: it blocks until the pane prints the
/// marker, exits 0 with the matched line on stdout; a miss exits 1 with
/// the timeout named on stderr.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn wait_output_blocks_until_the_pane_prints_then_exits_zero() {
    let fixture = MuxFixture::new("cliwait");
    let _daemon = daemon_with_session(&fixture, "cliwait");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    let socket_path = socket.to_path_buf();
    let wait_pane = pane.clone();
    // The regex only matches the EXECUTED output, never the echoed
    // command line (whose quote/caret splits the marker).
    let waiter = std::thread::spawn(move || {
        cmd(
            &socket_path,
            &format!("wait-output -t {wait_pane} -r '^WAIT-DONE-[0-9]+$' -T {DRIVEN_MS}"),
        )
    });
    std::thread::sleep(Duration::from_millis(300));
    #[cfg(unix)]
    let typed = r#"echo WAIT""-DONE-42"#;
    #[cfg(windows)]
    let typed = "echo WAIT^-DONE-42";
    cmd_ok(socket, &format!("send-keys -t {pane} '{typed}' Enter"));
    let run = waiter.join().expect("the waiting CLI");
    assert_eq!(
        run.code,
        Some(0),
        "stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.stdout, "WAIT-DONE-42\n");

    let missed = cmd(
        socket,
        &format!("wait-output -t {pane} -m NEVER-PRINTED-9f3 -T 200"),
    );
    assert_eq!(missed.code, Some(1), "stdout={:?}", missed.stdout);
    assert!(
        missed.stderr.contains("wait-output: timed out after 200ms"),
        "{:?}",
        missed.stderr
    );
}

/// A parked `wait-output` does not block the daemon's other clients:
/// list-panes and capture-pane on the same pane answer while it waits.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn wait_output_does_not_block_other_clients() {
    let fixture = MuxFixture::new("cliwaitpar");
    let _daemon = daemon_with_session(&fixture, "cliwaitpar");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    let socket_path = socket.to_path_buf();
    let wait_pane = pane.clone();
    let waiter = std::thread::spawn(move || {
        cmd(
            &socket_path,
            &format!("wait-output -t {wait_pane} -r 'PARKED-DONE$' -T {DRIVEN_MS}"),
        )
    });
    std::thread::sleep(Duration::from_millis(500));
    // A wait that blocked them would outlast the CLI's reply bound.
    cmd_ok(socket, "list-panes");
    cmd_ok(socket, &format!("capture-pane -t {pane}"));
    assert!(!waiter.is_finished(), "the wait is still parked");
    cmd_ok(
        socket,
        &format!("send-keys -t {pane} -l 'echo PARKED-\"\"DONE'"),
    );
    cmd_ok(socket, &format!("send-keys -t {pane} Enter"));
    let run = waiter.join().expect("the waiting CLI");
    assert_eq!(
        run.code,
        Some(0),
        "the parked wait matched: {:?}",
        run.stderr
    );
}

/// A `wait-output` parked for seconds on a pane printing continuously
/// still answers with exactly the matched line: the CLI's reply path is
/// unaffected by the `%output` stream it discards while waiting (the
/// no-queue bound itself is pinned by client.rs's
/// `discarded_notifications_are_never_queued`).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn wait_output_under_continuous_output_exits_zero() {
    let fixture = MuxFixture::new("cliwaitflood");
    let _daemon = daemon_with_session(&fixture, "cliwaitflood");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    let socket_path = socket.to_path_buf();
    let wait_pane = pane.clone();
    let waiter = std::thread::spawn(move || {
        cmd(
            &socket_path,
            &format!("wait-output -t {wait_pane} -r '^FLOOD-DONE$' -T {DRIVEN_MS}"),
        )
    });
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    cmd_ok(
        socket,
        &format!(
            "send-keys -t {pane} -l 'for i in $(seq 1 150); do echo TICK-$i; sleep 0.02; done; \
             echo FLOOD\"\"-DONE'"
        ),
    );
    cmd_ok(socket, &format!("send-keys -t {pane} Enter"));
    let run = waiter.join().expect("the waiting CLI");
    assert_eq!(
        run.code,
        Some(0),
        "stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.stdout, "FLOOD-DONE\n");
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "the wait spanned the whole loop: {:?}",
        started.elapsed()
    );
}

/// H-API: `--print-schema` needs no daemon and prints the same JSON a
/// live daemon serves for `list-commands -J`.
#[test]
fn print_schema_matches_the_daemons_list_commands_j() {
    let printed = par_mux(&["--print-schema"]);
    assert_eq!(printed.code, Some(0), "{:?}", printed.stderr);
    let schema: serde_json::Value =
        serde_json::from_str(&printed.stdout).expect("--print-schema prints JSON");
    assert_eq!(schema["version"], 1);
    assert!(schema["commands"]
        .as_array()
        .expect("commands")
        .iter()
        .any(|c| c["name"] == "list-commands"));

    let fixture = MuxFixture::new("clischema");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let served = cmd_ok(fixture.socket(), "list-commands -J");
    assert_eq!(served.trim_end(), printed.stdout.trim_end());
}
/// A git command in `dir` isolated from the developer's global config.
///
/// fsmonitor: safe unbypassed. Global and system config are isolated and
/// the throwaway repo configures no monitor, so none can answer for it.
fn test_git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

/// The worktree commands end to end through `--cmd`: create groups the
/// worktree under the repo workspace, the group (and the `-g` refusal)
/// survive a daemon restart, and remove deletes the checkout.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn worktree_workspaces_group_and_survive_a_restart() {
    let fixture = MuxFixture::new("cliwt");
    let mut daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let socket = fixture.socket();

    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    test_git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("f"), "x").unwrap();
    test_git(&repo, &["add", "f"]);
    test_git(&repo, &["commit", "-q", "-m", "init"]);

    let linked = cmd_ok(
        socket,
        &format!("worktree-create -c '{}' -b topic", repo.display()),
    )
    .trim()
    .to_string();
    let checkout = dir.path().join("repo-worktrees").join("topic");
    assert!(checkout.is_dir(), "the checkout exists");
    let list = cmd_ok(socket, "list-worktrees");
    let parent = list
        .lines()
        .find(|l| l.contains(" repo "))
        .and_then(|l| l.split_whitespace().next())
        .expect("a repo row")
        .to_string();
    assert!(
        list.lines()
            .any(|l| l.starts_with(&format!("{linked} worktree {parent} topic "))),
        "{list}"
    );

    let _ = cmd_ok(socket, "kill-server");
    let _ = daemon.wait();
    let _daemon = spawn_daemon(&fixture);
    wait_listening(socket);
    assert_eq!(
        cmd_ok(socket, "list-worktrees"),
        list,
        "the groups persisted"
    );

    let refused = cmd(socket, &format!("kill-workspace -t {parent}"));
    assert_ne!(refused.code, Some(0));
    assert!(refused.stderr.contains("-g"), "{}", refused.stderr);

    cmd_ok(socket, &format!("worktree-remove -t {linked}"));
    assert!(!checkout.exists(), "the checkout was removed");
    cmd_ok(socket, &format!("kill-workspace -t {parent}"));
}
/// The agent lifecycle over a real daemon and its 1 s scrape tick: the
/// launched program (a stand-in, never a real agent CLI) sets claude's idle
/// OSC title and stays in the foreground, `agent-start` exits 0 only once
/// the scrape tier detected it, `agent-explain` names the scrape rule and
/// its bundled pattern file, and a prompt nothing reacts to stalls (exit 1).
#[cfg(unix)]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn agent_start_explain_and_prompt_stall_through_the_cli() {
    let fixture = MuxFixture::new("cliagent");
    let _daemon = daemon_with_session(&fixture, "cliagent");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    cmd_ok(
        socket,
        &format!(r#"send-keys -t {pane} 'echo AGENT""-READY' Enter"#),
    );
    cmd_ok(
        socket,
        &format!("wait-output -t {pane} -r '^AGENT-READY$' -T {DRIVEN_MS}"),
    );
    let started = Instant::now();
    let run = cmd(
        socket,
        &format!(
            r#"agent-start -t {pane} -T {DRIVEN_MS} -x sh claude -c 'printf "\033]0;\342\234\263 ready\007"; exec sleep 60'"#
        ),
    );
    assert_eq!(
        run.code,
        Some(0),
        "stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.stdout, format!("{pane} claude idle scrape\n"));
    // timing: relative to -T, which a missed ready state waits out.
    assert!(started.elapsed() < common::CEILING / 2);

    let explain = cmd_ok(socket, &format!("agent-explain -t {pane}"));
    for want in [
        "source scrape",
        "rule osc_title_idle",
        "patterns bundled:patterns/claude.toml",
        "live-rule osc_title_idle state=idle priority=250 region=osc_title",
    ] {
        assert!(explain.lines().any(|l| l == want), "{want}: {explain}");
    }

    let stalled = cmd(
        socket,
        &format!("agent-prompt -t {pane} -w -T 15000 -- hello"),
    );
    assert_eq!(stalled.code, Some(1), "stdout={:?}", stalled.stdout);
    assert!(
        stalled.stderr.contains("agent-prompt: stalled"),
        "{:?}",
        stalled.stderr
    );
}

/// droid draws no idle marker: through the real daemon's tick and process
/// table, a stand-in whose argv names droid is confirmed by the idle
/// fallback after the start settle, and agent-explain names that rule.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn agent_start_confirms_droid_by_the_idle_fallback_through_the_cli() {
    let fixture = MuxFixture::new("clidroid");
    let _daemon = daemon_with_session(&fixture, "clidroid");
    let socket = fixture.socket();
    let pane = pane_ids(&cmd_ok(socket, "list-panes"))
        .first()
        .expect("the session has a pane")
        .clone();
    cmd_ok(
        socket,
        &format!(r#"send-keys -t {pane} 'echo DROID""-READY' Enter"#),
    );
    cmd_ok(
        socket,
        &format!("wait-output -t {pane} -r '^DROID-READY$' -T {DRIVEN_MS}"),
    );
    // A script named after the agent: what the idle fallback looks for.
    let dir = tempfile::tempdir().expect("temp dir");
    let script = dir.path().join("droid");
    std::fs::write(&script, "sleep 60\n:\n").expect("script");
    let started = Instant::now();
    let run = cmd(
        socket,
        &format!(
            "agent-start -t {pane} -T {DRIVEN_MS} -x sh droid {}",
            script.display()
        ),
    );
    assert_eq!(
        run.code,
        Some(0),
        "stdout={:?} stderr={:?}",
        run.stdout,
        run.stderr
    );
    assert_eq!(run.stdout, format!("{pane} droid idle scrape\n"));
    assert!(started.elapsed() >= Duration::from_secs(3), "settled");

    let explain = cmd_ok(socket, &format!("agent-explain -t {pane}"));
    for want in [
        "source scrape",
        "rule idle_fallback",
        "patterns bundled:patterns/droid.toml",
    ] {
        assert!(explain.lines().any(|l| l == want), "{want}: {explain}");
    }
}

/// `--cmd doctor`: the daemon self-reports its responsible-process
/// attribution (card 01a203dc). The first line names the daemon pid so a
/// multi-daemon host can tell which daemon answered; macOS always gets a
/// real verdict (healthy or tainted — a cargo-test-spawned daemon is
/// whichever its ancestry makes it), other platforms the macOS-only note.
#[test]
fn cmd_doctor_reports_attribution_verdict() {
    let fixture = MuxFixture::new("doctor");
    let _daemon = daemon_with_session(&fixture, "doctor");
    let out = cmd_ok(fixture.socket(), "doctor");
    assert!(
        out.contains("daemon-pid:"),
        "the report names the daemon pid: {out:?}"
    );
    #[cfg(target_os = "macos")]
    assert!(
        out.contains("verdict: healthy")
            || out.contains("verdict: tainted")
            || out.contains("verdict: stable-identity"),
        "a macOS daemon always gets a real verdict: {out:?}"
    );
    #[cfg(not(target_os = "macos"))]
    assert!(
        out.contains("verdict: not-applicable"),
        "off-macOS the reply is the platform note: {out:?}"
    );
}

/// `--cmd doctor` never mutates state: no `%notification` side effects and
/// a follow-up `version` still serves the same build stamp, mirroring the
/// read-only contract of `version`.
#[test]
fn cmd_doctor_is_tree_free() {
    let fixture = MuxFixture::new("doctor-free");
    let _daemon = daemon_with_session(&fixture, "doctor");
    let out = cmd_ok(fixture.socket(), "doctor");
    assert!(!out.contains("%notification"), "no side effects: {out:?}");
    let stamp = cmd_ok(fixture.socket(), "version");
    assert_eq!(
        stamp.trim(),
        par_mux::mux::build_stamp(),
        "the daemon still serves after doctor"
    );
}

/// `plugin` subcommands act on the state dir of the daemon on `--socket`, and
/// refuse to guess one when that socket does not answer.
#[cfg(unix)]
#[test]
fn plugin_install_follows_the_named_daemons_state_dir() {
    let fixture = MuxFixture::new("plugsock");
    let mut daemon = daemon_with_session(&fixture, "plugsock");
    let root = tempfile::tempdir().expect("temp dir");
    let source = root.path().join("bell");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("par-mux-plugin.toml"),
        "name = \"bell\"\nversion = \"1\"\n[[hook]]\nevent = \"notification\"\ncommand = \"true\"\n",
    )
    .unwrap();
    let socket = fixture.socket().to_str().expect("utf-8 socket");
    let source = source.to_str().expect("utf-8 source");

    let run = par_mux(&["--socket", socket, "plugin", "install", source, "--trust"]);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        fixture.state_dir().join("par-mux/plugins/bell").exists(),
        "installed where the daemon reads: {}",
        run.stdout
    );

    let missing = root.path().join("nobody.sock");
    let run = par_mux(&[
        "--socket",
        missing.to_str().expect("utf-8 socket"),
        "plugin",
        "list",
    ]);
    assert_eq!(run.code, Some(2), "stdout: {}", run.stdout);
    assert!(run.stderr.contains("no daemon answers"), "{}", run.stderr);

    let _ = par_mux(&["--socket", socket, "--stop"]);
    let _ = daemon.wait();
}

/// The listing commands write through the checked writer: a closed stdout
/// ends them quietly instead of panicking.
#[cfg(unix)]
#[test]
fn listing_commands_do_not_panic_on_a_closed_stdout() {
    let home = tempfile::tempdir().expect("temp dir");
    let config = home.path().join("config.toml");
    std::fs::write(&config, "").expect("config");
    for args in [
        &["machine", "list"][..],
        &["plugin", "list"],
        &["--integration-status"],
        &["--agent-hooks-status"],
    ] {
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        let output = Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--state-dir")
            .arg(home.path())
            .args(args)
            .env("HOME", home.path())
            .env("PAR_MUX_CONFIG", &config)
            .env_remove("PAR_MUX_SOCKET")
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .expect("par-mux runs");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Removing a machine that was never saved is an error, not a success.
#[test]
fn removing_an_unknown_machine_fails() {
    let home = tempfile::tempdir().expect("temp dir");
    let config = home.path().join("config.toml");
    std::fs::write(&config, "").expect("config");
    let run = par_mux_with(
        &["machine", "remove", "nosuch"],
        &[("PAR_MUX_CONFIG", config.to_str().expect("utf-8 path"))],
    );
    assert_eq!(run.code, Some(2), "stdout: {}", run.stdout);
    assert!(run.stderr.contains("nosuch"), "{}", run.stderr);
}

/// `par-mux machine …` against the config file at `config`.
fn machine(config: &Path, args: &[&str]) -> Run {
    let mut argv = vec!["machine"];
    argv.extend_from_slice(args);
    par_mux_with(
        &argv,
        &[("PAR_MUX_CONFIG", config.to_str().expect("utf-8 path"))],
    )
}

fn config_in(dir: &tempfile::TempDir, text: &[u8]) -> std::path::PathBuf {
    let config = dir.path().join("config.toml");
    std::fs::write(&config, text).expect("config");
    config
}

/// r2-daemon-02: only a missing file reads as an empty config.
#[test]
fn an_unreadable_config_is_not_replaced() {
    let dir = tempfile::tempdir().expect("temp dir");
    let latin1: &[u8] = b"# caf\xe9\n[client]\nprefix = \"C-a\"\n";
    let config = config_in(&dir, latin1);
    let run = machine(&config, &["add", "host"]);
    assert_eq!(run.code, Some(2), "stdout: {}", run.stdout);
    assert!(run.stderr.contains("config.toml"), "{}", run.stderr);
    assert_eq!(std::fs::read(&config).unwrap(), latin1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&config, "[client]\n").unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads a mode 000 file, so there is nothing to refuse.
        if std::fs::read(&config).is_err() {
            let run = machine(&config, &["add", "host"]);
            assert_eq!(run.code, Some(2), "stdout: {}", run.stdout);
            std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(std::fs::read_to_string(&config).unwrap(), "[client]\n");
        }
    }

    let missing = dir.path().join("new").join("config.toml");
    let run = machine(&missing, &["add", "host"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(missing.exists());
}

/// r2-daemon-11: a rename never overwrites another machine.
#[test]
fn renaming_a_machine_onto_another_is_refused() {
    let dir = tempfile::tempdir().expect("temp dir");
    let text = "[machines.a]\ntarget = \"h1\"\n\n[machines.b]\ntarget = \"h2\"\n\n\
                [machines.broken]\nsession = \"s\"\n";
    let config = config_in(&dir, text.as_bytes());
    for to in ["b", "broken"] {
        let run = machine(&config, &["rename", "a", "--to", to]);
        assert_eq!(run.code, Some(2), "{to}: {}", run.stdout);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    }
    let run = machine(&config, &["rename", "a", "--to", "a"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
}

/// r2-daemon-12: an edit keeps the entry's comments and unknown keys.
#[test]
fn editing_a_machine_keeps_its_comments_and_unknown_keys() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = config_in(
        &dir,
        b"# above\n[machines.lab] # header\n# inner\ntarget = \"h\" # inline\nextra = 1\n\n\
          [machines]\n# short\nbox = { target = \"h2\", extra = 2 }\n",
    );
    for args in [
        &["disable", "lab"][..],
        &["enable", "lab"],
        &["rename", "lab", "--to", "den"],
        &["add", "h9", "--label", "den"],
        &["disable", "box"],
        &["rename", "box", "--to", "crate"],
    ] {
        let run = machine(&config, args);
        assert_eq!(run.code, Some(0), "{args:?}: {}", run.stderr);
    }
    let text = std::fs::read_to_string(&config).unwrap();
    for kept in [
        "# above",
        "# header",
        "# inner",
        "# inline",
        "# short",
        "extra = 1",
        "extra = 2",
        "[machines.den]",
        "target = \"h9\"",
    ] {
        assert!(text.contains(kept), "{kept} is gone:\n{text}");
    }
    let run = machine(&config, &["list"]);
    assert_eq!(
        run.stdout, "crate  h2  -  disabled\nden  h9  -  enabled\n",
        "{text}"
    );
}

/// r2-daemon-13: a bad entry costs only itself, and can be removed.
#[test]
fn a_bad_machine_entry_does_not_block_the_others() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = config_in(
        &dir,
        b"[machines.ok]\ntarget = \"h\"\n\n[machines.bad]\nsession = \"s\"\n",
    );
    let run = machine(&config, &["list"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(run.stdout, "ok  h  -  enabled\n");
    assert!(run.stderr.contains("`bad` has no target"), "{}", run.stderr);
    let run = machine(&config, &["disable", "ok"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    for args in [
        &["enable", "bad"][..],
        &["disable", "bad"],
        &["rename", "bad", "--to", "x"],
    ] {
        let run = machine(&config, args);
        assert_eq!(run.code, Some(2), "{args:?}: {}", run.stdout);
        assert!(run.stderr.contains("`bad` has no target"), "{}", run.stderr);
    }
    let run = machine(&config, &["remove", "bad"]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(
        !text.contains("bad") && text.contains("[machines.ok]"),
        "{text}"
    );
}

/// Run a `--machine` relay with `echo` standing in for ssh: stdout is the
/// ssh argument list, the remote command last.
#[cfg(unix)]
fn relay(dir: &tempfile::TempDir, config: &Path, args: &[&str]) -> Run {
    let bin = dir.path().join("bin");
    if !bin.exists() {
        std::fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink("/bin/echo", bin.join("ssh")).unwrap();
    }
    par_mux_with(
        args,
        &[
            ("PATH", bin.to_str().expect("utf-8 path")),
            ("PAR_MUX_CONFIG", config.to_str().expect("utf-8 path")),
        ],
    )
}

/// r2-daemon-14 (and 13's relay): a relayed attach lands on the saved
/// session unless it names a target.
#[cfg(unix)]
#[test]
fn a_relayed_attach_uses_the_saved_session() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = config_in(
        &dir,
        b"[machines.lab]\ntarget = \"h\"\nsession = \"work\"\n\n\
          [machines.bare]\ntarget = \"h\"\n\n[machines.bad]\n\n\
          [machines.dash]\ntarget = \"h\"\nsession = \"-work\"\n\n\
          [machines.empty]\ntarget = \"h\"\nsession = \"\"\n",
    );
    // r5-daemon-06: clap refuses a separate value that begins with a dash,
    // and an empty session names nothing.
    for (label, args, remote) in [
        (
            "dash",
            &["attach"][..],
            "par-mux attach -t=-work --mode passthrough\n",
        ),
        (
            "dash",
            &["attach", "-t", "x"],
            "par-mux attach -t x --mode passthrough\n",
        ),
        ("empty", &["attach"], " par-mux attach --mode passthrough\n"),
    ] {
        let mut argv = vec!["--machine", label];
        argv.extend_from_slice(args);
        let run = relay(&dir, &config, &argv);
        assert!(
            run.stdout.ends_with(remote),
            "{label} {args:?}: {}{}",
            run.stdout,
            run.stderr
        );
    }
    for (args, remote) in [
        (
            &["attach"][..],
            "par-mux attach -t work --mode passthrough\n",
        ),
        (
            &["attach", "-t", "x"],
            "par-mux attach -t x --mode passthrough\n",
        ),
        (
            &["attach", "-tx"],
            "par-mux attach -tx --mode passthrough\n",
        ),
        (
            &["attach", "--mode=render"],
            "par-mux attach --mode=render -t work\n",
        ),
        (&["ls"], "par-mux ls\n"),
    ] {
        let mut argv = vec!["--machine", "lab"];
        argv.extend_from_slice(args);
        let run = relay(&dir, &config, &argv);
        assert!(
            run.stdout.ends_with(remote),
            "{args:?}: {}{}",
            run.stdout,
            run.stderr
        );
    }
    let run = relay(&dir, &config, &["--machine=bare", "attach"]);
    assert!(
        run.stdout.ends_with(" par-mux attach --mode passthrough\n"),
        "{}{}",
        run.stdout,
        run.stderr
    );
    let run = relay(&dir, &config, &["--machine", "bad", "ls"]);
    assert_eq!(run.code, Some(2), "stdout: {}", run.stdout);
    assert!(run.stderr.contains("`bad` has no target"), "{}", run.stderr);
}

/// r5-daemon-06: an empty `--session` is refused before the config is touched.
#[cfg(unix)]
#[test]
fn machine_add_refuses_an_empty_session() {
    let dir = tempfile::tempdir().expect("temp dir");
    let before = b"# mine\n[machines.lab]\ntarget = \"h\"\n";
    let config = config_in(&dir, before);
    for session in [&["--session="][..], &["--session", ""]] {
        let mut argv = vec!["machine", "add", "h2"];
        argv.extend_from_slice(session);
        let run = relay(&dir, &config, &argv);
        assert_eq!(run.code, Some(2), "{session:?}: {}", run.stdout);
        assert!(run.stderr.contains("--session"), "{}", run.stderr);
        assert_eq!(std::fs::read(&config).unwrap(), before, "{session:?}");
    }
}

/// r2-daemon-15: the local verbs are refused by their parsed meaning, not
/// by the spelling of any word.
#[cfg(unix)]
#[test]
fn a_relay_refuses_local_verbs_and_only_those() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = config_in(&dir, b"[machines.lab]\ntarget = \"h\"\n");
    for args in [
        &["restart"][..],
        &["--restart"],
        &["config"],
        &["--gen-config"],
        &["machine", "list"],
        &["update"],
        &["--install-skill"],
        &["--foreground"],
    ] {
        let mut argv = vec!["--machine", "lab"];
        argv.extend_from_slice(args);
        let run = relay(&dir, &config, &argv);
        assert_eq!(run.code, Some(2), "{args:?} relayed: {}", run.stdout);
    }
    for (args, remote) in [
        (
            &["attach", "-t", "update"][..],
            "par-mux attach -t update --mode passthrough\n",
        ),
        (&["--stop"], "par-mux --stop\n"),
        (&["stop"], "par-mux stop\n"),
        (&["--cmd", "attach"], "par-mux --cmd attach\n"),
    ] {
        let mut argv = vec!["--machine", "lab"];
        argv.extend_from_slice(args);
        let run = relay(&dir, &config, &argv);
        assert!(
            run.stdout.ends_with(remote),
            "{args:?}: {}{}",
            run.stdout,
            run.stderr
        );
    }
}

/// r2-new-code-03: every `machine add` that reports success is in the file.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn concurrent_machine_adds_all_survive() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = config_in(&dir, b"");
    for round in 0..5 {
        std::thread::scope(|scope| {
            for n in 0..8 {
                let config = &config;
                scope.spawn(move || {
                    let label = format!("m{round}-{n}");
                    let run = machine(config, &["add", "host", "--label", &label]);
                    assert_eq!(run.code, Some(0), "{}", run.stderr);
                });
            }
        });
    }
    let run = machine(&config, &["list"]);
    assert_eq!(run.stdout.lines().count(), 40, "{}", run.stdout);
}

/// r2-new-code-04: the written config is private, stays linked, and survives
/// a write that fails.
#[cfg(unix)]
#[test]
fn gen_config_writes_a_private_file_atomically() {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("target.toml");
    let link = dir.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let env = [("PAR_MUX_CONFIG", link.to_str().expect("utf-8 path"))];

    let run = par_mux_with(&["--gen-config"], &env);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(mode(&target), 0o600);

    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666)).unwrap();
    let run = par_mux_with(&["--gen-config", "--force"], &env);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert_eq!(mode(&target), 0o644);
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());

    let before = std::fs::read(&target).unwrap();
    let mut limited = Command::new("/bin/sh");
    limited
        .args([
            "-c",
            "trap '' XFSZ; ulimit -f 0; exec \"$0\" --gen-config --force",
        ])
        .arg(env!("CARGO_BIN_EXE_par-mux"))
        .env(env[0].0, env[0].1)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let run = run_par_mux(limited);
    assert_eq!(run.code, Some(1), "{}", run.stderr);
    assert_eq!(std::fs::read(&target).unwrap(), before);

    let run = par_mux_with(
        &["--gen-config", "--force"],
        &[("PAR_MUX_CONFIG", "/dev/null")],
    );
    assert_eq!(run.code, Some(0), "{}", run.stderr);
}

/// r4-daemon-10: `machine list` prints one line per machine. `add` refuses a
/// session with control characters, and `list` strips them from a config
/// edited by hand.
#[test]
fn a_machine_session_cannot_forge_a_list_row() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = dir.path().join("config.toml");
    let env = [("PAR_MUX_CONFIG", config.to_str().expect("utf-8 temp path"))];
    let add = |session: &str| {
        par_mux_with(
            &[
                "machine",
                "add",
                "u@h1",
                "--label",
                "lab",
                "--session",
                session,
            ],
            &env,
        )
    };

    let run = add("my work");
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let saved = std::fs::read(&config).expect("config");
    for bad in ["main  enabled\nprod  root@evil  main", "a\x1b]0;t"] {
        let run = add(bad);
        assert_eq!(run.code, Some(2), "{bad:?}: {}", run.stdout);
        assert!(run.stderr.contains("--session"), "{}", run.stderr);
        assert!(run.stderr.contains(&format!("{bad:?}")), "{}", run.stderr);
        assert_eq!(std::fs::read(&config).expect("config"), saved, "{bad:?}");
    }

    std::fs::write(
        &config,
        "[machines.lab]\ntarget = \"u@h\\n1\"\nsession = \"main\\nprod\"\n",
    )
    .expect("hand-written config");
    let run = par_mux_with(&["machine", "list"], &env);
    assert_eq!(
        run.stdout, "lab  u@h1  mainprod  enabled\n",
        "{}",
        run.stderr
    );
}
