//! Round-4 campaign findings about `--stop` and `--restart`, driven through
//! the binary.

#![cfg(all(feature = "mux", unix))]

#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{wait_listening, wait_until_true, DaemonGuard, MuxFixture};
use par_mux::mux::MuxClient;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_par-mux");

/// A `par-mux` command on the fixture's socket with a hermetic config.
fn par_mux(fixture: &MuxFixture) -> Command {
    par_mux_at(fixture, fixture.socket())
}

/// [`par_mux`] on another path to a socket.
fn par_mux_at(fixture: &MuxFixture, socket: &std::path::Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .arg("--socket")
        .arg(socket)
        .env("PAR_MUX_CONFIG", "/dev/null")
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env("PAR_MUX_NO_LAUNCHD", "1")
        .env("SHELL", "/bin/sh")
        .env("HOME", fixture.dir())
        .env_remove("PAR_MUX_ENV")
        .env_remove("PAR_MUX_SOCKET")
        .env_remove("PAR_MUX_CONTROL_SOCKET")
        .env_remove("PAR_MUX_PANE_ID")
        .stdin(Stdio::null());
    command
}

fn foreground(fixture: &MuxFixture, extra: &[&str]) -> Command {
    let mut command = par_mux(fixture);
    command
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .args(["--foreground", "--keep-alive"])
        .args(extra)
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn spawn(mut command: Command) -> DaemonGuard {
    DaemonGuard::wrap(command.spawn().expect("daemon spawns"))
}

fn started(fixture: &MuxFixture, extra: &[&str]) -> DaemonGuard {
    let child = spawn(foreground(fixture, extra));
    wait_listening(fixture.socket());
    child
}

fn restart(fixture: &MuxFixture) -> Command {
    let mut command = par_mux(fixture);
    command.arg("--state-dir").arg(fixture.state_dir()).args([
        "--restart",
        "--no-attach",
        "--keep-alive",
    ]);
    command
}

/// The same restart as a shell line, for a pane to run.
fn restart_line(fixture: &MuxFixture) -> String {
    format!(
        "PAR_MUX_CONFIG=/dev/null PAR_MUX_NO_APP_WRAPPER=1 PAR_MUX_NO_LAUNCHD=1 \
         {BIN} --socket {} --state-dir {} --restart --no-attach --keep-alive >> {} 2>&1",
        fixture.socket().display(),
        fixture.state_dir().display(),
        fixture.dir().join("out").display()
    )
}

fn printed(fixture: &MuxFixture) -> String {
    let out = std::fs::read_to_string(fixture.dir().join("out")).unwrap_or_default();
    let mut log = fixture.state_path().into_os_string();
    log.push(".log");
    let log = std::fs::read_to_string(PathBuf::from(log)).unwrap_or_default();
    format!("out:\n{out}\nlog:\n{log}")
}

fn connect(fixture: &MuxFixture) -> MuxClient {
    MuxClient::connect(fixture.socket()).expect("connect")
}

fn ok(client: &mut MuxClient, line: &str) -> Vec<String> {
    let reply = client.send_checked(line).expect("the daemon answers");
    assert!(reply.ok, "{line}: {:?}", reply.body);
    reply.body
}

fn output(command: &mut Command) -> Output {
    command.output().expect("par-mux runs")
}

/// Stops a detached daemon no `Child` handle exists for.
struct StopOnDrop<'a>(&'a MuxFixture);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        let _ = par_mux(self.0).arg("--stop").output();
    }
}

fn has_session(fixture: &MuxFixture, name: &str) -> bool {
    MuxClient::connect(fixture.socket())
        .and_then(|mut client| Ok(client.send_checked("list-sessions")?.body))
        .is_ok_and(|body| body.iter().any(|line| line.contains(name)))
}

fn state_holds(fixture: &MuxFixture, text: &str) -> bool {
    std::fs::read_to_string(fixture.state_path()).is_ok_and(|state| state.contains(text))
}

fn type_line(client: &mut MuxClient, pane: &str, line: &str) {
    ok(client, &format!("send-keys -t {pane} -l '{line}' --enter"));
}

/// Type `echo <words>` at `pane` and return what the shell printed.
fn shell_echo(fixture: &MuxFixture, pane: &str, words: &str) -> String {
    let out = fixture.dir().join(format!("echo{}", &pane[1..]));
    let _ = std::fs::remove_file(&out);
    let mut client = connect(fixture);
    let tmp = out.with_extension("tmp");
    let line = format!(
        "echo \"{words}\" > {} && mv {} {}",
        tmp.display(),
        tmp.display(),
        out.display()
    );
    type_line(&mut client, pane, &line);
    wait_until_true("the pane is a shell", || out.exists());
    std::fs::read_to_string(&out)
        .unwrap()
        .trim_end()
        .to_string()
}

/// A daemon that has served and gone away says so once in the log the
/// successors share.
#[cfg(target_os = "linux")]
fn successor_exits(fixture: &MuxFixture) -> usize {
    let mut log = fixture.state_path().into_os_string();
    log.push(".log");
    std::fs::read_to_string(PathBuf::from(log))
        .unwrap_or_default()
        .matches("daemon exiting")
        .count()
}

/// Six panes whose terminals a detached child keeps open.
#[cfg(target_os = "linux")]
struct Holders(Vec<PathBuf>);

