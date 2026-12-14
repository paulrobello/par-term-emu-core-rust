use super::super::ipc::LocalStream;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct ReaderAdmission {
    limit: Option<NonZeroUsize>,
    active: Arc<AtomicUsize>,
}

impl ReaderAdmission {
    pub(super) fn set_limit(&mut self, limit: Option<NonZeroUsize>) {
        self.limit = limit;
    }

    /// Whether the next connection would be refused at the reader limit,
    /// with the limit value for the refusal message. Advisory — the
    /// concurrent exit of another reader can free the slot before `wrap`
    /// runs; `wrap` stays the admission authority (PM-029).
    pub(super) fn refused_at_limit(&self) -> Option<usize> {
        let limit = self.limit?;
        (self.active.load(Ordering::Relaxed) >= limit.get()).then_some(limit.get())
    }

    pub(super) fn wrap<F: FnOnce()>(&self, serve: F) -> Option<impl FnOnce() + use<F>> {
        let permit = if let Some(limit) = self.limit {
            self.active
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |active| {
                    (active < limit.get()).then(|| active + 1)
                })
                .ok()?;
            Some(ReaderPermit(Arc::clone(&self.active)))
        } else {
            None
        };
        // A failed spawn drops the unstarted closure and its permit.
        Some(move || {
            let _permit = permit;
            serve();
        })
    }
}

struct ReaderPermit(Arc<AtomicUsize>);

impl Drop for ReaderPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The one-line JSON refusal the daemon writes before closing a connection
/// refused at the reader limit (PM-029). Unframed, like the hook-only
/// endpoint's diagnostics: the control client's prelude sees the close and
/// probes the drained line. Failure to write still closes the connection —
/// the silent close remains the last resort, not the contract.
pub(super) fn write_capacity_refusal(stream: &mut LocalStream, limit: usize) {
    use std::io::Write as _;
    let line =
        format!("{{\"error\":\"daemon at max-active-readers ({limit}); connection closed\"}}\n");
    let _ = stream.write_all(line.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn readers_are_admitted_without_an_explicit_limit() {
        let admission = ReaderAdmission::default();
        let first = admission.wrap(|| {}).expect("first reader admitted");
        let second = admission.wrap(|| {}).expect("second reader admitted");
        first();
        second();
    }

    #[test]
    fn reader_slots_are_shared_and_reused_after_normal_exit() {
        let mut admission = ReaderAdmission::default();
        admission.set_limit(NonZeroUsize::new(2));
        let (release, wait) = std::sync::mpsc::channel();
        let first = admission
            .wrap(move || wait.recv().unwrap())
            .expect("first reader admitted");
        let first = std::thread::spawn(first);
        let second = admission.wrap(|| {}).expect("second reader admitted");
        assert!(admission.wrap(|| {}).is_none());

        release.send(()).unwrap();
        first.join().unwrap();
        let replacement = admission.wrap(|| {}).expect("exited reader freed its slot");
        assert!(admission.wrap(|| {}).is_none());
        second();
        replacement();
    }

    #[test]
    fn reader_slot_is_returned_when_spawn_drops_the_task() {
        fn refuse_spawn(task: impl FnOnce()) -> io::Result<()> {
            drop(task);
            Err(io::Error::other("simulated thread spawn refusal"))
        }

        let mut admission = ReaderAdmission::default();
        admission.set_limit(NonZeroUsize::new(1));
        let task = admission
            .wrap(|| panic!("the refused reader must not run"))
            .expect("reader admitted before spawn");
        assert!(admission.wrap(|| {}).is_none());
        assert!(refuse_spawn(task).is_err());
        assert!(admission.wrap(|| {}).is_some());
    }

    /// PM-029: the capacity probe names the limit only when the house is
    /// full — with no limit configured, with a slot free, never after an
    /// exit frees one. `wrap` remains the admission authority; this probe
    /// only decides whether a refusal line is written.
    #[test]
    fn a_refusal_probe_names_the_limit_only_when_at_capacity() {
        let mut admission = ReaderAdmission::default();
        assert_eq!(admission.refused_at_limit(), None, "no limit configured");
        admission.set_limit(NonZeroUsize::new(2));
        assert_eq!(admission.refused_at_limit(), None, "a slot is free");

        let (release, wait) = std::sync::mpsc::channel();
        let held = admission
            .wrap(move || wait.recv().unwrap())
            .expect("first reader admitted");
        let held = std::thread::spawn(held);
        let second = admission.wrap(|| {}).expect("second reader admitted");
        assert_eq!(admission.refused_at_limit(), Some(2), "house full");

        release.send(()).unwrap();
        held.join().unwrap();
        second();
        assert_eq!(admission.refused_at_limit(), None, "an exit freed a slot");
    }
}
