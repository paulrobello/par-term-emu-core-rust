//! The daemon half of `par-mux`: `--stop`, `--restart`, and serving the
//! control socket. [`run_daemon`] walks the phases in order — resolve the
//! config and state path ([`DaemonLaunch::new`]), the stop phase, the
//! unix detach/fork phase, the state lock and nested-daemon guard, then
//! bind ([`DaemonLaunch::bind`]) and serve until shutdown
//! ([`Serving::serve`], which also tears the registry entry down).

use par_mux::mux::config::{self, EffectiveConfig};
use std::io::IsTerminal;
#[cfg(unix)]
use std::sync::atomic::{fence, AtomicBool, Ordering};

use super::{effective, update_cli, Cli};

/// How long --stop/--restart wait for the old daemon to release its socket.
/// PT-025: the same budget a control client gives a command reply
/// (`client::REPLY_TIMEOUT`) — a frozen (SIGSTOPped) daemon wedges both
/// paths equally, so the stop must not hang three times longer than --cmd.
const STOP_DEADLINE: std::time::Duration = par_mux::mux::client::REPLY_TIMEOUT;

/// How long a detached start's launcher waits for its daemon's socket.
#[cfg(unix)]
const READY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a restart waits for the old daemon's state claim. A 0.104.0
/// daemon being upgraded can hold it 2 s per pane after it released its
/// socket. Also how long a restart waits for a stop it has already sent, which
/// cannot be withdrawn.
const RESTART_CLAIM_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Where the app wrapper hand-off carries this restart's record across the exec.
#[cfg(target_os = "macos")]
const RESTART_MARK_FD: std::os::fd::RawFd = 198;

/// A daemon start refused because the saved state is unusable and could not be
/// moved out of the way: serving would overwrite it.
fn state_unmovable(from: &std::path::Path, reason: &str) -> std::io::Error {
    std::io::Error::other(format!(
        "cannot start: saved state {} is unusable and cannot be set aside ({reason}); \
         move it away, then start again",
        from.display()
    ))
}

/// PM-037: a daemon start whose state directory cannot be prepared used
/// to die with a bare `Permission denied (os error 13)` — indistinguishable
/// from a socket, config, or log failure. Name the directory, the state
/// file it would hold, and the flag that fixes it.
fn state_prepare_error(state_path: &std::path::Path, err: std::io::Error) -> std::io::Error {
    let dir = state_path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| state_path.display().to_string());
    std::io::Error::other(format!(
        "cannot prepare the state directory {dir} (the state file would be {}): {err} — \
         pass a writable --state-dir",
        state_path.display()
    ))
}

/// Whether a daemon could create files in `state_path`'s directory. Not the
/// state lock: the running daemon holds that.
fn probe_state_dir(state_path: &std::path::Path) -> std::io::Result<()> {
    let Some(dir) = state_path.parent() else {
        return Ok(());
    };
    par_mux::mux::persist::create_private_dir_all(dir)?;
    let probe = dir.join(format!(".restart-probe-{}", std::process::id()));
    // Data, not only a directory entry: a full disk still creates files.
    let written = std::fs::File::create(&probe).and_then(|mut file| {
        std::io::Write::write_all(&mut file, &[0u8; 64 * 1024])?;
        file.sync_all()
    });
    let removed = std::fs::remove_file(&probe);
    written.and(removed)
}

/// What a stop found.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    NotRunning,
    /// The daemon is gone. `save_error` is why its final save failed.
    Stopped {
        save_error: Option<String>,
    },
}

/// The socket file's identity, which a successor on the same path does not
/// share. The change time is part of it because an inode is reused at once.
type SocketId = Option<(u64, u64, i64, i64)>;

fn socket_id(path: &std::path::Path) -> SocketId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some((meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()))
    }
    // A pipe name has no such identity.
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Whether something still serves `path`, answered by `deadline`. A peer too
/// busy to take the connection (`TimedOut`) is still there. Past the deadline
/// one short attempt is still made, so a daemon already gone reads as gone.
fn still_served(path: &std::path::Path, deadline: std::time::Instant) -> bool {
    let now = std::time::Instant::now();
    let by = deadline
        .min(now + std::time::Duration::from_millis(250))
        .max(now + std::time::Duration::from_millis(50));
    match par_mux::mux::ipc::connect_local_stream_bounded(path, by) {
        Ok(_) => true,
        Err(err) => err.kind() == std::io::ErrorKind::TimedOut,
    }
}

/// [`still_served`] for one look, with time for the connect to be made.
fn is_served(path: &std::path::Path) -> bool {
    still_served(
        path,
        std::time::Instant::now() + std::time::Duration::from_millis(250),
    )
}

/// Wait until the daemon whose socket was `id` no longer serves `path`.
fn await_gone(path: &std::path::Path, id: SocketId, deadline: std::time::Instant) -> bool {
    loop {
        if !still_served(path, deadline) || socket_id(path) != id {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn stopped(path: &std::path::Path) -> Stop {
    Stop::Stopped {
        save_error: final_save_failure(path),
    }
}

fn connection_lost(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::UnexpectedEof
    )
}

/// `ask` the daemon for its state directory, again while another restart is
/// taking it down: after a lost connection, "no daemon" only means that the
/// successor has not bound yet, and the default directory would be a guess.
fn running_state_dir(
    mut ask: impl FnMut() -> std::io::Result<Option<String>>,
    deadline: std::time::Instant,
) -> std::io::Result<Option<String>> {
    let mut lost = None;
    loop {
        match ask() {
            Err(err) if connection_lost(err.kind()) => lost = Some(err),
            Ok(None) if lost.is_some() => {}
            answered => return answered,
        }
        if std::time::Instant::now() >= deadline {
            return lost.map_or(Ok(None), Err);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Where a restart of `socket` names the state directory it is going to. The
/// file stays behind: only a held lock makes it count.
fn restart_marker(socket: &std::path::Path) -> std::path::PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".restarting");
    // A bare pipe name is no directory, and callers differ in theirs.
    #[cfg(windows)]
    if socket.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        return std::env::temp_dir().join(name);
    }
    socket.with_file_name(name)
}

/// Record that a restart of `socket` is going to `dir`. The record is believed
/// only while the returned file, or a copy a fork inherited, stays open. Best
/// effort: without it, an overlapping restart learns the directory only from a
/// daemon.
fn mark_restart(socket: &std::path::Path, dir: &str) -> Option<std::fs::File> {
    let marker = restart_marker(socket);
    let tmp = marker.with_extension(format!("restarting-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    // `create_new` never follows a link someone else left in a shared /tmp.
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&tmp).and_then(|mut file| {
        std::io::Write::write_all(&mut file, dir.as_bytes())?;
        // A Windows exclusive lock would forbid reading the record.
        #[cfg(windows)]
        file.lock_shared()?;
        #[cfg(not(windows))]
        file.lock()?;
        std::fs::rename(&tmp, &marker)?;
        Ok(file)
    });
    written
        .inspect_err(|err| {
            let _ = std::fs::remove_file(&tmp);
            note!("par-mux: cannot write {}: {err}", marker.display());
        })
        .ok()
}

/// The directory a restart of `socket` recorded, if that restart is still
/// running and the record is this user's own file.
fn marked_restart(socket: &std::path::Path) -> Option<String> {
    let marker = restart_marker(socket);
    let meta = std::fs::symlink_metadata(&marker).ok()?;
    #[cfg(unix)]
    // SAFETY: geteuid takes no arguments and cannot fail.
    if std::os::unix::fs::MetadataExt::uid(&meta) != unsafe { libc::geteuid() } {
        return None;
    }
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(&marker).ok()?;
    // A lock that succeeds means nobody holds the record any more. Shared
    // where it can be, so that two readers never take each other for a writer.
    #[cfg(windows)]
    let unheld = file.try_lock().is_ok();
    #[cfg(not(windows))]
    let unheld = file.try_lock_shared().is_ok();
    if unheld {
        return None;
    }
    let mut dir = String::new();
    std::io::Read::read_to_string(&mut file, &mut dir).ok()?;
    Some(dir).filter(|dir| std::path::Path::new(dir).is_absolute())
}

/// Wait out a restart of `socket` that is going to another state directory
/// than `state_path`'s. `true`: a daemon serves. `false`: there is no such
/// restart, or it left nothing serving.
fn await_marked_restart(
    socket: &std::path::Path,
    state_path: &std::path::Path,
    wait: std::time::Duration,
) -> std::io::Result<bool> {
    // Resolved, so two spellings of one directory (/tmp, /private/tmp) match.
    let resolved = |path: &std::path::Path| {
        let dir = path.parent().and_then(|dir| dir.canonicalize().ok());
        dir.zip(path.file_name())
            .map_or_else(|| path.to_path_buf(), |(dir, name)| dir.join(name))
    };
    let elsewhere = || {
        marked_restart(socket).is_some_and(|dir| {
            let marked = par_mux::mux::persist::state_file_in(std::path::Path::new(&dir), socket);
            resolved(&marked) != resolved(state_path)
        })
    };
    if !elsewhere() {
        return Ok(false);
    }
    note!(
        "par-mux: a restart of {} is in progress; waiting for its daemon",
        socket.display()
    );
    let deadline = std::time::Instant::now() + wait;
    loop {
        // The record first: the restart drops it once its daemon has bound.
        let marked = elsewhere();
        if is_served(socket) {
            return Ok(true);
        }
        if !marked {
            return Ok(false);
        }
        if std::time::Instant::now() >= deadline {
            return Err(std::io::Error::other(format!(
                "not starting: a restart of {} is still in progress",
                socket.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Own the record handed over on [`RESTART_MARK_FD`], if there is one. It must
/// not reach the panes, or it would stay believed. Call before anything else
/// is opened.
#[cfg(target_os = "macos")]
fn handed_restart_mark() -> Option<std::fs::File> {
    use std::os::fd::FromRawFd as _;
    // SAFETY: F_SETFD only; it fails on a descriptor that is not open.
    if unsafe { libc::fcntl(RESTART_MARK_FD, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return None;
    }
    // SAFETY: open, and nothing in this process owns it.
    Some(unsafe { std::fs::File::from_raw_fd(RESTART_MARK_FD) })
}

/// The socket a symlink at `path` names, following a chain of them. Only the
/// last component: the registry, the launchd gate and `PAR_MUX_SOCKET` compare
/// paths as spelled, and `/tmp` is itself a link on macOS. `dangling` also
/// takes a link whose final target does not exist.
#[cfg(unix)]
fn linked_socket(path: &std::path::Path, dangling: bool) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    let mut at = path.to_path_buf();
    let mut followed = false;
    // The kernel's own bound on a chain of links.
    for _ in 0..40 {
        let Ok(target) = std::fs::read_link(&at) else {
            let usable = match std::fs::metadata(&at) {
                Ok(meta) => meta.file_type().is_socket(),
                Err(err) => dangling && err.kind() == std::io::ErrorKind::NotFound,
            };
            return (followed && usable).then_some(at);
        };
        // An absolute target replaces the whole path.
        at = at.parent().unwrap_or(std::path::Path::new("")).join(target);
        followed = true;
    }
    None
}

/// The control socket beside a `<stem>.pane-%N.sock` hook-only endpoint.
fn endpoint_control_socket(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = path.file_name()?.to_str()?;
    let (stem, rest) = name.split_once(".pane-%")?;
    rest.strip_suffix(".sock")?.parse::<u32>().ok()?;
    let suffixed = path.with_file_name(format!("{stem}.sock"));
    let bare = path.with_file_name(stem);
    Some(if bare.exists() && !suffixed.exists() {
        bare
    } else {
        suffixed
    })
}

/// Run a conversation with the daemon on its own thread and join it. macOS
/// parks a thread on a libdispatch semaphore that a forked child cannot use,
/// and a `MuxClient` reply wait parks, so a main thread that may still fork
/// must not hold one itself. `join` does not park; `thread::scope` does.
fn off_main_thread<T: Send + 'static>(
    conversation: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    std::thread::Builder::new()
        .name("mux-ask".to_string())
        .spawn(conversation)?
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("asking the daemon panicked")))
}

/// [`super::runners::daemon_state_dir`] for a process that may still fork.
fn ask_state_dir(path: &std::path::Path) -> std::io::Result<Option<String>> {
    let path = path.to_path_buf();
    off_main_thread(move || super::runners::daemon_state_dir(&path))
}

/// One command to the daemon on `path`, leaving this process single-threaded
/// for the fork that follows.
#[cfg(unix)]
fn ask(path: &std::path::Path, command: &'static str) -> std::io::Result<par_mux::mux::Reply> {
    let path = path.to_path_buf();
    off_main_thread(move || {
        let deadline = std::time::Instant::now() + par_mux::mux::client::REPLY_TIMEOUT;
        let mut client = par_mux::mux::MuxClient::connect_bounded(&path, deadline)?;
        let reply = client.send_checked(command);
        client.close_and_join();
        reply
    })
}

/// The environment of the daemon on `path`. A restart run in a pane would
/// otherwise hand that pane's session variables to every pane.
#[cfg(unix)]
fn daemon_environment(path: &std::path::Path) -> Option<Environment> {
    let reply = ask(path, "daemon-environment");
    let env = reply
        .as_ref()
        .ok()
        .filter(|reply| reply.ok)
        .and_then(|reply| par_mux::mux::command::decode_environment(&reply.body.join("")));
    if env.is_none() {
        note!(
            "par-mux: the running daemon did not give its environment; the fresh daemon \
             keeps this pane's"
        );
    }
    env
}

#[cfg(unix)]
type Environment = Vec<(std::ffi::OsString, std::ffi::OsString)>;

/// Take on the old daemon's environment, keeping this process's `PAR_MUX_*`
/// settings. The pane identity goes: a later auto-update restart would read
/// it as a restart run in that pane. Only before any thread exists.
#[cfg(unix)]
// The process is single-threaded here, so no reader can race the change.
#[allow(clippy::disallowed_methods)]
fn adopt_environment(env: Option<Environment>) {
    let own = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with("PAR_MUX_");
    if let Some(env) = env {
        for (name, _) in std::env::vars_os() {
            if !own(&name) {
                std::env::remove_var(name);
            }
        }
        for (name, value) in env {
            if !own(&name) {
                std::env::set_var(name, value);
            }
        }
    }
    for name in [
        "PAR_MUX_ENV",
        "PAR_MUX_PANE_ID",
        "PAR_MUX_SOCKET",
        "PAR_MUX_CONTROL_SOCKET",
    ] {
        std::env::remove_var(name);
    }
}

/// Ask the daemon on `path` to shut down (`kill-server`), then wait until
/// the socket stops accepting. `Ok(false)` means nothing was running.
/// `deadline_in` bounds everything up to the send; the reply read and the exit
/// poll after it share `sent_in`, counted from the same start. The
/// at-capacity fallback (PM-029) signals the registry pid when the stop's
/// reply names the reader limit.
fn stop_daemon_within(
    path: &std::path::Path,
    deadline_in: std::time::Duration,
    sent_in: std::time::Duration,
    at_capacity: &dyn Fn() -> Option<u32>,
) -> std::io::Result<Stop> {
    let start = std::time::Instant::now();
    let deadline = start + deadline_in;
    let sent = (start + sent_in, sent_in);
    // The identity must be the one of the daemon that answered.
    let (stream, id) = loop {
        let id = socket_id(path);
        let stream = match par_mux::mux::ipc::connect_local_stream_bounded(path, deadline) {
            Ok(stream) => stream,
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {
                return Err(did_not_exit(path, deadline_in));
            }
            Err(_) => return Ok(Stop::NotRunning),
        };
        if socket_id(path) == id || std::time::Instant::now() >= deadline {
            break (stream, id);
        }
    };
    stop_on_connection(stream, id, path, deadline, sent, at_capacity)
}

/// How long one read of a stop's connection waits before it reports silence.
const STOP_READ_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// What one bounded read of a stop's connection saw.
enum StopRead {
    Line(String),
    /// Nothing arrived within [`STOP_READ_TICK`].
    Silent,
    Closed,
}

/// The daemon's side of a stop's connection, read with a time bound.
#[cfg(unix)]
struct StopReader {
    reader: std::io::BufReader<par_mux::mux::LocalStream>,
    line: String,
}

#[cfg(unix)]
impl StopReader {
    /// The read bound (PM-003) goes on before any I/O. macOS refuses
    /// SO_RCVTIMEO with EINVAL once the peer has closed, which an at-capacity
    /// refusal does right after its line: the read then cannot block, so that
    /// error is not fatal and the buffered refusal is still read.
    fn new(stream: par_mux::mux::LocalStream) -> std::io::Result<Self> {
        use interprocess::local_socket::traits::Stream as _;
        match stream.set_recv_timeout(Some(STOP_READ_TICK)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => {}
            Err(err) => return Err(err),
        }
        Ok(Self {
            reader: std::io::BufReader::new(stream),
            line: String::new(),
        })
    }

    fn next(&mut self) -> std::io::Result<StopRead> {
        use std::io::BufRead as _;
        match self.reader.read_line(&mut self.line) {
            Ok(0) => Ok(StopRead::Closed),
            Ok(_) => Ok(StopRead::Line(std::mem::take(&mut self.line))),
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                Ok(StopRead::Silent)
            }
            Err(err) => Err(err),
        }
    }

    fn close(self, _deadline: std::time::Instant) {}
}

/// Named pipes refuse I/O timeouts, so a thread does the blocking reads and
/// the time bound is on the channel.
#[cfg(not(unix))]
struct StopReader {
    lines: std::sync::mpsc::Receiver<std::io::Result<String>>,
}

#[cfg(not(unix))]
impl StopReader {
    fn new(stream: par_mux::mux::LocalStream) -> std::io::Result<Self> {
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("mux-stop-reader".to_string())
            .spawn(move || {
                use std::io::BufRead as _;
                let mut reader = std::io::BufReader::new(stream);
                loop {
                    let mut line = String::new();
                    let read = match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => Ok(line),
                        Err(err) => Err(err),
                    };
                    let failed = read.is_err();
                    if tx.send(read).is_err() || failed {
                        break;
                    }
                }
                // `close` takes the channel's end to mean the pipe is closed.
                drop(reader);
                drop(tx);
            })?;
        Ok(Self { lines })
    }

    fn next(&mut self) -> std::io::Result<StopRead> {
        use std::sync::mpsc::RecvTimeoutError;
        match self.lines.recv_timeout(STOP_READ_TICK) {
            Ok(line) => line.map(StopRead::Line),
            Err(RecvTimeoutError::Timeout) => Ok(StopRead::Silent),
            Err(RecvTimeoutError::Disconnected) => Ok(StopRead::Closed),
        }
    }

    /// Wait for the reader thread to let go of the pipe: `--restart` binds the
    /// same name next, and a pipe name is taken while any handle to it is open.
    fn close(self, deadline: std::time::Instant) {
        while self
            .lines
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .is_ok()
        {}
    }
}

/// The rest of [`stop_daemon_within`] once its connection is open.
fn stop_on_connection(
    stream: par_mux::mux::LocalStream,
    id: SocketId,
    path: &std::path::Path,
    deadline: std::time::Instant,
    sent: (std::time::Instant, std::time::Duration),
    at_capacity: &dyn Fn() -> Option<u32>,
) -> std::io::Result<Stop> {
    use std::io::Write as _;
    let lost = |err| mid_stop_connection_error(path, id, deadline, err);
    let (sent_by, sent_in) = sent;
    let mut writer = interprocess::TryClone::try_clone(&stream)?;
    // PM-029: a daemon at the reader limit writes its refusal AT ACCEPT,
    // before any command — so read FIRST, before kill-server goes out. A
    // healthy daemon sends nothing until asked, which shows up here as a
    // read timeout after 250 ms; writing first raced the refusal's close
    // (the RST that follows a write to a closed peer can discard the
    // buffered line entirely).
    let mut reader = StopReader::new(stream)?;
    match reader.next() {
        Ok(StopRead::Line(line)) if line.contains("max-active-readers") => {
            return stop_by_signal(id, path, sent, at_capacity);
        }
        // Silence: a live daemon waiting for its command.
        Ok(StopRead::Line(_) | StopRead::Silent) => {}
        // A daemon already on its way out.
        Ok(StopRead::Closed) => return lost(std::io::ErrorKind::UnexpectedEof.into()),
        Err(err) => return lost(err),
    }
    // Read through the reply block so a refusal surfaces as an error
    // instead of a silent wait for a daemon that will never exit. The
    // read stays bounded by the shared deadline (PM-003).
    if let Err(err) = writeln!(writer, "kill-server").and_then(|()| writer.flush()) {
        return lost(err);
    }
    let lost = |err| mid_stop_connection_error(path, id, sent_by, err);
    loop {
        let line = match reader.next() {
            Ok(StopRead::Closed) => break,
            Ok(StopRead::Line(line)) if line.contains("max-active-readers") => {
                return stop_by_signal(id, path, sent, at_capacity);
            }
            Ok(StopRead::Line(line)) => line,
            Ok(StopRead::Silent) => {
                if std::time::Instant::now() >= sent_by {
                    return Err(still_pending(path, sent_in, " (no reply to kill-server)"));
                }
                continue;
            }
            // PT-024: a concurrent winner's stop closes the daemon
            // mid-flight; if the daemon is gone the stop succeeded from
            // this caller's point of view, and a live daemon that closed
            // on us still gets a named error instead of a raw OS string.
            Err(err) => return lost(err),
        };
        if line.starts_with("%error") {
            return Err(std::io::Error::other("the daemon refused kill-server"));
        }
        if line.starts_with("%end") {
            break;
        }
    }
    drop(writer);
    reader.close(sent_by);
    // The exit poll shares the deadline (PM-003): expiry here names the
    // exit, expiry above names the reply read.
    if !await_gone(path, id, sent_by) {
        return Err(still_pending(path, sent_in, ""));
    }
    Ok(stopped(path))
}

fn did_not_exit(path: &std::path::Path, deadline_in: std::time::Duration) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!(
            "the daemon on {} did not exit within {}s",
            path.display(),
            deadline_in.as_secs()
        ),
    )
}

/// [`did_not_exit`] once the stop is out.
fn still_pending(
    path: &std::path::Path,
    sent_in: std::time::Duration,
    detail: &str,
) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!(
            "{}{detail}; the stop is still pending and the daemon will exit when it gets to it",
            did_not_exit(path, sent_in)
        ),
    )
}

