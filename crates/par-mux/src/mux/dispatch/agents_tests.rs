//! agent-start / agent-prompt / agent-explain over live shell panes.
//! Detection is driven by hook reports or the scrape tier run from a test
//! thread (the dispatch harness has no daemon loop); no real agent CLI is
//! ever launched — `-x` substitutes a harmless program.

use super::super::{dispatch_command, Ctx};
use super::prompt_body;
use crate::mux::command::parse_command;
use crate::mux::ids::PaneId;
use crate::mux::pane::ShellPaneFactory;
use crate::mux::tree::MuxTree;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `agent-start -T` / `agent-prompt -T` for a start or turn the test DRIVES
/// to completion: a hang ceiling, not a latency budget (the 10 s these
/// used timed out at host load ~200 before the 3 s settle and the scrape
/// tick could confirm the start).
const DRIVEN_MS: u64 = crate::mux::test_wait::CEILING.as_secs() * 1000;

struct Fixture {
    tree: Arc<Mutex<MuxTree>>,
    clients: crate::mux::server::Clients,
    config: Option<Arc<Mutex<crate::mux::config::EffectiveConfig>>>,
    /// Holds the fixture's temp socket dir for the fixture's lifetime: the
    /// pane env contract (PAR_MUX_PANE_ID/PAR_MUX_ENV/PAR_MUX_SOCKET) is
    /// only exported when the factory carries a socket path, and the
    /// contract is what keeps a host whose interactive shell startup
    /// prompts (an ssh-add passphrase) from wedging the pane shell before
    /// the test's typed commands run.
    _socket_dir: tempfile::TempDir,
}

const PANE: PaneId = PaneId(0);

impl Fixture {
    /// A tree with one live shell pane and no applied config.
    fn new() -> Self {
        Self::with_config(crate::mux::config::EffectiveConfig::default())
    }

    /// A tree with one live shell pane and `eff` as the daemon's applied
    /// settings copy (what `Ctx.config` hands the dispatch).
    fn with_config(eff: crate::mux::config::EffectiveConfig) -> Self {
        let f = Self::bare(eff);
        let reply = f.run("new-session -s agents");
        assert!(reply.contains("%end"), "{reply}");
        f
    }

    /// [`Self::with_config`] whose pane runs a silent `sleep` instead of a
    /// shell — for the adopt tests: they paint the title they classify
    /// themselves, and a shell's startup output (some hosts' prompt
    /// scripts set an OSC title of their own) must not land after it; the
    /// adopt classification reads the emulator once, synchronously.
    fn quiet() -> Self {
        let f = Self::bare(crate::mux::config::EffectiveConfig::default());
        let reply = f.run("new-session -s agents -- sleep 300");
        assert!(reply.contains("%end"), "{reply}");
        f
    }

    fn bare(eff: crate::mux::config::EffectiveConfig) -> Self {
        let socket_dir = tempfile::tempdir().expect("the fixture socket temp dir");
        let socket = socket_dir.path().join("socket").display().to_string();
        Self {
            tree: Arc::new(Mutex::new(MuxTree::new(Box::new(ShellPaneFactory {
                socket_path: Some(socket),
                ..Default::default()
            })))),
            clients: Arc::new(Mutex::new(Vec::new())),
            config: Some(Arc::new(Mutex::new(eff))),
            _socket_dir: socket_dir,
        }
    }

