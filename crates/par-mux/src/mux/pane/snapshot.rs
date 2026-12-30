//! Pane snapshots and working directory selection for persistence and respawn.

use super::MuxPane;
use par_term_emu_core::terminal::replay_snapshot::TerminalSnapshot;
use par_term_emu_core::terminal::Terminal;
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;

/// The validity key of a cached snapshot: the pane's PTY generation (bumped
/// on every processed read) plus the terminal size. The size rides along
/// because a resize re-fits the grid without producing PTY output, so the
/// generation alone would keep serving a stale-geometry snapshot.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SnapshotCacheKey {
    generation: u64,
    cols: usize,
    rows: usize,
}

pub(super) struct SnapshotCacheEntry {
    key: SnapshotCacheKey,
    snapshot: TerminalSnapshot,
}

/// Everything [`MuxPane::persisted_snapshot`] needs, without the pane —
/// collected under the tree lock in cheap field reads (ARC-032), so the
/// expensive half (the grid walk on a cache miss, the cwd syscalls) can
/// run after the lock drops, from [`snapshot_from_parts`]. `Clone` shares
/// the terminal handle, so a cloned capture defers its snapshot to the
/// same live terminal (PM-014's write-time materialization).
#[derive(Clone)]
pub(crate) struct PaneSnapshotParts {
    terminal: Arc<RwLock<Terminal>>,
    instance: u64,
    generation: u64,
    cache: Arc<Mutex<Option<SnapshotCacheEntry>>>,
    child_pid: Option<u32>,
    /// The cwd the pane was spawned in (the persistence floor) — a cheap
    /// field read under the tree lock, unlike the child-cwd syscall.
    spawn_cwd: Option<std::path::PathBuf>,
    /// Failure-injection seam: the bounded capture reports a reserve error
    /// for this pane.
    #[cfg(test)]
    pub(crate) inject_reserve_failure: bool,
}

impl std::fmt::Debug for PaneSnapshotParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never the terminal itself: a debug print must not walk a grid.
        f.debug_struct("PaneSnapshotParts")
            .field("generation", &self.generation)
            .field("child_pid", &self.child_pid)
            .field("spawn_cwd", &self.spawn_cwd)
            .finish_non_exhaustive()
    }
}

impl PaneSnapshotParts {
    /// [`MuxPane::persistence_cwd`]'s logic over collected parts (ARC-032):
    /// the terminal's OSC 7 reported cwd first, then the child's live cwd
    /// via syscall — both off the tree lock.
    pub(crate) fn cwd(&self) -> Option<std::path::PathBuf> {
        if let Some(reported) = self.terminal.read().current_directory() {
            return Some(std::path::PathBuf::from(reported));
        }
        if let Some(live) = self.child_pid.and_then(crate::mux::dir_check::live_cwd) {
            return Some(live);
        }
        // The floor: neither the shell's OSC 7 nor the child's live cwd
        // answered (an agent TUI that never reports, a churn-killed or
        // load-stalled child) — the directory the pane was spawned in is
        // what a restore should re-land (card 01a17f7511).
        self.spawn_cwd.clone()
    }

    /// The OSC 7 hostname that came with [`Self::cwd`], only when that cwd
    /// is the OSC 7 report. A cwd read from the child's kernel state has no
    /// OSC 7 host, so this is `None` then. Persisted beside the cwd so a
    /// restored dead pane still knows a remote report is remote (SEC-128).
    pub(crate) fn cwd_host(&self) -> Option<String> {
        let term = self.terminal.read();
        term.current_directory()?;
        term.shell_integration().hostname().map(str::to_string)
    }

    /// The directory and OSC 7 host a save records. A live pane restarts a
    /// local process, so a path another host reported is not its directory
    /// (SEC-128): the child's own is saved, with no host. A dead pane keeps
    /// the report as it is.
    pub(crate) fn saved_cwd(&self, dead: bool) -> (Option<std::path::PathBuf>, Option<String>) {
        let host = self.cwd_host();
        if dead || par_term_emu_core::shell_integration::osc7_host_is_local(host.as_deref()) {
            return (self.cwd(), host);
        }
        let live = self.child_pid.and_then(crate::mux::dir_check::live_cwd);
        (live.or_else(|| self.spawn_cwd.clone()), None)
    }

