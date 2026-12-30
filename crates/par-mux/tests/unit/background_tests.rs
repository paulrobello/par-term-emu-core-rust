//! Unit tests for `crate::mux::background`.
//!
//! Each test runs on its own [`Signal`]: the daemon's is process-wide, and
//! other tests in this binary dispatch commands that wake it.
//! Run with `cargo test -p par-mux --lib mux::background::tests`.
use super::*;
use std::sync::Arc;
use std::time::Duration;

/// A park with no wake ends at its deadline, and reports that it did.
#[test]
fn a_park_without_a_wake_ends_at_its_deadline() {
    let clock = Signal::new();
    let started = Instant::now();
    assert!(clock.park_until(clock.stamp(), started + Duration::from_millis(60)));
    assert!(started.elapsed() >= Duration::from_millis(60));
}

/// A wake ends a long park at once, and the worker can tell a wake from its
/// deadline.
#[test]
fn a_wake_ends_a_park_early() {
    let clock = Arc::new(Signal::new());
    let parked = Arc::clone(&clock);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let outcome = parked.park_until(parked.stamp(), started + Duration::from_secs(60));
        let _ = tx.send((outcome, started.elapsed()));
    });
    std::thread::sleep(Duration::from_millis(100));

    clock.wake();

    let (by_deadline, elapsed) = rx
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("the parked worker returned");
    assert!(!by_deadline, "a wake, not the deadline, ended the park");
    // timing: relative to the 60 s park deadline.
    assert!(
        elapsed < Duration::from_secs(30),
        "the wake ended the park at once, after {elapsed:?}"
    );
}

/// The race a bare sleep loses: the wake lands after the worker took its
/// stamp and before it parked.
#[test]
fn a_wake_between_the_stamp_and_the_park_is_not_lost() {
    let clock = Signal::new();
    let taken = clock.stamp();

    clock.wake();

    let started = Instant::now();
    assert!(!clock.park_until(taken, started + Duration::from_secs(60)));
    // timing: relative to the 60 s park deadline.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the park returned at once"
    );
}

/// A stamp taken after a wake is not held against that wake: only a later
/// one ends the park.
#[test]
fn a_wake_before_the_stamp_does_not_end_the_park() {
    let clock = Signal::new();
    clock.wake();
    let taken = clock.stamp();

    let started = Instant::now();
    assert!(clock.park_until(taken, started + Duration::from_millis(60)));
    assert!(started.elapsed() >= Duration::from_millis(60));
}

/// One wake reaches every parked worker, since the cadence, host-probe and
/// badge workers all park on the same clock.
#[test]
fn a_wake_reaches_every_parked_worker() {
    let clock = Arc::new(Signal::new());
    let (tx, rx) = std::sync::mpsc::channel();
    for _ in 0..4 {
        let clock = Arc::clone(&clock);
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ =
                tx.send(clock.park_until(clock.stamp(), Instant::now() + Duration::from_secs(60)));
        });
    }
    drop(tx);
    std::thread::sleep(Duration::from_millis(100));

    clock.wake();

    for _ in 0..4 {
        assert!(
            !rx.recv_timeout(crate::mux::test_wait::CEILING)
                .expect("every parked worker returned"),
            "a wake ended each park"
        );
    }
}