    fn run(&self, line: &str) -> String {
        let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
        let ctx = Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &self.tree,
            clients: &self.clients,
            command_number: 1,
            shutdown: None,
            config: self.config.as_deref(),
            client_id: None,
            in_flight: None,
            client_fd: None,
        };
        dispatch_command(parse_command(line).unwrap(), &ctx, None, None)
    }

    fn report(&self, agent: &str, state: &str, seq: u64) {
        let (reply, _) = crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{PANE}","agent":"{agent}","state":"{state}","seq":{seq},"source":"test:hook"}}}}"#
            ),
            &self.tree,
        );
        assert!(reply.contains("\"ok\""), "{reply}");
    }

    fn metadata(&self, key: &str) -> Option<String> {
        self.tree
            .lock()
            .pane(PANE)
            .unwrap()
            .metadata()
            .get(key)
            .cloned()
    }

    fn activity(&self) -> u64 {
        self.tree.lock().pane(PANE).unwrap().agent_activity
    }

    /// Run the scrape tier every 100 ms until `stop` — the daemon's
    /// heartbeat, which the dispatch harness has no loop for.
    fn scrape_until(&self, stop: &AtomicBool) {
        let engine = crate::mux::scrape::ScrapeEngine::bundled();
        while !stop.load(Ordering::Relaxed) {
            crate::mux::scrape::scrape_tick_with(&self.tree, &engine, None);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// [`Self::scrape_until`] with the real process table, which the idle
    /// fallback needs to prove the agent runs in the pane.
    fn scrape_live_until(&self, stop: &AtomicBool) {
        let engine = crate::mux::scrape::ScrapeEngine::bundled();
        while !stop.load(Ordering::Relaxed) {
            let table = crate::mux::foreground::ProcessTable::snapshot();
            crate::mux::scrape::scrape_tick_with(&self.tree, &engine, table.as_ref());
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Block until the pane's capture shows a line equal to `want`.
    fn wait_for_line(&self, want: &str) {
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let screen = self.run(&format!("capture-pane -t {PANE}"));
            if screen.lines().any(|l| l.trim() == want) {
                return;
            }
            assert!(Instant::now() < deadline, "never saw {want:?}:\n{screen}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// [`Self::wait_for_line`] for a TYPED command: the echo shares its
    /// capture line with the shell prompt, so `want` only needs to end
    /// the line.
    fn wait_for_typed_line(&self, want: &str) {
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        loop {
            let screen = self.run(&format!("capture-pane -t {PANE}"));
            if screen.lines().any(|l| l.trim_end().ends_with(want)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "never saw the typed {want:?}:\n{screen}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The shell reached its prompt and runs typed lines.
    fn wait_for_shell(&self) {
        let reply = self.run(&format!("send-keys -t {PANE} 'echo SHELL\"\"-UP' Enter"));
        assert!(reply.contains("%end"), "{reply}");
        self.wait_for_line("SHELL-UP");
    }

    /// Block until the in-flight `start` has tagged the pane `kind`.
    ///
    /// agent-start tags only after its shell-readiness gate: a process-table
    /// snapshot (1.7 s cold at host load ~400) re-checked for up to
    /// `SHELL_READY_RETRY` while a non-shell runs in the foreground. A hook
    /// report filed before the tag claims the pane itself, and the start
    /// refuses with "already hosts agent" — so a test drives its reports
    /// from the tag, never from a fixed sleep. A start that replies before
    /// tagging fails here with its reply instead of waiting out the ceiling.
    fn tagged<'s>(
        &self,
        kind: &str,
        start: std::thread::ScopedJoinHandle<'s, String>,
    ) -> std::thread::ScopedJoinHandle<'s, String> {
        let deadline = Instant::now() + crate::mux::test_wait::CEILING;
        while self.metadata("agent").as_deref() != Some(kind) {
            if start.is_finished() {
                panic!(
                    "agent-start replied before tagging {kind}: {}",
                    start.join().unwrap()
                );
            }
            assert!(Instant::now() < deadline, "agent-start never tagged {kind}");
            std::thread::sleep(crate::mux::test_wait::POLL);
        }
        start
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(pane) = self.tree.lock().pane_mut(PANE) {
            let _ = pane.kill();
        }
    }
}

fn body(reply: &str) -> (Vec<String>, bool) {
    let lines: Vec<&str> = reply.lines().collect();
    let ok = lines.last().is_some_and(|l| l.starts_with("%end"));
    (
        lines[1..lines.len() - 1]
            .iter()
            .map(|l| (*l).to_string())
            .collect(),
        ok,
    )
}

/// AC1: agent-start types the program into the ready pane, tags the label
/// at once, and replies only after detection — here a hook claim filed
/// 600 ms in. The reply names the detected state and its source.
#[test]
fn agent_start_replies_only_after_a_hook_claim() {
    let f = Fixture::new();
    f.wait_for_shell();
    std::thread::scope(|scope| {
        let started = Instant::now();
        let start = scope.spawn(|| {
            f.run(&format!(
                "agent-start -t %0 -T {DRIVEN_MS} -x cat testagent"
            ))
        });
        let start = f.tagged("testagent", start);
        std::thread::sleep(Duration::from_millis(600));
        assert!(!start.is_finished(), "no reply before detection");
        assert_eq!(f.metadata("agent").as_deref(), Some("testagent"));
        f.report("testagent", "idle", 1);
        let reply = start.join().unwrap();
        let (lines, ok) = body(&reply);
        assert!(ok, "{reply}");
        assert_eq!(lines, vec!["%0 testagent idle hook"]);
        assert!(started.elapsed() >= Duration::from_millis(600));
    });
}

/// The `[daemon.agent-append]` words ride along on the typed line with
/// `{name}` expanded to the pane cwd's basename (what the shell's
/// `$(basename "$PWD")` alias sees). `-x cat` keeps the pane busy so the
/// echoed line is capturable before detection.
#[test]
fn agent_start_appends_the_configured_resume_words() {
    let dir = tempfile::tempdir().unwrap();
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let eff = crate::mux::config::EffectiveConfig {
        agent_append: crate::mux::config::AgentAppend {
            claude: "--continue --name {name}".into(),
            ..crate::mux::config::AgentAppend::default()
        },
        ..crate::mux::config::EffectiveConfig::default()
    };
    let f = Fixture::with_config(eff);
    f.wait_for_shell();
    // Park the shell in the temp dir so the pane cwd (OSC 7 absent, the
    // child's kernel cwd) carries the expansion.
    f.run(&format!(
        "send-keys -t %0 'cd {}' Enter",
        dir.path().display()
    ));
    let deadline = Instant::now() + crate::mux::test_wait::CEILING;
    loop {
        let cwd = f.tree.lock().pane(PANE).and_then(|p| p.persistence_cwd());
        // A host shell without OSC 7 integration reports the child's
        // kernel cwd, whose macOS form resolves /var/folders under
        // /private/var — never string-equal to tempfile's unresolved
        // path. Compare canonical forms so the test is hermetic on both
        // host kinds (measured 2026-10-26: deterministic fail on MiniMac
        // where the shells carry no integration hooks, pass on MacDaddy
        // where they do).
        let want = dir.path().canonicalize().ok();
        if cwd
            .as_deref()
            .and_then(|cwd| cwd.canonicalize().ok())
            .as_ref()
            == want.as_ref()
        {
            break;
        }
        assert!(Instant::now() < deadline, "the pane cwd never moved");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::scope(|scope| {
        let start =
            scope.spawn(|| f.run(&format!("agent-start -t %0 -T {DRIVEN_MS} -x cat claude")));
        let start = f.tagged("claude", start);
        f.wait_for_typed_line(&format!("cat --continue --name {name}"));
        f.report("claude", "idle", 1);
        let (lines, ok) = body(&start.join().unwrap());
        assert!(ok, "{lines:?}");
        assert_eq!(lines, vec!["%0 claude idle hook"]);
    });
}

/// A configured value can never execute: the words are whitespace-split
/// and every one is shell-quoted on typing, so shell syntax in the value
/// lands as literal text inside quotes.
#[test]
fn agent_start_shell_quotes_the_configured_words() {
    let eff = crate::mux::config::EffectiveConfig {
        agent_append: crate::mux::config::AgentAppend {
            claude: "--eval ; echo pwned #".into(),
            ..crate::mux::config::AgentAppend::default()
        },
        ..crate::mux::config::EffectiveConfig::default()
    };
    let f = Fixture::with_config(eff);
    f.wait_for_shell();
    std::thread::scope(|scope| {
        let start =
            scope.spawn(|| f.run(&format!("agent-start -t %0 -T {DRIVEN_MS} -x cat claude")));
        let start = f.tagged("claude", start);
        f.wait_for_typed_line("cat --eval ';' echo pwned '#'");
        f.report("claude", "idle", 1);
        let (_, ok) = body(&start.join().unwrap());
        assert!(ok, "the quoted value still confirms the start");
    });
}

/// The pane's shell may be fish or zsh: a backslash stays out of the quotes,
/// and a leading `=` or `%` is quoted.
#[cfg(unix)]
#[test]
fn the_typed_agent_line_quotes_for_fish_and_zsh_too() {
    let line = super::compose_launch_line(
        None,
        "claude",
        &[r"a\'b".to_string(), "=ls".to_string()],
        &["%self".to_string()],
        None,
        PaneId(0),
    );
    assert_eq!(line, concat!(r"claude 'a'\\''\''b' '=ls' '%self'", "\r"));
}

/// A `working` startup (a spinner) is not readiness, as in herdr: the start
/// keeps waiting until the agent settles to idle, and a deadline hit while
/// still working says so.
#[test]
fn agent_start_waits_through_a_working_startup() {
    let f = Fixture::new();
    f.wait_for_shell();
    std::thread::scope(|scope| {
        let start = scope.spawn(|| {
            f.run(&format!(
                "agent-start -t %0 -T {DRIVEN_MS} -x cat testagent"
            ))
        });
        let start = f.tagged("testagent", start);
        f.report("testagent", "working", 1);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!start.is_finished(), "working is not ready");
        f.report("testagent", "idle", 2);
        let (lines, ok) = body(&start.join().unwrap());
        assert!(ok, "{lines:?}");
        // working -> idle with nothing viewing the pane is stored as done.
        assert_eq!(lines, vec!["%0 testagent done hook"]);
    });
}

/// -T counts from the command, readiness gate included, so it leaves the
/// report seconds of room after the tag.
#[test]
fn agent_start_timeout_names_a_working_agent() {
    let f = Fixture::new();
    f.wait_for_shell();
    std::thread::scope(|scope| {
        let start = scope.spawn(|| f.run("agent-start -t %0 -T 4000 -x cat testagent"));
        let start = f.tagged("testagent", start);
        f.report("testagent", "working", 1);
        let (lines, ok) = body(&start.join().unwrap());
        assert!(!ok);
        assert_eq!(
            lines,
            vec!["agent-start: timed out after 4000ms waiting for testagent on %0 (still working)"]
        );
    });
    assert_eq!(
        f.metadata("agent").as_deref(),
        Some("testagent"),
        "a hook claimed the pane, so the label stays"
    );
}

/// AC1 via the scrape tier: the launched program sets claude's idle OSC
/// title and stays in the foreground (so no shell prompt hook retitles the
/// pane), and the bundled `osc_title_idle` rule confirms the start.
#[test]
fn agent_start_is_confirmed_by_a_scrape_rule() {
    let f = Fixture::new();
    f.wait_for_shell();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| f.scrape_until(&stop));
        let reply = f.run(&format!(
            r#"agent-start -t %0 -T {DRIVEN_MS} -x sh claude -c 'printf "\033]0;\342\234\263 ready\007"; exec sleep 30'"#
        ));
        stop.store(true, Ordering::Relaxed);
        let (lines, ok) = body(&reply);
        assert!(ok, "{reply}");
        assert_eq!(lines, vec!["%0 claude idle scrape"]);
    });
}

/// The stand-in for droid/copilot/cursor: an `sh` running a script named
/// after the agent, which stays alive (the trailing `:` keeps sh from
/// exec'ing `sleep`) and draws nothing a pattern rule matches. The script
/// lives as long as the returned directory.
fn idle_fallback_start(kind: &str, timeout_ms: u64) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let script = dir.path().join(kind);
    std::fs::write(&script, "sleep 30\n:\n").expect("script");
    let command = format!(
        "agent-start -t %0 -T {timeout_ms} -x sh {kind} {}",
        script.display()
    );
    (dir, command)
}

/// droid, copilot, and cursor draw no idle marker: their start is
/// confirmed by the idle fallback once the agent's process is in the pane,
/// and not before the start settle.
#[test]
fn agent_start_confirms_droid_copilot_and_cursor_by_the_idle_fallback() {
    for kind in ["droid", "copilot", "cursor"] {
        let f = Fixture::new();
        f.wait_for_shell();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| f.scrape_live_until(&stop));
            let started = Instant::now();
            let (_script, command) = idle_fallback_start(kind, DRIVEN_MS);
            let reply = f.run(&command);
            stop.store(true, Ordering::Relaxed);
            let (lines, ok) = body(&reply);
            assert!(ok, "{kind}: {reply}");
            assert_eq!(lines, vec![format!("%0 {kind} idle scrape")]);
            let waited = started.elapsed();
            assert!(
                waited >= Duration::from_secs(3),
                "{kind}: settled, {waited:?}"
            );
        });
        assert_eq!(
            f.metadata("agent_state_rule").as_deref(),
            Some(crate::mux::scrape::IDLE_FALLBACK_RULE)
        );
    }
}

/// The fallback needs the agent's process: a program that is not droid
/// never reads as droid idle, so the start times out and untags.
#[test]
fn agent_start_idle_fallback_needs_the_agents_process() {
    let f = Fixture::new();
    f.wait_for_shell();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| f.scrape_live_until(&stop));
        let reply = f.run("agent-start -t %0 -T 1500 -x cat droid");
        stop.store(true, Ordering::Relaxed);
        let (lines, ok) = body(&reply);
        assert!(!ok);
        assert_eq!(
            lines,
            vec!["agent-start: timed out after 1500ms waiting for droid on %0"]
        );
    });
    assert_eq!(f.metadata("agent"), None, "the failed start's tag is gone");
}

/// A deadline inside the settle window cannot be confirmed by the
/// fallback, and the timeout says the agent was seen but still settling.
#[test]
fn agent_start_timeout_inside_the_settle_names_it() {
    let f = Fixture::new();
    f.wait_for_shell();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| f.scrape_live_until(&stop));
        let (_script, command) = idle_fallback_start("droid", 2000);
        let reply = f.run(&command);
        stop.store(true, Ordering::Relaxed);
        let (lines, ok) = body(&reply);
        assert!(!ok);
        assert_eq!(
            lines,
            vec!["agent-start: timed out after 2000ms waiting for droid on %0 (still settling)"]
        );
    });
}

