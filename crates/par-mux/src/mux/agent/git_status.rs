//! The sidebar git badge's daemon-side resolver: one `git status -sb`
//! read per displayed chain, kept fresh by a daemon-wide background thread
//! that sleeps until the next badge expires, and served into the
//! `client-snapshot` reply as `git` rows from the cache alone — a
//! reply path never spawns git.
//!
//! Resolution (the card's contract): the displayed session's workspace →
//! its active window → its active pane → the pane's live cwd (OSC 7
//! first, then the child's kernel cwd); when the cwd is unknown or not a
//! repo, the workspace's launch folder (its [`WorktreeLink`] checkout)
//! stands in; when neither is a repo, no row — the sidebar hides the
//! badge. ONE badge for what's on screen.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The badge's parsed `## ` header: the branch and its ahead/behind
/// counts against the upstream (`0`/`0` with no upstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitBadge {
    /// The checked-out branch (`main`). A detached HEAD has no branch to
    /// badge — `parse_branch_header` answers `None` for it.
    pub branch: String,
    /// Commits ahead of the upstream.
    pub ahead: u32,
    /// Commits behind the upstream.
    pub behind: u32,
}

/// The bound for one `git status` child (the card's 2 s): a wedged
/// filesystem must not stretch the snapshot reply.
const GIT_TIMEOUT: Duration = Duration::from_secs(2);

/// The cache entry: when the value was computed and what it said.
struct CacheEntry {
    at: Instant,
    badge: Option<GitBadge>,
}

/// The daemon-wide cache, keyed by the probed directory.
static CACHE: OnceLock<parking_lot::Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();

fn cache() -> &'static parking_lot::Mutex<HashMap<PathBuf, CacheEntry>> {
    CACHE.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

/// How long past its `ttl` a cache entry survives before the prune
/// drops it (a workspace whose pane moved on stops costing map rows).
const PRUNE_TTLS: u32 = 10;

/// The badge for `dir` (the chain's chosen directory), served from the
/// cache ALONE — stale entries included. The refresher thread
/// ([`refresh_due`]) keeps entries fresh on the configured cadence, so
/// a snapshot reply never runs git (the freeze contract: the bounded
/// reads a reply path used to pay serially now run where nothing waits
/// on them). `None` when the directory is `None` or has never been
/// refreshed — the sidebar shows nothing for it until the refresher's
/// next pass.
pub(crate) fn cached(dir: Option<&Path>) -> Option<GitBadge> {
    cache().lock().get(dir?).and_then(|e| e.badge.clone())
}

/// Reset the cache — the tests' isolation seam.
#[cfg(test)]
pub(crate) fn reset_cache() {
    cache().lock().clear();
}

/// One refresher pass over the live badge dirs of `tree`: [`refresh_due`]
/// without its wait, for the tests that drive the pass directly. They hold
/// the tree for its whole length, which the daemon must not.
#[cfg(test)]
pub(crate) fn refresh_known_badges(tree: &crate::mux::tree::MuxTree, ttl: Duration) {
    let _ = refresh_dirs(&badge_dirs(tree), ttl);
}

/// The refresher's pass: [`refresh_dirs`] over the live badge dirs of
/// `tree` — the workspace's displayed chain, one badge for what is on
/// screen. The tree is locked only to list the dirs: every command and new
/// connection waits for that lock, and a git read takes up to
/// [`GIT_TIMEOUT`] per workspace.
pub(crate) fn refresh_due(
    tree: &parking_lot::Mutex<crate::mux::tree::MuxTree>,
    ttl: Duration,
) -> Option<Duration> {
    refresh_due_with(tree, ttl, resolve)
}

/// [`refresh_due`] over the git read `read`, a test's own in place of
/// [`resolve`].
fn refresh_due_with(
    tree: &parking_lot::Mutex<crate::mux::tree::MuxTree>,
    ttl: Duration,
    read: impl Fn(&Path) -> Option<GitBadge>,
) -> Option<Duration> {
    let dirs = crate::mux::tree::with_tree(tree, badge_dirs);
    refresh_dirs_with(&dirs, ttl, read)
}

