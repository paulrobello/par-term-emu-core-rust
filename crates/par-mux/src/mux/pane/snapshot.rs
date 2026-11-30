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
/// run after the lock drops, from [`snapshot_from_parts`].
pub(crate) struct PaneSnapshotParts {
    terminal: Arc<RwLock<Terminal>>,
    generation: u64,
    cache: Arc<Mutex<Option<SnapshotCacheEntry>>>,
    child_pid: Option<u32>,
    /// The cwd the pane was spawned in (the persistence floor) — a cheap
    /// field read under the tree lock, unlike the child-cwd syscall.
    spawn_cwd: Option<std::path::PathBuf>,
}

impl PaneSnapshotParts {
    /// [`MuxPane::persistence_cwd`]'s logic over collected parts (ARC-032):
    /// the terminal's OSC 7 reported cwd first, then the child's live cwd
    /// via syscall — both off the tree lock.
    pub(crate) fn cwd(&self) -> Option<std::path::PathBuf> {
        if let Some(reported) = self.terminal.read().current_directory() {
            return Some(std::path::PathBuf::from(reported));
        }
        if let Some(live) = self.child_pid.and_then(process_cwd) {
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

    /// The host-probe target (SEC-115): only the child's kernel-reported
    /// cwd — pane output must never choose the directory the daemon runs
    /// git in, and OSC 7 is program output. `None` (no child, reaped pid,
    /// platform without a pid→cwd path) skips the pane entirely: absent
    /// telemetry beats probing a directory output picked. Contrast
    /// [`Self::cwd`], which keeps the OSC 7 preference where trust is not
    /// load-bearing (persistence and session restore).
    pub(crate) fn probe_cwd(&self) -> Option<std::path::PathBuf> {
        self.child_pid.and_then(process_cwd)
    }

    /// The snapshot cache's validity key — `(generation, cols, rows)`.
    /// This is the identity the persistence layer's grid revision reuses
    /// (`persist::grid_store`): while the key holds, the pane's captured
    /// snapshot is byte-identical, so its grid file need not be rewritten.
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
        child_pid: _,
        spawn_cwd: _,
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

impl MuxPane {
    /// The cwd persistence should capture for this pane: the shell's OSC 7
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
    /// which is `None` once the child is reaped (SEC-125). Unlike
    /// [`Self::persistence_cwd`], which keeps OSC 7 first for restore.
    pub fn respawn_cwd(&self) -> Option<std::path::PathBuf> {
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
        if let Some(dir) = reported.filter(|dir| dir.is_dir()) {
            return Some(dir);
        }
        self.session.child_pid().and_then(process_cwd)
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
            generation: self.session.update_generation(),
            cache: Arc::clone(&self.snapshot_cache),
            child_pid: self.session.child_pid(),
            spawn_cwd: self.spawn_cwd.clone(),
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
            generation: 0,
            cache: Arc::new(Mutex::new(None)),
            child_pid: None,
            spawn_cwd: pane.spawn_cwd.clone(),
        };
        assert_eq!(parts.cwd(), Some(cwd));
    }
}
