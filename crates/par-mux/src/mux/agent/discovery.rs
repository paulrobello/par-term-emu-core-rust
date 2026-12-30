//! Daemon discovery: a registry of running par-mux servers plus a probe
//! that separates the live ones from the stale entries.
//!
//! Each daemon writes one small pointer file under its state directory at
//! bind time — `<state-base>/servers/<socket-stem>.json` carrying the full
//! socket path, pid, start timestamp, and build stamp — and removes it on
//! the clean shutdown path (`--stop`/`kill-server`). A crash or SIGKILL
//! leaves the file behind; [`enumerate`] treats every entry as unproven,
//! probes each candidate socket with `version`, and prunes the entries
//! whose probe fails. Sockets without registry entries are picked up by a
//! scan of the named-default socket directory, so plain named daemons
//! (`par-mux work`) appear in the same list as explicitly-placed ones.
//!
//! The stem-keyed file name means two daemons on sockets that share a stem
//! in different directories share one file; the entry carries the full
//! socket path, so the collision resolves to "whoever registered last",
//! and the loser is simply not in the registry (the default-directory
//! scan still finds it when its path is a default-named one).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::client::MuxClient;
use super::ipc::default_socket_path;

/// One live (probe-answered) par-mux server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// The socket path the server was probed on.
    pub socket: PathBuf,
    /// The daemon's build stamp (`version` reply), when it answered.
    pub stamp: Option<String>,
    /// Live session count (`list-sessions` reply lines), when it answered.
    pub sessions: Option<usize>,
    /// The daemon's process id from its registry entry, when one exists
    /// (a scanned named-default socket the daemon never registered has
    /// none).
    pub pid: Option<u32>,
    /// The daemon's registration time (unix ms), from the same entry.
    pub started_unix_ms: Option<u64>,
    /// Whether it answered each question within one second.
    pub responding: bool,
}

/// What [`enumerate`] found under one state base: the servers that answered
/// the probe, and the registry entries whose probe failed (pruned from the
/// registry on the way out).
#[derive(Debug, Clone, Default)]
pub struct Enumeration {
    /// Sockets whose probe answered, sorted by path.
    pub live: Vec<ServerInfo>,
    /// Registry entries (socket paths) whose probe failed — already
    /// pruned from the registry on the way out.
    pub dead: Vec<PathBuf>,
}

/// The registry pointer file for one server.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct RegistryEntry {
    /// The probed socket path, full — the file name is only the stem.
    socket: String,
    /// The daemon process at registration time. Liveness is re-proven over
    /// the socket; this only short-circuits re-registration.
    pid: u32,
    started_unix_ms: u64,
    stamp: String,
}

/// The state base the server's own registration lands under: the platform
/// state dir (the same base `persist::state_file_path` resolves to) unless
/// `--state-dir` moved the daemon's persistence. Kept in step with
/// `persist::platform_state_dir` (that module is the owner of the concept;
/// this duplicates the three-line resolution because the base is needed by
/// client-mode code paths that never touch persistence).
pub fn default_registry_base() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_dir)
        .unwrap_or_else(std::env::temp_dir)
}

/// The registry directory for state base `base`:
/// `<base>/servers/`.
fn registry_dir(base: &Path) -> PathBuf {
    base.join("servers")
}

/// The registry file for the server on `socket`, under state base `base`.
/// Stem-keyed exactly like the state file (`persist::state_file_in`), so a
/// server's registry entry and its state file always pair up.
fn registry_file(base: &Path, socket: &Path) -> PathBuf {
    let stem = socket
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("default");
    registry_dir(base).join(format!("{stem}.json"))
}

/// A pid the OS says is gone. `kill` on it returns ESRCH on every unix and
/// `OpenProcess` fails on Windows; the pid space below the int32 max keeps
/// it clear of the `pid <= 0` kill(2) special meanings.
#[cfg(test)]
const DEAD_PID: u32 = 2_147_483_647;