#[cfg(target_os = "linux")]
impl Holders {
    fn start(fixture: &MuxFixture) -> Self {
        let script = fixture.dir().join("hold.sh");
        std::fs::write(
            &script,
            "setsid sleep 120 &\necho $! > $1\nexec sleep 121\n",
        )
        .unwrap();
        let mut client = connect(fixture);
        let files: Vec<PathBuf> = (0..6)
            .map(|i| fixture.dir().join(format!("pid{i}")))
            .collect();
        for (i, file) in files.iter().enumerate() {
            let verb = if i == 0 {
                "new-session -s hold"
            } else {
                "new-window -t hold"
            };
            ok(
                &mut client,
                &format!("{verb} -- sh {} {}", script.display(), file.display()),
            );
        }
        for file in &files {
            wait_until_true("the detached child started", || {
                std::fs::read_to_string(file).is_ok_and(|text| text.ends_with('\n'))
            });
        }
        Holders(files)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Holders {
    fn drop(&mut self) {
        for file in &self.0 {
            if let Ok(pid) = std::fs::read_to_string(file)
                .unwrap_or_default()
                .trim()
                .parse()
            {
                // SAFETY: a positive pid this test's own panes reported.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
}

/// m1-16: detached children holding pane terminals do not hold the daemon.
/// Several rounds: another thread sometimes holds the last reference to the
/// tree, and then nothing is dropped.
#[cfg(target_os = "linux")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_ends_the_process_while_detached_children_hold_the_terminals() {
    for round in 0..12 {
        let fixture = MuxFixture::new("hold");
        let mut daemon = started(&fixture, &[]);
        let _holders = Holders::start(&fixture);
        // Past the cadence passes the new panes' output asked for.
        std::thread::sleep(Duration::from_millis(500));
        let stop = output(par_mux(&fixture).arg("--stop"));
        assert!(stop.status.success(), "{stop:?}");
        let stopped = Instant::now();
        wait_until_true("the process is gone", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        let took = stopped.elapsed();
        assert!(
            // timing: dropping the six held panes waits 2 s each (12 s).
            took < Duration::from_secs(8),
            "round {round}: alive {took:?} after --stop"
        );
    }
}

/// m1-16: and every restart leaves a daemon serving.
#[cfg(target_os = "linux")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_serves_while_detached_children_hold_the_terminals() {
    for round in 0..5 {
        let fixture = MuxFixture::new("holdr");
        let mut daemon = started(&fixture, &[]);
        let _holders = Holders::start(&fixture);
        std::thread::sleep(Duration::from_millis(500));
        let _stop = StopOnDrop(&fixture);
        let began = Instant::now();
        let out = output(&mut restart(&fixture));
        let took = began.elapsed();
        assert!(out.status.success(), "{out:?}");
        wait_until_true("the old process is gone", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        assert!(
            has_session(&fixture, "hold"),
            "round {round}: {out:?} {}",
            printed(&fixture)
        );
        // timing: a successor held off by the old pane drops takes 12 s.
        assert!(took < Duration::from_secs(10), "round {round}: {took:?}");
    }
}

/// m1-02: the successor waits out a state claim longer than a start's 5 s.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_outwaits_a_slow_claim_holder() {
    let fixture = MuxFixture::new("claim");
    let held = par_mux::mux::persist::acquire_state_lock(&fixture.state_path()).unwrap();
    let _stop = StopOnDrop(&fixture);
    let child = restart(&fixture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    // How long the stand-in holder takes to go away, not a synchronisation.
    std::thread::sleep(Duration::from_secs(7));
    drop(held);
    let out = child.wait_with_output().expect("exits");
    assert!(out.status.success(), "{out:?}");
    wait_listening(fixture.socket());
}

/// m1-02: a final save that fails after the probe passed does not end the
/// restart, and `--stop` still reports it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_goes_on_past_a_failed_final_save() {
    let fixture = MuxFixture::new("save");
    let mut daemon = started(&fixture, &[]);
    ok(&mut connect(&fixture), "new-session -s older -- sleep 300");
    wait_until_true("the tree is saved", || state_holds(&fixture, "older"));
    let mut tmp = fixture.state_path().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::create_dir_all(tmp.join("x")).unwrap();
    let _stop = StopOnDrop(&fixture);
    let out = output(&mut restart(&fixture));
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("final state save failed"), "{stderr}");
    let _ = daemon.wait();
    wait_until_true("the older tree is served", || {
        has_session(&fixture, "older")
    });
    let stop = output(par_mux(&fixture).arg("--stop"));
    assert_eq!(stop.status.code(), Some(1), "{stop:?}");
    std::fs::remove_dir_all(&tmp).unwrap();
}

/// m1-02: the same from the pane's own command. The state file cannot be
/// written, so the pane must come back as a shell without an edit on disk.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_command_restart_survives_a_failed_final_save() {
    let fixture = MuxFixture::new("savep");
    let mut daemon = started(&fixture, &[]);
    let go = fixture.dir().join("go");
    let line = format!(
        "while [ ! -e {} ]; do sleep 0.05; done; {}; true",
        go.display(),
        restart_line(&fixture)
    );
    let _stop = StopOnDrop(&fixture);
    {
        let mut client = connect(&fixture);
        ok(&mut client, "new-session -s work");
        ok(&mut client, &format!("split-window -t %0 -- {line}"));
    }
    wait_until_true("the pane command is saved", || {
        state_holds(&fixture, "--restart")
    });
    let mut tmp = fixture.state_path().into_os_string();
    tmp.push(".tmp");
    std::fs::create_dir_all(PathBuf::from(tmp).join("x")).unwrap();
    std::fs::write(&go, "").unwrap();
    wait_until_true("the old daemon stops", || {
        daemon.try_wait().expect("try_wait").is_some()
    });
    wait_until_true("a fresh daemon serves", || has_session(&fixture, "work"));
    assert_eq!(shell_echo(&fixture, "%1", "shell"), "shell");
}

/// A restart with no `--state-dir` that starts while another restart has no
/// daemon bound waits for that one's daemon and keeps its directory. The test
/// holds the successor's state claim, which holds the gap open.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_during_another_restart_does_not_take_the_default_directory() {
    let fixture = MuxFixture::new("gap");
    let held = par_mux::mux::persist::acquire_state_lock(&fixture.state_path()).unwrap();
    let _stop = StopOnDrop(&fixture);
    let spawn_piped = |command: &mut Command| {
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawns");
        let stderr = BufReader::new(child.stderr.take().expect("piped"));
        (child, stderr)
    };
    // Reads until `text` or until the process closes its stderr.
    fn read_until(stderr: &mut impl BufRead, text: &str) -> (bool, String) {
        let mut seen = String::new();
        loop {
            let start = seen.len();
            if stderr.read_line(&mut seen).expect("stderr") == 0 {
                return (false, seen);
            }
            if seen[start..].contains(text) {
                return (true, seen);
            }
        }
    }

    let (mut first, mut first_err) = spawn_piped(&mut restart(&fixture));
    let (found, seen) = read_until(&mut first_err, "no daemon running");
    assert!(found, "{seen}");

    let mut command = par_mux(&fixture);
    command
        .args(["--restart", "--no-attach", "--keep-alive"])
        .env_remove("XDG_STATE_HOME");
    let (mut second, mut second_err) = spawn_piped(&mut command);
    let (waiting, seen) = read_until(&mut second_err, "another restart is in progress");
    assert!(
        waiting,
        "the second restart did not join the first: {:?}\n{seen}",
        second.wait()
    );

    drop(held);
    for (child, stderr) in [(&mut first, &mut first_err), (&mut second, &mut second_err)] {
        let mut rest = String::new();
        std::io::Read::read_to_string(stderr, &mut rest).expect("stderr");
        let status = child.wait().expect("exits");
        assert!(status.success(), "{status:?} {rest}");
    }
    let options = ok(&mut connect(&fixture), "show-options");
    let expected = format!("state-dir={}", fixture.state_dir().display());
    assert!(options.contains(&expected), "{options:?}");
}

/// An overlapping restart can find no daemon from the moment this one asks the
/// daemon to go, so the record is there and held by then.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_records_its_state_directory_before_it_stops_the_daemon() {
    let fixture = MuxFixture::new("rec");
    let listener = std::os::unix::net::UnixListener::bind(fixture.socket()).expect("bind");
    let _stop = StopOnDrop(&fixture);
    let child = restart(&fixture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    let (mut stream, _) = listener.accept().expect("accept");
    let mut line = String::new();
    BufReader::new(stream.try_clone().expect("clone"))
        .read_line(&mut line)
        .expect("read");
    assert_eq!(line, "kill-server\n");
    let mut marker = fixture.socket().as_os_str().to_os_string();
    marker.push(".restarting");
    let record = std::fs::File::open(&marker).expect("the record is written");
    assert!(record.try_lock_shared().is_err(), "the record is held");
    assert_eq!(
        std::fs::read_to_string(&marker).expect("read"),
        fixture.state_dir().display().to_string()
    );
    drop(listener);
    std::fs::remove_file(fixture.socket()).expect("unlink");
    stream.write_all(b"%end 0 0 0\n").expect("reply");
    drop(stream);
    let out = child.wait_with_output().expect("exits");
    assert!(out.status.success(), "{out:?}");
    assert!(record.try_lock_shared().is_ok(), "the record was let go");
}

/// Three restarts at once, four times over. `pinned` passes `--state-dir`;
/// without it each call has to learn the directory from a daemon that another
/// call may be stopping.
fn overlap_restarts(fixture: &MuxFixture, pinned: bool) {
    let _daemon = started(fixture, &[]);
    ok(&mut connect(fixture), "new-session -s keep -- sleep 300");
    let _stop = StopOnDrop(fixture);
    for round in 0..4 {
        let calls: Vec<_> = [0, 100, 200]
            .into_iter()
            .map(|delay| {
                let mut command = if pinned {
                    restart(fixture)
                } else {
                    let mut command = par_mux(fixture);
                    command
                        .args(["--restart", "--no-attach", "--keep-alive"])
                        .env_remove("XDG_STATE_HOME");
                    command
                };
                std::thread::spawn(move || {
                    // The overlap under test.
                    std::thread::sleep(Duration::from_millis(delay));
                    output(&mut command)
                })
            })
            .collect();
        for call in calls {
            let out = call.join().expect("joins");
            assert!(out.status.success(), "round {round}: {out:?}");
        }
        wait_until_true("one daemon serves the tree", || {
            has_session(fixture, "keep")
        });
    }
}

/// m1-10: overlapping restarts all succeed and leave one daemon with the tree.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn overlapping_restarts_all_succeed() {
    overlap_restarts(&MuxFixture::new("over"), true);
}