/// PT-024: a lost connection counts as success only when the daemon is really
/// gone, which a daemon in its final save is only a moment later; one still
/// there at the deadline gets a named error instead of a raw OS string.
fn mid_stop_connection_error(
    path: &std::path::Path,
    id: SocketId,
    deadline: std::time::Instant,
    err: std::io::Error,
) -> std::io::Result<Stop> {
    if !connection_lost(err.kind()) {
        return Err(err);
    }
    if !await_gone(path, id, deadline) {
        return Err(std::io::Error::other(format!(
            "the daemon on {} closed the connection mid-stop",
            path.display()
        )));
    }
    Ok(stopped(path))
}

/// PM-029: `--stop` against a daemon at the reader limit — kill-server
/// cannot be served, so signal the registry pid instead. SIGTERM reaches
/// the daemon's clean-shutdown handler (final save, registry out), and the
/// exit poll is bounded like the served stop's.
#[cfg(unix)]
fn stop_by_signal(
    id: SocketId,
    path: &std::path::Path,
    (sent_by, sent_in): (std::time::Instant, std::time::Duration),
    at_capacity: &dyn Fn() -> Option<u32>,
) -> std::io::Result<Stop> {
    let Some(pid) = at_capacity() else {
        return Err(std::io::Error::other(format!(
            "the daemon on {} is at max-active-readers; kill-server cannot be served \
             and no registry pid is available to signal",
            path.display()
        )));
    };
    note!(
        "par-mux: the daemon on {} is at max-active-readers; stopping it by signal \
         (pid {pid})",
        path.display()
    );
    // SAFETY: kill(2) with a positive registered daemon pid.
    if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if !await_gone(path, id, sent_by) {
        return Err(still_pending(path, sent_in, ""));
    }
    Ok(stopped(path))
}

/// The unix-gated signal fallback's Windows shape: kill-server cannot be
/// served and there is no portable signal, so the stop fails naming both.
#[cfg(not(unix))]
fn stop_by_signal(
    id: SocketId,
    path: &std::path::Path,
    sent: (std::time::Instant, std::time::Duration),
    at_capacity: &dyn Fn() -> Option<u32>,
) -> std::io::Result<Stop> {
    let _ = (id, path, sent, at_capacity);
    Err(std::io::Error::other(
        "the daemon is at max-active-readers; the signal fallback is unix-only",
    ))
}

/// PM-018: the save-failed marker the daemon wrote next to its socket,
/// if present (read and consumed).
fn final_save_failure(path: &std::path::Path) -> Option<String> {
    let marker = par_mux::mux::server::save_failed_marker(path);
    let reason = std::fs::read_to_string(&marker).ok()?;
    let _ = std::fs::remove_file(&marker);
    Some(reason.trim().to_string())
}

/// The inside-a-pane stop guard (card 01a18000): `par-mux --stop` typed
/// inside a pane kills the daemon hosting the caller's own shell — a
/// session died exactly this way. Refuse while the caller sits in a pane
/// whose exported socket is the daemon being stopped, unless the stop was
/// confirmed with `--yes`/`--force`. An explicit `--socket` naming a
/// DIFFERENT daemon is deliberate either way and never refuses; a pane
/// with no socket export has nothing to match against.
pub(super) fn stop_inside_pane_guard(
    inside_pane: bool,
    target_socket: &std::path::Path,
    pane_socket: Option<&str>,
    pane_control_socket: Option<&str>,
    unconfirmed: bool,
) -> Option<String> {
    if !inside_pane || !unconfirmed {
        return None;
    }
    let target =
        std::fs::canonicalize(target_socket).unwrap_or_else(|_| target_socket.to_path_buf());
    for candidate in [pane_socket, pane_control_socket].into_iter().flatten() {
        let candidate_path = std::path::Path::new(candidate);
        let same = std::fs::canonicalize(candidate_path)
            .map(|canonical| canonical == target)
            .unwrap_or_else(|_| candidate == target_socket.to_str().unwrap_or(""));
        if same {
            return Some(
                "refusing to stop the daemon hosting this pane (the stop would kill \
                 this shell and every sibling pane); re-run with --yes or --force to \
                 confirm, or run the stop from outside par-mux"
                    .to_string(),
            );
        }
    }
    None
}

/// One daemon invocation's resolved inputs, shared by every phase.
struct DaemonLaunch {
    cli: Cli,
    path: std::path::PathBuf,
    eff: EffectiveConfig,
    state_dir_pinned: bool,
    state_path: std::path::PathBuf,
    /// Where an unpinned daemon registers. Read with the state path, before a
    /// restart run in a pane swaps the environment.
    default_registry: std::path::PathBuf,
    /// This process already took an in-pane restart over: a failed launchd
    /// kickstart runs the stop phase again.
    #[cfg(unix)]
    handed_over: bool,
    /// The pane whose own command ran this restart: it comes back as a shell,
    /// or the restore would run the restart again, forever.
    restore_pane: Option<u32>,
    /// Keeps this restart's record believed until the daemon has bound or
    /// this process is gone.
    restart_mark: Option<std::fs::File>,
    /// The old daemon's environment, for a restart run in one of its panes.
    #[cfg(unix)]
    daemon_env: Option<Environment>,
}

/// A bound server and what its shutdown teardown needs.
struct Serving {
    server: par_mux::mux::MuxServer,
    path: std::path::PathBuf,
    state_path: std::path::PathBuf,
    registry_base: std::path::PathBuf,
    /// The OTLP meter provider's guard (kanban 01a18d2606). `None` without
    /// the `otel` cargo feature or with the runtime gate off.
    otel_guard: Option<par_mux::mux::metrics::OtelGuard>,
}

/// The daemon modes: --stop, --restart, and serving the socket — detached
/// with an auto-attach by default (unix), or in the foreground with
/// --foreground.
pub(super) fn run_daemon(
    cli: Cli,
    path: std::path::PathBuf,
) -> std::io::Result<std::process::ExitCode> {
    // Windows: a pipe-path --socket (\\.\pipe\name) names the same pipe
    // as the bare stem — strip the prefix ONCE here so every consumer
    // downstream (bind, the state-file stem, the panes' PAR_MUX_SOCKET env
    // contract, which the .ps1 hooks pass straight to NamedPipeClientStream)
    // agrees on the bare name.
    #[cfg(windows)]
    let path = par_mux::mux::ipc::strip_pipe_prefix(&path);
    // A stop leaves a link to the socket dangling, where nothing can be bound,
    // and its name is not the daemon's state file or registry entry.
    // A restart follows one that is already dangling too: after a stop, and
    // in the app wrapper's child, which gets the link again.
    #[cfg(unix)]
    let path = match linked_socket(&path, cli.restart) {
        Some(socket) if cli.stop || cli.restart => socket,
        _ => path,
    };
    // Before anything asks the endpoint a question: it answers hook reports
    // only and stays up, so a stop would wait for it in vain.
    if cli.stop || cli.restart {
        if let Some(control) = endpoint_control_socket(&path) {
            return Err(std::io::Error::other(format!(
                "{} is a pane's hook-only endpoint, which cannot stop or restart the daemon. \
                 Nothing was stopped. Pass --socket {}",
                path.display(),
                control.display()
            )));
        }
    }
    #[cfg(target_os = "macos")]
    let handed = cli
        .par_mux_in_app_wrapper
        .then(handed_restart_mark)
        .flatten();
    let mut launch = DaemonLaunch::new(cli, path);
    #[cfg(target_os = "macos")]
    {
        launch.restart_mark = handed;
    }
    // `show-options` prints the directory on one line, so a later restart
    // would go to a cut name. `--stop` creates nothing and must still work.
    if !launch.cli.stop && launch.eff.state_dir.chars().any(char::is_control) {
        return Err(std::io::Error::other(format!(
            "state-dir {:?} holds a control character; choose a directory without one \
             (--state-dir, or state-dir under [daemon]). Nothing was stopped or created",
            launch.eff.state_dir
        )));
    }
    if launch.cli.stop || launch.cli.restart {
        // macOS: a launchd-managed daemon restarts through its job, not
        // stop-and-fork (the route below refuses nothing — it declines and
        // the legacy restart runs whenever the daemon is not the job's).
        #[cfg(target_os = "macos")]
        if launch.cli.restart {
            if let Some(code) = launch.launchd_restart_phase()? {
                return Ok(code);
            }
        }
        if let Some(code) = launch.stop_phase()? {
            return Ok(code);
        }
    }

    // Before anything is forked or bound: only a socket can be this
    // daemon's own leftover, so a regular file at the socket path is
    // refused by name instead of removed.
    if let Err(err) = par_mux::mux::ipc::refuse_non_socket_path(&launch.path) {
        // A launchd job relaunches on every non-zero exit and repeats the
        // launcher's TCC probe each time, so with nothing it may serve the
        // bare autostart stays down — the same shape as "already serving".
        let autostart =
            launch.cli.name.is_none() && launch.cli.foreground && !std::io::stdin().is_terminal();
        if autostart {
            note!("par-mux: {err}");
            return Ok(std::process::ExitCode::SUCCESS);
        }
        return Err(err);
    }

    // A restart into another directory holds no claim this start would meet, so
    // it would take the socket in the gap. A start in the same directory goes
    // on: that is the launchd job the restart itself kickstarts.
    if !launch.cli.stop
        && !launch.cli.restart
        && !launch.state_dir_pinned
        && par_mux::mux::nested_daemon_refusal().is_none()
        && await_marked_restart(&launch.path, &launch.state_path, RESTART_CLAIM_DEADLINE)?
    {
        #[cfg(unix)]
        if !launch.cli.foreground {
            return attach_to_ready_daemon(&launch.cli, &launch.path);
        }
        note!(
            "par-mux: a daemon is already serving on {}; nothing to start",
            launch.path.display()
        );
        return Ok(std::process::ExitCode::SUCCESS);
    }

    // Detach policy (unix): fork-to-background is the DEFAULT for both a
    // fresh start and --restart — herdr's launch shape. The forked child
    // serves with no controlling tty and stderr on the daemon log beside
    // the state file, so post-fork startup failures (bind, restore,
    // exit-when-empty) leave evidence instead of vanishing; the parent
    // waits for the socket, then auto-attaches this terminal unless
    // --no-attach was given or stdin is not one (scripted starts stay
    // daemon-only). --foreground keeps this exact process serving — the
    // old default, and the shape every programmatic spawner uses, because
    // a spawner that kills the child it spawned would orphan a detached
    // grandchild it can never name.
    //
    // macOS: hand the daemon start to the installed Par-mux.app wrapper
    // when one exists. TCC's local-network grant attaches to the app
    // bundle, not to a bare binary — a daemon exec'd by the app's
    // launcher inherits the app's grant (the phone's streaming client
    // needs it), while a daemon forked from a terminal binary is blocked.
    // The launcher forwards our argv verbatim and execs the resolved
    // par-mux binary in the app's context; PAR_MUX_NO_APP_WRAPPER=1 opts
    // out, and an exec failure degrades to the bare start below.
    // The whole start path below is unix-gated (fork); the hand-off is
    // additionally macOS-gated and never fires inside a pane — an
    // inside-pane start keeps its deliberate serve-refusal and
    // --restart-exemption semantics byte for byte.
    #[cfg(unix)]
    let mut inherited_lock = None;
    #[cfg(not(unix))]
    let inherited_lock: Option<par_mux::mux::persist::StateLock> = None;
    #[cfg(unix)]
    if !launch.cli.foreground {
        let socket_is_live = || is_served(&launch.path);
        if let Some(code) = launch.detach_phase(
            par_mux::mux::nested_daemon_refusal(),
            socket_is_live,
            |log_path| {
                let wait = if launch.cli.restart {
                    RESTART_CLAIM_DEADLINE
                } else {
                    READY_DEADLINE
                };
                match claim_for_detached_start(&launch.state_path, socket_is_live, wait)? {
                    Some(lock) => inherited_lock = Some(lock),
                    None => return Ok(ForkOutcome::Parent),
                }
                let outcome = fork_daemon(log_path)?;
                if matches!(outcome, ForkOutcome::Parent) {
                    drop(inherited_lock.take());
                }
                Ok(outcome)
            },
        )? {
            return Ok(code);
        }
    }
    // `--restart --foreground` waits for the claim as long as the fork does.
    #[cfg(unix)]
    if launch.cli.restart && inherited_lock.is_none() {
        let socket_is_live = || is_served(&launch.path);
        match claim_for_detached_start(&launch.state_path, socket_is_live, RESTART_CLAIM_DEADLINE)?
        {
            Some(lock) => inherited_lock = Some(lock),
            None => {
                note!(
                    "par-mux: another daemon is already serving on {}",
                    launch.path.display()
                );
                return Ok(std::process::ExitCode::SUCCESS);
            }
        }
    }
    #[cfg(unix)]
    if launch.handed_over {
        adopt_environment(launch.daemon_env.take());
    }
    // Before any thread exists, and only in the serving process: the attach
    // client keeps its own panic handling.
    install_daemon_panic_hook();
    // The serving process sets its allocator before any thread exists, so
    // the lines reach the daemon log in both the foreground and the
    // detached shape.
    for (warning, line) in par_mux::mux::allocator::tune_at_startup().log_lines() {
        if warning {
            log::warn!("{line}");
        } else {
            log::info!("{line}");
        }
    }
    // Claim the state file before any serving half starts, detached or
    // foreground: a second daemon on the same state raced the first's
    // fixed-tmp saves into corruption (the 2026-10-27 crash loop), and
    // bind's live-socket refusal cannot see a daemon that load stalled
    // into unresponsiveness. The claim is taken AFTER the app hand-off
    // (the exec'd launcher must not inherit this process's lock fd — it
    // would collide with the handed-off daemon's own claim), survives
    // the fork (the serving child inherits the open file description,
    // and a flock lives as long as any fd to that description does), and
    // releases on exit, so the --stop/--restart handoff re-acquires
    // inside the retry window. An ordinary detached start keeps the claim
    // it took before forking (see [`claim_for_detached_start`]).
    let state_lock = match inherited_lock {
        Some(mut lock) => {
            // The pid only names the holder in a refusal; a full disk must
            // not end the daemon over it.
            if let Err(err) = lock.record_current_pid() {
                log::warn!("par-mux: could not record the daemon's pid: {err}");
            }
            Ok(lock)
        }
        None => par_mux::mux::persist::acquire_state_lock(&launch.state_path)
            .map_err(|err| state_prepare_error(&launch.state_path, err)),
    };
    let _state_lock = match state_lock {
        Ok(lock) => lock,
        Err(err) => {
            // The autostart agent launches the bundle bare (`--foreground`,
            // no NAME, no tty; launchd KeepAlive only on nonzero exit):
            // when a daemon already serves the socket, the refusal must
            // exit 0 or every relaunch repeats the launcher's TCC probe —
            // the 2026-10-31 prompt storm. A named start (verb or NAME
            // form; merge_verb folds both into cli.name) keeps the loud
            // refusal.
            let autostart_noop = launch.cli.name.is_none()
                && launch.cli.foreground
                && !std::io::stdin().is_terminal();
            if autostart_noop && is_served(&launch.path) {
                note!(
                    "par-mux: a daemon is already serving on {}; nothing to start",
                    launch.path.display()
                );
                return Ok(std::process::ExitCode::SUCCESS);
            }
            return Err(err);
        }
    };

    // Nested-daemon guard, on the path that actually serves: a daemon
    // started from inside a pane (PAR_MUX_ENV=1) would shadow the outer
    // server's identity for every PTY under it. --cmd returned earlier and
    // --stop/--restart are exempt above, as tmux exempts kill-server; the
    // guard below therefore only bites plain serve mode.
    if !launch.cli.restart {
        if let Some(reason) = par_mux::mux::nested_daemon_refusal() {
            return Err(std::io::Error::other(reason));
        }
    }

    launch.bind()?.serve()
}