/// Whether the OS still has a process with this pid.
///
/// A yes is a hint, not proof — pids recycle. The socket probe is the
/// authority; this only decides whether re-registering may skip a rewrite.
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: kill(2) with signal 0 probes liveness without signaling; no
    // process state is touched.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Whether the OS still has a process with this pid.
///
/// [`PROCESS_QUERY_LIMITED_INFORMATION`](windows_sys::Win32::System::Threading::OpenProcess)
/// succeeds for any existing process the caller may query and fails with a
/// cleared handle otherwise — the same fail-closed shape as the mux
/// client's server-identity check (SEC-112).
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: the returned handle is null-checked and closed exactly once
    // on the only path that reaches past the check.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        CloseHandle(handle);
        true
    }
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// Register this process's daemon (listening on `socket`) under state base
/// `base`.
///
/// Idempotent: an existing entry naming the same socket with a live pid is
/// left byte-for-byte alone (a daemon re-binding after `--restart` finds
/// its predecessor's live file — same socket, and the old process is gone
/// only if `--stop` cleaned it up; a live pid there means a stem collision
/// with another daemon, whose entry must not be stolen). A dead or
/// mismatched entry is replaced.
///
/// Failure to register never blocks serving — callers log it and bind
/// anyway; discovery then falls back to the default-directory scan.
pub fn register(base: &Path, socket: &Path) -> io::Result<()> {
    let file = registry_file(base, socket);
    if let Ok(bytes) = std::fs::read(&file) {
        if let Ok(entry) = serde_json::from_slice::<RegistryEntry>(&bytes) {
            if entry.socket == socket.to_string_lossy() && pid_alive(entry.pid) {
                return Ok(());
            }
        }
    }
    let entry = RegistryEntry {
        socket: socket.to_string_lossy().into_owned(),
        pid: std::process::id(),
        started_unix_ms: now_unix_ms(),
        stamp: crate::mux::build_stamp().to_owned(),
    };
    let dir = registry_dir(base);
    crate::mux::persist::create_private_dir_all(&dir)?;
    // Tmp-then-rename, the state file's atomicity shape: a reader mid-list
    // sees either the previous entry or the complete new one, never a torn
    // write.
    let tmp = dir.join(format!(
        "{}.tmp",
        file.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&tmp)?
            .write_all(&serde_json::to_vec(&entry)?)?;
    }
    std::fs::rename(&tmp, &file)
}

/// Remove this daemon's registry entry under state base `base`, on the
/// clean shutdown path.
///
/// Only an entry naming this exact socket is removed: a stem collision
/// means the file may belong to another daemon, and an unparsable file is
/// junk that is removed regardless.
pub fn unregister(base: &Path, socket: &Path) -> io::Result<()> {
    let file = registry_file(base, socket);
    let remove = match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice::<RegistryEntry>(&bytes)
            .map(|entry| entry.socket == socket.to_string_lossy())
            .unwrap_or(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if remove {
        std::fs::remove_file(&file)?;
    }
    Ok(())
}

/// The registered pid for the server on `socket` under state base `base`,
/// when the entry names that exact socket. `None` on a missing, unparsable,
/// or mismatched entry. Liveness is the caller's question — the stop path's
/// at-capacity fallback (PM-029) probes the socket itself.
pub fn registered_pid(base: &Path, socket: &Path) -> Option<u32> {
    let bytes = std::fs::read(registry_file(base, socket)).ok()?;
    let entry: RegistryEntry = serde_json::from_slice(&bytes).ok()?;
    (entry.socket == socket.to_string_lossy()).then_some(entry.pid)
}

/// The directory named-default sockets live in (the parent of
/// `default_socket_path`): `$XDG_RUNTIME_DIR` or the per-UID temp dir on
/// unix, the per-user temp dir on Windows.
pub fn default_socket_dir() -> PathBuf {
    default_socket_path("default")
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir)
}

