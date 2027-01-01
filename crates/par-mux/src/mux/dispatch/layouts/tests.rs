//! `load-layout` against a factory that cannot start one of the panes.

use super::*;
use crate::mux::command::parse_command;
use crate::mux::pane::{MuxPane, ShellPaneFactory, SpawnContext};
use crate::mux::test_wait::{until, CEILING};
use parking_lot::Mutex;
use std::path::Path;

/// One pane id that fails to spawn, and the error it fails with.
type Refused = (PaneId, fn() -> MuxError);

#[derive(Clone, Default)]
struct Refusal(Arc<Mutex<Option<Refused>>>);

struct RefusingFactory {
    refusal: Refusal,
    /// The pid file a replacement pane's program appends to.
    pids: PathBuf,
}

impl PaneFactory for RefusingFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        let refusal = *self.refusal.0.lock();
        if let Some((refused, error)) = refusal {
            if refused == id {
                return Err(error());
            }
        }
        let before = pids(&self.pids).len();
        let pane = ShellPaneFactory::default().create_pane(id, cols, rows, command, context)?;
        // A replacement must hold its trap before the load can give it up.
        if refusal.is_some() && command.is_some_and(|c| c.starts_with("sh ")) {
            until(
                "the replacement's trap holds",
                CEILING,
                || (pids(&self.pids).len() > before).then_some(()),
                || format!("{:?}", pids(&self.pids)),
            );
        }
        Ok(pane)
    }

    fn create_dead_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        command: Option<&str>,
        exit_code: Option<i32>,
    ) -> Result<MuxPane, MuxError> {
        ShellPaneFactory::default().create_dead_pane(id, cols, rows, command, exit_code)
    }
}

fn pids(file: &Path) -> Vec<i32> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n')?.parse().ok())
        .collect()
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Two live panes saved as layout `l`: pane 0 sleeps, pane 1 runs a shell
/// whose child ignores SIGHUP.
struct Fixture {
    tree: Arc<Mutex<MuxTree>>,
    clients: crate::mux::server::Clients,
    dir: tempfile::TempDir,
    refusal: Refusal,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let refusal = Refusal::default();
        let factory = RefusingFactory {
            refusal: refusal.clone(),
            pids: dir.path().join("pids"),
        };
        std::fs::write(
            dir.path().join("pane.sh"),
            format!(
                "(trap '' HUP; exec sh -c 'echo $$ >> {}; exec sleep 120'); true\n",
                factory.pids.display()
            ),
        )
        .expect("script");
        let fixture = Self {
            tree: Arc::new(Mutex::new(MuxTree::new(Box::new(factory)))),
            clients: Arc::default(),
            dir,
            refusal,
        };
        fixture.ok("new-session -s s -- sleep 300");
        fixture.ok(&format!(
            "new-window -t s -- sh {}",
            fixture.dir.path().join("pane.sh").display()
        ));
        until(
            "the live pane's trap holds",
            CEILING,
            || (fixture.pids().len() == 1).then_some(()),
            || format!("{:?}", fixture.pids()),
        );
        fixture.ok("save-layout l");
        fixture
    }

    fn pids(&self) -> Vec<i32> {
        pids(&self.dir.path().join("pids"))
    }

    fn run(&self, line: &str) -> String {
        let output_epoch: crate::mux::server::OutputEpoch = Arc::default();
        let ctx = Ctx {
            layouts_dir: Some(self.dir.path()),
            output_epoch: &output_epoch,
            tree: &self.tree,
            clients: &self.clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        };
        dispatch_command(parse_command(line).expect("parses"), &ctx, None, None)
    }

    fn ok(&self, line: &str) {
        let reply = self.run(line);
        assert!(!reply.contains("%error"), "{line}: {reply}");
    }

    /// `load-layout -f l` is refused, the live panes run on, and no program
    /// of a replacement pane is left.
    fn assert_load_refused(&self) {
        let live = self.pids()[0];
        let reply = self.run("load-layout -f l");
        assert!(reply.contains("%error"), "{reply}");
        assert!(reply.contains("could not be started"), "{reply}");
        let running: Vec<bool> = {
            let mut guard = self.tree.lock();
            guard.panes.values_mut().map(|p| p.poll_running()).collect()
        };
        assert_eq!(running, [true, true], "the live panes run on");
        assert!(alive(live), "the live pane's program runs on");
        let replacements = self.pids().split_off(1);
        assert!(!replacements.is_empty(), "a replacement ran");
        let left = || replacements.iter().any(|&pid| alive(pid));
        let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
        while left() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let survivors = left();
        for &pid in &replacements {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!survivors, "a replaced pane's program outlived the refusal");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for pane in self.tree.lock().panes.values_mut() {
            let _ = pane.kill();
        }
    }
}

