//! Checks of directories that may lie on a mount that does not answer.
//!
//! A `stat` of such a path blocks its thread until the mount comes back, so
//! each check runs on a detached thread that the caller gives up on. Never
//! call anything here with the tree lock held.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a caller waits for the file system before it gives up.
#[cfg(not(test))]
const LIMIT: Duration = Duration::from_secs(2);

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DirState {
    /// A directory. `canonical` is its resolved spelling.
    Usable { canonical: PathBuf },
    /// Answered: missing, or not a directory.
    NotADirectory,
    /// No answer within the limit.
    NoAnswer,
}

/// Check every distinct path at the same time, under one shared limit.
pub(crate) fn check_dirs(paths: impl IntoIterator<Item = PathBuf>) -> HashMap<PathBuf, DirState> {
    let mut found = HashMap::new();
    let (send, receive) = mpsc::channel();
    let mut pending = HashSet::new();
    for path in paths {
        if found.insert(path.clone(), DirState::NoAnswer).is_some() {
            continue;
        }
        let send = send.clone();
        let checked = path.clone();
        let spawned = std::thread::Builder::new()
            .name("par-mux-dir-check".into())
            .spawn(move || {
                let state = look(&checked);
                let _ = send.send((checked, state));
            });
        if spawned.is_ok() {
            pending.insert(path);
        }
    }
    collect(&receive, pending, &mut found);
    found
}

/// Take the answers until every check has one or the shared limit passes.
#[cfg(not(test))]
fn collect(
    receive: &mpsc::Receiver<(PathBuf, DirState)>,
    mut pending: HashSet<PathBuf>,
    found: &mut HashMap<PathBuf, DirState>,
) {
    let deadline = Instant::now() + LIMIT;
    while !pending.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok((path, state)) = receive.recv_timeout(left) else {
            break;
        };
        pending.remove(&path);
        found.insert(path, state);
    }
}

/// In a test a busy machine must not turn a late answer into none, so there is
/// no `LIMIT`: only a path blocked by [`block_checks_of`] is given up on,
/// once its check is seen waiting and every other path has answered.
#[cfg(test)]
fn collect(
    receive: &mpsc::Receiver<(PathBuf, DirState)>,
    mut pending: HashSet<PathBuf>,
    found: &mut HashMap<PathBuf, DirState>,
) {
    let deadline = Instant::now() + blocking::deadline_for(pending.iter());
    while !pending.iter().all(|path| blocking::given_up_on(path)) && Instant::now() < deadline {
        if let Ok((path, state)) = receive.recv_timeout(Duration::from_millis(10)) {
            pending.remove(&path);
            found.insert(path, state);
        }
    }
}

/// The first candidate, in the given order, that is a directory and answers.
pub(crate) fn first_usable_dir(candidates: Vec<PathBuf>) -> Option<PathBuf> {
    // The plain spelling follows its marked one, so a directory really named
    // that way wins.
    let candidates: Vec<PathBuf> = candidates
        .into_iter()
        .flat_map(|dir| {
            let plain = without_deleted_mark(&dir);
            std::iter::once(dir).chain(plain)
        })
        .collect();
    let found = check_dirs(candidates.iter().cloned());
    candidates
        .into_iter()
        .find(|dir| matches!(found.get(dir), Some(DirState::Usable { .. })))
}

/// The live cwd of process `pid`, as [`crate::mux::pane::process_cwd`] reads
/// it, in its plain spelling. It asks the file system, so never call it with
/// the tree lock held.
pub(crate) fn live_cwd(pid: u32) -> Option<PathBuf> {
    let cwd = crate::mux::pane::process_cwd(pid)?;
    match without_deleted_mark(&cwd) {
        Some(plain) if matches!(cwd.try_exists(), Ok(false)) => Some(plain),
        _ => Some(cwd),
    }
}

/// `path` without the ` (deleted)` that Linux appends to the cwd link of a
/// process whose directory was removed. `None` when it has no such ending.
#[cfg(target_os = "linux")]
fn without_deleted_mark(path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes().strip_suffix(b" (deleted)")?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(not(target_os = "linux"))]
fn without_deleted_mark(_path: &Path) -> Option<PathBuf> {
    None
}

/// The check itself. Runs on its own thread.
fn look(path: &Path) -> DirState {
    #[cfg(test)]
    blocking::wait_while_blocked(path);
    if !path.is_dir() {
        return DirState::NotADirectory;
    }
    DirState::Usable {
        canonical: path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
    }
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(unused_imports))]
pub(crate) use blocking::{block_checks_of, hold_checks_of};

/// Lets a test stand in for a mount that does not answer.
#[cfg(test)]
mod blocking {
    use parking_lot::{Condvar, Mutex};
    use std::path::{Path, PathBuf};

