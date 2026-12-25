use super::super::{dispatch_command, Ctx};
use crate::mux::command::parse_command;
use crate::mux::ids::{PaneId, WorkspaceId};
use crate::mux::pane::{MuxError, MuxPane, PaneFactory, ShellPaneFactory, SpawnContext};
use crate::mux::tree::MuxTree;
use crate::mux::worktree::tests::test_repo;
use crate::mux::worktree::{canonical, default_checkout_path};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Records every spawn's cwd and runs a bounded sleeper instead of a
/// shell, so no pane process keeps a checkout busy past the test.
#[derive(Clone, Default)]
struct CwdFactory(
    Arc<Mutex<Vec<Spawned>>>,
    Arc<Mutex<Option<(PathBuf, bool)>>>,
);

/// One recorded spawn: the pane and the cwd its context carried.
type Spawned = (PaneId, Option<PathBuf>);

impl PaneFactory for CwdFactory {
    fn create_pane(
        &self,
        id: PaneId,
        cols: u16,
        rows: u16,
        _command: Option<&str>,
        context: &SpawnContext<'_>,
    ) -> Result<MuxPane, MuxError> {
        if let Some((cwd, write_ignored_file)) = self
            .1
            .lock()
            .as_ref()
            .filter(|(cwd, _)| context.cwd == Some(cwd.as_path()))
        {
            if *write_ignored_file {
                std::fs::write(cwd.join("local-cache"), "preserve me").unwrap();
            }
            return Err(MuxError::Pty(
                par_term_emu_core::pty_error::PtyError::NotStartedError,
            ));
        }
        self.0.lock().push((id, context.cwd.map(Path::to_path_buf)));
        ShellPaneFactory::default().create_pane(id, cols, rows, Some("sleep 60"), context)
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

struct Harness {
    tree: Arc<Mutex<MuxTree>>,
    clients: crate::mux::server::Clients,
    spawns: CwdFactory,
}

impl Harness {
    fn new() -> Self {
        let spawns = CwdFactory::default();
        Self {
            tree: Arc::new(Mutex::new(MuxTree::new(Box::new(spawns.clone())))),
            clients: Arc::new(Mutex::new(Vec::new())),
            spawns,
        }
    }

    /// Run one command line; `(ok, body)`.
    fn run(&self, line: &str) -> (bool, String) {
        let __output_epoch: crate::mux::server::OutputEpoch = std::sync::Arc::default();
        let ctx = Ctx {
            layouts_dir: None,
            output_epoch: &__output_epoch,
            tree: &self.tree,
            clients: &self.clients,
            command_number: 1,
            shutdown: None,
            config: None,
            client_id: None,
            in_flight: None,
            client_fd: None,
        };
        let reply = dispatch_command(parse_command(line).unwrap(), &ctx, None, None);
        let ok = !reply.contains("%error");
        let body: Vec<&str> = reply
            .lines()
            .filter(|l| {
                !l.starts_with("%begin") && !l.starts_with("%end") && !l.starts_with("%error")
            })
            .collect();
        (ok, body.join("\n"))
    }

    fn ok(&self, line: &str) -> String {
        let (ok, body) = self.run(line);
        assert!(ok, "{line} failed: {body}");
        body
    }

    fn workspace_id(body: &str) -> WorkspaceId {
        body.trim().parse().expect("a +N workspace id")
    }

    fn live(&self, id: WorkspaceId) -> bool {
        self.tree.lock().workspace(id).is_some()
    }
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

#[test]
fn worktree_create_startup_error_rolls_back_clean_checkout() {
    let (_dir, repo) = test_repo();
    let socket_dir = tempfile::tempdir().unwrap();
    let socket = socket_dir.path().join("m.sock");
    let checkout = default_checkout_path(&repo, "recover");
    let factory = CwdFactory::default();
    *factory.1.lock() = Some((checkout.clone(), false));
    let tree = MuxTree::new(Box::new(factory.clone()));
    let server = crate::mux::server::MuxServer::bind_with_tree(&socket, tree).unwrap();
    let shutdown = server.shutdown_handle();
    let worker = std::thread::spawn(move || server.run());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut client = crate::mux::client::MuxClient::connect(&socket).unwrap();
        let command = format!("worktree-create -c {} -b recover", quoted(&repo));
        let err = client.send_ok(&command).unwrap_err();
        assert!(err.to_string().contains("rolled back"), "{err}");
        assert!(!checkout.exists(), "the checkout was not rolled back");
        let worktrees = client.send_ok("list-worktrees").unwrap().join("\n");
        assert!(!worktrees.contains(" recover "), "{worktrees}");

        *factory.1.lock() = None;
        let reply = client.send_ok(&command).unwrap().join("\n");
        let workspace = Harness::workspace_id(&reply);
        let worktrees = client.send_ok("list-worktrees").unwrap().join("\n");
        assert!(
            worktrees.lines().any(|line| {
                line.starts_with(&format!("{workspace} worktree ")) && line.contains(" recover ")
            }),
            "{worktrees}"
        );
        assert!(checkout.is_dir());
    }));
    shutdown.store(true, std::sync::atomic::Ordering::Release);
    worker.join().unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn worktree_create_startup_error_preserves_ignored_files() {
    let (_dir, repo) = test_repo();
    std::fs::write(repo.join(".git/info/exclude"), "local-cache\n").unwrap();
    let h = Harness::new();
    let checkout = default_checkout_path(&repo, "recover");
    *h.spawns.1.lock() = Some((checkout.clone(), true));
    let (ok, body) = h.run(&format!("worktree-create -c {} -b recover", quoted(&repo)));
    assert!(!ok);
    assert_eq!(
        std::fs::read_to_string(checkout.join("local-cache")).unwrap(),
        "preserve me"
    );
    assert!(
        body.contains("worktree-open -c"),
        "missing recovery hint: {body}"
    );
    *h.spawns.1.lock() = None;
    h.ok(&format!("worktree-open -c {}", quoted(&checkout)));
}

#[test]
fn worktree_create_opens_a_workspace_grouped_under_the_repo_workspace() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let body = h.ok(&format!("worktree-create -c {} -b feat/one", quoted(&repo)));
    let linked = Harness::workspace_id(&body);