/// No detection inside -T: an error naming the timeout, and the tag
/// agent-start wrote is removed so the label does not linger.
#[test]
fn agent_start_times_out_and_untags() {
    let f = Fixture::new();
    f.wait_for_shell();
    let (lines, ok) = body(&f.run("agent-start -t %0 -T 700 -x cat testagent"));
    assert!(!ok);
    assert_eq!(
        lines,
        vec!["agent-start: timed out after 700ms waiting for testagent on %0"]
    );
    assert_eq!(f.metadata("agent"), None, "the failed start's tag is gone");
}

#[cfg(unix)]
#[test]
fn agent_start_reports_a_missing_program_before_the_timeout() {
    let f = Fixture::new();
    f.wait_for_shell();
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing-agent");
    let reply = f.run(&format!(
        "agent-start -t %0 -T 7000 -x '{}' testagent",
        missing.display()
    ));
    let (lines, ok) = body(&reply);
    assert!(!ok, "{reply}");
    assert!(lines[0].contains("returned to its shell"), "{reply}");
    assert!(lines[0].contains("missing-agent"), "{reply}");
    assert_eq!(f.metadata("agent"), None);
    assert_eq!(f.metadata("agent_launch_argv"), None);
}

#[cfg(unix)]
#[test]
fn agent_start_does_not_mistake_a_bash_shim_for_the_pane_shell() {
    let f = Fixture::new();
    f.wait_for_shell();
    let dir = tempfile::tempdir().unwrap();
    let shim = dir.path().join("droid");
    std::fs::write(&shim, "printf 'SHIM-READY\\n'\nread -r line\n").unwrap();
    // No scrape tick or hook: startup must still be pending when the shell
    // probe sees Bash running the script, not the pane's own shell.
    let reply = f.run(&format!(
        "agent-start -t %0 -T 4000 -x /bin/bash droid '{}'",
        shim.display()
    ));
    f.wait_for_line("SHIM-READY");
    let (lines, ok) = body(&reply);
    assert!(!ok, "{reply}");
    assert_eq!(
        lines,
        vec!["agent-start: timed out after 4000ms waiting for droid on %0"]
    );
}

/// The test-side contract behind [`Fixture::tagged`]: a non-shell in the
/// foreground holds agent-start's readiness gate, so the tag lands late.
/// The fixed-sleep version (report 400 ms in) collided with the start
/// here: "agent-start: pane %0 already hosts agent testagent".
#[test]
fn agent_start_reports_wait_for_the_tag_through_the_readiness_gate() {
    let f = Fixture::new();
    f.wait_for_shell();
    let pid = f.tree.lock().pane(PANE).unwrap().child_pid().unwrap();
    let reply = f.run(&format!("send-keys -t {PANE} 'sleep 1' Enter"));
    assert!(reply.contains("%end"), "{reply}");
    crate::mux::test_wait::until(
        "sleep in the foreground",
        crate::mux::test_wait::CEILING,
        || {
            crate::mux::foreground::ProcessTable::snapshot()
                .and_then(|table| table.foreground_command(pid))
                .filter(|name| name == "sleep")
        },
        String::new,
    );
    std::thread::scope(|scope| {
        let start = scope.spawn(|| {
            f.run(&format!(
                "agent-start -t %0 -T {DRIVEN_MS} -x cat testagent"
            ))
        });
        let start = f.tagged("testagent", start);
        f.report("testagent", "idle", 1);
        let (lines, ok) = body(&start.join().unwrap());
        assert!(ok, "{lines:?}");
        assert_eq!(lines, vec!["%0 testagent idle hook"]);
    });
}

/// A blocked startup is an error, not a ready agent, and a pane already
/// carrying an agent label is refused.
#[test]
fn agent_start_refuses_a_blocked_start_and_a_claimed_pane() {
    let f = Fixture::new();
    f.wait_for_shell();
    std::thread::scope(|scope| {
        let start = scope.spawn(|| {
            f.run(&format!(
                "agent-start -t %0 -T {DRIVEN_MS} -x cat testagent"
            ))
        });
        let start = f.tagged("testagent", start);
        f.report("testagent", "blocked", 1);
        let (lines, ok) = body(&start.join().unwrap());
        assert!(!ok);
        assert!(lines[0].contains("is blocked during startup"), "{lines:?}");
    });
    let (lines, ok) = body(&f.run("agent-start -t %0 -x cat other"));
    assert!(!ok);
    assert_eq!(
        lines,
        vec!["agent-start: pane %0 already hosts agent testagent"]
    );
}

/// AC2: -w blocks through working until the agent settles, and the reply
/// carries the settled state.
#[test]
fn agent_prompt_waits_for_working_then_idle() {
    let f = Fixture::new();
    f.report("testagent", "idle", 1);
    std::thread::scope(|scope| {
        let started = Instant::now();
        let prompt = scope.spawn(|| {
            f.run(&format!(
                "agent-prompt -t %0 -w -T {DRIVEN_MS} -- do the thing"
            ))
        });
        std::thread::sleep(Duration::from_millis(500));
        f.report("testagent", "working", 2);
        std::thread::sleep(Duration::from_millis(500));
        assert!(!prompt.is_finished(), "still working");
        f.report("testagent", "idle", 3);
        let reply = prompt.join().unwrap();
        let (lines, ok) = body(&reply);
        assert!(ok, "{reply}");
        // Nothing views the pane, so the finished turn is `done`.
        assert_eq!(lines, vec!["%0 testagent done hook"]);
        assert!(started.elapsed() >= Duration::from_millis(1000));
    });
}

#[cfg(unix)]
fn prompt_reader(response: &str) -> Fixture {
    let f = Fixture::bare(crate::mux::config::EffectiveConfig::default());
    let reply = f.run(&format!(
        r#"new-session -s agents -- /bin/sh -c 'stty -echo; printf "\033]0;\342\234\263 Ready\007Ready\n"; read -r line; printf "{response}"; read -r line'"#
    ));
    assert!(reply.contains("%end"), "{reply}");
    f.wait_for_line("Ready");
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_metadata("agent", "claude");
    crate::mux::scrape::scrape_tick_with(
        &f.tree,
        &crate::mux::scrape::ScrapeEngine::bundled(),
        None,
    );
    assert_eq!(f.metadata("agent_state").as_deref(), Some("idle"));
    f
}

#[cfg(unix)]
#[test]
fn agent_prompt_scrapes_an_output_only_turn_without_a_tick() {
    let f = prompt_reader(r"Answer to the prompt\n");
    let reply = f.run(&format!("agent-prompt -t %0 -w -T {DRIVEN_MS} -- hello"));
    let (lines, ok) = body(&reply);
    assert!(ok, "{reply}");
    assert_eq!(lines, vec!["%0 claude idle scrape"]);
}

#[cfg(unix)]
#[test]
fn agent_prompt_scrapes_a_title_only_turn_without_a_tick() {
    let f = prompt_reader(r"\033]0;\342\234\263 Answered\007");
    let reply = f.run(&format!("agent-prompt -t %0 -w -T {DRIVEN_MS} -- hello"));
    let (lines, ok) = body(&reply);
    assert!(ok, "{reply}");
    assert_eq!(lines, vec!["%0 claude idle scrape"]);
}

#[cfg(unix)]
#[test]
fn agent_prompt_does_not_return_pre_tick_idle_when_the_screen_is_working() {
    for response in [r"\033]0;\342\240\213 Working\007", r"* Thinking…\n"] {
        let f = prompt_reader(response);
        let reply = f.run("agent-prompt -t %0 -w -T 2000 -- hello");
        let (lines, ok) = body(&reply);
        assert!(!ok, "{response}: {reply}");
        assert!(
            lines[0].ends_with("current state is working"),
            "{response}: {reply}"
        );
    }
}

/// AC2 anti-stall: a prompt nothing reacts to fails as stalled after the
/// effect window instead of reporting the unchanged idle state as a
/// finished turn.
#[test]
fn agent_prompt_reports_a_stall() {
    let f = Fixture::new();
    f.report("testagent", "idle", 1);
    let started = Instant::now();
    let (lines, ok) = body(&f.run(&format!("agent-prompt -t %0 -w -T {DRIVEN_MS} -- hello")));
    assert!(!ok);
    assert_eq!(
        lines,
        vec![
            "agent-prompt: stalled: no working, blocked, or question state on %0 within 5000ms of the prompt; current state is idle"
        ]
    );
    let waited = started.elapsed();
    assert!(
        // timing: relative to -T 90000, far over the 5 s stall window.
        waited >= Duration::from_secs(5) && waited < Duration::from_secs(45),
        "{waited:?}"
    );
}