impl DaemonLaunch {
    fn new(cli: Cli, path: std::path::PathBuf) -> Self {
        // Resolved before the stop phase so --restart can report, before the
        // fork, what the fresh daemon will restore — and so the serving half
        // and the peek see the same resolved config. `effective` is pure:
        // flags > env > config-file tiers, no I/O beyond the config read.
        let mut eff = effective(&cli, true);
        // show-options hands this string to a later `--restart`, which may
        // run from another directory.
        if !eff.state_dir.is_empty() {
            if let Ok(dir) = std::path::absolute(&eff.state_dir) {
                eff.state_dir = dir.to_string_lossy().into_owned();
            }
        }
        // Now, from the caller's environment: a restart run in a pane swaps
        // the environment before it serves.
        eff.config_path = config::config_file_path();
        config::EffectiveConfig::remember_platform_state_dir();
        let state_dir_pinned = !eff.state_dir.is_empty();
        let state_path = match eff.state_dir.as_str() {
            "" => par_mux::mux::persist::state_file_path(&path),
            dir => par_mux::mux::persist::state_file_in(std::path::Path::new(dir), &path),
        };
        Self {
            cli,
            path,
            eff,
            state_dir_pinned,
            state_path,
            default_registry: par_mux::mux::discovery::default_registry_base(),
            #[cfg(unix)]
            handed_over: false,
            restore_pane: None,
            restart_mark: None,
            #[cfg(unix)]
            daemon_env: None,
        }
    }

    /// `--restart` without a `--state-dir` of its own continues in the
    /// running daemon's, or refuses while that daemon is still up. With no
    /// daemon answering it takes the directory of a restart in progress.
    /// `false`: neither was there.
    fn adopt_running_state_dir(&mut self) -> std::io::Result<bool> {
        if self.state_dir_pinned {
            return Ok(true);
        }
        let deadline = std::time::Instant::now() + STOP_DEADLINE;
        let mut marked = false;
        let ask = || {
            let answer = ask_state_dir(&self.path)?;
            Ok(answer.or_else(|| {
                let dir = marked_restart(&self.path);
                marked = dir.is_some();
                dir
            }))
        };
        let dir = running_state_dir(ask, deadline).map_err(|err| {
            std::io::Error::other(format!(
                "not restarting: the daemon on {} did not say which state directory it \
                 uses ({err}); pass --state-dir <DIR>",
                self.path.display()
            ))
        })?;
        let answered = dir.is_some();
        let Some(dir) = dir.filter(|dir| !dir.is_empty()) else {
            return Ok(answered);
        };
        let dir = self.resolve_running_state_dir(dir)?;
        if marked {
            note!("par-mux: another restart is in progress; keeping its state directory {dir}");
        } else {
            note!("par-mux: keeping the running daemon's state directory {dir}");
        }
        self.state_path =
            par_mux::mux::persist::state_file_in(std::path::Path::new(&dir), &self.path);
        self.eff.state_dir = dir;
        self.state_dir_pinned = true;
        Ok(true)
    }

    /// An older daemon answers with the `--state-dir` as typed. A relative
    /// one is this directory only if the daemon registered itself in it.
    fn resolve_running_state_dir(&self, dir: String) -> std::io::Result<String> {
        if std::path::Path::new(&dir).is_absolute() {
            return Ok(dir);
        }
        let here = std::path::absolute(&dir)?;
        if par_mux::mux::discovery::registered_pid(&here, &self.path).is_none() {
            return Err(std::io::Error::other(format!(
                "not restarting: the daemon on {} uses the relative state directory {dir}, \
                 which is not under this directory; restart from where it was started, or \
                 pass --state-dir <DIR>",
                self.path.display()
            )));
        }
        Ok(here.to_string_lossy().into_owned())
    }

    /// The command line the app wrapper re-runs this start with.
    #[cfg(target_os = "macos")]
    fn app_handoff_args(
        &self,
        user_args: impl Iterator<Item = std::ffi::OsString>,
    ) -> Vec<std::ffi::OsString> {
        // The marker rides first so the handed-off start knows it is already
        // in the wrapper and never hands off again.
        let mut args = vec![std::ffi::OsString::from("--par-mux-in-app-wrapper")];
        args.extend(user_args);
        // A directory adopted from the daemon just stopped, or set by the
        // config file, is on no command line yet; a flag already is, and
        // clap refuses it twice.
        if self.cli.restart && self.state_dir_pinned && self.cli.state_dir.is_none() {
            args.push("--state-dir".into());
            args.push(self.eff.state_dir.clone().into());
        }
        args
    }

    /// `--stop` / the stop half of `--restart`. `Some` is the finished
    /// exit (`--stop`); `None` falls through to the restart's fresh start.
    fn stop_phase(&mut self) -> std::io::Result<Option<std::process::ExitCode>> {
        // The suicide guard (card 01a18000): a --stop typed inside a pane
        // kills the daemon hosting the caller's own shell. Refuse while
        // the caller sits in the pane of the daemon being stopped, unless
        // --yes/--force confirmed it. --restart keeps its deliberate
        // exemption (tmux's kill-server shape).
        if self.cli.stop {
            if let Some(reason) = stop_inside_pane_guard(
                std::env::var_os("PAR_MUX_ENV").is_some(),
                &self.path,
                std::env::var("PAR_MUX_SOCKET").ok().as_deref(),
                std::env::var("PAR_MUX_CONTROL_SOCKET").ok().as_deref(),
                !(self.cli.yes || self.cli.force),
            ) {
                return Err(std::io::Error::other(reason));
            }
        }
        // --foreground would serve from the pane the stop ends.
        #[cfg(unix)]
        if self.cli.restart && self.cli.foreground && self.in_own_pane() {
            return Err(std::io::Error::other(
                "not restarting: --foreground would end with this pane, which the daemon being \
                 restarted owns. Nothing was stopped. Leave out --foreground, or run it from a \
                 terminal outside par-mux",
            ));
        }
        // Before the stop: afterwards nobody can be asked which directory
        // holds the tree the fresh daemon must restore.
        if self.cli.restart {
            self.adopt_running_state_dir()?;
            // A directory the fresh daemon cannot use must be refused while
            // the running one is still up.
            probe_state_dir(&self.state_path)
                .map_err(|err| state_prepare_error(&self.state_path, err))?;
            // Nobody answered, but another restart's daemon may have bound
            // since. The stop below must not end a daemon nobody asked.
            if !self.state_dir_pinned {
                let deadline = std::time::Instant::now() + STOP_DEADLINE;
                while !self.adopt_running_state_dir()? && still_served(&self.path, deadline) {
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::other(format!(
                            "not restarting: the daemon on {} did not say which state \
                             directory it uses; pass --state-dir <DIR>",
                            self.path.display()
                        )));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if self.state_dir_pinned {
                    probe_state_dir(&self.state_path)
                        .map_err(|err| state_prepare_error(&self.state_path, err))?;
                }
            }
        }
        // PM-029: the fallback pid source for a stop refused at the reader
        // limit — the registry entry this daemon keeps beside its state.
        let registry_base = match self.eff.state_dir.as_str() {
            "" => par_mux::mux::discovery::default_registry_base(),
            dir => std::path::PathBuf::from(dir),
        };
        let socket = self.path.clone();
        let at_capacity = || par_mux::mux::discovery::registered_pid(&registry_base, &socket);
        // A restart typed in one of this daemon's own panes dies with that
        // pane, so a process outside it takes over before the stop is sent.
        // Every check that can refuse has run by now, on the terminal.
        #[cfg(unix)]
        let report = match self.restart_pane() {
            Some(pane) => {
                // Read before the stop and the fork: afterwards there is no
                // daemon to ask and no chain of parents to walk.
                self.daemon_env = daemon_environment(&self.path);
                self.restore_pane = pane.filter(|&pane| {
                    !at_capacity().is_some_and(par_mux::mux::started_at_a_shell)
                        && !has_agent(&self.path, pane)
                });
                let log = daemon_log_path(&self.state_path, self.state_dir_pinned);
                match hand_over(&log)? {
                    Handover::Caller(code) => return Ok(Some(code)),
                    Handover::Successor(report) => {
                        self.handed_over = true;
                        Some(report)
                    }
                }
            }
            None => None,
        };
        // Before the stop: from then on an overlapping restart may find no
        // daemon to ask.
        if self.cli.restart && self.state_dir_pinned {
            self.restart_mark = mark_restart(&self.path, &self.eff.state_dir);
        }
        // Giving up on a sent stop would leave the socket with no daemon once
        // the old one obeys it.
        let sent_in = if self.cli.restart {
            RESTART_CLAIM_DEADLINE
        } else {
            STOP_DEADLINE
        };
        let stop = stop_daemon_within(&self.path, STOP_DEADLINE, sent_in, &at_capacity);
        #[cfg(unix)]
        if let Some(report) = report {
            match &stop {
                Ok(_) => report.send(HANDOVER_STOPPED),
                Err(err) => report.send(&err.to_string()),
            }
        }
        let stop = stop?;
        let save_failed = |reason: &str| {
            format!(
                "the daemon on {} stopped, but its final state save failed: {reason}",
                self.path.display()
            )
        };
        if self.cli.stop {
            // PT-007: stopping an absent daemon is a failed command — the
            // same contract `--cmd` already honors — not a success with a
            // consolation message.
            return match stop {
                Stop::Stopped {
                    save_error: Some(reason),
                } => Err(std::io::Error::other(save_failed(&reason))),
                Stop::Stopped { save_error: None } => {
                    note!("par-mux: stopped the daemon on {}", self.path.display());
                    Ok(Some(std::process::ExitCode::SUCCESS))
                }
                Stop::NotRunning => {
                    note!("par-mux: no daemon running on {}", self.path.display());
                    Ok(Some(std::process::ExitCode::FAILURE))
                }
            };
        }
        match stop {
            // A restart goes on: ending here would leave nothing serving.
            Stop::Stopped {
                save_error: Some(reason),
            } => note!(
                "par-mux: warning: {}; the fresh daemon restores the last state on disk",
                save_failed(&reason)
            ),
            Stop::Stopped { save_error: None } => {
                note!("par-mux: stopped the daemon on {}", self.path.display());
            }
            Stop::NotRunning => note!("par-mux: no daemon running on {}", self.path.display()),
        }
        // Pre-fork, on the still-open terminal: what the detached fresh
        // daemon will restore. After the fork its stderr leaves the
        // terminal, so this is the caller's only window on the handoff.
        // Mirrors load_or_quarantine's conclusions (last-good fallback
        // included) without mutating anything.
        match par_mux::mux::persist::peek_state(&self.state_path) {
            par_mux::mux::persist::StatePeek::Populated => {}
            par_mux::mux::persist::StatePeek::Empty => note!(
                "par-mux: previous daemon saved an empty tree at {} — the fresh daemon will \
                 restore nothing{}",
                self.state_path.display(),
                if self.eff.exit_empty {
                    " and exit (exit-when-empty)"
                } else {
                    " and wait (--keep-alive)"
                }
            ),
            par_mux::mux::persist::StatePeek::Missing => note!(
                "par-mux: no saved state at {} — the fresh daemon will start empty{}",
                self.state_path.display(),
                if self.eff.exit_empty {
                    " and exit (exit-when-empty)"
                } else {
                    " and wait (--keep-alive)"
                }
            ),
            par_mux::mux::persist::StatePeek::Unreadable => note!(
                "par-mux: saved state {} is unreadable — the fresh daemon will quarantine it \
                 and start fresh (details: {})",
                self.state_path.display(),
                daemon_log_path(&self.state_path, self.state_dir_pinned).display()
            ),
        }
        // --restart falls through to the detach below — the state save the
        // stop just completed is what the fresh daemon restores, and the
        // daemon must outlive the terminal --restart was typed into.
        Ok(None)
    }

    /// `Some` when this is a `--restart` run inside a pane of the daemon it
    /// stops, naming that pane when the environment does.
    #[cfg(unix)]
    fn restart_pane(&self) -> Option<Option<u32>> {
        if !self.cli.restart || self.cli.foreground || self.handed_over || !self.in_own_pane() {
            return None;
        }
        Some(
            std::env::var("PAR_MUX_PANE_ID")
                .ok()
                .and_then(|id| id.strip_prefix('%')?.parse().ok()),
        )
    }

