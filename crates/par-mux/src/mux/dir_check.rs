//! Checks of directories that may lie on a mount that does not answer.
//!
//! A `stat` of such a path blocks its thread until the mount comes back, so
//! each check runs on a detached thread that the caller gives up on. Never
//! call anything here with the tree lock held.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a caller waits for the file system before it gives up.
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
    let mut waiting = 0;
    for path in paths {
        if found.insert(path.clone(), DirState::NoAnswer).is_some() {
            continue;
        }
        let send = send.clone();
        let spawned = std::thread::Builder::new()
            .name("par-mux-dir-check".into())
            .spawn(move || {
                let state = look(&path);
                let _ = send.send((path, state));
            });
        waiting += usize::from(spawned.is_ok());
    }
    #[cfg(not(test))]
    let limit = LIMIT;
    #[cfg(test)]
    let limit = blocking::limit_for(found.keys()).unwrap_or(LIMIT);
    let deadline = Instant::now() + limit;
    while waiting > 0 {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok((path, state)) = receive.recv_timeout(left) else {
            break;
        };
        found.insert(path, state);
        waiting -= 1;
    }
    found
}

/// The first candidate, in the given order, that is a directory and answers.
pub(crate) fn first_usable_dir(candidates: Vec<PathBuf>) -> Option<PathBuf> {
    let found = check_dirs(candidates.iter().cloned());
    candidates
        .into_iter()
        .find(|dir| matches!(found.get(dir), Some(DirState::Usable { .. })))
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
pub(crate) use blocking::{block_checks_of, hold_checks_of};

/// Lets a test stand in for a mount that does not answer.
#[cfg(test)]
mod blocking {
    use parking_lot::{Condvar, Mutex};
    use std::path::{Path, PathBuf};

    struct Blocked {
        dir: PathBuf,
        held: bool,
        waiting: usize,
    }

    static BLOCKED: Mutex<Vec<Blocked>> = Mutex::new(Vec::new());
    static CHANGED: Condvar = Condvar::new();

    /// Checks of this directory and everything under it block until the
    /// returned guard drops, so their callers give up after the limit. Block a
    /// directory of your own (a tempdir): the list is shared by every test in
    /// the binary.
    pub(crate) fn block_checks_of(dir: &Path) -> Block {
        block(dir, false)
    }

    /// [`block_checks_of`], but the callers also keep waiting: for asserting
    /// what else runs while a check is in progress.
    pub(crate) fn hold_checks_of(dir: &Path) -> Block {
        block(dir, true)
    }

    fn block(dir: &Path, held: bool) -> Block {
        BLOCKED.lock().push(Blocked {
            dir: dir.to_path_buf(),
            held,
            waiting: 0,
        });
        Block(dir.to_path_buf())
    }

    pub(crate) struct Block(PathBuf);

    impl Block {
        /// Return once a check is blocked on this directory.
        pub(crate) fn wait_for_a_check(&self) {
            let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
            let mut blocked = BLOCKED.lock();
            while !blocked.iter().any(|b| b.dir == self.0 && b.waiting > 0) {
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

    pub(super) fn limit_for<'a>(
        mut paths: impl Iterator<Item = &'a PathBuf>,
    ) -> Option<std::time::Duration> {
        let blocked = BLOCKED.lock();
        paths
            .any(|path| blocked.iter().any(|b| b.held && path.starts_with(&b.dir)))
            .then_some(crate::mux::test_wait::CEILING * 2)
    }

    pub(super) fn wait_while_blocked(path: &Path) {
        let mut blocked = BLOCKED.lock();
        while let Some(found) = blocked.iter_mut().find(|b| path.starts_with(&b.dir)) {
            found.waiting += 1;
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
}
