//! Killing panes the tree has given up.

use crate::mux::pane::MuxPane;
use parking_lot::Mutex;
use std::sync::Arc;

#[cfg(test)]
thread_local! {
    /// Makes this thread's next pane-kill thread spawns fail, as at a pids limit.
    pub(crate) static REFUSE_KILL_THREAD: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// One daemon's pane kills. Shared by every tree that replaces another.
#[derive(Default)]
pub(crate) struct Kills {
    /// Panes killed on the caller's thread. That caller may hold the tree
    /// lock, and dropping a pane joins threads that can be waiting for it,
    /// so a later kill thread drops them.
    parked: Mutex<Vec<MuxPane>>,
}

impl Kills {
    /// Kill a pane the tree has already removed, off the tree lock: killing is
    /// signal-then-reap with a bounded wait (portable-pty polls its SIGHUP
    /// grace for ~200 ms before SIGKILL, and the reap adds a short wait after),
    /// and running that under the tree mutex would stall every command for the
    /// duration. When no thread can start (a pids or address-space limit) the
    /// kill runs on the caller's thread.
    pub(crate) fn kill(self: &Arc<Self>, mut pane: MuxPane) {
        // Stop forwarding before the SIGHUP, on this thread: the pane's id may
        // already belong to a replacement (respawn), and the reader can deliver
        // bytes before the kill thread first runs (ARC-089).
        pane.detach_output();
        // Shared, because a failed spawn drops its closure and what it holds.
        let slot = Arc::new(Mutex::new(Some(pane)));
        let spawned = {
            let (slot, kills) = (Arc::clone(&slot), Arc::clone(self));
            spawn_kill_thread(move || {
                let pane = slot.lock().take();
                if let Some(mut pane) = pane {
                    let _ = pane.kill();
                }
                let parked = std::mem::take(&mut *kills.parked.lock());
                drop(parked);
            })
        };
        if let Err(err) = spawned {
            log::warn!("par-mux: cannot spawn a pane kill thread ({err}); killing inline");
            if let Some(mut pane) = slot.lock().take() {
                let _ = pane.kill();
                self.parked.lock().push(pane);
            }
        }
    }
}

fn spawn_kill_thread(body: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if REFUSE_KILL_THREAD.get() {
        return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    }
    std::thread::Builder::new()
        .name("par-mux-pane-kill".into())
        .spawn(body)
        .map(drop)
}
