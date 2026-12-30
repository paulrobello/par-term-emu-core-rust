//! Round-3 campaign findings in the daemon lane, driven through the binary.

#![cfg(all(feature = "mux", unix))]

#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{
    sigterm_clean, wait_listening, wait_registered, wait_until_true, DaemonGuard, MuxFixture,
};
use par_mux::mux::MuxClient;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// A `par-mux` command on the fixture's socket with a hermetic config.
fn par_mux(fixture: &MuxFixture) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_par-mux"));
    command
        .arg("--socket")
        .arg(fixture.socket())
        .env("PAR_MUX_CONFIG", "/dev/null")
        .env("PAR_MUX_NO_APP_WRAPPER", "1")
        .env("PAR_MUX_NO_LAUNCHD", "1")
        .env("SHELL", "/bin/sh")
        .env_remove("PAR_MUX_ENV")
        .stdin(Stdio::null());
    command
}

fn foreground(fixture: &MuxFixture, extra: &[&str]) -> Command {
    let mut command = par_mux(fixture);
    command
        .arg("--state-dir")
        .arg(fixture.state_dir())
        .arg("--foreground")
        .args(extra)
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn spawn(mut command: Command) -> DaemonGuard {
    DaemonGuard::wrap(command.spawn().expect("daemon spawns"))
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

/// R3-008 and R3-052: a restored `--pane-endpoints` daemon answers a hook
/// report with no control client ever connecting, and does not spend the
/// stale-socket re-probe window on each of its own endpoints.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restored_pane_endpoint_answers_before_any_control_client() {
    const PANES: usize = 24;
    let fixture = MuxFixture::new("ep");
    let mut first = spawn(foreground(&fixture, &[]));
    wait_listening(fixture.socket());
    {
        let mut client = MuxClient::connect(fixture.socket()).expect("connect");
        ok(&mut client, "new-session -s ep -- sleep 300");
        for _ in 1..PANES {
            ok(&mut client, "new-window -t ep -- sleep 300");
        }
    }
    sigterm_clean(&mut first);

    // The same restore without endpoints: what this host takes to start now.
    let started = Instant::now();
    let mut second = spawn(foreground(&fixture, &[]));
    wait_registered(&fixture.state_dir(), fixture.socket());
    let plain = started.elapsed();
    sigterm_clean(&mut second);
    let started = Instant::now();
    let _third = spawn(foreground(&fixture, &["--pane-endpoints"]));
    wait_registered(&fixture.state_dir(), fixture.socket());
    let elapsed = started.elapsed();

    let name = fixture.socket().file_name().unwrap().to_string_lossy();
    let stem = name.strip_suffix(".sock").unwrap_or(&name);
    let endpoint = fixture
        .socket()
        .with_file_name(format!("{stem}.pane-%0.sock"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut stream = std::os::unix::net::UnixStream::connect(endpoint).expect("endpoint");
        writeln!(
            stream,
            r#"{{"id":1,"method":"pane.report_agent","params":{{"agent":"foo","seq":1,"state":"working","source":"t"}}}}"#
        )
        .expect("report");
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply).expect("reply");
        let _ = tx.send(reply);
    });
    let reply = rx
        .recv_timeout(common::CEILING)
        .expect("the endpoint answers with no control client");
    assert!(reply.contains("result"), "{reply}");
    // The probing sweep cost 150 ms per restored pane (3.6 s here).
    // timing: relative to the same restore without endpoints.
    assert!(
        elapsed < plain + Duration::from_millis(100 * PANES as u64),
        "startup took {elapsed:?}"
    );
}

