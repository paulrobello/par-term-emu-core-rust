//! Session lifecycle: environment, spawning, process state, and teardown.

use super::*;

/// Environment variables a spawned PTY never inherits, besides the
/// `PAR_MUX_` prefix (see [`dropped_by_name`]).
const DROP_VARS: &[&str] = &[
    "COLUMNS",
    "LINES",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "WINDOW",
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "OMPCODE",
    "CODEX_THREAD_ID",
];

/// Whether a spawned PTY's environment drops `name`: the one list a pane's
/// child and a par-mux plugin hook both read, so a third-party hook never
/// receives the agent-session identity a pane is stripped of.
#[doc(hidden)]
pub fn dropped_by_name(name: &str) -> bool {
    DROP_VARS.contains(&name) || name.starts_with("PAR_MUX_")
}

/// Env-assignment names whose values print redacted in the PTY_SPAWN line
/// (card 01a25824): the daemon log is world-readable and worker spawn
/// commands carry credentials as `NAME=value` assignments, so a logged
/// value is a leaked secret. The name itself stays in the line so the
/// variable stays greppable.
fn is_secret_env_name(name: &str) -> bool {
    const SECRET_WORDS: [&str; 7] = [
        "TOKEN",
        "SECRET",
        "KEY",
        "PASSWORD",
        "PASS",
        "CREDENTIAL",
        "AUTH",
    ];
    let upper = name.to_ascii_uppercase();
    SECRET_WORDS.iter().any(|word| upper.contains(word))
}

/// Whether `name` reads as an env-assignment name for redaction purposes:
/// wide enough for the `env`/`-e KEY=VALUE` command-line shapes, narrow
/// enough that `--opt=value`-style tokens keep their values.
fn is_env_name_shape(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

/// Shell quote characters a spawner may wrap an assignment word in.
fn is_quote(c: char) -> bool {
    c == '\'' || c == '"'
}

/// Bytes that end one shell word and may start the next.
fn is_shell_break(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'`')
}

/// A construct still open inside a value.
#[derive(PartialEq)]
enum Span {
    Single,
    Double,
    Backtick,
    Paren,
    Brace,
}

/// Where a value ends, and what around it may end it.
struct ValueBounds {
    /// A quote already open around the whole assignment.
    enclosing: Option<u8>,
    /// Whether the text is a `-c` script, where a shell break ends a value
    /// even inside `enclosing`.
    script: bool,
    /// Whether a backtick span is open around the whole assignment.
    in_backtick: bool,
}

/// Where the value starting at `start` ends: at the first shell break outside
/// quotes and `$(...)`, `${...}`, `(...)` and backtick spans, or at the end of
/// `input` if one of those never closes.
fn value_end(input: &[u8], start: usize, bounds: &ValueBounds) -> usize {
    let mut open: Vec<Span> = Vec::new();
    let mut i = start;
    while i < input.len() {
        let b = input[i];
        let top = open.last();
        if top == Some(&Span::Single) {
            if b == b'\'' {
                open.pop();
            }
        } else if b == b'\\' {
            i += 1;
        } else if open.is_empty()
            && (Some(b) == bounds.enclosing
                || (bounds.in_backtick && b == b'`')
                || (is_shell_break(b)
                    && !matches!(b, b'(' | b'`')
                    // `<(...)` and `>(...)` are process substitutions.
                    && !(matches!(b, b'<' | b'>') && input.get(i + 1) == Some(&b'('))
                    && (bounds.script || bounds.enclosing.is_none())))
        {
            return i;
        } else if b == b'$' && matches!(input.get(i + 1), Some(b'(' | b'{')) {
            open.push(if input[i + 1] == b'(' {
                Span::Paren
            } else {
                Span::Brace
            });
            i += 1;
        } else if b == b'`' || b == b'"' {
            let span = if b == b'`' {
                Span::Backtick
            } else {
                Span::Double
            };
            if top == Some(&span) {
                open.pop();
            } else {
                open.push(span);
            }
        } else if top != Some(&Span::Double) {
            match b {
                b'\'' => open.push(Span::Single),
                b'(' => open.push(Span::Paren),
                b')' if top == Some(&Span::Paren) => drop(open.pop()),
                b'}' if top == Some(&Span::Brace) => drop(open.pop()),
                _ => {}
            }
        }
        i += 1;
    }
    input.len()
}

/// `word` without the `--opt=` prefixes of options whose own names are not
/// secret, so that in `--env=NAME=value` the assignment is examined.
fn skip_option_names(mut word: &str) -> &str {
    while let Some((name, rest)) = word.split_once('=') {
        if !name.starts_with('-') || (is_env_name_shape(name) && is_secret_env_name(name)) {
            break;
        }
        word = rest;
    }
    word
}

/// The value of every `NAME=value` with a secret name that starts a whitespace
/// token or follows a comma in one, less closing punctuation.
/// [`redact_secret_assignments`] always covers these: its quote and
/// shell-break rules may only widen what a token redacts.
fn token_value_ranges(input: &str) -> Vec<(usize, usize)> {
    input
        .split(|c: char| c.is_ascii_whitespace())
        .flat_map(|token| {
            let listed = token.match_indices(',').map(|(at, _)| &token[at + 1..]);
            std::iter::once(token).chain(listed)
        })
        .filter_map(|part| {
            let word = skip_option_names(part.trim_start_matches(is_quote));
            let (name, value) = word.trim_start_matches(is_quote).split_once('=')?;
            if !(is_env_name_shape(name) && is_secret_env_name(name)) {
                return None;
            }
            let value_len = value
                .trim_end_matches(|c: char| {
                    is_quote(c) || (c.is_ascii() && is_shell_break(c as u8))
                })
                .len();
            // `token` and `value` are subslices of `input`.
            let from = value.as_ptr() as usize - input.as_ptr() as usize;
            (value_len > 0).then_some((from, from + value_len))
        })
        .collect()
}