    /// The host-probe target (SEC-115): only the child's kernel-reported
    /// cwd — pane output must never choose the directory the daemon runs
    /// git in, and OSC 7 is program output. `None` (no child, reaped pid,
    /// platform without a pid→cwd path) skips the pane entirely: absent
    /// telemetry beats probing a directory output picked.
    pub(crate) fn probe_cwd(&self) -> Option<std::path::PathBuf> {
        self.child_pid.and_then(crate::mux::dir_check::live_cwd)
    }

    /// The number of the pane these parts came from.
    pub(crate) fn instance(&self) -> u64 {
        self.instance
    }

    /// The snapshot cache's validity key — `(generation, cols, rows)`.
    /// With [`Self::instance`] it is the identity the persistence layer's
    /// grid revision reuses (`persist::grid_store`): while both hold, the
    /// pane's captured snapshot is byte-identical, so its grid file need not
    /// be rewritten.
    pub(crate) fn snapshot_key(&self) -> (u64, usize, usize) {
        let (cols, rows) = self.terminal.read().size();
        (self.generation, cols, rows)
    }
}

/// [`MuxPane::persisted_snapshot`]'s logic over collected parts: serve the
/// cached capture while the terminal has not changed, else walk the grid
/// and cache the result. Holds no tree lock, only the pane's own cache
/// slot and terminal read lock.
pub(crate) fn snapshot_from_parts(parts: &PaneSnapshotParts) -> TerminalSnapshot {
    let PaneSnapshotParts {
        terminal,
        generation,
        cache,
        ..
    } = parts;
    let (cols, rows) = terminal.read().size();
    let key = SnapshotCacheKey {
        generation: *generation,
        cols,
        rows,
    };
    let mut cache = cache.lock();
    if let Some(entry) = cache.as_ref() {
        if entry.key == key {
            return entry.snapshot.clone();
        }
    }
    let snapshot = terminal.read().capture_snapshot();
    *cache = Some(SnapshotCacheEntry {
        key,
        snapshot: snapshot.clone(),
    });
    snapshot
}

/// [`snapshot_from_parts`] for persistence: each grid's scrollback is
/// bounded to the newest `max_scrollback_cells` cells while it is copied
/// out of the terminal, so the full history is never flattened. It bypasses
/// the snapshot cache on purpose: a hit or a store there is an infallible
/// clone of the same bounded payload, which would defeat the fallible
/// reservation, and a hit costs one such clone anyway, no cheaper than the
/// bounded copy itself. A capture that cannot reserve its bounded buffers
/// is an error, never a truncated snapshot.
pub(crate) fn capped_snapshot_from_parts(
    parts: &PaneSnapshotParts,
    max_scrollback_cells: usize,
) -> Result<TerminalSnapshot, std::collections::TryReserveError> {
    #[cfg(test)]
    if parts.inject_reserve_failure {
        return Err(reserve_overflow_error());
    }
    parts
        .terminal
        .read()
        .try_capture_snapshot_capped(max_scrollback_cells)
}

/// A real [`std::collections::TryReserveError`] (capacity overflow), built
/// without allocating, for the failure-injection seam.
#[cfg(test)]
fn reserve_overflow_error() -> std::collections::TryReserveError {
    Vec::<u64>::new()
        .try_reserve_exact(usize::MAX)
        .expect_err("a usize::MAX reservation overflows")
}

impl MuxPane {
    /// The pane's logical cwd, whatever host reported it (a save uses
    /// `PaneSnapshotParts::saved_cwd`): the shell's OSC 7
    /// report first (the pane's logical cwd, kept current by every
    /// prompt), the child process's live cwd second (a shell without
    /// integration hooks). `None` when neither source yields a path.
    pub fn persistence_cwd(&self) -> Option<std::path::PathBuf> {
        if let Some(reported) = self.terminal().read().current_directory() {
            return Some(std::path::PathBuf::from(reported));
        }
        self.session.child_pid().and_then(process_cwd)
    }

    /// The default cwd `respawn-pane` restarts this pane in (SEC-128).
    /// OSC 7 is program output, including a remote host's over SSH, so it
    /// is used only when it names this machine and the directory exists
    /// here. Otherwise the live child's kernel-reported cwd (the `-k` case),
    /// which is `None` once the child is reaped (SEC-125). This stats the
    /// directories, so do not call it with the tree lock held.
    pub fn respawn_cwd(&self) -> Option<std::path::PathBuf> {
        self.cwd_candidates().into_iter().find(|dir| dir.is_dir())
    }