/// R3-012: a `load-layout -f` that cannot start every pane beside the live
/// tree is refused, with the live panes untouched.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn load_layout_short_of_descriptors_keeps_the_live_panes() {
    const PANES: usize = 22;
    let fixture = MuxFixture::new("fd");
    let mut command = foreground(&fixture, &[]);
    // A hard cap, so the daemon's soft-limit raise cannot undo it.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 128,
                rlim_max: 128,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _daemon = spawn(command);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s fd -- sleep 300");
    for _ in 1..PANES {
        ok(&mut client, "new-window -t fd -- sleep 300");
    }
    ok(&mut client, "save-layout zz");
    let reply = client.send_checked("load-layout -f zz").expect("answered");
    let panes = ok(
        &mut client,
        "list-panes -a -F '#{pane_id} dead=#{pane_dead}'",
    );
    let live = panes.iter().filter(|l| l.ends_with("dead=0")).count();
    assert_eq!(
        live, PANES,
        "reply {:?} {:?}: {panes:?}",
        reply.ok, reply.body
    );
    if !reply.ok {
        assert!(
            reply.body.join(" ").contains("could not be started"),
            "{:?}",
            reply.body
        );
    }
}

/// R3-016: a relative `--state-dir` still names the same directory when
/// `--restart` runs from somewhere else.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_elsewhere_keeps_a_relative_state_dir() {
    let fixture = MuxFixture::new("rel");
    let (a, b) = (fixture.dir().join("a"), fixture.dir().join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let mut command = par_mux(&fixture);
    command
        .args(["--state-dir", "st", "--foreground", "--keep-alive"])
        .current_dir(&a)
        .env("PAR_MUX_DIE_WITH_PARENT", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut first = spawn(command);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s keepme");
    let options = ok(&mut client, "show-options").join("\n");
    let dir = options
        .lines()
        .find_map(|line| line.strip_prefix("state-dir="))
        .expect("state-dir");
    assert!(Path::new(dir).is_absolute(), "state-dir={dir}");
    drop(client);

    let _stop = StopOnDrop(&fixture);
    let restart = output(
        par_mux(&fixture)
            .args(["--restart", "--no-attach", "--keep-alive"])
            .current_dir(&b),
    );
    assert!(restart.status.success(), "{restart:?}");
    let _ = first.wait();
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    let sessions = ok(&mut client, "list-sessions").join("\n");
    assert!(sessions.contains("keepme"), "{sessions:?}: {restart:?}");
}

/// R3-021: an unusable `--state-dir` refuses the restart while the running
/// daemon is still up.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_into_an_unusable_state_dir_leaves_the_daemon_running() {
    let fixture = MuxFixture::new("bad");
    let _daemon = spawn(foreground(&fixture, &[]));
    wait_listening(fixture.socket());
    let file = fixture.dir().join("afile");
    std::fs::write(&file, "x").unwrap();
    let _stop = StopOnDrop(&fixture);
    let restart = output(par_mux(&fixture).arg("--state-dir").arg(&file).args([
        "--restart",
        "--no-attach",
        "--keep-alive",
    ]));
    assert!(!restart.status.success(), "{restart:?}");
    let stderr = String::from_utf8_lossy(&restart.stderr);
    assert!(stderr.contains("state directory"), "{stderr}");
    assert!(!stderr.contains("stopped the daemon"), "{stderr}");
    let mut client = MuxClient::connect(fixture.socket()).expect("the daemon survives");
    ok(&mut client, "version");
}