    let checkout = canonical(&default_checkout_path(&repo, "feat/one"));
    assert!(checkout.is_dir(), "git worktree add ran");

    let guard = h.tree.lock();
    let ws = guard.workspace(linked).unwrap();
    let link = ws.worktree.as_ref().expect("linked workspace");
    assert!(link.is_linked());
    assert_eq!(link.repo, repo);
    assert_eq!(link.checkout, checkout);
    assert_eq!(link.branch.as_deref(), Some("feat/one"));
    assert_eq!(ws.name, "repo/feat/one");
    assert_eq!(
        guard.active_workspace(),
        Some(linked),
        "the new workspace is focused"
    );

    let parent = guard.repo_workspace(&repo).expect("repo workspace opened");
    assert_ne!(parent, linked);
    assert_eq!(guard.workspace(parent).unwrap().name, "repo");
    assert_eq!(guard.linked_worktrees_of(parent), vec![linked]);
    drop(guard);

    let cwds: Vec<Option<PathBuf>> = h.spawns.0.lock().iter().map(|(_, c)| c.clone()).collect();
    assert_eq!(cwds, vec![Some(repo.clone()), Some(checkout.clone())]);

    let list = h.ok("list-worktrees");
    assert_eq!(
        list,
        format!(
            "{parent} repo - main {}\n{linked} worktree {parent} feat/one {}",
            repo.display(),
            checkout.display()
        )
    );
    // client-snapshot carries the same rows, `worktree `-prefixed, after
    // its agent rows: the side panel's grouping source.
    let first_pane = h.spawns.0.lock()[0].0;
    let window = h.tree.lock().window_of_pane(first_pane).unwrap();
    // The badge comes from the refresher's cache; tick it inline the way
    // the daemon's thread does — a reply path no longer resolves.
    crate::mux::git_status::refresh_known_badges(&h.tree.lock(), std::time::Duration::from_secs(9));
    let snapshot = h.ok(&format!("client-snapshot -t {window}"));
    let worktree_rows: Vec<&str> = snapshot
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .collect();
    assert_eq!(worktree_rows.join("\n"), list);
    assert!(
        snapshot.lines().last().unwrap().starts_with("git +"),
        "the git badge row appends after the worktree rows: {snapshot}"
    );

