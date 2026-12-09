//! A launchd job whose program is the par-mux binary itself, not the
//! Par-mux.app launcher: `scripts/fleet_update_par_mux.sh` deploys the
//! binary into the bundle's `Contents/MacOS/Par-mux`, and launchd then
//! starts it bare. Such a start must see that launchd is already running
//! THIS process as the job and serve in place. The first build of that
//! deployment did not: every instance handed the start to its own job with
//! `launchctl kickstart -k`, which killed it; KeepAlive relaunched it, and
//! the job ran 544 times in 90 minutes (card 01a2592cd8c2).
//!
//! macOS only. Each test loads a throwaway LaunchAgent in the caller's gui
//! domain. Its label is namespaced under the installed job's
//! (`com.paulrobello.par-mux.test-<pid>-<n>`), which is what makes the binary
//! consult the throwaway job instead of the installed one: the installed
//! job is never consulted, kickstarted or restarted here.

#![cfg(all(feature = "mux", target_os = "macos"))]

// ARC-106: cargo sets CARGO_BIN_EXE_par-mux even when the bin's
// required-features are unmet, so a plain-`mux` build would silently exec a
// stale target/debug/par-mux. Fail loudly instead.
#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::command;
use interprocess::TryClone as _;
use par_mux::mux::connect_local_stream;
use std::io::BufReader;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_par-mux");
/// Generous next to the sub-second green path: a red run shows the loop
/// within it (launchd relaunches a killed job after its throttle interval).
const READY: Duration = Duration::from_secs(15);

fn uid() -> u32 {
    // SAFETY: getuid takes no arguments and cannot fail.
    unsafe { libc::getuid() }
}

struct Launchctl {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

fn launchctl(args: &[&str]) -> Launchctl {
    let out = Command::new("/bin/launchctl")
        .args(args)
        .output()
        .expect("run launchctl");
    Launchctl {
        status: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// The value of a top-level `key = value` line in `launchctl print` output.
/// The job's own lines come first; nested sections repeat `state` for their
/// own objects, so the first match is the job's.
fn field<'a>(print: &'a str, key: &str) -> Option<&'a str> {
    let prefix = format!("{key} = ");
    print
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(&prefix))
}

/// One throwaway LaunchAgent whose program is the test binary, bare, under
/// the installed job's KeepAlive policy. A scratch HOME and TMPDIR keep its
/// default socket, state and logs out of the developer's: the socket is
/// `<TMPDIR>/par-mux-<uid>/par-mux-default.sock`. Dropping it unloads the
/// job and deletes the scratch directory.
struct ThrowawayJob {
    label: String,
    dir: PathBuf,
    loaded: bool,
}

