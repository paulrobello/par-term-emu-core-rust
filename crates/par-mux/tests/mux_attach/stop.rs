//! SIGTSTP leaves the terminal as a detach does and stops the client; a
//! continue sets it up again and repaints. A client with no job-control
//! shell above it keeps the kernel's rule and goes on running.

use super::client::host_terminal;
use super::*;

/// The daemon's pane reporting a host is left with while the client runs.
const MODES: &str = r"printf '\033[>5u\033[?1000h\033[?2004h'; echo MODES''ON";

/// The client as a job of a job-control shell. A typed line moves the shell
/// on from one step to the next; `bg`, `fg` and `wait` are typed as such.
const SHELL_JOB: &str = r#"set -m
$WRAP /bin/sh -c 'echo $$ >"$0"; exec "$@"' "$0" "$@"
echo STOPPED''JOB
while read -r step; do eval "$step"; echo STEP''DONE; done"#;

fn signal(pid: u32, signal: libc::c_int) {
    // SAFETY: signals a process this test started.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, signal) }, 0);
}

/// The process's `ps` state letters; empty once it is gone.
fn state(pid: u32) -> String {
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn wait_state(pid: u32, what: &str, is: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + common::CEILING;
    while !is(&state(pid)) {
        assert!(Instant::now() < deadline, "{what}: state {:?}", state(pid));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A client started under a shell, killed with it.
struct Job {
    host: AttachHost,
    pid: u32,
    /// While held, the host takes no more output.
    reading: std::sync::Arc<std::sync::Mutex<()>>,
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the client this job started; gone already is fine.
        unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) };
        let _ = self.host.killer.kill();
    }
}

/// A wrapper script between the shell and the client, in the client's group.
const WRAPPER: &str = "#!/bin/sh\n\"$@\"\n:\n";

fn spawn_job(fixture: &MuxFixture, extra: &[&str], mode: &str, config: &str) -> Job {
    spawn_job_under(fixture, extra, mode, config, None)
}

fn spawn_job_under(
    fixture: &MuxFixture,
    extra: &[&str],
    mode: &str,
    config: &str,
    wrapper: Option<&str>,
) -> Job {
    spawn_script(fixture, SHELL_JOB, extra, mode, config, wrapper)
}

fn spawn_script(
    fixture: &MuxFixture,
    script: &str,
    extra: &[&str],
    mode: &str,
    config: &str,
    wrapper_script: Option<&str>,
) -> Job {
    std::fs::write(fixture.client_config_path(), config).expect("write client config");
    let pid_file = fixture.client_config_path().with_extension("pid");
    let _ = std::fs::remove_file(&pid_file);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    // dash takes the terminal back from a stopped job in a script; the bash
    // 3.2 that macOS ships does not.
    let mut cmd = CommandBuilder::new("/bin/dash");
    cmd.args(["-c", script]);
    cmd.arg(&pid_file);
    cmd.arg(env!("CARGO_BIN_EXE_par-mux"));
    cmd.args(["attach", "--socket"]);
    cmd.arg(fixture.socket());
    cmd.args(["--mode", mode]);
    cmd.args(extra);
    cmd.env("PAR_MUX_CONFIG", fixture.client_config_path());
    let wrapper = fixture.client_config_path().with_extension("wrap");
    if let Some(body) = wrapper_script {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(&wrapper, body).expect("write wrapper");
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        cmd.env("WRAP", &wrapper);
    } else {
        cmd.env("WRAP", "");
    }
    let child = pair.slave.spawn_command(cmd).expect("spawn the shell");
    let killer = child.clone_killer();
    let writer = std::sync::Arc::new(std::sync::Mutex::new(
        pair.master.take_writer().expect("master writer"),
    ));
    let mut from_child = pair.master.try_clone_reader().expect("reader");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let reading = std::sync::Arc::new(std::sync::Mutex::new(()));
    let gate = reading.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = from_child.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
            drop(gate.lock());
        }
    });
    let deadline = Instant::now() + common::CEILING;
    let pid = loop {
        let read = std::fs::read_to_string(&pid_file).unwrap_or_default();
        if let Ok(pid) = read.trim().parse() {
            break pid;
        }
        assert!(Instant::now() < deadline, "no client pid");
        std::thread::sleep(Duration::from_millis(10));
    };
    let host = AttachHost {
        child,
        killer,
        to_child: SharedWriter(writer),
        output_rx: rx,
        master: pair.master,
    };
    Job { host, pid, reading }
}

fn background_script() -> String {
    let script = SHELL_JOB.replace("\"$@\"\necho STOPPED''JOB", "\"$@\" &");
    assert_ne!(script, SHELL_JOB);
    script
}

/// The client as `attach &` of that shell.
fn spawn_background_job(fixture: &MuxFixture, extra: &[&str], mode: &str) -> Job {
    let script = background_script();
    spawn_script(fixture, &script, extra, mode, DEFAULT_CLIENT_CONFIG, None)
}

fn cooked(host: &AttachHost) -> bool {
    let termios = host.master.get_termios().expect("termios");
    termios.local_flags.bits() & libc::ICANON != 0
}