/// The directory each workspace's badge is read in.
fn badge_dirs(tree: &crate::mux::tree::MuxTree) -> Vec<PathBuf> {
    badge_sources(tree)
        .into_iter()
        .filter_map(|(_, cwd, launch)| {
            badge_dir(cwd.as_deref(), launch.as_deref()).map(|dir| dir.to_path_buf())
        })
        .collect()
}

/// Run the bounded git reads for every dir whose entry is older than `ttl`
/// — the configured poll minus one second, the freshness the inline path
/// used to give — and return how long until one of them expires again.
/// `None` when there is no dir, so the refresher has nothing to wait for. A
/// dir with no entry yet, or an expired one, is refreshed now and expires
/// `ttl` from now; a fresh one is left alone and keeps its own expiry. The
/// refresher sleeps until the earliest of those, so a daemon whose panes
/// are not in a repository never wakes for badges, and one that shows
/// badges wakes once per `ttl`, not on a tick. Runs on the refresher
/// thread and in the tests; never on a reply path.
#[cfg(test)]
pub(crate) fn refresh_dirs(dirs: &[PathBuf], ttl: Duration) -> Option<Duration> {
    refresh_dirs_with(dirs, ttl, resolve)
}

fn refresh_dirs_with(
    dirs: &[PathBuf],
    ttl: Duration,
    read: impl Fn(&Path) -> Option<GitBadge>,
) -> Option<Duration> {
    let mut next: Option<Duration> = None;
    for dir in dirs {
        let fresh_at = cache()
            .lock()
            .get(dir)
            .filter(|entry| entry.at.elapsed() < ttl)
            .map(|entry| entry.at);
        let left = match fresh_at {
            Some(at) => ttl.saturating_sub(at.elapsed()),
            None => {
                let badge = read(dir);
                cache().lock().insert(
                    dir.clone(),
                    CacheEntry {
                        at: Instant::now(),
                        badge,
                    },
                );
                ttl
            }
        };
        next = next.map_or(Some(left), |sooner| Some(sooner.min(left)));
    }
    prune(ttl.saturating_mul(PRUNE_TTLS));
    next
}

/// Drop cache entries older than `max_age` — a workspace whose pane
/// moved on stops costing a map row. Its own fn so the unit tests can
/// exercise it without a tree.
fn prune(max_age: Duration) {
    cache().lock().retain(|_, e| e.at.elapsed() <= max_age);
}

/// The daemon-wide badge refresher: the one thread that runs the
/// bounded `git status` reads behind the sidebar badges, so no reply
/// path ever spawns git. Follows the host-probe worker's lifecycle. It
/// sleeps until the next live badge expires ([`refresh_due`]) on the
/// daemon's background clock, and until a wake when no badge is live: a
/// daemon with nothing to refresh never wakes for badges. A badge's
/// worst-case age is `ttl`. A shutdown request ends the thread at once.
/// The daemon-side `[client] git-status` gate and `git-poll-secs` clock
/// are read fresh each pass (live on reload).
pub(crate) fn spawn_badge_refresher(
    tree: std::sync::Arc<parking_lot::Mutex<crate::mux::tree::MuxTree>>,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    config: Option<std::sync::Arc<parking_lot::Mutex<crate::mux::config::EffectiveConfig>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("par-mux-badges".into())
        .spawn(move || loop {
            // Before the flag is read: a shutdown wake that lands during
            // the refresh below still ends the sleep after it.
            let stamp = crate::mux::background::stamp();
            if shutdown.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            // With no published config, or with badges off, there is
            // nothing to refresh: the thread waits for a wake, which a
            // reload or a shutdown brings.
            let settings = config.as_ref().map(|config| {
                let cfg = config.lock();
                (cfg.git_status, badge_ttl(cfg.git_poll_secs))
            });
            let wait = match settings {
                Some((true, ttl)) => {
                    refresh_due(&tree, ttl).unwrap_or(crate::mux::background::PARKED)
                }
                _ => crate::mux::background::PARKED,
            };
            crate::mux::background::park_until(stamp, std::time::Instant::now() + wait);
        })
        .expect("spawning the git badge thread")
}