/// The seen flip (`done` → `idle`, written when a client views the pane)
/// is not activity: a prompt whose only state change is that flip still
/// reports the stall.
#[test]
fn the_seen_flip_does_not_pass_the_gate() {
    let f = Fixture::new();
    f.report("testagent", "working", 1);
    f.report("testagent", "idle", 2);
    assert_eq!(f.metadata("agent_state").as_deref(), Some("done"));
    std::thread::scope(|scope| {
        let prompt = scope.spawn(|| f.run("agent-prompt -t %0 -w -T 7000 -- hi"));
        std::thread::sleep(Duration::from_millis(300));
        f.tree
            .lock()
            .pane_mut(PANE)
            .unwrap()
            .set_metadata("agent_state", "idle");
        let (lines, ok) = body(&prompt.join().unwrap());
        assert!(!ok);
        assert!(lines[0].starts_with("agent-prompt: stalled"), "{lines:?}");
    });
}

/// A working→idle bounce between two polls still counts as the prompt's
/// effect; -T bounds the whole wait.
#[test]
fn a_fast_bounce_passes_the_gate_and_minus_t_bounds_the_wait() {
    let f = Fixture::new();
    f.report("testagent", "idle", 1);
    std::thread::scope(|scope| {
        let prompt = scope.spawn(|| f.run("agent-prompt -t %0 -w -u done -T 8000 -- go"));
        std::thread::sleep(Duration::from_millis(400));
        f.report("testagent", "working", 2);
        f.report("testagent", "idle", 3);
        let (lines, ok) = body(&prompt.join().unwrap());
        assert!(ok, "{lines:?}");
        assert_eq!(lines, vec!["%0 testagent done hook"]);
    });
    f.report("testagent", "working", 4);
    let started = Instant::now();
    let (lines, ok) = body(&f.run("agent-prompt -t %0 -w -T 600 -- more"));
    assert!(!ok);
    assert_eq!(
        lines,
        vec!["agent-prompt: timed out after 600ms on %0; current state is working"]
    );
    // timing: relative to -T 600, far under a default wait.
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// The prompt reaches the pane's PTY, then Enter submits it (the shell
/// runs it as a command line).
#[test]
fn agent_prompt_sends_text_then_enter() {
    let f = Fixture::new();
    f.wait_for_shell();
    f.report("testagent", "idle", 1);
    let (lines, ok) = body(&f.run(r#"agent-prompt -t %0 echo PROMPT""-LANDED"#));
    assert!(ok, "{lines:?}");
    f.wait_for_line("PROMPT-LANDED");
}

/// Refusals: no agent, a blocked agent.
#[test]
fn agent_prompt_refuses_unclaimed_and_blocked_panes() {
    let f = Fixture::new();
    let (lines, ok) = body(&f.run("agent-prompt -t %0 hi"));
    assert!(!ok);
    assert_eq!(lines, vec!["agent-prompt: pane %0 has no agent"]);
    f.report("testagent", "blocked", 1);
    let (lines, ok) = body(&f.run("agent-prompt -t %0 hi"));
    assert!(!ok);
    assert_eq!(
        lines,
        vec!["agent-prompt: testagent on %0 is blocked and requires interactive input"]
    );
}

/// Refusals: a question-state agent, beside the blocked case above.
#[test]
fn agent_prompt_refuses_question_panes() {
    let f = Fixture::new();
    f.report("testagent", "question", 1);
    let (lines, ok) = body(&f.run("agent-prompt -t %0 hi"));
    assert!(!ok);
    assert_eq!(
        lines,
        vec!["agent-prompt: testagent on %0 is asking a question and requires interactive input"]
    );
}

/// AC3: a hook-authoritative pane explains as `hook` with its reporter and
/// says the scrape tier is skipped; a scraped pane names the stored rule,
/// the rule matching the live screen, and the bundled pattern file.
#[test]
fn agent_explain_names_hook_and_scrape_sources() {
    let f = Fixture::new();
    let (lines, ok) = body(&f.run("agent-explain -t %0"));
    assert!(!ok);
    assert_eq!(lines, vec!["agent-explain: pane %0 has no agent label"]);

    f.report("claude", "working", 1);
    let (lines, ok) = body(&f.run("agent-explain -t %0"));
    assert!(ok);
    let version = lines
        .iter()
        .find(|l| l.starts_with("patterns-version "))
        .cloned()
        .expect("the set's version is named");
    assert_eq!(
        lines,
        vec![
            "pane %0".to_string(),
            "agent claude".to_string(),
            "state working".to_string(),
            "source hook".to_string(),
            "hook-source test:hook".to_string(),
            "hook-seq 1".to_string(),
            "patterns bundled:patterns/claude.toml".to_string(),
            version,
            "scrape skipped hook-authoritative".to_string(),
        ]
    );

    {
        let mut guard = f.tree.lock();
        let pane = guard.pane_mut(PANE).unwrap();
        crate::mux::hooks::clear_agent_claim(pane);
        pane.set_metadata("agent", "claude");
        pane.terminal()
            .write()
            .process("\x1b]0;\u{2733} ready\x07".as_bytes());
    }
    crate::mux::scrape::scrape_tick_with(
        &f.tree,
        &crate::mux::scrape::ScrapeEngine::bundled(),
        None,
    );
    let (lines, ok) = body(&f.run("agent-explain -t %0"));
    assert!(ok, "{lines:?}");
    for want in [
        "state idle",
        "source scrape",
        "rule osc_title_idle",
        "patterns bundled:patterns/claude.toml",
        "live-rule osc_title_idle state=idle priority=250 region=osc_title",
    ] {
        assert!(lines.iter().any(|l| l == want), "{want}: {lines:?}");
    }
    assert!(
        lines.iter().any(|l| l.starts_with("rules-evaluated ")),
        "{lines:?}"
    );
}

/// The activity counter moves only on entries into working/blocked.
#[test]
fn agent_activity_counts_only_working_and_blocked_entries() {
    let f = Fixture::new();
    f.report("testagent", "idle", 1);
    assert_eq!(f.activity(), 0);
    f.report("testagent", "working", 2);
    f.report("testagent", "working", 3);
    assert_eq!(f.activity(), 1, "a repeat is not a new entry");
    f.report("testagent", "blocked", 4);
    f.report("testagent", "idle", 5);
    assert_eq!(f.activity(), 2);
}

/// AC1: adopt-pane labels a live pane the user started an agent in, and
/// the classification runs once, now — a claude idle title on the screen
/// yields the roster row with no scrape tick and no hook report.
#[test]
fn adopt_pane_labels_the_pane_and_classifies_at_once() {
    let f = Fixture::quiet();
    let terminal = f.tree.lock().pane(PANE).unwrap().terminal();
    let title = String::from("\x1b]2;\u{2733} ready\x07");
    terminal.write().process(title.as_bytes());
    drop(terminal);

    let reply = f.run("adopt-pane -t %0 claude");
    let (lines, ok) = body(&reply);
    assert!(ok, "{reply}");
    assert_eq!(
        lines,
        vec!["%0 claude idle scrape"],
        "the classifier read title {:?}; screen {:?}",
        f.tree.lock().pane(PANE).unwrap().terminal().read().title(),
        f.tree
            .lock()
            .pane(PANE)
            .unwrap()
            .terminal()
            .read()
            .content(),
    );
    assert_eq!(f.metadata("agent").as_deref(), Some("claude"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("scrape"));
    let roster = f.run("list-agents");
    assert!(roster.contains("%0 claude idle scrape"), "{roster}");
}

/// A pane already carrying an agent label — here a hook claim — is
/// refused; adoption never overwrites another reporter's claim.
#[test]
fn adopt_pane_refuses_a_pane_that_already_hosts_an_agent() {
    let f = Fixture::quiet();
    f.report("claude", "idle", 1);

    let reply = f.run("adopt-pane -t %0 claude");
    let (_, ok) = body(&reply);
    assert!(!ok, "{reply}");
    assert!(reply.contains("already hosts agent claude"), "{reply}");
}

/// A kind without a scrape pattern set is refused: the tier is what keeps
/// the adopted pane's row populated between states.
#[test]
fn adopt_pane_refuses_kinds_without_scrape_patterns() {
    let f = Fixture::quiet();

    let reply = f.run("adopt-pane -t %0 zeta-agent");
    let (_, ok) = body(&reply);
    assert!(!ok, "{reply}");
    assert!(reply.contains("no scrape patterns for"), "{reply}");
}

/// With no rule matching the live screen the reply says `unknown none` —
/// and the roster stays without the row (no state, no row) until the
/// tick's rules or fallback find one, never a guessed idle.
#[test]
fn adopt_pane_without_a_matching_rule_reports_unknown_and_no_roster_row() {
    let f = Fixture::quiet();

    let reply = f.run("adopt-pane -t %0 claude");
    let (lines, ok) = body(&reply);
    assert!(ok, "{reply}");
    assert_eq!(lines, vec!["%0 claude unknown none"]);
    let roster = f.run("list-agents");
    assert!(
        !roster.contains("%0 claude"),
        "no state, no roster row: {roster}"
    );
}

/// The roster's activity signal (par-director's card): an accepted hook
/// report stamps `last_report_at`, the row carries `last_activity_at` (the
/// later of report and pane output), and a `working` agent whose activity
/// is five minutes stale derives `stalled=1` — a hung tool call is
/// distinguishable from active work. The quiet fixture's `sleep` pane
/// never produces output, so the faked report stamp is the whole activity
/// signal and the stall is deterministic.
#[test]
fn the_roster_carries_activity_timestamps_and_derives_stalled() {
    let f = Fixture::quiet();
    f.report("claude", "working", 1);

    let roster = f.run("list-agents");
    let row = roster
        .lines()
        .find(|l| l.starts_with("%0 claude working hook"))
        .expect("the reported pane is on the roster: {roster}");
    let tokens = row
        .split_whitespace()
        .filter(|t| t.contains('='))
        .map(|t| t.split_once('=').unwrap())
        .collect::<Vec<_>>();
    let token = |key: &str| {
        tokens
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    };
    let report_at: u64 = token("last_report_at")
        .expect("the report stamped last_report_at")
        .parse()
        .expect("epoch ms");
    let activity: u64 = token("last_activity_at")
        .expect("activity is at least the report")
        .parse()
        .expect("epoch ms");
    let now = crate::mux::pane::now_epoch_ms();
    assert!(
        now.saturating_sub(report_at) < 60_000,
        "the stamp is current: {report_at} vs {now}"
    );
    assert!(
        activity >= report_at,
        "activity is the later of report and output: {activity} < {report_at}"
    );
    assert!(
        token("stalled").is_none(),
        "a freshly-reported working agent is not stalled: {row}"
    );

    // Fake the report six minutes old (the sleep pane produces no output,
    // so the report stamp IS the activity): the derived flag flips on.
    let stale = now.saturating_sub(6 * 60 * 1000);
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_report_at_for_test(stale);
    let roster = f.run("list-agents");
    let row = roster
        .lines()
        .find(|l| l.starts_with("%0 claude working hook"))
        .expect("the pane is still on the roster: {roster}");
    assert!(
        row.split_whitespace().any(|t| t == "stalled=1"),
        "five minutes of silence on a working agent reads stalled: {row}"
    );
    assert!(
        row.contains(&format!("last_activity_at={stale}")),
        "the activity timestamp surfaces: {row}"
    );

    // The state gate: the same silence on a `done` agent is not a stall.
    f.report("claude", "done", 2);
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_report_at_for_test(stale);
    let roster = f.run("list-agents");
    let row = roster
        .lines()
        .find(|l| l.starts_with("%0 claude done hook"))
        .expect("the done row: {roster}");
    assert!(
        !row.split_whitespace().any(|t| t == "stalled=1"),
        "stalled derives only for working: {row}"
    );
}

/// The token `key`'s value on a roster row, or `None` when absent.
fn row_token(row: &str, key: &str) -> Option<String> {
    row.split_whitespace()
        .find_map(|t| t.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

/// The pane's roster row on a one-pane fixture.
fn working_row(f: &Fixture) -> String {
    let roster = f.run("list-agents");
    roster
        .lines()
        .find(|l| l.starts_with("%0 claude working hook"))
        .unwrap_or_else(|| panic!("the pane is on the roster: {roster}"))
        .to_string()
}

/// A hook claim whose agent is `claude` with a transcript on disk, six
/// minutes past its last report: with output the only signal, that reads
/// stalled. Returns the transcript and the fixed table in which the
/// pane's child runs `claude -p` (the CPU walk reads the same tree).
fn stale_print_worker(
    f: &Fixture,
    transcript: &tempfile::NamedTempFile,
) -> (crate::mux::foreground::ProcessTable, i32, i32) {
    f.report("claude", "working", 1);
    std::fs::write(transcript.path(), b"{\"type\":\"user\"}\n").expect("seed the transcript");
    let (reply, _) = crate::mux::hooks::handle_report(
        &format!(
            r#"{{"id":1,"method":"pane.report_agent_session","params":{{"pane_id":"{PANE}","agent":"claude","seq":2,"source":"test:hook","agent_session_id":"sess-print","agent_session_path":"{}"}}}}"#,
            transcript.path().display()
        ),
        &f.tree,
    );
    assert!(
        reply.contains("\"ok\""),
        "the session report lands: {reply}"
    );
    let child = f.tree.lock().pane(PANE).unwrap().child_pid().unwrap();
    let agent_pid = child as i32 + 8000;
    let table = crate::mux::foreground::ProcessTable::with_fixed_argv(&[
        (
            child as i32,
            1,
            Some(vec!["sleep".to_string(), "300".to_string()]),
        ),
        (
            agent_pid,
            child as i32,
            Some(vec![
                "claude".to_string(),
                "-p".to_string(),
                "do the work".to_string(),
            ]),
        ),
        (
            agent_pid + 1,
            agent_pid,
            Some(vec!["cargo".to_string(), "test".to_string()]),
        ),
    ]);
    let stale = crate::mux::pane::now_epoch_ms().saturating_sub(6 * 60 * 1000);
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_report_at_for_test(stale);
    (table, agent_pid, agent_pid + 1)
}

/// Print-mode liveness (par-vibe-con's card): a headless `claude -p`
/// worker writes nothing to its PTY until it finishes, so with output the
/// only signal every worker past five minutes read `stalled=1`. The daemon
/// now also counts the signals such a pane still gives off — its session
/// transcript growing, and its process tree burning CPU — as activity, and
/// marks the pane `print=1` from the agent's own argv. The first
/// observation of each signal is only a baseline.
#[test]
fn a_print_mode_worker_whose_transcript_advances_is_not_stalled() {
    let f = Fixture::quiet();
    let transcript = tempfile::NamedTempFile::new().expect("transcript");
    let (table, agent_pid, tool_pid) = stale_print_worker(&f, &transcript);
    let cpu = |pid: u32| match pid as i32 {
        p if p == agent_pid => Some(1_000u64),
        p if p == tool_pid => Some(500u64),
        _ => None,
    };
    assert!(
        working_row(&f).contains("stalled=1"),
        "six silent minutes read stalled before any progress signal"
    );

    // First tick: baselines only — nothing has advanced yet.
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        row.split_whitespace().any(|t| t == "stalled=1"),
        "a first observation is a baseline, not progress: {row}"
    );
    assert!(
        row.split_whitespace().any(|t| t == "print=1"),
        "the agent's own -p argv marks the pane print-mode: {row}"
    );
    assert!(
        row_token(&row, "progress").is_none(),
        "no progress signal has advanced yet: {row}"
    );

    // The transcript grows: the worker is alive although its PTY is silent.
    let mut transcript_file = std::fs::OpenOptions::new()
        .append(true)
        .open(transcript.path())
        .expect("open the transcript");
    std::io::Write::write_all(&mut transcript_file, b"{\"type\":\"assistant\"}\n").expect("append");
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        !row.split_whitespace().any(|t| t == "stalled=1"),
        "a growing transcript is activity: {row}"
    );
    assert_eq!(
        row_token(&row, "progress").as_deref(),
        Some("transcript"),
        "the row names the signal that advanced: {row}"
    );
    let progress_at: u64 = row_token(&row, "last_progress_at")
        .expect("the progress stamp surfaces")
        .parse()
        .expect("epoch ms");
    let activity_at: u64 = row_token(&row, "last_activity_at")
        .expect("the activity stamp surfaces")
        .parse()
        .expect("epoch ms");
    let now = crate::mux::pane::now_epoch_ms();
    assert!(
        now.saturating_sub(progress_at) < 60_000,
        "the progress stamp is current: {progress_at} vs {now}"
    );
    assert!(
        activity_at >= progress_at,
        "progress feeds last_activity_at: {activity_at} < {progress_at}"
    );

    // It stops producing: a tick sees the same transcript, and six minutes
    // past the last progress the pane reads stalled again — the hung
    // print-mode worker is still distinguishable.
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_progress_at_for_test(now.saturating_sub(6 * 60 * 1000));
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        row.split_whitespace().any(|t| t == "stalled=1"),
        "a print-mode worker that stopped producing reads stalled: {row}"
    );
    assert_eq!(
        row_token(&row, "progress").as_deref(),
        Some("transcript"),
        "the row keeps naming the last signal: {row}"
    );
}

/// O1 (card 01a2496d): a print-mode worker whose transcript's last
/// request/reply entry is an open `api-request` is waiting on its model —
/// activity on the very first tick (a state, not a delta), held across
/// every silent tick of a long turn, and ended by the reply entry, after
/// which the genuinely-stuck shape stalls again.
#[test]
fn a_print_mode_worker_with_a_model_request_in_flight_is_not_stalled() {
    let f = Fixture::quiet();
    let transcript = tempfile::NamedTempFile::new().expect("transcript");
    let (table, agent_pid, _tool_pid) = stale_print_worker(&f, &transcript);
    let cpu = |pid: u32| match pid as i32 {
        p if p == agent_pid => Some(1_000u64),
        _ => None,
    };
    // The tail shows an open request with the live metadata after it.
    std::fs::write(
        transcript.path(),
        b"{\"type\":\"api-request\"}\n{\"type\":\"last-prompt\"}\n",
    )
    .expect("seed");
    assert!(
        working_row(&f).split_whitespace().any(|t| t == "stalled=1"),
        "six silent minutes read stalled before any tick"
    );

    // The first tick sees the open request: active at once, named.
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        !row.split_whitespace().any(|t| t == "stalled=1"),
        "an open model request is activity: {row}"
    );
    assert_eq!(
        row_token(&row, "progress").as_deref(),
        Some("request"),
        "the row names the hold: {row}"
    );

    // The turn runs long: the transcript unchanged, the request still
    // open, a silent six minutes re-stamps every tick — the clock never
    // stales mid-turn.
    let now = crate::mux::pane::now_epoch_ms();
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_progress_at_for_test(now.saturating_sub(6 * 60 * 1000));
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        !row.split_whitespace().any(|t| t == "stalled=1"),
        "the hold persists across a silent six minutes: {row}"
    );

    // The reply lands: the hold ends, and six silent minutes later the
    // genuinely-stuck worker stalls again (the parent card's contract).
    std::fs::write(transcript.path(), b"{\"type\":\"assistant\"}\n").expect("record the reply");
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let now = crate::mux::pane::now_epoch_ms();
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_progress_at_for_test(now.saturating_sub(6 * 60 * 1000));
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &cpu);
    let row = working_row(&f);
    assert!(
        row.split_whitespace().any(|t| t == "stalled=1"),
        "no open request, no growth, a still transcript stalls: {row}"
    );
    assert_ne!(
        row_token(&row, "progress").as_deref(),
        Some("request"),
        "the hold ended with the reply: {row}"
    );
}