fn drain(host: &AttachHost, seen: &mut Vec<u8>) {
    while let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(200)) {
        seen.extend(bytes);
    }
}

fn read_until(host: &AttachHost, seen: &mut Vec<u8>, what: &str, is: impl Fn(&[u8]) -> bool) {
    let deadline = Instant::now() + common::CEILING;
    while !is(seen) {
        assert!(
            Instant::now() < deadline,
            "{what}: {:?}",
            String::from_utf8_lossy(seen)
        );
        if let Ok(bytes) = host.output_rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
}

/// The status row names the session once the client has drawn. Render mode
/// writes it cell by cell, so this reads the screen.
fn wait_drawn(host: &AttachHost, seen: &mut Vec<u8>) {
    read_until(host, seen, "nothing drawn", |bytes| {
        host_terminal(bytes).content().contains("att")
    });
}

/// Have a drawn client's pane turn modes on.
fn turn_modes_on(
    host: &AttachHost,
    seen: &mut Vec<u8>,
    client: &mut par_mux::mux::MuxClient,
    pane: &str,
) {
    wait_drawn(host, seen);
    client
        .send(&format!("send-keys -t {pane} -l \"{MODES}\""))
        .expect("send-keys");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("Enter");
    // The prompt after the marker too: pane output still on its way reaches
    // the host after a later stop.
    read_until(host, seen, "the pane's modes and prompt", |bytes| {
        // Without the status row, whose session name has a `$` of its own.
        let screen = host_terminal(bytes).content();
        screen
            .lines()
            .take(23)
            .collect::<Vec<_>>()
            .join("\n")
            .rsplit_once("MODESON")
            .is_some_and(|(_, after)| after.contains('$'))
    });
}

fn mouse_on(term: &par_term_emu_core::terminal::Terminal) -> bool {
    term.mouse_mode() != par_term_emu_core::terminal::Terminal::new(1, 1).mouse_mode()
}

/// Stop the job and check what the shell gets.
fn stop(job: &Job, seen: &mut Vec<u8>) {
    stop_by(job, seen, libc::SIGTSTP);
}

fn stop_by(job: &Job, seen: &mut Vec<u8>, stopping: libc::c_int) {
    signal(job.pid, stopping);
    read_until(&job.host, seen, "the shell did not get the job back", |b| {
        String::from_utf8_lossy(b).contains("STOPPEDJOB")
    });
    drain(&job.host, seen);
    let term = host_terminal(seen);
    assert_eq!(term.keyboard_flags(), 0, "keyboard reporting is off");
    assert!(!term.bracketed_paste());
    assert!(!mouse_on(&term));
    assert!(!term.is_alt_screen_active());
    assert!(cooked(&job.host), "the terminal is in cooked mode");
}

/// Type a step to the shell.
fn step(job: &mut Job, line: &str) {
    job.host
        .to_child
        .write_all(format!("{line}\r").as_bytes())
        .expect("type");
}

fn input_reaches(
    host: &mut AttachHost,
    client: &mut par_mux::mux::MuxClient,
    pane: &str,
    marker: &str,
) {
    let (head, tail) = marker.split_at(2);
    host.to_child
        .write_all(format!("echo {head}''{tail}\r").as_bytes())
        .expect("type");
    let deadline = Instant::now() + common::CEILING;
    while !client
        .send(&format!("capture-pane -t {pane} -p"))
        .expect("capture")
        .concat()
        .contains(marker)
    {
        assert!(
            Instant::now() < deadline,
            "input does not reach the pane: {:?}",
            client.send(&format!("capture-pane -t {pane} -p"))
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `fg`, and check that the screen and the status row are drawn again and
/// that input reaches the pane.
fn resume(
    job: &mut Job,
    seen: &mut Vec<u8>,
    client: &mut par_mux::mux::MuxClient,
    pane: &str,
    marker: &str,
) {
    // What the shell printed meanwhile.
    seen.extend_from_slice(b"\x1b[2J\x1b[Hshell output");
    let from = seen.len();
    step(job, "fg");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let after = plain_text(&seen[from..]);
        let screen = host_terminal(seen).content();
        if after.contains("MODESON") && screen.contains("att") && !cooked(&job.host) {
            break;
        }
        assert!(Instant::now() < deadline, "no repaint: {after:?}");
        if let Ok(bytes) = job.host.output_rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
    drain(&job.host, seen);
    assert!(!host_terminal(seen).content().contains("shell output"));
    input_reaches(&mut job.host, client, pane, marker);
}

/// Stop with each signal in turn, and `fg` after both.
fn stops_and_resumes(tag: &str, mode: &str, [first, second]: [libc::c_int; 2]) {
    let (fixture, _daemon, mut client) = fixture_with_session(tag);
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job(&fixture, &["-t", &pane], mode, DEFAULT_CLIENT_CONFIG);
    let mut seen = Vec::new();
    turn_modes_on(&job.host, &mut seen, &mut client, &pane);
    // Twice: the handler stays, and so does what it restores.
    for marker in ["AFTERONE", "AFTERTWO"] {
        seen.clear();
        // The shell loop prints the marker only once per stop from here on.
        if marker == "AFTERONE" {
            stop_by(&job, &mut seen, first);
        } else {
            signal(job.pid, second);
            read_until(&job.host, &mut seen, "no second stop", |b| {
                String::from_utf8_lossy(b).contains("STEPDONE")
            });
            drain(&job.host, &mut seen);
            assert!(cooked(&job.host));
        }
        resume(&mut job, &mut seen, &mut client, &pane, marker);
        let term = host_terminal(&seen);
        assert!(term.bracketed_paste());
        assert!(mouse_on(&term));
        if mode == "render" {
            assert!(term.is_alt_screen_active());
        } else {
            assert_eq!(term.keyboard_flags(), 5, "the pane's keyboard reporting");
        }
    }
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn passthrough_stops_clean_and_repaints_on_fg() {
    stops_and_resumes("ptstop", "passthrough", [libc::SIGTSTP; 2]);
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn render_stops_clean_and_repaints_on_fg() {
    stops_and_resumes("rdstop", "render", [libc::SIGTSTP; 2]);
}

/// A wrapper that stops first leaves the client's next read or mode change
/// to raise these, ahead of or instead of its SIGTSTP.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_background_access_signal_stops_clean_and_repaints_on_fg() {
    let signals = [libc::SIGTTIN, libc::SIGTTOU];
    stops_and_resumes("ptttin", "passthrough", signals);
    stops_and_resumes("rdttin", "render", signals);
}

/// One Ctrl-Z can bring both signals: it is still one stop.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn both_stop_signals_together_stop_once() {
    let (fixture, _daemon, mut client) = fixture_with_session("bothstop");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job(
        &fixture,
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
    );
    let mut seen = Vec::new();
    turn_modes_on(&job.host, &mut seen, &mut client, &pane);
    signal(job.pid, libc::SIGTTIN);
    stop(&job, &mut seen);
    resume(&mut job, &mut seen, &mut client, &pane, "AFTERBOTH");
    input_reaches(&mut job.host, &mut client, &pane, "STILLHERE");
    assert!(!state(job.pid).starts_with('T'));
}

/// A client started in the background has no claim on the terminal: it stops
/// by the kernel's rule and sets nothing up until `fg`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_client_started_in_the_background_leaves_the_terminal_alone() {
    let (fixture, _daemon, mut client) = fixture_with_session("bgstart");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_background_job(&fixture, &["-t", &pane], "passthrough");
    let mut seen = Vec::new();
    wait_state(job.pid, "not stopped", |s| s.starts_with('T'));
    drain(&job.host, &mut seen);
    assert!(
        !seen.contains(&0x1b),
        "{:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(cooked(&job.host));
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "not set up", |_| !cooked(&job.host));
    input_reaches(&mut job.host, &mut client, &pane, "AFTERSTART");
}

/// `kill %1` of that client: a TERM and a continue end it, still in the
/// background.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_termination_ends_a_client_started_in_the_background() {
    for (tag, mode) in [("bgtermpt", "passthrough"), ("bgtermrd", "render")] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let mut job = spawn_background_job(&fixture, &["-t", &pane], mode);
        let mut seen = Vec::new();
        wait_state(job.pid, "not stopped", |s| s.starts_with('T'));
        signal(job.pid, libc::SIGTERM);
        signal(job.pid, libc::SIGCONT);
        wait_state(job.pid, mode, |s| s.is_empty() || s.starts_with('Z'));
        assert!(cooked(&job.host), "{mode}");
        step(&mut job, "wait %1; echo CODE=$?");
        read_until(&job.host, &mut seen, "exit code", |b| {
            String::from_utf8_lossy(b).contains("CODE=143")
        });
    }
}

/// The wrapper of a background job stops with its client, so that the shell
/// sees the job stopped and `fg` continues both.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_wrapped_client_started_in_the_background_stops_with_its_wrapper() {
    let (fixture, _daemon, mut client) = fixture_with_session("bgwrap");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_script(
        &fixture,
        &background_script(),
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
        Some(WRAPPER),
    );
    let mut seen = Vec::new();
    wait_state(job.pid, "not stopped", |s| s.starts_with('T'));
    // SAFETY: reads the group of the client this test started.
    let wrapper = unsafe { libc::getpgid(job.pid as libc::pid_t) } as u32;
    assert_ne!(wrapper, job.pid);
    wait_state(wrapper, "the wrapper", |s| s.starts_with('T'));
    drain(&job.host, &mut seen);
    assert!(cooked(&job.host));
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "not set up", |_| !cooked(&job.host));
    input_reaches(&mut job.host, &mut client, &pane, "AFTERBGWRAP");
}