#[test]
fn a_refused_load_kills_the_panes_it_started() {
    let fixture = Fixture::new();
    *fixture.refusal.0.lock() = Some((PaneId(0), || MuxError::FdReserveSpent));
    fixture.assert_load_refused();
}

#[test]
fn a_pane_that_fails_for_any_reason_refuses_the_load() {
    let fixture = Fixture::new();
    *fixture.refusal.0.lock() = Some((PaneId(0), || {
        MuxError::Pty(par_term_emu_core::pty_error::PtyError::ProcessSpawnError(
            "Argument list too long (os error 7)".to_string(),
        ))
    }));
    fixture.assert_load_refused();
}

/// adv4 m1-15: the reaper can close a new window before the dispatcher
/// announces it, so the announcement is followed by the close.
#[test]
fn an_add_for_a_window_already_gone_ends_with_its_close() {
    let tree = Arc::new(Mutex::new(MuxTree::new(Box::new(
        ShellPaneFactory::default(),
    ))));
    let clients: crate::mux::server::Clients = Arc::default();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::default(),
        Arc::default(),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    let output_epoch: crate::mux::server::OutputEpoch = Arc::default();
    let ctx = Ctx {
        layouts_dir: None,
        output_epoch: &output_epoch,
        tree: &tree,
        clients: &clients,
        command_number: 1,
        shutdown: None,
        config: None,
        client_id: None,
        in_flight: None,
        client_fd: None,
    };
    let outcome = Outcome::ok(&ctx, "").notifying(TmuxNotification::WindowAdd {
        window_id: WindowId(9).to_string(),
        window_layout: String::new(),
        window_visible_layout: String::new(),
        window_raw_flags: String::new(),
    });
    emit_outcome(&outcome, &ctx, None);
    let lines: Vec<String> = sink.try_iter().collect();
    let last = lines.last().expect("announced");
    assert!(last.starts_with("%window-close @9"), "{lines:?}");
}

/// Creates the gate file when dropped, so a failing test leaves no program
/// polling for it.
struct OpenOnExit(PathBuf);

impl Drop for OpenOnExit {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.0, "");
    }
}

/// A stored program takes what the running one holds, so the running one has
/// ended before it runs.
#[test]
fn a_load_ends_the_old_programs_before_the_new_ones_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (pid, log) = (dir.path().join("pid"), dir.path().join("log"));
    let (go, script) = (dir.path().join("go"), dir.path().join("serve.sh"));
    // The program checks for its predecessor only once the gate file exists,
    // and the test makes it for the replacement after the tree shows it.
    std::fs::write(
        &script,
        format!(
            "while [ ! -e {g} ]; do sleep 0.01; done\n\
             if [ -s {p} ] && kill -0 \"$(cat {p})\" 2>/dev/null; then r=OVERLAP; else r=CLEAR; fi\n\
             trap '' HUP\necho $$ > {p}\necho $r >> {l}\nexec sleep 120\n",
            g = go.display(),
            p = pid.display(),
            l = log.display()
        ),
    )
    .expect("script");
    let fixture = Fixture::new();
    let _open = OpenOnExit(go.clone());
    std::fs::write(&go, "").expect("open the gate");
    fixture.ok(&format!("new-window -t s -- exec sh {}", script.display()));
    let lines = |count: usize| {
        until(
            "the program has started",
            CEILING,
            || {
                let text = std::fs::read_to_string(&log).unwrap_or_default();
                (text.matches('\n').count() == count).then_some(text)
            },
            || std::fs::read_to_string(&log).unwrap_or_default(),
        )
    };
    lines(1);
    let old: u32 = std::fs::read_to_string(&pid)
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let served = {
        let tree = fixture.tree.lock();
        let found = tree.panes.iter().find(|(_, p)| p.child_pid() == Some(old));
        *found.expect("the program is the pane's child").0
    };
    fixture.ok("save-layout served");
    std::fs::remove_file(&go).expect("close the gate");
    std::thread::scope(|scope| {
        let load = scope.spawn(|| {
            // The order is under test, not the limit on a hung program.
            REPLACED_EXIT_WAIT_OVERRIDE.set(Some(CEILING));
            fixture.ok("load-layout -f served")
        });
        let replaced = || {
            let tree = fixture.tree.lock();
            let now = tree.pane(served).and_then(MuxPane::child_pid);
            now.is_some_and(|now| now != old).then_some(())
        };
        until(
            "the replacement is in the tree",
            CEILING,
            replaced,
            String::new,
        );
        std::fs::write(&go, "").expect("open the gate");
        load.join().expect("the load ran");
    });
    assert_eq!(lines(2), "CLEAR\nCLEAR\n");
    // The live tree's factory is back: a later pane is not held stopped.
    let ran = dir.path().join("ran");
    fixture.ok(&format!(
        "new-window -t s -- sh -c 'echo ran > {}; exec sleep 120'",
        ran.display()
    ));
    until(
        "the later window's program runs",
        CEILING,
        || ran.exists().then_some(()),
        String::new,
    );
}