/// m1-10: the same with the directory left to the running daemon.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn overlapping_restarts_keep_the_running_state_directory() {
    for _ in 0..5 {
        let fixture = MuxFixture::new("overd");
        overlap_restarts(&fixture, false);
        // Where an unpinned daemon would have kept its state.
        for default in [".local/state", "Library/Application Support"] {
            let stray = par_mux::mux::persist::state_file_in(
                &fixture.dir().join(default),
                fixture.socket(),
            );
            assert!(!stray.exists(), "{stray:?}");
        }
    }
}

/// m1-07: a stop that finds the daemon already going down never reports the
/// raw connection error.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_during_a_shutdown_reports_no_raw_error() {
    for round in 0..20 {
        let fixture = MuxFixture::new("mid");
        let _daemon = started(&fixture, &[]);
        ok(&mut connect(&fixture), "new-session -s s -- sleep 300");
        ok(&mut connect(&fixture), "kill-server");
        let stop = output(par_mux(&fixture).arg("--stop"));
        let stderr = String::from_utf8_lossy(&stop.stderr);
        assert!(
            stop.status.success() || stderr.contains("no daemon running"),
            "round {round}: {stop:?}"
        );
    }
}

/// A stderr nobody can write to.
fn closed_pipe() -> Stdio {
    let (read, write) = std::io::pipe().expect("pipe");
    drop(read);
    write.into()
}

/// m1-09: a message that cannot be written does not end the restart.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_with_an_unwritable_stderr_still_restarts() {
    let mut sinks: Vec<fn() -> Stdio> = vec![closed_pipe];
    if cfg!(target_os = "linux") {
        sinks.push(|| {
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .expect("/dev/full")
                .into()
        });
    }
    for sink in sinks {
        let fixture = MuxFixture::new("err");
        let mut command = foreground(&fixture, &[]);
        command.stderr(sink());
        let mut daemon = spawn(command);
        wait_listening(fixture.socket());
        ok(&mut connect(&fixture), "new-session -s err -- sleep 300");
        let _stop = StopOnDrop(&fixture);
        let status = restart(&fixture)
            .stdout(Stdio::null())
            .stderr(sink())
            .status()
            .expect("runs");
        assert_eq!(status.code(), Some(0));
        wait_until_true("the old daemon stops", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        assert!(daemon.wait().expect("waited").success());
        wait_until_true("a daemon serves", || has_session(&fixture, "err"));
    }
}