    /// The directories [`Self::respawn_cwd`] chooses from, best first: the
    /// local OSC 7 report, then the child's kernel cwd. Nothing here asks
    /// the file system about a directory, so it is safe under the tree lock;
    /// check them off it with [`crate::mux::dir_check`].
    pub(crate) fn cwd_candidates(&self) -> Vec<std::path::PathBuf> {
        let reported = {
            let term = self.terminal();
            let term = term.read();
            term.current_directory()
                .filter(|_| {
                    par_term_emu_core::shell_integration::osc7_host_is_local(
                        term.shell_integration().hostname(),
                    )
                })
                .map(std::path::PathBuf::from)
        };
        reported
            .into_iter()
            .chain(self.session.child_pid().and_then(process_cwd))
            .collect()
    }

    /// The pane's persistence snapshot, reusing the cached capture while the
    /// terminal has not changed since it was taken.
    ///
    /// Saves capture every pane on every structural command, but a pane only
    /// changes through PTY output (which bumps the session's update
    /// generation) or a resize (which changes the size) — so an idle pane
    /// costs one `Vec<Cell>` clone instead of a full grid walk. Keyed on
    /// both, per `SnapshotCacheKey`.
    pub fn persisted_snapshot(&self) -> TerminalSnapshot {
        snapshot_from_parts(&self.snapshot_capture_parts())
    }

    /// The collect-under-lock half of [`Self::persisted_snapshot`]
    /// (ARC-032): terminal handle, PTY generation, and the shared cache
    /// slot, all cheap field reads safe to take while the tree lock is
    /// held.
    pub(crate) fn snapshot_capture_parts(&self) -> PaneSnapshotParts {
        PaneSnapshotParts {
            terminal: self.session.terminal(),
            instance: self.instance,
            generation: self.session.update_generation(),
            cache: Arc::clone(&self.snapshot_cache),
            child_pid: self.session.child_pid(),
            spawn_cwd: self.spawn_cwd.clone(),
            #[cfg(test)]
            inject_reserve_failure: false,
        }
    }
}

