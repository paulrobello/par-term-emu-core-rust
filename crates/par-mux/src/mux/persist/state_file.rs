//! Where a daemon's state file lives (D3.4) and the daemon's exclusive
//! claim on it.

use std::fs;
use std::path::{Path, PathBuf};

/// `create_dir_all` whose new directories are owner-only (0700 on Unix)
/// whatever the caller's umask: the state tree holds pane content, and a
/// daemon started under `umask 000` otherwise made it world-writable. An
/// existing directory keeps its mode (it may be a path the user chose). On
/// Windows the directories inherit the user-profile ACL, as the state file
/// already does.
pub fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// Tighten an existing application state root without chmodding its parent
/// or following a symlink at the managed directory itself.
#[cfg(unix)]
fn restrict_state_root(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid takes no arguments and has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "state directory {} is not owned by the daemon user",
                path.display()
            ),
        ));
    }
    let mode = meta.mode() & 0o7777;
    if mode & !0o700 != 0 {
        dir.set_permissions(fs::Permissions::from_mode(mode & 0o700))?;
    }
    Ok(())
}

/// The state file for a server listening on `socket_path` (D3.4):
/// `<state_dir>/par-mux/<socket-stem>.state.json`. The socket itself lives
/// in the ephemeral temp dir by design; state must not — pane content is as
/// private as the terminal it came from.
pub fn state_file_path(socket_path: &Path) -> PathBuf {
    state_file_in(&platform_state_dir(), socket_path)
}

/// The platform state dir, falling back to the data dir on platforms
/// without a distinct one (D3.4: macOS has no XDG state dir, so state lives
/// under `~/Library/Application Support` there).
pub fn platform_state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
}

/// The pure half of [`state_file_path`]: a socket at
/// `<any>/par-mux-<stem>.sock` maps to `<base>/par-mux/<stem>.state.json`,
/// so two servers on different sockets never share state. `base` is exposed
/// (ARC-017) so `par-mux --state-dir <dir>` can override
/// `platform_state_dir` without duplicating this join logic.
pub fn state_file_in(base: &Path, socket_path: &Path) -> PathBuf {
    let stem = socket_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("default");
    base.join("par-mux").join(format!("{stem}.state.json"))
}

/// The daemon's exclusive claim on a state file: an advisory `flock` on
/// `<state>.lock`, held for the daemon's whole lifetime. A second daemon
/// resolving to the same state path fails here instead of racing the
/// first daemon's saves — the 2026-10-27 crash loop: two live daemons'
/// fixed-`<target>.tmp` saves interleaved, corrupted the 161 MB state at
/// byte ~107 MB, and the quarantine/restart churn dropped every attached
/// client. The claim survives the `--restart` fork: the child inherits
/// the open file description, and a `flock` lives as long as any fd to
/// that description does. Windows takes an exclusive `LockFileEx` byte-range
/// lock on the same `<state>.lock` file (SEC-005), held for the daemon's
/// lifetime and released with the handle; the locked byte sits far past the
/// pid line so another daemon can still read the holder's pid. Windows
/// `--restart` serves in-process, so there is no cross-fork inheritance to
/// preserve.
#[derive(Debug)]
pub struct StateLock {
    /// Keeps the `flock` alive; dropping it releases the claim.
    _file: Option<fs::File>,
    /// The claimed state file, listed in [`HELD_STATE_LOCKS`] while held.
    path: PathBuf,
}

/// State files this process holds the lock of. A second `flock` attempt
/// cannot tell our own claim from another daemon's, so it is recorded.
static HELD_STATE_LOCKS: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// Whether this process holds `state_path`'s lock, which makes it the only
/// daemon writing that state and its sidecar stores.
pub(super) fn holds_state_lock(state_path: &Path) -> bool {
    HELD_STATE_LOCKS
        .lock()
        .iter()
        .any(|path| path == state_path)
}

impl Drop for StateLock {
    fn drop(&mut self) {
        let mut held = HELD_STATE_LOCKS.lock();
        if let Some(index) = held.iter().position(|path| *path == self.path) {
            held.swap_remove(index);
        }
    }
}

impl StateLock {
    fn claimed(file: fs::File, state_path: &Path) -> Self {
        HELD_STATE_LOCKS.lock().push(state_path.to_path_buf());
        Self {
            _file: Some(file),
            path: state_path.to_path_buf(),
        }
    }

    /// Name the current process as the holder. A lock taken before a fork
    /// names the parent until the serving child calls this.
    pub fn record_current_pid(&mut self) -> std::io::Result<()> {
        use std::io::{Seek, Write};
        if let Some(file) = self._file.as_mut() {
            file.rewind()?;
            file.set_len(0)?;
            writeln!(file, "{}", std::process::id())?;
        }
        Ok(())
    }
}

