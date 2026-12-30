//! Shared helpers for the mux integration tests (QA-102).
//!
//! Each integration test file is its own crate, so a helper copied per file
//! drifts; these live once here and are pulled in with `mod common;`. Not
//! every test binary uses every helper, hence the module-wide dead_code
//! allow — it is the price of one source of truth.

#![allow(dead_code)]

use par_mux::mux::connect_local_stream;
use par_mux::mux::persist::{state_file_in, state_file_path};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The lib's load-independent waits (`CEILING`, `until`), one
/// source of truth for the unit and integration tests.
#[path = "../../src/mux/test_wait.rs"]
pub mod test_wait;

pub use test_wait::CEILING;

/// [`par_mux::mux::MuxClient::send`] bounded by the hang ceiling instead
/// of the client's production 10 s reply budget, which expired on
/// `pane-info` at host load ~360 against a healthy daemon.
pub fn send(client: &mut par_mux::mux::MuxClient, line: &str) -> std::io::Result<Vec<String>> {
    client
        .send_checked_timeout(line, CEILING)
        .map(|reply| reply.body)
}

/// Raise this test process's RLIMIT_NOFILE soft limit toward its hard
/// limit, once. A session started from launchd or the Dock inherits a soft
/// limit of 256 (hard unlimited), and the attach suites hold PTY masters
/// and sockets for every client they spawn; the daemon raises its own
/// limit, the test process must raise its own.
fn raise_nofile_soft_limit() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: plain rlimit FFI on an owned, zeroed struct.
            unsafe {
                let mut limit: libc::rlimit = std::mem::zeroed();
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                    return;
                }
                let target = if limit.rlim_max == libc::RLIM_INFINITY {
                    8192
                } else {
                    limit.rlim_max
                };
                if limit.rlim_cur < target {
                    limit.rlim_cur = target;
                    let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
            }
        });
    }
}

/// A socket path and state dir that no other test run can ever name,
/// removed even when the test panics.
///
/// A `process::id()`-derived path in the shared temp dir repeats once the OS
/// recycles the pid, so a remnant of an earlier run — or an orphaned daemon
/// still listening on it — collides with a later one. A trailing
/// `remove_file` never runs on an early return or a failed assertion, so the
/// remnants accumulate. `TempDir` answers both: its name carries OS-provided
/// randomness and its `Drop` removes the directory, socket and state included.
///
/// The socket's file NAME carries that randomness too, not just its
/// directory: the daemon keys its state file by the socket's stem, and a
/// daemon this test cannot pass `--state-dir` to (one started by
/// `MuxClient::connect_or_spawn_at`) writes into the shared platform state
/// dir, where a fixed stem would collide across runs. `Drop` removes that
/// platform file for this fixture's stem only.
pub struct MuxFixture {
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl MuxFixture {
    pub fn new(tag: &str) -> Self {
        raise_nofile_soft_limit();
        // Short prefix and name: macOS caps a Unix socket path at 104 bytes
        // and `$TMPDIR` alone already spends ~49 of them.
        let dir = tempfile::Builder::new()
            .prefix("par-mux-")
            .tempdir()
            .expect("create fixture temp dir");
        let unique = dir
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("par-mux-"))
            .expect("tempdir name carries the prefix")
            .to_string();
        let socket = dir.path().join(format!("{tag}-{unique}"));
        Self { dir, socket }
    }