/// A parent that ignores SIGTTOU lets the client set the modes from the
/// background; its first read still stops it.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_background_start_with_sigttou_ignored_stops_and_fg_sets_up() {
    let (fixture, _daemon, mut client) = fixture_with_session("bgnottou");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_script(
        &fixture,
        &background_script(),
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
        Some("#!/bin/sh\ntrap '' TTOU\nexec \"$@\"\n"),
    );
    let mut seen = Vec::new();
    wait_state(job.pid, "not stopped", |s| s.starts_with('T'));
    drain(&job.host, &mut seen);
    assert!(cooked(&job.host));
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "not set up", |_| !cooked(&job.host));
    input_reaches(&mut job.host, &mut client, &pane, "AFTERNOTTOU");
}

/// A background job whose shell is gone can never have the terminal: the
/// client ends instead of stopping or trying forever, and writes nothing.
/// The shell goes either before the client starts or while it is stopped,
/// with the hangup that brings ignored.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_orphaned_background_client_ends() {
    // A shell of its own starts the job and leaves once `$GATE` is there.
    let script = SHELL_JOB.replace(
        "$WRAP /bin/sh -c 'echo $$ >\"$0\"; exec \"$@\"' \"$0\" \"$@\"",
        r#"/bin/dash -c 'set -m; "$WRAP" /bin/sh -c "echo \$\$ >\"\$0\"; exec \"\$@\"" "$0" "$@" & until [ -e "$0.go" ]; do sleep 0.01; done' "$0" "$@""#,
    );
    assert_ne!(script, SHELL_JOB);
    for (tag, stopped_first, wrapper) in [
        (
            "bgorph",
            false,
            "#!/bin/sh\nwhile kill -0 $PPID 2>/dev/null; do sleep 0.01; done\nexec \"$@\"\n",
        ),
        ("bgorphed", true, "#!/bin/sh\ntrap '' HUP\nexec \"$@\"\n"),
    ] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let gate = fixture.client_config_path().with_extension("pid.go");
        if !stopped_first {
            std::fs::write(&gate, "").expect("gate");
        }
        let job = spawn_script(
            &fixture,
            &script,
            &["-t", &pane],
            "passthrough",
            DEFAULT_CLIENT_CONFIG,
            Some(wrapper),
        );
        if stopped_first {
            wait_state(job.pid, "not stopped", |s| s.starts_with('T'));
            std::fs::write(&gate, "").expect("gate");
        }
        wait_state(job.pid, tag, |s| s.is_empty() || s.starts_with('Z'));
        let mut seen = Vec::new();
        drain(&job.host, &mut seen);
        assert!(cooked(&job.host), "{tag}");
        assert!(
            !seen.contains(&0x1b),
            "{tag}: {:?}",
            String::from_utf8_lossy(&seen)
        );
    }
}

