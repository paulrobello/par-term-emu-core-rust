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
}
