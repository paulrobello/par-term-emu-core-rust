//! Ids that may not be created yet: a factory teardown for one is pending.
//!
//! Factories key their processes by id, and teardown runs after the id has
//! left the registry. Creating the id in between would overwrite the old
//! process's entry, and the teardown would then end the new one.

use super::*;
use parking_lot::Condvar;
use std::time::{Duration, Instant};

/// How long a dial waits for a pending teardown before it is refused. The
/// client retries.
const WAIT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Entry {
    /// Teardowns pending, plus a dial creating the id after one.
    held: usize,
    waiting: usize,
}

#[derive(Default)]
pub(super) struct BusyIds {
    ids: Mutex<HashMap<String, Entry>>,
    freed: Condvar,
    /// Test override of [`WAIT`] in milliseconds; 0 keeps it.
    #[cfg(test)]
    pub(super) wait_ms: std::sync::atomic::AtomicU64,
}

/// One hold on an id, released on drop (also when a factory panics, or a
/// runtime shuts down without running the teardown).
pub(super) struct Hold {
    busy: Arc<BusyIds>,
    id: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut ids = self.busy.ids.lock();
        if let Some(entry) = ids.get_mut(&self.id) {
            entry.held -= 1;
            if entry.held == 0 && entry.waiting == 0 {
                ids.remove(&self.id);
            }
        }
        self.busy.freed.notify_all();
    }
}

impl BusyIds {
    fn wait_limit(&self) -> Duration {
        #[cfg(test)]
        {
            let ms = self.wait_ms.load(Ordering::SeqCst);
            if ms > 0 {
                return Duration::from_millis(ms);
            }
        }
        WAIT
    }

    /// Run `remove` and, if it removed something, hold `id` in the same step,
    /// so no dial sees the id gone and free.
    pub(super) fn hold_after<T>(
        self: &Arc<Self>,
        id: &str,
        remove: impl FnOnce() -> Option<T>,
    ) -> Option<(T, Hold)> {
        let mut ids = self.ids.lock();
        let removed = remove()?;
        ids.entry(id.to_string()).or_default().held += 1;
        let hold = Hold {
            busy: Arc::clone(self),
            id: id.to_string(),
        };
        Some((removed, hold))
    }

    #[cfg(test)]
    pub(super) fn waiting(&self, id: &str) -> usize {
        self.ids.lock().get(id).map_or(0, |entry| entry.waiting)
    }

    /// `None` for an id nothing holds. Otherwise block until it is free and
    /// hold it, so that of several waiting dials one creates at a time.
    pub(super) fn wait_to_create(self: &Arc<Self>, id: &str) -> Result<Option<Hold>> {
        let mut ids = self.ids.lock();
        let Some(entry) = ids.get_mut(id) else {
            return Ok(None);
        };
        entry.waiting += 1;
        let deadline = Instant::now() + self.wait_limit();
        let mut timed_out = false;
        loop {
            // The entry stays while `waiting` counts this dial.
            let entry = ids.get_mut(id).expect("held for this waiter");
            if entry.held == 0 {
                entry.waiting -= 1;
                entry.held = 1;
                return Ok(Some(Hold {
                    busy: Arc::clone(self),
                    id: id.to_string(),
                }));
            }
            if timed_out {
                entry.waiting -= 1;
                return Err(StreamingError::ServerError(format!(
                    "session '{id}' is still closing; retry"
                )));
            }
            timed_out = self.freed.wait_until(&mut ids, deadline).timed_out();
        }
    }
}