/// A client whose parent ignores these signals goes on ignoring them.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_ignored_background_access_signal_stays_ignored() {
    let (fixture, _daemon, mut client) = fixture_with_session("ttignored");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job_under(
        &fixture,
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
        Some("#!/bin/sh\ntrap '' TTIN TTOU\nexec \"$@\"\n"),
    );
    let mut seen = Vec::new();
    turn_modes_on(&job.host, &mut seen, &mut client, &pane);
    signal(job.pid, libc::SIGTTIN);
    signal(job.pid, libc::SIGTTOU);
    input_reaches(&mut job.host, &mut client, &pane, "STILLONE");
    input_reaches(&mut job.host, &mut client, &pane, "STILLTWO");
    assert!(!state(job.pid).starts_with('T'));
    assert!(!cooked(&job.host));
}

/// `bg` gives the client no terminal: it stops again without writing. A
/// resize meanwhile is applied on `fg`.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_background_continue_waits_and_fg_applies_a_resize() {
    for (tag, mode) in [("bgpt", "passthrough"), ("bgrd", "render")] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let mut job = spawn_job(&fixture, &["-t", &pane], mode, DEFAULT_CLIENT_CONFIG);
        let mut seen = Vec::new();
        turn_modes_on(&job.host, &mut seen, &mut client, &pane);
        let size = |client: &mut par_mux::mux::MuxClient| {
            let info = client
                .send(&format!("pane-info -t {pane}"))
                .expect("pane-info")
                .concat();
            let dims = info.split_whitespace().nth(2).expect("dims").to_owned();
            let (cols, rows) = dims.split_once('x').expect("WxH");
            (
                cols.parse::<u16>().expect("cols"),
                rows.parse::<u16>().expect("rows"),
            )
        };
        let before = size(&mut client);
        stop(&job, &mut seen);
        let from = seen.len();
        step(&mut job, "bg");
        read_until(&job.host, &mut seen, "bg", |b| {
            String::from_utf8_lossy(&b[from..]).contains("STEPDONE")
        });
        wait_state(job.pid, "stopped again", |s| s.starts_with('T'));
        drain(&job.host, &mut seen);
        assert!(
            !seen[from..].contains(&0x1b),
            "{mode}: {:?}",
            String::from_utf8_lossy(&seen[from..])
        );
        assert!(cooked(&job.host), "{mode}");
        job.host
            .master
            .resize(PtySize {
                rows: 30,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("resize");
        step(&mut job, "fg");
        let deadline = Instant::now() + common::CEILING;
        while size(&mut client) != (before.0 + 20, before.1 + 6) || cooked(&job.host) {
            assert!(
                Instant::now() < deadline,
                "{mode}: {before:?} then {:?}",
                size(&mut client)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        input_reaches(&mut job.host, &mut client, &pane, "AFTERBG");
    }
}

/// The stop waits for a reply the daemon owes, and then happens.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_stop_while_a_reply_is_pending_still_stops() {
    let (fixture, daemon, mut client) = fixture_with_session("stopreply");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job(
        &fixture,
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
    );
    let mut seen = Vec::new();
    turn_modes_on(&job.host, &mut seen, &mut client, &pane);
    signal(daemon.id(), libc::SIGSTOP);
    // The twice a second redraw asks the daemon nothing; a resize does. The
    // redraw stops while the client waits, so silence means it is waiting.
    job.host
        .master
        .resize(PtySize {
            rows: 30,
            cols: 100,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("resize");
    let deadline = Instant::now() + common::CEILING;
    while job
        .host
        .output_rx
        .recv_timeout(Duration::from_millis(1500))
        .is_ok()
    {
        assert!(Instant::now() < deadline, "the client never waited");
    }
    signal(job.pid, libc::SIGTSTP);
    signal(daemon.id(), libc::SIGCONT);
    read_until(&job.host, &mut seen, "no stop", |b| {
        String::from_utf8_lossy(b).contains("STOPPEDJOB")
    });
    drain(&job.host, &mut seen);
    assert!(cooked(&job.host));
    resume(&mut job, &mut seen, &mut client, &pane, "AFTERREPLY");
}

/// A TERM or HUP that arrives while stopped ends the client, which writes
/// nothing to a terminal that is no longer its own.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_termination_while_stopped_writes_nothing() {
    let picker = "[client]\nsidebar-on-launch = false\nsession-picker = true\n";
    let mut wrote = Vec::new();
    for (tag, mode, config, ending) in [
        (
            "stopterm",
            "passthrough",
            DEFAULT_CLIENT_CONFIG,
            libc::SIGTERM,
        ),
        ("stophup", "render", DEFAULT_CLIENT_CONFIG, libc::SIGHUP),
        ("stoppick", "passthrough", picker, libc::SIGTERM),
    ] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let picks = config == picker;
        if picks {
            common::send(&mut client, "new-session -s other").expect("second session");
        }
        let pane = session_first_pane(&mut client, "$0");
        let extra: &[&str] = if picks { &[] } else { &["-t", &pane] };
        let mut job = spawn_job(&fixture, extra, mode, config);
        let mut seen = Vec::new();
        if picks {
            read_until(&job.host, &mut seen, "the picker", |b| {
                String::from_utf8_lossy(b).contains("other")
            });
            drain(&job.host, &mut seen);
        } else {
            turn_modes_on(&job.host, &mut seen, &mut client, &pane);
        }
        stop(&job, &mut seen);
        let from = seen.len();
        signal(job.pid, ending);
        signal(job.pid, libc::SIGCONT);
        wait_state(job.pid, tag, |s| s.is_empty() || s.starts_with('Z'));
        drain(&job.host, &mut seen);
        if seen.len() != from {
            wrote.push(format!(
                "{tag}: {:?}",
                String::from_utf8_lossy(&seen[from..])
            ));
        }
        assert!(cooked(&job.host), "{tag}");
        step(&mut job, "wait %1; echo CODE=$?");
        let code = format!("CODE={}", 128 + ending);
        read_until(&job.host, &mut seen, tag, |b| {
            String::from_utf8_lossy(b).contains(&code)
        });
    }
    assert!(wrote.is_empty(), "{wrote:#?}");
}

/// The session picker gives the terminal back too, and draws again.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_session_picker_stops_clean_and_redraws() {
    picker_stops_and_redraws("pickstop", libc::SIGTSTP);
    picker_stops_and_redraws("pickttin", libc::SIGTTIN);
}