/// The badge TTL from the configured poll (`git-poll-secs`): one second
/// under the poll, floored at one second — the freshness the inline
/// path's cache gave.
fn badge_ttl(git_poll_secs: u64) -> Duration {
    Duration::from_secs(git_poll_secs.saturating_sub(1).max(1))
}

/// Per-workspace badge source directories in workspace id order: the
/// workspace's active session's active window's active pane's live cwd,
/// else the workspace's launch folder (its worktree checkout). The
/// snapshot's `git` rows and the refresher tick enumerate the same
/// chain.
pub(crate) fn badge_sources(
    tree: &crate::mux::tree::MuxTree,
) -> Vec<(
    crate::mux::ids::WorkspaceId,
    Option<PathBuf>,
    Option<PathBuf>,
)> {
    let mut workspaces = tree.workspaces();
    workspaces.sort();
    workspaces
        .iter()
        .filter_map(|id| {
            let ws = tree.workspace(*id)?;
            let cwd = ws
                .sessions
                .get(ws.active)
                .or_else(|| ws.sessions.first())
                .and_then(|sid| tree.session(*sid))
                .and_then(|s| s.windows.get(s.active).copied())
                .and_then(|w| tree.window(w))
                .map(|w| w.active)
                .and_then(|p| tree.pane(p))
                .and_then(|pane| pane.persistence_cwd());
            let launch = ws.worktree.as_ref().map(|link| link.checkout.clone());
            Some((*id, cwd, launch))
        })
        .collect()
}

/// The chain's tail: the pane's live cwd first, the workspace's launch
/// folder when the pane never reported one (no OSC 7, no readable child
/// cwd, or a dead pane).
pub(crate) fn badge_dir<'a>(
    pane_cwd: Option<&'a Path>,
    launch_folder: Option<&'a Path>,
) -> Option<&'a Path> {
    pane_cwd.or(launch_folder)
}

