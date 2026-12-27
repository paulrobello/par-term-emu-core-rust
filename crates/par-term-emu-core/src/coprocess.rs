//! Coprocess management for piping terminal output to external processes
//!
//! Coprocesses receive terminal output on their stdin and buffer their stdout
//! for API consumption. This enables log processing, filtering, and automation
//! without injecting data back into the PTY.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

/// Unique coprocess identifier
pub type CoprocessId = u64;

/// Policy for restarting a coprocess when it exits
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RestartPolicy {
    /// Never restart (default)
    #[default]
    Never,
    /// Always restart regardless of exit code
    Always,
    /// Restart only on non-zero exit code (or killed by signal)
    OnFailure,
}

/// Configuration for starting a coprocess
#[derive(Debug, Clone)]
pub struct CoprocessConfig {
    /// Command to execute
    pub command: String,
    /// Command arguments
    pub args: Vec<String>,
    /// Working directory (None = inherit)
    pub cwd: Option<String>,
    /// Additional environment variables
    pub env: HashMap<String, String>,
    /// Whether to copy terminal output to this coprocess's stdin. At most
    /// 1 MiB waits for a coprocess that reads slower than the terminal
    /// prints; output past that is dropped, and
    /// [`CoprocessManager::read_errors`] reports how much.
    pub copy_terminal_output: bool,
    /// Restart policy when the coprocess exits
    pub restart_policy: RestartPolicy,
    /// Delay in milliseconds before restarting
    pub restart_delay_ms: u64,
}

impl Default for CoprocessConfig {
    fn default() -> Self {
        Self {
            command: String::new(),
            args: Vec::new(),
            cwd: None,
            env: HashMap::new(),
            copy_terminal_output: true,
            restart_policy: RestartPolicy::Never,
            restart_delay_ms: 0,
        }
    }
}

/// Longest buffered line. A longer one is split, so output with no newline
/// cannot grow without bound.
const MAX_LINE_BYTES: usize = 1 << 20;
/// Byte cap of each stdout/stderr buffer; the oldest lines are dropped.
const MAX_BUFFER_BYTES: usize = 8 << 20;
/// Bytes queued for a coprocess that is not reading its stdin.
const MAX_STDIN_BYTES: usize = 1 << 20;
/// How long an exited coprocess may still be delivering output before it is
/// reported as not running. A grandchild can hold the pipes open for ever.
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// A run shorter than this waits at least `MIN_RESTART_DELAY` before its
/// restart, so a command that fails at once is not respawned in a tight loop.
const SHORT_RUN: Duration = Duration::from_secs(1);
const MIN_RESTART_DELAY: Duration = Duration::from_millis(200);
const SUPERVISE_INTERVAL: Duration = Duration::from_millis(100);
const STDIN_FULL: &str = "Write error: coprocess is not reading its stdin";

/// Serialises coprocess spawns: macOS has no atomic close-on-exec pipe, so
/// concurrent spawns can leak one child's pipe ends into another.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Lines read from a coprocess and not yet drained by the caller.
#[derive(Default)]
struct LineBuffer {
    lines: VecDeque<String>,
    bytes: usize,
}

impl LineBuffer {
    fn push(&mut self, line: String, max_lines: usize) {
        while !self.lines.is_empty()
            && (self.lines.len() >= max_lines || self.bytes + line.len() > MAX_BUFFER_BYTES)
        {
            if let Some(old) = self.lines.pop_front() {
                self.bytes -= old.len();
            }
        }
        self.bytes += line.len();
        self.lines.push_back(line);
    }

    fn drain(&mut self) -> Vec<String> {
        self.bytes = 0;
        std::mem::take(&mut self.lines).into_iter().collect()
    }
}

/// Length of the incomplete UTF-8 sequence at the end of `bytes`, if any.
fn unfinished_len(bytes: &[u8]) -> usize {
    let tail = bytes.utf8_chunks().last().map_or(&[][..], |c| c.invalid());
    match std::str::from_utf8(tail) {
        Err(e) if e.error_len().is_none() => tail.len(),
        _ => 0,
    }
}

/// Split `source` into lines, replacing invalid UTF-8, until it ends.
fn read_lines(source: impl Read, buffer: &Mutex<LineBuffer>, max_lines: usize) {
    let emit = |line: &mut Vec<u8>| {
        let text = String::from_utf8_lossy(line).into_owned();
        line.clear();
        buffer.lock().push(text, max_lines);
    };
    let mut reader = BufReader::new(source);
    let mut line = Vec::new();
    // Set after a split, so the newline ending a line of exactly the cap
    // does not add an empty one.
    let mut split = false;
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let newline = chunk.iter().position(|&b| b == b'\n');
        let wanted = newline.unwrap_or(chunk.len());
        let take = wanted.min(MAX_LINE_BYTES - line.len());
        line.extend_from_slice(&chunk[..take]);
        let ended = newline.is_some() && take == wanted;
        reader.consume(take + usize::from(ended));
        if ended {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if !(split && line.is_empty()) {
                emit(&mut line);
            }
            split = false;
        } else if line.len() >= MAX_LINE_BYTES {
            // An unfinished character starts the next part.
            let tail = line.split_off(line.len() - unfinished_len(&line));
            emit(&mut line);
            line = tail;
            split = true;
        }
    }
    if !line.is_empty() {
        emit(&mut line);
    }
}

