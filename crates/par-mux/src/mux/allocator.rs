//! The daemon's glibc allocator settings.
//!
//! glibc starts with a dynamic mmap threshold: the first time a block that
//! was allocated with `mmap` is freed, the threshold rises to that block's
//! size, so later blocks of that size come from the heap, and the heap is
//! not returned to the system. A daemon whose clients hold megabyte request
//! buffers kept about five times its baseline resident after they
//! disconnected. A fixed threshold keeps blocks from
//! [`FIXED_THRESHOLD_BYTES`] upward on `mmap`, which is returned on free.

/// Blocks at least this large are allocated with `mmap` and returned to the
/// system when freed.
pub const FIXED_THRESHOLD_BYTES: usize = 256 * 1024;

/// What [`tune_at_startup`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocatorTuning {
    /// Not a glibc process. Nothing was set.
    NotApplicable,
    /// The operator set one of the two `MALLOC_*` variables. Nothing was
    /// set.
    OperatorSet,
    /// The mmap and trim thresholds are fixed at [`FIXED_THRESHOLD_BYTES`].
    Applied,
    /// glibc refused a threshold. The allocator keeps its defaults.
    Refused,
}

impl AllocatorTuning {
    /// The line the daemon logs for this outcome, when it has one.
    pub fn log_line(self) -> Option<String> {
        match self {
            Self::NotApplicable => None,
            Self::OperatorSet => Some(
                "par-mux: allocator thresholds left to the operator \
                 (MALLOC_MMAP_THRESHOLD_ or MALLOC_TRIM_THRESHOLD_ is set)"
                    .to_string(),
            ),
            Self::Applied => Some(format!(
                "par-mux: glibc allocator thresholds fixed at {} KiB (mmap and trim), \
                 so freed request buffers return to the system",
                FIXED_THRESHOLD_BYTES / 1024
            )),
            Self::Refused => Some(
                "par-mux: glibc refused the fixed allocator thresholds; \
                 keeping its defaults"
                    .to_string(),
            ),
        }
    }

    /// Whether the outcome is a problem the operator should hear about.
    pub fn is_warning(self) -> bool {
        self == Self::Refused
    }
}

/// Whether the daemon may fix the thresholds: only when the operator set
/// neither `MALLOC_MMAP_THRESHOLD_` nor `MALLOC_TRIM_THRESHOLD_`.
pub fn daemon_fixes_thresholds(operator_set_mmap: bool, operator_set_trim: bool) -> bool {
    !(operator_set_mmap || operator_set_trim)
}

/// Fix the allocator thresholds of the calling process when it is a glibc
/// process and the operator left them alone. Call it once, at daemon start,
/// before any thread exists.
pub fn tune_at_startup() -> AllocatorTuning {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let mmap = std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_some();
        let trim = std::env::var_os("MALLOC_TRIM_THRESHOLD_").is_some();
        if !daemon_fixes_thresholds(mmap, trim) {
            return AllocatorTuning::OperatorSet;
        }
        apply(FIXED_THRESHOLD_BYTES)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        AllocatorTuning::NotApplicable
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn apply(threshold: usize) -> AllocatorTuning {
    let Ok(threshold) = i32::try_from(threshold) else {
        return AllocatorTuning::Refused;
    };
    // SAFETY: mallopt changes only this process's allocator parameters.
    let applied = unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, threshold) == 1
            && libc::mallopt(libc::M_TRIM_THRESHOLD, threshold) == 1
    };
    if applied {
        AllocatorTuning::Applied
    } else {
        AllocatorTuning::Refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_are_fixed_only_when_the_operator_set_neither() {
        assert!(daemon_fixes_thresholds(false, false));
        assert!(!daemon_fixes_thresholds(true, false));
        assert!(!daemon_fixes_thresholds(false, true));
        assert!(!daemon_fixes_thresholds(true, true));
    }

    #[test]
    fn only_a_refusal_is_a_warning_and_it_is_always_logged() {
        assert_eq!(AllocatorTuning::NotApplicable.log_line(), None);
        assert!(!AllocatorTuning::NotApplicable.is_warning());
        for tuning in [
            AllocatorTuning::OperatorSet,
            AllocatorTuning::Applied,
            AllocatorTuning::Refused,
        ] {
            let line = tuning.log_line().expect("a logged outcome");
            assert!(line.starts_with("par-mux: "), "{line}");
            assert_eq!(tuning.is_warning(), tuning == AllocatorTuning::Refused);
        }
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn glibc_accepts_the_fixed_threshold_and_refuses_an_impossible_one() {
        assert_eq!(apply(FIXED_THRESHOLD_BYTES), AllocatorTuning::Applied);
        assert_eq!(apply(usize::MAX), AllocatorTuning::Refused);
    }
}