    // A second create reuses the open repo workspace.
    let second =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b two", quoted(&repo))));
    assert_eq!(
        h.tree.lock().linked_worktrees_of(parent),
        vec![linked, second]
    );
}

#[test]
fn worktree_create_refuses_bad_input_before_running_git() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let (ok, err) = h.run(&format!("worktree-create -c {} -b -bad", quoted(&repo)));
    assert!(!ok && err.contains("invalid branch"), "{err}");
    let (ok, err) = h.run("worktree-create -c relative/dir -b x");
    assert!(!ok && err.contains("absolute"), "{err}");
    let (ok, err) = h.run(&format!(
        "worktree-create -c {} -b x --base --orphan",
        quoted(&repo)
    ));
    assert!(!ok && err.contains("invalid base"), "{err}");
    let (ok, err) = h.run(&format!(
        "worktree-create -c {} -b x -p {}",
        quoted(&repo),
        quoted(&repo)
    ));
    assert!(!ok && err.contains("already exists"), "{err}");
    assert!(h.tree.lock().workspaces().is_empty(), "nothing opened");
}

#[test]
fn worktree_open_focuses_an_open_checkout_and_opens_a_closed_one() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b topic", quoted(&repo))));
    let checkout = canonical(&default_checkout_path(&repo, "topic"));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();

    // Focus: a subdirectory of the open checkout resolves to it.
    std::fs::create_dir(checkout.join("sub")).unwrap();
    h.ok(&format!("select-workspace -t {parent}"));
    let again = Harness::workspace_id(&h.ok(&format!(
        "worktree-open -c {}",
        quoted(&checkout.join("sub"))
    )));
    assert_eq!(again, linked);
    assert_eq!(h.tree.lock().active_workspace(), Some(linked));

    // Closed checkout: reopened, regrouped under the open repo workspace.
    h.ok(&format!("kill-workspace -t {linked}"));
    let reopened = Harness::workspace_id(&h.ok(&format!("worktree-open -c {}", quoted(&checkout))));
    assert_ne!(reopened, linked);
    assert_eq!(h.tree.lock().linked_worktrees_of(parent), vec![reopened]);

    // Opening the main checkout focuses the repo workspace.
    assert_eq!(
        Harness::workspace_id(&h.ok(&format!("worktree-open -c {}", quoted(&repo)))),
        parent
    );
    assert_eq!(h.tree.lock().active_workspace(), Some(parent));
}

/// The repo workspace died (its only session was killed) while a linked
/// worktree workspace stayed open: reopening the checkout reopens the
/// repo workspace for the group, yet focuses and replies the linked one.
#[test]
fn worktree_open_of_an_orphaned_checkout_reopens_the_parent_and_focuses_the_target() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b orphan", quoted(&repo))));
    let checkout = canonical(&default_checkout_path(&repo, "orphan"));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();
    let parent_session = h.tree.lock().workspace(parent).unwrap().sessions[0];
    h.ok(&format!("kill-session -t {parent_session}"));
    assert!(!h.live(parent) && h.live(linked));

    let reply = Harness::workspace_id(&h.ok(&format!("worktree-open -c {}", quoted(&checkout))));
    assert_eq!(reply, linked);
    let guard = h.tree.lock();
    assert_eq!(
        guard.active_workspace(),
        Some(linked),
        "the target is focused"
    );
    let new_parent = guard
        .repo_workspace(&repo)
        .expect("the group's parent reopened");
    assert_eq!(guard.linked_worktrees_of(new_parent), vec![linked]);
    assert_eq!(guard.workspaces().len(), 2);
}

