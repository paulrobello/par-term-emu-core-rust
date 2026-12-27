//! Round-4 campaign findings in the tree lane, driven through the binary.

#![cfg(all(feature = "mux", unix))]

#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{wait_listening, wait_until_true, DaemonGuard, MuxFixture};
use par_mux::mux::MuxClient;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn daemon(fixture: &MuxFixture) -> DaemonGuard {
    let guard = DaemonGuard::wrap(
        Command::new(env!("CARGO_BIN_EXE_par-mux"))
            .arg("--socket")
            .arg(fixture.socket())
            .arg("--state-dir")
            .arg(fixture.state_dir())
            .args(["--foreground", "--keep-alive"])
            .env("PAR_MUX_CONFIG", "/dev/null")
            .env("PAR_MUX_NO_APP_WRAPPER", "1")
            .env("PAR_MUX_NO_LAUNCHD", "1")
            .env("PAR_MUX_DIE_WITH_PARENT", "1")
            .env("SHELL", "/bin/sh")
            .env_remove("PAR_MUX_ENV")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("daemon spawns"),
    );
    wait_listening(fixture.socket());
    guard
}

fn ok(client: &mut MuxClient, line: &str) -> Vec<String> {
    let reply = client.send_checked(line).expect("the daemon answers");
    assert!(reply.ok, "{line}: {:?}", reply.body);
    reply.body
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A pane script whose shell dies of SIGHUP and whose child ignores it. The
/// child writes its pid to `pid_file` once the trap holds.
fn stubborn_child(dir: &Path, i: usize) -> (PathBuf, PathBuf) {
    let script = dir.join(format!("pane{i}.sh"));
    let pid_file = dir.join(format!("pid{i}"));
    std::fs::write(
        &script,
        format!(
            "(trap '' HUP; exec sh -c 'echo $$ > {}; exec sleep 120'); true\n",
            pid_file.display()
        ),
    )
    .expect("script");
    (script, pid_file)
}

fn read_pid(pid_file: &Path) -> i32 {
    let mut pid = 0;
    wait_until_true("the pane's child wrote its pid", || {
        pid = std::fs::read_to_string(pid_file)
            .ok()
            .and_then(|text| text.strip_suffix('\n')?.parse().ok())
            .unwrap_or(0);
        pid > 0
    });
    pid
}

/// The pids still alive at the deadline, which are then killed.
fn survivors(pids: &[i32], wait: Duration) -> Vec<i32> {
    let deadline = Instant::now() + wait;
    while pids.iter().any(|&pid| alive(pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<i32> = pids.iter().copied().filter(|&pid| alive(pid)).collect();
    for &pid in &left {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    left
}

/// A pane running a SIGHUP-ignoring program per window of session `s`, beside
/// a first window that stays.
fn stubborn_windows(fixture: &MuxFixture, client: &mut MuxClient, count: usize) -> Vec<i32> {
    ok(client, "new-session -s s -- sleep 300");
    (1..=count)
        .map(|i| {
            let (script, pid_file) = stubborn_child(fixture.dir(), i);
            ok(
                client,
                &format!("new-window -t s -- sh {}", script.display()),
            );
            read_pid(&pid_file)
        })
        .collect()
}

/// m1-03: a kill that is still running when the daemon is told to stop ends
/// before the daemon does.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_right_after_a_kill_leaves_no_process() {
    const PANES: usize = 4;
    let fixture = MuxFixture::new("ks");
    let mut guard = daemon(&fixture);
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    let pids = stubborn_windows(&fixture, &mut client, PANES);
    let mut lines: String = (1..=PANES)
        .map(|i| format!("kill-pane -t %{i}\n"))
        .collect();
    lines.push_str("kill-server\n");
    let mut raw = UnixStream::connect(fixture.socket()).expect("connect");
    raw.write_all(lines.as_bytes()).expect("write");
    let mut replies = Vec::new();
    let _ = raw.read_to_end(&mut replies);
    wait_until_true("the daemon exited", || {
        guard.try_wait().expect("try_wait").is_some()
    });
    let left = survivors(&pids, Duration::from_secs(2));
    assert!(left.is_empty(), "alive after the daemon exited: {left:?}");
}

/// m1-04: `load-layout -f` ends the replaced panes' programs as `kill-pane`
/// does.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn load_layout_kills_the_replaced_panes_programs() {
    let fixture = MuxFixture::new("ll");
    let _guard = daemon(&fixture);
    let mut client = MuxClient::connect(fixture.socket()).expect("connect");
    let pids = stubborn_windows(&fixture, &mut client, 2);
    ok(&mut client, "save-layout l");
    ok(&mut client, "load-layout -f l");
    let left = survivors(&pids, Duration::from_secs(5));
    assert!(left.is_empty(), "alive after load-layout -f: {left:?}");
}