/// R3-100: no pane process outlives `--stop`, SIGHUP ignored or not.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn stop_kills_panes_that_ignore_sighup() {
    const PANES: usize = 8;
    let fixture = MuxFixture::new("hup");
    let _daemon = spawn(foreground(&fixture, &[]));
    wait_listening(fixture.socket());
    let pid_file = |i: usize| fixture.dir().join(format!("pid{i}"));
    {
        let mut client = MuxClient::connect(fixture.socket()).expect("connect");
        for i in 0..PANES {
            let verb = if i == 0 {
                "new-session -s hup"
            } else {
                "new-window -t hup"
            };
            // Both shapes: the program as the pane's own child, and below a
            // shell that stays (which `sh` does on its own is a platform's).
            let (before, after) = if i % 2 == 0 {
                ("exec", "")
            } else {
                ("", "; true")
            };
            ok(
                &mut client,
                &format!(
                    "{verb} -- {before} sh -c 'trap \"\" HUP; echo $$ > {}; exec sleep 120'{after}",
                    pid_file(i).display()
                ),
            );
        }
    }
    let mut pids = Vec::new();
    for i in 0..PANES {
        wait_until_true("the pane wrote its pid", || {
            let pid = std::fs::read_to_string(pid_file(i))
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok());
            pids.extend(pid);
            pid.is_some()
        });
    }
    let stop = output(par_mux(&fixture).arg("--stop"));
    assert!(stop.status.success(), "{stop:?}");
    // The daemon is gone once its socket is; only init's reaping remains.
    let alive = |pid: i32| unsafe { libc::kill(pid, 0) == 0 };
    let deadline = Instant::now() + common::CEILING;
    while pids.iter().any(|&pid| alive(pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let survivors: Vec<i32> = pids.iter().copied().filter(|&pid| alive(pid)).collect();
    for &pid in &survivors {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(survivors.is_empty(), "alive after --stop: {survivors:?}");
}

/// R3-100: `kill-pane` reaches a SIGHUP-ignoring program below a pane shell.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn kill_pane_kills_a_program_below_the_pane_shell() {
    let fixture = MuxFixture::new("kp");
    let _daemon = spawn(foreground(&fixture, &["--keep-alive"]));
    wait_listening(fixture.socket());
    let pid_file = fixture.dir().join("pid");
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s kp");
    ok(
        &mut client,
        &format!(
            "split-window -t %0 -- sh -c 'trap \"\" HUP; echo $$ > {}; exec sleep 120'; true",
            pid_file.display()
        ),
    );
    let mut pid = None;
    wait_until_true("the program wrote its pid", || {
        pid = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        pid.is_some()
    });
    let pid = pid.expect("waited for it");
    ok(&mut client, "kill-pane -t %1");
    let alive = || unsafe { libc::kill(pid, 0) == 0 };
    let deadline = Instant::now() + common::CEILING;
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let survived = alive();
    if survived {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(!survived, "alive after kill-pane: {pid}");
}
/// R3-066: a failing state save is visible in `status`, and clears once a
/// save succeeds again.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn status_names_a_failing_state_save() {
    let fixture = MuxFixture::new("sv");
    let mut tmp = fixture.state_path().into_os_string();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::create_dir_all(tmp.join("x")).unwrap();
    let _daemon = spawn(foreground(&fixture, &[]));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s sv");
    let status = || {
        let out = output(par_mux(&fixture).arg("status"));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    wait_until_true("status names the failed save", || {
        status().contains("last state save failed: ")
    });
    std::fs::remove_dir_all(&tmp).unwrap();
    ok(&mut client, "rename-session -t sv sv2");
    wait_until_true("a good save clears it", || {
        !status().contains("save failed")
    });
}

/// R3-107: a daemon that does not answer has an unknown pane count, not 0.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn status_of_a_stopped_daemon_shows_an_unknown_pane_count() {
    let fixture = MuxFixture::new("st");
    let daemon = spawn(foreground(&fixture, &["--keep-alive"]));
    wait_listening(fixture.socket());
    unsafe { libc::kill(daemon.id() as i32, libc::SIGSTOP) };
    let out = output(par_mux(&fixture).arg("status"));
    unsafe { libc::kill(daemon.id() as i32, libc::SIGCONT) };
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("panes: ?"), "{text}");
}

/// R3-IMP-03: the daemon says so when it gives up on a pane whose program
/// still runs. Linux only: a macOS PTY reports no end of output while the
/// program lives.
#[cfg(target_os = "linux")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_removed_with_its_program_running_is_logged() {
    let fixture = MuxFixture::new("nohup");
    let log = fixture.dir().join("daemon.log");
    let mut command = foreground(&fixture, &[]);
    command.stderr(std::fs::File::create(&log).unwrap());
    let _daemon = spawn(command);
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s q -- sleep 300");
    ok(
        &mut client,
        "split-window -t %0 -- exec sleep 4141 </dev/null >/dev/null 2>&1",
    );
    wait_until_true("the log names the running program", || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("%1 closed its terminal while its program")
    });
}