/// One bounded `git status` read in `dir`: the card's exact invocation
/// (no other flags) with the repo's env hygiene. `None` when git cannot
/// run, the directory is not a repo, or the read outruns
/// [`GIT_TIMEOUT`] — a probe failure is data absence, not an error path.
///
/// fsmonitor: bypassed. The command is the contract's
/// `git -c core.fsmonitor=false --no-optional-locks -C <dir> status -sb
/// --porcelain=v1 --branch --no-renames`: a filesystem monitor answers
/// "nothing changed" for an event it has not received yet, which would
/// pin a stale badge for up to the monitor's own latency; and
/// `--no-optional-locks` because a status run may refresh the index,
/// which must not write a user's checkout from a snapshot request.
fn resolve(dir: &Path) -> Option<GitBadge> {
    let mut command = Command::new("git");
    command
        .args(["-c", "core.fsmonitor=false", "--no-optional-locks"])
        .arg("-C")
        .arg(dir)
        .args([
            "status",
            "-sb",
            "--porcelain=v1",
            "--branch",
            "--no-renames",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + GIT_TIMEOUT;
    let mut timed_out = false;
    // The read ends when git exits, not when the pipe closes: a process
    // forked elsewhere may have inherited the pipe's write end.
    let collected = crate::mux::subprocess::collect_while(&mut child, usize::MAX, |child| {
        loop {
            match child.try_wait() {
                Ok(Some(exit)) => return Ok(Some(exit)),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        timed_out = true;
        let _ = child.kill();
        Ok(None)
    });
    let Ok((status, stdout, _)) = collected else {
        reap_detached(child);
        return None;
    };
    if timed_out {
        // The reap goes to a detached thread — `wait` on a child stuck in
        // uninterruptible I/O never returns, and the caller must not
        // block on it.
        reap_detached(child);
        return None;
    }
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    if !status.is_some_and(|exit| exit.success()) {
        return None;
    }
    let header = stdout.lines().find(|line| line.starts_with("## "))?;
    parse_branch_header(header)
}

/// Reap a child whose stdout pipe could not be taken on a detached
/// thread — `wait` on a child stuck in uninterruptible I/O never
/// returns, and the caller must not block on it.
fn reap_detached(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("par-mux-gitbadge-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Parse the `## ` branch header of `git status -sb --porcelain=v1
/// --branch`:
///
/// - `## main` — local branch, no upstream → ahead/behind 0/0
/// - `## main...origin/main` — upstream, in sync
/// - `## main...origin/main [ahead 2]` / `[behind 1]` / `[ahead 2, behind 1]`
/// - `## No commits yet on main` — an unborn branch (a fresh `git init`)
/// - `## HEAD (no branch)` — detached HEAD → `None` (no branch to badge)
pub(crate) fn parse_branch_header(line: &str) -> Option<GitBadge> {
    let rest = line.strip_prefix("## ")?;
    let rest = rest.trim_end();
    if let Some(branch) = rest.strip_prefix("No commits yet on ") {
        return Some(GitBadge {
            branch: branch.to_string(),
            ahead: 0,
            behind: 0,
        });
    }
    if rest.contains("(no branch)") {
        return None;
    }
    let mut parts = rest.splitn(2, " [");
    let refs = parts.next().unwrap_or_default();
    let counts = parts.next();
    let (branch, _upstream) = match refs.split_once("...") {
        Some((branch, upstream)) => (branch, Some(upstream)),
        None => (refs, None),
    };
    let counts = counts.unwrap_or_default();
    let counts = counts.strip_prefix('[').unwrap_or(counts);
    let counts = counts.strip_suffix(']').unwrap_or(counts);
    let mut ahead = 0;
    let mut behind = 0;
    for part in counts.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.parse().ok()?;
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.parse().ok()?;
        }
    }
    if branch.is_empty() {
        return None;
    }
    Some(GitBadge {
        branch: branch.to_string(),
        ahead,
        behind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests' stand-in for the dispatch-passed poll-minus-one TTL.
    const TEST_TTL: Duration = Duration::from_secs(3);

    /// The cache is process-wide, so the tests that write it take turns.
    static CACHE_TURN: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    /// The header shapes the badge parses, including the unborn-branch
    /// and detached forms `git status -sb` really emits.
    #[test]
    fn branch_header_parse_cases() {
        let badge = |line: &str| parse_branch_header(line).map(|b| (b.branch, b.ahead, b.behind));
        assert_eq!(badge("## main"), Some(("main".into(), 0, 0)));
        assert_eq!(badge("## main...origin/main"), Some(("main".into(), 0, 0)));
        assert_eq!(
            badge("## main...origin/main [ahead 2]"),
            Some(("main".into(), 2, 0))
        );
        assert_eq!(
            badge("## main...origin/main [behind 3]"),
            Some(("main".into(), 0, 3))
        );
        assert_eq!(
            badge("## main...origin/main [ahead 2, behind 1]"),
            Some(("main".into(), 2, 1))
        );
        assert_eq!(
            badge("## No commits yet on main"),
            Some(("main".into(), 0, 0)),
            "an unborn branch still badges by name"
        );
        assert_eq!(
            badge("## HEAD (no branch)"),
            None,
            "a detached HEAD has no branch to badge"
        );
        assert_eq!(badge("## "), None, "an empty header is no badge");
        assert_eq!(parse_branch_header("main"), None, "no `## ` prefix");
    }

    /// The chain's tail: the pane's cwd wins; the workspace's launch
    /// folder stands in; neither, no badge.
    #[test]
    fn badge_dir_prefers_the_pane_cwd_over_the_launch_folder() {
        let cwd = Path::new("/repo/sub");
        let launch = Path::new("/repo");
        assert_eq!(badge_dir(Some(cwd), Some(launch)), Some(cwd));
        assert_eq!(badge_dir(None, Some(launch)), Some(launch));
        assert_eq!(badge_dir(Some(cwd), None), Some(cwd));
        assert_eq!(badge_dir(None, None), None);
    }

    /// A real checkout: the badge resolves the branch; a plain directory
    /// is no repo and no badge. (Skipped where git is unavailable — the
    /// git-dependent integration suites already require it.)
    #[test]
    fn resolve_reads_a_real_repo_and_none_outside_one() {
        let _turn = CACHE_TURN.lock();
        let ok = std::process::Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok {
            return;
        }
        let tmp = std::env::temp_dir().join(format!(
            "par-mux-gitbadge-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(tmp.join("repo")).unwrap();
        let git = |args: &[&str], cwd: &Path| {
            std::process::Command::new("git")
                .args(["-c", "core.fsmonitor=false", "-C"])
                .arg(cwd)
                .args(args)
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .unwrap()
        };
        let repo = tmp.join("repo");
        // fsmonitor: bypassed in the test setup, same discipline.
        git(&["init", "-b", "feature/gitbadge"], &repo);
        std::fs::write(repo.join("f.txt"), "x\n").unwrap();
        git(&["add", "."], &repo);
        git(
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-m",
                "c",
            ],
            &repo,
        );
        reset_cache();
        let badge = resolve(&repo).expect("a committed repo badges");
        assert_eq!(badge.branch, "feature/gitbadge");
        assert_eq!((badge.ahead, badge.behind), (0, 0));
        // The plain directory next door is not a repo.
        reset_cache();
        let plain = tmp.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(resolve(&plain), None);
        reset_cache();
        assert_eq!(cached(None), None, "no directory, no badge");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The snapshot's contract: the cache serves stale entries too
    /// (stale-while-revalidate — a reply path never resolves), and the
    /// prune drops what nothing refreshes any more.
    #[test]
    fn cache_serves_stale_entries_and_prunes_expired_ones() {
        let _turn = CACHE_TURN.lock();
        let key: PathBuf = std::env::temp_dir().join("par-mux-gitbadge-stale");
        {
            let mut entries = cache().lock();
            entries.insert(
                key.clone(),
                CacheEntry {
                    at: Instant::now(),
                    badge: Some(GitBadge {
                        branch: "fresh".to_string(),
                        ahead: 0,
                        behind: 0,
                    }),
                },
            );
        }
        assert_eq!(
            cached(Some(&key)).map(|b| b.branch),
            Some("fresh".to_string()),
            "a fresh entry serves"
        );
        {
            let mut entries = cache().lock();
            entries.insert(
                key.clone(),
                CacheEntry {
                    at: Instant::now() - TEST_TTL,
                    badge: Some(GitBadge {
                        branch: "stale".to_string(),
                        ahead: 0,
                        behind: 0,
                    }),
                },
            );
        }
        assert_eq!(
            cached(Some(&key)).map(|b| b.branch),
            Some("stale".to_string()),
            "a stale entry still serves — the refresher owns the recompute"
        );
        // The prune drops what nothing has refreshed within
        // PRUNE_TTLS × ttl; a fresh-enough entry survives it.
        prune(TEST_TTL.saturating_mul(PRUNE_TTLS));
        assert_eq!(
            cached(Some(&key)).map(|b| b.branch),
            Some("stale".to_string()),
            "inside the prune bound the entry survives"
        );
        prune(Duration::ZERO);
        assert_eq!(cached(Some(&key)), None, "past the bound the entry drops");
        let _ = std::fs::remove_file(&key);
    }

    /// A directory that is not a repository: resolving it gives no badge.
    fn plain_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("par-mux-gitbadge-due-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(branch: &str, age: Duration) -> CacheEntry {
        CacheEntry {
            at: Instant::now() - age,
            badge: Some(GitBadge {
                branch: branch.to_string(),
                ahead: 0,
                behind: 0,
            }),
        }
    }

    const DUE_TTL: Duration = Duration::from_secs(60);
    /// How far a measured wait may sit below the ideal one on a slow host.
    const SLACK: Duration = Duration::from_secs(5);

    /// The refresher has no tick: with no live badge dir there is nothing
    /// to wait for, in a bare tree as in an empty list.
    #[test]
    fn the_refresher_has_no_deadline_without_a_live_badge_dir() {
        let empty: Vec<PathBuf> = Vec::new();
        assert_eq!(refresh_dirs(&empty, DUE_TTL), None);
        let tree = parking_lot::Mutex::new(crate::mux::tree::MuxTree::new(Box::new(
            crate::mux::pane::ShellPaneFactory::default(),
        )));
        assert_eq!(refresh_due(&tree, DUE_TTL), None);
    }

    /// The daemon answers while a badge's git read runs: the read holds no
    /// tree lock, which every new connection takes before its first reply.
    #[cfg(unix)]
    #[test]
    fn a_badge_read_leaves_the_tree_unlocked() {
        let _turn = CACHE_TURN.lock();
        reset_cache();
        let mut tree =
            crate::mux::tree::MuxTree::new(Box::new(crate::mux::pane::ShellPaneFactory::default()));
        tree.new_session("badges", 80, 24).unwrap();
        let tree = parking_lot::Mutex::new(tree);
        let reads = std::cell::Cell::new(0);
        let next = refresh_due_with(&tree, DUE_TTL, |_| {
            assert!(tree.try_lock().is_some(), "the read holds the tree lock");
            reads.set(reads.get() + 1);
            None
        });
        assert_eq!((reads.get(), next), (1, Some(DUE_TTL)));
    }

    /// A live badge dir with no entry, or an expired one, is read now and
    /// expires one `ttl` later.
    #[test]
    fn a_new_or_expired_badge_is_read_now_and_expires_one_ttl_later() {
        let _turn = CACHE_TURN.lock();
        let dir = plain_dir("new");
        reset_cache();

        let first = refresh_dirs(std::slice::from_ref(&dir), DUE_TTL);
        assert_eq!(first, Some(DUE_TTL), "a new entry expires one ttl from now");
        assert_eq!(
            cached(Some(&dir)),
            None,
            "a directory that is not a repository has no badge"
        );

        // An entry older than the ttl is read again.
        cache().lock().insert(
            dir.clone(),
            entry("stale", DUE_TTL + Duration::from_secs(1)),
        );
        let again = refresh_dirs(std::slice::from_ref(&dir), DUE_TTL);
        assert_eq!(again, Some(DUE_TTL));
        assert_eq!(
            cached(Some(&dir)),
            None,
            "the expired entry was replaced by a fresh read"
        );

        let _ = std::fs::remove_dir_all(&dir);
        reset_cache();
    }

    /// A fresh entry is left alone until it expires: no git read runs, and
    /// the wait is the time it has left.
    #[test]
    fn a_fresh_badge_keeps_its_entry_and_its_own_expiry() {
        let _turn = CACHE_TURN.lock();
        let dir = plain_dir("fresh");
        reset_cache();
        let half = DUE_TTL / 2;
        cache().lock().insert(dir.clone(), entry("kept", half));

        let next = refresh_dirs(std::slice::from_ref(&dir), DUE_TTL);

        assert_eq!(
            cached(Some(&dir)).map(|badge| badge.branch),
            Some("kept".to_string()),
            "no git read ran for a fresh entry"
        );
        assert!(
            matches!(next, Some(left) if left <= half && left + SLACK >= half),
            "the wait is about the entry's remaining lifetime, got {next:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
        reset_cache();
    }

    /// Of several live dirs, the one that expires first sets the wait.
    #[test]
    fn the_next_deadline_is_the_earliest_expiry_among_live_badges() {
        let _turn = CACHE_TURN.lock();
        let sooner = plain_dir("sooner");
        let later = plain_dir("later");
        reset_cache();
        let quarter = DUE_TTL / 4;
        cache()
            .lock()
            .insert(sooner.clone(), entry("a", DUE_TTL * 3 / 4));
        cache().lock().insert(later.clone(), entry("b", quarter));

        let next = refresh_dirs(&[sooner.clone(), later.clone()], DUE_TTL);

        assert!(
            matches!(next, Some(left) if left <= quarter && left + SLACK >= quarter),
            "the earliest expiry sets the wait, got {next:?}"
        );

        let _ = std::fs::remove_dir_all(&sooner);
        let _ = std::fs::remove_dir_all(&later);
        reset_cache();
    }
}
