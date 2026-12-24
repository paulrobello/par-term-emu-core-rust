//! Wakes a reader's release thread when a synchronized update is overdue.
//! The thread starts with the first update left open, and parks with no
//! timeout while there is no deadline.

use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::time::Instant;

#[derive(Default)]
pub(super) struct SyncTimer {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    deadline: Option<Instant>,
    started: bool,
    closed: bool,
    #[cfg(test)]
    wakes: usize,
}

impl SyncTimer {
    /// Run `release` once `deadline` has passed. A later deadline replaces
    /// an earlier one without waking the thread.
    pub(super) fn arm(self: &Arc<Self>, deadline: Instant, release: impl Fn() + Send + 'static) {
        let mut state = self.state.lock();
        if state.closed {
            return;
        }
        let idle = state.deadline.replace(deadline).is_none();
        if !state.started {
            let timer = Arc::clone(self);
            match super::spawn_worker("pty-sync-timer", move || timer.run(release)) {
                Ok(_) => state.started = true,
                // The next output still shows an overdue update.
                Err(err) => log::warn!("par-term-emu: no synchronized update timer: {err}"),
            }
        } else if idle {
            self.changed.notify_one();
        }
    }

    pub(super) fn close(&self) {
        self.state.lock().closed = true;
        self.changed.notify_one();
    }

    /// Whether the thread was started, and how often it has woken.
    #[cfg(test)]
    pub(super) fn activity(&self) -> (bool, usize) {
        let state = self.state.lock();
        (state.started, state.wakes)
    }

    fn run(&self, release: impl Fn()) {
        let mut state = self.state.lock();
        while !state.closed {
            match state.deadline {
                None => self.changed.wait(&mut state),
                Some(deadline) if Instant::now() < deadline => {
                    self.changed.wait_until(&mut state, deadline);
                }
                Some(_) => {
                    state.deadline = None;
                    parking_lot::MutexGuard::unlocked(&mut state, &release);
                    continue;
                }
            }
            #[cfg(test)]
            {
                state.wakes += 1;
            }
        }
    }
}
