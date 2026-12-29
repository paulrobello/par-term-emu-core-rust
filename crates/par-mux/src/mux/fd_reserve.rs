//! PT-020: a file-descriptor reserve that keeps the daemon's accept loop
//! alive under a low `RLIMIT_NOFILE`.
//!
//! Without a reserve, pane spawns spend the last free descriptors until
//! `accept` fails EMFILE and every control client is refused — including
//! `--stop`, which is how a wedged daemon becomes an unstoppable one (the
//! finding came out of par-term adversarial round 1). At bind the daemon
//! takes a protected pool of dummy descriptors; a pane spawn is admitted
//! only when [`PROBE`] more descriptors can be taken BESIDES the pool,
//! which measures the pane's real need against the table without ever
//! spending the reserve. The pool refills lazily as panes close and free
//! descriptors, and the refusal is a named, clean error instead of an
//! accept-loop starvation.

#![cfg(unix)]

/// Descriptors the reserve holds back from panes, two per control client
/// (the accepted socket and the writer's clone): eight clients can still be
/// served on a pane-saturated table.
pub(crate) const RESERVE: usize = 16;

/// Headroom a pane must be able to draw besides the reserve before a
/// spawn is admitted: a pane's PTY master, its child side, and the
/// reader's pipes take three or so descriptors each.
const PROBE: usize = 6;

use parking_lot::Mutex;
use std::os::fd::AsRawFd;

static POOL: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Duplicate one dummy descriptor (of a private /dev/null handle), or
/// `None` when the table is exhausted.
fn take_dummy() -> Option<i32> {
    let base = std::fs::File::open("/dev/null").ok()?;
    // SAFETY: duplicating a live descriptor; the duplicate outlives `base`.
    // Close-on-exec, which dup(2) would clear: a child must not inherit it.
    let copy = unsafe { libc::fcntl(base.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        None
    } else {
        Some(copy)
    }
}

/// Close a pool descriptor.
fn drop_dummy(fd: i32) {
    // SAFETY: closing a descriptor the pool owns.
    unsafe {
        libc::close(fd);
    }
}

/// Arm the reserve at daemon bind: hold [`RESERVE`] dummies for the
/// accept loop's sake. The pool stays at the reserve — pane admission is
/// probed against live headroom, not spent from the pool.
pub(crate) fn arm() {
    let mut pool = POOL.lock();
    if !pool.is_empty() {
        return;
    }
    for _ in 0..RESERVE {
        match take_dummy() {
            Some(fd) => pool.push(fd),
            None => break,
        }
    }
    if pool.len() < RESERVE {
        log::warn!(
            "par-mux: file-descriptor reserve is thin ({} held) — a tight \
             table at bind",
            pool.len()
        );
    }
}

/// Give the reserve up to whatever could not get a descriptor: the accept
/// loop, a client's writer, the final save. Returns whether anything was
/// held. [`admit_pane`] refills it, and admits no pane until it can.
pub(crate) fn release() -> bool {
    let mut pool = POOL.lock();
    let held = !pool.is_empty();
    for fd in pool.drain(..) {
        drop_dummy(fd);
    }
    held
}

/// Leave a free descriptor for the next `accept`, giving the reserve up when
/// there is none. On macOS an `accept` that fails with EMFILE discards the
/// waiting connection, so a release after the failure loses that client
/// (Linux keeps it queued).
pub(crate) fn make_room_to_accept() {
    let full = std::fs::File::open("/dev/null")
        .is_err_and(|err| matches!(err.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)));
    if full && release() {
        log::warn!("par-mux: descriptors exhausted; serving from the reserve");
    }
}

/// Whether the reserve has been given up and not yet refilled: descriptors
/// are scarce, so optional ones are skipped.
pub(crate) fn is_tight() -> bool {
    let pool = POOL.lock();
    pool.capacity() > 0 && pool.len() < RESERVE
}

/// Pool descriptors currently held (test observation only — admission is
/// probed, never measured).
#[cfg(test)]
pub(crate) fn held() -> usize {
    POOL.lock().len()
}

/// Answer whether a new pane may spawn: top the reserve up from the
/// process's current headroom (panes that closed freed descriptors),
/// then probe [`PROBE`] descriptors BESIDES the reserve — a probe taking
/// the table's real free descriptors. Probes are closed again; a pane
/// admitted here draws from the headroom the probe measured. Refusal is
/// the named [`crate::mux::pane::MuxError::FdReserveSpent`] contract.
pub(crate) fn admit_pane() -> Result<(), crate::mux::pane::MuxError> {
    {
        let mut pool = POOL.lock();
        while pool.len() < RESERVE {
            match take_dummy() {
                Some(fd) => pool.push(fd),
                None => break,
            }
        }
    }
    // Probe real headroom: descriptors the reserve does not already hold.
    let mut probes: Vec<i32> = Vec::with_capacity(PROBE);
    while probes.len() < PROBE {
        match take_dummy() {
            Some(fd) => probes.push(fd),
            None => break,
        }
    }
    let ok = probes.len() >= PROBE;
    for fd in probes {
        drop_dummy(fd);
    }
    if ok {
        Ok(())
    } else {
        Err(crate::mux::pane::MuxError::FdReserveSpent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test because the pool is process-global: arming is a no-op the
    /// second time, the reserve holds its target on a roomy table, and
    /// admission probes real headroom without spending the reserve.
    /// (A true-exhaustion refusal is proven by the ulimit integration
    /// test in mux_daemon; this unit pins the accounting.)
    /// r4-daemon-09: no hook or helper process inherits the reserve.
    #[test]
    fn every_pool_descriptor_closes_on_exec() {
        arm();
        let pool = POOL.lock();
        assert!(!pool.is_empty());
        for &fd in pool.iter() {
            // SAFETY: F_GETFD only reads the flags of a descriptor the pool
            // holds under this lock.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0, "{fd}: {flags}");
        }
    }

    #[test]
    fn the_reserve_arms_once_and_admission_probes_headroom() {
        arm();
        let first = held();
        assert!(first >= RESERVE, "the pool armed: {first}");
        arm();
        assert_eq!(held(), first, "a second arm is a no-op");
        admit_pane().expect("a roomy table admits");
        admit_pane().expect("admission never spends the reserve");
        assert_eq!(held(), first, "admission leaves the reserve intact");
    }
}