#[test]
fn kill_workspace_of_a_parent_with_linked_worktrees_requires_g() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let a = Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b a", quoted(&repo))));
    let b = Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b b", quoted(&repo))));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();

    let (ok, err) = h.run(&format!("kill-workspace -t {parent}"));
    assert!(
        !ok,
        "a parent with linked worktrees must not close without -g"
    );
    assert!(err.contains("-g") && err.contains(&a.to_string()), "{err}");
    assert!(h.live(parent) && h.live(a) && h.live(b), "nothing closed");

    // A linked member closes alone without -g.
    h.ok(&format!("kill-workspace -t {b}"));
    assert!(!h.live(b) && h.live(parent));

    h.ok(&format!("kill-workspace -t {parent} -g"));
    assert!(!h.live(parent) && !h.live(a), "the group closed");
    assert!(
        default_checkout_path(&repo, "a").is_dir(),
        "closing workspaces leaves checkouts on disk"
    );
}

/// `kill-workspace -g` kills the linked worktree members too, so their
/// claimed panes must ride the same release contract: every
/// `%agent-released` lands ahead of the first `%window-close` of the
/// cascade, and both rows leave `list-agents`.
#[test]
fn kill_workspace_group_broadcasts_releases_for_linked_members() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    h.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    let a = Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b a", quoted(&repo))));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();

    // One claimed pane on each side of the group: the repo workspace's
    // pane and the linked member's pane.
    let (parent_pane, linked_pane) = {
        let guard = h.tree.lock();
        let pane_of = |ws: WorkspaceId| -> PaneId {
            let session = guard.workspace(ws).unwrap().sessions[0];
            guard
                .session(session)
                .unwrap()
                .windows
                .iter()
                .find_map(|w| guard.window(*w))
                .unwrap()
                .panes()[0]
        };
        (pane_of(parent), pane_of(a))
    };
    for (pane, agent) in [(parent_pane, "claude"), (linked_pane, "codex")] {
        let (reply, _) = crate::mux::hooks::handle_report(
            &format!(
                r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"{agent}","state":"blocked","seq":1,"source":"test:hook"}}}}"#
            ),
            &h.tree,
        );
        assert!(reply.contains("\"ok\""), "{reply}");
    }
    assert!(
        h.ok("list-agents").contains("claude") && h.ok("list-agents").contains("codex"),
        "both claims ride the roster before the kill: {}",
        h.ok("list-agents")
    );

    h.ok(&format!("kill-workspace -t {parent} -g"));
    let lines: Vec<String> = sink.try_iter().collect();
    let first_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("the cascade announces the windows");
    let release_lines: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("%agent-released"))
        .collect();
    assert_eq!(
        release_lines.len(),
        2,
        "both claimed panes release: {lines:?}"
    );
    assert!(
        release_lines
            .iter()
            .any(|l| l.contains("%agent-released %0 claude")),
        "the repo workspace's agent releases: {release_lines:?}"
    );
    assert!(
        release_lines
            .iter()
            .any(|l| l.contains("%agent-released %1 codex")),
        "the linked member's agent releases: {release_lines:?}"
    );
    let release_indexes: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.contains("%agent-released").then_some(i))
        .collect();
    assert!(
        release_indexes.iter().all(|&i| i < first_close),
        "releases precede the removal geometry: {lines:?}"
    );
    let roster = h.ok("list-agents");
    assert!(
        !roster.contains("claude") && !roster.contains("codex"),
        "both rows are gone: {roster}"
    );
}