/// Redact the values of secret-shaped assignments (`NAME=value`,
/// `NAME+=value`, `--name=value`) and of `--name value` options, wherever a
/// shell word starts and after a comma. The whole value goes, quoted spaces
/// included; the name and any surrounding quotes stay. A string with nothing
/// to redact is returned borrowed, so an unredacted line stays byte-identical.
pub(super) fn redact_secret_assignments(input: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    let bytes = input.as_bytes();
    let mut ranges = token_value_ranges(input);
    // Set by a `--secret-name` word: the next word is its value.
    let mut value_next = false;
    let mut in_backtick = false;
    // After a comma: the quoting and `-c` state of the word it is in.
    let mut listed: Option<(Option<u8>, bool)> = None;
    let mut i = 0;
    while i < bytes.len() {
        if is_shell_break(bytes[i]) && !(value_next && bytes[i] == b'`') {
            in_backtick ^= bytes[i] == b'`';
            value_next &= bytes[i].is_ascii_whitespace();
            i += 1;
            continue;
        }
        // Quotes opening the word; the innermost one encloses the value.
        let mut carried = listed.is_some();
        let (mut enclosing, script) = listed
            .take()
            .unwrap_or_else(|| (None, input[..i].trim_end().ends_with("-c")));
        while i < bytes.len() && is_quote(char::from(bytes[i])) {
            // The first quote after a comma can close the one still open.
            let closes = std::mem::take(&mut carried) && enclosing == Some(bytes[i]);
            enclosing = (!closes).then_some(bytes[i]);
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && !is_shell_break(bytes[i])
            && !is_quote(char::from(bytes[i]))
            && bytes[i] != b'='
        {
            i += 1;
        }
        let word = &input[start..i];
        // `--env=NAME=value`: what follows the option is a word of its own.
        if bytes.get(i) == Some(&b'=')
            && word.starts_with('-')
            && !(is_env_name_shape(word) && is_secret_env_name(word))
        {
            value_next = false;
            i += 1;
            continue;
        }
        let substitution = bytes.get(i) == Some(&b'`');
        let secret_value =
            if value_next && !word.starts_with('-') && (!word.is_empty() || substitution) {
                Some(start)
            } else if bytes.get(i) == Some(&b'=') {
                let name = word.rsplit(',').next().unwrap_or(word);
                let name = name.strip_suffix('+').unwrap_or(name);
                (is_env_name_shape(name) && is_secret_env_name(name)).then_some(i + 1)
            } else {
                None
            };
        value_next = secret_value.is_none()
            && word.starts_with("--")
            && bytes.get(i) != Some(&b'=')
            && is_env_name_shape(word)
            && is_secret_env_name(word);
        if let Some(from) = secret_value {
            let bounds = ValueBounds {
                enclosing,
                script,
                in_backtick,
            };
            let end = value_end(bytes, from, &bounds);
            if end > from {
                ranges.push((from, end));
            }
            i = end;
        }
        // The rest of the word, its closing quote included, or up to a
        // comma, after which another assignment can start.
        while i < bytes.len() && !is_shell_break(bytes[i]) {
            if bytes[i] == b',' && !value_next {
                listed = Some((enclosing, script));
                i += 1;
                break;
            }
            if is_quote(char::from(bytes[i])) {
                enclosing = match enclosing {
                    Some(open) if open == bytes[i] => None,
                    Some(open) => Some(open),
                    None => Some(bytes[i]),
                };
            }
            i += 1;
        }
    }
    if ranges.is_empty() {
        return Cow::Borrowed(input);
    }
    ranges.sort_unstable();
    let mut out = String::new();
    // The end of the last redacted range; overlapping ones merge into it.
    let mut copied = 0;
    for (from, end) in ranges {
        if out.is_empty() || from > copied {
            out.push_str(&input[copied..from]);
            out.push_str("<redacted>");
        }
        copied = copied.max(end);
    }
    out.push_str(&input[copied..]);
    Cow::Owned(out)
}

/// The value of the secret assignment that is `word`, or one item of the
/// comma list it starts with: the rest of the word, which no shell splits.
fn listed_secret_value(word: &str) -> Option<&str> {
    let after_commas = word.match_indices(',').map(|(at, _)| at + 1);
    std::iter::once(0).chain(after_commas).find_map(|at| {
        let (name, value) = word[at..].split_once('=')?;
        let name = name.strip_suffix('+').unwrap_or(name);
        (is_env_name_shape(name) && is_secret_env_name(name)).then_some(value)
    })
}

/// [`redact_secret_assignments`] over an argument vector. An argument that is
/// itself a secret assignment has no shell to split it, so its whole value
/// goes, and `--name` and its value can be separate arguments.
pub(super) fn redact_args(args: &[&str]) -> Vec<String> {
    let mut previous = "";
    args.iter()
        .map(|&arg| {
            let is_value = previous.starts_with("--")
                && is_env_name_shape(previous)
                && is_secret_env_name(previous)
                && !arg.starts_with('-');
            let script = previous == "-c";
            previous = arg;
            let assigned = listed_secret_value(skip_option_names(arg)).filter(|_| !script);
            if is_value {
                "<redacted>".to_string()
            } else if let Some(value) = assigned {
                format!("{}<redacted>", &arg[..arg.len() - value.len()])
            } else {
                redact_secret_assignments(arg).into_owned()
            }
        })
        .collect()
}

/// The code a reaped child is recorded under: its exit code, or the negated
/// signal number when a signal killed it (portable-pty reports that as 1).
fn exit_code_of(child: &mut (dyn Child + Send + Sync), status: &portable_pty::ExitStatus) -> i32 {
    #[cfg(unix)]
    if status.signal().is_some() {
        use std::os::unix::process::ExitStatusExt;
        let child: &mut dyn Child = child;
        // std caches the reaped status, which still has the number.
        if let Some(process) = child.downcast_mut::<std::process::Child>() {
            if let Ok(Some(signal)) = process.try_wait().map(|s| s.and_then(|s| s.signal())) {
                return -signal;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = child;
    status.exit_code() as i32
}

/// The exit code of a child that something else reaped: the kernel where
/// SIGCHLD is ignored, or a `waitpid` elsewhere in the process. The status is
/// lost, and `subprocess` reports 0 too.
const UNKNOWN_EXIT_CODE: i32 = 0;

/// Whether `err` says the child is gone, though this session did not reap it.
/// A forked copy of the host gets the same error for a child that is alive:
/// only `owner`, the process that spawned it, can tell.
fn reaped_elsewhere(err: &std::io::Error, owner: u32) -> bool {
    #[cfg(unix)]
    return err.raw_os_error() == Some(libc::ECHILD) && std::process::id() == owner;
    #[cfg(not(unix))]
    {
        let _ = (err, owner);
        false
    }
}

/// The code to record for what a wait on `child` returned, or `None` while it
/// runs.
fn reaped_code(
    child: &mut (dyn Child + Send + Sync),
    waited: std::io::Result<Option<portable_pty::ExitStatus>>,
    owner: u32,
) -> std::io::Result<Option<i32>> {
    match waited {
        Ok(Some(status)) => Ok(Some(exit_code_of(child, &status))),
        Ok(None) => Ok(None),
        Err(e) if reaped_elsewhere(&e, owner) => Ok(Some(UNKNOWN_EXIT_CODE)),
        Err(e) => Err(e),
    }
}

/// SIGHUP, a grace period, then SIGKILL, signalling only a child the OS still
/// reports as running: once something else has reaped it the PID may be
/// another process's. portable-pty's own `kill` goes on to SIGKILL when its
/// wait fails.
#[cfg(unix)]
fn kill_child(child: &mut (dyn Child + Send + Sync), owner: u32) -> std::io::Result<()> {
    // A forked copy of the host cannot wait for the child to check on it.
    let Some(pid) = child.process_id().filter(|_| std::process::id() == owner) else {
        return child.kill();
    };
    for signal in [libc::SIGHUP, libc::SIGKILL] {
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(_)) => return Ok(()),
            Err(e) if reaped_elsewhere(&e, owner) => return Ok(()),
            Err(e) => return Err(e),
        }
        // SAFETY: `kill(2)` has no memory-safety preconditions, and the wait
        // above saw the child unreaped.
        if unsafe { libc::kill(pid as libc::pid_t, signal) } != 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ESRCH) => Ok(()),
                _ => Err(err),
            };
        }
        if signal == libc::SIGHUP {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
            while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn kill_child(child: &mut (dyn Child + Send + Sync), _owner: u32) -> std::io::Result<()> {
    child.kill()
}

/// `command` as portable-pty must be given it. On Unix a relative name with a
/// slash is a pathname (`execvp`), but portable-pty searches `PATH` for any
/// that does not start with `./` or `../`.
fn program_argument(command: &str) -> std::borrow::Cow<'_, str> {
    let pathname = cfg!(unix)
        && command.contains('/')
        && !["/", "./", "../"].iter().any(|p| command.starts_with(p));
    if pathname {
        format!("./{command}").into()
    } else {
        command.into()
    }
}

/// Kill and reap a child whose session never finished starting, so a failed
/// `spawn()` leaves no orphan. Best effort: the child may already be gone.
fn reap_failed_child(mut child: Box<dyn Child + Send + Sync>) {
    let _ = kill_child(child.as_mut(), std::process::id());
    let _ = child.wait();
}

/// How long after the PTY reader sees the end of the output a child with
/// no readable exit status is still alive to [`PtySession::poll_running`].
/// The status can lag the last closed descriptor by a moment; after this
/// the reader's flag decides and the pane is dead, as it was on the next
/// pass of a periodic reaper.
pub const EXIT_STATUS_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

/// Open a PTY with `open`, retrying a macOS kernel race: `openpty` calls made
/// at the same moment can fail with the internal error -6, and the next call
/// succeeds. Every other error is returned at once.
pub(super) fn openpty_retrying<T, E: std::fmt::Display>(
    mut open: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let mut tries = 1;
    loop {
        let error = match open() {
            Ok(opened) => return Ok(opened),
            Err(error) => error,
        };
        // portable-pty keeps the code only in its message.
        let raced = cfg!(target_os = "macos") && error.to_string().contains("Os { code: -6,");
        if !raced || tries == 10 {
            return Err(error);
        }
        if tries > 1 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        tries += 1;
    }
}

impl PtySession {
    /// The environment a spawn inherits: the real process env, or the test
    /// override when one is set.
    pub(super) fn parent_env(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        #[cfg(test)]
        if let Some(env) = &self.parent_env_override {
            return env.clone();
        }
        std::env::vars_os().collect()
    }

    /// Set an environment variable for the spawned process
    ///
    /// Must be called before `spawn()` or `spawn_shell()`
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.env_vars.push((key.to_string(), value.to_string()));
    }

    /// Set the working directory for the spawned process
    ///
    /// Must be called before `spawn()` or `spawn_shell()`
    pub fn set_cwd(&mut self, path: &Path) {
        self.cwd = Some(path.to_string_lossy().to_string());
    }

    /// Set xterm-style resize reflow on the session's terminal (opt-in).
    ///
    /// With it on, a resize rewraps the grid and scrollback by xterm.js's
    /// algorithm; off (the default) keeps the visible-screen-only reflow
    /// with scrollback frozen at its old width. Call before spawn so the
    /// first output lands under the final mode — a mid-session flip only
    /// affects later resizes.
    pub fn set_xterm_resize(&mut self, on: bool) {
        self.terminal.write().set_xterm_resize(on);
    }

    /// Spawn a shell process (auto-detected from environment)
    ///
    /// On Unix: Uses $SHELL or defaults to /bin/bash
    /// On Windows: Uses %COMSPEC% or defaults to cmd.exe
    ///
    /// The directory is the one [`Self::spawn`] uses.
    pub fn spawn_shell(&mut self) -> Result<(), PtyError> {
        self.spawn_shell_with_env(None, None)
    }

    /// Spawn a shell process with environment variables and/or working directory
    ///
    /// This method allows passing environment variables directly without modifying
    /// the parent process environment, making it safe for multi-threaded applications.
    ///
    /// # Arguments
    /// * `env` - Optional environment variables to set for the spawned process.
    ///   These are applied after any variables set via `set_env()`.
    /// * `cwd` - Optional working directory for the spawned process.
    ///   If provided, overrides any directory set via `set_cwd()`.
    ///
    /// # Example
    /// ```no_run
    /// use par_term_emu_core::pty_session::PtySession;
    /// use std::collections::HashMap;
    ///
    /// let mut session = PtySession::new(80, 24, 1000);
    /// let mut env = HashMap::new();
    /// env.insert("MY_VAR".to_string(), "hello".to_string());
    /// session.spawn_shell_with_env(Some(&env), Some("/tmp")).unwrap();
    /// ```
    pub fn spawn_shell_with_env(
        &mut self,
        env: Option<&HashMap<String, String>>,
        cwd: Option<&str>,
    ) -> Result<(), PtyError> {
        let shell = Self::get_default_shell();
        let args: Vec<&str> = Vec::new();
        self.spawn_with_env(&shell, &args, env, cwd)
    }

    /// Spawn a process with environment variables and/or working directory
    ///
    /// This method allows passing environment variables directly without modifying
    /// the parent process environment, making it safe for multi-threaded applications.
    ///
    /// # Arguments
    /// * `command` - The command to execute
    /// * `args` - Command-line arguments
    /// * `env` - Optional environment variables to set for the spawned process.
    ///   These are applied after any variables set via `set_env()`.
    /// * `cwd` - Optional working directory for the spawned process.
    ///   If provided, overrides any directory set via `set_cwd()`.
    ///
    /// # Example
    /// ```no_run
    /// use par_term_emu_core::pty_session::PtySession;
    /// use std::collections::HashMap;
    ///
    /// let mut session = PtySession::new(80, 24, 1000);
    /// let mut env = HashMap::new();
    /// env.insert("MY_VAR".to_string(), "hello".to_string());
    /// session.spawn_with_env("/bin/bash", &["-c", "echo $MY_VAR"], Some(&env), None).unwrap();
    /// ```
    pub fn spawn_with_env(
        &mut self,
        command: &str,
        args: &[&str],
        env: Option<&HashMap<String, String>>,
        cwd: Option<&str>,
    ) -> Result<(), PtyError> {
        self.spawn_internal(command, args, env, cwd)
    }

    /// Get the default shell for the current platform
    pub fn get_default_shell() -> String {
        let shell = if cfg!(windows) {
            // Use %COMSPEC% (typically cmd.exe), fall back to cmd.exe
            if let Ok(comspec) = std::env::var("COMSPEC") {
                comspec
            } else {
                "cmd.exe".to_string()
            }
        } else {
            // Unix-like: check $SHELL, fall back to /bin/bash
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string())
        };

        // Validate that the shell exists and is a file (not a directory)
        #[cfg(unix)]
        {
            if let Ok(metadata) = std::fs::metadata(&shell) {
                if metadata.is_file() {
                    return shell;
                }
            }
            // Fallback to /bin/sh if shell doesn't exist
            "/bin/sh".to_string()
        }

        #[cfg(not(unix))]
        shell
    }

    /// Clean up resources from a previous session before spawning a new one
    ///
    /// This ensures the old reader thread is properly finished before we create
    /// a new PTY and reader thread. Called internally by spawn() when restarting.
    pub(super) fn cleanup_previous_session(&mut self) {
        // Shut down the input writer queue first so the old drain thread
        // fails fast against the closing tty (card 01a218f2); the bounded
        // join matches the reader thread's 2 s policy.
        self.current_input.lock().take();
        if let Some(queue) = self.input_queue.take() {
            queue.shutdown(self.pty_master.as_deref());
        }

        // Close writer first to unblock any blocked reads in the old reader thread
        if let Some(writer) = self.writer.take() {
            debug::log(
                debug::DebugLevel::Debug,
                "PTY_CLEANUP",
                "Dropping previous PTY writer to unblock reader",
            );
            drop(writer);
        }

        // Close the old PTY master (dropping it closes the master FD)
        if let Some(master) = self.pty_master.take() {
            debug::log(
                debug::DebugLevel::Debug,
                "PTY_CLEANUP",
                "Dropping previous PTY master",
            );
            drop(master);
        }
        self.held_slave = None;

        // Wait for the old reader thread to finish (with timeout)
        if let Some(handle) = self.reader_thread.take() {
            debug::log(
                debug::DebugLevel::Debug,
                "PTY_CLEANUP",
                "Waiting for previous reader thread to finish",
            );

            let timeout = std::time::Duration::from_secs(2);
            let start = std::time::Instant::now();

            // Poll for thread completion
            while !handle.is_finished() && start.elapsed() < timeout {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }

            if handle.is_finished() {
                let _ = handle.join();
                debug::log(
                    debug::DebugLevel::Debug,
                    "PTY_CLEANUP",
                    "Previous reader thread joined successfully",
                );
            } else {
                debug::log(
                    debug::DebugLevel::Info,
                    "PTY_CLEANUP",
                    &format!(
                        "Previous reader thread did not finish within {}s timeout, detaching",
                        timeout.as_secs()
                    ),
                );
                // Thread will be detached - it should exit soon once it sees the PTY is closed
            }
        }

        // A detached reader must not reach the next child's screen or flags.
        // The wait for a reader at work is bounded: it may be inside an
        // embedder callback that waits on this very caller.
        self.reader_gate.retired.store(true, Ordering::SeqCst);
        self.reader_gate.sync_timer.close();
        drop(
            self.reader_gate
                .busy
                .try_lock_for(std::time::Duration::from_secs(2)),
        );

        // Clean up child process handle (should already be exited). Every
        // reap here is recorded under the old child's reap record, which a
        // detached old reader still holds, and the PID is dropped, so a
        // spawn that fails after this point leaves nothing to signal
        // (SEC-125).
        if let Some(mut child) = self.child.take() {
            let mut record = self.reaped.lock();
            // Try to reap the child if it hasn't been reaped yet
            let waited = child.try_wait();
            match reaped_code(child.as_mut(), waited, self.owner_pid) {
                Ok(Some(code)) => {
                    *record = Some(code);
                    debug::log(
                        debug::DebugLevel::Debug,
                        "PTY_CLEANUP",
                        &format!("Previous child reaped with exit code: {code}"),
                    );
                }
                Ok(None) => {
                    debug::log(
                        debug::DebugLevel::Info,
                        "PTY_CLEANUP",
                        "Previous child still running, killing",
                    );
                    let _ = kill_child(child.as_mut(), self.owner_pid);
                    let waited = child.wait().map(Some);
                    if let Ok(code) = reaped_code(child.as_mut(), waited, self.owner_pid) {
                        *record = code;
                    }
                }
                Err(e) => {
                    debug::log(
                        debug::DebugLevel::Error,
                        "PTY_CLEANUP",
                        &format!("Error checking child status: {}", e),
                    );
                }
            }
        }
        self.child_pid = None;

        debug::log(
            debug::DebugLevel::Debug,
            "PTY_CLEANUP",
            "Previous session cleanup complete",
        );
    }

    /// Spawn a process with the specified command and arguments
    ///
    /// # Arguments
    /// * `command` - The command to execute
    /// * `args` - Command-line arguments
    ///
    /// Without [`Self::set_cwd`] the program starts in the `HOME` of the
    /// child's environment (on Windows `USERPROFILE`), not in the directory
    /// of this process. On Unix a relative command with a slash is found
    /// from that directory.
    pub fn spawn(&mut self, command: &str, args: &[&str]) -> Result<(), PtyError> {
        self.spawn_internal(command, args, None, None)
    }

    /// Internal implementation for spawning a process
    ///
    /// This handles all the PTY setup and process spawning logic.
    ///
    /// # Arguments
    /// * `command` - The command to execute
    /// * `args` - Command-line arguments
    /// * `additional_env` - Additional environment variables to set (applied after `set_env()` vars)
    /// * `override_cwd` - Working directory override (takes precedence over `set_cwd()`)
    pub(super) fn spawn_internal(
        &mut self,
        command: &str,
        args: &[&str],
        additional_env: Option<&HashMap<String, String>>,
        override_cwd: Option<&str>,
    ) -> Result<(), PtyError> {
        if self.is_running() {
            return Err(PtyError::ProcessSpawnError(
                "Process is already running".to_string(),
            ));
        }

        // Priority: override_cwd > self.cwd
        let effective_cwd = override_cwd
            .map(|s| s.to_string())
            .or_else(|| self.cwd.clone());
        // Checked here: portable-pty runs the child in `$HOME` instead when
        // the directory is missing or is not one.
        if let Some(ref cwd) = effective_cwd {
            if !Path::new(cwd).is_dir() {
                return Err(PtyError::ProcessSpawnError(format!(
                    "working directory is not a directory: {cwd}"
                )));
            }
        }

        // Clean up any previous session resources before spawning
        // This ensures the old reader thread is finished and PTY is closed
        self.cleanup_previous_session();

        // Card 01a25824: the spawn line reaches the daemon log, which is
        // world-readable, so secret-shaped env assignment values are
        // redacted before they print; the rest of the line is unchanged.
        let redacted_args = redact_args(args);
        debug::log(
            debug::DebugLevel::Info,
            "PTY_SPAWN",
            &format!(
                "Spawning process: {} {:?}",
                redact_secret_assignments(command),
                redacted_args
            ),
        );

        // Create the PTY system
        let pty_system = native_pty_system();
        // Use the tracked cell pixel size (defaulted on construction, updated by
        // `resize_with_pixels`). This drives TIOCGWINSZ so client programs see
        // pixel dimensions consistent with how cells are actually rendered.
        let pty_size = PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: pixel_extent(self.cols, self.cell_pixel_width),
            pixel_height: pixel_extent(self.rows, self.cell_pixel_height),
        };

        debug::log(
            debug::DebugLevel::Trace,
            "PTY_SPAWN",
            &format!(
                "Creating PTY with initial size: {{ rows: {}, cols: {}, pixel_width: {}, pixel_height: {} }}",
                pty_size.rows, pty_size.cols, pty_size.pixel_width, pty_size.pixel_height
            ),
        );

        // Create the PTY pair
        let pair = openpty_retrying(|| pty_system.openpty(pty_size))
            .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))?;

        debug::log(
            debug::DebugLevel::Trace,
            "PTY_SPAWN",
            &format!(
                "PTY opened successfully with size {}x{}",
                pty_size.cols, pty_size.rows
            ),
        );

        // Build the command
        let mut cmd = CommandBuilder::new(program_argument(command).as_ref());
        for arg in args {
            cmd.arg(arg);
        }

        // Check if login shell mode is requested (-l or --login flag)
        // For bash to properly recognize login shell via $0 and shopt login_shell,
        // argv[0] must start with '-'. The -l flag alone makes bash read profile
        // files but doesn't set $0 to -bash.
        // We need to modify argv[0] AFTER path resolution but BEFORE exec.
        // Since CommandBuilder uses args[0] for both path resolution AND arg0,
        // we detect login shell mode here and will handle it in the spawn.
        let is_login_shell = args.iter().any(|a| *a == "-l" || *a == "--login");

        // Inherit parent environment variables, but deliberately drop:
        // 1. COLUMNS/LINES — static size hints that confuse apps after a PTY resize.
        //    Many libraries (e.g. Python's shutil.get_terminal_size) and some TUIs
        //    prioritize these over TIOCGWINSZ, staying stuck at the parent size.
        // 2. TMUX/TMUX_PANE — multiplexer session vars from the parent terminal.
        //    The child shell is inside a new PTY, NOT inside tmux. Inheriting these
        //    causes tools like fzf to render in the parent tmux pane instead of here.
        // 3. STY/WINDOW — GNU Screen equivalents of TMUX.
        // 4. PAR_MUX_* — the par-mux pane identity set. A PtySession spawned by a
        //    process inside a mux pane (e.g. par-term's local tabs) would inherit
        //    the outer pane's identity, so hook scripts report agents to the outer
        //    daemon under the wrong pane id. Prefix-matched so identity vars added
        //    later are covered without editing this list; mux panes re-add their
        //    own values via set_env, which runs after this drop.
        // 5. Outer agent session identity (herdr parity, pane.rs
        //    apply_pane_launch_env): a spawned PTY is not a child agent of
        //    whatever started this process. Nested-session detection keyed on
        //    these vars (omp treats OMPCODE=1 as nested and never reports)
        //    would hide the pane's own agents from rosters. set_env opts back
        //    in for an intentional child session.
        // CommandBuilder::new() pre-loads the full parent environment via
        // get_base_env(), so we must explicitly remove unwanted vars with
        // env_remove() — simply skipping them in the loop below is not enough.
        // A test override replaces the preloaded real env wholesale.
        #[cfg(test)]
        if self.parent_env_override.is_some() {
            cmd.env_clear();
        }
        // One pass over the parent env: remove each dropped name, and re-apply
        // the rest (overriding get_base_env values with current ones).
        let mut dropped: Vec<String> = Vec::new();
        for (key, value) in self.parent_env() {
            let name = key.to_string_lossy();
            if !dropped_by_name(&name) {
                cmd.env(&key, &value);
                continue;
            }
            cmd.env_remove(&key);
            let label = if name.starts_with("PAR_MUX_") {
                "PAR_MUX_*".to_string()
            } else {
                name.into_owned()
            };
            if !dropped.contains(&label) {
                dropped.push(label);
            }
        }
        if !dropped.is_empty() {
            debug::log(
                debug::DebugLevel::Info,
                "PTY_SPAWN",
                &format!("Dropped env vars: {}", dropped.join(", ")),
            );
        }

        // Set terminal-specific environment variables
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        // Set Kitty-specific environment variables for protocol detection
        cmd.env("TERM_PROGRAM", "kitty");
        cmd.env("KITTY_WINDOW_ID", "1");
        cmd.env("KITTY_PID", std::process::id().to_string());
        // NOTE: Do NOT set COLUMNS/LINES environment variables!
        // They are static and won't update on resize. Applications should
        // query terminal size via ioctl(TIOCGWINSZ), not environment variables.
        // Setting these breaks libraries like Textual that use shutil.get_terminal_size()
        // which prioritizes env vars over ioctl.

        // Override with user-specified environment variables (from set_env())
        for (key, value) in &self.env_vars {
            cmd.env(key, value);
        }

        // Apply additional environment variables passed directly to spawn
        // These take precedence over set_env() vars
        if let Some(env) = additional_env {
            for (key, value) in env {
                cmd.env(key, value);
            }
        }

        // Set working directory
        if let Some(ref cwd) = effective_cwd {
            // portable-pty joins a relative program to the cwd and then runs
            // it from inside that directory, so a relative cwd counts twice.
            match std::path::absolute(cwd) {
                Ok(absolute) if cfg!(unix) => cmd.cwd(absolute),
                _ => cmd.cwd(cwd),
            }
        }

        // Without a cwd portable-pty enters the child's `HOME`, and reports a
        // `HOME` that cannot be entered without its name.
        if cfg!(unix) && effective_cwd.is_none() {
            if let Some(home) = cmd.get_env("HOME").and_then(|home| home.to_str()) {
                if !Path::new(home).is_dir() {
                    return Err(PtyError::ProcessSpawnError(format!(
                        "HOME, the working directory when no cwd is given, \
                         is not a directory: {home:?}"
                    )));
                }
            }
        }

        // Spawn the child process using the slave side. Off macOS, drop our handle
        // to the slave immediately after spawn so that when the child exits, the
        // master side sees EOF; macOS keeps it (see `held_slave`).
        let PtyPair { master, slave } = pair;

        #[cfg(unix)]
        if let Some(err) = preflight::exec_error(&cmd) {
            return Err(PtyError::ProcessSpawnError(err));
        }

        let child = if is_login_shell {
            // For login shells, we need to set argv[0] to "-bash" for the shell
            // to properly recognize itself as a login shell via $0 and shopt login_shell.
            // The CommandBuilder's as_command() uses args[0] for both path resolution
            // and arg0, which doesn't work for login shells. We spawn manually.
            self.spawn_login_shell(command, args, &cmd, &slave, additional_env.cloned())
                .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))?
        } else {
            slave
                .spawn_command(cmd)
                .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))?
        };
        let held_slave = if cfg!(target_os = "macos") {
            Some(slave)
        } else {
            drop(slave);
            None
        };
        #[cfg(test)]
        test_seam::record_child_pid(child.process_id());

        // Every step from here to the stores below can fail with the child
        // already running. Nothing is installed on `self` until all of them
        // succeed, so a failure only has to reap the child; the master and
        // slave drop on return.
        let setup = (|| -> Result<_, PtyError> {
            let reader = master
                .try_clone_reader()
                .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))?;

            // The master writer, wrapped in Arc<Mutex<>> for shared access.
            #[cfg(test)]
            if let Some(e) = test_seam::take("take-writer") {
                return Err(PtyError::ProcessSpawnError(e.to_string()));
            }
            let writer = master
                .take_writer()
                .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))?;
            let writer = Arc::new(Mutex::new(writer));

            // Background input writer (card 01a218f2): writes enqueue onto a
            // bounded queue; the drain thread owns the tty write. Caller
            // throughput is enqueue-limited, not tty-round-trip-limited.
            let queue = InputWriterQueue::start(
                Arc::clone(&writer),
                Arc::clone(&self.terminal),
                Arc::clone(&self.recording_flag),
            )
            .map_err(|e| {
                PtyError::ProcessSpawnError(format!("failed to start pty-input-writer: {e}"))
            })?;
            Ok((reader, writer, queue))
        })();
        let (reader, writer, queue) = match setup {
            Ok(parts) => parts,
            Err(e) => {
                // Close both pty ends before reaping: an exiting session
                // leader stalls on macOS while its tty is still open, which
                // would block the reap's wait.
                drop(master);
                drop(held_slave);
                reap_failed_child(child);
                return Err(e);
            }
        };

        // Get child PID before storing
        let child_pid = child.process_id();

        // Store the PTY master and child
        self.pty_master = Some(master);
        self.held_slave = held_slave;
        self.child = Some(child);
        self.writer = Some(writer);
        self.input_queue = Some(Arc::new(queue));
        self.running.store(true, Ordering::SeqCst);
        self.child_pid = child_pid;
        self.owner_pid = std::process::id();
        // A fresh record, not a cleared one: a previous reader still
        // draining keeps the old child's record (SEC-125).
        let previous = std::mem::replace(&mut self.reaped, Arc::new(Mutex::new(None)));
        let input = self.input_handle();
        *self.current_input.lock() = input;

        if let Err(e) = self.start_reader_thread(reader, child_pid) {
            // Everything is installed and the child is live: the same
            // teardown a respawn runs stops the queue, closes the master
            // and reaps the child, leaving the never-started shape.
            self.running.store(false, Ordering::SeqCst);
            self.cleanup_previous_session();
            // That recorded the killed child, which never started a session:
            // the last child's status stands.
            self.reaped = previous;
            return Err(PtyError::ProcessSpawnError(format!(
                "failed to start pty-reader: {e}"
            )));
        }

        Ok(())
    }

    /// Spawn a login shell.
    ///
    /// The `-l` flag is passed to the shell, which makes bash:
    /// 1. Read `/etc/profile` and `~/.bash_profile`
    /// 2. Report `shopt login_shell` as ON
    ///
    /// Note: `$0` will show the shell path (not `-bash`) because portable-pty's
    /// CommandBuilder uses args[0] for both path resolution AND arg0. The `-l`
    /// flag provides full login shell behavior regardless.
    #[allow(clippy::borrowed_box)]
    pub(super) fn spawn_login_shell(
        &self,
        #[cfg_attr(not(unix), allow(unused_variables))] shell_path: &str,
        _args: &[&str],
        cmd_builder: &CommandBuilder,
        slave: &Box<dyn portable_pty::SlavePty + Send>,
        _additional_env: Option<HashMap<String, String>>,
    ) -> Result<Box<dyn portable_pty::Child + Send + Sync>, PtyError> {
        #[cfg(unix)]
        {
            let shell_basename = shell_path.rsplit('/').next().unwrap_or(shell_path);

            debug::log(
                debug::DebugLevel::Info,
                "PTY_SPAWN",
                &format!(
                    "Spawning login shell: {} -l (login_shell via -l flag)",
                    shell_basename
                ),
            );
        }

        slave
            .spawn_command(cmd_builder.clone())
            .map_err(|e| PtyError::ProcessSpawnError(e.to_string()))
    }

    /// Check if the process is still running
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Liveness for periodic pollers: the reader flag first, then the OS
    /// child handle. On Windows ConPTY the pipe read stays blocked after the
    /// child exits (conhost keeps its end open), so the reader thread never
    /// flips `running` — measured: a cmd.exe pane exits in ~250 ms while the
    /// flag stays true for 15+ s. A reaper that only trusts the flag never
    /// reaps on Windows; this poll asks the OS when the flag claims alive.
    pub fn poll_running(&mut self) -> bool {
        if self.reaped.lock().is_some() {
            return false;
        }
        if !self.running.load(Ordering::SeqCst) {
            // The reader saw the end of the output. That normally means the
            // child is gone, but its exit status can lag its last closed
            // descriptor by a moment: ask the OS before calling the pane
            // dead, or a reaper that runs at once records a death with no
            // code. Once the grace has passed the flag decides, as it did
            // on the next pass of a periodic reaper.
            return match self.try_wait() {
                Ok(Some(_)) => false,
                Ok(None) => self.exit_is_recent(),
                Err(_) => false,
            };
        }
        match self.try_wait() {
            // Still waiting on the OS: alive. A poll error is not evidence
            // of death — report alive and let the next pass retry.
            Ok(Some(_)) => false,
            Ok(None) | Err(_) => true,
        }
    }

    /// Whether the reader saw the end of the output and the child's exit
    /// status is not readable yet ([`PtySession::poll_running`] then says
    /// alive). True only within [`EXIT_STATUS_GRACE`] of the reader seeing
    /// it, so a reaper that asks again shortly finds the status; false once
    /// it has, once the grace has passed, and for a child whose output
    /// never ended.
    pub fn exit_status_pending(&mut self) -> bool {
        self.reaped.lock().is_none()
            && !self.running.load(Ordering::SeqCst)
            && self.exit_is_recent()
            && matches!(self.try_wait(), Ok(None))
    }

    /// Whether the reader saw the end of the output less than
    /// [`EXIT_STATUS_GRACE`] ago.
    fn exit_is_recent(&self) -> bool {
        let seen_ms = self.exit_seen_at.load(Ordering::SeqCst);
        if seen_ms == 0 {
            return false;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        now_ms.saturating_sub(seen_ms) < EXIT_STATUS_GRACE.as_millis() as u64
    }

    /// Return the PID of the spawned child process (shell or command).
    ///
    /// Returns `None` if no process has been spawned yet, if the platform
    /// does not expose the PID (unusual), or once [`Self::try_wait`],
    /// [`Self::wait`] or [`Self::kill`] has observed the exit: the reaped
    /// PID is released to the OS and may belong to another process
    /// (SEC-125).
    pub fn child_pid(&self) -> Option<u32> {
        if self.reaped.lock().is_some() {
            None
        } else {
            self.child_pid
        }
    }

    /// The child's process handle. It belongs to the session and closes
    /// with it: a caller that needs it to outlive the child takes a copy.
    #[cfg(windows)]
    pub fn child_process_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        self.child.as_ref().and_then(|child| child.as_raw_handle())
    }

    /// Try to get the exit status without blocking
    ///
    /// A child that something else reaped (SIGCHLD ignored) has exit code 0.
    /// Returns None if the process hasn't exited yet. Once the exit has
    /// been observed, every later call returns the recorded code.
    pub fn try_wait(&mut self) -> Result<Option<i32>, PtyError> {
        self.observe_exit(|child| child.try_wait())
    }

    /// Wait for the process to exit and return its exit code, or the negated
    /// signal number if a signal killed it
    ///
    /// This blocks until the process exits. The reap record stays locked
    /// through the wait; the reader thread only `try_lock`s it, so a child
    /// blocked on PTY output cannot deadlock against this call.
    pub fn wait(&mut self) -> Result<i32, PtyError> {
        let code = self.observe_exit(|child| child.wait().map(Some))?;
        Ok(code.expect("a blocking wait always yields an exit status"))
    }

    /// The exit-observation shared by [`Self::try_wait`] and [`Self::wait`]:
    /// with the reap record locked, return the recorded code, or run
    /// `query` against the child and record the status it reports. Once a
    /// code is known the session is marked not running. `query` returning
    /// `None` (still running) leaves the record untouched.
    fn observe_exit(
        &mut self,
        query: impl FnOnce(
            &mut (dyn Child + Send + Sync),
        ) -> std::io::Result<Option<portable_pty::ExitStatus>>,
    ) -> Result<Option<i32>, PtyError> {
        let owner = self.owner_pid;
        let Some(child) = self.child.as_mut() else {
            // A spawn that failed took the last child; its status stays.
            let code = *self.reaped.lock();
            return code.map(Some).ok_or(PtyError::NotStartedError);
        };
        let mut record = self.reaped.lock();
        let code = match *record {
            Some(code) => code,
            None => {
                let waited = query(child.as_mut());
                match reaped_code(child.as_mut(), waited, owner)? {
                    Some(code) => {
                        *record = Some(code);
                        code
                    }
                    None => return Ok(None),
                }
            }
        };
        self.running.store(false, Ordering::SeqCst);
        self.notify_exit();
        Ok(Some(code))
    }

    /// Reap a child that has already exited, waiting briefly for a status
    /// that lags the end of the output. A child that is still alive is left
    /// alone and nothing is signalled. For `Drop`: no exit callback runs.
    pub(super) fn reap_exited(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let mut record = self.reaped.lock();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while record.is_none() {
            let waited = child.try_wait();
            match reaped_code(child.as_mut(), waited, self.owner_pid) {
                Ok(Some(code)) => *record = Some(code),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => break,
            }
        }
    }

    /// Kill the process
    ///
    /// A no-op once the exit has been observed: the reaped PID is released
    /// and may belong to another process (SEC-125).
    pub fn kill(&mut self) -> Result<(), PtyError> {
        if let Some(ref mut child) = self.child {
            let mut record = self.reaped.lock();
            // The kill sends raw signals, so it may only run while the record
            // says unreaped.
            // Senders wait while the kill runs: the dying child frees queue
            // space, which would let a blocked write report success.
            let queue = self.input_queue.as_deref();
            if let Some(queue) = queue {
                queue.hold();
            }
            if record.is_none() {
                if let Err(e) = kill_child(child.as_mut(), self.owner_pid) {
                    if let Some(queue) = queue {
                        queue.release();
                    }
                    return Err(PtyError::IoError(e));
                }
                // `kill_child` escalates SIGHUP → SIGKILL but never waits for
                // the SIGKILL, so a child that ignores SIGHUP (a shell that trapped
                // it) would stay a zombie until this process exits. SIGKILL
                // cannot be trapped, so a bounded poll reaps it here. When the
                // grace loop already reaped it, std's cached status still
                // answers the first poll.
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                while std::time::Instant::now() < deadline {
                    let waited = child.try_wait();
                    match reaped_code(child.as_mut(), waited, self.owner_pid) {
                        Ok(Some(code)) => {
                            *record = Some(code);
                            break;
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => break,
                    }
                }
            }
            self.running.store(false, Ordering::SeqCst);
            if let Some(queue) = queue {
                queue.abort();
            }
            self.notify_exit();
            Ok(())
        } else if self.reaped.lock().is_some() {
            Ok(())
        } else {
            Err(PtyError::NotStartedError)
        }
    }
}