/// m1-13: a pane endpoint is refused at once, naming the control socket.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_or_restart_aimed_at_a_pane_endpoint_is_refused_at_once() {
    let fixture = MuxFixture::new("end");
    let mut daemon = started(&fixture, &["--pane-endpoints"]);
    ok(&mut connect(&fixture), "new-session -s end");
    let name = fixture.socket().file_name().unwrap().to_string_lossy();
    let stem = name.strip_suffix(".sock").unwrap_or(&name);
    let endpoint = fixture
        .socket()
        .with_file_name(format!("{stem}.pane-%0.sock"));
    wait_listening(&endpoint);
    for flag in ["--restart", "--stop"] {
        let mut command = Command::new(BIN);
        command
            .arg(flag)
            .env("PAR_MUX_CONFIG", "/dev/null")
            .env("PAR_MUX_NO_APP_WRAPPER", "1")
            .env("PAR_MUX_NO_LAUNCHD", "1")
            .env("PAR_MUX_ENV", "1")
            .env("PAR_MUX_PANE_ID", "%0")
            .env("PAR_MUX_SOCKET", &endpoint)
            .env_remove("PAR_MUX_CONTROL_SOCKET")
            .stdin(Stdio::null());
        if flag == "--stop" {
            command.arg("--yes");
        }
        let began = Instant::now();
        let out = output(&mut command);
        let took = began.elapsed();
        assert_eq!(out.status.code(), Some(1), "{flag}: {out:?}");
        // timing: a stop that is not refused waits out its 10 s deadline.
        assert!(took < Duration::from_secs(8), "{flag} took {took:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("hook"), "{stderr}");
        assert!(
            stderr.contains(&format!("--socket {}", fixture.socket().display())),
            "{stderr}"
        );
    }
    assert!(daemon.try_wait().expect("try_wait").is_none());

    // The daemon's environment is not served to a pane.
    let mut stream = std::os::unix::net::UnixStream::connect(&endpoint).expect("endpoint");
    writeln!(stream, "daemon-environment").expect("write");
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).expect("reply");
    assert!(reply.contains("hook-only endpoint"), "{reply}");
}

/// m1-14: a restart typed in one session's pane gives no other session that
/// session's variables, the second time either.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_from_a_pane_keeps_the_daemons_environment() {
    let fixture = MuxFixture::new("env");
    let mut command = foreground(&fixture, &[]);
    command
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("DAEMON_MARK", "kept")
        .env_remove("MY_TOKEN")
        .env_remove("SHELL_EXPORT");
    let mut first = spawn(command);
    wait_listening(fixture.socket());
    let _stop = StopOnDrop(&fixture);
    {
        let mut client = connect(&fixture);
        ok(
            &mut client,
            "new-session -s work -e MY_TOKEN=tok123 -e PATH=/work/bin:/usr/bin:/bin",
        );
        ok(&mut client, "new-session -s other");
        type_line(&mut client, "%0", "export SHELL_EXPORT=exp456");
    }
    let words = "[$MY_TOKEN][$SHELL_EXPORT][$DAEMON_MARK][${PATH%%:*}]";
    let clean = "[][][kept][/usr/local/bin]";
    assert_eq!(shell_echo(&fixture, "%1", words), clean);
    let version = |fixture: &MuxFixture| {
        MuxClient::connect(fixture.socket())
            .and_then(|mut client| Ok(client.send_checked("list-sessions")?.body))
            .is_ok_and(|body| body.iter().any(|line| line.contains("work")))
    };
    let mut log = fixture.state_path().into_os_string();
    log.push(".log");
    let log = PathBuf::from(log);
    let listening = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("par-mux listening on")
            .count()
    };
    for round in 1..=2 {
        // A restored pane keeps its session's variables, so exporting again
        // is what the pane's shell lost.
        let mut client = connect(&fixture);
        type_line(&mut client, "%0", "export SHELL_EXPORT=exp456");
        type_line(&mut client, "%0", &restart_line(&fixture));
        drop(client);
        wait_until_true("the successor serves", || {
            listening() >= round && version(&fixture)
        });
        if round == 1 {
            wait_until_true("the old daemon stops", || {
                first.try_wait().expect("try_wait").is_some()
            });
        }
        assert_eq!(
            shell_echo(&fixture, "%1", words),
            clean,
            "round {round}: {}",
            printed(&fixture)
        );
        ok(&mut connect(&fixture), "new-session -s fresh");
        let panes = ok(&mut connect(&fixture), "list-panes -a -F '#{pane_id}'");
        // Listing order is not creation order; ids only grow.
        let id = |line: &str| line.trim().trim_start_matches('%').parse::<u32>().ok();
        let newest = format!(
            "%{}",
            panes.iter().filter_map(|l| id(l)).max().expect("a pane")
        );
        assert_eq!(shell_echo(&fixture, &newest, words), clean, "round {round}");
        ok(&mut connect(&fixture), "kill-session -t fresh");
    }
}

/// m1-06: a pane command that runs the restart through a job-control shell,
/// `setsid` or `timeout` restarts once and comes back as a shell.
#[cfg(target_os = "linux")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_wrapped_pane_command_restarts_once() {
    for (tag, wrap) in [
        ("bic", "bash -ic \"{r}; true\""),
        ("sid", "setsid -w sh -c \"{r}\""),
        ("tmo", "sh -c \"timeout 60 sh -c '{r}'; true\""),
        ("bare", "setsid sh -c \"sleep 0.3; {r}\"; sleep 30"),
    ] {
        let fixture = MuxFixture::new(tag);
        let mut daemon = started(&fixture, &[]);
        let script = fixture.dir().join("r.sh");
        std::fs::write(&script, restart_line(&fixture)).unwrap();
        let line = wrap.replace("{r}", &format!("sh {}", script.display()));
        let _stop = StopOnDrop(&fixture);
        {
            let mut client = connect(&fixture);
            ok(&mut client, "new-session -s work");
            let _ = client.send_checked(&format!("split-window -t %0 -- {line}"));
        }
        wait_until_true("the old daemon stops", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        wait_until_true("a fresh daemon serves", || has_session(&fixture, "work"));
        assert_eq!(shell_echo(&fixture, "%1", "shell"), "shell", "{tag}");
        // An observation window: a looping restart takes under 0.5 s a turn.
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!(successor_exits(&fixture), 0, "{tag}: {}", printed(&fixture));
    }
}