/// R3-IMP-07: a failed write of the one-shot outputs exits 2.
#[test]
fn one_shot_outputs_report_a_failed_write() {
    let fixture = MuxFixture::new("wr");
    let _daemon = spawn(foreground(&fixture, &["--keep-alive"]));
    wait_listening(fixture.socket());
    wait_registered(&fixture.state_dir(), fixture.socket());
    for args in [&["--list-servers"][..], &["--help"], &["--version"]] {
        let sink = std::fs::File::create(fixture.dir().join("sink")).unwrap();
        let mut command = par_mux(&fixture);
        command
            .arg("--state-dir")
            .arg(fixture.state_dir())
            .args(args)
            .stdout(sink)
            .stderr(Stdio::piped());
        // A zero file-size limit makes every write fail with EFBIG.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                let limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let out = output(&mut command);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("write error"), "{args:?}: {stderr}");
    }
}

/// R3-114: `--restart` run in one of the daemon's own panes brings the daemon
/// back with its tree. Typed at a shell, the pane keeps its start command; as
/// the pane's command, it comes back as a shell so the restart does not repeat.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_restart_from_inside_a_pane_brings_the_daemon_back() {
    // (tag, split-window suffix, pane typed into, --pane-endpoints, state dir)
    for (tag, split, typed_into, endpoints, state) in [
        ("rt", "", Some("%0"), false, None),
        ("rk", " -- exec sh -i", Some("%1"), true, Some("state")),
        ("rc", "", None, false, Some("state")),
        ("rn", "", None, false, Some("fresh")),
    ] {
        let fixture = MuxFixture::new(tag);
        let extra: &[&str] = match endpoints {
            true => &["--keep-alive", "--pane-endpoints"],
            false => &["--keep-alive"],
        };
        let mut command = foreground(&fixture, extra);
        command.env("HOME", fixture.dir());
        let mut first = spawn(command);
        wait_listening(fixture.socket());
        let out = fixture.dir().join("out");
        // "state" is the daemon's own directory, "fresh" an empty one.
        let flag = state.map_or(String::new(), |dir| {
            format!("--state-dir {}", fixture.dir().join(dir).display())
        });
        let restart = format!(
            "PAR_MUX_CONFIG=/dev/null PAR_MUX_NO_APP_WRAPPER=1 PAR_MUX_NO_LAUNCHD=1 \
             {} --socket {} {flag} --restart --keep-alive > {} 2>&1",
            env!("CARGO_BIN_EXE_par-mux"),
            fixture.socket().display(),
            out.display()
        );
        let _stop = StopOnDrop(&fixture);
        {
            let mut client = MuxClient::connect(fixture.socket()).expect("connect");
            ok(&mut client, "new-session -s work");
            match typed_into {
                Some(pane) => {
                    ok(&mut client, &format!("split-window -t %0{split}"));
                    ok(
                        &mut client,
                        &format!("send-keys -t {pane} -l '{restart}' --enter"),
                    );
                }
                // The reply may be lost: the restart stops its sender.
                None => {
                    let _ = client.send_checked(&format!("split-window -t %0 -- {restart}"));
                }
            }
        }
        wait_until_true("the old daemon stops", || {
            first.try_wait().expect("try_wait").is_some()
        });
        let printed = || std::fs::read_to_string(&out).unwrap_or_default();
        wait_until_true("a fresh daemon answers", || {
            MuxClient::connect(fixture.socket())
                .and_then(|mut c| Ok(c.send_checked("list-sessions")?.body))
                .is_ok_and(|body| state == Some("fresh") || body.iter().any(|l| l.contains("work")))
        });
        if state == Some("fresh") {
            let stop = output(par_mux(&fixture).arg("--stop"));
            assert!(stop.status.success(), "{stop:?} {}", printed());
            continue;
        }
        let mut client = MuxClient::connect(fixture.socket()).expect("connect");
        assert_eq!(ok(&mut client, "list-panes").len(), 2, "{}", printed());
        let daemon = ok(&mut client, "version");
        // The restored panes are shells, and running one leaves the daemon be.
        for pane in ["%0", "%1"] {
            let mark = fixture.dir().join(&pane[1..]);
            ok(
                &mut client,
                &format!(
                    "send-keys -t {pane} -l 'echo ok > {}' --enter",
                    mark.display()
                ),
            );
            wait_until_true("the restored pane is a shell", || mark.exists());
        }
        assert_eq!(ok(&mut client, "version"), daemon, "{}", printed());
        drop(client);
        let stop = output(par_mux(&fixture).arg("--stop"));
        assert!(stop.status.success(), "{stop:?}");
        assert!(MuxClient::connect(fixture.socket()).is_err());
        let saved = std::fs::read_to_string(fixture.state_path()).expect("state");
        assert!(!saved.contains("--restart"), "{saved}");
        assert_eq!(saved.contains("exec sh -i"), !split.is_empty(), "{saved}");
    }
}

