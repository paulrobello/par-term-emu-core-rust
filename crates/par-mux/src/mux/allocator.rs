//! The daemon's glibc allocator settings.
//!
//! glibc starts with a dynamic mmap threshold: the first time a block that
//! was allocated with `mmap` is freed, the threshold rises to that block's
//! size, so later blocks of that size come from the heap, and the heap is
//! not returned to the system. It also gives threads separate malloc arenas,
//! and memory freed in one arena cannot be used by another. A daemon whose
//! clients hold megabyte request buffers kept four to seven times its
//! baseline resident after they disconnected. A fixed threshold keeps blocks
//! from [`FIXED_THRESHOLD_BYTES`] upward on `mmap`, which is returned on
//! free, and an arena cap of [`ARENA_CAP`] keeps freed memory from being
//! spread over one heap per thread.

/// Blocks at least this large are allocated with `mmap` and returned to the
/// system when freed.
pub const FIXED_THRESHOLD_BYTES: usize = 256 * 1024;

/// The number of malloc arenas the daemon allows. The daemon's threads wait
/// on PTYs and sockets and allocate little, so few arenas cost no throughput
/// (measured 2026-12-11 on 4 vCPU: one pane pushing 310 MB, and eight panes
/// with eight observers) and each one holds memory the others cannot reuse.
pub const ARENA_CAP: usize = 2;

/// Whether the operator set the mmap threshold. glibc reads the spelling
/// with the trailing underscore and still accepts the older one without it.
pub fn operator_set_mmap() -> bool {
    std::env::var_os("MALLOC_MMAP_THRESHOLD_").is_some()
        || std::env::var_os("MALLOC_MMAP_THRESHOLD").is_some()
}

/// Whether the operator set the trim threshold, in either spelling.
pub fn operator_set_trim() -> bool {
    std::env::var_os("MALLOC_TRIM_THRESHOLD_").is_some()
        || std::env::var_os("MALLOC_TRIM_THRESHOLD").is_some()
}

/// Whether the operator set the arena count, in either spelling.
pub fn operator_set_arena() -> bool {
    std::env::var_os("MALLOC_ARENA_MAX_").is_some()
        || std::env::var_os("MALLOC_ARENA_MAX").is_some()
}

/// What happened to one allocator setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// Not a glibc process. Nothing was set.
    NotApplicable,
    /// The operator set the variable for this setting. Nothing was set.
    OperatorSet,
    /// The daemon applied its value.
    Applied,
    /// glibc refused the value. The allocator keeps its default.
    Refused,
}

/// What [`tune_at_startup`] did, per setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocatorTuning {
    /// The mmap and trim thresholds.
    pub thresholds: Setting,
    /// The arena count.
    pub arenas: Setting,
}

impl AllocatorTuning {
    /// One line for each setting that has something to log, with whether it
    /// is a warning.
    pub fn log_lines(self) -> Vec<(bool, String)> {
        let thresholds = match self.thresholds {
            Setting::NotApplicable => None,
            Setting::OperatorSet => Some((
                false,
                "par-mux: allocator thresholds left to the operator \
                 (a MALLOC_MMAP_THRESHOLD or MALLOC_TRIM_THRESHOLD variable is set)"
                    .to_string(),
            )),
            Setting::Applied => Some((
                false,
                format!(
                    "par-mux: glibc allocator thresholds fixed at {} KiB (mmap and trim), \
                     so freed request buffers return to the system",
                    FIXED_THRESHOLD_BYTES / 1024
                ),
            )),
            Setting::Refused => Some((
                true,
                "par-mux: glibc refused the fixed allocator thresholds; \
                 keeping its defaults"
                    .to_string(),
            )),
        };
        let arenas = match self.arenas {
            Setting::NotApplicable => None,
            Setting::OperatorSet => Some((
                false,
                "par-mux: arena cap left to the operator \
                 (a MALLOC_ARENA_MAX variable is set)"
                    .to_string(),
            )),
            Setting::Applied => Some((
                false,
                format!(
                    "par-mux: glibc allocator arenas capped at {ARENA_CAP}, \
                     so freed memory is not spread over one heap per thread"
                ),
            )),
            Setting::Refused => Some((
                true,
                "par-mux: glibc refused the arena cap; keeping its default".to_string(),
            )),
        };
        thresholds.into_iter().chain(arenas).collect()
    }
}