/// m1-06: a pane an agent is reported in keeps its command.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_keeps_the_command_of_a_pane_with_an_agent() {
    let fixture = MuxFixture::new("agent");
    let mut daemon = started(&fixture, &["--pane-endpoints"]);
    let go = fixture.dir().join("go");
    let line = format!(
        "while [ ! -e {go} ]; do sleep 0.05; done; rm {go}; {}; true",
        restart_line(&fixture),
        go = go.display()
    );
    let _stop = StopOnDrop(&fixture);
    {
        let mut client = connect(&fixture);
        ok(&mut client, "new-session -s work");
        ok(&mut client, &format!("split-window -t %0 -- {line}"));
    }
    let name = fixture.socket().file_name().unwrap().to_string_lossy();
    let stem = name.strip_suffix(".sock").unwrap_or(&name);
    let endpoint = fixture
        .socket()
        .with_file_name(format!("{stem}.pane-%1.sock"));
    wait_listening(&endpoint);
    let mut stream = std::os::unix::net::UnixStream::connect(&endpoint).expect("endpoint");
    writeln!(
        stream,
        r#"{{"id":1,"method":"pane.report_agent","params":{{"agent":"sh","seq":1,"state":"working","source":"t"}}}}"#
    )
    .expect("report");
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).expect("reply");
    assert!(reply.contains("result"), "{reply}");
    std::fs::write(&go, "").unwrap();
    wait_until_true("the old daemon stops", || {
        daemon.try_wait().expect("try_wait").is_some()
    });
    wait_until_true("a fresh daemon serves", || has_session(&fixture, "work"));
    let stop = output(par_mux(&fixture).arg("--stop"));
    assert!(stop.status.success(), "{stop:?} {}", printed(&fixture));
    assert!(state_holds(&fixture, "--restart"), "{}", printed(&fixture));
}

/// m1-11: a failed write of a report exits 2, and the work is done.
#[cfg(target_os = "linux")]
#[test]
fn installer_and_config_reports_report_a_failed_write() {
    let fixture = MuxFixture::new("full");
    let home = fixture.dir();
    for dir in [".claude", ".codex", ".pi/agent", ".omp/agent"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    let skills = home.join("skills");
    let commands: [&[&str]; 7] = [
        &["--gen-config"],
        &["config", "--force"],
        &["--install-skill", "--skills-dir"],
        &["--install-agent-hooks"],
        &["--uninstall-agent-hooks"],
        &["--install-agent-extensions"],
        &["--uninstall-agent-extensions"],
    ];
    for args in commands {
        let mut command = par_mux(&fixture);
        command
            .args(args)
            .env("PAR_MUX_CONFIG", home.join("made.toml"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .stdout(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open("/dev/full")
                    .expect("/dev/full"),
            )
            .stderr(Stdio::piped());
        if args.last() == Some(&"--skills-dir") {
            command.arg(&skills);
        }
        let out = output(&mut command);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("write error"), "{args:?}: {stderr}");
    }
    assert!(home.join("made.toml").is_file());
}

/// r1-restart-10: a restart through a link to the socket restarts the daemon on
/// the socket the link names, and the link keeps working.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_through_a_link_to_the_socket_serves_the_same_tree() {
    for relative in [false, true] {
        let fixture = MuxFixture::new("link");
        let mut daemon = started(&fixture, &[]);
        ok(&mut connect(&fixture), "new-session -d -s keep");
        let target = match relative {
            true => PathBuf::from(fixture.socket().file_name().expect("a file name")),
            false => fixture.socket().to_path_buf(),
        };
        let link = fixture.dir().join("link.sock");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let _stop = StopOnDrop(&fixture);
        let out = output(
            par_mux_at(&fixture, &link)
                .arg("--state-dir")
                .arg(fixture.state_dir())
                .args(["--restart", "--no-attach", "--keep-alive"]),
        );
        assert!(out.status.success(), "relative {relative}: {out:?}");
        wait_until_true("the old process is gone", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        assert!(has_session(&fixture, "keep"), "{out:?}");
        assert_eq!(std::fs::read_link(&link).expect("still a link"), target);
        let through = MuxClient::connect(&link).and_then(|mut c| c.send_checked("list-sessions"));
        assert!(through.is_ok_and(|r| r.body.iter().any(|l| l.contains("keep"))));
    }
}

/// r2-new-code-02: after a stop the link's socket is gone, and a restart
/// through the link still serves the saved tree on the socket it names.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_through_a_dangling_link_serves_the_saved_tree() {
    for relative in [false, true] {
        let fixture = MuxFixture::new("dangle");
        let mut daemon = started(&fixture, &[]);
        ok(&mut connect(&fixture), "new-session -d -s keep");
        let target = match relative {
            true => PathBuf::from(fixture.socket().file_name().expect("a file name")),
            false => fixture.socket().to_path_buf(),
        };
        let link = fixture.dir().join("link.sock");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let out = output(par_mux_at(&fixture, &link).arg("--stop"));
        assert!(out.status.success(), "relative {relative}: {out:?}");
        wait_until_true("the old process is gone", || {
            daemon.try_wait().expect("try_wait").is_some()
        });
        assert!(!fixture.socket().exists(), "the stop removed the socket");

        let _stop = StopOnDrop(&fixture);
        let out = output(
            par_mux_at(&fixture, &link)
                .arg("--state-dir")
                .arg(fixture.state_dir())
                .args(["--restart", "--no-attach", "--keep-alive"]),
        );
        assert!(out.status.success(), "relative {relative}: {out:?}");
        assert!(
            has_session(&fixture, "keep"),
            "relative {relative}: {out:?}"
        );
        assert_eq!(std::fs::read_link(&link).expect("still a link"), target);
        let through = MuxClient::connect(&link).and_then(|mut c| c.send_checked("list-sessions"));
        assert!(through.is_ok_and(|r| r.body.iter().any(|l| l.contains("keep"))));
    }
}

/// A command whose platform state directory lies under `home`.
fn at_home(fixture: &MuxFixture, home: &str) -> Command {
    let home = fixture.dir().join(home);
    let mut command = par_mux(fixture);
    command
        .env("HOME", &home)
        .env("XDG_STATE_HOME", home.join("state"));
    command
}

/// r2-new-code-01: a restart from a shell with another platform state
/// directory continues in the daemon's, and one from the same shell leaves
/// `state-dir` empty.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_from_another_environment_keeps_the_platform_directory() {
    let fixture = MuxFixture::new("env");
    let _stop = StopOnDrop(&fixture);
    let run = |home: &str, mode: &[&str]| {
        let out = output(
            at_home(&fixture, home)
                .args(mode)
                .args(["--no-attach", "--keep-alive"]),
        );
        assert!(out.status.success(), "{home} {mode:?}: {out:?}");
        out
    };
    let state_dir = || {
        ok(&mut connect(&fixture), "show-options")
            .into_iter()
            .find(|line| line.starts_with("state-dir="))
            .expect("a state-dir line")
    };
    run("a", &[]);
    ok(&mut connect(&fixture), "new-session -d -s keep");
    run("a", &["--restart"]);
    assert_eq!(state_dir(), "state-dir=");
    let out = run("b", &["--restart"]);
    assert!(has_session(&fixture, "keep"), "{out:?}");
    assert!(state_dir().contains("/a/"), "{}", state_dir());
}