fn picker_stops_and_redraws(tag: &str, stopping: libc::c_int) {
    let (fixture, _daemon, mut client) = fixture_with_session(tag);
    common::send(&mut client, "new-session -s other").expect("second session");
    let config = "[client]\nsidebar-on-launch = false\nsession-picker = true\n";
    let mut job = spawn_job(&fixture, &[], "passthrough", config);
    let mut seen = Vec::new();
    read_until(&job.host, &mut seen, "the picker", |b| {
        String::from_utf8_lossy(b).contains("other")
    });
    drain(&job.host, &mut seen);
    stop_by(&job, &mut seen, stopping);
    assert!(host_terminal(&seen).cursor().visible);
    let from = seen.len();
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "the picker again", |b| {
        String::from_utf8_lossy(&b[from..]).contains("other")
    });
    assert!(!cooked(&job.host));
}

/// With no job-control shell above it (a terminal running the client), the
/// kernel would discard a SIGTSTP, and so does the client.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_orphaned_client_ignores_a_stop() {
    for (tag, mode, stopping) in [
        ("orphpt", "passthrough", libc::SIGTSTP),
        ("orphrd", "render", libc::SIGTSTP),
        ("orphin", "passthrough", libc::SIGTTIN),
        ("orphou", "render", libc::SIGTTOU),
    ] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let (mut host, _stderr) = spawn_attach_mode(&fixture, &["-t", &pane], mode);
        let mut seen = Vec::new();
        turn_modes_on(&host, &mut seen, &mut client, &pane);
        let pid = host.child.process_id().expect("pid");
        signal(pid, stopping);
        // Input typed after the signal, twice: the pump has been round.
        input_reaches(&mut host, &mut client, &pane, "STILLONE");
        input_reaches(&mut host, &mut client, &pane, "STILLTWO");
        drain(&host, &mut seen);
        assert!(!state(pid).starts_with('T'), "{mode}: stopped");
        assert!(!cooked(&host), "{mode}: raw mode stays");
        let term = host_terminal(&seen);
        assert!(term.bracketed_paste(), "{mode}");
        assert!(mouse_on(&term), "{mode}");
        host.killer.kill().ok();
    }
}

