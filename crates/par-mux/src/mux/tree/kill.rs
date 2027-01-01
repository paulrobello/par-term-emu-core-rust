//! Killing panes the tree has given up.

use crate::mux::pane::MuxPane;
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
thread_local! {
    /// Makes this thread's next pane-kill thread spawns fail, as at a pids limit.
    pub(crate) static REFUSE_KILL_THREAD: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Holds this thread's next pane kill until the sender fires or drops.
    pub(crate) static HOLD_KILL: std::cell::Cell<Option<std::sync::mpsc::Receiver<()>>> =
        const { std::cell::Cell::new(None) };
    /// Stands for an exit not yet seen after this thread's next pane kill:
    /// the first sender reports that the wait for it began, and the wait lasts
    /// until the receiver's sender fires or drops.
    pub(crate) static HOLD_EXIT: std::cell::Cell<Option<ExitHold>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) type ExitHold = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);

/// One daemon's pane kills. Shared by every tree that replaces another.
#[derive(Default)]
pub(crate) struct Kills {
    /// Panes killed on the caller's thread. That caller may hold the tree
    /// lock, and dropping a pane joins threads that can be waiting for it,
    /// so a later kill thread drops them.
    parked: Mutex<Vec<MuxPane>>,
    /// Kills handed over whose child's exit has not been observed.
    running: Mutex<usize>,
    finished: Condvar,
}

/// One kill in [`Kills::running`], until dropped.
struct Running(Arc<Kills>);

impl Drop for Running {
    fn drop(&mut self) {
        *self.0.running.lock() -= 1;
        self.0.finished.notify_all();
    }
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
        *self.running.lock() += 1;
        let running = Running(Arc::clone(self));
        // Shared, because a failed spawn drops its closure and what it holds.
        let slot = Arc::new(Mutex::new(Some((pane, running))));
        let spawned = {
            let (slot, kills) = (Arc::clone(&slot), Arc::clone(self));
            spawn_kill_thread(move || {
                let taken = slot.lock().take();
                if let Some((mut pane, running)) = taken {
                    // A child that could not be signalled runs on for as
                    // long as it likes, so only an Ok kill is waited for.
                    // No limit: [`Self::wait`] callers have their own.
                    if pane.kill().is_ok() {
                        await_exit(&mut pane, None);
                    }
                    // Before the pane drops, which can take seconds.
                    drop(running);
                }
                let parked = std::mem::take(&mut *kills.parked.lock());
                drop(parked);
            })
        };
        if let Err(err) = spawned {
            log::warn!("par-mux: cannot spawn a pane kill thread ({err}); killing inline");
            let taken = slot.lock().take();
            if let Some((mut pane, _running)) = taken {
                let _ = pane.kill();
                self.parked.lock().push(pane);
            }
        }
    }

    /// Kill a pane the caller holds outside the tree, on this thread and
    /// with no tree lock held. Counted, so a stop waits for it. The caller
    /// still owns the pane and hands it to [`Self::kill`] to drop it.
    /// Waits at most `limit` past the kill for the child's exit.
    pub(crate) fn kill_held(self: &Arc<Self>, pane: &mut MuxPane, limit: Duration) {
        *self.running.lock() += 1;
        let _running = Running(Arc::clone(self));
        if pane.kill().is_ok() {
            await_exit(pane, Some(limit));
        }
    }

    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        *self.running.lock()
    }

    /// Wait, at most `limit`, for every kill handed over to end.
    pub(crate) fn wait(&self, limit: Duration) {
        let mut running = self.running.lock();
        self.finished
            .wait_while_for(&mut running, |running| *running > 0, limit);
    }
}

/// Poll until the killed pane's child has an observed exit, or cannot be
/// asked, or `limit` has passed.
fn await_exit(pane: &mut MuxPane, limit: Option<Duration>) {
    #[cfg(test)]
    if let Some((began, held)) = HOLD_EXIT.take() {
        let _ = began.send(());
        let _ = held.recv();
    }
    let started = Instant::now();
    while pane.exit_unseen() && !limit.is_some_and(|limit| started.elapsed() >= limit) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn spawn_kill_thread(body: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    #[cfg(test)]
    if REFUSE_KILL_THREAD.get() {
        return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
    }
    #[cfg(test)]
    let body = {
        let held = HOLD_KILL.take();
        let exit = HOLD_EXIT.take();
        move || {
            HOLD_EXIT.set(exit);
            if let Some(held) = held {
                let _ = held.recv();
            }
            body();
        }
    };
    std::thread::Builder::new()
        .name("par-mux-pane-kill".into())
        .spawn(body)
        .map(drop)
}