/// The other signal: a transcript-quiet worker whose tool subprocess burns
/// CPU is working, not stalled. An agent's own idle tick-over (measured at
/// 10-30 ms/s on a live host) stays under the bar, so an idle process
/// tree alone never reads as progress.
#[test]
fn a_print_mode_worker_whose_tools_burn_cpu_is_not_stalled() {
    let f = Fixture::quiet();
    let transcript = tempfile::NamedTempFile::new().expect("transcript");
    let (table, agent_pid, tool_pid) = stale_print_worker(&f, &transcript);
    let mut cpu: std::collections::HashMap<i32, u64> = [(agent_pid, 1_000u64), (tool_pid, 500u64)]
        .into_iter()
        .collect();
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &|pid: u32| {
        cpu.get(&(pid as i32)).copied()
    });

    // The agent's own idle tick-over since the baseline: under the bar.
    cpu.insert(agent_pid, 1_120);
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &|pid: u32| {
        cpu.get(&(pid as i32)).copied()
    });
    assert!(
        working_row(&f).split_whitespace().any(|t| t == "stalled=1"),
        "an idle agent's tick-over is not progress"
    );

    // The tool runs: the tree's CPU jumps, and the row clears.
    cpu.insert(tool_pid, 1_500);
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &|pid: u32| {
        cpu.get(&(pid as i32)).copied()
    });
    let row = working_row(&f);
    assert!(
        !row.split_whitespace().any(|t| t == "stalled=1"),
        "a burning tool tree is activity: {row}"
    );
    assert_eq!(
        row_token(&row, "progress").as_deref(),
        Some("process"),
        "the row names the signal that advanced: {row}"
    );
}