/// The bounded hand-off to a coprocess's stdin writer thread, so that
/// neither the PTY reader nor a caller ever blocks on the pipe.
#[derive(Default)]
struct StdinQueue {
    state: Mutex<StdinState>,
    ready: Condvar,
}

#[derive(Default)]
struct StdinState {
    chunks: VecDeque<Vec<u8>>,
    /// Bytes queued or being written.
    bytes: usize,
    closed: bool,
    dropped: u64,
}

impl StdinQueue {
    fn push(&self, data: &[u8]) -> Result<(), String> {
        let mut state = self.state.lock();
        if state.closed {
            return Err("Write error: coprocess stdin is closed".to_string());
        }
        // An empty queue takes any size, so one large write still works.
        if state.bytes > 0 && state.bytes + data.len() > MAX_STDIN_BYTES {
            state.dropped += 1;
            // Once per run: the output rate is the terminal's.
            if state.dropped == 1 {
                log::warn!(
                    target: crate::debug::LOG_TARGET,
                    "[COPROCESS] dropping output: the coprocess is not reading its stdin \
                     ({MAX_STDIN_BYTES} bytes queued)"
                );
            }
            return Err(STDIN_FULL.to_string());
        }
        state.bytes += data.len();
        state.chunks.push_back(data.to_vec());
        self.ready.notify_one();
        Ok(())
    }

    fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.chunks.clear();
        let dropped = std::mem::take(&mut state.dropped);
        if dropped > 0 {
            log::warn!(
                target: crate::debug::LOG_TARGET,
                "[COPROCESS] run ended with {dropped} chunks dropped"
            );
        }
        self.ready.notify_one();
    }

    fn write_to(&self, mut pipe: impl Write) {
        loop {
            let chunk = {
                let mut state = self.state.lock();
                loop {
                    if state.closed {
                        return;
                    }
                    if let Some(chunk) = state.chunks.pop_front() {
                        break chunk;
                    }
                    self.ready.wait(&mut state);
                }
            };
            let written = pipe.write_all(&chunk).and_then(|()| pipe.flush());
            let mut state = self.state.lock();
            state.bytes -= chunk.len();
            if written.is_err() {
                state.closed = true;
                state.chunks.clear();
                return;
            }
        }
    }
}

/// One incarnation of a coprocess's child.
struct Run {
    child: Child,
    stdin: Arc<StdinQueue>,
    /// Output pipes (stdout, stderr) not yet at end of file.
    open_pipes: Arc<AtomicUsize>,
    started: Instant,
    /// When the exit was first observed, and whether it was a success.
    exited: Option<(Instant, bool)>,
}

impl Run {
    /// Reap without blocking.
    fn poll_exit(&mut self) -> Option<(Instant, bool)> {
        if self.exited.is_none() {
            match self.child.try_wait() {
                Ok(Some(status)) => self.exited = Some((Instant::now(), status.success())),
                Ok(None) => {}
                Err(_) => self.exited = Some((Instant::now(), false)),
            }
        }
        self.exited
    }

    /// The child has exited and its output has been collected.
    fn finished(&mut self) -> bool {
        match self.poll_exit() {
            Some((at, _)) => {
                self.open_pipes.load(Ordering::SeqCst) == 0 || at.elapsed() >= DRAIN_GRACE
            }
            None => false,
        }
    }
}

impl Drop for Run {
    /// Ends the stdin writer thread.
    fn drop(&mut self) {
        self.stdin.close();
    }
}

struct RunState {
    run: Run,
    stopped: bool,
    restart_failed: bool,
}

impl RunState {
    /// Whether the exit that was observed calls for another run.
    fn wants_restart(&self, policy: RestartPolicy) -> bool {
        if self.restart_failed {
            return false;
        }
        match policy {
            RestartPolicy::Never => false,
            RestartPolicy::Always => true,
            RestartPolicy::OnFailure => matches!(self.run.exited, Some((_, false))),
        }
    }
}

/// What a coprocess shares with its supervisor thread. The buffers outlive
/// restarts.
struct Shared {
    state: Mutex<RunState>,
    /// Signalled by `stop` to interrupt the supervisor's wait.
    wake: Condvar,
    output: Arc<Mutex<LineBuffer>>,
    errors: Arc<Mutex<LineBuffer>>,
    /// Terminal output dropped since `read_errors` last reported it.
    dropped_bytes: AtomicU64,
}

/// A running coprocess
struct Coprocess {
    config: CoprocessConfig,
    shared: Arc<Shared>,
}

/// Manager for multiple coprocesses
pub struct CoprocessManager {
    coprocesses: HashMap<CoprocessId, Coprocess>,
    next_id: CoprocessId,
    /// Maximum output buffer lines per coprocess
    max_buffer_lines: usize,
    /// The creating process. A forked child must not signal these.
    owner_pid: u32,
}