/// Whether the daemon may fix the thresholds: only when the operator set
/// neither of their variables.
pub fn daemon_fixes_thresholds(operator_set_mmap: bool, operator_set_trim: bool) -> bool {
    !(operator_set_mmap || operator_set_trim)
}

/// Whether the daemon may cap the arenas: only when the operator set their
/// variable.
pub fn daemon_caps_arenas(operator_set_arena: bool) -> bool {
    !operator_set_arena
}

/// Tune the allocator of the calling process when it is a glibc process,
/// once per setting the operator left alone. Call it once, at daemon start,
/// before any thread exists: an arena count only binds arenas created later.
pub fn tune_at_startup() -> AllocatorTuning {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let arenas = if daemon_caps_arenas(operator_set_arena()) {
            cap_arenas(ARENA_CAP)
        } else {
            Setting::OperatorSet
        };
        let thresholds = if daemon_fixes_thresholds(operator_set_mmap(), operator_set_trim()) {
            fix_thresholds(FIXED_THRESHOLD_BYTES)
        } else {
            Setting::OperatorSet
        };
        AllocatorTuning { thresholds, arenas }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        AllocatorTuning {
            thresholds: Setting::NotApplicable,
            arenas: Setting::NotApplicable,
        }
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn fix_thresholds(threshold: usize) -> Setting {
    let Ok(threshold) = i32::try_from(threshold) else {
        return Setting::Refused;
    };
    // SAFETY: mallopt changes only this process's allocator parameters.
    let applied = unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, threshold) == 1
            && libc::mallopt(libc::M_TRIM_THRESHOLD, threshold) == 1
    };
    if applied {
        Setting::Applied
    } else {
        Setting::Refused
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn cap_arenas(cap: usize) -> Setting {
    let Ok(cap) = i32::try_from(cap) else {
        return Setting::Refused;
    };
    // SAFETY: mallopt changes only this process's allocator parameters.
    if unsafe { libc::mallopt(libc::M_ARENA_MAX, cap) == 1 } {
        Setting::Applied
    } else {
        Setting::Refused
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
    fn arenas_are_capped_only_when_the_operator_left_them() {
        assert!(daemon_caps_arenas(false));
        assert!(!daemon_caps_arenas(true));
    }

    #[test]
    fn each_setting_logs_one_line_and_only_a_refusal_warns() {
        assert!(AllocatorTuning {
            thresholds: Setting::NotApplicable,
            arenas: Setting::NotApplicable,
        }
        .log_lines()
        .is_empty());
        for setting in [Setting::OperatorSet, Setting::Applied, Setting::Refused] {
            for tuning in [
                AllocatorTuning {
                    thresholds: setting,
                    arenas: Setting::NotApplicable,
                },
                AllocatorTuning {
                    thresholds: Setting::NotApplicable,
                    arenas: setting,
                },
            ] {
                let lines = tuning.log_lines();
                assert_eq!(lines.len(), 1, "{tuning:?}");
                let (warning, line) = &lines[0];
                assert!(line.starts_with("par-mux: "), "{line}");
                assert_eq!(*warning, setting == Setting::Refused, "{tuning:?}");
            }
        }
        let all = AllocatorTuning {
            thresholds: Setting::Applied,
            arenas: Setting::Refused,
        }
        .log_lines();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].0, all[1].0), (false, true));
        assert!(all[0].1.contains("256 KiB"), "{}", all[0].1);
        assert!(all[1].1.contains("arena cap"));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn glibc_accepts_the_values_and_refuses_an_impossible_one() {
        assert_eq!(fix_thresholds(FIXED_THRESHOLD_BYTES), Setting::Applied);
        assert_eq!(fix_thresholds(usize::MAX), Setting::Refused);
        assert_eq!(cap_arenas(ARENA_CAP), Setting::Applied);
        assert_eq!(cap_arenas(usize::MAX), Setting::Refused);
    }
}