/// A worker whose tree keeps burning stays clear across ticks (each tick's
/// increase counts anew), and one that goes quiet again reads stalled once
/// the last progress ages past the threshold.
#[test]
fn a_print_mode_worker_stays_clear_while_its_tools_burn_and_stalls_when_they_stop() {
    let f = Fixture::quiet();
    let transcript = tempfile::NamedTempFile::new().expect("transcript");
    let (table, agent_pid, tool_pid) = stale_print_worker(&f, &transcript);
    let mut tool_cpu = 500u64;
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &|pid: u32| match pid as i32 {
        p if p == agent_pid => Some(1_000u64),
        p if p == tool_pid => Some(tool_cpu),
        _ => None,
    });
    for _ in 0..3 {
        tool_cpu += 1_000;
        crate::mux::progress::progress_tick_with(
            &f.tree,
            Some(&table),
            &|pid: u32| match pid as i32 {
                p if p == agent_pid => Some(1_000u64),
                p if p == tool_pid => Some(tool_cpu),
                _ => None,
            },
        );
        let row = working_row(&f);
        assert!(
            !row.split_whitespace().any(|t| t == "stalled=1"),
            "a tree that keeps burning keeps the row clear: {row}"
        );
    }
    // Quiet again: the tool exits, and six minutes later the pane reads
    // stalled — the transcript never moved.
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_progress_at_for_test(
            crate::mux::pane::now_epoch_ms().saturating_sub(6 * 60 * 1000),
        );
    crate::mux::progress::progress_tick_with(&f.tree, Some(&table), &|pid: u32| match pid as i32 {
        p if p == agent_pid => Some(1_000u64),
        p if p == tool_pid => Some(tool_cpu),
        _ => None,
    });
    assert!(
        working_row(&f).split_whitespace().any(|t| t == "stalled=1"),
        "a tree that stopped burning ages into stalled"
    );
}

/// The print-mode marker follows the agent's own argv, not the prompt it
/// was given: the flag is read from the agent process in the pane's tree,
/// and an interactive claude carries no marker.
#[test]
fn the_print_marker_follows_the_agent_argv() {
    let f = Fixture::quiet();
    f.report("claude", "working", 1);
    let child = f.tree.lock().pane(PANE).unwrap().child_pid().unwrap();
    let agent_pid = child as i32 + 8000;
    let with_argv = |argv: &[&str]| {
        crate::mux::foreground::ProcessTable::with_fixed_argv(&[
            (
                child as i32,
                1,
                Some(vec!["sleep".to_string(), "300".to_string()]),
            ),
            (
                agent_pid,
                child as i32,
                Some(argv.iter().map(|a| a.to_string()).collect::<Vec<_>>()),
            ),
        ])
    };
    let no_cpu = |_: u32| None;

    let interactive = with_argv(&["claude", "--resume", "sess-1"]);
    crate::mux::progress::progress_tick_with(&f.tree, Some(&interactive), &no_cpu);
    assert!(
        row_token(&working_row(&f), "print").is_none(),
        "an interactive claude carries no print marker"
    );

    // The prompt text is one argv element that mentions -p: not a flag.
    let print = with_argv(&["node", "/x/claude/cli.js", "--print", "fix -p now"]);
    crate::mux::progress::progress_tick_with(&f.tree, Some(&print), &no_cpu);
    assert_eq!(
        row_token(&working_row(&f), "print").as_deref(),
        Some("1"),
        "the --print flag marks the pane"
    );

    // The prompt is exactly `-p` behind a `--` separator: interactive.
    let dashed = with_argv(&["claude", "--", "-p"]);
    crate::mux::progress::progress_tick_with(&f.tree, Some(&dashed), &no_cpu);
    assert!(
        row_token(&working_row(&f), "print").is_none(),
        "a prompt behind -- is a prompt"
    );
}

