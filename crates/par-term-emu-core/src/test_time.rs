//! Time limits shared by the crate's tests, which have to hold on a loaded host.

use std::time::Duration;

/// How long a test waits for something that must happen. It only catches a
/// hang, so it is far above anything a busy host adds.
pub(crate) const TEST_DEADLINE: Duration = Duration::from_secs(90);

/// Assert that the fastest `full` run stays under `limit` times the fastest
/// `base` run. The two are sampled in turn, and again after a miss: load on
/// the host disturbs some samples, a real slowdown is in all of them.
pub(crate) fn assert_within(limit: u32, base: impl Fn() -> Duration, full: impl Fn() -> Duration) {
    let (mut fastest_base, mut fastest_full) = (Duration::MAX, Duration::MAX);
    for sample in 1..=30 {
        fastest_base = fastest_base.min(base());
        fastest_full = fastest_full.min(full());
        if sample >= 3 && fastest_full < fastest_base * limit {
            println!("{fastest_full:?} against {fastest_base:?}, limit {limit}x");
            return;
        }
    }
    panic!("{fastest_full:?} against {fastest_base:?}, limit {limit}x");
}