impl std::fmt::Debug for CoprocessManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoprocessManager")
            .field("coprocess_count", &self.coprocesses.len())
            .field("next_id", &self.next_id)
            .finish()
    }
}

impl Default for CoprocessManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
thread_local! {
    /// The thread the next start on this thread fails to create.
    static FAIL_THREAD: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
    static LAST_CHILD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A thread that cannot be created is an error, never a panic.
fn spawn_thread(name: &str, body: impl FnOnce() + Send + 'static) -> Result<(), String> {
    #[cfg(test)]
    if FAIL_THREAD.get() == Some(name) {
        FAIL_THREAD.set(None);
        return Err(format!(
            "Failed to spawn coprocess: injected {name} failure"
        ));
    }
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(body)
        .map(drop)
        .map_err(|e| format!("Failed to spawn coprocess: {e}"))
}

/// End a child, and on Unix the rest of its process group, then reap it.
///
/// Nothing is signalled unless the child is seen unreaped: a reaped PID, and
/// the group of that number, may belong to another process (SEC-125). So a
/// child that already exited keeps its group members running, and so does a
/// descendant that made a session of its own.
fn discard_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) && !kill_group(child) {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// SIGKILL to the group `child` leads; false if that was not sent. The caller
/// has seen `child` unreaped.
#[cfg(unix)]
fn kill_group(child: &Child) -> bool {
    // SAFETY: `kill(2)` has no memory-safety preconditions.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) == 0 }
}

#[cfg(not(unix))]
fn kill_group(_child: &Child) -> bool {
    false
}

/// Spawn one child with its stdin writer and output reader threads.
fn spawn_run(
    config: &CoprocessConfig,
    output: &Arc<Mutex<LineBuffer>>,
    errors: &Arc<Mutex<LineBuffer>>,
    max_lines: usize,
) -> Result<Run, String> {
    let mut cmd = Command::new(&config.command);
    cmd.args(&config.args);

    if let Some(ref cwd) = config.cwd {
        cmd.current_dir(cwd);
    }

    for (key, value) in &config.env {
        cmd.env(key, value);
    }

    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    // A group of its own, so a stop reaches what the program starts.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);

    let mut child = {
        let _spawning = SPAWN_LOCK.lock();
        cmd.spawn()
            .map_err(|e| format!("Failed to spawn coprocess: {}", e))?
    };

    #[cfg(test)]
    LAST_CHILD.set(child.id());

    let stdin = Arc::new(StdinQueue::default());
    // The threads are never joined: a grandchild can hold a pipe open.
    let open_pipes = Arc::new(AtomicUsize::new(0));
    let threads = (|| {
        match child.stdin.take() {
            Some(pipe) => {
                let queue = Arc::clone(&stdin);
                spawn_thread("coproc-stdin", move || queue.write_to(pipe))?;
            }
            None => stdin.close(),
        }
        let collect =
            |name: &str, pipe: Option<Box<dyn Read + Send>>, buffer: &Arc<Mutex<LineBuffer>>| {
                let Some(pipe) = pipe else { return Ok(()) };
                open_pipes.fetch_add(1, Ordering::SeqCst);
                let buffer = Arc::clone(buffer);
                let open_pipes = Arc::clone(&open_pipes);
                spawn_thread(name, move || {
                    read_lines(pipe, &buffer, max_lines);
                    open_pipes.fetch_sub(1, Ordering::SeqCst);
                })
            };
        let out = child.stdout.take().map(|p| Box::new(p) as _);
        collect("coproc-stdout", out, output)?;
        let err = child.stderr.take().map(|p| Box::new(p) as _);
        collect("coproc-stderr", err, errors)
    })();
    if let Err(e) = threads {
        stdin.close();
        discard_child(&mut child);
        return Err(e);
    }

    Ok(Run {
        child,
        stdin,
        open_pipes,
        started: Instant::now(),
        exited: None,
    })
}

/// Restart a coprocess according to its policy until it is stopped. Runs on
/// its own thread so that restarts do not depend on terminal output.
fn supervise(shared: Arc<Shared>, config: CoprocessConfig, max_lines: usize) {
    let mut state = shared.state.lock();
    while !state.stopped {
        if let Some((at, _)) = state.run.poll_exit() {
            if !state.wants_restart(config.restart_policy) {
                return;
            }
            let mut delay = Duration::from_millis(config.restart_delay_ms);
            if at.duration_since(state.run.started) < SHORT_RUN {
                delay = delay.max(MIN_RESTART_DELAY);
            }
            if at.elapsed() >= delay && state.run.finished() {
                // Spawned under the lock, so `stop` cannot miss the child.
                match spawn_run(&config, &shared.output, &shared.errors, max_lines) {
                    Ok(run) => state.run = run,
                    Err(_) => state.restart_failed = true,
                }
            }
        }
        shared.wake.wait_for(&mut state, SUPERVISE_INTERVAL);
    }
}

impl CoprocessManager {
    /// Create a new coprocess manager
    pub fn new() -> Self {
        Self {
            coprocesses: HashMap::new(),
            next_id: 1,
            max_buffer_lines: 10000,
            owner_pid: std::process::id(),
        }
    }

    /// Start a new coprocess
    pub fn start(&mut self, config: CoprocessConfig) -> Result<CoprocessId, String> {
        if config.command.is_empty() {
            return Err("Command must not be empty".to_string());
        }

        // Validate command doesn't contain path traversal
        if config.command.contains("..") {
            return Err("Command path must not contain '..'".to_string());
        }

        // Validate command doesn't contain shell metacharacters that could enable injection
        const SHELL_META: &[char] = &[
            '|', ';', '&', '$', '`', '(', ')', '{', '}', '<', '>', '\n', '\r',
        ];
        if config.command.chars().any(|c| SHELL_META.contains(&c)) {
            return Err("Command must not contain shell metacharacters".to_string());
        }

        // Validate working directory if specified
        if let Some(ref cwd) = config.cwd {
            if cwd.is_empty() {
                return Err("Working directory must not be empty".to_string());
            }
            if cwd.contains("..") {
                return Err("Working directory must not contain '..'".to_string());
            }
            // Canonicalize and verify the directory exists
            let cwd_path = std::path::Path::new(cwd);
            if cwd_path.exists() && !cwd_path.is_dir() {
                return Err("Working directory path is not a directory".to_string());
            }
        }

        // Validate environment variable names (must be valid identifier-like)
        for key in config.env.keys() {
            if key.is_empty() {
                return Err("Environment variable name must not be empty".to_string());
            }
            if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("Invalid environment variable name: {}", key));
            }
        }

        let output = Arc::default();
        let errors = Arc::default();
        let run = spawn_run(&config, &output, &errors, self.max_buffer_lines)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(RunState {
                run,
                stopped: false,
                restart_failed: false,
            }),
            wake: Condvar::new(),
            output,
            errors,
            dropped_bytes: AtomicU64::new(0),
        });
        if config.restart_policy != RestartPolicy::Never {
            let supervised = Arc::clone(&shared);
            let config = config.clone();
            let max_lines = self.max_buffer_lines;
            let started = spawn_thread("coproc-supervisor", move || {
                supervise(supervised, config, max_lines)
            });
            if let Err(e) = started {
                discard_child(&mut shared.state.lock().run.child);
                return Err(e);
            }
        }

        let id = self.next_id;
        self.next_id += 1;
        self.coprocesses.insert(id, Coprocess { config, shared });
        Ok(id)
    }

    fn get(&self, id: CoprocessId) -> Result<&Coprocess, String> {
        self.coprocesses
            .get(&id)
            .ok_or_else(|| format!("Coprocess {} not found", id))
    }

    /// Stop a coprocess by ID. On Unix this kills its process group, unless
    /// the coprocess itself has already exited.
    pub fn stop(&mut self, id: CoprocessId) -> Result<(), String> {
        let Some(coproc) = self.coprocesses.remove(&id) else {
            return Err(format!("Coprocess {} not found", id));
        };
        let mut state = coproc.shared.state.lock();
        state.stopped = true;
        state.run.stdin.close();
        // A child reaped by the kernel (SIGCHLD ignored) or elsewhere must
        // not be signalled: its PID may be another process's.
        if state.run.poll_exit().is_none() {
            discard_child(&mut state.run.child);
        }
        coproc.shared.wake.notify_all();
        Ok(())
    }

    /// Stop all coprocesses
    pub fn stop_all(&mut self) {
        let ids: Vec<CoprocessId> = self.coprocesses.keys().copied().collect();
        for id in ids {
            let _ = self.stop(id);
        }
    }

    /// Queue data for a coprocess's stdin without blocking.
    ///
    /// Fails when the coprocess has exited, or when it has stopped reading
    /// and the queue is full.
    pub fn write(&self, id: CoprocessId, data: &[u8]) -> Result<(), String> {
        let mut state = self.get(id)?.shared.state.lock();
        if state.run.poll_exit().is_some() {
            return Err("Write error: coprocess has exited".to_string());
        }
        state.run.stdin.push(data)
    }

    /// Read buffered output from a coprocess (drains the buffer)
    pub fn read(&self, id: CoprocessId) -> Result<Vec<String>, String> {
        Ok(self.get(id)?.shared.output.lock().drain())
    }

    /// List all coprocess IDs
    pub fn list(&self) -> Vec<CoprocessId> {
        let mut ids: Vec<CoprocessId> = self.coprocesses.keys().copied().collect();
        ids.sort();
        ids
    }

    /// Check if a coprocess is still running
    pub fn status(&self, id: CoprocessId) -> Option<bool> {
        self.coprocesses
            .get(&id)
            .map(|c| !c.shared.state.lock().run.finished())
    }

    /// Read buffered stderr output from a coprocess (drains the buffer)
    ///
    /// Terminal output dropped for a coprocess that does not read it is
    /// reported here too, as one line with the byte count.
    pub fn read_errors(&self, id: CoprocessId) -> Result<Vec<String>, String> {
        let shared = &self.get(id)?.shared;
        let mut lines = shared.errors.lock().drain();
        let dropped = shared.dropped_bytes.swap(0, Ordering::SeqCst);
        if dropped > 0 {
            lines.push(format!(
                "par-term-emu: dropped {dropped} bytes of terminal output: \
                 the coprocess is not reading its stdin"
            ));
        }
        Ok(lines)
    }

    /// Feed terminal output to all coprocesses that have copy_terminal_output
    /// enabled. Never blocks: a coprocess that is not reading loses chunks.
    ///
    /// Also removes coprocesses that have exited, will not be restarted and
    /// have no unread output.
    pub fn feed_output(&mut self, data: &[u8]) {
        self.coprocesses.retain(|_, coproc| {
            let mut state = coproc.shared.state.lock();
            if !state.run.finished() {
                if coproc.config.copy_terminal_output
                    && state.run.stdin.push(data).is_err_and(|e| e == STDIN_FULL)
                {
                    let dropped = &coproc.shared.dropped_bytes;
                    dropped.fetch_add(data.len() as u64, Ordering::SeqCst);
                }
                return true;
            }
            state.wants_restart(coproc.config.restart_policy)
                || !coproc.shared.output.lock().lines.is_empty()
                || !coproc.shared.errors.lock().lines.is_empty()
                || coproc.shared.dropped_bytes.load(Ordering::SeqCst) > 0
        });
    }
}