    /// Whether this process runs in a pane of the daemon on `self.path`.
    #[cfg(unix)]
    fn in_own_pane(&self) -> bool {
        if std::env::var_os("PAR_MUX_ENV").is_none() {
            return false;
        }
        let sockets = [
            std::env::var("PAR_MUX_SOCKET").ok(),
            std::env::var("PAR_MUX_CONTROL_SOCKET").ok(),
        ];
        // With --pane-endpoints a pane is handed `<stem>.pane-%N.sock`.
        let resolved = |path: &std::path::Path| path.canonicalize().unwrap_or(path.to_path_buf());
        let own = |socket: &str| {
            let socket = std::path::Path::new(socket);
            let name = socket.file_name().and_then(|n| n.to_str());
            match name.and_then(|n| n.split_once(".pane-%")) {
                Some((stem, _)) => {
                    let target = self.path.file_name().and_then(|n| n.to_str());
                    target.map(|t| t.strip_suffix(".sock").unwrap_or(t)) == Some(stem)
                        && socket.parent().map(resolved) == self.path.parent().map(resolved)
                }
                None => resolved(socket) == resolved(&self.path),
            }
        };
        // A pane with no socket export names no daemon: take it as this one.
        sockets.iter().all(Option::is_none) || sockets.iter().flatten().any(|s| own(s))
    }

    /// The unix detach: nested refusal, the macOS app hand-off, then the
    /// fork. `None` means this process is the serving child — or the launchd
    /// job's own instance, which serves in place; `Some` is the parent's
    /// exit after its wait-and-attach.
    #[cfg(unix)]
    fn detach_phase(
        &self,
        nested: Option<&'static str>,
        socket_is_live: impl Fn() -> bool,
        fork: impl FnOnce(Option<&std::path::Path>) -> std::io::Result<ForkOutcome>,
    ) -> std::io::Result<Option<std::process::ExitCode>> {
        // The nested-daemon refusal first, on the terminal rather than
        // buried in the daemon log (--restart stays exempt: it may be
        // typed inside a pane deliberately; the guard below still runs in
        // the serving child for the non-exempt paths).
        if let (Some(reason), false) = (nested, self.cli.restart) {
            return Err(std::io::Error::other(reason));
        }
        // Reuse an incumbent without claiming the state file or forking.
        // A negative probe does not reserve the socket against concurrent starts.
        if !self.cli.restart && socket_is_live() {
            return attach_to_ready_daemon(&self.cli, &self.path).map(Some);
        }
        // Hand-off redirects the invoking terminal's stdio. A plain start
        // already checked for an incumbent; a restart still checks here.
        #[cfg(target_os = "macos")]
        if !self.cli.par_mux_in_app_wrapper
            && nested.is_none()
            && (!self.cli.restart || !socket_is_live())
        {
            // The launchd hand-off (card 01a1b21b) comes first: when the
            // installed Par-mux.app job supervises this default instance,
            // a fresh start must land under launchd — the launcher serves
            // in-process there, so the job's PID is the daemon and panes
            // inherit the bundle's TCC grants from the launchd-rooted
            // ancestry. The caller becomes the fork parent's
            // wait-and-attach without a fork. A failure degrades to the
            // app hand-off below, never blocking the start.
            // A start that is itself the job's running instance (launchd
            // started the binary bare: the job's program can be par-mux
            // directly, not only the launcher) serves in place here —
            // card 01a2592cd8c2, the self-kickstart loop.
            if let Some(job) = launchd_handoff_job(
                &self.path,
                self.state_dir_pinned,
                self.cli.par_mux_in_app_wrapper,
                std::env::var_os("PAR_MUX_NO_LAUNCHD").is_some_and(|v| v == "1"),
            ) {
                let handoff = match launchd_job(&job) {
                    LaunchdJob::NotLoaded => None,
                    LaunchdJob::Loaded { instance } => {
                        Some(job_handoff(instance, std::process::id()))
                    }
                };
                match handoff {
                    Some(JobHandoff::ServeInPlace) => {
                        // No setsid here: launchd already made this process
                        // a process group leader, which setsid refuses.
                        let log_path = daemon_log_path(&self.state_path, self.state_dir_pinned);
                        log::info!(
                            "par-mux: launchd runs this process as job {job}; serving in \
                             place, logging to {}",
                            log_path.display()
                        );
                        service_stdio(Some(&log_path))?;
                        return Ok(None);
                    }
                    Some(JobHandoff::Kickstart) => {
                        if self.cli.restart {
                            self.leave_state_to_another_process();
                        }
                        log::info!("par-mux: handing the fresh daemon to launchd job {job}");
                        match std::process::Command::new("launchctl")
                            .args(["kickstart", "-k", job.as_str()])
                            .status()
                        {
                            Ok(status) if status.success() => {
                                return run_detached_parent(
                                    &self.cli,
                                    &self.path,
                                    &self.state_path,
                                    self.state_dir_pinned,
                                )
                                .map(Some);
                            }
                            other => log::warn!(
                                "par-mux: launchd kickstart for {job} failed ({other:?}); \
                                 starting the bare daemon"
                            ),
                        }
                    }
                    None => {}
                }
            }
            if let Ok(exe) = std::env::current_exe() {
                let no_wrapper =
                    std::env::var_os("PAR_MUX_NO_APP_WRAPPER").is_some_and(|v| v == "1");
                if let Some(launcher) = app_handoff_launcher(
                    &exe,
                    std::path::Path::new("/Applications/Par-mux.app"),
                    no_wrapper,
                ) {
                    log::info!(
                        "par-mux: handing the daemon start to {}",
                        launcher.display()
                    );
                    if self.cli.restart {
                        self.leave_state_to_another_process();
                    }
                    // The record stays believed until the wrapper's daemon
                    // binds, so its descriptor goes through the exec.
                    if let Some(mark) = &self.restart_mark {
                        // SAFETY: dup2 of a descriptor this struct owns; the
                        // copy stays open across the exec.
                        unsafe {
                            libc::dup2(std::os::fd::AsRawFd::as_raw_fd(mark), RESTART_MARK_FD)
                        };
                    }
                    let mut cmd = std::process::Command::new(&launcher);
                    cmd.args(self.app_handoff_args(std::env::args_os().skip(1)));
                    let err = std::os::unix::process::CommandExt::exec(&mut cmd);
                    log::warn!("par-mux: app hand-off failed ({err}); starting the bare daemon");
                }
            }
        }
        match fork(Some(&daemon_log_path(
            &self.state_path,
            self.state_dir_pinned,
        )))? {
            ForkOutcome::Child => Ok(None), // this process serves, detached
            ForkOutcome::Parent => run_detached_parent(
                &self.cli,
                &self.path,
                &self.state_path,
                self.state_dir_pinned,
            )
            .map(Some),
        }
    }

    /// Before a restart hands the fresh daemon to another process (the launchd
    /// job, the app wrapper): wait for the old daemon's claim, so a slow exit
    /// does not turn that daemon away, and put the pane edit in the file,
    /// which is all that process reads.
    #[cfg(target_os = "macos")]
    fn leave_state_to_another_process(&self) {
        let socket_is_live = || is_served(&self.path);
        match claim_for_detached_start(&self.state_path, socket_is_live, RESTART_CLAIM_DEADLINE) {
            Ok(Some(claim)) => {
                if let Some(pane) = self.restore_pane {
                    if let Err(err) = restore_as_shell(&claim, &self.state_path, pane) {
                        note!("par-mux: cannot edit the saved state: {err}");
                    }
                }
            }
            Ok(None) => {}
            Err(err) => note!("par-mux: {err}"),
        }
    }

    /// Whether this `--restart` leaves the launchd route alone altogether.
    #[cfg(target_os = "macos")]
    fn restart_skips_job(&self) -> bool {
        // The app wrapper's child: its parent chose the bare restart and
        // already stopped the daemon.
        self.cli.foreground || self.cli.par_mux_in_app_wrapper
    }

    /// `--restart` through the daemon's own run channel (the proper restart
    /// for a launchd-managed daemon): the same clean stop the bare-fork
    /// restart performs, then `launchctl kickstart -k` so the
    /// com.paulrobello.par-mux job restarts its own supervised binary —
    /// never a direct fork replacing a launchd daemon, which is the
    /// adhoc-orphan incident (TCC identity and LAN grants lost, and the
    /// job's KeepAlive later fighting the orphan). Declines — `None`, the
    /// legacy stop+fork restart runs — whenever the target is not the
    /// default instance, the job is not loaded, or the restart serves
    /// in-process (`--foreground` restarts in the caller's process; the job
    /// itself serves via --foreground under launchd), or when THIS process
    /// is the job's own instance (a kickstart would kill it mid-route; the
    /// legacy path below serves in place). A kickstart failure
    /// falls back to the legacy path, whose stop half is then a no-op.
    ///
    /// After the kickstart the route verifies the daemon actually changed:
    /// the pre-stop build stamp compared against the post-kickstart stamp
    /// catches the one degraded shape — a non-job daemon squatting the
    /// default socket, which makes the job's start exit 0 as an autostart
    /// noop and leaves the old daemon serving under the same stamp. That
    /// outcome fails loudly instead of reporting a restart that never
    /// happened.
    #[cfg(target_os = "macos")]
    fn launchd_restart_phase(&mut self) -> std::io::Result<Option<std::process::ExitCode>> {
        if self.restart_skips_job() {
            return Ok(None);
        }
        let Some(job) = launchd_restart_job(&self.path) else {
            return Ok(None);
        };
        // Before the route is chosen: a kickstarted job runs its own command
        // line and never sees a directory adopted from the running daemon.
        let pinned = self.state_dir_pinned;
        self.adopt_running_state_dir()?;
        let adopted = !pinned && self.state_dir_pinned;
        // Likewise a --state-dir flag: it matters to the route only when the
        // running daemon uses some other directory.
        let flagged = self.cli.state_dir.is_some() && self.state_dir_pinned;
        let flag_state = flagged.then_some(self.state_path.as_path());
        let running_state = flagged
            .then(|| ask_state_dir(&self.path).ok().flatten())
            .flatten()
            .map(|dir| match dir.as_str() {
                "" => par_mux::mux::persist::state_file_path(&self.path),
                dir => par_mux::mux::persist::state_file_in(std::path::Path::new(dir), &self.path),
            });
        // The job's own instance takes the legacy restart below: a kickstart
        // would kill this process mid-route. The legacy path stops whatever
        // serves the socket, then serves in place (the detach phase knows
        // this process is the job's instance).
        match restart_route(
            &launchd_job(&job),
            adopted,
            flag_state,
            running_state.as_deref(),
        ) {
            RestartRoute::Job => {}
            RestartRoute::Bare => return Ok(None),
            RestartRoute::Refuse => {
                // With a daemon that does not name its directory, a restart
                // without the flag is refused too.
                let without_flag = if running_state.is_some() {
                    "restart without --state-dir, or "
                } else {
                    ""
                };
                return Err(std::io::Error::other(format!(
                    "not restarting: launchd job {job} restarts with its own command line, so \
                     --state-dir {} would be dropped. Nothing was stopped. Either {without_flag}\
                     set `state-dir` under [daemon] in the config file the job reads and \
                     restart, or unload the job first (launchctl bootout {job}, which also \
                     stops the daemon the job runs)",
                    self.eff.state_dir
                )));
            }
        }
        let pre_stamp = query_daemon_stamp(&self.path);
        if let Some(code) = self.stop_phase()? {
            return Ok(Some(code));
        }
        // A directory learned only during the stop is on no job command line.
        if !pinned && !adopted && self.state_dir_pinned {
            return Ok(None);
        }
        self.leave_state_to_another_process();
        note!("par-mux: restarting the launchd-managed daemon via job {job}");
        let started = std::process::Command::new("launchctl")
            .args(["kickstart", "-k", job.as_str()])
            .status();
        match started {
            Ok(status) if status.success() => {}
            other => {
                note!(
                    "par-mux: launchd kickstart for {job} failed ({other:?}); \
                 falling back to the bare restart"
                );
                return Ok(None);
            }
        }
        // Wait for the fresh daemon the way the fork parent does, so the
        // stamp verify below reads a live daemon instead of racing its boot.
        const READY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
        let deadline = std::time::Instant::now() + READY_DEADLINE;
        while std::time::Instant::now() < deadline {
            if still_served(&self.path, deadline) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if !still_served(&self.path, deadline) {
            // The --restart fire-and-forget contract (the bare-fork restart's
            // shape): a serve failure after the handoff is the daemon log's
            // news, not a failed client run.
            note!(
                "par-mux: the daemon did not become ready on {} within 10s; see {}",
                self.path.display(),
                daemon_log_path(&self.state_path, self.state_dir_pinned).display()
            );
            return Ok(Some(std::process::ExitCode::SUCCESS));
        }
        if let Some(pre) = pre_stamp {
            if query_daemon_stamp(&self.path).as_deref() == Some(pre.as_str()) {
                return Err(std::io::Error::other(format!(
                    "the daemon on {} still reports `{pre}` after the job restart — a daemon \
                 outside the {job} job is serving the socket; stop it explicitly and start \
                 it under launchd",
                    self.path.display()
                )));
            }
        }
        run_detached_parent(
            &self.cli,
            &self.path,
            &self.state_path,
            self.state_dir_pinned,
        )
        .map(Some)
    }

    /// Restore or build the tree, bind the socket, publish the config,
    /// and register in the discovery registry.
    fn bind(self) -> std::io::Result<Serving> {
        let Self {
            cli,
            path,
            eff,
            state_path,
            restore_pane,
            default_registry,
            ..
        } = self;
        // Kanban 01a18d2606: install the OTLP meter provider before the tree
        // restore spawns any pane, so every instrument binds to it. Without
        // the `otel` cargo feature (or with the runtime gate off) init is
        // the stub's None and nothing changes. The guard rides Serving so
        // the final export window is shut down explicitly after the serve
        // loop returns — the drop path can lose it.
        // The CLI's value parser already rejected anything OtelProtocol
        // cannot spell (IMP-008); the fallback covers direct struct
        // construction in tests only.
        let otel_protocol = par_mux::mux::metrics::OtelProtocol::parse(&cli.otel_protocol)
            .unwrap_or(par_mux::mux::metrics::OtelProtocol::Grpc);
        let otel_guard = par_mux::mux::metrics::init(
            cli.otel_enabled,
            otel_protocol,
            &cli.otel_endpoint,
            par_mux::mux::metrics::parse_otlp_headers(&cli.otel_headers),
            &cli.otel_service_name,
        );
        if otel_guard.is_some() {
            log::info!(
                "par-mux: OpenTelemetry OTLP metrics enabled ({})",
                cli.otel_endpoint
            );
        }
        // D3.2/D3.3: a corrupt or unknown-version state file is quarantined
        // aside and the daemon starts fresh — unreadable state never blocks
        // startup. A readable state is REBUILT (D3.5): layout and content are
        // restored, and every pane's process is new — the original processes
        // died with the previous server, which is stated rather than papered
        // over.
        // ENH-039: --pane-endpoints wires the pane-endpoint channel between the
        // factory (which binds each pane's hook-only socket) and the server
        // (which serves the connections the endpoints accept).
        let (pane_endpoint_tx, pane_endpoint_rx) = if eff.pane_endpoints {
            let (tx, rx) = par_mux::mux::server::pane_endpoint_channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        // One factory serves both fresh and restored trees, so every pane gets
        // the same env contract. PAR_MUX_BIN is this executable: only the binary
        // knows it — in library code current_exe() names the embedding process.
        // One budget serves the whole daemon: every factory the closure
        // builds (fresh tree or restore) draws from the same reservation.
        // A zero budget (the default) builds none, so panes carry no grant
        // and a restore keeps each pane's saved depth.
        let scrollback_budget = (eff.scrollback_budget_cells > 0).then(|| {
            std::sync::Arc::new(par_mux::mux::pane::ScrollbackBudget::new(
                eff.scrollback_budget_cells,
            ))
        });
        let factory = || par_mux::mux::pane::ShellPaneFactory {
            scrollback_lines: Some(eff.scrollback_lines),
            scrollback_budget: scrollback_budget.clone(),
            socket_path: Some(path.to_string_lossy().into_owned()),
            bin_path: std::env::current_exe()
                .ok()
                .map(|exe| exe.to_string_lossy().into_owned()),
            pane_endpoint_tx: pane_endpoint_tx.clone(),
            expose_control_socket: eff.expose_control_socket,
            xterm_resize_reflow: eff.xterm_resize_reflow,
            ..Default::default()
        };
        // Before the restore, which spawns every saved pane: under the
        // inherited soft limit (256 from launchd or the Dock) a large tree
        // would come back partly dead.
        #[cfg(unix)]
        par_mux::mux::server::raise_nofile_soft_limit();
        // Reclaim crash leftovers before the restore binds any endpoint, so
        // the endpoint cap counts only live ones (ENH-039). Run after it, the
        // sweep probes this daemon's own endpoints, 150 ms each, and fills
        // the connection queue nothing drains yet.
        if eff.pane_endpoints {
            par_mux::mux::server::sweep_pane_endpoint_remnants(&path);
        }
        let restored = match par_mux::mux::persist::load_or_quarantine(&state_path) {
            par_mux::mux::persist::Loaded::Fresh => None,
            par_mux::mux::persist::Loaded::State(mut state) => {
                if let Some(pane) = restore_pane {
                    restore_pane_as_shell(&mut state, pane);
                }
                match par_mux::mux::tree::MuxTree::from_persist_state_with_policy(
                    &state,
                    Box::new(factory()),
                    par_mux::mux::config::daemon_exit_action()
                        != par_mux::mux::config::ExitAction::Remove,
                    &par_mux::mux::config::daemon_agent_append(),
                    &par_mux::mux::config::daemon_agent_resume_prompt(),
                ) {
                    Ok(tree) => Some(tree),
                    Err(err) => {
                        log::warn!(
                            "par-mux: state restore failed ({err}); quarantining and taking \
                             the recovery tiers"
                        );
                        match par_mux::mux::persist::quarantine_and_recover(
                            &state_path,
                            err.to_string(),
                        ) {
                            par_mux::mux::persist::Loaded::State(mut recovered) => {
                                if let Some(pane) = restore_pane {
                                    restore_pane_as_shell(&mut recovered, pane);
                                }
                                match par_mux::mux::tree::MuxTree::from_persist_state_with_policy(
                                    &recovered,
                                    Box::new(factory()),
                                    par_mux::mux::config::daemon_exit_action()
                                        != par_mux::mux::config::ExitAction::Remove,
                                    &par_mux::mux::config::daemon_agent_append(),
                                    &par_mux::mux::config::daemon_agent_resume_prompt(),
                                ) {
                                    Ok(tree) => Some(tree),
                                    Err(retry_err) => {
                                        par_mux::mux::persist::preserve_lastgood(&state_path);
                                        log::warn!(
                                            "par-mux: recovery-tier restore failed                                              ({retry_err}); starting fresh"
                                        );
                                        None
                                    }
                                }
                            }
                            par_mux::mux::persist::Loaded::Unmovable { from, reason } => {
                                return Err(state_unmovable(&from, &reason));
                            }
                            _ => None,
                        }
                    }
                }
            }
            par_mux::mux::persist::Loaded::Quarantined { .. } => None,
            par_mux::mux::persist::Loaded::Unmovable { from, reason } => {
                return Err(state_unmovable(&from, &reason));
            }
        };

        // bind refuses a path a live server already owns, so a racing auto-spawn
        // loses cleanly instead of stealing the socket.
        let tree =
            restored.unwrap_or_else(|| par_mux::mux::tree::MuxTree::new(Box::new(factory())));
        // Restart loudness: a fresh daemon that restored nothing used to
        // exit-when-empty without a trace anywhere. The pre-fork peek (above)
        // reported the save side on the terminal; this records the restore
        // side — including a populated save that failed to rebuild — in the
        // daemon log the fork points stderr at.
        if cli.restart && eff.exit_empty && tree.sessions().is_empty() {
            log::warn!("par-mux: restored tree is empty; daemon exiting (exit-when-empty)");
        }
        // Committed upload files persist for pane apps by design, so spool
        // files orphaned by a dead daemon linger until OS temp cleanup — which
        // is not guaranteed to ever run. Anything older than 24 h cannot be an
        // in-flight upload of a concurrently running daemon (the age guard is
        // the concurrency guard), so the startup sweep deletes it. Fail-open:
        // a sweep error logs and daemon start continues.
        let swept = par_mux::mux::uploads::sweep_stale_at_startup();
        if swept > 0 {
            log::info!("par-mux: startup sweep deleted {swept} stale upload spool file(s)");
        }
        // In place before the socket accepts, so no client sees a daemon that
        // SIGTERM would end without its final save. Not before the restore: a
        // hung one must still die by SIGTERM, and the panes it spawns inherit
        // the dispositions this process started with.
        #[cfg(unix)]
        install_signal_handlers()?;
        let mut server = match pane_endpoint_rx {
            Some(rx) => {
                par_mux::mux::MuxServer::bind_with_tree_and_pane_endpoints(&path, tree, rx)?
            }
            None => par_mux::mux::MuxServer::bind_with_tree(&path, tree)?,
        };
        // Publish the applied settings: `reload-config` diffs its re-read
        // against this copy (restart-required vs unchanged, per setting).
        // The copy carries the file it was resolved from so the reload
        // re-reads THAT path, not whatever the env resolves to later.
        server.set_config(std::sync::Arc::new(parking_lot::Mutex::new(eff.clone())));
        log::info!("par-mux listening on {}", path.display());

        // Discovery registry: publish this daemon under the same state base
        // its state file uses, so `--list-servers` finds it. Best-effort on
        // both ends — a registry failure must not stop serving, and a failed
        // unregister must not fail a clean shutdown.
        let registry_base = match eff.state_dir.as_str() {
            "" => default_registry,
            dir => std::path::PathBuf::from(dir),
        };
        if let Err(err) = par_mux::mux::discovery::register(&registry_base, &path) {
            log::warn!("par-mux: could not register in the server registry: {err}");
        }
        Ok(Serving {
            server,
            path,
            state_path,
            registry_base,
            otel_guard,
        })
    }
}

impl Serving {
    /// Serve until shutdown, then the teardown (registry unregister).
    fn serve(self) -> std::io::Result<std::process::ExitCode> {
        let Self {
            server,
            path,
            state_path,
            registry_base,
            otel_guard,
        } = self;
        // A clean SIGTERM saves on the way out (Task 3.5): the handler, in place
        // since before the bind, requests shutdown (async-signal-safe), the
        // accept loop notices, and run_persisting's final save captures every
        // completed mutation. Terminal-generated signals that would stop a daemon whose
        // panes outlive any one terminal are ignored instead (tmux does the
        // same on its server). kill -9 skips all of this and simply loses the
        // last window (D3.3 covers why that is acceptable). The handle is
        // per-instance (ARC-016) and published to the handler via OnceLock.
        #[cfg(unix)]
        publish_shutdown_signal(server.shutdown_signal());

        // Die-with-parent for programmatic spawners that ask for it (the
        // test harness sets PAR_MUX_DIE_WITH_PARENT at its single spawn
        // site): an interrupted gate run kills the test process but not
        // this foreground child, and an orphaned daemon holds its panes'
        // PTYs — measured 2026-11-01, 55 orphans exhausted the host's
        // pty supply. Poll getppid(): a reparent to 1 means the spawner
        // died; request the same clean shutdown the SIGTERM path uses
        // (final save, registry out). Panes die via PTY-master close, so
        // exiting frees their ttys without a per-pane sweep.
        #[cfg(unix)]
        if std::env::var_os("PAR_MUX_DIE_WITH_PARENT").is_some() {
            let shutdown = server.shutdown_signal();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    // SAFETY: getppid is a trivially safe syscall wrapper.
                    if unsafe { libc::getppid() } == 1 {
                        shutdown.request();
                        return;
                    }
                }
            });
        }

