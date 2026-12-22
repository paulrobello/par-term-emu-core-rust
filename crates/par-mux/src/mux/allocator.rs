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
//! spread over one heap per thread. Closed panes leave free pages inside
//! those arenas that glibc keeps until asked, which [`TrimSchedule`] hands
//! back.

/// Blocks at least this large are allocated with `mmap` and returned to the
/// system when freed.
pub const FIXED_THRESHOLD_BYTES: usize = 256 * 1024;

/// The number of malloc arenas the daemon allows. The daemon's threads wait
/// on PTYs and sockets and allocate little, so few arenas cost no throughput
/// (measured 2026-12-11 on 4 vCPU: one pane pushing 310 MB, and eight panes
/// with eight observers) and each one holds memory the others cannot reuse.
pub const ARENA_CAP: usize = 2;

use std::time::Duration;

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

/// The fewest panes that must have been open for closing half of them to be
/// worth a trim.
pub const TRIM_MINIMUM_PANES: usize = 8;

/// How long the daemon keeps trimming even if a trim releases nothing, so
/// memory that is still being freed is not left behind.
pub const TRIM_SHORTEST: Duration = Duration::from_secs(1);

/// How long the daemon keeps trimming at most, however much each trim
/// still releases.
pub const TRIM_LONGEST: Duration = Duration::from_secs(10);

/// A trim that releases less than this has nothing more to give.
pub const TRIM_MIN_RELEASE: usize = 256 * 1024;

/// Whether the panes have halved since the last trim.
pub fn panes_halved_since_trim(panes_now: usize, most_panes: usize) -> bool {
    most_panes >= TRIM_MINIMUM_PANES && panes_now <= most_panes / 2
}

/// Whether another trim can still release anything.
pub fn trim_keeps_paying_off(released: usize) -> bool {
    released >= TRIM_MIN_RELEASE
}

/// When the daemon asks the allocator to hand back the free pages that
/// closed panes left behind.
///
/// Panes free their memory from their own threads, which can outlive the
/// tree by a moment, so one trim as soon as the count drops comes too
/// early. After 200 flooding panes were killed that left 765 MiB resident,
/// where a trim once they were gone left 17 MB (measured 2026-12-11). The
/// daemon therefore trims on every pass while that keeps releasing memory:
/// at least [`TRIM_SHORTEST`], at most [`TRIM_LONGEST`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TrimSchedule {
    most_panes: usize,
    started: Option<std::time::Instant>,
}

/// One pass on which to trim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrimPass {
    /// How many panes were open when they started closing.
    pub most_panes: usize,
    /// How many panes there are on this pass.
    pub panes: usize,
    /// The first pass of this schedule, the one that logs.
    pub first: bool,
}

impl TrimSchedule {
    /// Note how many panes are open, outside a reap pass. The count is
    /// judged when the reaper runs, and the reaper runs when panes exit
    /// and otherwise on its backstop, so a burst that opens and closes
    /// between two of those passes would leave the high-water mark where
    /// the last pass set it. Nine panes held for a second and then
    /// closed went uncounted once the backstop moved from 250 ms to 5 s.
    pub fn note_open_panes(&mut self, panes_now: usize) {
        if panes_now > self.most_panes {
            self.most_panes = panes_now;
        }
    }

    /// Note the pane count of this pass. Returns the pass to trim on, when
    /// this is one.
    pub fn note_panes(&mut self, panes_now: usize, now: std::time::Instant) -> Option<TrimPass> {
        let mut started = None;
        if panes_now > self.most_panes {
            self.most_panes = panes_now;
        } else if panes_halved_since_trim(panes_now, self.most_panes) {
            self.started = Some(now);
            started = Some(TrimPass {
                most_panes: std::mem::replace(&mut self.most_panes, panes_now),
                panes: panes_now,
                first: true,
            });
        }
        self.started.filter(|at| now < *at + TRIM_LONGEST).map(|_| {
            started.unwrap_or(TrimPass {
                most_panes: panes_now,
                panes: panes_now,
                first: false,
            })
        })
    }

    /// Note what the trim of this pass released. Once the shortest window
    /// has passed, a trim that released nothing ends the schedule.
    pub fn trimmed(&mut self, released: usize, now: std::time::Instant) {
        if let Some(started) = self.started {
            if now >= started + TRIM_SHORTEST && !trim_keeps_paying_off(released) {
                self.started = None;
            }
        }
    }

    /// Whether later passes still have trimming to do.
    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    /// End the schedule: this platform's allocator cannot trim.
    pub fn stop(&mut self) {
        self.started = None;
    }
}

/// Whether [`trim_memory`] does anything here.
pub const TRIM_SUPPORTED: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

/// Hand the free pages inside the allocator's arenas back to the system.
/// glibc returns memory at the top of a heap on its own and keeps the rest
/// until asked. Returns whether this call released anything, which says
/// nothing about the next one; other platforms have nothing to do.
pub fn trim_memory() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim only touches this process's allocator.
        unsafe { libc::malloc_trim(0) == 1 }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

