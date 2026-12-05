//! ARC-005: scoped locking for the daemon's session tree.
//!
//! The tree mutex is the daemon's one global lock, and its about-200
//! hand-scoped raw `tree.lock()` sites each chose their own guard extent:
//! nothing structural kept a guard from living across a slow call. This
//! module is the shape the ratchet drives toward ([`with_tree`] and
//! [`with_tree_mut`]): the guard is confined to the closure, so the lock's
//! extent is visible at the call site, and a slow call left in the closure
//! body reads as a deliberate, reviewable choice instead of an accident of
//! scoping.
//!
//! Policy: new code uses the scoped handle. Existing raw sites convert as
//! they are touched; the raw count is ratcheted by
//! `scripts/check_mux_lock_sites.py` (in `make checkall`), which fails when
//! the number of raw `tree.lock()` / `state.lock()` sites in non-test daemon
//! code rises above its recorded baseline. Sites whose comment documents
//! holding the lock across a slow call (the two-phase spawn and release
//! patterns) keep their deliberate shape; the handle changes no locking
//! semantics.

use super::MuxTree;
use parking_lot::Mutex;

/// Run `body` with the daemon tree lock held for the closure's extent only.
///
/// The guard cannot outlive `body`, so the lock's extent is exactly the
/// closure body, visible at the call site. Shared (`&MuxTree`) form for
/// read-only bodies; [`with_tree_mut`] for bodies that mutate the tree.
pub(crate) fn with_tree<R>(tree: &Mutex<MuxTree>, body: impl FnOnce(&MuxTree) -> R) -> R {
    let guard = tree.lock();
    body(&guard)
}

/// [`with_tree`]'s exclusive form: `body` receives `&mut MuxTree`.
///
/// The underlying lock is the same mutex (`parking_lot::Mutex`), so both
/// forms take the tree exclusively; the split documents the closure's access
/// and lets the borrow checker enforce it.
pub(crate) fn with_tree_mut<R>(tree: &Mutex<MuxTree>, body: impl FnOnce(&mut MuxTree) -> R) -> R {
    let mut guard = tree.lock();
    body(&mut guard)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::pane::ShellPaneFactory;
    use std::sync::Arc;
    use std::thread;

    fn test_tree() -> Arc<Mutex<MuxTree>> {
        Arc::new(Mutex::new(MuxTree::new(Box::new(
            ShellPaneFactory::default(),
        ))))
    }

    #[test]
    fn scoped_handle_returns_the_closure_value() {
        let tree = test_tree();
        let session = with_tree_mut(&tree, |t| {
            t.new_session("s", 80, 24)
                .expect("fresh tree accepts a session")
        });
        let name = with_tree(&tree, |t| {
            t.session(session)
                .map(|s| s.name.clone())
                .expect("session exists")
        });
        assert_eq!(name, "s");
    }

    #[test]
    fn scoped_handle_releases_before_the_call_returns() {
        // The guard is confined to the closure: a second with_tree on
        // another thread acquires as soon as the first returns (a leaked
        // guard would deadlock this join under parking_lot's no-timeout
        // lock()).
        let tree = test_tree();
        with_tree_mut(&tree, |t| {
            t.new_session("held", 80, 24).expect("fresh tree");
        });
        let other = thread::spawn({
            let tree = Arc::clone(&tree);
            move || with_tree(&tree, |t| t.sessions().len())
        });
        assert_eq!(other.join().expect("reader thread"), 1);
    }
}