/// R3-114: `--restart --foreground` would serve from the pane its own stop
/// ends, so it is refused there and the daemon stays up. A pane of another
/// daemon is not refused.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_foreground_restart_from_inside_a_pane_is_refused() {
    let fixture = MuxFixture::new("rf");
    let mut command = foreground(&fixture, &["--keep-alive"]);
    command.env("HOME", fixture.dir());
    let mut first = spawn(command);
    wait_listening(fixture.socket());
    let _stop = StopOnDrop(&fixture);
    let out = fixture.dir().join("out");
    let restart = format!(
        "PAR_MUX_CONFIG=/dev/null PAR_MUX_NO_APP_WRAPPER=1 PAR_MUX_NO_LAUNCHD=1 \
         {} --socket {} --restart --foreground --keep-alive > {} 2>&1",
        env!("CARGO_BIN_EXE_par-mux"),
        fixture.socket().display(),
        out.display()
    );
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    ok(&mut client, "new-session -s work");
    ok(
        &mut client,
        &format!("send-keys -t %0 -l '{restart}' --enter"),
    );
    let printed = || std::fs::read_to_string(&out).unwrap_or_default();
    wait_until_true("the restart is refused or the daemon stops", || {
        printed().contains("not restarting") || first.try_wait().expect("try_wait").is_some()
    });
    assert!(
        first.try_wait().expect("try_wait").is_none(),
        "{}",
        printed()
    );
    assert!(printed().contains("--foreground"), "{}", printed());
    assert_eq!(ok(&mut client, "list-panes").len(), 1);
    drop(client);

    let mut command = foreground(&fixture, &["--restart", "--keep-alive"]);
    command
        .env("HOME", fixture.dir())
        .env("PAR_MUX_ENV", "1")
        .env("PAR_MUX_SOCKET", fixture.dir().join("other.sock"));
    let mut second = spawn(command);
    wait_until_true("the old daemon stops", || {
        first.try_wait().expect("try_wait").is_some()
    });
    wait_listening(fixture.socket());
    assert!(second.try_wait().expect("try_wait").is_none());
    let stop = output(par_mux(&fixture).arg("--stop"));
    assert!(stop.status.success(), "{stop:?}");
}

/// r2-embed-09: a program a pane starts does not inherit the daemon's own
/// signal choices as ignored, which a shell could never trap again.
#[cfg(target_os = "linux")]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_pane_command_does_not_inherit_ignored_signals() {
    let fixture = MuxFixture::new("sig");
    let _daemon = spawn(foreground(&fixture, &[]));
    wait_listening(fixture.socket());
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    let out = fixture.dir().join("status");
    ok(
        &mut client,
        &format!(
            "new-session -s sig -- 'cat /proc/self/status > {0}.tmp; mv {0}.tmp {0}; exec sleep 60'",
            out.display()
        ),
    );
    wait_until_true("the pane command reports", || out.is_file());
    let status = std::fs::read_to_string(&out).expect("status");
    let mask = status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .expect("SigIgn line");
    let mask = u64::from_str_radix(mask.trim(), 16).expect("hex mask");
    for signal in [libc::SIGUSR1, libc::SIGUSR2, libc::SIGTSTP] {
        assert_eq!(mask & (1 << (signal - 1)), 0, "{signal} ignored: {mask:x}");
    }
}