/// The live working directory of process `pid`, for panes whose shell never
/// reported OSC 7. Best-effort by design: a reaped or reparented child, a
/// sandboxed reader, or an OS without a pid→cwd path all yield `None`, and
/// the caller falls back to the spawn-time default.
#[cfg(target_os = "linux")]
pub(crate) fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
pub(crate) fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    // proc_pidinfo writes a vnode path — the kernel-side equivalent of
    // Linux's /proc/<pid>/cwd symlink.
    // SAFETY: `proc_vnodepathinfo` is a plain C struct, so all-zero is a valid
    // value. proc_pidinfo gets a pointer to that live local plus its exact
    // size, so the kernel writes only inside it. The final slice reinterprets
    // `c_char` as `u8` (same size and alignment) over `bytes[..end]`, where
    // `end` is a NUL index found inside `bytes`, which borrows `info` for the
    // slice's whole lifetime.
    unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = libc::proc_pidinfo(
            pid as libc::pid_t,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            &mut info as *mut _ as *mut libc::c_void,
            std::mem::size_of::<libc::proc_vnodepathinfo>() as libc::c_int,
        );
        if size <= 0 {
            return None;
        }
        // libc models the flat `[c_char; MAXPATHLEN]` as `[[c_char; 32]; 32]`
        // for old-rustc compatibility; flatten before scanning for the NUL.
        let bytes = info.pvi_cdir.vip_path.as_flattened();
        let end = bytes.iter().position(|&b| b == 0)?;
        let raw = std::slice::from_raw_parts(bytes.as_ptr() as *const u8, end);
        std::str::from_utf8(raw).ok().map(std::path::PathBuf::from)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process_cwd(_pid: u32) -> Option<std::path::PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::ids::PaneId;
    use crate::mux::pane::{PaneFactory, ShellPaneFactory, SpawnContext};

    /// Parts over a bare terminal (no child process) holding `lines`
    /// scrollback lines at 10 columns.
    fn parts_with_scrollback(lines: usize) -> PaneSnapshotParts {
        let mut term = Terminal::with_scrollback(10, 3, lines + 10);
        for i in 0..lines {
            term.process(format!("L{i:03}\r\n").as_bytes());
        }
        PaneSnapshotParts {
            terminal: Arc::new(RwLock::new(term)),
            instance: 0,
            generation: 1,
            cache: Arc::new(Mutex::new(None)),
            child_pid: None,
            spawn_cwd: None,
            inject_reserve_failure: false,
        }
    }

    /// The persistence capture bounds the copy at the source: the flattened
    /// payload never exceeds the cap (capacity, not just length), keeps the
    /// newest lines, and leaves the live terminal's history untouched.
    #[test]
    fn capped_capture_bounds_the_scrollback_allocation() {
        let parts = parts_with_scrollback(40);
        let live_lines = parts
            .terminal
            .read()
            .capture_snapshot()
            .grid
            .scrollback_lines;
        assert!(live_lines >= 30, "fixture scrolled {live_lines} lines");

        let cap_cells = 50; // 5 lines at 10 columns
        let snap = capped_snapshot_from_parts(&parts, cap_cells).expect("small reserve succeeds");
        for grid in [&snap.grid, &snap.alt_grid] {
            assert!(grid.scrollback_cells.capacity() <= cap_cells);
            assert_eq!(grid.scrollback_cells.len(), grid.scrollback_lines * 10);
            assert!(grid.scrollback_lines <= 5);
        }
        assert_eq!(snap.grid.scrollback_lines, 5);
        assert_eq!(
            snap.grid.total_lines_scrolled, live_lines,
            "absolute frame is kept"
        );
        let text: String = snap.grid.scrollback_cells.iter().map(|c| c.c()).collect();
        assert!(text.contains(&format!("L{:03}", live_lines - 1)));
        assert!(!text.contains("L000"), "the oldest lines are not copied");
        // Runtime scrollback is intact.
        assert_eq!(
            parts
                .terminal
                .read()
                .capture_snapshot()
                .grid
                .scrollback_lines,
            live_lines
        );
    }

    /// The persistence capture never touches the pane's snapshot cache, so
    /// it neither stores an infallible clone of the bounded payload nor
    /// serves a full capture, and a cached full capture never leaks into it.
    #[test]
    fn capped_capture_bypasses_the_snapshot_cache() {
        let parts = parts_with_scrollback(40);
        let capped = capped_snapshot_from_parts(&parts, 50).unwrap();
        assert!(
            parts.cache.lock().is_none(),
            "the capped path stores nothing in the cache"
        );
        let full = snapshot_from_parts(&parts);
        assert!(parts.cache.lock().is_some());
        assert!(full.grid.scrollback_lines > capped.grid.scrollback_lines);
        let capped_again = capped_snapshot_from_parts(&parts, 50).unwrap();
        assert_eq!(
            capped_again.grid.scrollback_lines, capped.grid.scrollback_lines,
            "a cached full capture is not served to the capped path"
        );
    }

    /// The injected reserve failure surfaces as an error, never a snapshot.
    #[test]
    fn capped_capture_reports_an_injected_reserve_failure() {
        let mut parts = parts_with_scrollback(4);
        parts.inject_reserve_failure = true;
        assert!(capped_snapshot_from_parts(&parts, 50).is_err());
    }

    /// The persistence cwd's floor (card 01a17f7511): with no OSC 7 on
    /// the terminal and no live child to ask — the agent-TUI and
    /// churn-killed-child shapes — the cwd the pane was spawned in is
    /// what a capture persists.
    #[test]
    fn persistence_cwd_falls_back_to_the_spawn_cwd() {
        let factory = ShellPaneFactory::default();
        let cwd = std::env::temp_dir();
        let context = SpawnContext {
            cwd: Some(cwd.as_path()),
            ..Default::default()
        };
        let pane = factory
            .create_pane(PaneId(0), 80, 24, None, &context)
            .expect("shell pane spawns");
        assert_eq!(pane.spawn_cwd.as_deref(), Some(cwd.as_path()));
        // The floor rides the collected parts (the capture's input) and
        // answers when the higher-precedence sources are silent: no OSC 7
        // has landed on the fresh terminal and the child's live cwd
        // (resolvable here) is bypassed only when it cannot be — simulated
        // with child_pid None, the churn-killed-child shape.
        let parts = PaneSnapshotParts {
            terminal: pane.session.terminal(),
            instance: 0,
            generation: 0,
            cache: Arc::new(Mutex::new(None)),
            child_pid: None,
            spawn_cwd: pane.spawn_cwd.clone(),
            inject_reserve_failure: false,
        };
        assert_eq!(parts.cwd(), Some(cwd));
    }
}