/// The clients keep their grids across a load and report nothing again, so
/// the loaded windows are fitted to the views the tree takes over.
#[test]
fn a_load_fits_the_viewed_windows_to_their_clients() {
    let fixture = Fixture::new();
    let (window, stored) = {
        let mut tree = fixture.tree.lock();
        let window = tree.windows.keys().copied().min_by_key(|w| w.0).unwrap();
        let extent = |tree: &MuxTree| {
            let win = tree.window(window).unwrap();
            (win.cols, win.rows)
        };
        let stored = extent(&tree);
        let chrome = crate::mux::layout::PaneChrome::default();
        tree.set_client_view(1, window, 100, 30, chrome);
        tree.set_client_view(2, window, 74, 20, chrome);
        (window, stored)
    };
    fixture.ok("save-layout viewed");
    // The stored window keeps the size the load must not keep.
    fixture.ok("load-layout -f l");
    let extent = || {
        let tree = fixture.tree.lock();
        let win = tree.window(window).unwrap();
        let pane = tree.pane(win.active).unwrap();
        ((win.cols, win.rows), pane.terminal().read().size())
    };
    assert_eq!(extent(), ((74, 20), (74usize, 20usize)));
    let mut tree = fixture.tree.lock();
    tree.clear_client_view(1);
    tree.clear_client_view(2);
    drop(tree);
    assert_eq!(extent().0, stored);
}

/// Runs `pane`'s program under a hold, undoes the stop as macOS can for a
/// program in `exec`, waits for the hold to stop it again, ends the hold with
/// `end` and waits for the program to run on.
fn a_hold_outlasts_an_undone_stop(end: fn(HeldPrograms)) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (go, ran) = (dir.path().join("go"), dir.path().join("ran"));
    let _open = OpenOnExit(go.clone());
    let command = format!(
        "while [ ! -e {} ]; do sleep 0.01; done; echo > {}; exec sleep 120",
        go.display(),
        ran.display()
    );
    let mut pane = ShellPaneFactory::default()
        .create_pane(PaneId(0), 80, 24, Some(&command), &SpawnContext::default())
        .expect("pane spawns");
    let pid = pane.child_pid().expect("child pid");
    let state = || {
        let ps = std::process::Command::new("ps")
            .args(["-o", "state=", "-p", &pid.to_string()])
            .output()
            .expect("ps runs");
        String::from_utf8_lossy(&ps.stdout).trim().to_string()
    };
    let held = HeldPrograms::default();
    held.hold(&pane);
    assert!(signal_group(pid, Held::Run), "the stop is undone");
    until(
        "the program is stopped again",
        CEILING,
        || state().starts_with('T').then_some(()),
        state,
    );
    let list = Arc::clone(&(held.0).0);
    end(held);
    // A forgotten program stays stopped until its caller ends it.
    signal_group(pid, Held::Run);
    std::fs::write(&go, "").expect("open the gate");
    until(
        "the program runs on",
        CEILING,
        || ran.exists().then_some(()),
        state,
    );
    until(
        "the repeating thread has ended",
        CEILING,
        || (Arc::strong_count(&list) == 1).then_some(()),
        || Arc::strong_count(&list).to_string(),
    );
    let _ = pane.kill();
}

#[test]
fn a_held_program_is_stopped_again_until_released() {
    a_hold_outlasts_an_undone_stop(drop);
}

#[test]
fn a_forgotten_hold_stops_nothing() {
    a_hold_outlasts_an_undone_stop(|held| held.forget());
}