/// A client under a wrapper script shares the job's group: a stop of the job
/// stops it too.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_client_under_a_wrapper_script_stops_with_its_job() {
    let (fixture, _daemon, mut client) = fixture_with_session("wrapped");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job_under(
        &fixture,
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
        Some(WRAPPER),
    );
    let mut seen = Vec::new();
    turn_modes_on(&job.host, &mut seen, &mut client, &pane);
    // SAFETY: reads the group of the client this test started.
    let group = unsafe { libc::getpgid(job.pid as libc::pid_t) };
    assert_eq!(unsafe { libc::kill(-group, libc::SIGTSTP) }, 0);
    read_until(&job.host, &mut seen, "no stop", |b| {
        String::from_utf8_lossy(b).contains("STOPPEDJOB")
    });
    // The wrapper stops first: the client is still handing the terminal back.
    wait_state(job.pid, "the client", |s| s.starts_with('T'));
    drain(&job.host, &mut seen);
    assert!(cooked(&job.host));
    resume(&mut job, &mut seen, &mut client, &pane, "AFTERWRAP");
}

/// An ignored stop leaves the host's images where they are.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn an_orphaned_render_client_keeps_its_images_on_a_stop() {
    let (fixture, _daemon, mut client) = fixture_with_session("orphimg");
    let pane = session_first_pane(&mut client, "$0");
    let script = kitty_image_script(fixture.client_config_path().parent().expect("dir"));
    let (mut host, _stderr) = spawn_attach_host(
        &fixture,
        &["-t", &pane],
        "render",
        KITTY_CLIENT_CONFIG,
        &[],
        true,
        None,
    );
    let mut seen = cat_into_pane(
        &mut client,
        &host,
        &pane,
        &script,
        b"\x1b_Ga=p",
        "the image",
    );
    // The image's reply sits on the shell's input line.
    host.to_child.write_all(b"\r").expect("clear the line");
    drain(&host, &mut seen);
    let from = seen.len();
    signal(host.child.process_id().expect("pid"), libc::SIGTSTP);
    input_reaches(&mut host, &mut client, &pane, "IMGONE");
    input_reaches(&mut host, &mut client, &pane, "IMGTWO");
    drain(&host, &mut seen);
    let after = String::from_utf8_lossy(&seen[from..]).into_owned();
    assert!(!after.contains("\x1b_Ga=d"), "{after:?}");
    host.killer.kill().ok();
}

/// SIGSTOP cannot be caught, so the client hands nothing back. The shell's
/// own `stty` then stands for bash, which restores its modes. `back` is what
/// the shell prints once it has the job back: the first stop ends the job's
/// line, a later one ends an `fg` step.
fn stop_uncaught(job: &mut Job, seen: &mut Vec<u8>, back: &str) {
    signal(job.pid, libc::SIGSTOP);
    read_until(&job.host, seen, "the shell did not get the job back", |b| {
        String::from_utf8_lossy(b).contains(back)
    });
    // The terminal is still raw, where Enter is not a newline.
    let from = seen.len();
    job.host.to_child.write_all(b"stty sane\n").expect("type");
    read_until(&job.host, seen, "stty", |b| {
        String::from_utf8_lossy(&b[from..]).contains("STEPDONE")
    });
    drain(&job.host, seen);
    assert!(cooked(&job.host));
}

/// `bg` of a stopped job: it stops again and writes nothing.
fn background(job: &mut Job, seen: &mut Vec<u8>, mode: &str) {
    let from = seen.len();
    step(job, "bg");
    read_until(&job.host, seen, "bg", |b| {
        String::from_utf8_lossy(&b[from..]).contains("STEPDONE")
    });
    wait_state(job.pid, "stopped again", |s| s.starts_with('T'));
    drain(&job.host, seen);
    assert!(
        !seen[from..].contains(&0x1b),
        "{mode}: {:?}",
        String::from_utf8_lossy(&seen[from..])
    );
    assert!(cooked(&job.host), "{mode}");
}