/// Whether a directory entry name is a named-default control socket
/// (`par-mux-<name>.sock`), excluding pane endpoints
/// (`<stem>.pane-<N>.sock`, same directory) and anything unpar-mux.
fn is_named_default_socket_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".sock") else {
        return false;
    };
    let Some(name_part) = stem.strip_prefix("par-mux-") else {
        return false;
    };
    !name_part.is_empty() && !name_part.contains(".pane-")
}

/// The named-default sockets present in the default socket directory right
/// now, regardless of registry state.
fn scan_default_dir() -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(default_socket_dir()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| is_named_default_socket_name(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .collect()
}

/// The human-facing label for a socket: its name when the socket is a
/// current named-default one, the full path otherwise.
pub fn display_label(socket: &Path) -> String {
    default_name_of(socket).unwrap_or_else(|| socket.to_string_lossy().into_owned())
}

/// One roster row for `--list-servers` and the multi-server attach
/// refusal: everything needed to tell the servers apart — label, socket
/// path, the daemon's pid and age from its registry entry, session count,
/// build stamp, whether the label is a real name or an unnamed socket,
/// and which one default resolution would pick.
pub fn describe_server(server: &ServerInfo, default_socket: Option<&Path>) -> String {
    let label = display_label(&server.socket);
    let sessions = server
        .sessions
        .map(|count| count.to_string())
        .unwrap_or_else(|| "?".to_owned());
    let stamp = server.stamp.as_deref().unwrap_or("?");
    let process = match (server.pid, server.started_unix_ms) {
        (Some(pid), Some(started)) => {
            format!(
                "pid={pid} up={}",
                format_up_duration(started, now_unix_ms())
            )
        }
        _ => "pid=?".to_owned(),
    };
    let mut row = format!(
        "{label}  {}  {process}  sessions={sessions}  {stamp}",
        server.socket.display()
    );
    if default_socket == Some(&server.socket) {
        row.push_str("  [default]");
    }
    // A `$NN` label is a generated pid-shaped name (test harnesses pass
    // them), not a name a human chose — say so, so a leaked test daemon
    // is recognizable at a glance.
    if !server.responding {
        row.push_str("  (not responding)");
    }
    if label.starts_with('$') && label[1..].chars().all(|c| c.is_ascii_digit()) {
        row.push_str("  (pid-named)");
    }
    row
}

/// `25m` / `3h40m` / `2d5h` — the daemon's age, coarse enough to spot a
/// just-leaked test socket at a glance.
pub fn format_up_duration(started_unix_ms: u64, now_unix_ms: u64) -> String {
    let secs = now_unix_ms.saturating_sub(started_unix_ms) / 1000;
    let (days, hours, minutes) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// The name behind a named-default socket path, or `None` when the path is
/// not one (explicit `--socket`, a pane endpoint, or a foreign layout).
fn default_name_of(socket: &Path) -> Option<String> {
    let name = socket.file_name()?.to_str()?;
    let name_part = name.strip_suffix(".sock")?.strip_prefix("par-mux-")?;
    if name_part.is_empty() || name_part.contains(".pane-") {
        return None;
    }
    let parent = socket.parent()?;
    (parent == default_socket_dir()).then(|| name_part.to_owned())
}

/// cap: How long a listing waits for each answer from one server.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// Probe one socket: connect, ask `version` and `list-sessions`.
///
/// `None` means nothing live owns the path. The connect and each answer are
/// bounded by [`PROBE_TIMEOUT`], so a server that is stopped, or a
/// non-par-mux one squatting on a default-named path, delays the list instead
/// of hanging it. One that takes no connection is still there: it is listed
/// as not responding, and its registry entry stays.
fn probe(socket: &Path) -> Option<ServerInfo> {
    let mut client = match MuxClient::connect_within(socket, PROBE_TIMEOUT) {
        Ok(client) => client,
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            return Some(ServerInfo {
                socket: socket.to_path_buf(),
                stamp: None,
                sessions: None,
                pid: None,
                started_unix_ms: None,
                responding: false,
            });
        }
        Err(_) => return None,
    };
    let mut responding = true;
    let mut ask = |command: &str| {
        // One unanswered command is enough: asking again only waits again.
        if !responding {
            return None;
        }
        match client.send_checked_timeout(command, PROBE_TIMEOUT) {
            Ok(reply) => reply.ok.then_some(reply.body),
            Err(err) => {
                responding = err.kind() != io::ErrorKind::TimedOut;
                None
            }
        }
    };
    let stamp = ask("version").map(|body| body.join("\n"));
    let sessions =
        ask("list-sessions").map(|body| body.iter().filter(|line| !line.trim().is_empty()).count());
    Some(ServerInfo {
        socket: socket.to_path_buf(),
        stamp,
        sessions,
        pid: None,
        started_unix_ms: None,
        responding,
    })
}

/// Whether `entry`, as read from registry file `file`, honors the
/// stem-keyed contract: the file name's stem equals the recorded socket's
/// stem. A mismatch means the entry is corrupt — the socket's own entry
/// lives (or would live) at a different file, so this one can never be
/// pruned through [`unregister`] and would re-probe its dead path on
/// every enumerate.
fn stems_match(file: &Path, entry: &RegistryEntry) -> bool {
    file.file_stem() == Path::new(&entry.socket).file_stem()
}

/// Enumerate the par-mux servers known under state base `base`: every
/// registry entry, plus — only when `base` IS the platform default — every
/// named-default socket the directory scan turns up. Deduplicated, probed,
/// and sorted by socket path.
///
/// The scan is tied to the platform base, not offered beside it: an
/// explicit base (`--state-dir`, what tests and sandboxes pass) asks
/// "list THIS registry", and sweeping the shared default directory there
/// would drag in whatever unrelated servers the user happens to run. The
/// scan's production job is to catch named-default daemons that never
/// wrote a registry entry (an older binary, a failed write) — those always
/// live under the platform base.
///
/// Registry entries whose probe fails are dead: they are returned in
/// `dead` and their files pruned here, so one list-servers run cleans up
/// after a crashed daemon. A dead entry for a socket a NEW daemon has
/// since bound is impossible (the new daemon's probe answers), so pruning
/// never eats a live server's entry. A stem-mismatched entry (file
/// `abc.json` naming a socket with a different stem) is corrupt and its
/// file is pruned at scan time instead — `unregister` could only ever
/// target the socket's own stem file, so the mismatched file would
/// otherwise linger forever.
pub fn enumerate(base: &Path) -> Enumeration {
    let mut candidates: Vec<PathBuf> = Vec::new();
    // The registry entry each candidate socket came from, for the pid and
    // registration time the roster rows show (scan-found sockets without
    // an entry get none).
    let mut pointers: std::collections::HashMap<PathBuf, (u32, u64)> =
        std::collections::HashMap::new();
    if let Ok(entries) = std::fs::read_dir(registry_dir(base)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(parsed) = serde_json::from_slice::<RegistryEntry>(&bytes) {
                        if stems_match(&path, &parsed) {
                            let socket = PathBuf::from(&parsed.socket);
                            if !candidates.contains(&socket) {
                                candidates.push(socket.clone());
                            }
                            pointers
                                .entry(socket)
                                .or_insert((parsed.pid, parsed.started_unix_ms));
                        } else {
                            // Corrupt by the stem-keyed contract. Prune
                            // through a re-read: a daemon that has
                            // re-registered the stem between our two reads
                            // wrote a matching entry, which must survive.
                            let stale = std::fs::read(&path)
                                .ok()
                                .and_then(|bytes| {
                                    serde_json::from_slice::<RegistryEntry>(&bytes).ok()
                                })
                                .is_some_and(|entry| !stems_match(&path, &entry));
                            if stale {
                                let _ = std::fs::remove_file(&path);
                            }
                        }
                    }
                }
            }
        }
    }
    if base == default_registry_base() {
        for socket in scan_default_dir() {
            if !candidates.contains(&socket) {
                candidates.push(socket);
            }
        }
    }
    candidates.sort();

    let mut found = Enumeration::default();
    for socket in candidates {
        match probe(&socket) {
            Some(mut info) => {
                if let Some(&(pid, started)) = pointers.get(&socket) {
                    info.pid = Some(pid);
                    info.started_unix_ms = Some(started);
                }
                found.live.push(info);
            }
            None => {
                // Prune only through `unregister`, which refuses to remove
                // a file that has come to name a different socket since it
                // was read.
                let _ = unregister(base, &socket);
                found.dead.push(socket);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon that accepts and never answers (stopped, wedged) is listed
    /// as not responding after a short wait, not after two reply timeouts.
    #[cfg(unix)]
    #[test]
    fn a_silent_server_is_reported_as_not_responding_quickly() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("silent.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let started = std::time::Instant::now();
        let info = probe(&socket).expect("a silent server is still listed");
        let waited = started.elapsed();
        // timing: under the 10 s reply timeout the defect waited out twice.
        assert!(waited < std::time::Duration::from_secs(8), "{waited:?}");
        let row = describe_server(&info, None);
        assert!(row.contains("(not responding)"), "{row}");
    }

    /// The roster row names everything a user needs to pick a server:
    /// label, socket path, pid, age, sessions, stamp, the default
    /// marker, and whether the label is a generated pid-shaped name —
    /// so a leaked test daemon is recognizable at a glance (Paul,
    /// 2026-10-20).
    #[test]
    fn describe_server_names_the_pickers_dimensions() {
        let named = ServerInfo {
            socket: default_socket_dir().join("par-mux-default.sock"),
            stamp: Some("0.62.0+dacba503".to_owned()),
            sessions: Some(5),
            pid: Some(50192),
            started_unix_ms: Some(now_unix_ms().saturating_sub(20 * 3600 * 1000)),
            responding: true,
        };
        let row = describe_server(&named, Some(&named.socket));
        assert!(row.starts_with("default  "), "{row}");
        assert!(row.contains("par-mux-default.sock"), "{row}");
        assert!(row.contains("pid=50192"), "{row}");
        assert!(row.contains("up=20h"), "{row}");
        assert!(row.contains("sessions=5"), "{row}");
        assert!(row.contains("0.62.0+dacba503"), "{row}");
        assert!(row.ends_with("[default]"), "{row}");
        assert!(!row.contains("(pid-named)"), "{row}");

        let leaked_test = ServerInfo {
            socket: default_socket_dir().join("par-mux-$10.sock"),
            stamp: None,
            sessions: None,
            pid: None,
            started_unix_ms: None,
            responding: true,
        };
        let row = describe_server(&leaked_test, Some(&named.socket));
        assert!(row.starts_with("$10  "), "{row}");
        assert!(row.contains("pid=?"), "{row}");
        assert!(row.contains("sessions=?"), "{row}");
        assert!(row.ends_with("(pid-named)"), "{row}");
        assert!(!row.contains("[default]"), "{row}");
    }

    #[test]
    fn up_duration_renders_minutes_hours_and_days() {
        let minute = 60 * 1000u64;
        assert_eq!(format_up_duration(0, 25 * minute), "25m");
        assert_eq!(
            format_up_duration(0, 3 * 60 * minute + 40 * minute),
            "3h40m"
        );
        assert_eq!(
            format_up_duration(0, 2 * 1440 * minute + 5 * 60 * minute),
            "2d5h"
        );
        assert_eq!(format_up_duration(10 * minute, 0), "0m");
    }

    /// PM-029: the stop path's fallback reads the registry entry's pid,
    /// only for the exact socket — a mismatched stem-collision entry is
    /// not ours to signal.
    #[test]
    fn a_registered_pid_is_read_back_only_for_the_matching_socket() {
        let base = tempfile::tempdir().unwrap();
        let socket = base.path().join("d.sock");
        register(base.path(), &socket).unwrap();
        assert_eq!(
            registered_pid(base.path(), &socket),
            Some(std::process::id())
        );
        // The stem-collision shape: another socket sharing the file stem.
        let other = base.path().join("other").join("d.sock");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        assert_eq!(
            registered_pid(base.path(), &other),
            None,
            "mismatch refused"
        );
    }

    fn temp_base(_tag: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("par-mux-disc-")
            .tempdir()
            .expect("create temp base")
    }

    #[test]
    fn pid_alive_answers_for_own_pid_and_refuses_a_dead_one() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(DEAD_PID));
    }

    #[test]
    fn register_creates_a_stem_keyed_entry() {
        let base = temp_base("create");
        let socket = base.path().join("par-mux-alpha.sock");
        register(base.path(), &socket).expect("register");
        let file = registry_dir(base.path()).join("par-mux-alpha.json");
        let entry: RegistryEntry =
            serde_json::from_slice(&std::fs::read(&file).expect("entry file")).expect("parses");
        assert_eq!(entry.socket, socket.to_string_lossy());
        assert_eq!(entry.pid, std::process::id());
        assert_eq!(entry.stamp, crate::mux::build_stamp());
    }

    #[test]
    fn register_over_a_live_entry_is_a_noop() {
        let base = temp_base("noop");
        let socket = base.path().join("par-mux-live.sock");
        register(base.path(), &socket).expect("register");
        let file = registry_dir(base.path()).join("par-mux-live.json");
        let before = std::fs::read(&file).expect("entry file");
        register(base.path(), &socket).expect("re-register");
        let after = std::fs::read(&file).expect("entry file");
        assert_eq!(before, after, "a live entry must not be rewritten");
    }

    #[test]
    fn register_replaces_a_dead_entry_for_the_same_socket() {
        let base = temp_base("replace");
        let socket = base.path().join("par-mux-dead.sock");
        let file = registry_dir(base.path()).join("par-mux-dead.json");
        std::fs::create_dir_all(registry_dir(base.path())).expect("mkdir");
        let stale = RegistryEntry {
            socket: socket.to_string_lossy().into_owned(),
            pid: DEAD_PID,
            started_unix_ms: 0,
            stamp: "0.0.0+dead".to_owned(),
        };
        std::fs::write(&file, serde_json::to_vec(&stale).expect("serialize")).expect("stage");
        register(base.path(), &socket).expect("register over the stale entry");
        let entry: RegistryEntry =
            serde_json::from_slice(&std::fs::read(&file).expect("entry file")).expect("parses");
        assert_eq!(entry.pid, std::process::id(), "the dead entry was replaced");
    }

    #[test]
    fn register_replaces_an_entry_naming_a_different_socket() {
        // Stem collision: another daemon's file at our stem names another
        // socket. Registering must replace it — the entry is stem-keyed and
        // we are the daemon that owns this stem now.
        let base = temp_base("collision");
        let socket = base.path().join("par-mux-mine.sock");
        let file = registry_dir(base.path()).join("par-mux-mine.json");
        std::fs::create_dir_all(registry_dir(base.path())).expect("mkdir");
        let foreign = RegistryEntry {
            socket: "/elsewhere/par-mux-mine.sock".to_owned(),
            pid: std::process::id(),
            started_unix_ms: 0,
            stamp: "0.0.0+other".to_owned(),
        };
        std::fs::write(&file, serde_json::to_vec(&foreign).expect("serialize")).expect("stage");
        register(base.path(), &socket).expect("register");
        let entry: RegistryEntry =
            serde_json::from_slice(&std::fs::read(&file).expect("entry file")).expect("parses");
        assert_eq!(entry.socket, socket.to_string_lossy());
    }

    #[test]
    fn unregister_removes_only_the_matching_socket() {
        let base = temp_base("unregister");
        let socket = base.path().join("par-mux-target.sock");
        register(base.path(), &socket).expect("register");
        let file = registry_dir(base.path()).join("par-mux-target.json");

        // A different socket sharing the stem must not remove the entry.
        let other = base.path().join("elsewhere").join("par-mux-target.sock");
        unregister(base.path(), &other).expect("unregister foreign socket");
        assert!(file.exists(), "the foreign unregister left the entry");

        unregister(base.path(), &socket).expect("unregister own socket");
        assert!(!file.exists(), "the owning unregister removed the entry");

        // Unregistering again is quiet.
        unregister(base.path(), &socket).expect("unregister absent is fine");
    }

    #[test]
    fn named_default_socket_names_exclude_pane_endpoints_and_junk() {
        assert!(is_named_default_socket_name("par-mux-work.sock"));
        assert!(is_named_default_socket_name("par-mux-default.sock"));
        assert!(!is_named_default_socket_name("par-mux-work.pane-3.sock"));
        assert!(!is_named_default_socket_name("unrelated.sock"));
        assert!(!is_named_default_socket_name("par-mux-.sock"));
        assert!(!is_named_default_socket_name("par-mux-state.json"));
        assert!(!is_named_default_socket_name("random.tmp"));
    }

    #[test]
    fn display_label_names_default_sockets_and_paths_the_rest() {
        let dir = default_socket_dir();
        assert_eq!(
            display_label(&dir.join("par-mux-work.sock")),
            "work",
            "a current named-default socket is labeled by name"
        );
        assert_eq!(
            display_label(&dir.join("par-mux-work.pane-3.sock")),
            dir.join("par-mux-work.pane-3.sock").to_string_lossy(),
            "a pane endpoint is never labeled by name"
        );
        assert_eq!(
            display_label(Path::new("/tmp/par-mux-explicit.sock")),
            "/tmp/par-mux-explicit.sock",
            "an explicit socket is labeled by its full path"
        );
    }

    /// A registry full of hostile files — garbage bytes, truncated JSON,
    /// an array where the object shape is expected, wrong field types, an
    /// empty file, a 1MB junk file — is skipped wholesale: `enumerate`
    /// yields no candidates, no panic, and no hostile string reaches its
    /// output (`live`/`dead` stay empty).
    #[test]
    fn enumerate_skips_corrupt_registry_files_without_panicking() {
        let base = temp_base("corrupt");
        let dir = registry_dir(base.path());
        std::fs::create_dir_all(&dir).expect("registry dir");
        std::fs::write(dir.join("garbage.json"), [0xFF, 0x00, 0xFE, b'{', b'}'])
            .expect("garbage file");
        std::fs::write(
            dir.join("truncated.json"),
            br#"{"socket":"/tmp/x.sock","pid":12"#,
        )
        .expect("truncated file");
        // An array where the object shape is expected.
        std::fs::write(dir.join("array.json"), b"[1,2,3]").expect("array file");
        // Valid JSON, wrong field types.
        std::fs::write(
            dir.join("wrong_types.json"),
            br#"{"socket":1,"pid":"x","started_unix_ms":null,"stamp":[]}"#,
        )
        .expect("wrong-type file");
        std::fs::write(dir.join("empty.json"), b"").expect("empty file");
        std::fs::write(dir.join("junk.json"), vec![b'x'; 1 << 20]).expect("junk file");
        // Not a registry entry at all.
        std::fs::write(dir.join("notes.txt"), b"not a registry file").expect("txt file");

        let found = enumerate(base.path());
        assert!(found.live.is_empty(), "{:?}", found.live);
        assert!(found.dead.is_empty(), "{:?}", found.dead);
    }

    /// An entry whose socket string carries control bytes and a newline
    /// parses fine, probes dead (nothing listens there), and is pruned —
    /// the path lands in `dead` exactly once, well-formed as a PathBuf,
    /// and the registry file is gone afterwards.
    #[test]
    fn enumerate_prunes_a_hostile_socket_entry() {
        let base = temp_base("hostile");
        let dir = registry_dir(base.path());
        std::fs::create_dir_all(&dir).expect("registry dir");
        let hostile = "/no\x1b[31msuch\ndir/par-mux-x.sock\t";
        let entry = serde_json::json!({
            "socket": hostile,
            "pid": 123,
            "started_unix_ms": 0,
            "stamp": "0.0.0+test"
        });
        std::fs::write(
            dir.join("par-mux-x.json"),
            serde_json::to_vec(&entry).expect("json"),
        )
        .expect("hostile entry");

        let found = enumerate(base.path());
        assert!(found.live.is_empty(), "{:?}", found.live);
        assert_eq!(found.dead, vec![std::path::PathBuf::from(hostile)]);
        assert!(
            !dir.join("par-mux-x.json").exists(),
            "the dead entry's file was pruned"
        );
    }

    /// A stem-mismatched entry — file `abc.json` naming a socket whose
    /// stem is different — is corrupt by the stem-keyed contract: its
    /// socket's dead-path prune (through `unregister`) targets the
    /// socket's own stem file, never `abc.json`, so the file would linger
    /// and re-probe its dead path on every enumerate. `enumerate` prunes
    /// the file at scan time, the socket appears in neither `live` nor
    /// `dead`, and a valid stem-matching entry next to it flows through
    /// the unchanged probe/prune path.
    #[test]
    fn enumerate_prunes_a_stem_mismatched_entry() {
        let base = temp_base("stem");
        let dir = registry_dir(base.path());
        std::fs::create_dir_all(&dir).expect("registry dir");

        // The corrupt case: filename stem `abc`, recorded socket stem
        // `par-mux-ghost`.
        let ghost = "/no/such/dir/par-mux-ghost.sock";
        let mismatched = serde_json::json!({
            "socket": ghost,
            "pid": 123,
            "started_unix_ms": 0,
            "stamp": "0.0.0+test"
        });
        std::fs::write(
            dir.join("abc.json"),
            serde_json::to_vec(&mismatched).expect("json"),
        )
        .expect("mismatched entry");

        // A valid stem-matching dead entry, to pin the unchanged path.
        let real = "/no/such/dir/par-mux-real.sock";
        let valid = serde_json::json!({
            "socket": real,
            "pid": 123,
            "started_unix_ms": 0,
            "stamp": "0.0.0+test"
        });
        std::fs::write(
            dir.join("par-mux-real.json"),
            serde_json::to_vec(&valid).expect("json"),
        )
        .expect("valid entry");

        let found = enumerate(base.path());
        assert!(
            !found
                .live
                .iter()
                .any(|info| info.socket == std::path::Path::new(ghost)),
            "the mismatched socket must not be listed as live: {:?}",
            found.live
        );
        assert!(
            !found
                .dead
                .iter()
                .any(|path| path == std::path::Path::new(ghost)),
            "the mismatched socket must not be listed as dead: {:?}",
            found.dead
        );
        assert!(
            !dir.join("abc.json").exists(),
            "the stem-mismatched file was pruned"
        );
        // The valid entry still flowed through the unchanged
        // probe-then-unregister path: listed dead, file pruned.
        assert_eq!(found.dead, vec![std::path::PathBuf::from(real)]);
        assert!(!dir.join("par-mux-real.json").exists());
    }

    #[cfg(any(target_os = "linux", windows))]
    mod busy_pipe {
        use super::*;
        #[cfg(windows)]
        use crate::mux::ipc::busy_pipe::{answered, listener};
        #[cfg(target_os = "linux")]
        use crate::mux::ipc::full_backlog::{answered, listener};

        #[test]
        fn a_busy_daemon_is_listed_and_keeps_its_registry_entry() {
            let base = temp_base("busy");
            let socket = base.path().join("busy.sock");
            let _busy = listener(&socket);
            register(base.path(), &socket).expect("register");
            let listing = base.path().to_path_buf();
            let found = answered(move || enumerate(&listing));
            assert!(found.dead.is_empty(), "{:?}", found.dead);
            assert_eq!(found.live.len(), 1);
            assert!(!found.live[0].responding);
            assert_eq!(
                registered_pid(base.path(), &socket),
                Some(std::process::id())
            );
        }
    }
}
