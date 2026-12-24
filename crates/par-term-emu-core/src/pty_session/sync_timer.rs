//! Wakes a reader's release thread when a synchronized update is overdue.
//! The thread starts with the first update left open, and parks with no
//! timeout while there is no deadline.

use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct SyncTimer {
    state: Mutex<State>,
    changed: Condvar,
    released: Condvar,
}

#[derive(Default)]
struct State {
    deadline: Option<Instant>,
    thread: Option<ThreadId>,
    releasing: bool,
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
        if state.thread.is_none() {
            let timer = Arc::clone(self);
            match super::spawn_worker("pty-sync-timer", move || timer.run(release)) {
                Ok(handle) => state.thread = Some(handle.thread().id()),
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

    /// Whether the caller is the release thread, so inside a release.
    pub(super) fn on_timer_thread(&self) -> bool {
        self.state.lock().thread == Some(std::thread::current().id())
    }

    /// Wait, at most `timeout`, for a release in progress. Call from another
    /// thread, after [`Self::close`].
    pub(super) fn wait_released(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock();
        while state.releasing {
            if self.released.wait_until(&mut state, deadline).timed_out() {
                break;
            }
        }
    }

    /// Whether the thread was started, and how often it has woken.
    #[cfg(test)]
    pub(super) fn activity(&self) -> (bool, usize) {
        let state = self.state.lock();
        (state.thread.is_some(), state.wakes)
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
                    state.releasing = true;
                    parking_lot::MutexGuard::unlocked(&mut state, &release);
                    state.releasing = false;
                    self.released.notify_all();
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