/// `worktree-remove -f` is the only teardown that can kill a claimed pane
/// here (the non-force path refuses on claims), so it owes the roster the
/// same release notices every other kill sends: one `%agent-released` per
/// claimed pane, ahead of the cascade's `%window-close`, and the row gone
/// from `list-agents`.
#[test]
fn worktree_remove_force_broadcasts_releases_for_claimed_panes() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let (sink_tx, sink) = crate::mux::server::client_channel();
    h.clients.lock().push((
        u64::MAX,
        sink_tx,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        Arc::new(std::sync::atomic::AtomicBool::new(false)),
        crate::mux::ipc::ConnectionAbort::none(),
        true,
    ));
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b wip", quoted(&repo))));
    let pane = {
        let guard = h.tree.lock();
        let session = guard.workspace(linked).unwrap().sessions[0];
        let window = guard.session(session).unwrap().windows[0];
        guard.window(window).unwrap().panes()[0]
    };
    let (reply, _) = crate::mux::hooks::handle_report(
        &format!(
            r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{pane}","agent":"claude","state":"blocked","seq":1,"source":"test:hook"}}}}"#
        ),
        &h.tree,
    );
    assert!(reply.contains("\"ok\""), "{reply}");
    assert!(
        h.ok("list-agents").contains("claude"),
        "the claim rides the roster before the remove: {}",
        h.ok("list-agents")
    );

    h.ok(&format!("worktree-remove -t {linked} -f"));
    let lines: Vec<String> = sink.try_iter().collect();
    let first_close = lines
        .iter()
        .position(|l| l.contains("%window-close"))
        .expect("the cascade announces the window");
    let release_lines: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("%agent-released"))
        .collect();
    assert_eq!(
        release_lines.len(),
        1,
        "the claimed pane releases exactly once: {lines:?}"
    );
    assert!(
        release_lines[0].contains(&format!("%agent-released %{} claude", pane.0)),
        "the release names the pane and the agent: {release_lines:?}"
    );
    assert!(
        lines
            .iter()
            .position(|l| l.contains("%agent-released"))
            .expect("a release line was counted")
            < first_close,
        "the release precedes the removal geometry: {lines:?}"
    );
    let roster = h.ok("list-agents");
    assert!(
        !roster.contains("claude"),
        "the stale agent is gone: {roster}"
    );
}

#[test]
fn worktree_remove_refuses_dirty_and_running_agents_unless_forced() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b wip", quoted(&repo))));
    let checkout = canonical(&default_checkout_path(&repo, "wip"));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();

    let (ok, err) = h.run(&format!("worktree-remove -t {parent}"));
    assert!(!ok && err.contains("not a linked worktree"), "{err}");

    // An agent claim refuses — any roster state, idle included: the
    // agent process still holds the checkout.
    let pane = {
        let guard = h.tree.lock();
        let session = guard.workspace(linked).unwrap().sessions[0];
        let window = guard.session(session).unwrap().windows[0];
        guard.window(window).unwrap().panes()[0]
    };
    h.tree
        .lock()
        .pane_mut(pane)
        .unwrap()
        .set_metadata("agent", "claude");
    for state in ["working", "idle"] {
        h.tree
            .lock()
            .pane_mut(pane)
            .unwrap()
            .set_metadata("agent_state", state);
        let (ok, err) = h.run(&format!("worktree-remove -t {linked}"));
        assert!(!ok && err.contains("agent claim"), "{state}: {err}");
    }
    h.tree
        .lock()
        .pane_mut(pane)
        .unwrap()
        .clear_metadata(&["agent", "agent_state"]);

    // A dirty checkout refuses.
    std::fs::write(checkout.join("scratch"), "x").unwrap();
    let (ok, err) = h.run(&format!("worktree-remove -t {linked}"));
    assert!(!ok && err.contains("modified or untracked"), "{err}");
    assert!(
        h.live(linked) && checkout.is_dir(),
        "a refusal changes nothing"
    );

    h.ok(&format!("worktree-remove -t {linked} -f"));
    assert!(!h.live(linked), "the workspace closed");
    assert!(!checkout.exists(), "the checkout is gone");
    assert!(h.live(parent), "the repo workspace stays");
    assert!(h.tree.lock().linked_worktrees_of(parent).is_empty());
}