impl ThrowawayJob {
    fn new() -> Self {
        // The process id separates concurrent test processes; the counter
        // separates two tests inside one (a plain parallel `cargo test`).
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let name = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let dir = PathBuf::from(format!("/tmp/par-mux-lj-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the scratch directory");
        let job = Self {
            label: format!("com.paulrobello.par-mux.test-{name}"),
            dir,
            loaded: false,
        };
        // The binary runs launchctl by name, so the job's PATH can put an
        // interlock in front of it: were the label plumbing ever to regress,
        // a fresh start would consult the INSTALLED job, and this test would
        // restart the developer's real daemon. The shim refuses that.
        std::fs::create_dir_all(job.dir.join("bin")).expect("create the shim directory");
        std::fs::write(
            job.dir.join("bin/launchctl"),
            format!(
                r#"#!/bin/sh
case "$1 $2" in
  "kickstart -k")
    case "$3" in
      {spec}) ;;
      *) echo "refused: launchctl $*" >> "{dir}/interlock.log"; exit 1 ;;
    esac ;;
esac
exec /bin/launchctl "$@"
"#,
                spec = job.spec(),
                dir = job.dir.display()
            ),
        )
        .expect("write the launchctl interlock");
        std::fs::set_permissions(
            job.dir.join("bin/launchctl"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("make the interlock executable");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array><string>{bin}</string></array>
<key>EnvironmentVariables</key><dict>
<key>HOME</key><string>{dir}/home</string>
<key>TMPDIR</key><string>{dir}</string>
<key>PATH</key><string>{dir}/bin:/usr/bin:/bin</string>
<key>PAR_MUX_NO_APP_WRAPPER</key><string>1</string>
</dict>
<key>KeepAlive</key><dict>
<key>Crashed</key><true/>
<key>SuccessfulExit</key><false/>
</dict>
<key>RunAtLoad</key><true/>
<key>StandardOutPath</key><string>{dir}/launchd.out.log</string>
<key>StandardErrorPath</key><string>{dir}/launchd.err.log</string>
</dict></plist>
"#,
            label = job.label,
            bin = BIN,
            dir = job.dir.display()
        );
        std::fs::write(job.dir.join("job.plist"), plist).expect("write the job plist");
        job
    }

    fn spec(&self) -> String {
        format!("gui/{}/{}", uid(), self.label)
    }

    fn socket(&self) -> PathBuf {
        self.dir
            .join(format!("par-mux-{}", uid()))
            .join("par-mux-default.sock")
    }

    fn daemon_log(&self) -> PathBuf {
        self.dir.join("home/Library/Logs/par-mux/daemon.log")
    }

    fn launchd_err(&self) -> String {
        std::fs::read_to_string(self.dir.join("launchd.err.log")).unwrap_or_default()
    }

    /// Every kickstart the interlock refused.
    fn refused_kickstarts(&self) -> String {
        std::fs::read_to_string(self.dir.join("interlock.log")).unwrap_or_default()
    }

    /// `launchctl print` on the job: its state, the process launchd runs as
    /// it, and how many times it has run.
    fn print(&self) -> String {
        launchctl(&["print", &self.spec()]).stdout
    }

    fn load(&mut self) {
        self.loaded = true;
        let out = launchctl(&[
            "bootstrap",
            &format!("gui/{}", uid()),
            &self.dir.join("job.plist").display().to_string(),
        ]);
        assert!(
            out.status.success(),
            "launchctl bootstrap failed: {} {}",
            out.stderr.trim(),
            out.stdout.trim()
        );
    }

    fn unload(&mut self) {
        if !self.loaded {
            return;
        }
        self.loaded = false;
        launchctl(&["bootout", &self.spec()]);
        let deadline = Instant::now() + READY;
        while launchctl(&["print", &self.spec()]).status.success() {
            assert!(
                Instant::now() < deadline,
                "the throwaway job {} is still loaded",
                self.spec()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for ThrowawayJob {
    fn drop(&mut self) {
        self.unload();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A LaunchAgent can only load into a gui domain, which exists while the
/// user is logged in at the console. An ssh-only session has none: print why
/// and run nothing rather than fail on the environment.
fn gui_domain_present() -> bool {
    launchctl(&["print", &format!("gui/{}", uid())])
        .status
        .success()
}

/// Block until the job's daemon accepts on its socket, and hand the
/// connected stream back. A daemon that never comes up fails with what
/// launchd and the job's logs say about it.
fn wait_for_daemon(job: &ThrowawayJob) -> interprocess::local_socket::Stream {
    let deadline = Instant::now() + READY;
    loop {
        if let Ok(stream) = connect_local_stream(&job.socket()) {
            return stream;
        }
        if Instant::now() >= deadline {
            panic!(
                "no daemon on {} within {READY:?}; launchd says:\n{}\nlaunchd.err.log:\n{}\n\
                 daemon.log:\n{}\nrefused kickstarts:\n{}",
                job.socket().display(),
                job.print(),
                job.launchd_err(),
                read(&job.daemon_log()),
                job.refused_kickstarts()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// The job's own instance is the daemon: one run, launchd's pid is the
/// par-mux binary itself, and it is still that same process later. Before
/// the fix every instance kickstarted its own job and none ever served.
#[ignore = "load-sensitive: loads a throwaway launchd job and waits on its daemon; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_job_launchd_started_as_this_binary_serves_in_place() {
    if !gui_domain_present() {
        eprintln!(
            "par-mux test: no gui launchd domain for uid {}; nothing can load here",
            uid()
        );
        return;
    }
    let mut job = ThrowawayJob::new();
    job.load();

    let stream = wait_for_daemon(&job);
    {
        // A session keeps the tree from emptying: exit-when-empty would end
        // an unused daemon five seconds in, long before the checks below.
        let mut writer = stream.try_clone().expect("clone the socket");
        let mut reader = BufReader::new(stream);
        command(&mut writer, &mut reader, "new-session -s held");
    }

    let first = job.print();
    assert_eq!(
        field(&first, "state"),
        Some("running"),
        "the job is running its daemon: {first}"
    );
    let instance = field(&first, "pid").expect("launchd names the running instance");
    assert_eq!(
        field(&first, "runs"),
        Some("1"),
        "one run: nothing has restarted the job: {first}"
    );
    let command_line = Command::new("/bin/ps")
        .args(["-o", "command=", "-p", instance])
        .output()
        .expect("read the instance's command line");
    let command_line = String::from_utf8_lossy(&command_line.stdout).into_owned();
    assert!(
        command_line.contains(BIN),
        "the job's instance is the par-mux binary itself, not a fork parent that \
         has already exited: {command_line:?}"
    );

    std::thread::sleep(Duration::from_secs(2));
    let later = job.print();
    assert_eq!(
        field(&later, "pid"),
        Some(instance),
        "launchd still runs the same process: a kickstart loop replaces it: {later}"
    );
    assert_eq!(field(&later, "runs"), Some("1"), "still one run: {later}");

    let daemon_log = read(&job.daemon_log());
    assert!(
        daemon_log.contains("par-mux listening on"),
        "the in-place daemon logs where every daemon does:\n{daemon_log}"
    );
    let launchd_log = job.launchd_err();
    assert!(
        launchd_log.contains("serving in place"),
        "launchd's log says where the daemon went:\n{launchd_log}"
    );
    assert!(
        !launchd_log.contains("handing the fresh daemon to launchd job"),
        "the job's own instance never hands the start back to its job:\n{launchd_log}"
    );
    assert!(
        job.refused_kickstarts().is_empty(),
        "the binary tried to kickstart a job other than its own:\n{}",
        job.refused_kickstarts()
    );
    job.unload();
}

/// The other half of the job's KeepAlive contract for a bare binary: a job
/// start that finds a daemon already serving exits 0 and the job stays
/// down. A non-zero exit there would relaunch it every throttle interval.
/// This is what a login finds while a hand-started daemon still serves.
#[ignore = "load-sensitive: loads a throwaway launchd job; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_job_start_that_finds_a_daemon_serving_exits_clean_and_stays_down() {
    if !gui_domain_present() {
        eprintln!(
            "par-mux test: no gui launchd domain for uid {}; nothing can load here",
            uid()
        );
        return;
    }
    let mut job = ThrowawayJob::new();
    // A daemon outside the job serves first. Its environment is built from
    // scratch: a test running inside a par-mux pane exports that pane's
    // socket and PAR_MUX_ENV, which would make this daemon refuse to serve.
    let daemon = Command::new(BIN)
        .args(["--foreground", "--keep-alive", "--socket"])
        .arg(job.socket())
        .env_clear()
        .env("HOME", job.dir.join("home"))
        .env("TMPDIR", &job.dir)
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the daemon outside the job");
    let _daemon = common::DaemonGuard::wrap(daemon);
    wait_for_daemon(&job);

    job.load();
    // While the job is still starting, launchd reports the exit as
    // `(never exited)`; wait for the job to sit idle with a real exit code.
    let deadline = Instant::now() + READY;
    loop {
        let print = job.print();
        let exited = field(&print, "state") == Some("not running")
            && field(&print, "last exit code").is_some_and(|code| !code.starts_with('('));
        if exited {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the job's start has not exited within {READY:?}:\n{print}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let after = job.print();
    assert_eq!(
        field(&after, "last exit code"),
        Some("0"),
        "a daemon was already serving, so the start is a clean no-op: {after}"
    );
    std::thread::sleep(Duration::from_secs(2));
    let later = job.print();
    assert_eq!(field(&later, "state"), Some("not running"), "{later}");
    assert_eq!(
        field(&later, "runs"),
        Some("1"),
        "KeepAlive restarted nothing after a clean exit: {later}"
    );
    job.unload();
}