/// How much memory the process has resident, where the kernel reports it.
pub fn resident_bytes() -> Option<usize> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: usize = statm.split_whitespace().nth(1)?.parse().ok()?;
        // SAFETY: sysconf(_SC_PAGESIZE) only reads a system constant.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        (page > 0).then(|| pages * page as usize)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        None
    }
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
    fn a_trim_needs_half_of_at_least_eight_panes_to_have_closed() {
        assert!(panes_halved_since_trim(0, 9));
        assert!(panes_halved_since_trim(4, 9));
        assert!(panes_halved_since_trim(4, 8));
        assert!(!panes_halved_since_trim(5, 9));
        assert!(!panes_halved_since_trim(0, 7));
        assert!(!panes_halved_since_trim(0, 0));
        assert!(!panes_halved_since_trim(10, 10));
    }

    /// A burst that opens and closes between two reap passes counts as
    /// having been open: the worker notes the count on its other passes,
    /// and the reaper judges what it noted. Without those notes the
    /// reaper's own count is the only one, and it reads zero.
    #[test]
    fn panes_opened_and_closed_between_two_reap_passes_still_count() {
        let t0 = std::time::Instant::now();
        let mut schedule = TrimSchedule::default();
        for open in 0..=9 {
            schedule.note_open_panes(open);
        }
        schedule.note_open_panes(0);
        assert_eq!(
            schedule.note_panes(0, t0),
            Some(TrimPass {
                most_panes: 9,
                panes: 0,
                first: true
            })
        );

        // Fewer than eight never trigger a trim, noted or not.
        let mut schedule = TrimSchedule::default();
        for open in 0..=7 {
            schedule.note_open_panes(open);
        }
        schedule.note_open_panes(0);
        assert_eq!(schedule.note_panes(0, t0), None);

        // The control: with no note between the passes the reaper sees a
        // tree that never held a pane.
        let mut schedule = TrimSchedule::default();
        assert_eq!(schedule.note_panes(0, t0), None);
    }

    #[test]
    fn a_schedule_starts_once_half_of_at_least_eight_panes_have_closed() {
        let t0 = std::time::Instant::now();
        let mut schedule = TrimSchedule::default();
        assert_eq!(schedule.note_panes(4, t0), None);
        assert_eq!(
            schedule.note_panes(0, t0 + Duration::from_millis(250)),
            None
        );
        assert_eq!(
            schedule.note_panes(9, t0 + Duration::from_millis(500)),
            None
        );
        assert_eq!(
            schedule.note_panes(0, t0 + Duration::from_millis(750)),
            Some(TrimPass {
                most_panes: 9,
                panes: 0,
                first: true
            })
        );
        assert_eq!(
            schedule.note_panes(0, t0 + Duration::from_secs(1)),
            Some(TrimPass {
                most_panes: 0,
                panes: 0,
                first: false
            })
        );
    }

    #[test]
    fn a_schedule_lasts_while_trims_release_and_never_past_the_cap() {
        let t0 = std::time::Instant::now();
        let millis = |ms: u64| t0 + Duration::from_millis(ms);

        // A trim that releases nothing does not end it before the shortest
        // window, and does after it.
        let mut schedule = TrimSchedule::default();
        schedule.note_panes(9, millis(0));
        assert!(schedule.note_panes(0, millis(250)).is_some());
        schedule.trimmed(TRIM_MIN_RELEASE, millis(300));
        assert!(schedule.note_panes(0, millis(500)).is_some());
        schedule.trimmed(TRIM_MIN_RELEASE - 1, millis(600));
        assert!(schedule.note_panes(0, millis(900)).is_some());
        schedule.trimmed(0, millis(1250));
        assert_eq!(schedule.note_panes(0, millis(1500)), None);

        // Trims that keep releasing never outlast the longest window.
        let mut schedule = TrimSchedule::default();
        schedule.note_panes(9, millis(0));
        assert!(schedule.note_panes(0, millis(250)).is_some());
        for ms in [500, 1500, 3000, 6000, 9000] {
            schedule.trimmed(usize::MAX, millis(ms));
            assert!(schedule.note_panes(0, millis(ms + 250)).is_some(), "{ms}");
        }
        schedule.trimmed(usize::MAX, millis(10_000));
        assert_eq!(schedule.note_panes(0, millis(10_500)), None);

        // A refused trim ends it.
        let mut schedule = TrimSchedule::default();
        schedule.note_panes(9, millis(0));
        assert!(schedule.note_panes(0, millis(250)).is_some());
        schedule.stop();
        assert_eq!(schedule.note_panes(0, millis(500)), None);
    }

    #[test]
    fn only_a_release_worth_a_page_or_two_keeps_the_schedule_going() {
        assert!(!trim_keeps_paying_off(0));
        assert!(!trim_keeps_paying_off(TRIM_MIN_RELEASE - 1));
        assert!(trim_keeps_paying_off(TRIM_MIN_RELEASE));
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn glibc_trims_on_request() {
        assert!(trim_memory());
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