/// End to end over the real process table and sysinfo (unix): a pane whose
/// child tree really burns CPU clears its stall through the production
/// tick, with no hook report and no output.
#[test]
#[cfg(unix)]
fn the_real_tick_clears_a_stall_for_a_burning_process_tree() {
    let f = Fixture::bare(crate::mux::config::EffectiveConfig::default());
    let reply = f.run("new-session -s agents -- sh -c 'while :; do :; done'");
    assert!(reply.contains("%end"), "{reply}");
    f.report("claude", "working", 1);
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_last_report_at_for_test(
            crate::mux::pane::now_epoch_ms().saturating_sub(6 * 60 * 1000),
        );
    assert!(
        working_row(&f).split_whitespace().any(|t| t == "stalled=1"),
        "silent and six minutes past the report: stalled"
    );
    // Every tick restarts the CPU baseline, so a short interval needs
    // nearly a full core to cross the bar. The interval grows to the
    // daemon's own, where a loaded host's share of a core is enough.
    crate::mux::progress::progress_tick(&f.tree);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut interval = Duration::from_millis(300);
    loop {
        std::thread::sleep(interval);
        interval = (interval * 2).min(crate::mux::progress::PROGRESS_INTERVAL);
        crate::mux::progress::progress_tick(&f.tree);
        let row = working_row(&f);
        if !row.split_whitespace().any(|t| t == "stalled=1") {
            assert_eq!(
                row_token(&row, "progress").as_deref(),
                Some("process"),
                "the real tick names its signal: {row}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a burning tree never cleared the stall: {row}"
        );
    }
}

/// The control verb's set form: the parked state, its message, and the
/// `self` provenance show in list-agents — the same claim a hook report
/// writes, the same activity stamp.
#[test]
fn report_state_sets_state_message_and_self_source() {
    let f = Fixture::new();
    let reply = f.run("report-state -t %0 -a claude -s working -m 'awaiting 2 background agents'");
    assert!(!reply.contains("%error"), "set failed: {reply}");
    assert!(
        reply.contains("%0 claude working self"),
        "the reply mirrors the roster row: {reply}"
    );
    assert_eq!(f.metadata("agent_state").as_deref(), Some("working"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("self"));
    assert_eq!(
        f.metadata("agent_message").as_deref(),
        Some("awaiting 2 background agents")
    );
    // The activity stamp: an accepted self report IS the agent's liveness,
    // same as a hook report.
    let roster = f.run("list-agents");
    let row = roster
        .lines()
        .find(|l| l.starts_with("%0 claude working self"))
        .expect("the roster row: {roster}");
    assert!(
        row.contains("reason=") && row.contains("last_report_at=") && row.contains("ws="),
        "message, activity stamp, and workspace ride the row: {row}"
    );
}

/// The clear form (`-s` omitted) reports idle through the same path —
/// derived to `done` for a pane no viewer shows, exactly like a hook's
/// idle — and the next hook report re-takes the state column.
#[test]
fn report_state_bare_form_clears_and_a_hook_reclaims() {
    let f = Fixture::new();
    f.run("report-state -t %0 -a claude -s working");
    // No client views the pane, so the idle derives to done (the seen-once
    // rule the hook path shares).
    let reply = f.run("report-state -t %0");
    assert!(!reply.contains("%error"), "clear failed: {reply}");
    assert!(
        reply.contains("%0 claude done scrape"),
        "the unseen clear stores done and hands the pane back to scrape: {reply}"
    );
    assert_eq!(f.metadata("agent_state").as_deref(), Some("done"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("scrape"));
    // Hook authority wins back the column.
    f.report("claude", "working", 1);
    assert_eq!(f.metadata("agent_state").as_deref(), Some("working"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("hook"));
}

/// PM-035: the bare clear returns a pane no hook ever reported on to the
/// scrape tier, so its roster row tracks the agent again instead of
/// freezing at `done self`.
#[test]
fn report_state_bare_clear_returns_a_scrape_pane_to_scrape() {
    let f = Fixture::quiet();
    f.run("report-state -t %0 -a claude -s working -m parked");
    let reply = f.run("report-state -t %0");
    assert!(!reply.contains("%error"), "clear failed: {reply}");
    assert!(
        reply.contains("%0 claude done scrape"),
        "the reply names the restored authority: {reply}"
    );
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("scrape"));
    // The tick owns the state again: a claude working title wins.
    let terminal = f.tree.lock().pane(PANE).unwrap().terminal();
    terminal
        .write()
        .process("\x1b]2;\u{2802} Working\x07".as_bytes());
    drop(terminal);
    let engine = crate::mux::scrape::ScrapeEngine::bundled();
    crate::mux::scrape::scrape_tick_with(&f.tree, &engine, None);
    assert_eq!(f.metadata("agent_state").as_deref(), Some("working"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("scrape"));
}

/// A pane a hook HAS reported on keeps self authority after the clear: the
/// hook's own next report re-takes the state, as documented.
#[test]
fn report_state_bare_clear_keeps_self_authority_after_a_hook_reported() {
    let f = Fixture::quiet();
    f.report("claude", "working", 1);
    f.run("report-state -t %0 -s blocked -m parked");
    f.run("report-state -t %0");
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("self"));
}

/// PM-031: a hook pane whose state the screen override moved says so in
/// `agent-explain` instead of claiming pure hook authority.
#[test]
fn agent_explain_names_the_screen_override_on_a_hook_pane() {
    let f = Fixture::new();
    f.report("claude", "working", 1);
    f.tree
        .lock()
        .pane_mut(PANE)
        .unwrap()
        .set_metadata("agent_state_rule", "hook+scrape:permission_dialog");
    let (lines, ok) = body(&f.run("agent-explain -t %0"));
    assert!(ok);
    assert!(
        lines.contains(&"rule hook+scrape:permission_dialog".to_string()),
        "the override rule is named: {lines:?}"
    );
    assert!(
        lines.contains(
            &"scrape skipped hook-authoritative, bounded screen override applied".to_string()
        ),
        "the skip line admits the override: {lines:?}"
    );
}

/// `-a` omitted resolves to the pane's existing claim's label — the
/// parked pane is the agent that already claimed it.
#[test]
fn report_state_defaults_the_agent_to_the_existing_claim() {
    let f = Fixture::new();
    f.report("claude", "working", 1);
    let reply = f.run("report-state -t %0 -s blocked -m 'needs input'");
    assert!(!reply.contains("%error"), "set failed: {reply}");
    assert!(
        reply.contains("%0 claude blocked self"),
        "the label rides from the claim: {reply}"
    );
}

/// A pane with no claim and no `-a` has nothing to report under.
#[test]
fn report_state_on_an_unclaimed_pane_without_agent_errors() {
    let f = Fixture::new();
    let reply = f.run("report-state -t %0 -s working");
    assert!(
        reply.contains("%error") && reply.contains("carries no agent label"),
        "unclaimed + unlabeled must %error: {reply}"
    );
    assert_eq!(f.metadata("agent_state"), None, "nothing written");
}

/// Self authority is the scrape tier's to respect: a tick after the park
/// leaves the parked state alone, the structural precedence rule a hook
/// claim has always had.
#[test]
fn report_state_self_authority_is_not_scraped() {
    let f = Fixture::quiet();
    f.run("report-state -t %0 -a claude -s working -m parked");
    let engine = crate::mux::scrape::ScrapeEngine::bundled();
    crate::mux::scrape::scrape_tick_with(&f.tree, &engine, None);
    assert_eq!(f.metadata("agent_state").as_deref(), Some("working"));
    assert_eq!(f.metadata("agent_state_source").as_deref(), Some("self"));
}

/// Killing a hook-claimed pane broadcasts `%agent-released` — the reaper's
/// own-death path answers with `%pane-exited`, but the explicit kill-pane
/// had no notice at all, so roster consumers (the streamer's watcher)
/// kept the row as a ghost in every later snapshot (the mux-xr kill-pane
/// fault).
#[test]
fn kill_pane_of_a_claimed_pane_broadcasts_the_release() {
    let f = Fixture::new();
    // A broadcast sink so the test reads what a control client receives.
    let (sink_tx, sink) = crate::mux::server::client_channel();
    f.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    f.report("claude", "blocked", 1);
    assert!(
        f.run("list-agents").contains("%0 claude blocked hook"),
        "the claim rides the roster before the kill"
    );
    let reply = f.run("kill-pane -t %0");
    assert!(!reply.contains("%error"), "kill failed: {reply}");
    let lines: Vec<String> = sink.try_iter().collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("%agent-released %0 claude")),
        "the release rides the broadcast: {lines:?}"
    );
    // The row is gone from the daemon roster, and the broadcast set has
    // the release ahead of the removal geometry (window-close for the
    // emptied window).
    assert!(
        !f.run("list-agents").contains("claude"),
        "the row is gone: {}",
        f.run("list-agents")
    );
    let release_index = lines
        .iter()
        .position(|l| l.contains("%agent-released"))
        .expect("release present");
    let window_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("window close present");
    assert!(
        release_index < window_close,
        "the release precedes the removal geometry: {lines:?}"
    );
}

/// Killing a WINDOW whose pane carries a claim broadcasts
/// `%agent-released` ahead of the removal geometry — kill-pane's
/// ghost-row rule generalized to the window cascade. Without it the
/// killed window's claimed row ghosts in every later roster snapshot.
#[test]
fn kill_window_of_a_claimed_pane_broadcasts_the_release() {
    let f = Fixture::new();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    f.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    f.report("claude", "blocked", 1);
    assert!(
        f.run("list-agents").contains("%0 claude blocked hook"),
        "the claim rides the roster before the kill"
    );
    let reply = f.run("kill-window -t @0");
    assert!(!reply.contains("%error"), "kill failed: {reply}");
    let lines: Vec<String> = sink.try_iter().collect();
    let release_index = lines
        .iter()
        .position(|l| l.contains("%agent-released %0 claude"))
        .expect("release present");
    let window_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("window close present");
    assert!(
        release_index < window_close,
        "the release precedes the removal geometry: {lines:?}"
    );
    assert!(
        !f.run("list-agents").contains("claude"),
        "the row is gone: {}",
        f.run("list-agents")
    );
}

/// Same contract for kill-session: every claimed pane the session
/// cascade removes releases first, the `%window-close` lines follow.
#[test]
fn kill_session_of_a_claimed_pane_broadcasts_the_release() {
    let f = Fixture::new();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    f.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    f.report("claude", "blocked", 1);
    assert!(
        f.run("list-agents").contains("%0 claude blocked hook"),
        "the claim rides the roster before the kill"
    );
    let reply = f.run("kill-session -t agents");
    assert!(!reply.contains("%error"), "kill failed: {reply}");
    let lines: Vec<String> = sink.try_iter().collect();
    let release_index = lines
        .iter()
        .position(|l| l.contains("%agent-released %0 claude"))
        .expect("release present");
    let window_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("window close present");
    let sessions_changed = lines
        .iter()
        .position(|l| l.contains("%sessions-changed"))
        .expect("sessions changed present");
    assert!(
        release_index < window_close && release_index < sessions_changed,
        "the release precedes the removal geometry: {lines:?}"
    );
    assert!(
        !f.run("list-agents").contains("claude"),
        "the row is gone: {}",
        f.run("list-agents")
    );
}

/// Same contract for kill-workspace (`kill-workspace` also rides the
/// shared kill_target): the workspace cascade's claimed panes release
/// before `%window-close` / `%sessions-changed` / `%workspaces-changed`.
#[test]
fn kill_workspace_of_a_claimed_pane_broadcasts_the_release() {
    let f = Fixture::new();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    f.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    f.report("claude", "blocked", 1);
    assert!(
        f.run("list-agents").contains("%0 claude blocked hook"),
        "the claim rides the roster before the kill"
    );
    let reply = f.run("kill-workspace -t +0");
    assert!(!reply.contains("%error"), "kill failed: {reply}");
    let lines: Vec<String> = sink.try_iter().collect();
    let release_index = lines
        .iter()
        .position(|l| l.contains("%agent-released %0 claude"))
        .expect("release present");
    let window_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("window close present");
    assert!(
        release_index < window_close,
        "the release precedes the removal geometry: {lines:?}"
    );
    assert!(
        !f.run("list-agents").contains("claude"),
        "the row is gone: {}",
        f.run("list-agents")
    );
}

/// A registry line's `project=` field scopes the resolution; zero matches
/// refuse naming the --to escape, several refuse listing the candidates.
#[test]
fn resolve_mesh_addr_scopes_by_project() {
    let registry = "\
claude-b177@macdaddy:proj harness=claude delivery=channel project=proj
codex-e13f@macdaddy:other harness=codex delivery=poll project=other
claude-5364@macdaddy:proj2 harness=claude delivery=channel project=proj2
";
    assert_eq!(
        super::resolve_mesh_addr(registry, "proj").unwrap(),
        "claude-b177@macdaddy:proj"
    );
    let err = super::resolve_mesh_addr(registry, "missing").unwrap_err();
    assert!(err.contains("--to"), "{err}");
}

/// Two live agents in the pane's project refuse with the candidate list.
#[test]
fn resolve_mesh_addr_refuses_an_ambiguous_project() {
    let registry = "\
a-one@macdaddy:proj harness=claude project=proj
a-two@macdaddy:proj harness=claude project=proj
";
    let err = super::resolve_mesh_addr(registry, "proj").unwrap_err();
    assert!(err.contains("a-one@macdaddy:proj"), "{err}");
    assert!(err.contains("a-two@macdaddy:proj"), "{err}");
}

/// The fake par-mesh the delivery tests run against: `send` appends its
/// target and body to the log path baked into the script, and exits 1 for
/// an address containing "fail" so the failure shape needs no second
/// script.
fn write_fake_mesh(dir: &std::path::Path, log: &std::path::Path) -> std::path::PathBuf {
    let script = dir.join("fake-par-mesh.sh");
    let log = log.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        &script,
        format!(
            "#!/bin/bash\ncase \"$1\" in\n  send)\n    if [[ \"$2\" == *fail* ]]; then echo boom >&2; exit 1; fi\n    printf '%s|%s\\n' \"$2\" \"$3\" >> '{log}'\n    ;;\nesac\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// `mesh_deliver` with an explicit address spawns `par-mesh send ADDR TEXT`
/// and records it; a failing CLI surfaces its stderr.
#[test]
fn mesh_deliver_sends_the_text_to_the_named_address() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sent.log");
    let fake = write_fake_mesh(dir.path(), &log);
    super::mesh_deliver(
        fake.to_str().unwrap(),
        "testagent",
        &None,
        Some("mesh-agent@localhost:proj"),
        "hello",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "mesh-agent@localhost:proj|hello\n"
    );
    let err = super::mesh_deliver(
        fake.to_str().unwrap(),
        "testagent",
        &None,
        Some("fail@localhost:proj"),
        "hello",
    )
    .unwrap_err();
    assert!(err.contains("boom"), "{err}");
}

/// The dispatch end-to-end: `--mesh` without `--to` runs the full path —
/// agent refusals, the pane's project scope, the par-mesh `list` through an
/// injected fake — and the fake's registry names a different project, so
/// the command refuses without sending or typing anything. Hermetic: no
/// dependence on a real par-mesh install or this host's registry.
#[test]
fn agent_prompt_mesh_refuses_when_no_registry_entry_matches() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-par-mesh-list.sh");
    std::fs::write(
        &script,
        "#!/bin/bash\ncase \"$1\" in\n  list)\n    printf 'someone@localhost:other-project harness=claude project=other-project\\n' ;;\nesac\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    *super::test_mesh_bin_state().lock() = Some(script.to_string_lossy().into_owned());
    let f = Fixture::new();
    f.wait_for_shell();
    f.report("testagent", "idle", 1);
    let (lines, ok) = body(&f.run("agent-prompt --mesh -t %0 hello from the mesh"));
    assert!(!ok, "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("no par-mesh agent registered")),
        "{lines:?}"
    );
    *super::test_mesh_bin_state().lock() = None;
    std::thread::sleep(Duration::from_millis(400));
    let pane_text = {
        let guard = f.tree.lock();
        let pane = guard.pane(PANE).expect("pane alive");
        pane.terminal().read().content()
    };
    assert!(
        !pane_text.contains("hello from the mesh"),
        "prompt text must not reach the PTY: {pane_text:?}"
    );
}

/// A Codex `request_user_input` menu pane reads `question` (the daemon's
/// hook-screen override), and `agent-prompt` refuses it and types nothing:
/// the Enter the caller sent could otherwise answer the menu (card
/// 01a22f740617 criterion 2).
#[test]
fn agent_prompt_refuses_a_hook_question_pane_and_types_nothing() {
    let f = Fixture::new();
    f.wait_for_shell();
    f.report("codex", "question", 1);
    let (lines, ok) = body(&f.run("agent-prompt -t %0 -w -T 600 -- press enter for me"));
    assert!(!ok, "{lines:?}");
    assert!(
        lines.iter().any(|l| l.contains("asking a question")),
        "{lines:?}"
    );
    std::thread::sleep(Duration::from_millis(400));
    let pane_text = {
        let guard = f.tree.lock();
        let pane = guard.pane(PANE).expect("pane alive");
        pane.terminal().read().content()
    };
    assert!(
        !pane_text.contains("press enter for me"),
        "prompt text must not reach the PTY: {pane_text:?}"
    );
}

/// Card 01a25c88: the roster row carries `superseded=1` for the pane
/// whose agent-session claim another pane displaced (list-agents and
/// client-snapshot agent rows read the same builder), while the owner's
/// row stays unmarked.
#[test]
fn the_roster_row_marks_a_superseded_claim() {
    let f = Fixture::quiet();
    let b = f
        .tree
        .lock()
        .split_pane(
            PANE,
            crate::mux::layout::SplitDirection::Vertical,
            0.5,
            None,
        )
        .expect("test split spawns");
    let session_report = |pane: PaneId, id: &str, seq: u64| {
        let (reply, _) = crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":{seq},"method":"pane.report_agent_session","params":{{"pane_id":"{pane}","agent":"claude","seq":{seq},"agent_session_id":"{id}","session_start_source":"resume","source":"test:hook"}}}}"#
            ),
            &f.tree,
        );
        assert!(reply.contains("\"ok\""), "{reply}");
    };
    let state_report = |pane: PaneId, state: &str, seq: u64| {
        let (reply, _) = crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":{seq},"method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"claude","state":"{state}","seq":{seq},"source":"test:hook"}}}}"#
            ),
            &f.tree,
        );
        assert!(reply.contains("\"ok\""), "{reply}");
    };
    // Pane %0 claims claude session sup-1 with a state; pane B takes the
    // same session, displacing %0's claim.
    state_report(PANE, "working", 1_000);
    session_report(PANE, "sup-1", 1_100);
    state_report(b, "idle", 1_200);
    session_report(b, "sup-1", 1_300);
    let roster = f.run("list-agents");
    let a_row = roster
        .lines()
        .find(|line| line.starts_with(&format!("{PANE} ")))
        .unwrap_or_else(|| panic!("the displaced pane stays listed: {roster}"));
    assert!(
        a_row.contains("superseded=1"),
        "displaced pane marked: {a_row}"
    );
    assert!(
        a_row.contains(" working "),
        "the displaced pane's state still rides the row: {a_row}"
    );
    let b_row = roster
        .lines()
        .find(|line| line.starts_with(&format!("{b} ")))
        .expect("the owner is listed");
    assert!(
        !b_row.contains("superseded"),
        "the owner's row stays unmarked: {b_row}"
    );
}

#[test]
fn a_paste_end_marker_nested_in_another_cannot_end_the_prompt_paste() {
    let text = "a\x1b[20\x1b[201~1~b\u{9b}201~c";
    assert_eq!(
        prompt_body(true, b"F", text),
        b"F\x1b[200~abc\x1b[201~".to_vec()
    );
    assert_eq!(prompt_body(false, b"", text), text.as_bytes().to_vec());
}
