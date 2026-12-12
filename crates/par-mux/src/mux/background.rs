//! The daemon's background alarm clock (IMP-004).
//!
//! The cadence, host-probe and git-badge workers used to wake on short fixed
//! sleeps to look for work; an idle daemon paid about 1,900 context switches
//! per 10 s for it. Each now sleeps until its own next deadline on this one
//! process-wide signal, and whatever may change what a worker should do next
//! wakes it: a command that changed the tree, a pane's exit, a pane's output
//! (the wake of its server's `OutputTally`), a plugin hook, a shutdown
//! request.
//!
//! A wake carries nothing. It only says "look again": every worker re-derives
//! its state and its next deadline after one, so a wake that reaches a worker
//! with nothing to do costs that worker one pass.
//!
//! No wake is lost between a worker's look and its sleep. The worker takes a
//! [`stamp`] before it looks, and [`park_until`] returns at once when the
//! clock has moved since, whether the wake landed before or after the call.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long a worker parks that has no deadline of its own: until something
/// wakes it. A day, so that nothing can depend on it being endless.
pub(crate) const PARKED: Duration = Duration::from_secs(24 * 60 * 60);

/// A handle on a clock: the daemon's ([`clock`]), or one a test owns so
/// that no other server's events can reach what it measures.
pub(crate) type Clock = Arc<Signal>;

pub(crate) struct Signal {
    /// Bumped by every wake: what a parked worker compares its stamp with.
    epoch: AtomicU64,
    /// Held by a waker while it bumps the epoch and by a worker while it
    /// compares and waits, so a bump cannot slip between the two.
    gate: Mutex<()>,
    changed: Condvar,
}

impl Signal {
    pub(crate) fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            gate: Mutex::new(()),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn stamp(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    pub(crate) fn park_until(&self, taken: u64, deadline: Instant) -> bool {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        while self.epoch.load(Ordering::Relaxed) == taken {
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            gate = self
                .changed
                .wait_timeout(gate, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        false
    }

    pub(crate) fn wake(&self) {
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        self.epoch.fetch_add(1, Ordering::Relaxed);
        self.changed.notify_all();
    }
}

/// The daemon's clock. One per process: a par-mux daemon is one server. In
/// a process that embeds several (the test binary) a wake from one reaches
/// the others too, where it costs each one pass.
pub(crate) fn clock() -> Clock {
    static CLOCK: OnceLock<Clock> = OnceLock::new();
    Arc::clone(CLOCK.get_or_init(|| Arc::new(Signal::new())))
}

/// Take one, then look for work, then [`park_until`] with it.
pub(crate) fn stamp() -> u64 {
    clock().stamp()
}

/// Sleep until `deadline`, or until a wake since `taken` was stamped.
/// Returns whether the deadline ended the sleep; false means a wake did.
pub(crate) fn park_until(taken: u64, deadline: Instant) -> bool {
    clock().park_until(taken, deadline)
}

/// Wake every worker parked on [`park_until`].
pub(crate) fn wake() {
    clock().wake()
}

// Unit tests live outside the src tree (ARC-008); `#[path]` keeps them in
// this crate's `cfg(test)` build with the module path and test names
// unchanged. The `tests/unit/` subdirectory is not auto-discovered by cargo,
// so the file is not an integration target.
#[cfg(test)]
#[path = "../../tests/unit/background_tests.rs"]
mod tests;