/// r1-restart-01: a daemon that is slow to obey `kill-server` still gets its
/// successor.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_outwaits_a_daemon_that_is_slow_to_stop() {
    let fixture = MuxFixture::new("stall");
    let listener = std::os::unix::net::UnixListener::bind(fixture.socket()).expect("bind");
    let _stop = StopOnDrop(&fixture);
    let child = restart(&fixture)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    let (mut stream, _) = listener.accept().expect("accept");
    let mut line = String::new();
    BufReader::new(stream.try_clone().expect("clone"))
        .read_line(&mut line)
        .expect("read");
    assert_eq!(line, "kill-server\n");
    // The stall itself, past the 10 s a `--stop` allows.
    std::thread::sleep(Duration::from_secs(12));
    let _ = stream.write_all(b"%end 0 0 0\n");
    drop((stream, listener));
    let out = child.wait_with_output().expect("exits");
    assert!(out.status.success(), "{out:?}");
    wait_listening(fixture.socket());
}

/// The state base an unpinned daemon of this fixture uses.
fn default_state_base(fixture: &MuxFixture) -> PathBuf {
    match cfg!(target_os = "macos") {
        true => fixture.dir().join("Library/Application Support"),
        false => fixture.dir().join("xdg"),
    }
}

/// A plain `--foreground` start without a state directory, its stderr in `err`.
fn unpinned(fixture: &MuxFixture) -> DaemonGuard {
    let mut command = par_mux(fixture);
    command
        .args(["--foreground", "--keep-alive"])
        .env("XDG_STATE_HOME", fixture.dir().join("xdg"))
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(fixture.dir().join("err")).expect("err file"));
    spawn(command)
}

/// The record a restart of the fixture's socket holds while it runs.
fn restart_record(fixture: &MuxFixture, state_base: &std::path::Path) -> std::fs::File {
    let mut marker = fixture.socket().as_os_str().to_os_string();
    marker.push(".restarting");
    std::fs::write(&marker, state_base.to_str().expect("utf-8")).expect("write");
    let record = std::fs::File::open(&marker).expect("open");
    record.lock().expect("lock");
    record
}

fn listening(fixture: &MuxFixture) -> bool {
    std::os::unix::net::UnixStream::connect(fixture.socket()).is_ok()
}

fn wait_for_the_note(fixture: &MuxFixture) {
    wait_until_true("the plain start waits or serves", || {
        listening(fixture)
            || std::fs::read_to_string(fixture.dir().join("err"))
                .is_ok_and(|text| text.contains("in progress"))
    });
    assert!(!listening(fixture), "the plain start took the socket");
}

/// r1-restart-02: a plain start in the gap of a restart leaves the socket to
/// the restart's daemon.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_plain_start_waits_for_a_restart_in_another_directory() {
    let fixture = MuxFixture::new("gap");
    let record = restart_record(&fixture, &fixture.state_dir());
    let mut plain = unpinned(&fixture);
    wait_for_the_note(&fixture);
    let _successor = started(&fixture, &[]);
    ok(&mut connect(&fixture), "new-session -d -s keep");
    drop(record);
    wait_until_true("the plain start ends", || {
        plain.try_wait().expect("try_wait").is_some()
    });
    assert!(plain.try_wait().expect("try_wait").unwrap().success());
    assert!(has_session(&fixture, "keep"));
}

/// r1-restart-02: and serves once that restart gave up.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_plain_start_goes_on_when_the_restart_leaves_nothing_serving() {
    let fixture = MuxFixture::new("gave");
    let record = restart_record(&fixture, &fixture.state_dir());
    let _plain = unpinned(&fixture);
    wait_for_the_note(&fixture);
    drop(record);
    wait_listening(fixture.socket());
}

/// r1-restart-02: a launchd job a restart kickstarts is such a start, in the
/// restart's own directory, and must not wait for it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_plain_start_does_not_wait_for_a_restart_in_its_own_directory() {
    let fixture = MuxFixture::new("own");
    let _record = restart_record(&fixture, &default_state_base(&fixture));
    let _plain = unpinned(&fixture);
    wait_listening(fixture.socket());
}

/// A detached start of the fixture's daemon in `dir`.
fn detached_in(fixture: &MuxFixture, dir: &std::path::Path, mode: &[&str]) -> Output {
    output(
        par_mux(fixture)
            .arg("--state-dir")
            .arg(dir)
            .args(mode)
            .args(["--no-attach", "--keep-alive"]),
    )
}