        update_cli::start_auto_update(&path);
        // The process exits after this: its pane drops would hold the state
        // lock past the successor's wait (see `try_run_persisting_in_place`).
        let server = std::mem::ManuallyDrop::new(server);
        let served = server.try_run_persisting_in_place(state_path);
        par_mux::mux::plugins::kill_running_hooks();
        // PM-041: a clean stop leaves no endpoint sockets behind — a
        // connected endpoint client can hold a PaneEndpoint clone past the
        // tree's drop window, skipping its Drop's unlink before process
        // exit. After kill-server served, every endpoint-named file beside
        // the control socket is this daemon's remnant; with none bound the
        // sweep is a no-op.
        par_mux::mux::server::sweep_pane_endpoints_at_shutdown(&path);
        // Registry entry out only AFTER the serve loop returns (the final save
        // has landed): a list-servers racing the shutdown must not see the
        // entry vanish while the socket can still answer. Best-effort — a
        // failed unlink must not fail a clean shutdown.
        if let Err(err) = par_mux::mux::discovery::unregister(&registry_base, &path) {
            log::warn!("par-mux: could not remove the registry entry: {err}");
        }
        // Flush the final metrics window before the guard drops (the drop
        // path can lose the race with process teardown — the streamer's
        // short-lived-smoke report).
        if let Some(guard) = &otel_guard {
            guard.shutdown();
        }
        served?;
        Ok(std::process::ExitCode::SUCCESS)
    }
}

/// What the successor of an in-pane restart reports once the stop worked.
#[cfg(unix)]
const HANDOVER_STOPPED: &str = "stopped";

/// The successor's end of the line back to the pane it left.
#[cfg(unix)]
struct HandoverReport(std::fs::File);

#[cfg(unix)]
impl HandoverReport {
    fn send(mut self, outcome: &str) {
        use std::io::Write as _;
        // The pane is normally gone by now, and then nobody is listening.
        let _ = self.0.write_all(outcome.as_bytes());
    }
}

#[cfg(unix)]
enum Handover {
    /// The process in the pane, with its exit code.
    Caller(std::process::ExitCode),
    /// The process that carries the restart on, outside the pane.
    Successor(HandoverReport),
}

/// Fork the process that finishes an in-pane restart into its own session,
/// logging to `log`. The caller stays until the stop is over: as a pane's own
/// command, leaving earlier would close the pane before the final save.
/// Must run while the process is single-threaded, and its main thread must
/// never have parked, as [`fork_daemon`] must: see there.
#[cfg(unix)]
fn hand_over(log: &std::path::Path) -> std::io::Result<Handover> {
    use nix::unistd::{fork, setsid, ForkResult};
    use std::io::Read as _;

    // Close-on-exec, so a successor that execs the app launcher lets go.
    let (read, write) = std::io::pipe()?;
    note!(
        "par-mux: restarting from inside a pane; the restart continues in the background, \
         logging to {}",
        log.display()
    );
    // SAFETY: no serving thread exists yet (see the doc comment).
    match unsafe { fork() }.map_err(std::io::Error::from)? {
        ForkResult::Child => {
            drop(read);
            setsid().map_err(std::io::Error::from)?;
            // Before anything prints: the pane's terminal is about to go.
            service_stdio(Some(log))?;
            let write = std::os::fd::OwnedFd::from(write);
            Ok(Handover::Successor(HandoverReport(write.into())))
        }
        ForkResult::Parent { .. } => {
            drop(write);
            let mut outcome = String::new();
            std::io::BufReader::new(read).read_to_string(&mut outcome)?;
            if outcome == HANDOVER_STOPPED {
                return Ok(Handover::Caller(std::process::ExitCode::SUCCESS));
            }
            note!("par-mux: restart failed: {outcome}; see {}", log.display());
            Ok(Handover::Caller(std::process::ExitCode::FAILURE))
        }
    }
}

/// Whether the roster names an agent in `pane`: restarting the daemon must not
/// cost an agent its pane.
#[cfg(unix)]
fn has_agent(path: &std::path::Path, pane: u32) -> bool {
    let row = format!("%{pane} ");
    ask(path, "list-agents")
        .is_ok_and(|reply| reply.ok && reply.body.iter().any(|line| line.starts_with(&row)))
}

/// Make the loaded `pane` come back as a plain shell. A pane an agent runs in
/// keeps its launch command.
fn restore_pane_as_shell(state: &mut par_mux::mux::PersistState, pane: u32) {
    state
        .sessions
        .iter_mut()
        .flat_map(|session| &mut session.windows)
        .flat_map(|window| &mut window.panes)
        .filter(|saved| {
            saved.id == pane && saved.agent_session.is_none() && saved.agent_launch_argv.is_none()
        })
        .for_each(|saved| {
            saved.spawn_command = None;
            saved.restore_start_command = false;
        });
}