    struct Blocked {
        dir: PathBuf,
        held: bool,
        waiting: Vec<PathBuf>,
    }

    static BLOCKED: Mutex<Vec<Blocked>> = Mutex::new(Vec::new());
    static CHANGED: Condvar = Condvar::new();

    /// Checks of this directory and everything under it block until the
    /// returned guard drops, so their callers give up on them. Block a
    /// directory of your own (a tempdir): the list is shared by every test in
    /// the binary.
    pub(crate) fn block_checks_of(dir: &Path) -> Block {
        block(dir, false)
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    /// [`block_checks_of`], but the callers also keep waiting: for asserting
    /// what else runs while a check is in progress.
    pub(crate) fn hold_checks_of(dir: &Path) -> Block {
        block(dir, true)
    }

    fn block(dir: &Path, held: bool) -> Block {
        BLOCKED.lock().push(Blocked {
            dir: dir.to_path_buf(),
            held,
            waiting: Vec::new(),
        });
        Block(dir.to_path_buf())
    }

    pub(crate) struct Block(PathBuf);

    impl Block {
        #[cfg_attr(not(unix), allow(dead_code))]
        /// Return once a check is blocked on this directory.
        pub(crate) fn wait_for_a_check(&self) {
            let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
            let mut blocked = BLOCKED.lock();
            while !blocked
                .iter()
                .any(|b| b.dir == self.0 && !b.waiting.is_empty())
            {
                assert!(
                    !CHANGED.wait_until(&mut blocked, deadline).timed_out(),
                    "no check of {} began",
                    self.0.display()
                );
            }
        }
    }

    impl Drop for Block {
        fn drop(&mut self) {
            BLOCKED.lock().retain(|b| b.dir != self.0);
            CHANGED.notify_all();
        }
    }

    /// The only deadline of a test's check. A held check outlives the waits
    /// of the test that holds it.
    pub(super) fn deadline_for<'a>(
        mut paths: impl Iterator<Item = &'a PathBuf>,
    ) -> std::time::Duration {
        let blocked = BLOCKED.lock();
        let held = paths.any(|path| blocked.iter().any(|b| b.held && path.starts_with(&b.dir)));
        crate::mux::test_wait::CEILING * if held { 2 } else { 1 }
    }

    /// Whether the check of `path` is waiting on a block that is not held.
    pub(super) fn given_up_on(path: &Path) -> bool {
        BLOCKED
            .lock()
            .iter()
            .any(|b| !b.held && b.waiting.iter().any(|waiting| waiting == path))
    }

    pub(super) fn wait_while_blocked(path: &Path) {
        let mut blocked = BLOCKED.lock();
        while let Some(found) = blocked.iter_mut().find(|b| path.starts_with(&b.dir)) {
            found.waiting.push(path.to_path_buf());
            CHANGED.notify_all();
            CHANGED.wait(&mut blocked);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_directory_is_unanswered_and_the_others_are_not() {
        let hung = tempfile::tempdir().expect("tempdir");
        let good = tempfile::tempdir().expect("tempdir");
        let gone = good.path().join("gone");
        let block = block_checks_of(hung.path());

        let found = check_dirs([hung.path(), good.path(), &gone].map(Path::to_path_buf));
        assert_eq!(found[hung.path()], DirState::NoAnswer);
        assert!(matches!(found[good.path()], DirState::Usable { .. }));
        assert_eq!(found[&gone], DirState::NotADirectory);
        assert_eq!(
            first_usable_dir(vec![gone, hung.path().into(), good.path().into()]),
            Some(good.path().to_path_buf())
        );

        drop(block);
        assert_eq!(
            first_usable_dir(vec![hung.path().into()]),
            Some(hung.path().to_path_buf())
        );
    }

    /// r6-daemon-09: Linux appends ` (deleted)` to the cwd of a process whose
    /// directory was removed, also when it has been made again since.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_remade_directory_has_its_plain_path_and_a_literal_name_is_kept() {
        let root = tempfile::tempdir().expect("tempdir");
        let remade = root.path().join("build");
        let literal = root.path().join("x (deleted)");
        for (dir, remake) in [(&remade, true), (&literal, false)] {
            std::fs::create_dir(dir).expect("mkdir");
            let mut child = std::process::Command::new("sleep")
                .arg("600")
                .current_dir(dir)
                .spawn()
                .expect("spawn sleep");
            if remake {
                std::fs::remove_dir(dir).expect("rmdir");
                std::fs::create_dir(dir).expect("mkdir again");
            }
            let cwd = live_cwd(child.id());
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(cwd.as_deref(), Some(dir.as_path()));
            let marked = PathBuf::from(format!("{} (deleted)", dir.display()));
            let read = if remake { marked } else { dir.clone() };
            assert_eq!(first_usable_dir(vec![read]).as_deref(), Some(dir.as_path()));
        }
    }
}