/// PM-034: `-f` removes a worktree workspace whose checkout directory is
/// gone (the dirty check cannot run there), pruning git's stale record;
/// without `-f` the refusal says the checkout is missing.
#[test]
fn worktree_remove_force_closes_a_workspace_whose_checkout_is_gone() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b gone", quoted(&repo))));
    let checkout = canonical(&default_checkout_path(&repo, "gone"));
    // A running pane still holds the directory; stop it first, as a
    // user's `rm -rf` of the checkout would.
    h.ok(&format!("kill-workspace -t {linked}"));
    let relinked = Harness::workspace_id(&h.ok(&format!("worktree-open -c {}", quoted(&checkout))));
    // Windows refuses the delete while the new pane's process has the
    // directory as its cwd, so end that process. Nothing reaps here, and
    // the workspace stays.
    {
        let mut tree = h.tree.lock();
        let session = tree.workspace(relinked).unwrap().sessions[0];
        let window = tree.session(session).unwrap().windows[0];
        for pane in tree.window(window).unwrap().panes() {
            tree.pane_mut(pane).unwrap().kill().unwrap();
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Err(err) = std::fs::remove_dir_all(&checkout) {
        assert!(
            std::time::Instant::now() < deadline,
            "delete the checkout: {err}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    let (ok, err) = h.run(&format!("worktree-remove -t {relinked}"));
    assert!(!ok && err.contains("checkout is missing"), "{err}");
    assert!(h.live(relinked), "a refusal changes nothing");

    h.ok(&format!("worktree-remove -t {relinked} -f"));
    assert!(!h.live(relinked), "the workspace closed");
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(
        !listing.contains(checkout.to_str().unwrap()),
        "git's stale record is pruned: {listing}"
    );
}

/// PM-056: a `+N` that names no workspace is "no such workspace", not "not
/// a linked worktree workspace".
#[test]
fn worktree_remove_of_a_missing_workspace_says_so() {
    let h = Harness::new();
    let (ok, err) = h.run("worktree-remove -t +99");
    assert!(!ok && err.contains("no such workspace: +99"), "{err}");
}

/// IMP-008: two branches whose slugs collide get an error that points at
/// `-p`, since the default path is lossy.
#[test]
fn worktree_create_slug_collision_points_at_the_path_flag() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    h.ok(&format!("worktree-create -c {} -b a-b", quoted(&repo)));
    let (ok, err) = h.run(&format!("worktree-create -c {} -b a_b", quoted(&repo)));
    assert!(!ok && err.contains("-p"), "{err}");
}

#[test]
fn worktree_links_survive_a_persist_round_trip() {
    let (_dir, repo) = test_repo();
    let h = Harness::new();
    let linked =
        Harness::workspace_id(&h.ok(&format!("worktree-create -c {} -b keep", quoted(&repo))));
    let parent = h.tree.lock().repo_workspace(&repo).unwrap();
    let state = h.tree.lock().to_persist_state();
    let restored = MuxTree::from_persist_state(&state, Box::new(CwdFactory::default())).unwrap();
    assert_eq!(restored.repo_workspace(&repo), Some(parent));
    assert_eq!(restored.linked_worktrees_of(parent), vec![linked]);
    assert_eq!(
        restored.workspace(linked).unwrap().worktree,
        h.tree.lock().workspace(linked).unwrap().worktree
    );
}