/// [`restore_pane_as_shell`] in the state file, under the caller's claim on it.
#[cfg(target_os = "macos")]
fn restore_as_shell(
    _claim: &par_mux::mux::persist::StateLock,
    state_path: &std::path::Path,
    pane: u32,
) -> std::io::Result<()> {
    use std::io::Write as _;

    fn edit(value: &mut serde_json::Value, pane: u32) {
        match value {
            serde_json::Value::Object(map) => {
                let agent = ["agent_session", "agent_launch_argv"]
                    .iter()
                    .any(|key| map.get(*key).is_some_and(|value| !value.is_null()));
                if map.contains_key("spawn_command")
                    && map.get("id").and_then(serde_json::Value::as_u64) == Some(pane.into())
                    && !agent
                {
                    map.insert("spawn_command".into(), serde_json::Value::Null);
                    map.remove("restore_start_command");
                }
                map.values_mut().for_each(|child| edit(child, pane));
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(|i| edit(i, pane)),
            _ => {}
        }
    }

    let bytes = match std::fs::read(state_path) {
        // A new state directory has no pane to edit.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        read => read?,
    };
    // A deeply split layout nests past serde_json's default limit.
    let mut json = serde_json::Deserializer::from_slice(&bytes);
    json.disable_recursion_limit();
    let mut state: serde_json::Value = serde::Deserialize::deserialize(&mut json)?;
    edit(&mut state, pane);
    let dir = state_path.parent().unwrap_or(std::path::Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec(&state)?)?;
    file.as_file().sync_all()?;
    file.persist(state_path).map_err(|err| err.error)?;
    Ok(())
}

/// The outcome of [`fork_daemon`] for the caller.
#[cfg(unix)]
enum ForkOutcome {
    /// This is the original process; the detached child serves on its own.
    Parent,
    /// This is the detached child; it serves.
    Child,
}

/// Fork the serving daemon off the terminal it was typed into: the child
/// calls `setsid` and serves with stdin/stdout on `/dev/null` and stderr
/// on `stderr_log` (tmux's `daemon(1,0)` shape, with stderr kept); the
/// PARENT RETURNS — it waits for the socket and auto-attaches (the
/// herdr launch shape), or exits daemon-only under --no-attach. Unfixed,
/// `par-mux --restart NAME &` stayed in the shell's job, so closing that
/// terminal SIGHUP-killed the daemon and every pane with no save.
///
/// Must run while the process is still single-threaded (fork discipline);
/// everything before serve mode — argument parsing, the `--stop` half of
/// `--restart` — qualifies.
///
/// The main thread must also never have parked: on macOS the child inherits
/// its parker's semaphore, whose kernel port it cannot use, and dies at its
/// first park. Ask the daemon through [`off_main_thread`].
///
/// stderr goes to `stderr_log` (the daemon log beside the state file)
/// rather than `/dev/null`: after the fork nothing else carries the fresh
/// daemon's startup failures (bind, restore, exit-when-empty) anywhere the
/// caller can find them, and the terminal it was typed into may close at
/// any moment, so a terminal-attached stderr would risk EIO on every log
/// line once it does. A log that cannot be opened falls back to /dev/null.
#[cfg(unix)]
fn fork_daemon(stderr_log: Option<&std::path::Path>) -> std::io::Result<ForkOutcome> {
    use nix::unistd::{fork, setsid, ForkResult};
    use std::io::Write as _;

    // Flush the stop-phase report lines before the fork duplicates buffers.
    let _ = std::io::stderr().flush();
    // SAFETY: the caller runs this before serve mode spawns any thread (see
    // the doc comment), so the child inherits a single-threaded process and
    // may call non-async-signal-safe functions.
    match unsafe { fork() }.map_err(std::io::Error::from)? {
        ForkResult::Parent { .. } => Ok(ForkOutcome::Parent),
        ForkResult::Child => {
            // The daemon now leads its own session, no controlling tty.
            setsid().map_err(std::io::Error::from)?;
            service_stdio(stderr_log)?;
            Ok(ForkOutcome::Child)
        }
    }
}

/// Point a serving daemon's standard descriptors where no terminal owns
/// them: stdin and stdout on `/dev/null`, stderr on `stderr_log` (append,
/// so a restart appends to the previous daemon's record; `/dev/null` when
/// it cannot be opened — the reason is in [`fork_daemon`]'s doc comment).
/// The forked child runs it after `setsid`; a launchd job's in-place
/// instance runs it instead of the fork.
/// Creates the daemon log's directory owner-only (0700) whatever the umask
/// (PM-018): it is usually the first creator of the state tree, so a mode
/// chosen here is the mode of the tree's root.
#[cfg(unix)]
fn create_log_dir(dir: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(unix)]
fn service_stdio(stderr_log: Option<&std::path::Path>) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;

    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    let fd = null.as_raw_fd();
    for target in [0, 1] {
        // libc rather than nix::unistd: nix 0.31 no longer ships dup2.
        // SAFETY: `fd` is the open /dev/null handle `null` owns for this
        // whole function, and 0-1 are the standard descriptors.
        if unsafe { libc::dup2(fd, target) } == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // The log's parent (the state dir) may not exist yet — create it rather
    // than silently losing the log.
    if let Some(parent) = stderr_log.and_then(std::path::Path::parent) {
        let _ = create_log_dir(parent);
    }
    let log = stderr_log.and_then(|log_path| {
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(log_path).ok()
    });
    // Borrowed: the owner must outlive the dup2, or the descriptor is
    // closed before it is duplicated.
    let target = match &log {
        Some(file) => file.as_raw_fd(),
        None => fd,
    };
    // SAFETY: `target` is an open descriptor (`file` or `null`) its owner
    // keeps alive for this whole function, and 2 is stderr.
    if unsafe { libc::dup2(target, 2) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The installed Par-mux.app wrapper's launcher, when a daemon start
/// should hand off to it: the launcher exists, the running binary is not
/// itself inside that bundle (a wrapper must never hand off to itself),
/// and the operator has not opted out with
/// `PAR_MUX_NO_APP_WRAPPER=1`. `exe` and `app_root` are injectable so the
/// tests can build both sides; the serve path passes `current_exe()` and
/// the fixed `/Applications/Par-mux.app`.
#[cfg(target_os = "macos")]
pub(super) fn app_handoff_launcher(
    exe: &std::path::Path,
    app_root: &std::path::Path,
    no_wrapper: bool,
) -> Option<std::path::PathBuf> {
    if no_wrapper {
        return None;
    }
    let app_root = app_root.canonicalize().ok()?;
    let launcher = app_root.join("Contents/MacOS/Par-mux");
    if !launcher.is_file() {
        return None;
    }
    let exe = exe.canonicalize().ok()?;
    if exe.starts_with(&app_root) {
        return None;
    }
    Some(launcher)
}

/// The launchd job (label `com.paulrobello.par-mux`, installed with the
/// Par-mux.app deploy) supervises the default daemon in-process through
/// the bundle launcher (`par-mux --foreground --no-attach`), so the job's
/// PID is the serving daemon and panes inherit the bundle's TCC grants
/// from the launchd-rooted ancestry. A daemon forked from a
/// terminal-rooted chain cannot hold those grants — pane LAN access dies
/// and macOS re-prompts (card 01a1b21b).
#[cfg(target_os = "macos")]
const LAUNCHD_JOB_LABEL: &str = "com.paulrobello.par-mux";

/// The label of the launchd job a start consults. launchd names the service
/// it started a process as in `XPC_SERVICE_NAME`: when that is the installed
/// job's label, or one namespaced under it (`<label>.<name>`), the process
/// belongs to THAT job and consults it — never the installed one. Any other
/// value (unset, another app's service, the sibling log-cap job, whatever a
/// pane inherits) leaves the installed job as the target.
#[cfg(target_os = "macos")]
pub(super) fn launchd_job_label(service: Option<&str>) -> String {
    match service {
        Some(service)
            if service == LAUNCHD_JOB_LABEL
                || service.starts_with(&format!("{LAUNCHD_JOB_LABEL}.")) =>
        {
            service.to_string()
        }
        _ => LAUNCHD_JOB_LABEL.to_string(),
    }
}

/// The job a start consults, as `launchctl` spells it (`gui/<uid>/<label>`).
#[cfg(target_os = "macos")]
fn launchd_job_spec() -> String {
    let service = std::env::var("XPC_SERVICE_NAME").ok();
    // SAFETY: getuid takes no arguments and cannot fail.
    let uid = unsafe { libc::getuid() };
    format!("gui/{uid}/{}", launchd_job_label(service.as_deref()))
}

/// What `launchctl print <job>` says about a job.
#[cfg(target_os = "macos")]
#[derive(Debug)]
pub(super) enum LaunchdJob {
    /// Not loaded in the caller's gui domain, or launchd could not say (a
    /// missing launchctl, a failed probe): the start degrades to the app
    /// hand-off / bare fork.
    NotLoaded,
    /// Loaded; `instance` is the process launchd runs as the job, `None`
    /// while it runs nobody.
    Loaded { instance: Option<u32> },
}

#[cfg(target_os = "macos")]
impl LaunchdJob {
    /// launchd runs THIS process as the job.
    fn runs_this_process(&self) -> bool {
        matches!(self, Self::Loaded { instance: Some(pid) } if *pid == std::process::id())
    }
}

/// Whether the launchd restart route may run from this process: the job is
/// loaded, and launchd does not run THIS process as it — its own instance
/// would be killed by its own kickstart, mid-route.
#[cfg(target_os = "macos")]
pub(super) fn restart_routes_through_job(job: &LaunchdJob, adopted_state_dir: bool) -> bool {
    // An adopted directory is safe with the job only when the job is what
    // runs now, so that its command line already leads there.
    let idle = matches!(job, LaunchdJob::Loaded { instance: None });
    matches!(job, LaunchdJob::Loaded { .. })
        && !job.runs_this_process()
        && !(adopted_state_dir && idle)
}

/// How a `--restart` of the default instance brings the daemon back.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
pub(super) enum RestartRoute {
    /// Stop, then `launchctl kickstart -k`.
    Job,
    /// The legacy stop and detach.
    Bare,
    /// Nothing is stopped: neither route can serve what was asked.
    Refuse,
}

#[cfg(target_os = "macos")]
fn restart_route(
    job: &LaunchdJob,
    adopted: bool,
    flag_state: Option<&std::path::Path>,
    running_state: Option<&std::path::Path>,
) -> RestartRoute {
    // Resolved, so two spellings of one directory (/tmp, /private/tmp) match.
    let resolved = |path: &std::path::Path| path.canonicalize().unwrap_or(path.to_path_buf());
    let own_dir = flag_state.map(|flag| running_state.map(resolved) == Some(resolved(flag)));
    // Under KeepAlive a bare stop would have launchd start its own instance
    // beside the daemon on the new directory.
    let job_runs_another =
        matches!(job, LaunchdJob::Loaded { instance: Some(_) }) && !job.runs_this_process();
    if own_dir == Some(false) && job_runs_another {
        return RestartRoute::Refuse;
    }
    if own_dir != Some(false) && restart_routes_through_job(job, adopted || own_dir == Some(true)) {
        RestartRoute::Job
    } else {
        RestartRoute::Bare
    }
}

/// Ask launchd about `job`. Best-effort, like the loaded probe it replaces:
/// any failure reads as not loaded.
#[cfg(target_os = "macos")]
fn launchd_job(job: &str) -> LaunchdJob {
    let probe = par_mux::mux::subprocess::output(
        std::process::Command::new("launchctl")
            .arg("print")
            .arg(job)
            .stderr(std::process::Stdio::null()),
    );
    match probe {
        Ok(output) if output.status.success() => LaunchdJob::Loaded {
            instance: launchd_instance_pid(&String::from_utf8_lossy(&output.stdout)),
        },
        _ => LaunchdJob::NotLoaded,
    }
}

/// The process launchd runs as the job, from `launchctl print <job>`'s
/// `pid = N` line. An idle job prints no such line.
#[cfg(target_os = "macos")]
pub(super) fn launchd_instance_pid(print: &str) -> Option<u32> {
    print.lines().find_map(|line| {
        line.trim()
            .strip_prefix("pid = ")
            .and_then(|pid| pid.trim().parse().ok())
    })
}

/// What a fresh default start does about its loaded launchd job.
#[cfg(target_os = "macos")]
#[derive(Debug, PartialEq)]
pub(super) enum JobHandoff {
    /// launchd runs another process as the job, or none: `launchctl
    /// kickstart -k` hands the start to the job.
    Kickstart,
    /// launchd runs THIS process as the job, so it serves in place. A
    /// kickstart would kill it, KeepAlive would relaunch it into the same
    /// decision, and the job would spin once per throttle interval.
    ServeInPlace,
}

#[cfg(target_os = "macos")]
pub(super) fn job_handoff(instance: Option<u32>, self_pid: u32) -> JobHandoff {
    if instance == Some(self_pid) {
        JobHandoff::ServeInPlace
    } else {
        JobHandoff::Kickstart
    }
}

/// Decide whether a fresh non-foreground daemon start may hand off to the
/// installed Par-mux.app launchd job (card 01a1b21b) instead of forking a
/// detached orphan: only the default instance (default socket, unpinned
/// state dir) is the job's supervised target; the wrapper marker, a pinned
/// state dir, or the PAR_MUX_NO_LAUNCHD=1 opt-out keeps the bare fork.
/// Returns the job spec (`gui/<uid>/<label>`).
#[cfg(target_os = "macos")]
pub(super) fn launchd_handoff_job(
    target_socket: &std::path::Path,
    state_dir_pinned: bool,
    in_app_wrapper: bool,
    opt_out: bool,
) -> Option<String> {
    if opt_out || in_app_wrapper || state_dir_pinned {
        return None;
    }
    if target_socket != par_mux::mux::ipc::default_socket_path("default") {
        return None;
    }
    Some(launchd_job_spec())
}

/// The launchd restart route's target gate: only the default instance can
/// be the com.paulrobello.par-mux job's supervised target (the same gate
/// as the fresh-start handoff), so a non-default socket is never
/// launchd-managed and its `--restart` always keeps the bare-fork path.
#[cfg(target_os = "macos")]
pub(super) fn launchd_restart_job(target_socket: &std::path::Path) -> Option<String> {
    if target_socket != par_mux::mux::ipc::default_socket_path("default") {
        return None;
    }
    Some(launchd_job_spec())
}

/// The daemon's build stamp (`version` reply body), or `None` when the
/// daemon does not answer. Used by the launchd restart route's
/// changed-daemon verify; kept protocol-shaped like `stop_daemon`'s
/// reply reader so a refusal or an empty block reads as `None`, never as
/// a false "unchanged" match.
#[cfg(target_os = "macos")]
fn query_daemon_stamp(path: &std::path::Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Write};
    let deadline = std::time::Instant::now() + par_mux::mux::client::REPLY_TIMEOUT;
    let stream = par_mux::mux::ipc::connect_local_stream_bounded(path, deadline).ok()?;
    let mut writer = interprocess::TryClone::try_clone(&stream).ok()?;
    writeln!(writer, "version").ok()?;
    writer.flush().ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line.starts_with("%error") || line.starts_with("%end") {
            return None;
        }
        if !line.trim().is_empty() {
            return Some(line.trim().to_string());
        }
    }
}

/// An ordinary detached start claims the state before it forks (PM-026).
/// Two starts on a cold socket used to fork a child each; the loser sat
/// out the claim's retry window and took the state over once the winner
/// was stopped, so a stopped daemon came back by itself. While another
/// process holds the claim the starter waits for the live socket (the
/// other start's daemon, which it then attaches to instead of forking)
/// or for the claim itself (a stopping daemon's handoff). `Ok(None)`
/// means fork nothing. The wait is the launcher's readiness deadline: a
/// winner still restoring under load must not turn the other starts away.
#[cfg(unix)]
fn claim_for_detached_start(
    state_path: &std::path::Path,
    socket_is_live: impl Fn() -> bool,
    wait: std::time::Duration,
) -> std::io::Result<Option<par_mux::mux::persist::StateLock>> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        match par_mux::mux::persist::try_acquire_state_lock(state_path) {
            Ok(lock) => return Ok(Some(lock)),
            Err(err) if err.kind() != std::io::ErrorKind::WouldBlock => {
                return Err(state_prepare_error(state_path, err));
            }
            Err(_) if socket_is_live() => return Ok(None),
            Err(_) if std::time::Instant::now() >= deadline => {
                return Err(par_mux::mux::persist::state_lock_refusal(state_path));
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

/// Whether the daemon on `path` answers `version` by `deadline`. A connect is
/// not enough: the socket is bound before the workers whose failure still ends
/// the daemon, and commands are served only after them. No `MuxClient`, whose
/// threads fail at the same process limit the workers do.
#[cfg(unix)]
fn is_ready(path: &std::path::Path, deadline: std::time::Instant) -> bool {
    use interprocess::local_socket::traits::Stream as _;
    use std::io::{BufRead as _, BufReader, Write as _};
    let Ok(mut stream) = par_mux::mux::ipc::connect_local_stream_bounded(path, deadline) else {
        return false;
    };
    // A zero timeout is refused by the socket.
    let left = deadline
        .saturating_duration_since(std::time::Instant::now())
        .max(std::time::Duration::from_millis(50));
    // macOS refuses a timeout once the peer has closed; that read cannot block.
    let _ = stream.set_recv_timeout(Some(left));
    if stream.write_all(b"version\n").is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return false,
            Ok(_) if line.starts_with("%end") => return true,
            Ok(_) if line.starts_with("%error") => return false,
            // Notifications ahead of the reply do not stretch the deadline.
            Ok(_) if std::time::Instant::now() >= deadline => return false,
            Ok(_) => {}
        }
    }
}

/// Wait for a new detached daemon to answer before using the attach-or-exit
/// path. Startup failures after the fork are recorded in the daemon log.
#[cfg(unix)]
fn run_detached_parent(
    cli: &Cli,
    path: &std::path::Path,
    state_path: &std::path::Path,
    state_dir_pinned: bool,
) -> std::io::Result<std::process::ExitCode> {
    let deadline = std::time::Instant::now() + READY_DEADLINE;
    let mut ready = false;
    while std::time::Instant::now() < deadline {
        if is_ready(path, deadline) {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !ready {
        // --restart keeps its fire-and-forget contract: a serve failure
        // after the fork is the daemon log's news (the contract
        // cli_restart_surfaces_a_fresh_daemon_startup_failure pins), and a
        // healthy restart still lands in the attach below. A plain start
        // is the caller's primary intent, so it fails loudly instead.
        let note = format!(
            "the daemon did not become ready on {} within 10s; see {}",
            path.display(),
            daemon_log_path(state_path, state_dir_pinned).display()
        );
        if cli.restart {
            note!("par-mux: {note}");
            return Ok(std::process::ExitCode::SUCCESS);
        }
        return Err(std::io::Error::other(note));
    }
    attach_to_ready_daemon(cli, path)
}

#[cfg(unix)]
fn attach_to_ready_daemon(
    cli: &Cli,
    path: &std::path::Path,
) -> std::io::Result<std::process::ExitCode> {
    note!("par-mux: daemon running on {}", path.display());
    if cli.no_attach {
        return Ok(std::process::ExitCode::SUCCESS);
    }
    // SAFETY: isatty takes no arguments and cannot fail.
    #[cfg(unix)]
    if unsafe { libc::isatty(0) } != 1 {
        return Ok(std::process::ExitCode::SUCCESS);
    }
    #[cfg(all(unix, feature = "attach"))]
    {
        use std::os::unix::process::CommandExt as _;
        let exe = std::env::current_exe()?;
        // exec(2) replaces this process on success; the returned error is
        // only the exec failure itself.
        let err = std::process::Command::new(exe)
            .arg("attach")
            .arg("--socket")
            .arg(path)
            .exec();
        Err(err)
    }
    #[cfg(all(unix, not(feature = "attach")))]
    {
        note!("par-mux: {}", crate::dispatch::attach_unavailable_message());
        Ok(std::process::ExitCode::from(2))
    }
    #[cfg(not(unix))]
    {
        note!(
            "par-mux: daemon running on {} (auto-attach unavailable here)",
            path.display()
        );
        Ok(std::process::ExitCode::SUCCESS)
    }
}

/// The detached daemon's stderr log. The default instance (no pinned
/// state dir, state file `par-mux-default.state.json`) logs to the file the
/// Par-mux.app launcher and launchd write, `~/Library/Logs/par-mux/daemon.log`
/// on macOS (`daemon.log` beside the state file elsewhere), so a `--restart`
/// self-relaunch keeps appending to its predecessor's log instead of forking
/// stderr to a sibling file nobody tails. Every other instance, and any
/// explicit state dir, logs beside its state file as `<state>.log`, so test
/// and side daemons never touch the default log. After daemonize the
/// terminal the command was typed into may be gone, so a `--restart` whose
/// serving half fails leaves its reason here. On Windows restart serves
/// in-process and keeps the caller's stderr, so the log is only written on
/// Unix.
fn daemon_log_path(state_path: &std::path::Path, state_dir_pinned: bool) -> std::path::PathBuf {
    let default_instance = !state_dir_pinned
        && state_path.file_name().and_then(|n| n.to_str()) == Some("par-mux-default.state.json");
    if default_instance {
        #[cfg(target_os = "macos")]
        if let Some(home) = dirs::home_dir() {
            return home.join("Library/Logs/par-mux/daemon.log");
        }
        if let Some(dir) = state_path.parent() {
            return dir.join("daemon.log");
        }
    }
    let mut name = state_path.as_os_str().to_os_string();
    name.push(".log");
    std::path::PathBuf::from(name)
}

/// The running server's per-instance shutdown request (ARC-016), published
/// for the signal handler. `OnceLock::get` is async-signal-safe: it loads one
/// atomic and never waits.
#[cfg(unix)]
static SHUTDOWN_SIGNAL: std::sync::OnceLock<par_mux::mux::server::ShutdownSignal> =
    std::sync::OnceLock::new();

/// A SIGTERM arrived, perhaps before there was a server to tell.
#[cfg(unix)]
static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Give the handler the server's shutdown request, and make one that arrived
/// before this. The fences pair with the handler's, which may run on another
/// thread: at least one side sees the other's store.
#[cfg(unix)]
fn publish_shutdown_signal(signal: par_mux::mux::server::ShutdownSignal) {
    let signal = SHUTDOWN_SIGNAL.get_or_init(|| signal);
    fence(Ordering::SeqCst);
    if SHUTDOWN_REQUESTED.load(Ordering::Relaxed) {
        signal.request();
    }
}

/// Minimal async-signal-safe handler: request shutdown and return. The
/// request stores the flag and writes one byte to the accept loop's wake
/// pipe, which ends the loop's wait at once; the flag alone would be seen
/// only at the loop's next look.
#[cfg(unix)]
extern "C" fn on_sigterm(_signum: i32) {
    SHUTDOWN_REQUESTED.store(true, Ordering::Relaxed);
    fence(Ordering::SeqCst);
    if let Some(signal) = SHUTDOWN_SIGNAL.get() {
        signal.request_from_signal_handler();
    }
}

/// Record a panic by thread and source location only. The default hook prints
/// the message, and a string-slicing panic quotes the string: in the daemon
/// that is terminal output, which may hold secrets, going into the log.
fn install_daemon_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write as _;
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let location = info
            .location()
            .map_or_else(|| "an unknown location".to_string(), ToString::to_string);
        // Not eprintln!: a failed write there would panic inside the hook.
        let _ = writeln!(
            std::io::stderr(),
            "par-mux: thread '{name}' panicked at {location} (message withheld)"
        );
    }));
}