impl Drop for CoprocessManager {
    fn drop(&mut self) {
        if std::process::id() != self.owner_pid {
            // A forked child: the processes are the parent's, and a lock may
            // be held by a thread that does not exist here.
            std::mem::forget(std::mem::take(&mut self.coprocesses));
            return;
        }
        self.stop_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Poll `f` until it returns `true` or the timeout elapses. Uses a short
    /// sleep between attempts so tests stay responsive even under heavy CPU
    /// contention. Fixed `thread::sleep(Duration::from_millis(N))` races the
    /// OS scheduler on loaded CI boxes — this is the recommended replacement.
    fn poll_until<F: FnMut() -> bool>(timeout_ms: u64, mut f: F) -> bool {
        let start = std::time::Instant::now();
        let deadline = std::time::Duration::from_millis(timeout_ms);
        while start.elapsed() < deadline {
            if f() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        f()
    }

    /// A long-lived child that echoes each stdin line to stdout. Windows has no
    /// `cat`; `more.com` streams per line (`findstr` buffers until stdin EOF).
    fn echo_child() -> CoprocessConfig {
        let command = if cfg!(windows) { "more.com" } else { "cat" };
        CoprocessConfig {
            command: command.to_string(),
            ..Default::default()
        }
    }

    /// A child running a one-shot shell script: `sh -c` on unix, `cmd.exe /C`
    /// on Windows. The dialects differ (cmd has no `;`, and `echo x >&2` keeps
    /// the space before the redirect), so each platform gets its own script.
    fn script_child(unix: &str, windows: &str) -> CoprocessConfig {
        let (command, flag, script) = if cfg!(windows) {
            ("cmd.exe", "/C", windows)
        } else {
            ("sh", "-c", unix)
        };
        CoprocessConfig {
            command: command.to_string(),
            args: vec![flag.to_string(), script.to_string()],
            ..Default::default()
        }
    }

    /// A child that exits immediately with `code`.
    fn exit_child(code: i32) -> CoprocessConfig {
        let script = format!("exit {code}");
        script_child(&script, &script)
    }

    #[test]
    fn test_coprocess_config_default() {
        let config = CoprocessConfig::default();
        assert!(config.command.is_empty());
        assert!(config.copy_terminal_output);
        assert_eq!(config.restart_policy, RestartPolicy::Never);
        assert_eq!(config.restart_delay_ms, 0);
    }

    #[test]
    fn test_coprocess_manager_new() {
        let mgr = CoprocessManager::new();
        assert_eq!(mgr.list().len(), 0);
    }

    /// R3-007: a thread that cannot be created fails the start and leaves no
    /// child behind.
    #[cfg(unix)]
    #[test]
    fn a_start_that_cannot_create_a_thread_leaves_no_child() {
        for thread in [
            "coproc-stdin",
            "coproc-stdout",
            "coproc-stderr",
            "coproc-supervisor",
        ] {
            let mut mgr = CoprocessManager::new();
            FAIL_THREAD.set(Some(thread));
            let error = mgr
                .start(CoprocessConfig {
                    command: "sleep".to_string(),
                    args: vec!["30".to_string()],
                    restart_policy: RestartPolicy::Always,
                    ..Default::default()
                })
                .expect_err(thread);
            assert!(error.contains("Failed to spawn coprocess"), "{error}");
            assert!(mgr.list().is_empty());
            let pid = LAST_CHILD.get() as libc::pid_t;
            // Reaped, so the PID names nothing.
            // SAFETY: signal 0 only asks whether the process exists.
            assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "{thread}: child left");
        }
    }

    /// R3-056: output dropped for a coprocess that does not read is reported
    /// by `read_errors`, after the coprocess has exited too.
    #[test]
    fn dropped_output_is_reported_by_read_errors() {
        // Overflowing a queue logs, which the capture test counts. Held past
        // the manager, whose drop logs too.
        let _facade = crate::debug::test_support::lock_facade();
        let mut mgr = CoprocessManager::new();
        let id = mgr
            .start(script_child("sleep 30", "ping -n 30 127.0.0.1 >NUL"))
            .unwrap();
        let chunk = vec![b'x'; 256 * 1024];
        // The pipe and the queue take a little over 1 MiB.
        for _ in 0..16 {
            mgr.feed_output(&chunk);
        }
        {
            let mut state = mgr.get(id).unwrap().shared.state.lock();
            discard_child(&mut state.run.child);
        }
        assert!(poll_until(5000, || mgr.status(id) == Some(false)));
        mgr.feed_output(b"after the exit");

        let errors = mgr.read_errors(id).expect("kept while unread");
        let report = errors.join("\n");
        assert!(report.contains("dropped"), "{report}");
        let bytes: u64 = report
            .split_whitespace()
            .find_map(|word| word.parse().ok())
            .expect("a byte count");
        assert!(
            bytes > 0 && bytes.is_multiple_of(chunk.len() as u64),
            "{report}"
        );
        assert!(mgr.read_errors(id).unwrap().is_empty(), "reported once");
    }

    #[test]
    fn test_coprocess_empty_command() {
        let mut mgr = CoprocessManager::new();
        let result = mgr.start(CoprocessConfig::default());
        assert!(result.is_err());
    }

    #[test]
    fn test_coprocess_path_traversal_rejected() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            command: "../malicious".to_string(),
            ..Default::default()
        };
        let result = mgr.start(config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains(".."));
    }

    #[test]
    fn test_coprocess_shell_metacharacters_rejected() {
        let mut mgr = CoprocessManager::new();
        for meta in &["|", ";", "&", "$", "`", "(", ")"] {
            let config = CoprocessConfig {
                command: format!("cmd{}", meta),
                ..Default::default()
            };
            let result = mgr.start(config);
            assert!(result.is_err(), "Should reject command with '{}'", meta);
        }
    }

    #[test]
    fn test_coprocess_cwd_traversal_rejected() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            command: "cat".to_string(),
            cwd: Some("../../../etc".to_string()),
            ..Default::default()
        };
        let result = mgr.start(config);
        assert!(result.is_err());
    }

    #[test]
    fn test_coprocess_invalid_env_var_name() {
        let mut mgr = CoprocessManager::new();
        let mut env = HashMap::new();
        env.insert("VALID_NAME".to_string(), "ok".to_string());
        env.insert("invalid name!".to_string(), "bad".to_string());
        let config = CoprocessConfig {
            command: "cat".to_string(),
            env,
            ..Default::default()
        };
        let result = mgr.start(config);
        assert!(result.is_err());
    }

    #[test]
    fn test_coprocess_spawn_cat() {
        let mut mgr = CoprocessManager::new();
        let config = echo_child();
        let id = mgr.start(config).unwrap();
        assert_eq!(mgr.list(), vec![id]);
        assert_eq!(mgr.status(id), Some(true));
        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_write_read() {
        let mut mgr = CoprocessManager::new();
        let config = echo_child();
        let id = mgr.start(config).unwrap();

        // Write data to coprocess
        mgr.write(id, b"hello\nworld\n").unwrap();

        // Poll for both lines to round-trip through `cat`. 2s deadline gives
        // plenty of headroom under CI load.
        let mut collected: Vec<String> = Vec::new();
        let ok = poll_until(2000, || {
            collected.extend(mgr.read(id).unwrap_or_default());
            collected.iter().any(|l| l == "hello") && collected.iter().any(|l| l == "world")
        });
        assert!(ok, "expected 'hello' and 'world', got {collected:?}");

        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_stop_nonexistent() {
        let mut mgr = CoprocessManager::new();
        assert!(mgr.stop(999).is_err());
    }

    #[test]
    fn test_coprocess_feed_output() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            copy_terminal_output: true,
            ..echo_child()
        };
        let id = mgr.start(config).unwrap();

        mgr.feed_output(b"fed line\n");

        let mut collected: Vec<String> = Vec::new();
        let ok = poll_until(2000, || {
            collected.extend(mgr.read(id).unwrap_or_default());
            collected.iter().any(|l| l == "fed line")
        });
        assert!(ok, "expected 'fed line', got {collected:?}");

        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_dead_process() {
        let mut mgr = CoprocessManager::new();
        let config = exit_child(0);
        let id = mgr.start(config).unwrap();

        // Wait for the reaper thread to observe the exit.
        let ok = poll_until(2000, || mgr.status(id) == Some(false));
        assert!(
            ok,
            "process never transitioned to dead: {:?}",
            mgr.status(id)
        );
        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_stderr_capture() {
        let mut mgr = CoprocessManager::new();
        let config = script_child("echo error_msg >&2", ">&2 echo error_msg");
        let id = mgr.start(config).unwrap();

        // Poll for the stderr line to arrive. The subprocess writes and exits
        // immediately, but we still need to let the stderr reader thread
        // observe the write.
        let mut collected: Vec<String> = Vec::new();
        let ok = poll_until(2000, || {
            collected.extend(mgr.read_errors(id).unwrap_or_default());
            collected.iter().any(|l| l == "error_msg")
        });
        assert!(ok, "expected 'error_msg' on stderr, got {collected:?}");
        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_read_errors_nonexistent() {
        let mgr = CoprocessManager::new();
        assert!(mgr.read_errors(999).is_err());
    }

    #[test]
    fn test_coprocess_auto_cleanup_never_policy() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            restart_policy: RestartPolicy::Never,
            ..exit_child(0)
        };
        let id = mgr.start(config).unwrap();
        assert_eq!(mgr.list(), vec![id]);

        // Wait for process to exit
        assert!(
            poll_until(2000, || mgr.status(id) == Some(false)),
            "process never transitioned to dead"
        );

        // feed_output should clean up the dead process
        mgr.feed_output(b"data\n");

        // Process should be removed
        assert!(mgr.list().is_empty());
        assert_eq!(mgr.status(id), None);
    }

    /// Drain stdout until `runs` lines have arrived, one per run.
    fn wait_for_runs(mgr: &CoprocessManager, id: CoprocessId, runs: usize) -> bool {
        let mut seen = 0;
        poll_until(5000, || {
            seen += mgr.read(id).unwrap().len();
            seen >= runs
        })
    }

    #[test]
    fn test_coprocess_restart_always_policy() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            restart_policy: RestartPolicy::Always,
            ..script_child("echo restarted; exit 0", "echo restarted")
        };
        let id = mgr.start(config).unwrap();
        assert!(wait_for_runs(&mgr, id, 2), "not restarted");
        assert_eq!(mgr.list(), vec![id]);
        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_restart_on_failure_clean_exit() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            restart_policy: RestartPolicy::OnFailure,
            ..exit_child(0)
        };
        let id = mgr.start(config).unwrap();

        // Wait for process to exit cleanly
        assert!(
            poll_until(2000, || mgr.status(id) == Some(false)),
            "process never transitioned to dead"
        );

        // feed_output should remove it (clean exit, OnFailure policy)
        mgr.feed_output(b"data\n");

        assert!(mgr.list().is_empty());
    }

    #[test]
    fn test_coprocess_restart_on_failure_nonzero_exit() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            restart_policy: RestartPolicy::OnFailure,
            ..script_child("echo run; exit 1", "echo run& exit 1")
        };
        let id = mgr.start(config).unwrap();
        assert!(wait_for_runs(&mgr, id, 2), "not restarted");
        assert_eq!(mgr.list(), vec![id]);
        mgr.stop(id).unwrap();
    }

    #[test]
    fn test_coprocess_restart_delay() {
        let mut mgr = CoprocessManager::new();
        let config = CoprocessConfig {
            restart_policy: RestartPolicy::Always,
            restart_delay_ms: 600,
            ..script_child("echo run", "echo run")
        };
        let start = Instant::now();
        let id = mgr.start(config).unwrap();
        assert!(wait_for_runs(&mgr, id, 2), "not restarted");
        assert!(
            start.elapsed() >= Duration::from_millis(600),
            "restarted before the delay: {:?}",
            start.elapsed()
        );
        mgr.stop(id).unwrap();
    }

    /// Findings from adversarial round 2; the triggers are POSIX shell.
    #[cfg(unix)]
    mod round2 {
        use super::*;

        fn sh(script: &str) -> CoprocessConfig {
            script_child(script, script)
        }

        #[test]
        fn a_coprocess_that_ignores_stdin_does_not_block_the_feeder() {
            // Overflowing a queue logs, which the capture test counts. Held past
            // the manager, whose drop logs too.
            let _facade = crate::debug::test_support::lock_facade();
            let mut mgr = CoprocessManager::new();
            let id = mgr.start(sh("exec sleep 5")).unwrap();
            let chunk = [b'x'; 16 * 1024];
            let start = Instant::now();
            for _ in 0..256 {
                mgr.feed_output(&chunk);
            }
            assert_eq!(mgr.list(), vec![id]);
            mgr.stop(id).unwrap();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(2),
                "feeding a stalled coprocess took {:?}",
                start.elapsed()
            );
        }

        #[test]
        fn invalid_utf8_is_replaced_and_reading_continues() {
            let mut mgr = CoprocessManager::new();
            let id = mgr
                .start(sh(
                    "printf 'first\\n'; printf 'a\\377b\\n'; printf 'third\\n'; exec sleep 5",
                ))
                .unwrap();
            let mut lines = Vec::new();
            poll_until(2000, || {
                lines.extend(mgr.read(id).unwrap());
                lines.len() >= 3
            });
            assert_eq!(lines, ["first", "a\u{fffd}b", "third"]);
            assert_eq!(mgr.status(id), Some(true));
            mgr.stop(id).unwrap();
        }

        #[test]
        fn unread_output_of_a_finished_coprocess_survives_terminal_output() {
            let mut mgr = CoprocessManager::new();
            let id = mgr.start(sh("echo RESULT")).unwrap();
            assert!(poll_until(2000, || mgr.status(id) == Some(false)));
            mgr.feed_output(b"x\n");
            mgr.feed_output(b"x\n");
            assert_eq!(mgr.read(id).unwrap(), ["RESULT"]);
            mgr.feed_output(b"x\n");
            assert!(mgr.list().is_empty(), "drained and dead: removed");
        }

        #[test]
        fn restart_needs_no_terminal_output() {
            let mut mgr = CoprocessManager::new();
            let config = CoprocessConfig {
                restart_policy: RestartPolicy::Always,
                ..sh("echo run; exit 1")
            };
            let id = mgr.start(config).unwrap();
            let mut runs = 0;
            let restarted = poll_until(3000, || {
                runs += mgr.read(id).unwrap().len();
                runs >= 3
            });
            mgr.stop(id).unwrap();
            assert!(restarted, "only {runs} runs with a quiet terminal");
        }

        #[test]
        fn output_without_newlines_is_bounded() {
            let mut mgr = CoprocessManager::new();
            let id = mgr
                .start(sh(
                    "head -c 20000000 /dev/zero; echo; echo END; exec sleep 5",
                ))
                .unwrap();
            // The reader has seen everything once END arrives.
            let mut lines: Vec<String> = Vec::new();
            let mut largest_drain = 0;
            std::thread::sleep(std::time::Duration::from_millis(1500));
            assert!(poll_until(5000, || {
                let drained = mgr.read(id).unwrap();
                largest_drain = largest_drain.max(drained.iter().map(String::len).sum());
                lines.extend(drained);
                lines.last().is_some_and(|l| l == "END")
            }));
            mgr.stop(id).unwrap();
            assert!(
                lines.iter().all(|l| l.len() <= 1 << 20),
                "a line exceeds the cap"
            );
            assert!(largest_drain <= 8 << 20, "buffered {largest_drain} bytes");
        }
    }

    /// BINDINGS-09: dropped output is logged when it starts and counted when
    /// the run ends.
    #[test]
    fn dropped_stdin_chunks_are_logged() {
        use crate::debug::test_support::{install_facade_capture, lock_facade};
        let _facade = lock_facade();
        let capture = install_facade_capture();
        capture.lock().clear();
        // No writer thread: a coprocess that reads nothing.
        let queue = StdinQueue::default();
        queue.push(&vec![b'x'; MAX_STDIN_BYTES]).expect("fits");
        for _ in 0..7 {
            assert!(queue.push(b"more").is_err());
        }
        queue.close();
        queue.close();
        let records: Vec<String> = capture
            .lock()
            .iter()
            .filter(|(_, category)| category == "COPROCESS")
            .map(|(message, _)| message.clone())
            .collect();
        let count = |text: &str| records.iter().filter(|r| r.contains(text)).count();
        assert_eq!(count("dropping output"), 1, "{records:?}");
        assert_eq!(count("7 chunks dropped"), 1, "{records:?}");
    }

    /// BINDINGS-13: splitting an over-long line keeps characters whole.
    #[test]
    fn a_split_line_keeps_multibyte_characters_whole() {
        for character in ["\u{e9}", "\u{20ac}", "\u{1f600}"] {
            let mut input = b"x".to_vec();
            input.extend_from_slice(character.repeat(600_000).as_bytes());
            input.push(b'\n');
            let buffer = Mutex::new(LineBuffer::default());
            read_lines(&input[..], &buffer, 100);
            let joined = buffer.lock().drain().concat();
            assert!(!joined.contains('\u{fffd}'), "{character} was split");
            assert_eq!(joined.as_bytes(), &input[..input.len() - 1]);
        }
    }

    /// Stopping or dropping ends the whole pipeline, not only its shell. The
    /// pipes reach end of file only once no process holds them.
    #[cfg(unix)]
    #[test]
    fn stop_and_drop_end_every_process_of_a_pipeline() {
        for by_drop in [false, true] {
            let mut mgr = CoprocessManager::new();
            let script = "(echo up; exec sleep 300) | cat";
            let id = mgr.start(script_child(script, "")).expect("start");
            let mut lines = Vec::new();
            assert!(poll_until(30_000, || {
                lines.extend(mgr.read(id).expect("read"));
                lines.iter().any(|l| l == "up")
            }));
            let open = Arc::clone(&mgr.coprocesses[&id].shared.state.lock().run.open_pipes);
            if by_drop {
                drop(mgr);
            } else {
                mgr.stop(id).expect("stop");
            }
            assert!(
                poll_until(10_000, || open.load(Ordering::SeqCst) == 0),
                "by_drop={by_drop}: a process still holds the output pipes"
            );
        }
    }
}