/// After SIGSTOP and `fg` the client takes the terminal again, with and
/// without a `bg` in between.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_client_stopped_by_sigstop_sets_the_terminal_up_again() {
    for (tag, mode, bg) in [
        ("contpt", "passthrough", false),
        ("contrd", "render", false),
        ("contbgpt", "passthrough", true),
        ("contbgrd", "render", true),
    ] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let mut job = spawn_job(&fixture, &["-t", &pane], mode, DEFAULT_CLIENT_CONFIG);
        let mut seen = Vec::new();
        turn_modes_on(&job.host, &mut seen, &mut client, &pane);
        client
            .send(&format!("send-keys -t {pane} -l \"PS1='RD''Y> '\""))
            .expect("send-keys");
        client
            .send(&format!("send-keys -t {pane} Enter"))
            .expect("Enter");
        let mut last = String::new();
        for (marker, back) in [("CONTONE", "STOPPEDJOB"), ("CONTTWO", "STEPDONE")] {
            // A SIGSTOP that lands inside a write lets it finish after `bg`:
            // wait for the pane's next prompt to have reached the host.
            read_until(&job.host, &mut seen, "the prompt", |b| {
                let screen = host_terminal(b).content();
                let after = screen.find(&last).map(|at| &screen[at + last.len()..]);
                after.is_some_and(|rest| rest.contains("RDY>"))
            });
            drain(&job.host, &mut seen);
            last = marker.to_string();
            seen.clear();
            stop_uncaught(&mut job, &mut seen, back);
            if bg {
                background(&mut job, &mut seen, mode);
            }
            resume(&mut job, &mut seen, &mut client, &pane, marker);
            assert!(host_terminal(&seen).bracketed_paste(), "{tag}");
        }
    }
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn the_session_picker_takes_the_terminal_again_after_sigstop() {
    let (fixture, _daemon, mut client) = fixture_with_session("pickcont");
    common::send(&mut client, "new-session -s other").expect("second session");
    let config = "[client]\nsidebar-on-launch = false\nsession-picker = true\n";
    let mut job = spawn_job(&fixture, &[], "passthrough", config);
    let mut seen = Vec::new();
    read_until(&job.host, &mut seen, "the picker", |b| {
        String::from_utf8_lossy(b).contains("other")
    });
    drain(&job.host, &mut seen);
    stop_uncaught(&mut job, &mut seen, "STOPPEDJOB");
    let from = seen.len();
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "the picker again", |b| {
        String::from_utf8_lossy(&b[from..]).contains("other")
    });
    assert!(!cooked(&job.host));
}

/// The picker is continued like any other client while a key is only half
/// read: its wait for the rest must not keep it from seeing the continue.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_session_picker_with_half_a_key_takes_the_terminal_again() {
    let (fixture, _daemon, mut client) = fixture_with_session("pickhalf");
    common::send(&mut client, "new-session -s other").expect("second session");
    let config = "[client]\nsidebar-on-launch = false\nsession-picker = true\n";
    let mut job = spawn_job(&fixture, &[], "passthrough", config);
    let mut seen = Vec::new();
    read_until(&job.host, &mut seen, "the picker", |b| {
        String::from_utf8_lossy(b).contains("other")
    });
    drain(&job.host, &mut seen);
    job.host.to_child.write_all(b"\x1b[").expect("half a key");
    // Nothing shows that it was read. Silence can only let a slow run pass
    // without testing this, never fail it.
    drain(&job.host, &mut seen);
    stop_uncaught(&mut job, &mut seen, "STOPPEDJOB");
    let from = seen.len();
    step(&mut job, "fg");
    read_until(&job.host, &mut seen, "the picker again", |b| {
        String::from_utf8_lossy(&b[from..]).contains("other")
    });
    assert!(!cooked(&job.host));
}

/// A wrapped job stopped, then `bg`: the whole job stops again, so that `fg`
/// continues the client too, and a TERM ends it without a write.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_wrapped_client_survives_bg_then_fg_or_a_termination() {
    for (tag, terminate) in [("wrapbg", false), ("wrapbgterm", true)] {
        let (fixture, _daemon, mut client) = fixture_with_session(tag);
        let pane = session_first_pane(&mut client, "$0");
        let mut job = spawn_job_under(
            &fixture,
            &["-t", &pane],
            "passthrough",
            DEFAULT_CLIENT_CONFIG,
            Some(WRAPPER),
        );
        let mut seen = Vec::new();
        turn_modes_on(&job.host, &mut seen, &mut client, &pane);
        // SAFETY: reads the group of the client this test started.
        let group = unsafe { libc::getpgid(job.pid as libc::pid_t) };
        // SAFETY: signals that group.
        assert_eq!(unsafe { libc::kill(-group, libc::SIGTSTP) }, 0);
        read_until(&job.host, &mut seen, "no stop", |b| {
            String::from_utf8_lossy(b).contains("STOPPEDJOB")
        });
        wait_state(job.pid, "the client", |s| s.starts_with('T'));
        drain(&job.host, &mut seen);
        background(&mut job, &mut seen, tag);
        wait_state(group as u32, "the wrapper", |s| s.starts_with('T'));
        if terminate {
            let from = seen.len();
            signal(job.pid, libc::SIGTERM);
            // SAFETY: as above.
            assert_eq!(unsafe { libc::kill(-group, libc::SIGCONT) }, 0);
            wait_state(job.pid, tag, |s| s.is_empty() || s.starts_with('Z'));
            drain(&job.host, &mut seen);
            assert!(
                !seen[from..].contains(&0x1b),
                "{:?}",
                String::from_utf8_lossy(&seen[from..])
            );
            assert!(cooked(&job.host));
        } else {
            resume(&mut job, &mut seen, &mut client, &pane, "AFTERWRAPBG");
        }
    }
}