/// Install the daemon's signal dispositions. SIGTERM requests the clean
/// shutdown (it wakes the accept loop through the server's wake pipe, so
/// no SA_RESTART subtleties are involved). A daemon whose clients and panes
/// outlive any one terminal must survive that terminal's signals. SIGHUP:
/// closing terminal; SIGINT/SIGQUIT: Ctrl-C / Ctrl-\; SIGTSTP: Ctrl-Z;
/// SIGALRM, SIGUSR1 and SIGUSR2: unused; SIGXFSZ: a save past `RLIMIT_FSIZE`
/// then fails with `EFBIG`. All of these are caught and dropped rather than
/// ignored: exec returns a caught signal to its default, so pane, hook and
/// helper processes keep theirs, while a signal ignored at a shell's start
/// cannot be trapped. Only SIGPIPE (a client socket closing mid-write) is
/// ignored: the daemon needs `EPIPE`, and the standard library resets it in
/// a child.
#[cfg(unix)]
fn install_signal_handlers() -> std::io::Result<()> {
    use nix::sys::signal::{self, SaFlags, SigAction, SigHandler};
    let shutdown = SigAction::new(
        SigHandler::Handler(on_sigterm),
        SaFlags::empty(),
        signal::SigSet::empty(),
    );
    // SAFETY: `on_sigterm` is async-signal-safe: atomic stores and loads and
    // one `write(2)`.
    unsafe { signal::sigaction(signal::SIGTERM, &shutdown) }.map_err(std::io::Error::other)?;
    let ignore = SigAction::new(
        SigHandler::SigIgn,
        SaFlags::empty(),
        signal::SigSet::empty(),
    );
    // SAFETY: SIG_IGN runs no handler code, so no signal-safety requirement
    // applies.
    unsafe { signal::sigaction(signal::SIGPIPE, &ignore) }.map_err(std::io::Error::other)?;
    extern "C" fn discard(_: libc::c_int) {}
    let caught = SigAction::new(
        SigHandler::Handler(discard),
        SaFlags::SA_RESTART,
        signal::SigSet::empty(),
    );
    for dropped in [
        signal::SIGHUP,
        signal::SIGINT,
        signal::SIGQUIT,
        signal::SIGALRM,
        signal::SIGTSTP,
        signal::SIGUSR1,
        signal::SIGUSR2,
        signal::SIGXFSZ,
    ] {
        // SAFETY: the handler does nothing, so it is async-signal-safe.
        unsafe { signal::sigaction(dropped, &caught) }.map_err(std::io::Error::other)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod detached_start_tests {
    use super::{claim_for_detached_start, config, Cli, DaemonLaunch, ForkOutcome};
    #[cfg(target_os = "macos")]
    use super::{restart_route, LaunchdJob, RestartRoute};
    use clap::Parser as _;
    use std::process::ExitCode;
    use std::time::Duration;

    /// A state file in a scratch directory and its claim's scratch window.
    fn unclaimed_state() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("cold.state.json");
        (dir, state)
    }

    /// PM-026: a start that finds the state claimed attaches to the
    /// holder's socket and forks nothing.
    #[test]
    fn a_claimed_state_attaches_to_the_live_socket_without_forking() {
        let (_dir, state) = unclaimed_state();
        let held = par_mux::mux::persist::acquire_state_lock(&state).unwrap();
        let started = std::time::Instant::now();
        let claim = claim_for_detached_start(&state, || true, Duration::from_secs(90)).unwrap();
        assert!(claim.is_none());
        // timing: relative to the 90 s claim budget.
        assert!(started.elapsed() < Duration::from_secs(30));
        drop(held);
    }

    #[test]
    fn an_unclaimed_state_is_taken_without_waiting() {
        let (_dir, state) = unclaimed_state();
        let started = std::time::Instant::now();
        let claim = claim_for_detached_start(&state, || false, Duration::from_secs(90)).unwrap();
        // timing: relative to the 90 s claim budget.
        assert!(started.elapsed() < Duration::from_secs(30));
        let _lock = claim.expect("the free claim is taken");
        let refused = par_mux::mux::persist::try_acquire_state_lock(&state).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::WouldBlock);
    }

    /// A daemon that stops mid-start releases the claim inside the window:
    /// the start takes the state over and may fork.
    #[test]
    fn a_claim_released_inside_the_window_is_taken_over() {
        let (_dir, state) = unclaimed_state();
        let held = par_mux::mux::persist::acquire_state_lock(&state).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        let claim = claim_for_detached_start(&state, || false, Duration::from_secs(5)).unwrap();
        releaser.join().unwrap();
        assert!(claim.is_some(), "the released claim is taken");
    }

    /// A holder that outlasts the window is refused by pid, so the starter
    /// neither forks nor waits for a socket nobody will bind.
    #[test]
    fn a_claim_held_past_the_window_is_refused_by_pid() {
        let (_dir, state) = unclaimed_state();
        let held = par_mux::mux::persist::acquire_state_lock(&state).unwrap();
        let err =
            claim_for_detached_start(&state, || false, Duration::from_millis(300)).unwrap_err();
        drop(held);
        assert!(
            err.to_string()
                .contains(&format!("pid {}", std::process::id())),
            "{err}"
        );
    }

    fn launch() -> DaemonLaunch {
        DaemonLaunch {
            restart_mark: None,
            cli: Cli::parse_from(["par-mux", "--no-attach"]),
            path: "/unused/pm-026.sock".into(),
            eff: config::resolve(&Default::default(), &Default::default()),
            state_dir_pinned: false,
            state_path: "/unused/pm-026.state.json".into(),
            default_registry: "/unused".into(),
            #[cfg(unix)]
            handed_over: false,
            restore_pane: None,
            #[cfg(unix)]
            daemon_env: None,
        }
    }

    #[test]
    fn detached_start_reuses_a_live_daemon_without_forking() {
        let exit = launch()
            .detach_phase(
                None,
                || true,
                |_| panic!("must not fork with a live daemon"),
            )
            .unwrap();
        assert_eq!(exit, Some(ExitCode::SUCCESS));
    }

    #[test]
    fn detached_start_without_a_live_daemon_can_fork() {
        let mut launch = launch();
        launch.cli.par_mux_in_app_wrapper = true;
        let exit = launch
            .detach_phase(None, || false, |_| Ok(ForkOutcome::Child))
            .unwrap();
        assert_eq!(exit, None);
    }

    #[test]
    fn detached_restart_does_not_reuse_a_live_daemon() {
        let mut launch = launch();
        launch.cli.par_mux_in_app_wrapper = true;
        launch.cli.restart = true;
        let exit = launch
            .detach_phase(Some("nested"), || true, |_| Ok(ForkOutcome::Child))
            .unwrap();
        assert_eq!(exit, None);
    }

    #[test]
    fn nested_detached_start_refuses_before_probing() {
        let err = launch()
            .detach_phase(
                Some("nested"),
                || panic!("must not probe from a disallowed nested start"),
                |_| panic!("must not fork from a disallowed nested start"),
            )
            .unwrap_err();
        assert_eq!(err.to_string(), "nested");
    }

    /// A launch as `run_daemon` builds it for `args`, with `state_dir` as the
    /// directory a flag, the config file or the running daemon settled.
    #[cfg(target_os = "macos")]
    fn restart_launch(args: &[&str], state_dir: &str) -> DaemonLaunch {
        let mut launch = launch();
        launch.cli = Cli::parse_from(args);
        launch.eff.state_dir = state_dir.to_string();
        launch.state_dir_pinned = !state_dir.is_empty();
        launch
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_app_hand_off_names_the_state_directory_once() {
        for (args, note) in [
            (&["par-mux", "--restart", "--state-dir", "/x"][..], "flag"),
            (
                &["par-mux", "--restart", "--state-dir=/x"][..],
                "joined flag",
            ),
            (&["par-mux", "--restart"][..], "adopted or configured"),
        ] {
            let launch = restart_launch(args, "/x");
            let user = args[1..].iter().map(std::ffi::OsString::from);
            let mut argv = vec![std::ffi::OsString::from("par-mux")];
            argv.extend(launch.app_handoff_args(user));
            let parsed = Cli::try_parse_from(&argv)
                .unwrap_or_else(|err| panic!("{note}: {argv:?} does not parse: {err}"));
            assert_eq!(
                parsed.state_dir.as_deref(),
                Some(std::path::Path::new("/x")),
                "{note}"
            );
        }
    }

    /// A job kickstarts with its own command line, so a `--state-dir` naming
    /// anything but the running daemon's directory never reaches it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_state_dir_flag_never_routes_through_a_job_that_would_drop_it() {
        let other = Some(std::process::id().wrapping_add(1));
        let running_job = LaunchdJob::Loaded { instance: other };
        let idle_job = LaunchdJob::Loaded { instance: None };
        let own = std::path::Path::new("/s/own/par-mux/default.state.json");
        let new = std::path::Path::new("/s/new/par-mux/default.state.json");
        let route = |job, flag, running| restart_route(job, false, flag, running);

        assert_eq!(
            route(&running_job, Some(new), Some(own)),
            RestartRoute::Refuse
        );
        // The daemon did not say which directory it uses.
        assert_eq!(route(&running_job, Some(new), None), RestartRoute::Refuse);
        assert_eq!(route(&idle_job, Some(new), Some(own)), RestartRoute::Bare);
        assert_eq!(route(&idle_job, Some(new), None), RestartRoute::Bare);
        // The running daemon's own directory follows the adopted rule.
        assert_eq!(route(&running_job, Some(own), Some(own)), RestartRoute::Job);
        assert_eq!(route(&idle_job, Some(own), Some(own)), RestartRoute::Bare);
        // No flag: unchanged.
        assert_eq!(route(&running_job, None, None), RestartRoute::Job);
        assert_eq!(route(&idle_job, None, None), RestartRoute::Job);
        assert_eq!(
            route(&LaunchdJob::NotLoaded, Some(new), Some(own)),
            RestartRoute::Bare
        );
    }

    /// The app hand-off re-runs `--restart` after the old daemon stopped;
    /// choosing a route again could refuse, or kickstart over the directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_restart_already_handed_to_the_app_wrapper_skips_the_job_route() {
        let launch = restart_launch(&["par-mux", "--par-mux-in-app-wrapper", "--restart"], "/x");
        assert!(launch.restart_skips_job());
        assert!(!restart_launch(&["par-mux", "--restart"], "").restart_skips_job());
    }
}

#[cfg(all(test, unix))]
mod signal_tests {
    use super::install_signal_handlers;

    /// r4-daemon-06: a hook can trap the terminal signals the daemon
    /// survives. A signal ignored at a shell's start cannot be trapped.
    #[test]
    fn a_child_of_the_daemon_can_trap_the_terminal_signals() {
        install_signal_handlers().expect("install the daemon dispositions");
        let script = "trap 'echo HUP' HUP; trap 'echo INT' INT; trap 'echo QUIT' QUIT; \
                      trap 'echo ALRM' ALRM; \
                      kill -HUP $$; kill -INT $$; kill -QUIT $$; kill -ALRM $$; \
                      grep SigIgn /proc/$$/status 2>/dev/null || true";
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .output()
            .expect("sh runs");
        let text = String::from_utf8_lossy(&out.stdout);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.get(..4),
            Some(&["HUP", "INT", "QUIT", "ALRM"][..]),
            "{text}"
        );
        if cfg!(target_os = "linux") {
            let mask = lines[4].split_whitespace().nth(1).expect("mask");
            let mask = u64::from_str_radix(mask, 16).expect("hex");
            for signum in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGALRM] {
                assert_eq!(mask & (1 << (signum - 1)), 0, "{signum} ignored: {text}");
            }
        }
    }

    /// The detached daemon must survive the invoking terminal hanging up:
    /// after [`install_signal_handlers`] every terminal-generated signal
    /// is discarded (ignored or caught) — execution simply continues past the
    /// raise — while SIGTERM reaches the clean-shutdown handler (which,
    /// with the shutdown handle unset in tests, only notes the request and
    /// returns). This is the SIGHUP half of the detached-start contract:
    /// closing the ssh session that started the daemon must not kill it.
    /// The user and alarm signals are discarded too: each used to
    /// terminate the daemon outright, with no final save.
    #[test]
    fn terminal_generated_signals_are_ignored_and_sigterm_shuts_down() {
        use nix::sys::signal;
        install_signal_handlers().expect("install the daemon dispositions");
        for signum in [
            signal::SIGHUP,
            signal::SIGINT,
            signal::SIGQUIT,
            signal::SIGPIPE,
            signal::SIGTSTP,
            signal::SIGUSR1,
            signal::SIGUSR2,
            signal::SIGALRM,
            signal::SIGXFSZ,
        ] {
            // SAFETY: raise takes only the signal number and cannot fail
            // for a delivered, ignored signal.
            let raised = unsafe { libc::raise(signum as i32) };
            assert_eq!(
                raised, 0,
                "signal {signum} must be ignored after install (raise returned {raised})"
            );
        }
        // SAFETY: raise takes only the signal number; the handler is the
        // async-signal-safe store-or-return of on_sigterm.
        let term = unsafe { libc::raise(signal::SIGTERM as i32) };
        assert_eq!(term, 0, "SIGTERM must reach its handler and return");
    }
}

#[cfg(all(test, unix))]
mod log_dir_tests {
    use super::create_log_dir;

    /// PM-037: the state-prepare failure names the directory, the state
    /// file, and the flag — never a bare OS error.
    #[test]
    fn a_state_prepare_failure_names_the_directory_and_the_flag() {
        use super::state_prepare_error;
        let base = tempfile::tempdir().unwrap();
        let state = base.path().join("ro").join("st").join("par-mux.state.json");
        let err = state_prepare_error(&state, std::io::Error::from_raw_os_error(13));
        let text = err.to_string();
        assert!(
            text.contains(base.path().join("ro").join("st").to_str().unwrap()),
            "{text}"
        );
        assert!(text.contains("--state-dir"), "{text}");
        assert!(text.contains("the state file would be"), "{text}");
    }
    use std::os::unix::fs::PermissionsExt;

    /// PM-018: the first creator of the state tree makes every new
    /// directory owner-only, including the levels above the log's parent
    /// (the mode is explicit, not inherited from the process umask).
    #[test]
    fn the_log_directory_and_its_new_parents_are_owner_only() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("state").join("par-mux");
        create_log_dir(&dir).unwrap();
        for level in [base.path().join("state"), dir] {
            let mode = std::fs::metadata(&level).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", level.display());
        }
    }
}

/// A listener that stopped accepting with its backlog full. Linux only, where
/// a connect to it blocks; macOS refuses it.
#[cfg(all(test, target_os = "linux"))]
pub(super) mod full_backlog {
    use par_mux::mux::ipc::connect_local_stream_bounded;
    use std::os::fd::AsRawFd as _;
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    /// Keep the result alive: dropping it frees the backlog.
    pub fn listener(path: &std::path::Path) -> (UnixListener, Vec<par_mux::mux::LocalStream>) {
        let listener = UnixListener::bind(path).unwrap();
        // SAFETY: listen(2) again on the live listener only shrinks its backlog.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let mut held = Vec::new();
        loop {
            match connect_local_stream_bounded(path, Instant::now() + Duration::from_millis(100)) {
                Ok(stream) => held.push(stream),
                Err(err) => {
                    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
                    return (listener, held);
                }
            }
            assert!(held.len() < 8, "the backlog never filled");
        }
    }
}

#[cfg(all(test, unix))]
mod ready_tests {
    use super::is_ready;
    use interprocess::local_socket::traits::Listener as _;
    use std::io::{BufRead as _, Write as _};
    use std::time::{Duration, Instant};