/// r1-restart-08: a state directory with a control character is refused before
/// anything is created or stopped, and `--stop` still works.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_state_directory_with_a_control_character_is_refused() {
    let fixture = MuxFixture::new("ctrl");
    let _stop = StopOnDrop(&fixture);
    let bad = fixture.dir().join("new\nline");
    let out = detached_in(&fixture, &bad, &[]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("state-dir"),
        "{out:?}"
    );
    assert!(!bad.exists() && !fixture.socket().exists(), "{out:?}");

    let good = fixture.dir().join("with space \u{e9}");
    let out = detached_in(&fixture, &good, &[]);
    assert!(out.status.success(), "{out:?}");
    ok(&mut connect(&fixture), "new-session -d -s keep");
    let out = detached_in(&fixture, &bad, &["--restart"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(has_session(&fixture, "keep"), "{out:?}");
    let out = detached_in(&fixture, &good, &["--restart"]);
    assert!(out.status.success(), "{out:?}");
    wait_until_true("the tree is back", || has_session(&fixture, "keep"));
    let out = output(par_mux(&fixture).arg("--state-dir").arg(&bad).arg("--stop"));
    assert!(out.status.success(), "{out:?}");
}

/// A daemon whose panes find a stand-in `claude` that records its arguments
/// and runs until the `quit` file appears.
struct Agents {
    fixture: MuxFixture,
    daemon: Option<DaemonGuard>,
    shell: PathBuf,
}

/// The launch prompt of the first run, which no restore may submit again.
const PROMPT: &str = "LAUNCHPROMPT";

impl Agents {
    fn new(tag: &str) -> Self {
        let fixture = MuxFixture::new(tag);
        std::fs::create_dir(fixture.dir().join("bin")).unwrap();
        let agents = Agents {
            fixture,
            daemon: None,
            shell: PathBuf::from("/bin/sh"),
        };
        let script = format!(
            "#!/bin/bash\n{{ printf run; printf ' [%s]' \"$@\"; echo; }} >> {log}\necho READY\n\
             while [ ! -e {quit} ]; do sleep 0.05; done\n",
            log = agents.path("argv").display(),
            quit = agents.path("quit").display(),
        );
        agents.script("claude", &script);
        agents
    }

    fn path(&self, name: &str) -> PathBuf {
        self.fixture.dir().join(name)
    }

    fn script(&self, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.path("bin").join(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn start(&mut self) {
        std::fs::write(self.path("argv"), "").unwrap();
        // Not the caller's PATH: with the stand-in gone it would find an
        // installed agent.
        let path = format!("{}:/usr/bin:/bin", self.path("bin").display());
        let mut command = foreground(&self.fixture, &[]);
        command.env("SHELL", &self.shell).env("PATH", path);
        self.daemon = Some(spawn(command));
        wait_listening(self.fixture.socket());
    }

    fn stop(&mut self) {
        let out = output(par_mux(&self.fixture).arg("--stop"));
        assert!(out.status.success(), "{out:?}");
        let _ = self.daemon.take().expect("a daemon runs").wait();
    }

    fn restart(&mut self) {
        self.stop();
        self.start();
    }

    fn cmd(&self, line: &str) -> Vec<String> {
        ok(&mut connect(&self.fixture), line)
    }

    fn argv(&self) -> String {
        std::fs::read_to_string(self.path("argv")).unwrap_or_default()
    }

    /// The arguments of the next agent run.
    fn ran(&self) -> String {
        wait_until_true("the agent ran", || self.argv().ends_with('\n'));
        self.argv()
    }

    fn screen(&self) -> String {
        self.cmd("capture-pane -p -t %0").join("\n")
    }

    /// Launch `claude` with a prompt in `%0` and let its hook claim it.
    fn launch(&mut self, flags: &str) {
        self.start();
        self.cmd(&format!(
            "new-session -s s {flags} -- claude --model opus {PROMPT}"
        ));
        assert!(self.ran().contains(PROMPT));
        self.claim("SID", 1);
    }

    fn report(&self, method: &str, extra: &str, seq: u64) {
        let reply = report_line(
            self.fixture.socket(),
            &format!(
                r#"{{"id":1,"method":"{method}","params":{{"pane_id":"%0","agent":"claude","seq":{seq},"source":"t"{extra}}}}}"#
            ),
        );
        assert!(reply.contains(r#""result":"ok""#), "{reply}");
    }

    fn claim(&self, sid: &str, seq: u64) {
        self.report(
            "pane.report_agent_session",
            &format!(r#","agent_session_id":"{sid}""#),
            seq,
        );
    }

    /// A save taken from now on has landed.
    fn saved(&self, mark: &str) {
        self.cmd(&format!("rename-window -t @0 {mark}"));
        wait_until_true("the save landed", || state_holds(&self.fixture, mark));
    }

    /// The running agent ends and the pane stays on a shell.
    fn quit(&self) {
        std::fs::write(self.path("quit"), "").unwrap();
        wait_until_true("the agent ended", || self.screen().contains("agent exited"));
        std::fs::remove_file(self.path("quit")).unwrap();
    }

    /// `%0` came back as a shell and no agent was started.
    fn assert_shell(&self, what: &str) {
        let out = self.path("shell");
        let _ = std::fs::remove_file(&out);
        let mut client = connect(&self.fixture);
        type_line(&mut client, "%0", &format!("echo up > {}", out.display()));
        wait_until_true("a shell or an agent", || {
            out.exists() || !self.argv().is_empty()
        });
        assert_eq!(self.argv(), "", "{what}: an agent was started");
    }
}

fn report_line(socket: &std::path::Path, json: &str) -> String {
    let mut stream = std::os::unix::net::UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(common::CEILING))
        .expect("timeout");
    writeln!(stream, "{json}").expect("write");
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).expect("reply");
    reply
}

/// r4-daemon-12: a login shell that refuses the POSIX fallback text does not
/// cost the pane its resume.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_shell_that_is_not_posix_does_not_run_the_resume_text() {
    let mut agents = Agents::new("fish");
    agents.shell = agents.script(
        "fish",
        "#!/bin/sh\n\
         if [ \"$1\" = -c ]; then\n\
           case \"$2\" in *'${'*) echo 'fish: ${ is not a valid variable' >&2; exit 127;; esac\n\
           exec /bin/sh -c \"$2\"\n\
         fi\n\
         echo IN-FISH\n\
         exec /bin/sh\n",
    );
    agents.launch("");
    agents.restart();
    assert!(
        agents.ran().contains("[--resume] [SID]"),
        "{}",
        agents.argv()
    );
    std::fs::write(agents.path("quit"), "").unwrap();
    wait_until_true("the pane lives on in the user's shell", || {
        agents.screen().contains("IN-FISH")
    });
    agents.stop();
}

/// r4-daemon-03: a resume whose agent never came up keeps the conversation
/// over further restarts.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_resume_that_could_not_run_is_retried_at_later_restarts() {
    let mut agents = Agents::new("missing");
    agents.launch("");
    agents.stop();
    let program = agents.path("bin").join("claude");
    let aside = agents.path("claude.off");
    std::fs::rename(&program, &aside).unwrap();
    for mark in ["missing1", "missing2"] {
        agents.start();
        wait_until_true("the resume failed", || {
            agents.screen().contains("agent resume failed")
        });
        agents.saved(mark);
        agents.stop();
    }
    std::fs::rename(&aside, &program).unwrap();
    agents.start();
    let argv = agents.ran();
    assert!(argv.contains("[--resume] [SID]"), "{argv}");
    assert!(!argv.contains(PROMPT), "{argv}");
    agents.stop();
}

/// r4-daemon-14: an agent that ran after a restart and then ended is neither
/// resumed nor launched again; `respawn-pane` still runs the pane's command.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_whose_resumed_agent_ended_comes_back_as_a_shell() {
    let mut agents = Agents::new("ended");
    agents.launch("");
    agents.restart();
    assert!(agents.ran().contains("[--resume] [SID]"));
    agents.saved("seen");
    agents.quit();
    for round in ["first", "second"] {
        agents.restart();
        agents.assert_shell(round);
    }
    agents.cmd("respawn-pane -k -t %0");
    assert!(agents.ran().contains(PROMPT));
    agents.stop();
}

/// The same when the agent's hook releases the claim.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_released_resumed_agent_is_not_launched_again() {
    let mut agents = Agents::new("released");
    agents.launch("");
    agents.restart();
    assert!(agents.ran().contains("[--resume] [SID]"));
    agents.report("pane.release_agent", "", 2);
    agents.quit();
    for round in ["first", "second"] {
        agents.restart();
        agents.assert_shell(round);
    }
    agents.stop();
}