/// The delete of the host's images is part of what a client continued without
/// a stop gives back before it sets the terminal up again.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_render_client_deletes_its_image_after_sigstop_bg_fg() {
    let (fixture, _daemon, mut client) = fixture_with_session("contimg");
    let pane = session_first_pane(&mut client, "$0");
    let script = kitty_image_script(fixture.client_config_path().parent().expect("dir"));
    let mut job = spawn_job(&fixture, &["-t", &pane], "render", KITTY_CLIENT_CONFIG);
    let mut seen = Vec::new();
    // Answer the launch probe as a terminal with kitty graphics does.
    read_until(&job.host, &mut seen, "the probe", |b| {
        output_contains(b, KITTY_QUERY_PREFIX) && output_contains(b, b"\x1b[c")
    });
    job.host
        .to_child
        .write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c")
        .expect("answer");
    wait_drawn(&job.host, &mut seen);
    client
        .send(&format!(
            "send-keys -t {pane} -l \"cat {}\"",
            script.display()
        ))
        .expect("send-keys");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("Enter");
    read_until(&job.host, &mut seen, "the image", |b| {
        output_contains(b, b"\x1b_Ga=p")
    });
    drain(&job.host, &mut seen);
    stop_uncaught(&mut job, &mut seen, "STOPPEDJOB");
    background(&mut job, &mut seen, "render");
    let from = seen.len();
    step(&mut job, "fg");
    let find = |b: &[u8], needle: &[u8]| b.windows(needle.len()).position(|w| w == needle);
    read_until(&job.host, &mut seen, "the image again", |b| {
        find(&b[from..], b"\x1b_Ga=p").is_some()
    });
    let after = &seen[from..];
    let deleted = find(after, b"\x1b_Ga=d").expect("the image is deleted");
    let left = find(after, b"\x1b[?1049l").expect("the alternate screen is left");
    assert!(deleted < left, "{:?}", String::from_utf8_lossy(after));
}

// A macOS pty master answers 0 to FIONREAD; TIOCOUTQ gives its unread bytes.
#[cfg(not(target_vendor = "apple"))]
use libc::FIONREAD as UNREAD_BYTES;
#[cfg(target_vendor = "apple")]
use libc::TIOCOUTQ as UNREAD_BYTES;

/// Wait until output nobody reads stops arriving: the client's write blocks.
fn wait_output_full(host: &AttachHost) {
    let master = host.master.as_raw_fd().expect("master fd");
    let queued = || {
        let mut bytes: libc::c_int = 0;
        // SAFETY: reads a count into the integer passed.
        assert_eq!(unsafe { libc::ioctl(master, UNREAD_BYTES, &mut bytes) }, 0);
        bytes
    };
    let deadline = Instant::now() + common::CEILING;
    let (mut last, mut same) = (queued(), 0);
    while last == 0 || same < 25 {
        assert!(Instant::now() < deadline, "the output never filled: {last}");
        std::thread::sleep(Duration::from_millis(20));
        let now = queued();
        same = if now == last { same + 1 } else { 0 };
        last = now;
    }
}

/// A wrapper stops at once and the shell takes the terminal while the client
/// is still handing it back to a host that takes no output. What is typed then
/// is the shell's.
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_line_typed_while_a_wrapped_client_hands_back_reaches_the_shell() {
    let (fixture, _daemon, mut client) = fixture_with_session("stoptyped");
    let pane = session_first_pane(&mut client, "$0");
    let mut job = spawn_job_under(
        &fixture,
        &["-t", &pane],
        "passthrough",
        DEFAULT_CLIENT_CONFIG,
        Some(WRAPPER),
    );
    let mut seen = Vec::new();
    wait_drawn(&job.host, &mut seen);
    client
        .send(&format!(
            "send-keys -t {pane} -l \"yes 0123456789012345678901234567890123456789\""
        ))
        .expect("send-keys");
    client
        .send(&format!("send-keys -t {pane} Enter"))
        .expect("send-keys");
    read_until(&job.host, &mut seen, "no output", |b| {
        b.windows(10)
            .filter(|w| *w == b"0123456789")
            .nth(50)
            .is_some()
    });
    let reading = job.reading.clone();
    let held = reading.lock().expect("hold the output");
    wait_output_full(&job.host);
    // SAFETY: reads the group of the client this test started.
    let group = unsafe { libc::getpgid(job.pid as libc::pid_t) };
    // SAFETY: signals that group.
    assert_eq!(unsafe { libc::kill(-group, libc::SIGTSTP) }, 0);
    let shell = job.host.child.process_id().expect("shell pid") as libc::pid_t;
    let deadline = Instant::now() + common::CEILING;
    while job.host.master.process_group_leader() != Some(shell) {
        assert!(
            Instant::now() < deadline,
            "the shell never took the terminal"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The terminal may still be raw: end the line with the byte `read` wants.
    job.host
        .to_child
        .write_all(b"echo SHELL''GOT\n")
        .expect("type");
    drop(held);
    seen.clear();
    read_until(
        &job.host,
        &mut seen,
        "the shell did not get the line",
        |b| b.windows(8).any(|w| w == b"SHELLGOT"),
    );
}