    /// r5-daemon-08: the listener is bound before the daemon's workers start,
    /// so only an answered command shows a daemon that serves.
    #[test]
    fn only_an_answered_version_is_ready() {
        let base = tempfile::tempdir().unwrap();
        for (name, answer, ready) in [
            ("silent", None, false),
            ("closes", Some(""), false),
            ("refuses", Some("%begin 1 1 1\nno\n%error 1 1 1\n"), false),
            ("answers", Some("%begin 1 1 1\n0.1.0\n%end 1 1 1\n"), true),
        ] {
            let path = base.path().join(format!("{name}.sock"));
            let listener = par_mux::mux::bind_local_listener(&path).unwrap();
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let server = std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(listener.accept().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                match answer {
                    Some(answer) => reader.get_mut().write_all(answer.as_bytes()).unwrap(),
                    None => {
                        let _ = finished.recv_timeout(Duration::from_secs(120));
                    }
                }
            });
            // Only the silent server is meant to use up its window.
            let window = if answer.is_some() { 60 } else { 2 };
            let got = is_ready(&path, Instant::now() + Duration::from_secs(window));
            assert_eq!(got, ready, "{name}");
            drop(done);
            server.join().unwrap();
        }
    }
}

#[cfg(test)]
mod stop_daemon_tests {
    use super::{final_save_failure, socket_id, stop_daemon_within, Stop};

    #[cfg(unix)]
    #[test]
    fn a_sent_stop_is_waited_for_past_the_first_deadline() {
        use interprocess::local_socket::traits::Listener as _;
        use std::io::BufRead as _;
        use std::time::Duration;
        let base = tempfile::tempdir().unwrap();
        for (sent_in, closes) in [
            (Duration::from_secs(20), true),
            (Duration::from_millis(1200), false),
        ] {
            let path = base.path().join(format!("slow{closes}.sock"));
            let listener = par_mux::mux::bind_local_listener(&path).unwrap();
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let held = std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(listener.accept().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line, "kill-server\n");
                if closes {
                    // The daemon's stall, past the first deadline.
                    std::thread::sleep(Duration::from_millis(1500));
                    drop((reader, listener));
                } else {
                    let _ = finished.recv_timeout(Duration::from_secs(20));
                }
            });
            let stop = stop_daemon_within(&path, Duration::from_millis(500), sent_in, &|| None);
            drop(done);
            held.join().unwrap();
            if closes {
                assert_eq!(stop.unwrap(), Stop::Stopped { save_error: None });
            } else {
                let err = stop.unwrap_err().to_string();
                assert!(err.contains("did not exit within 1s"), "{err}");
                assert!(err.contains("still pending"), "{err}");
            }
        }
    }

    /// PM-003: a daemon that accepts the connection but never replies
    /// (SIGSTOPped, wedged) must not wedge `--stop`/`--restart` — the
    /// reply read shares the STOP_DEADLINE budget and expires with the
    /// canonical message instead of blocking forever.
    #[test]
    fn a_daemon_that_never_answers_does_not_wedge_the_stop() {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Listener as _;
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("wedged.sock");
        let listener = par_mux::mux::bind_local_listener(&path).unwrap();
        // Hold the connection open (never reply) for the duration.
        let (release, released) = std::sync::mpsc::channel::<()>();
        let held = std::thread::spawn(move || {
            let _conn = listener.accept().unwrap();
            let _ = released.recv_timeout(std::time::Duration::from_secs(90));
        });
        let started = std::time::Instant::now();
        let err = stop_daemon_within(
            &path,
            std::time::Duration::from_millis(700),
            std::time::Duration::from_millis(700),
            &|| None,
        )
        .expect_err("a wedged daemon must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(err.to_string().contains("did not exit within"));
        // timing: under the 10 s reply timeout a lost budget falls back to.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(8),
            "the call outlived its own budget: {:?}",
            started.elapsed()
        );
        // The peer still holds: the call ended on its own deadline.
        assert!(
            !held.is_finished(),
            "the call waited for the peer to hang up"
        );
        drop(release);
        held.join().unwrap();
    }

    /// A daemon that has stopped accepting, its backlog full: the stop and
    /// the exit poll end at their deadlines, and neither reads it as gone.
    /// Linux only, where such a connect blocks; macOS refuses it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_daemon_that_stopped_accepting_does_not_outlast_the_stop_deadline() {
        use super::mid_stop_connection_error;
        use std::time::{Duration, Instant};
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("full.sock");
        let _full = super::full_backlog::listener(&path);
        // Off this thread, so a connect that ignores its deadline fails the
        // test instead of hanging it.
        let (answer, answered) = std::sync::mpsc::channel();
        let probe = path.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            let wait = Duration::from_millis(500);
            let stop = stop_daemon_within(&probe, wait, wait, &|| None)
                .map_err(|err| (err.kind(), err.to_string()));
            let lost = mid_stop_connection_error(
                &probe,
                socket_id(&probe),
                Instant::now() + wait,
                std::io::ErrorKind::BrokenPipe.into(),
            )
            .map_err(|err| err.to_string());
            let _ = answer.send((stop, lost));
        });
        let (stop, lost) = answered
            .recv_timeout(std::time::Duration::from_secs(90))
            .expect("the stop ignored its deadline");
        // timing: under the 10 s reply timeout a lost budget falls back to.
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "the stop outlived its own budget: {:?}",
            started.elapsed()
        );
        let (kind, message) = stop.expect_err("a busy daemon is not \"not running\"");
        assert_eq!(kind, std::io::ErrorKind::TimedOut);
        assert!(message.contains("did not exit within"), "{message}");
        let message = lost.expect_err("a busy daemon is not gone");
        assert!(
            message.contains("closed the connection mid-stop"),
            "{message}"
        );
    }

    /// PM-018: a failed final save is carried to the stopper through the
    /// marker next to the socket; the stopper consumes it and the daemon's
    /// next bind clears a stale one.
    #[test]
    fn a_save_failed_marker_reaches_the_stopper() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("d.sock");
        let marker = par_mux::mux::server::save_failed_marker(&path);
        std::fs::write(
            &marker,
            "state file I/O failed: Permission denied (os error 13)\n",
        )
        .unwrap();
        let reason = final_save_failure(&path).expect("the marker names the save error");
        assert!(reason.contains("Permission denied"), "{reason}");
        assert!(!marker.exists(), "the marker is consumed once read");
        assert!(final_save_failure(&path).is_none(), "gone is gone");
    }

    /// PM-029: a stop whose kill-server is answered with the reader-limit
    /// refusal falls back to SIGTERM of the supplied pid, then reports the
    /// daemon stopped once the socket releases.
    #[cfg(unix)]
    #[test]
    fn a_stop_refused_at_capacity_falls_back_to_the_signal() {
        use interprocess::local_socket::traits::Listener as _;
        use std::io::Write as _;
        use std::process::Stdio;
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("cap.sock");
        let listener = par_mux::mux::bind_local_listener(&path).unwrap();
        let holder = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            writeln!(
                stream,
                "{{\"error\":\"daemon at max-active-readers (2); connection closed\"}}"
            )
            .unwrap();
            drop(stream);
            // The stand-in daemon releases its socket a beat later, so the
            // post-signal exit poll observes the release inside the window.
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(listener);
        });
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the stand-in daemon pid");
        let pid = child.id();
        let stopped = stop_daemon_within(
            &path,
            std::time::Duration::from_secs(6),
            std::time::Duration::from_secs(6),
            &|| Some(pid),
        )
        .expect("the stop reaches the signal fallback and succeeds");
        assert_eq!(stopped, Stop::Stopped { save_error: None });
        let status = child.wait().expect("reap the stand-in");
        assert!(
            !status.success() && status.code().is_none(),
            "SIGTERM killed the stand-in ({status})"
        );
        holder.join().unwrap();
    }

    /// A daemon that goes away while the stop is still waiting for its first
    /// line resets the connection: that is a stop, not an error.
    #[cfg(unix)]
    #[test]
    fn a_daemon_gone_before_the_first_read_is_a_stop() {
        use super::stop_on_connection;
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("going.sock");
        let listener = par_mux::mux::bind_local_listener(&path).unwrap();
        // Never accepted: closing the listener resets it.
        let stream = par_mux::mux::connect_local_stream(&path).unwrap();
        let id = socket_id(&path);
        let going = path.clone();
        let exit = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(listener);
            let _ = std::fs::remove_file(going);
        });
        let deadline_in = std::time::Duration::from_secs(6);
        let deadline = std::time::Instant::now() + deadline_in;
        let stopped = stop_on_connection(
            stream,
            id,
            &path,
            deadline,
            (deadline, deadline_in),
            &|| None,
        );
        assert_eq!(stopped.unwrap(), Stop::Stopped { save_error: None });
        exit.join().unwrap();
    }

    #[test]
    fn a_lost_connection_waits_for_the_successors_state_directory() {
        use super::running_state_dir;
        let soon = || std::time::Instant::now() + std::time::Duration::from_secs(5);
        let lost = || Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut answers = vec![Ok(Some("/s".to_string())), Ok(None), lost()];
        let dir = running_state_dir(|| answers.pop().unwrap(), soon()).unwrap();
        assert_eq!(dir.as_deref(), Some("/s"));
        // Nobody was ever there: no daemon, at once.
        assert_eq!(running_state_dir(|| Ok(None), soon()).unwrap(), None);
        // The successor never comes: refuse rather than guess.
        let mut first = true;
        let gone = running_state_dir(
            || {
                if std::mem::take(&mut first) {
                    lost()
                } else {
                    Ok(None)
                }
            },
            std::time::Instant::now(),
        );
        assert!(gone.is_err(), "{gone:?}");
    }

    /// The same refusal when the daemon has already closed the connection
    /// before the stop sets its read bound: macOS then refuses SO_RCVTIMEO
    /// with EINVAL, and the stop must still read the buffered refusal and
    /// reach the signal fallback (the race the test above loses under load).
    #[cfg(unix)]
    #[test]
    fn a_stop_refused_at_capacity_after_the_daemon_closed_still_signals() {
        use super::stop_on_connection;
        use interprocess::local_socket::traits::Listener as _;
        use std::io::Write as _;
        use std::process::Stdio;
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("cap-closed.sock");
        let listener = par_mux::mux::bind_local_listener(&path).unwrap();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            writeln!(
                stream,
                "{{\"error\":\"daemon at max-active-readers (2); connection closed\"}}"
            )
            .unwrap();
            drop(stream);
            closed_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(listener);
        });
        let stream = par_mux::mux::connect_local_stream(&path).unwrap();
        closed_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the stand-in daemon pid");
        let pid = child.id();
        let deadline_in = std::time::Duration::from_secs(6);
        let stopped = stop_on_connection(
            stream,
            socket_id(&path),
            &path,
            std::time::Instant::now() + deadline_in,
            (std::time::Instant::now() + deadline_in, deadline_in),
            &|| Some(pid),
        )
        .expect("a closed refusal still reaches the signal fallback");
        assert_eq!(stopped, Stop::Stopped { save_error: None });
        let status = child.wait().expect("reap the stand-in");
        assert!(
            !status.success() && status.code().is_none(),
            "SIGTERM killed the stand-in ({status})"
        );
        holder.join().unwrap();
    }

    /// PT-024: a lost connection (the winner's kill closed the daemon
    /// mid-flight) reads as success only when the daemon is really gone;
    /// a live peer that closed on us is a named error, and any other kind
    /// propagates untouched.
    #[test]
    fn a_lost_connection_mid_stop_resolves_by_whether_the_daemon_remains() {
        use super::mid_stop_connection_error;
        let base = tempfile::tempdir().unwrap();
        let gone = base.path().join("gone.sock");
        let soon = || std::time::Instant::now() + std::time::Duration::from_millis(200);
        let err = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let stopped = mid_stop_connection_error(&gone, socket_id(&gone), soon(), err)
            .expect("a lost connection with no daemon left is success");
        assert_eq!(stopped, Stop::Stopped { save_error: None });
        let live = base.path().join("live.sock");
        let _listener = par_mux::mux::bind_local_listener(&live).unwrap();
        let err = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let err = mid_stop_connection_error(&live, socket_id(&live), soon(), err)
            .expect_err("a live peer that closed mid-stop is a named error");
        assert!(
            err.to_string().contains("closed the connection mid-stop"),
            "the error names the loss: {err}"
        );
        let err = std::io::Error::other("unrelated");
        let err = mid_stop_connection_error(&gone, socket_id(&gone), soon(), err)
            .expect_err("an unrelated error propagates untouched");
        assert_eq!(err.to_string(), "unrelated");
    }
}

#[cfg(all(test, unix))]
mod linked_socket_tests {
    use super::linked_socket;

    #[test]
    fn a_dangling_link_resolves_only_when_asked() {
        let base = tempfile::tempdir().unwrap();
        let gone = base.path().join("gone.sock");
        let link = |name: &str, target: &std::path::Path| {
            let link = base.path().join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            link
        };
        let absolute = link("abs", &gone);
        let relative = link("rel", std::path::Path::new("gone.sock"));
        let chained = link("chain", std::path::Path::new("rel"));
        for path in [&absolute, &relative, &chained] {
            assert_eq!(linked_socket(path, true), Some(gone.clone()), "{path:?}");
            assert_eq!(linked_socket(path, false), None, "{path:?}");
        }
        // Not a link, so there is nothing to follow.
        assert_eq!(linked_socket(&gone, true), None);
        let file = base.path().join("file");
        std::fs::write(&file, "").unwrap();
        let to_file = link("to-file", &file);
        assert_eq!(linked_socket(&to_file, true), None);
        assert_eq!(linked_socket(&to_file, false), None);
    }
}

#[cfg(test)]
mod restart_marker_tests {
    use super::{mark_restart, marked_restart, restart_marker};

    #[cfg(unix)]
    #[test]
    fn another_spelling_of_the_same_directory_is_not_waited_for() {
        let base = tempfile::tempdir().unwrap();
        let socket = base.path().join("s.sock");
        let real = base.path().join("real");
        std::fs::create_dir_all(real.join("par-mux")).unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let _mark = mark_restart(&socket, link.to_str().unwrap()).unwrap();
        let state = par_mux::mux::persist::state_file_in(&real, &socket);
        let waited =
            super::await_marked_restart(&socket, &state, std::time::Duration::from_millis(1));
        assert!(!waited.unwrap());
    }

    /// A record nobody holds is a restart that ended: it never moves a later
    /// restart away from the default directory.
    #[test]
    fn a_restart_record_counts_only_while_its_writer_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("m.sock");
        let target = dir.path().to_string_lossy().into_owned();
        assert_eq!(marked_restart(&socket), None);
        let held = mark_restart(&socket, &target).expect("written");
        assert_eq!(marked_restart(&socket), Some(target.clone()));
        assert_eq!(marked_restart(&socket), Some(target));
        drop(held);
        assert!(restart_marker(&socket).exists());
        // A child that another test is spawning holds a copy of the lock
        // until it execs.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        while marked_restart(&socket).is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "a record nobody holds is still believed"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod panic_hook_tests {
    use super::run_daemon;
    use clap::Parser as _;

    /// Run in a child: the hook is process-wide, and the panic message must
    /// be looked for on the real stderr.
    #[test]
    fn a_daemon_panic_logs_the_location_and_not_the_message() {
        const CHILD: &str = "PAR_MUX_TEST_PANIC_CHILD";
        const MARKER: &str = "secret-terminal-output-7f3a";
        if let Some(dir) = std::env::var_os(CHILD).map(std::path::PathBuf::from) {
            // The real daemon start, stopped by a state directory that is a
            // file: the hook must be in place by then.
            let state = dir.join("not-a-directory");
            std::fs::write(&state, b"").expect("file");
            let socket = dir.join("panic.sock");
            let cli = super::super::Cli::try_parse_from([
                "par-mux".as_ref(),
                "--foreground".as_ref(),
                "--socket".as_ref(),
                socket.as_os_str(),
                "--state-dir".as_ref(),
                state.as_os_str(),
            ])
            .expect("parses");
            run_daemon(cli, socket).expect_err("the start fails");
            let _ = std::thread::Builder::new()
                .name("pty-reader".into())
                .spawn(|| panic!("byte index 3 is not a char boundary of `{MARKER}`"))
                .expect("thread spawns")
                .join();
            return;
        }
        let module = module_path!();
        let filter = format!(
            "{}::a_daemon_panic_logs_the_location_and_not_the_message",
            module.split_once("::").map_or(module, |(_, rest)| rest)
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([filter.as_str(), "--exact", "--nocapture"])
            .env(CHILD, dir.path())
            .env("HOME", dir.path())
            .env("PAR_MUX_CONFIG", dir.path().join("config.toml"))
            .env("PAR_MUX_NO_APP_WRAPPER", "1")
            .env_remove("PAR_MUX_SOCKET")
            .output()
            .expect("the child runs");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(log.contains("thread 'pty-reader' panicked at"), "{log}");
        assert!(log.contains("daemon.rs:"), "{log}");
        assert!(!log.contains(MARKER), "{log}");
    }
}