/// A new conversation in the pane of an ended one is the one resumed, and a
/// shell again once it ends too.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_new_agent_in_a_resumed_pane_is_the_one_resumed() {
    let mut agents = Agents::new("newagent");
    agents.launch("");
    agents.restart();
    assert!(agents.ran().contains("[--resume] [SID]"));
    agents.saved("seen");
    agents.quit();
    std::fs::write(agents.path("argv"), "").unwrap();
    type_line(&mut connect(&agents.fixture), "%0", "claude");
    agents.ran();
    agents.claim("SID2", 5);
    for _ in 0..2 {
        agents.restart();
        let argv = agents.ran();
        assert!(argv.contains("[--resume] [SID2]"), "{argv}");
        agents.saved("seen2");
    }
    agents.stop();
}

/// The start-command choice still re-runs the command after the agent ended.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_start_command_pane_reruns_its_command_after_the_agent_ended() {
    let mut agents = Agents::new("startcmd");
    agents.launch("--restore start-command");
    for _ in 0..2 {
        agents.restart();
        assert!(agents.ran().contains(PROMPT));
    }
    agents.stop();
}

/// r4-attach-06: a transient window does not come back.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_transient_window_does_not_survive_a_restart() {
    let mut agents = Agents::new("transient");
    agents.start();
    agents.cmd("new-session -s s -n first -- sleep 300");
    agents.cmd("new-window -t s -n pop --transient -- sleep 300");
    agents.cmd("new-window -t s -n last -- sleep 300");
    agents.cmd("select-window -t last");
    // A second session whose only window is transient.
    agents.cmd("new-session -s only -n gone -- sleep 300");
    agents.cmd("new-window -t only -n pop2 --transient -- sleep 300");
    agents.cmd("kill-window -t gone");
    // A user's pane in a transient window keeps the window.
    agents.cmd("new-window -t s -n joined --transient -- sleep 300");
    agents.cmd("split-window -t joined -- sleep 300");
    agents.cmd("select-window -t last");
    agents.restart();
    let windows = agents.cmd("list-windows -a").join("\n");
    assert!(!windows.contains("pop"), "{windows}");
    assert!(windows.contains("joined"), "{windows}");
    let sessions = agents.cmd("list-sessions").join("\n");
    assert!(!sessions.contains("only"), "{sessions}");
    let shown = agents.cmd("list-windows -t s -F '#{window_name}:#{window_active}'");
    assert!(shown.contains(&"last:1".to_string()), "{shown:?}");
    agents.stop();
}

/// r5-daemon-09: a session report is on disk with no command after it, so a
/// daemon killed now still resumes the conversation.
#[test]
fn a_session_report_is_saved_without_a_later_command() {
    let fixture = MuxFixture::new("r5d9");
    let _daemon = started(&fixture, &[]);
    let mut client = connect(&fixture);
    // A save drops a claim whose agent is not running in the pane.
    let agent = fixture.dir().join("claude");
    std::os::unix::fs::symlink("/bin/sleep", &agent).expect("stand-in agent");
    ok(
        &mut client,
        &format!("new-session -d -s s -- exec {} 600", agent.display()),
    );
    wait_until_true("the new session is saved", || {
        state_holds(&fixture, "claude 600")
    });
    // The command line is saved before the shell has run the stand-in, and a
    // save made then drops the claim. `Y2xhdWRl` is `claude` in base64.
    wait_until_true("the stand-in runs in the pane", || {
        ok(&mut client, "pane-info -t %0")
            .iter()
            .any(|line| line.contains("cmd=Y2xhdWRl"))
    });
    let mut stream =
        std::os::unix::net::UnixStream::connect(fixture.socket()).expect("connect to report");
    writeln!(
        stream,
        r#"{{"id":"1","method":"pane.report_agent_session","params":{{"pane_id":"%0","source":"t","agent":"claude","seq":1,"agent_session_id":"r5d9-session","session_start_source":"startup"}}}}"#
    )
    .expect("report");
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).expect("reply");
    assert!(reply.contains(r#""ok""#), "{reply}");
    let mut lastgood = fixture.state_path().into_os_string();
    lastgood.push(".lastgood");
    let lastgood = PathBuf::from(lastgood);
    wait_until_true(
        "the state file and the last-good copy hold the session",
        || {
            state_holds(&fixture, "r5d9-session")
                && std::fs::read_to_string(&lastgood).is_ok_and(|s| s.contains("r5d9-session"))
        },
    );
}

/// The daemon a restart leaves serving, after that restart asked the old one
/// for its state directory, stops like any other: its panes are killed and
/// its socket is removed.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_daemon_left_by_a_restart_that_asked_it_stops_cleanly() {
    let fixture = MuxFixture::new("asked");
    let _first = started(&fixture, &[]);
    let _stop = StopOnDrop(&fixture);
    ok(&mut connect(&fixture), "new-session -s work");
    let out = output(at_home(&fixture, "home").args(["--restart", "--no-attach", "--keep-alive"]));
    assert!(out.status.success(), "{out:?}");
    wait_until_true("the successor serves", || has_session(&fixture, "work"));
    // A pane slow to kill: the stop has to wait for it.
    let pid_file = fixture.dir().join("pid");
    let tmp = fixture.dir().join("pid.tmp");
    let trap = format!(
        "trap \"\" HUP; echo $$ > {} && mv {} {}",
        tmp.display(),
        tmp.display(),
        pid_file.display()
    );
    type_line(&mut connect(&fixture), "%0", &trap);
    wait_until_true("the pane ignores SIGHUP", || pid_file.exists());
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("pid file")
        .trim()
        .parse()
        .expect("a pid");
    let out = output(at_home(&fixture, "home").arg("--stop"));
    assert!(out.status.success(), "{out:?}\n{}", printed(&fixture));
    wait_until_true("the socket is removed", || !fixture.socket().exists());
    // SAFETY: signal 0 only asks whether the process is there.
    wait_until_true("the pane's process is gone", || unsafe {
        libc::kill(pid, 0) != 0
    });
}