    /// The socket path to bind or connect.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The fixture temp dir itself, for files a test stages beside the
    /// socket (a fake agent binary named for its kind, for one).
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The `--state-dir` a spawned daemon persists under — inside the
    /// fixture, so the platform state dir is never touched.
    pub fn state_dir(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// The config file this fixture's daemons run under: inside the
    /// fixture, so the suite never touches (or inherits) the developer's
    /// real config. Written by [`spawn_daemon`] /
    /// [`spawn_daemon_auto_remove`] before the daemon starts.
    pub fn config_path(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    /// The config file this fixture's ATTACH clients run under — separate
    /// from [`Self::config_path`] so a client-side pin never rewrites the
    /// daemon's `[daemon]` settings (its `reload-config` re-reads that
    /// file mid-test).
    pub fn client_config_path(&self) -> PathBuf {
        self.dir.path().join("client.toml")
    }

    /// Where a daemon started with [`Self::state_dir`] saves its tree.
    pub fn state_path(&self) -> PathBuf {
        state_file_in(&self.state_dir(), &self.socket)
    }
}

impl Drop for MuxFixture {
    fn drop(&mut self) {
        let platform = state_file_path(&self.socket);
        let mut tmp = platform.as_os_str().to_os_string();
        tmp.push(".tmp");
        let _ = std::fs::remove_file(&platform);
        let _ = std::fs::remove_file(PathBuf::from(tmp));
    }
}

/// One reply block must complete within this budget: a daemon that drains
/// forever (reply lines that never reach `%end`) fails the issuing test
/// here with the partial block in hand. A single read that never RETURNS
/// (a wedged daemon holding the socket open) is nextest's
/// `terminate-after` to kill, not this loop's.
///
/// This is a starvation bound, not a timing assertion: during a full gate
/// the machine also runs concurrent suites, and `pane-info` was measured
/// exceeding 10 s of dispatch latency under that load (card "mux_restart
/// respawn test times out under full-gate load") while the isolated run
/// finished in 1.1 s. The shared hang ceiling keeps wedged-daemon detection
/// while a healthy daemon answers in milliseconds.
const COMMAND_DEADLINE: Duration = CEILING;

/// Run one command and drain its `%begin`…`%end` block. Pushed `%output`
/// notifications may interleave with the reply; they are collected as body
/// noise, same as the daemon tests.
pub fn command(stream: &mut impl Write, reader: &mut impl BufRead, line: &str) -> Vec<String> {
    writeln!(stream, "{line}").expect("write command");
    stream.flush().expect("flush");
    let started = Instant::now();
    let mut out = Vec::new();
    loop {
        let mut buf = String::new();
        let n = reader.read_line(&mut buf).expect("read reply");
        assert!(n > 0, "server closed while answering {line:?}");
        let done = buf.starts_with("%end") || buf.starts_with("%error");
        out.push(buf);
        if done {
            return out;
        }
        // timing: hang guard.
        assert!(
            started.elapsed() < COMMAND_DEADLINE,
            "command {line:?} never completed within {COMMAND_DEADLINE:?}: {out:?}"
        );
    }
}

/// The leading pane id (`%` + digit) of every line in a reply block that has
/// one: a bare id, or a `list-panes` row.
pub fn pane_ids(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| {
            l.strip_prefix('%')
                .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
        .filter_map(|l| l.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// The pid printed after `marker` by an executed `echo <marker> $$`, if the
/// executed output has landed. The echoed command line carries a literal
/// `$$` there instead, so occurrences without following digits (the tty's
/// echo of the command itself) are skipped.
pub fn pid_after(marker: &str, text: &str) -> Option<u32> {
    let needle = format!("{marker} ");
    let mut from = 0;
    while let Some(found) = text[from..].find(&needle) {
        let rest = text[from + found + needle.len()..].trim_start();
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = digits.parse() {
            return Some(pid);
        }
        from += found + needle.len();
    }
    None
}

/// Owns a spawned daemon `Child` and guarantees it is not left running.
///
/// The happy path reaps it explicitly (via [`sigterm_clean`], which takes
/// `&mut Child` and receives this through deref coercion). `Drop` is the
/// panic backstop: if a test panics between spawning the daemon and
/// reaching that cleanup, the daemon would otherwise be orphaned —
/// reparented to init and left running, exactly how the 7 orphaned
/// daemons found during the sibling-helpers fix were created. `try_wait`
/// first, because a child already reaped by the happy path's `wait()` may
/// have had its pid recycled by the OS; killing a *stale* pid rather than
/// this one's would be a different bug than the one this guards against.
/// `std::process::Child::kill` (not a raw signal by pid) is deliberately
/// used: it is a documented no-op once the child has already been waited
/// on, and unlike a SIGTERM-then-wait it cannot hang `Drop` during a panic
/// unwind if the daemon is wedged.
pub struct DaemonGuard(std::process::Child);

impl DaemonGuard {
    /// Wrap an already-spawned daemon the same way [`spawn_daemon`] does,
    /// for tests that need a non-default spawn (a lowered rlimit, a
    /// wrapper) but the same guaranteed cleanup.
    pub fn wrap(child: std::process::Child) -> Self {
        Self(child)
    }
}

impl std::ops::Deref for DaemonGuard {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for DaemonGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Spawn the daemon binary on the fixture's socket, persisting into the
/// fixture's state dir, with null stdio: a daemon that outlives a failed
/// assertion must not hold the test harness's output pipe open, or
/// `cargo test` hangs at exit instead of reporting the failure.
///
/// The daemon's config pins `remain-on-exit = true` — the held-dead
/// contract the death-path tests assert against (a dead pane is HELD with
/// its exit code). The auto-remove default is what
/// [`spawn_daemon_auto_remove`] is for; a fixture daemon must never read
/// the developer's real config.
pub fn spawn_daemon(fixture: &MuxFixture) -> DaemonGuard {
    spawn_daemon_with_env(fixture, &[])
}

/// Spawn a fixture daemon with child-only environment overrides.
pub fn spawn_daemon_with_env(fixture: &MuxFixture, env: &[(&str, &Path)]) -> DaemonGuard {
    write_fixture_config(fixture, true);
    spawn_daemon_on(
        fixture.socket(),
        Some(&fixture.config_path()),
        fixture.state_dir(),
        env,
    )
}

/// [`spawn_daemon`] under extra `[daemon]` keys: each entry is one
/// `key = value` TOML line written into the fixture config before the
/// daemon starts (a mode only the daemon's config turns on, such as
/// `xterm-resize-reflow`).
pub fn spawn_daemon_with_daemon_keys(fixture: &MuxFixture, keys: &[String]) -> DaemonGuard {
    let mut config = String::from("[daemon]\nremain-on-exit = true\n");
    for key in keys {
        config.push_str(key);
        config.push('\n');
    }
    std::fs::write(fixture.config_path(), config).expect("write fixture config");
    spawn_daemon_on(
        fixture.socket(),
        Some(&fixture.config_path()),
        fixture.state_dir(),
        &[],
    )
}

/// [`spawn_daemon`] returning the daemon's named-layout store directory.
/// The dispatch serves a `--state-dir` daemon under the state file's
/// directory (card 01a1792e655b752cbcccab2276134eca), so the fixture's
/// state dir keeps the store out of the developer's platform state dir on
/// every platform — no HOME games needed.
pub fn spawn_daemon_with_private_layouts(fixture: &MuxFixture) -> (DaemonGuard, PathBuf) {
    write_fixture_config(fixture, true);
    let guard = spawn_daemon_on(
        fixture.socket(),
        Some(&fixture.config_path()),
        fixture.state_dir(),
        &[],
    );
    (guard, fixture.state_dir().join("par-mux").join("layouts"))
}

/// [`spawn_daemon`] under the product default: `remain-on-exit = false` —
/// a pane whose child exits is auto-removed through the kill-pane contract.
pub fn spawn_daemon_auto_remove(fixture: &MuxFixture) -> DaemonGuard {
    write_fixture_config(fixture, false);
    spawn_daemon_on(
        fixture.socket(),
        Some(&fixture.config_path()),
        fixture.state_dir(),
        &[],
    )
}

/// Pin the fixture's config to the given remain-on-exit value.
fn write_fixture_config(fixture: &MuxFixture, remain_on_exit: bool) {
    std::fs::write(
        fixture.config_path(),
        format!("[daemon]\nremain-on-exit = {remain_on_exit}\n"),
    )
    .expect("write fixture config");
}

/// The shell a fixture daemon gives a pane that has no command of its own.
/// The suite types into such panes and waits for exact rows, so on macOS
/// the fixture pins their shell instead of inheriting the developer's: a
/// login shell prints its own startup output into the pane, and bash on
/// macOS prints an intermittent `child setpgid: Operation not permitted`
/// there. `/bin/sh` there is bash in POSIX mode and reads no startup
/// file. The pinned bash prints that line too, about once in 370 typed
/// commands (with job control on or off), so a test reads a command's
/// reply by what it says, never by its place after another line.
/// `PAR_TEST_PANE_SHELL` replaces the pin on any platform, to run the
/// suite against another shell; elsewhere the fixture keeps the
/// environment's shell, as CI has it.
#[cfg(unix)]
fn fixture_pane_shell() -> Option<PathBuf> {
    if let Some(shell) = std::env::var_os("PAR_TEST_PANE_SHELL") {
        return Some(PathBuf::from(shell));
    }
    if cfg!(target_os = "macos") {
        return Some(PathBuf::from("/bin/sh"));
    }
    None
}

/// The spawn the two policy helpers share: `--socket`, `--state-dir`,
/// `PAR_MUX_CONFIG` when given, null stdio.
/// The platform's empty file, for a hermetic config default.
#[cfg(windows)]
fn empty_config_path() -> &'static str {
    "NUL"
}

#[cfg(not(windows))]
fn empty_config_path() -> &'static str {
    "/dev/null"
}

fn spawn_daemon_on(
    socket: &Path,
    config: Option<&Path>,
    state_dir: PathBuf,
    env: &[(&str, &Path)],
) -> DaemonGuard {
    use std::process::Stdio;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_par-mux"));
    // A pane with no command runs the daemon's `$SHELL`, so the fixture
    // decides which ([`fixture_pane_shell`]). A caller's `env` is applied
    // below and still wins.
    #[cfg(unix)]
    if let Some(shell) = fixture_pane_shell() {
        command.env("SHELL", shell);
    }
    // --foreground: the guard kills the process it spawned, so the spawned
    // process must BE the daemon — the default daemonize-to-background
    // would orphan a detached grandchild the guard can never name.
    command
        .arg("--socket")
        .arg(socket)
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--foreground")
        // The suite's kill-proof belt (card 01a198178efc): a gate run
        // cancelled mid-flight orphans this child, and an orphaned daemon
        // holds its panes' PTYs. The daemon's watchdog exits it cleanly
        // once its spawner is gone.
        .env("PAR_MUX_DIE_WITH_PARENT", "1");
    if let Some(config) = config {
        command.env("PAR_MUX_CONFIG", config);
    } else {
        // Hermetic default: an empty config file, not the env-var removal
        // that sends the daemon down its default discovery path — which
        // lands on the host's personal ~/.config/par-mux/config.toml and
        // leaks user settings (roster columns, notification delivery, …)
        // into tests that assume the shipped defaults.
        command.env("PAR_MUX_CONFIG", empty_config_path());
    }
    for (key, value) in env {
        command.env(key, value);
    }
    let child = command
        // Test daemons are deliberate, not nested: strip the pane marker so
        // the nesting guard does not refuse them when the suite itself runs
        // inside a mux pane.
        .env_remove("PAR_MUX_ENV")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("daemon binary spawns");
    DaemonGuard(child)
}

/// Set in the child [`rerun_isolated`] starts, so the test body knows it is
/// the isolated copy.
pub const REEXEC_MARKER: &str = "PAR_TEST_REEXEC";

/// Upper bound on one isolated re-run. A wedged child must fail the parent
/// test, not hang the run. Above [`CEILING`], so a wait inside the child
/// fails with its own message first, and below the nextest kill.
const REEXEC_DEADLINE: Duration = Duration::from_secs(150);

/// Run `test` (exact name) in a fresh copy of this test binary with `set`
/// and `unset` applied to the CHILD's environment, and return whether it
/// passed. The child sees [`REEXEC_MARKER`].
///
/// This is how a test that needs a different process env gets one without
/// mutating this process's env, which every parallel test (and every daemon
/// they spawn) shares (QA-196). A test using it starts with
/// `if std::env::var_os(REEXEC_MARKER).is_none() { assert!(rerun_isolated(..)); return; }`.
/// The child's stdout and stderr go to a temp file, printed when it fails.
pub fn rerun_isolated(test: &str, set: &[(&str, &str)], unset: &[&str]) -> bool {
    use std::process::Stdio;
    let log = tempfile::NamedTempFile::new().expect("create re-exec log file");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test exe"));
    command
        // --include-ignored: this suite's tests carry load-sensitive ignore
        // labels; the isolated child must run the named test regardless.
        .args([
            "--exact",
            test,
            "--nocapture",
            "--test-threads=1",
            "--include-ignored",
        ])
        .env(REEXEC_MARKER, "1")
        .stdin(Stdio::null())
        .stdout(log.reopen().expect("reopen log for stdout"))
        .stderr(log.reopen().expect("reopen log for stderr"));
    for (key, value) in set {
        command.env(key, value);
    }
    for key in unset {
        command.env_remove(key);
    }
    let mut child = command.spawn().expect("re-exec the test binary");
    let deadline = Instant::now() + REEXEC_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the re-exec child") {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let output = std::fs::read_to_string(log.path()).unwrap_or_default();
    // A name `--exact` matches nothing still exits 0 with zero tests run, so
    // require that the one test actually ran.
    let ran_one = output.contains("test result: ok. 1 passed");
    let passed = status.is_some_and(|s| s.success()) && ran_one;
    if !passed {
        eprintln!(
            "isolated re-run of {test} {}:\n{output}",
            match status {
                None => format!("timed out after {REEXEC_DEADLINE:?}"),
                Some(status) if !status.success() => format!("failed ({status})"),
                Some(_) => "ran no test (name mismatch?)".to_string(),
            }
        );
    }
    passed
}

/// Poll until the daemon's socket accepts connections (its listener is up).
/// Panics on timeout: a silent return used to push the failure into a far
/// later `connect`, away from the spawn that never came up.
pub fn wait_listening(path: &std::path::Path) {
    let deadline = Instant::now() + CEILING;
    loop {
        match connect_local_stream(path) {
            Ok(_) => return,
            Err(_) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => panic!(
                "daemon never listened on {} within {CEILING:?}: {err}",
                path.display()
            ),
        }
    }
}

/// Poll until the daemon on `socket` has published its discovery registry
/// entry under state base `base`. The daemon binds its socket before it
/// registers, so `wait_listening` alone lets a registry reader (attach's
/// server chooser, `--list-servers`) run while the entry is still missing.
pub fn wait_registered(base: &std::path::Path, socket: &std::path::Path) {
    let deadline = Instant::now() + CEILING;
    while par_mux::mux::discovery::registered_pid(base, socket).is_none() {
        assert!(
            Instant::now() < deadline,
            "daemon on {} never registered under {} within {CEILING:?}",
            socket.display(),
            base.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// SIGTERM, then require the clean exit the handler guarantees (Task 3.5).
/// The daemon never exits on its own — forgetting this is an infinite wait.
///
/// Unix-only like its sole consumer (mux_restart): SIGTERM has no Windows
/// equivalent, and the ungated `nix` imports broke the mux_reattach build on
/// Windows (run 36048176346) — mux_reattach compiles this module without
/// using this helper.
#[cfg(unix)]
pub fn sigterm_clean(child: &mut std::process::Child) {
    use nix::sys::signal::{self, Signal};
    use nix::unistd::Pid;
    signal::kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM delivered");
    let status = child.wait().expect("daemon exits");
    assert!(
        status.success(),
        "a clean SIGTERM exits 0 after saving, got {status:?}"
    );
}

/// Poll `query` until `ready(&reply)` holds, then return the reply text —
/// the shell behind a pane is a real process, so its output arrives
/// asynchronously after send-keys returns.
pub fn wait_until(
    stream: &mut impl Write,
    reader: &mut impl BufRead,
    query: &str,
    ready: impl Fn(&str) -> bool,
    what: &str,
) -> String {
    let deadline = Instant::now() + CEILING;
    loop {
        let out = command(stream, reader, query).join("");
        if ready(&out) {
            return out;
        }
        assert!(
            Instant::now() < deadline,
            "never saw {what} in reply to {query:?}: {out}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Poll the daemon at `socket` with `cmd` over a fresh control connection
/// until `pred(&reply)` holds, and return that reply; panics naming `what`
/// with the last reply once `deadline` passes (QA-232). The daemon-state
/// barrier that replaces a fixed sleep after a chord or a send-keys.
pub fn wait_daemon(
    socket: &Path,
    cmd: &str,
    pred: impl Fn(&str) -> bool,
    deadline: Duration,
    what: &str,
) -> String {
    use interprocess::TryClone as _;
    let stream = connect_local_stream(socket).expect("connect for wait_daemon");
    let mut writer = stream.try_clone().expect("clone wait_daemon stream");
    let mut reader = std::io::BufReader::new(stream);
    // A positive wait: `deadline` only catches a hang.
    let deadline = deadline.max(CEILING);
    let end = Instant::now() + deadline;
    loop {
        let reply = command(&mut writer, &mut reader, cmd).join("");
        if pred(&reply) {
            return reply;
        }
        assert!(
            Instant::now() < end,
            "{what}: {cmd:?} never satisfied within {deadline:?}; last reply: {reply}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait for `pane`'s shell to print its first prompt: keys written before
/// the shell reads can be lost. Every line of a control reply that starts
/// with `%` is framing or a notification, not screen text.
pub fn wait_prompt(socket: &Path, pane: &str) {
    wait_daemon(
        socket,
        &format!("capture-pane -t {pane}"),
        |reply| {
            reply
                .lines()
                .any(|line| !line.starts_with('%') && !line.trim().is_empty())
        },
        CEILING,
        "the fresh pane's shell prints its first prompt",
    );
}

/// [`wait_until`] on a plain marker.
pub fn wait_for(
    stream: &mut impl Write,
    reader: &mut impl BufRead,
    query: &str,
    marker: &str,
) -> String {
    wait_until(
        stream,
        reader,
        query,
        |text| text.contains(marker),
        &format!("marker {marker:?}"),
    )
}

/// [`wait_until`] on a shell having EXECUTED `echo <marker> $$` — the pid
/// in the output, not the literal `$$` in the echoed command line.
pub fn wait_for_pid(
    stream: &mut impl Write,
    reader: &mut impl BufRead,
    pane: &str,
    marker: &str,
) -> u32 {
    let text = wait_until(
        stream,
        reader,
        &format!("refresh-client -t {pane}"),
        |text| pid_after(marker, text).is_some(),
        &format!("pid output after {marker}"),
    );
    pid_after(marker, &text).expect("ready() verified it")
}

/// Poll `ready` until it holds, or panic naming `what` after [`CEILING`].
#[allow(dead_code)]
pub fn wait_until_true(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + CEILING;
    while !ready() {
        assert!(Instant::now() < deadline, "not within {CEILING:?}: {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}