/// The lock file's first line names its holder's pid, so a refusal can
/// point the operator at the process to stop.
#[cfg(any(unix, windows))]
fn lock_holder_pid(lock_path: &Path) -> Option<u32> {
    let bytes = super::read::read_state_bytes(lock_path).ok()?;
    String::from_utf8_lossy(&bytes)
        .lines()
        .next()?
        .trim()
        .parse()
        .ok()
}

/// Claim `state_path` for this daemon, refusing while another live daemon
/// holds it. The retry window absorbs the `--stop`/`--restart` handoff,
/// where the previous daemon is mid-exit and releases within a beat; a
/// holder that outlasts it is refused by pid so the operator can act.
pub fn acquire_state_lock(state_path: &Path) -> std::io::Result<StateLock> {
    acquire_state_lock_inner(state_path, true)
}

/// [`acquire_state_lock`] without its retry window. On Unix,
/// `ErrorKind::WouldBlock` names a state another process holds right now.
pub fn try_acquire_state_lock(state_path: &Path) -> std::io::Result<StateLock> {
    acquire_state_lock_inner(state_path, false)
}

/// The refusal for a state another daemon holds, naming its holder.
pub fn state_lock_refusal(state_path: &Path) -> std::io::Error {
    let mut os = state_path.as_os_str().to_os_string();
    os.push(".lock");
    let holder = lock_holder_pid(Path::new(&os))
        .map(|pid| pid.to_string())
        .unwrap_or_else(|| "an unknown process".to_string());
    std::io::Error::other(format!(
        "state {} is already served by another daemon (pid {holder}); \
         stop that daemon first (`par-mux --stop`) — two daemons on \
         one state file corrupt each other's saves",
        state_path.display()
    ))
}

fn acquire_state_lock_inner(state_path: &Path, wait: bool) -> std::io::Result<StateLock> {
    let mut os = state_path.as_os_str().to_os_string();
    os.push(".lock");
    let lock_path = PathBuf::from(os);
    // The claim runs before the first save, so the state dir may not
    // exist yet (a fresh --state-dir); the daemon owns its state base
    // and creates it as write_job would.
    if let Some(parent) = lock_path.parent() {
        create_private_dir_all(parent)?;
        #[cfg(unix)]
        if parent.file_name() == Some(std::ffi::OsStr::new("par-mux")) {
            restrict_state_root(parent)?;
        }
    }
    let mut options = fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&lock_path)?;
    let mut held = try_lock_exclusive(&file);
    if !wait {
        held?;
        return Ok(StateLock::claimed(file, state_path));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while held.is_err() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
        held = try_lock_exclusive(&file);
    }
    if held.is_err() {
        return Err(state_lock_refusal(state_path));
    }
    let mut lock = StateLock::claimed(file, state_path);
    // The pid only names the holder in a refusal; a full disk must not fail
    // the claim over it.
    if let Err(err) = lock.record_current_pid() {
        log::warn!("par-mux: could not record the daemon's pid: {err}");
    }
    Ok(lock)
}

/// Non-blocking exclusive advisory lock on the whole file (`flock`).
#[cfg(unix)]
fn try_lock_exclusive(file: &fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Non-blocking exclusive `LockFileEx` on one byte far beyond the pid line.
/// Windows byte-range locks are mandatory for other handles, so the locked
/// range must not overlap the bytes a refused daemon reads to name the holder.
#[cfg(windows)]
fn try_lock_exclusive(file: &fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    // SAFETY: an all-zero OVERLAPPED is its documented initial state; the
    // handle is owned by `file`, which outlives the call.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.Anonymous.Anonymous.Offset = 0;
    overlapped.Anonymous.Anonymous.OffsetHigh = 0x7FFF_0000;
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle() as _,
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Remove temp files a killed save left in one of `target`'s sidecar stores.
/// Only under the state lock, only regular files (never through a symlink,
/// the store directory included) whose names `is_ours` recognizes.
pub(super) fn remove_leftover_temps(target: &Path, store: &Path, is_ours: fn(&str) -> bool) {
    if !holds_state_lock(target) || !fs::symlink_metadata(store).is_ok_and(|meta| meta.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(store) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_str().is_some_and(is_ours)
            && entry.file_type().is_ok_and(|kind| kind.is_file());
        if !ours {
            continue;
        }
        if let Err(err) = fs::remove_file(entry.path()) {
            log::warn!(
                "par-mux: leftover temp file {} could not be removed: {err}",
                entry.path().display()
            );
        }
    }
}
