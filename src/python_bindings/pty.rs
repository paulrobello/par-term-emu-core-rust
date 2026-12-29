//! Python wrapper for PtySession - terminal with PTY support
//!
//! This module provides the PyPtyTerminal struct, a Python-facing wrapper around
//! the Rust PtySession implementation. It enables interactive terminal sessions
//! with pseudo-terminal (PTY) support, including process spawning, input/output
//! handling, and advanced terminal features.
//!
//! The PyPtyTerminal struct provides:
//! - Process spawning with environment and working directory configuration
//! - Non-blocking PTY communication for interactive shells
//! - Terminal content queries and snapshots
//! - Advanced text selection and analysis utilities
//! - Graphics (Sixel) support with rendering options
//! - Shell integration (OSC 133) state tracking
//! - Clipboard, keyboard, and mouse protocol support
//! - Screenshot generation in multiple formats
//! - Buffer statistics and content search capabilities

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::pty_session;
use crate::terminal::MacroEngine;

/// A Python size argument as the `u16` a PTY `winsize` field holds — an
/// out-of-range value is a `ValueError`, not a silent truncation (QA-182).
fn to_u16(name: &str, value: usize) -> PyResult<u16> {
    u16::try_from(value)
        .map_err(|_| PyValueError::new_err(format!("{name} {value} exceeds {}", u16::MAX)))
}

/// An unknown id is a `ValueError`; any other coprocess failure is a
/// `RuntimeError`.
fn coprocess_error(message: String) -> PyErr {
    if message.starts_with("Coprocess ") && message.ends_with(" not found") {
        PyValueError::new_err(message)
    } else {
        PyRuntimeError::new_err(message)
    }
}

/// Python wrapper for PtySession - a terminal with PTY support
#[pyclass(name = "PtyTerminal", frozen)]
pub struct PyPtyTerminal {
    /// `PtySession` is not `Sync`; the lock lets any Python thread hold the
    /// object. Never held across a Python call. The spawns and `kill()` hold
    /// it with the GIL released, so wait for it through `session()`.
    /// The class is `frozen`: no method takes an exclusive borrow, so none is
    /// refused while another thread is inside a `wait*()` call.
    inner: parking_lot::Mutex<pty_session::PtySession>,
    /// The session's terminal, for reads that need no session lock.
    terminal: std::sync::Arc<parking_lot::RwLock<crate::terminal::Terminal>>,
    /// Pid of the process that spawned the child, 0 before any spawn.
    spawner_pid: AtomicU32,
    /// Terminal writes that do not wait for `inner`.
    writer: pty_session::TerminalWriter,
}

impl PyPtyTerminal {
    /// Lock the session, releasing the GIL while another thread holds it:
    /// a write blocked on the tty must not freeze the interpreter.
    fn session(&self) -> parking_lot::MutexGuard<'_, pty_session::PtySession> {
        loop {
            if let Some(guard) = self.inner.try_lock() {
                return guard;
            }
            Python::attach(|py| {
                py.detach(|| std::thread::sleep(std::time::Duration::from_millis(1)))
            });
        }
    }
}

/// Ending the session waits for its child and reader thread, for seconds at
/// worst, so it runs without the GIL. Where the interpreter cannot be attached
/// to, the session ends in place.
impl Drop for PyPtyTerminal {
    fn drop(&mut self) {
        let idle = pty_session::PtySession::new(1, 1, 0);
        let mut session = Some(std::mem::replace(self.inner.get_mut(), idle));
        Python::try_attach(|py| py.detach(|| drop(session.take())));
    }
}

// ARC-003/QA-001: unified Terminal access so shared methods can be emitted once
// (see `python_bindings::common`).
impl crate::python_bindings::common::TerminalAccess for PyPtyTerminal {
    fn term_ref(&self) -> impl std::ops::Deref<Target = crate::terminal::Terminal> {
        // Shared read access — multiple Python read queries can proceed
        // concurrently (ARC-009). Methods using term_ref are &self-only
        // (Deref, not DerefMut), so the compiler guarantees they don't mutate.
        self.terminal.read()
    }
    fn export_text_full(&self) -> String {
        self.session().export_text()
    }
    fn export_styled_full(&self) -> String {
        self.session().export_styled()
    }
    fn scrollback_full(&self) -> Vec<String> {
        self.session().scrollback()
    }
}

impl PyPtyTerminal {
    /// What the shared setter macros write through. It takes no session lock.
    ///
    /// The lock holder may need the GIL to finish (a getter building its
    /// result can run a finalizer), so the GIL is released between short
    /// waits. The bounded wait keeps this writer's place in the lock's queue,
    /// which a plain try-lock would lose to the PTY reader.
    fn term_mut(&self) -> impl std::ops::DerefMut<Target = crate::terminal::Terminal> + '_ {
        let wait = std::time::Duration::from_millis(1);
        loop {
            if let Some(guard) = self.writer.write_within(wait) {
                return guard;
            }
            Python::attach(|py| py.detach(|| std::thread::sleep(wait)));
        }
    }
}

// ARC-003/QA-001 validation: shared getters generated from one definition.
crate::python_bindings::common::impl_terminal_simple_getters!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_query_getters!(PyPtyTerminal);

/// [`pty_session::UpdateWaiter::wait_for_update`] without the GIL, in slices
/// so that signal handlers (Ctrl-C) run while it waits.
fn wait_for_update_or_signal(
    py: pyo3::Python<'_>,
    waiter: &pty_session::UpdateWaiter,
    since: u64,
    deadline: std::time::Instant,
) -> PyResult<Option<u64>> {
    let slice = std::time::Duration::from_millis(100);
    loop {
        // Sampled first: the last update of an exiting child is still seen.
        let running = waiter.is_running();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let next = py.detach(|| waiter.wait_for_update(since, remaining.min(slice)));
        if next.is_some() || !running || remaining <= slice {
            return Ok(next);
        }
        py.check_signals()?;
    }
}

/// How long `wait()` waits, after the child exited, for the reader to apply
/// the rest of its output.
const OUTPUT_END_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

impl PyPtyTerminal {
    /// Sleeps with neither the GIL nor the session lock held, so the reader
    /// and its callbacks keep running.
    fn await_output_end(&self, py: pyo3::Python<'_>) -> PyResult<()> {
        let started = std::time::Instant::now();
        // ConPTY keeps the pipe open after the child exits, so on Windows a
        // quiet screen is the end of the output.
        #[cfg(windows)]
        let mut quiet = (self.session().update_generation(), started);
        loop {
            // A statement of its own: the lock is released before the sleep.
            let ended = self.session().output_ended();
            if ended || started.elapsed() >= OUTPUT_END_LIMIT {
                return Ok(());
            }
            #[cfg(windows)]
            {
                let generation = self.session().update_generation();
                if generation != quiet.0 {
                    quiet = (generation, std::time::Instant::now());
                } else if quiet.1.elapsed() >= std::time::Duration::from_millis(100) {
                    return Ok(());
                }
            }
            py.check_signals()?;
            py.detach(|| std::thread::sleep(std::time::Duration::from_millis(2)));
        }
    }
}

// Geometry getters served from PtySession's wait-free mirror (ENH-023):
// a polling UI calling size()/cursor_position() many times per second never
// contends with the PTY reader thread's write lock during output bursts.
// Python surface identical to the plain Terminal's lock-based pair.
#[pymethods]
impl PyPtyTerminal {
    /// Get the current terminal dimensions
    ///
    /// Returns:
    ///     Tuple of (cols, rows)
    ///
    /// Example:
    ///     >>> pty = PtyTerminal(80, 24)
    ///     >>> pty.size()
    ///     (80, 24)
    fn size(&self) -> pyo3::PyResult<(usize, usize)> {
        Ok(self.session().size())
    }

    /// Get the cursor position
    ///
    /// Returns:
    ///     Tuple of (col, row)
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).cursor_position()
    ///     (0, 0)
    fn cursor_position(&self) -> pyo3::PyResult<(usize, usize)> {
        Ok(self.session().cursor_position())
    }
}
crate::python_bindings::common::impl_terminal_color_setters!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_state_setters!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_static_helpers!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_sixel_graphics!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_kitty_file_media!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_badge_session!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_progress_notifications!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_recording!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_cell_line_queries!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_content_misc!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_search_select!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_debug_snapshots!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_file_transfer!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_exports!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_screenshot_methods!(PyPtyTerminal);
crate::python_bindings::common::impl_terminal_resize_pixels!(
    PyPtyTerminal,
    /// Resize the PTY, including pixel dimensions
    ///
    /// Args:
    ///     cols: New columns
    ///     rows: New rows
    ///     pixel_width: Text area width in pixels
    ///     pixel_height: Text area height in pixels
);

impl crate::python_bindings::common::DeferredFlush for PyPtyTerminal {
    fn flush_deferred(
        slf: &pyo3::Bound<'_, Self>,
    ) -> PyResult<crate::terminal::ObserverDispatchBatch> {
        let this = slf.get();
        let (held, batch) = {
            let mut term = this.term_mut();
            let held = !term.synchronized_update_buffer().is_empty();
            (held, term.flush_synchronized_updates_deferred())
        };
        // After the terminal lock is released: the session lock is taken.
        if held {
            this.session().mark_updated();
        }
        Ok(batch)
    }
}

impl crate::python_bindings::common::PixelResize for PyPtyTerminal {
    fn apply_pixel_resize(
        slf: &pyo3::Bound<'_, Self>,
        cols: usize,
        rows: usize,
        pixel_width: usize,
        pixel_height: usize,
    ) -> PyResult<Option<crate::terminal::ObserverDispatchBatch>> {
        let (cols, rows) = (to_u16("cols", cols)?, to_u16("rows", rows)?);
        let width = to_u16("pixel_width", pixel_width)?;
        let height = to_u16("pixel_height", pixel_height)?;
        let inner = &slf.get().inner;
        // The resize locks the terminal, so no GIL.
        slf.py()
            .detach(move || inner.lock().resize_with_pixels(cols, rows, width, height))?;
        // The PTY session dispatches its own observers.
        Ok(None)
    }
}

/// Write `parts` to the child's input with the GIL released and no session
/// lock held, so `kill()` can end a write the child is not reading. The wait
/// for queue space is sliced so that signal handlers (Ctrl-C) run; a raised
/// one leaves nothing of the call queued.
fn write_pty(
    py: pyo3::Python<'_>,
    input: Option<pty_session::PtyInputHandle>,
    parts: &[&[u8]],
) -> PyResult<()> {
    let input = input.ok_or(crate::pty_error::PtyError::NotStartedError)?;
    let parts: Vec<Vec<u8>> = parts.iter().map(|part| part.to_vec()).collect();
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let slice = std::time::Duration::from_millis(100);
    loop {
        if let Some(sent) = py.detach(|| input.write_parts_within(&parts, slice)) {
            return sent.map_err(pyo3::PyErr::from);
        }
        py.check_signals()?;
    }
}

#[pymethods]
impl PyPtyTerminal {
    /// Create a new PTY terminal with the specified dimensions
    ///
    /// Args:
    ///     cols: Number of columns (width)
    ///     rows: Number of rows (height)
    ///     scrollback: Maximum number of scrollback lines (default: 10000)
    ///
    /// Returns:
    ///     PtyTerminal: A new terminal with no process spawned yet
    ///
    /// Example:
    ///     >>> term = PtyTerminal(80, 24)
    #[new]
    #[pyo3(signature = (cols, rows, scrollback=10000))]
    fn new(cols: usize, rows: usize, scrollback: usize) -> PyResult<Self> {
        crate::python_bindings::conversions::check_positive_dims(cols, rows)?;
        let inner = pty_session::PtySession::new(cols, rows, scrollback);
        Ok(Self {
            terminal: inner.terminal(),
            writer: inner.terminal_writer(),
            inner: parking_lot::Mutex::new(inner),
            spawner_pid: AtomicU32::new(0),
        })
    }

    /// Spawn a shell process (auto-detected from environment)
    ///
    /// On Unix: Uses $SHELL or defaults to /bin/bash
    /// On Windows: Uses %COMSPEC% or defaults to cmd.exe
    ///
    /// Args:
    ///     env: Optional dictionary of environment variables to set for the shell.
    ///          These are passed directly to the child process without modifying
    ///          the parent process environment (safe for multi-threaded apps).
    ///     cwd: Optional working directory path for the shell. Without it the shell
    ///          starts in the ``HOME`` of its environment (``USERPROFILE`` on Windows), not
    ///          in the directory of this process.
    #[pyo3(signature = (env=None, cwd=None))]
    fn spawn_shell(
        &self,
        py: pyo3::Python<'_>,
        env: Option<HashMap<String, String>>,
        cwd: Option<String>,
    ) -> PyResult<()> {
        // Cleaning up the previous child can block, so no GIL.
        py.detach(move || {
            let mut session = self.inner.lock();
            session.spawn_shell_with_env(env.as_ref(), cwd.as_deref())?;
            // Stored under the lock, so `__exit__` never pairs the new child
            // with the old pid.
            self.spawner_pid.store(std::process::id(), Ordering::SeqCst);
            Ok(())
        })
    }

    /// Spawn a process with the specified command and arguments
    ///
    /// A new program on the same terminal starts with a clean parser: an
    /// escape sequence or synchronized update the previous one left open is
    /// ended. The screen, scrollback, modes and character sets stay.
    ///
    /// Raises ``RuntimeError`` when the command cannot be run, including a
    /// script whose ``#!`` interpreter is missing and arguments over the
    /// kernel's limit.
    ///
    /// Args:
    ///     command: The command to execute
    ///     args: Optional list of command-line arguments
    ///     env: Optional dictionary of environment variables
    ///     cwd: Optional working directory path. Without it the program starts
    ///          in the ``HOME`` of its environment (``USERPROFILE`` on
    ///          Windows), not in the directory of this process, and on Unix a
    ///          relative command such as ``"sub/tool"`` is looked up there
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "exit 3"])
    ///     assert pty.wait() == 3
    ///     ```
    #[pyo3(signature = (command, args=None, env=None, cwd=None))]
    fn spawn(
        &self,
        py: pyo3::Python<'_>,
        command: &str,
        args: Option<Vec<String>>,
        env: Option<HashMap<String, String>>,
        cwd: Option<String>,
    ) -> PyResult<()> {
        // Convert args to &[&str]
        let args_refs: Vec<&str> = args
            .as_ref()
            .map(|v| v.iter().map(|s| s.as_str()).collect())
            .unwrap_or_default();

        py.detach(move || {
            let mut session = self.inner.lock();
            // `env` and `cwd` apply to this spawn only, not to later ones.
            session.spawn_with_env(command, &args_refs, env.as_ref(), cwd.as_deref())?;
            self.spawner_pid.store(std::process::id(), Ordering::SeqCst);
            Ok(())
        })
    }

    /// Write data to the PTY (send to the child process)
    ///
    /// The bytes are enqueued for a background writer thread and reach the tty
    /// in FIFO order; this call blocks only on the queue's backpressure window
    /// (16 chunks), never on the tty round trip. The GIL is released while the
    /// enqueue blocks, so other Python threads keep running, and signal
    /// handlers run: a ``KeyboardInterrupt`` raised out of a blocked write
    /// means none of that call's data was queued. A tty write failure is
    /// latched sticky and reported by a later `write` call.
    ///
    /// Args:
    ///     data: Bytes to write
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/cat")
    ///     pty.write(b"hello\n")
    ///     assert pty.wait_for_text("hello", timeout=5.0)
    ///     pty.kill()
    ///     ```
    fn write(&self, py: pyo3::Python<'_>, data: &[u8]) -> PyResult<()> {
        let input = self.session().input_handle();
        write_pty(py, input, &[data])
    }

    /// Write a string to the PTY (convenience method)
    ///
    /// Same enqueue semantics as [`PtyTerminal::write`].
    ///
    /// Args:
    ///     s: String to write
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/cat")
    ///     pty.write_str("hello\n")
    ///     assert pty.wait_for_text("hello", timeout=5.0)
    ///     pty.kill()
    ///     ```
    fn write_str(&self, py: pyo3::Python<'_>, s: &str) -> PyResult<()> {
        let input = self.session().input_handle();
        write_pty(py, input, &[s.as_bytes()])
    }

    /// Resize the PTY and terminal
    ///
    /// Sends SIGWINCH to the child process
    ///
    /// Args:
    ///     cols: New number of columns
    ///     rows: New number of rows
    ///
    /// Example:
    ///     >>> pty = PtyTerminal(80, 24)
    ///     >>> pty.resize(100, 30)
    ///     >>> pty.size()
    ///     (100, 30)
    fn resize(&self, py: pyo3::Python<'_>, cols: usize, rows: usize) -> PyResult<()> {
        crate::python_bindings::conversions::check_positive_dims(cols, rows)?;
        let (cols, rows) = (to_u16("cols", cols)?, to_u16("rows", rows)?);
        // The resize locks the terminal, so no GIL.
        py.detach(|| self.inner.lock().resize(cols, rows))?;
        Ok(())
    }

    // resize_pixels: provided by impl_terminal_resize_pixels! (ARC-006)

    /// Send a resize pulse (SIGWINCH) with the current size
    ///
    /// This re-sends SIGWINCH to the child process with the same dimensions.
    /// Useful for forcing applications like tmux to recalculate their layout.
    ///
    /// Example:
    ///     >>> pty = PtyTerminal(80, 24)
    ///     >>> pty.send_resize_pulse()
    fn send_resize_pulse(&self, py: pyo3::Python<'_>) -> PyResult<()> {
        py.detach(|| {
            let mut session = self.inner.lock();
            let (cols, rows) = session.size();
            session.resize(cols as u16, rows as u16)
        })?;
        Ok(())
    }

    /// Return the PID of the spawned child process.
    ///
    /// Returns:
    ///     PID as an integer. None before spawn, and after try_wait(),
    ///     wait() or kill() has observed the exit: the PID is released and
    ///     may belong to another process.
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     assert pty.child_pid() is None  # not spawned yet
    ///     pty.spawn("/bin/sh", args=["-c", "exit 0"])
    ///     assert isinstance(pty.child_pid(), int)
    ///     pty.wait()
    ///     assert pty.child_pid() is None  # released once the exit is observed
    ///     ```
    fn child_pid(&self) -> PyResult<Option<u32>> {
        Ok(self.session().child_pid())
    }

    /// Check if the process is still running
    ///
    /// Returns:
    ///     True if the process is running
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "sleep 30"])
    ///     assert pty.is_running()
    ///     pty.kill()
    ///     assert not pty.is_running()
    ///     ```
    fn is_running(&self) -> PyResult<bool> {
        Ok(self.session().is_running())
    }

    /// Wait for the process to exit and return its exit code
    ///
    /// This blocks until the process exits, then until what it wrote is on the
    /// screen. The second wait is bounded at 2 seconds: a background process
    /// that keeps the PTY open (or, on Windows, ConPTY itself) means the
    /// output never ends, and output can still arrive after this returns.
    /// try_wait() does not wait for output.
    ///
    /// Returns:
    ///     Exit code of the process
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "exit 3"])
    ///     assert pty.wait() == 3
    ///     ```
    fn wait(&self, py: pyo3::Python<'_>) -> PyResult<i32> {
        // Polling rather than a blocking wait: the GIL is released between
        // polls and signals (Ctrl-C) are still delivered.
        let mut pause = std::time::Duration::from_millis(1);
        let code = loop {
            // A statement of its own: the lock is released before the sleep.
            let status = self.session().try_wait()?;
            if let Some(code) = status {
                break code;
            }
            py.check_signals()?;
            py.detach(move || std::thread::sleep(pause));
            pause = (pause * 2).min(std::time::Duration::from_millis(20));
        };
        self.await_output_end(py)?;
        Ok(code)
    }

    /// Try to get the exit status without blocking
    ///
    /// Where the host ignores SIGCHLD or reaps the child itself, the status
    /// is lost and ``wait()`` and ``try_wait()`` report 0.
    ///
    /// Returns:
    ///     Exit code if the process has exited, None otherwise
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "sleep 30"])
    ///     assert pty.try_wait() is None  # still running
    ///     pty.kill()
    ///     assert pty.try_wait() is not None
    ///     ```
    fn try_wait(&self) -> PyResult<Option<i32>> {
        let status = self.session().try_wait()?;
        Ok(status)
    }

    /// Kill the process
    ///
    /// A no-op once the exit has been observed (try_wait(), wait() or an
    /// earlier kill()): the reaped PID may belong to another process.
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "sleep 30"])
    ///     pty.kill()
    ///     assert not pty.is_running()
    ///     ```
    fn kill(&self, py: pyo3::Python<'_>) -> PyResult<()> {
        // Reaping the killed child can take up to half a second.
        let inner = &self.inner;
        py.detach(|| inner.lock().kill())?;
        Ok(())
    }

    // Terminal query methods

    // content, __str__: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // title: provided by impl_terminal_query_getters! (ARC-003/QA-001)
    // export_text, export_styled: provided by impl_terminal_exports! (ARC-003/QA-001)

    // screenshot, screenshot_to_file, screenshot_config,
    // screenshot_to_file_config: provided by impl_terminal_screenshot_methods! (QA-004)

    // size, cursor_position: served from the wait-free geometry mirror
    // (the `#[pymethods]` block above the struct impl, ENH-023)

    // scrollback: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // scrollback_len: provided by impl_terminal_exports! (ARC-007)

    // scrollback_line: provided by impl_terminal_search_select! (ARC-003/QA-001)

    // get_line: provided by impl_terminal_exports! (ARC-007)

    // get_char: provided by impl_terminal_exports! (ARC-007)

    // is_line_wrapped, get_fg_color, get_bg_color, get_underline_color, get_attributes,
    // get_hyperlink, get_line_cells: provided by impl_terminal_cell_line_queries! (ARC-003/QA-001)

    // create_snapshot: provided by impl_terminal_exports! (ARC-007)

    /// Get the default shell for the current platform
    ///
    /// Returns:
    ///     Path to the default shell
    ///
    /// Example:
    ///     >>> isinstance(PtyTerminal.get_default_shell(), str)
    ///     True
    #[staticmethod]
    fn get_default_shell() -> PyResult<String> {
        Ok(pty_session::PtySession::get_default_shell())
    }

    /// Get the current update generation number
    ///
    /// This number is incremented every time the terminal content changes.
    /// Useful for detecting when to redraw in event loops.
    ///
    /// Returns:
    ///     The current generation number
    ///
    /// Example:
    ///     >>> isinstance(PtyTerminal(80, 24).update_generation(), int)
    ///     True
    fn update_generation(&self) -> PyResult<u64> {
        Ok(self.session().update_generation())
    }

    /// Check if the terminal has been updated since a given generation
    ///
    /// Args:
    ///     last_generation: The generation number from a previous call to update_generation()
    ///
    /// Returns:
    ///     True if updates have occurred since the given generation
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     gen = pty.update_generation()
    ///     pty.spawn("/bin/sh", args=["-c", "printf hi"])
    ///     assert pty.wait_for_update(gen, timeout=5.0) is not None
    ///     assert pty.has_updates_since(gen)
    ///     pty.wait()
    ///     ```
    fn has_updates_since(&self, last_generation: u64) -> PyResult<bool> {
        Ok(self.session().has_updates_since(last_generation))
    }

    /// Block until the terminal updates past a given generation
    ///
    /// A condition-variable wait signalled by the reader thread the moment
    /// applied content is visible — sub-millisecond wakeups where a
    /// ``time.sleep`` poll would miss or wait long. The GIL is released
    /// while blocking, so other Python threads (observers included) keep
    /// running.
    ///
    /// Args:
    ///     since: Generation number from a previous call to
    ///         :meth:`update_generation`
    ///     timeout: Maximum seconds to block (default 5.0)
    ///
    /// Returns:
    ///     The new generation number, or ``None`` on timeout or when the
    ///     child has exited with no new output (nothing further can arrive).
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     gen = pty.update_generation()
    ///     pty.spawn("/bin/sh", args=["-c", "printf hi"])
    ///     assert pty.wait_for_update(gen, timeout=5.0) is not None
    ///     pty.wait()
    ///     ```
    #[pyo3(signature = (since, timeout = 5.0))]
    fn wait_for_update(
        &self,
        py: pyo3::Python<'_>,
        since: u64,
        timeout: f64,
    ) -> PyResult<Option<u64>> {
        // PtySession is not Sync (Send-only PTY handle), so the detached
        // wait runs on a cloned waiter instead of a &self borrow.
        let timeout = crate::python_bindings::conversions::timeout_duration(timeout)?;
        let waiter = self.session().update_waiter();
        wait_for_update_or_signal(py, &waiter, since, std::time::Instant::now() + timeout)
    }

    /// Block until a string appears in the terminal content
    ///
    /// Re-checks after every applied update (same signal as
    /// :meth:`wait_for_update`), so it wakes the moment the text lands
    /// rather than on a sleep cadence. The GIL is released while blocking.
    ///
    /// Args:
    ///     needle: The text to wait for
    ///     timeout: Maximum seconds to block (default 5.0)
    ///     scrollback: Also search scrollback history (default ``False`` —
    ///         only the visible screen is searched). History and screen are
    ///         searched in printed order with wrapped lines joined, as
    ///         ``export_text()`` returns them. Trailing spaces are removed
    ///         from every line but the cursor's, which keeps the spaces up to
    ///         the cursor, so a prompt such as ``"login: "`` is found
    ///
    /// Returns:
    ///     ``True`` if the text appeared within the timeout.
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/sh", args=["-c", "printf ready; sleep 30"])
    ///     assert pty.wait_for_text("ready", timeout=5.0)
    ///     pty.kill()
    ///     ```
    #[pyo3(signature = (needle, timeout = 5.0, scrollback = false))]
    fn wait_for_text(
        &self,
        py: pyo3::Python<'_>,
        needle: String,
        timeout: f64,
        scrollback: bool,
    ) -> PyResult<bool> {
        let timeout = crate::python_bindings::conversions::timeout_duration(timeout)?;
        let deadline = std::time::Instant::now() + timeout;
        let (waiter, mut seen) = {
            let session = self.session();
            (session.update_waiter(), session.update_generation())
        };
        let mut history = pty_session::HistorySearch::new(needle.clone());
        let mut found = |whole: bool| {
            let t = self.terminal.read();
            if whole {
                history.restart();
            }
            t.content().contains(&needle)
                || history.on_screen(&t)
                || (scrollback && history.found_in(&t))
        };
        loop {
            if py.detach(|| found(false)) {
                return Ok(true);
            }
            // Under continuous output there is always a newer generation, so
            // the wait below never reports the timeout.
            if std::time::Instant::now() >= deadline {
                return Ok(py.detach(|| found(true)));
            }
            match wait_for_update_or_signal(py, &waiter, seen, deadline)? {
                Some(next) => seen = next,
                // Content that raced the last generation check gets one look.
                None => return Ok(py.detach(|| found(true))),
            }
            py.check_signals()?;
        }
    }

    /// Get the current bell event count
    ///
    /// This counter increments each time the terminal receives a bell character (BEL/\\x07).
    /// Applications can poll this to detect bell events for visual bell implementations.
    ///
    /// Returns:
    ///     The total number of bell events received since terminal creation
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).bell_count()
    ///     0
    fn bell_count(&self) -> PyResult<u64> {
        Ok(self.session().bell_count())
    }

    // === Coprocess Management ===

    /// Start a new coprocess
    ///
    /// The coprocess receives terminal output on its stdin (if copy_terminal_output
    /// is True) and its stdout is buffered for reading via read_from_coprocess().
    /// At most 1 MiB of output waits for a coprocess that reads slower than
    /// the terminal prints; past that, chunks are dropped (lines are cut at
    /// the gap) and :meth:`read_coprocess_errors` reports the byte count.
    ///
    /// Args:
    ///     config: CoprocessConfig with command and options
    ///
    /// Returns:
    ///     int: Coprocess ID for future reference
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("grep", args=["ERROR"]))
    ///     assert coproc_id in pty.list_coprocesses()
    ///     pty.stop_coprocess(coproc_id)
    ///     ```
    fn start_coprocess(&self, config: super::types::PyCoprocessConfig) -> PyResult<u64> {
        let rust_config = crate::coprocess::CoprocessConfig::from(&config);
        self.session()
            .start_coprocess(rust_config)
            .map_err(PyRuntimeError::new_err)
    }

    /// Stop a coprocess by ID
    ///
    /// Args:
    ///     coprocess_id: ID of the coprocess to stop
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("cat"))
    ///     pty.stop_coprocess(coproc_id)
    ///     assert pty.list_coprocesses() == []
    ///     ```
    fn stop_coprocess(&self, coprocess_id: u64) -> PyResult<()> {
        self.session()
            .stop_coprocess(coprocess_id)
            .map_err(coprocess_error)
    }

    /// Write data to a coprocess's stdin
    ///
    /// Args:
    ///     coprocess_id: ID of the coprocess
    ///     data: Bytes to write
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("cat"))
    ///     pty.write_to_coprocess(coproc_id, b"ping\n")
    ///     import time
    ///     lines = []
    ///     deadline = time.monotonic() + 5
    ///     while not lines and time.monotonic() < deadline:
    ///         lines = pty.read_from_coprocess(coproc_id)
    ///         time.sleep(0.01)
    ///     assert lines == ["ping"]
    ///     pty.stop_coprocess(coproc_id)
    ///     ```
    fn write_to_coprocess(
        &self,
        py: pyo3::Python<'_>,
        coprocess_id: u64,
        data: &[u8],
    ) -> PyResult<()> {
        let data = data.to_vec();
        py.detach(move || self.inner.lock().write_to_coprocess(coprocess_id, &data))
            .map_err(coprocess_error)
    }

    /// Read buffered output from a coprocess (drains the buffer)
    ///
    /// Args:
    ///     coprocess_id: ID of the coprocess
    ///
    /// Returns:
    ///     list[str]: Lines of output from the coprocess
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("echo", args=["ready"]))
    ///     import time
    ///     lines = []
    ///     deadline = time.monotonic() + 5
    ///     while not lines and time.monotonic() < deadline:
    ///         lines = pty.read_from_coprocess(coproc_id)
    ///         time.sleep(0.01)
    ///     assert lines == ["ready"]
    ///     pty.stop_coprocess(coproc_id)
    ///     ```
    fn read_from_coprocess(&self, coprocess_id: u64) -> PyResult<Vec<String>> {
        self.session()
            .read_from_coprocess(coprocess_id)
            .map_err(coprocess_error)
    }

    /// List all coprocess IDs
    ///
    /// Returns:
    ///     list[int]: List of active coprocess IDs
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).list_coprocesses()
    ///     []
    fn list_coprocesses(&self) -> PyResult<Vec<u64>> {
        Ok(self.session().list_coprocesses())
    }

    /// Check if a coprocess is still running
    ///
    /// Args:
    ///     coprocess_id: ID of the coprocess
    ///
    /// Returns:
    ///     bool | None: True if running, False if exited, None if not found
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("cat"))
    ///     assert pty.coprocess_status(coproc_id) is True
    ///     assert pty.coprocess_status(9999) is None  # unknown id
    ///     pty.stop_coprocess(coproc_id)
    ///     ```
    fn coprocess_status(&self, coprocess_id: u64) -> PyResult<Option<bool>> {
        Ok(self.session().coprocess_status(coprocess_id))
    }

    /// Read buffered stderr output from a coprocess (drains the buffer)
    ///
    /// Terminal output dropped because the coprocess was not reading its
    /// stdin is reported here too, as one line with the byte count.
    ///
    /// Args:
    ///     coprocess_id: ID of the coprocess
    ///
    /// Returns:
    ///     list[str]: Lines of stderr output from the coprocess
    ///
    /// Example:
    ///     ```python
    ///     import time
    ///     pty = PtyTerminal(80, 24)
    ///     coproc_id = pty.start_coprocess(CoprocessConfig("sh", args=["-c", "echo oops >&2"]))
    ///     errors = []
    ///     deadline = time.monotonic() + 5
    ///     while not errors and time.monotonic() < deadline:
    ///         errors = pty.read_coprocess_errors(coproc_id)
    ///         time.sleep(0.01)
    ///     assert errors == ["oops"]
    ///     pty.stop_coprocess(coproc_id)
    ///     ```
    fn read_coprocess_errors(&self, coprocess_id: u64) -> PyResult<Vec<String>> {
        self.session()
            .read_coprocess_errors(coprocess_id)
            .map_err(coprocess_error)
    }

    // mouse_mode: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // cursor_visible: provided by impl_terminal_simple_getters! (ARC-003/QA-001)

    // keyboard_flags: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_keyboard_flags: provided by impl_terminal_exports! (ARC-007)

    // query_keyboard_flags: provided by impl_terminal_exports! (ARC-007)

    // insert_mode: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // line_feed_new_line_mode: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // push_keyboard_flags: provided by impl_terminal_exports! (ARC-007)

    // pop_keyboard_flags: provided by impl_terminal_exports! (ARC-007)

    /// Force set keyboard protocol flags directly (bypasses protocol sequences)
    ///
    /// Unlike set_keyboard_flags() which sends CSI sequences to the application,
    /// this method directly modifies the terminal's internal keyboard_flags state.
    /// Useful for resetting stuck keyboard protocol when applications fail to
    /// properly disable it on exit.
    ///
    /// Args:
    ///     flags: Keyboard protocol flags to set (0 = normal mode)
    ///
    /// Example:
    ///     >>> pty = PtyTerminal(80, 24)
    ///     >>> pty.force_set_keyboard_flags(0)  # Reset to normal mode
    ///     >>> pty.keyboard_flags()
    ///     0
    fn force_set_keyboard_flags(&self, flags: u16) -> PyResult<()> {
        let mut term = self.term_mut();
        term.set_keyboard_flags(flags);
        Ok(())
    }

    // clipboard: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // set_clipboard: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // allow_clipboard_read: provided by impl_terminal_simple_getters! (ARC-003/QA-001)

    // set_allow_clipboard_read: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // allow_clipboard_write: provided by impl_terminal_simple_getters! (SEC-003)

    // set_allow_clipboard_write: provided by impl_terminal_state_setters! (SEC-003)

    // default_fg: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_default_fg: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // query_default_fg: provided by impl_terminal_exports! (ARC-007)

    // default_bg: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_default_bg: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // query_default_bg: provided by impl_terminal_exports! (ARC-007)

    // Get cursor color: provided by impl_terminal_simple_getters! (ARC-003/QA-001)

    // set_cursor_color: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // query_cursor_color: provided by impl_terminal_exports! (ARC-007)

    // set_ansi_palette_color: provided by impl_terminal_exports! (ARC-007)

    // set_link_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_bold_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_cursor_guide_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_badge_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_match_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_selection_bg_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_selection_fg_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_use_bold_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // set_bold_brightening: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // faint_text_alpha: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_faint_text_alpha: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // set_use_underline_color: provided by impl_terminal_color_setters! (ARC-003/QA-001)

    // cursor_style: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // set_cursor_style: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // is_alt_screen_active: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // focus_tracking: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // get_focus_in_event, get_focus_out_event: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // bracketed_paste: provided by impl_terminal_simple_getters! (ARC-003/QA-001)

    // get_paste_start, get_paste_end: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    /// Paste text content into terminal with bracketed paste support
    ///
    /// If bracketed paste mode is enabled, wraps the content with ESC[200~ and ESC[201~
    /// Otherwise, writes the content directly to the PTY
    ///
    /// Between the markers, every end marker in `content` (ESC[201~ and its
    /// U+009B form) is removed, so the text cannot end the paste early and
    /// have the rest read as typed input. Without bracketed paste the content
    /// is written unchanged.
    ///
    /// The GIL is released while the underlying writes block, so other
    /// Python threads keep running.
    ///
    /// Args:
    ///     content: String content to paste
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.spawn("/bin/cat")
    ///     pty.paste("hello")
    ///     assert pty.wait_for_text("hello", timeout=5.0)
    ///     pty.kill()
    ///     ```
    fn paste(&self, py: pyo3::Python<'_>, content: &str) -> PyResult<()> {
        // QA-221: PtySession::write takes terminal.write() to record input
        // WHEN a recording is running (card 01a218f2), so a read guard held
        // across self.write() is a read-to-write self-deadlock on the
        // parking_lot RwLock, and any guard held across the PTY write
        // starves the reader thread. Snapshot the sequences under a short
        // lock and write with no guard held.
        let (start, end) = {
            let terminal = std::sync::Arc::clone(&self.terminal);
            let term = terminal.read();
            (
                term.bracketed_paste_start().to_vec(),
                term.bracketed_paste_end().to_vec(),
            )
        };

        let body = if start.is_empty() {
            std::borrow::Cow::Borrowed(content.as_bytes())
        } else {
            std::borrow::Cow::Owned(crate::terminal::Terminal::strip_paste_end(
                content.as_bytes(),
            ))
        };

        // QA-224: the write can park on a full PTY buffer. One multi-part
        // write releases the GIL and keeps the brackets together.
        let parts: Vec<&[u8]> = [&start[..], &body[..], &end[..]]
            .into_iter()
            .enumerate()
            .filter(|(i, part)| *i == 1 || !part.is_empty())
            .map(|(_, part)| part)
            .collect();
        let input = self.session().input_handle();
        write_pty(py, input, &parts)
    }

    // synchronized_updates: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // flush_synchronized_updates: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // Device query response methods
    // drain_responses, has_pending_responses, has_notifications, take_notifications,
    // drain_notifications, progress_bar, has_progress, progress_value, progress_state,
    // set_progress, clear_progress: provided by impl_terminal_progress_notifications! (ARC-003/QA-001)

    // debug_snapshot_buffer, debug_snapshot_grid, debug_snapshot_primary,
    // debug_snapshot_alt, debug_log_snapshot:
    //   provided by impl_terminal_debug_snapshots! (ARC-003/QA-001)

    // shell_integration_state: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // current_directory: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // accept_osc7: provided by impl_terminal_simple_getters! (ARC-003/QA-001)

    // set_accept_osc7: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // answerback_string: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_answerback_string: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // width_config: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // set_width_config: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // set_ambiguous_width: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // set_unicode_version: provided by impl_terminal_state_setters! (ARC-003/QA-001)

    // char_width: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // disable_insecure_sequences, set_disable_insecure_sequences:
    //   provided by impl_terminal_content_misc! (ARC-003/QA-001)

    /// Get current debug information as a dictionary
    ///
    /// Returns:
    ///     Dictionary containing terminal state for debugging
    ///
    /// Example:
    ///     >>> isinstance(PtyTerminal(80, 24).debug_info(), dict)
    ///     True
    fn debug_info(&self) -> PyResult<HashMap<String, String>> {
        // Session before terminal, and never the session lock under a
        // terminal guard: a resize holds the first and waits for the second.
        let (running, generation) = {
            let session = self.session();
            (session.is_running(), session.update_generation())
        };
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();

        let mut info = HashMap::new();
        let (cols, rows) = term.size();
        let cursor = term.cursor();

        info.insert("size".to_string(), format!("{}x{}", cols, rows));
        info.insert(
            "cursor_pos".to_string(),
            format!("({},{})", cursor.col, cursor.row),
        );
        info.insert("cursor_visible".to_string(), cursor.visible.to_string());
        info.insert(
            "alt_screen_active".to_string(),
            term.is_alt_screen_active().to_string(),
        );
        info.insert(
            "scrollback_len".to_string(),
            term.scrollback().len().to_string(),
        );
        info.insert("title".to_string(), term.title().to_string());
        info.insert("pty_running".to_string(), running.to_string());
        info.insert("update_generation".to_string(), generation.to_string());

        Ok(info)
    }

    // Sixel graphics methods
    // graphics_at_row, graphics_count, graphics, clear_graphics:
    //   provided by impl_terminal_sixel_graphics! (ARC-003/QA-001)
    // update_animations: provided by impl_terminal_exports! (ARC-003/QA-001)

    fn __repr__(&self) -> PyResult<String> {
        let (cols, rows) = self.session().size();
        let running = if self.session().is_running() {
            "running"
        } else {
            "stopped"
        };
        Ok(format!(
            "PtyTerminal(cols={}, rows={}, status={})",
            cols, rows, running
        ))
    }

    // __str__: provided by impl_terminal_content_misc! (ARC-003/QA-001)

    // Context manager support
    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        Ok(slf)
    }

    fn __exit__(
        &self,
        py: pyo3::Python<'_>,
        _exc_type: Option<&Bound<'_, PyAny>>,
        _exc_value: Option<&Bound<'_, PyAny>>,
        _traceback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        // Kill the process if still running, or reap it if it has exited. A
        // forked child leaving the block shares the handle but does not own
        // the process.
        if self.spawner_pid.load(Ordering::SeqCst) == std::process::id() {
            if self.session().is_running() {
                let _ = self.kill(py);
            } else {
                // The exit status can lag the end of the output.
                py.detach(|| {
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(200);
                    loop {
                        // A statement of its own: unlocked before the sleep.
                        let status = self.inner.lock().try_wait();
                        if !matches!(status, Ok(None)) || std::time::Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                });
            }
        }
        Ok(false) // Don't suppress exceptions
    }

    // ========== Text Extraction Utilities ==========
    // get_word_at, get_url_at, get_line_unwrapped:
    //   provided by impl_terminal_cell_line_queries! (ARC-003/QA-001)

    // select_word, find_text, find_next:
    //   provided by impl_terminal_search_select! (ARC-003/QA-001)

    // ========== Content Search ==========

    // ========== Buffer Statistics ==========

    // get_stats: provided by impl_terminal_exports! (ARC-007)

    // count_non_whitespace_lines: provided by impl_terminal_query_getters! (ARC-003/QA-001)

    // get_scrollback_usage: provided by impl_terminal_exports! (ARC-007)

    // find_matching_bracket, select_semantic_region:
    //   provided by impl_terminal_search_select! (ARC-003/QA-001)
    // export_html: provided by impl_terminal_exports! (ARC-003/QA-001)

    // ========== Static Utility Methods ==========
    // strip_ansi, measure_text_width, parse_color: provided by impl_terminal_static_helpers! (ARC-003/QA-001)
    // get_sixel_limits, set_sixel_limits, get_sixel_graphics_limit, set_sixel_graphics_limit,
    // get_dropped_sixel_graphics, get_sixel_stats: provided by impl_terminal_sixel_graphics! (ARC-003/QA-001)

    // start_recording, stop_recording, is_recording, record_output, record_input,
    // record_resize, record_marker, get_recording_session:
    //   provided by impl_terminal_recording! (ARC-003/QA-001)

    // export_asciicast: provided by impl_terminal_exports! (ARC-007)

    // export_asciicast_v3: provided by impl_terminal_exports! (ARC-007)

    // export_json: provided by impl_terminal_exports! (ARC-007)

    // === Macro Recording and Playback ===

    /// Load a macro into the library
    ///
    /// Args:
    ///     name: Name to store the macro under
    ///     macro: Macro object to load
    ///
    /// Example:
    ///     ```python
    ///     macro = Macro("greet")
    ///     macro.add_key("h")
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", macro)
    ///     assert pty.list_macros() == ["greet"]
    ///     ```
    fn load_macro(&self, name: String, macro_obj: &super::types::PyMacro) -> PyResult<()> {
        {
            let mut term = self.term_mut();
            MacroEngine::load_macro(&mut term, name, macro_obj.inner.clone());
        }
        Ok(())
    }

    /// Get a macro from the library
    ///
    /// Args:
    ///     name: Name of the macro to retrieve
    ///
    /// Returns:
    ///     Macro object if found, None otherwise
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", Macro("greet"))
    ///     assert pty.get_macro("greet").name == "greet"
    ///     assert pty.get_macro("missing") is None
    ///     ```
    fn get_macro(&self, name: String) -> PyResult<Option<super::types::PyMacro>> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::get_macro(&term, &name)
            .cloned()
            .map(super::types::PyMacro::from))
    }

    /// Remove a macro from the library
    ///
    /// Args:
    ///     name: Name of the macro to remove
    ///
    /// Returns:
    ///     Removed Macro object if found, None otherwise
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", Macro("greet"))
    ///     assert pty.remove_macro("greet").name == "greet"
    ///     assert pty.list_macros() == []
    ///     ```
    fn remove_macro(&self, name: String) -> PyResult<Option<super::types::PyMacro>> {
        let mut term = self.term_mut();
        Ok(MacroEngine::remove_macro(&mut term, &name).map(super::types::PyMacro::from))
    }

    /// List all macro names
    ///
    /// Returns:
    ///     List of macro names
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).list_macros()
    ///     []
    fn list_macros(&self) -> PyResult<Vec<String>> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::list_macros(&term))
    }

    /// Start playing a macro
    ///
    /// Args:
    ///     name: Name of the macro to play
    ///     speed: Playback speed multiplier (1.0 = normal, 2.0 = double speed)
    ///
    /// Example:
    ///     ```python
    ///     macro = Macro("greet")
    ///     macro.add_key("h")
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", macro)
    ///     pty.play_macro("greet", 1.0)
    ///     assert pty.is_macro_playing()
    ///     pty.stop_macro()
    ///     ```
    #[pyo3(signature = (name, speed=None))]
    fn play_macro(&self, name: String, speed: Option<f64>) -> PyResult<()> {
        let mut term = self.term_mut();
        MacroEngine::play_macro(&mut term, &name).map_err(PyValueError::new_err)?;
        if let Some(s) = speed {
            MacroEngine::set_macro_speed(&mut term, s);
        }
        Ok(())
    }

    /// Stop macro playback
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", Macro("greet"))
    ///     pty.play_macro("greet", 1.0)
    ///     pty.stop_macro()
    ///     assert not pty.is_macro_playing()
    ///     ```
    fn stop_macro(&self) -> PyResult<()> {
        {
            let mut term = self.term_mut();
            MacroEngine::stop_macro(&mut term);
        }
        Ok(())
    }

    /// Pause macro playback
    ///
    /// Example:
    ///     ```python
    ///     macro = Macro("greet")
    ///     macro.add_key("h")
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", macro)
    ///     pty.play_macro("greet", 1.0)
    ///     pty.pause_macro()
    ///     assert pty.is_macro_paused()
    ///     pty.stop_macro()
    ///     ```
    fn pause_macro(&self) -> PyResult<()> {
        {
            let mut term = self.term_mut();
            MacroEngine::pause_macro(&mut term);
        }
        Ok(())
    }

    /// Resume macro playback
    ///
    /// Example:
    ///     ```python
    ///     macro = Macro("greet")
    ///     macro.add_key("h")
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", macro)
    ///     pty.play_macro("greet", 1.0)
    ///     pty.pause_macro()
    ///     pty.resume_macro()
    ///     assert not pty.is_macro_paused()
    ///     pty.stop_macro()
    ///     ```
    fn resume_macro(&self) -> PyResult<()> {
        {
            let mut term = self.term_mut();
            MacroEngine::resume_macro(&mut term);
        }
        Ok(())
    }

    /// Set macro playback speed
    ///
    /// Args:
    ///     speed: Speed multiplier (0.1 to 10.0)
    ///
    /// Example:
    ///     >>> pty = PtyTerminal(80, 24)
    ///     >>> pty.set_macro_speed(2.0)
    fn set_macro_speed(&self, speed: f64) -> PyResult<()> {
        {
            let mut term = self.term_mut();
            MacroEngine::set_macro_speed(&mut term, speed);
        }
        Ok(())
    }

    /// Check if a macro is currently playing
    ///
    /// Returns:
    ///     True if a macro is playing, False otherwise
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).is_macro_playing()
    ///     False
    fn is_macro_playing(&self) -> PyResult<bool> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::is_macro_playing(&term))
    }

    /// Check if macro playback is paused
    ///
    /// Returns:
    ///     True if paused, False otherwise
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).is_macro_paused()
    ///     False
    fn is_macro_paused(&self) -> PyResult<bool> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::is_macro_paused(&term))
    }

    /// Get macro playback progress
    ///
    /// Returns:
    ///     Tuple of (current_event, total_events) if playing, None otherwise
    ///
    /// Example:
    ///     ```python
    ///     macro = Macro("greet")
    ///     macro.add_key("h")
    ///     macro.add_key("i")
    ///     pty = PtyTerminal(80, 24)
    ///     assert pty.get_macro_progress() is None  # nothing playing
    ///     pty.load_macro("greet", macro)
    ///     pty.play_macro("greet", 1.0)
    ///     assert pty.get_macro_progress() == (0, 2)
    ///     pty.stop_macro()
    ///     ```
    fn get_macro_progress(&self) -> PyResult<Option<(usize, usize)>> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::get_macro_progress(&term))
    }

    /// Get the name of the currently playing macro
    ///
    /// Returns:
    ///     Macro name if playing, None otherwise
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     pty.load_macro("greet", Macro("greet"))
    ///     pty.play_macro("greet", 1.0)
    ///     assert pty.get_current_macro_name() == "greet"
    ///     pty.stop_macro()
    ///     ```
    fn get_current_macro_name(&self) -> PyResult<Option<String>> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(MacroEngine::get_current_macro_name(&term))
    }

    /// Tick macro playback and send events to PTY
    ///
    /// Call this regularly (e.g., every 10ms) to advance macro playback
    ///
    /// Returns:
    ///     True if an event was processed, False otherwise
    fn tick_macro(&self, py: pyo3::Python<'_>) -> PyResult<bool> {
        let (bytes, processed) = {
            let mut term = self.term_mut();
            let before = MacroEngine::get_macro_progress(&term);
            let bytes = MacroEngine::tick_macro(&mut term);
            // `i < n` excludes the tick that only clears a playback whose last
            // key has already been sent.
            let processed = before.is_some_and(|(i, n)| {
                i < n && MacroEngine::get_macro_progress(&term).is_none_or(|(after, _)| after > i)
            });
            (bytes, processed)
        };

        if let Some(bytes) = bytes {
            let input = self.session().input_handle();
            write_pty(py, input, &[&bytes])?;
        }
        Ok(processed)
    }

    /// Get and clear screenshot triggers from macro playback
    ///
    /// Returns:
    ///     List of screenshot labels
    ///
    /// Example:
    ///     >>> PtyTerminal(80, 24).get_macro_screenshot_triggers()
    ///     []
    fn get_macro_screenshot_triggers(&self) -> PyResult<Vec<String>> {
        let mut term = self.term_mut();
        Ok(MacroEngine::get_macro_screenshot_triggers(&mut term))
    }

    /// Convert a recording session to a macro
    ///
    /// Args:
    ///     session: RecordingSession to convert
    ///     name: Name for the new macro
    ///
    /// Returns:
    ///     Macro object
    fn recording_to_macro(
        &self,
        session: &super::types::PyRecordingSession,
        name: String,
    ) -> PyResult<super::types::PyMacro> {
        let terminal = std::sync::Arc::clone(&self.terminal);
        let term = terminal.read();
        Ok(super::types::PyMacro::from(
            MacroEngine::recording_to_macro(&term, &session.inner, name),
        ))
    }

    // ========== Badge Format Support (OSC 1337 SetBadgeFormat) ==========
    // badge_format, set_badge_format, clear_badge_format, evaluate_badge,
    // get_badge_session_variable, set_badge_session_variable, get_badge_session_variables:
    //   provided by impl_terminal_badge_session! (ARC-003/QA-001)

    // =========================================================================
    // File Transfer API
    // =========================================================================
    // get_active_transfers, get_completed_transfers, get_transfer,
    // take_completed_transfer, cancel_file_transfer, send_upload_data,
    // cancel_upload, set_max_transfer_size, get_max_transfer_size:
    //   provided by impl_terminal_file_transfer! (ARC-003/QA-001)
}

// Rust-only methods (not exposed to Python)
#[cfg(feature = "streaming")]
impl PyPtyTerminal {
    /// Get a clone of the terminal Arc (for use in streaming server)
    pub(crate) fn get_terminal_arc(
        &self,
    ) -> std::sync::Arc<parking_lot::RwLock<crate::terminal::Terminal>> {
        std::sync::Arc::clone(&self.terminal)
    }

    /// Reach the locked session from another module's tests.
    #[cfg(test)]
    pub(crate) fn session_for_test<R>(
        &self,
        f: impl FnOnce(&mut pty_session::PtySession) -> R,
    ) -> R {
        f(&mut self.session())
    }

    /// Listen to raw output next to the session's callbacks, for a streaming
    /// server.
    #[cfg(feature = "streaming")]
    pub(crate) fn add_output_listener(&self, callback: crate::pty_session::OutputCallback) -> u64 {
        self.session().add_output_listener(callback)
    }

    /// Undo [`Self::add_output_listener`]; `false` if `id` is not registered.
    #[cfg(feature = "streaming")]
    pub(crate) fn remove_output_listener(&self, id: u64) -> bool {
        self.session().remove_output_listener(id)
    }

    /// Listen to output under the terminal write lock, for a streaming
    /// server to count it. `listener` must not block or run Python.
    #[cfg(feature = "streaming")]
    pub(crate) fn add_applied_listener(
        &self,
        listener: crate::pty_session::AppliedOutputCallback,
    ) -> u64 {
        self.writer.add_applied_listener(listener)
    }

    /// Undo [`Self::add_applied_listener`].
    #[cfg(feature = "streaming")]
    pub(crate) fn remove_applied_listener(&self, id: u64) -> bool {
        self.writer.remove_applied_listener(id)
    }

    /// The writer a streaming server sends input to; it follows respawns.
    pub(crate) fn input_writer(
        &self,
    ) -> std::sync::Arc<parking_lot::Mutex<Box<dyn std::io::Write + Send>>> {
        self.session().input_writer()
    }
}

#[cfg(all(test, unix))]
mod gil_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// BINDINGS-02: `debug_info()` never holds the terminal lock while it
    /// waits for the session lock, which a resize takes in that order.
    #[test]
    fn debug_info_releases_the_terminal_before_the_session() {
        Python::attach(|py| {
            let term = Arc::new(PyPtyTerminal::new(80, 24, 100).expect("terminal"));
            let terminal = Arc::clone(&term.terminal);
            py.detach(|| {
                let session = term.inner.lock();
                let reader = std::thread::spawn({
                    let term = Arc::clone(&term);
                    move || Python::attach(|_| term.debug_info().map(|info| info.len()))
                });
                // Long enough for `debug_info` to reach the session lock.
                let settle = Instant::now() + Duration::from_millis(300);
                let mut free = 0;
                while Instant::now() < settle {
                    std::thread::yield_now();
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                while free < 3 && Instant::now() < deadline {
                    match terminal.try_write_for(Duration::from_millis(100)) {
                        Some(_) => free += 1,
                        None => break,
                    }
                }
                drop(session);
                reader.join().expect("join").expect("debug_info");
                assert_eq!(free, 3, "debug_info held the terminal lock");
            });
        });
    }

    /// BINDINGS-02: a resize that waits for the terminal does not hold the GIL.
    #[test]
    fn resize_and_resize_pulse_release_the_gil() {
        for pulse in [false, true] {
            Python::attach(|py| {
                let term = Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal"))
                    .expect("object");
                let terminal = Arc::clone(&term.get().terminal);
                py.detach(|| {
                    let guard = terminal.write();
                    let resizer = std::thread::spawn({
                        let term = Python::attach(|py| term.clone_ref(py));
                        move || {
                            Python::attach(|py| {
                                if pulse {
                                    term.call_method0(py, "send_resize_pulse")
                                } else {
                                    term.call_method1(py, "resize", (90, 24))
                                }
                                .map(drop)
                            })
                        }
                    });
                    // The resizer is inside the call once it holds the session.
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while !term.get().inner.is_locked() {
                        assert!(Instant::now() < deadline, "resize never started");
                        std::thread::yield_now();
                    }
                    let (tx, rx) = std::sync::mpsc::channel();
                    let other = std::thread::spawn(move || Python::attach(|_| tx.send(())));
                    let attached = rx.recv_timeout(Duration::from_secs(3)).is_ok();
                    drop(guard);
                    resizer.join().expect("join").expect("resize");
                    other.join().expect("join").expect("send");
                    assert!(attached, "resize held the GIL (pulse={pulse})");
                });
            });
        }
    }

    /// R3-094: `get_line` reads the screen that is shown.
    #[test]
    fn advr3_get_line_reads_the_alternate_screen() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(20, 3, 100).expect("terminal")).expect("object");
            term.get().term_mut().process(b"MAIN\x1b[?1049h\x1b[HALT");
            let line: String = term
                .call_method1(py, "get_line", (0,))
                .and_then(|line| line.extract(py))
                .expect("get_line");
            assert_eq!(line.trim_end(), "ALT");
        });
    }

    /// R3-092: a manual flush is an update like any other.
    #[test]
    fn advr3_a_manual_flush_advances_the_generation() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(20, 3, 100).expect("terminal")).expect("object");
            term.get().term_mut().process(b"GO\x1b[?2026hHELD");
            let before = term.get().session().update_generation();
            term.call_method0(py, "flush_synchronized_updates")
                .expect("flush");
            assert!(term.get().session().update_generation() > before);
            assert_eq!(term.get().session().cursor_position(), (6, 0));
            // Nothing held: nothing changes.
            let after = term.get().session().update_generation();
            term.call_method0(py, "flush_synchronized_updates")
                .expect("flush");
            assert_eq!(term.get().session().update_generation(), after);
        });
    }

    /// BINDINGS-01: leaving the block reaps a child that exited by itself.
    #[test]
    fn exit_reaps_a_child_that_exited_by_itself() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            term.call_method1(py, "spawn", ("/usr/bin/true",))
                .expect("spawn");
            let deadline = Instant::now() + Duration::from_secs(30);
            while term.get().session().is_running() {
                assert!(Instant::now() < deadline, "no end of output");
                py.detach(|| std::thread::sleep(Duration::from_millis(5)));
            }
            term.call_method1(py, "__exit__", (py.None(), py.None(), py.None()))
                .expect("exit");
            // The PID is reported until the child has been reaped.
            assert_eq!(term.get().session().child_pid(), None);
        });
    }

    /// BINDINGS-08: `scrollback=True` searches the history as well as the
    /// screen, not instead of it.
    #[test]
    fn wait_for_text_with_scrollback_finds_screen_and_history() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 4, 100).expect("terminal")).expect("object");
            let script =
                "echo HISTORY; for i in 1 2 3 4 5 6 7 8; do echo $i; done; echo VISIBLE; sleep 20";
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", script]))
                .expect("spawn");
            let found = |needle: &str, scrollback: bool| -> bool {
                term.call_method1(py, "wait_for_text", (needle, 5.0, scrollback))
                    .and_then(|found| found.extract(py))
                    .expect("wait_for_text")
            };
            assert!(found("VISIBLE", false));
            assert!(found("HISTORY", true), "history not searched");
            assert!(found("VISIBLE", true), "screen not searched");
            term.call_method0(py, "kill").expect("kill");
        });
    }

    /// A prompt that ends in a space is found in both modes.
    #[cfg(unix)]
    #[test]
    fn wait_for_text_finds_a_prompt_that_ends_in_a_space() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 4, 100).expect("terminal")).expect("object");
            let script = "printf 'login: '; sleep 20";
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", script]))
                .expect("spawn");
            for scrollback in [false, true] {
                let found: bool = term
                    .call_method1(py, "wait_for_text", ("login: ", 5.0, scrollback))
                    .and_then(|found| found.extract(py))
                    .expect("wait_for_text");
                assert!(found, "scrollback={scrollback}");
            }
            term.call_method0(py, "kill").expect("kill");
        });
    }

    /// R3-009: output that never stops does not extend the timeout.
    #[cfg(unix)]
    #[test]
    fn advr3_wait_for_text_keeps_its_timeout_under_continuous_output() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(200, 50, 10000).expect("terminal")).expect("object");
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", "yes hello"]))
                .expect("spawn");
            term.call_method1(py, "wait_for_text", ("hello", 30.0))
                .expect("output");
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let watched = term.clone_ref(py);
            // Ends a wait that overran, so that the test fails rather than hangs.
            let watchdog = std::thread::spawn(move || {
                if finished.recv_timeout(Duration::from_secs(20)).is_err() {
                    Python::attach(|py| watched.call_method0(py, "kill").expect("kill"));
                }
            });
            let start = Instant::now();
            term.call_method1(py, "wait_for_text", ("never-printed", 0.5, true))
                .expect("wait");
            let took = start.elapsed();
            done.send(()).ok();
            py.detach(|| watchdog.join().expect("watchdog"));
            term.call_method0(py, "kill").expect("kill");
            assert!(took < Duration::from_secs(8), "a 0.5 s wait took {took:?}");
        });
    }

    /// R3-035: history is searched in printed order, wrapped lines joined,
    /// so text is found wherever it has scrolled to.
    #[cfg(unix)]
    #[test]
    fn advr3_wait_for_text_finds_text_spanning_rows_in_history() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(20, 5, 100).expect("terminal")).expect("object");
            // "split" and "boundary" end up on either side of the history's edge.
            let script = "echo alpha; echo beta; echo abcdefghijklmnopqrstuvwxyz; \
                          echo split; echo boundary; printf '1\\n2\\n3\\nDONE'; sleep 20";
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", script]))
                .expect("spawn");
            let found = |needle: &str, timeout: f64| -> bool {
                term.call_method1(py, "wait_for_text", (needle, timeout, true))
                    .and_then(|found| found.extract(py))
                    .expect("wait_for_text")
            };
            assert!(found("DONE", 30.0));
            for needle in [
                "alpha\nbeta",
                "abcdefghijklmnopqrstuvwxyz",
                "split\nboundary",
            ] {
                assert!(found(needle, 0.2), "{needle:?} not found");
            }
            assert!(!found("beta\nalpha", 0.2));
            term.call_method0(py, "kill").expect("kill");
        });
    }

    /// A screenshot copies only the history it draws. The snapshot is not
    /// visible from here, so this pins the call the bindings make;
    /// `include_scrollback` still draws the history.
    #[test]
    fn a_screenshot_asks_only_for_the_history_it_draws() {
        let source = include_str!("common.rs");
        assert!(!source.contains(".render_snapshot(scrollback_offset)"));
        assert_eq!(source.matches(".render_snapshot_for(").count(), 2);

        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(20, 4, 100).expect("terminal")).expect("object");
            term.get()
                .term_mut()
                .process("line\r\n".repeat(50).as_bytes());
            // The height of a PNG is bytes 20..24.
            let height = |include_scrollback: bool| -> u32 {
                let kwargs = pyo3::types::PyDict::new(py);
                kwargs
                    .set_item("include_scrollback", include_scrollback)
                    .expect("kwargs");
                let bytes: Vec<u8> = term
                    .call_method(py, "screenshot", (), Some(&kwargs))
                    .and_then(|bytes| bytes.extract(py))
                    .expect("screenshot");
                u32::from_be_bytes(bytes[20..24].try_into().unwrap())
            };
            assert!(height(true) > height(false) * 5);
        });
    }

    /// BINDINGS-11: SIGINT ends `wait_for_text()` and `wait_for_update()`
    /// long before their timeout.
    #[test]
    fn a_signal_interrupts_the_waits() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", "sleep 30"]))
                .expect("spawn");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            // Only Python's main thread handles signals; a forked child's one
            // thread is that.
            py.run(
                c"
import os, signal, threading, time, warnings
warnings.simplefilter('ignore', DeprecationWarning)
for wait in (lambda: term.wait_for_text('never', 8.0),
             lambda: term.wait_for_update(term.update_generation() + 1000, 8.0)):
    pid = os.fork()
    if pid == 0:
        code = 1
        try:
            signal.signal(signal.SIGINT, signal.default_int_handler)
            threading.Timer(0.3, os.kill, (os.getpid(), signal.SIGINT)).start()
            started = time.monotonic()
            try:
                wait()
            except KeyboardInterrupt:
                code = 0 if time.monotonic() - started < 3 else 2
        finally:
            os._exit(code)
    deadline = time.monotonic() + 20
    done = 0
    while not done and time.monotonic() < deadline:
        done, status = os.waitpid(pid, os.WNOHANG)
        time.sleep(0.01)
    if not done:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
    assert done, 'the forked child hung'
    code = os.waitstatus_to_exitcode(status)
    assert code == 0, f'not interrupted in time: {code}'
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            term.call_method0(py, "kill").expect("kill");
        });
    }

    /// R3-113: SIGINT ends a `write()` that waits for a child which is not
    /// reading.
    #[cfg(unix)]
    #[test]
    fn advr3_a_signal_interrupts_a_blocked_write() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            let script = "stty raw -echo; printf ready; exec sleep 30";
            term.call_method1(py, "spawn", ("/bin/sh", ["-c", script]))
                .expect("spawn");
            term.call_method1(py, "wait_for_text", ("ready", 30.0))
                .expect("ready");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            py.run(
                c"
import os, signal, threading, time, warnings
warnings.simplefilter('ignore', DeprecationWarning)
pid = os.fork()
if pid == 0:
    # The writer thread is the parent's: the queue fills and stays full.
    code = 1
    try:
        signal.signal(signal.SIGINT, signal.default_int_handler)
        threading.Timer(0.5, os.kill, (os.getpid(), signal.SIGINT)).start()
        started = time.monotonic()
        try:
            for _ in range(200):
                term.write(b'x' * 65536)
        except KeyboardInterrupt:
            code = 0 if time.monotonic() - started < 4 else 2
    finally:
        os._exit(code)
deadline = time.monotonic() + 15
done = 0
while not done and time.monotonic() < deadline:
    done, status = os.waitpid(pid, os.WNOHANG)
    time.sleep(0.01)
if not done:
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
assert done, 'the write was not interrupted'
code = os.waitstatus_to_exitcode(status)
assert code == 0, f'not interrupted in time: {code}'
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            term.call_method0(py, "kill").expect("kill");
        });
    }

    /// RC-017: another Python thread gets the GIL while `wait()` blocks.
    #[test]
    fn wait_releases_the_gil() {
        Python::attach(|py| {
            let mut term = PyPtyTerminal::new(80, 24, 100).expect("terminal");
            term.inner
                .get_mut()
                .spawn("/bin/sh", &["-c", "sleep 1"])
                .expect("spawn");
            let ran = Arc::new(AtomicBool::new(false));
            let other = std::thread::spawn({
                let ran = Arc::clone(&ran);
                move || Python::attach(|_| ran.store(true, Ordering::SeqCst))
            });
            assert_eq!(term.wait(py).expect("wait"), 0);
            let ran_during_wait = ran.load(Ordering::SeqCst);
            py.detach(|| other.join().expect("join"));
            assert!(ran_during_wait, "wait() held the GIL");
        });
    }
}

/// Registers this module's pyclasses on the `_native` module (ENH-054).
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyPtyTerminal>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // =========================================================================
    // Tests for PtySession wrapper (testing the underlying Rust behavior)
    // Note: These tests test through the inner PtySession since PyO3 types
    // require Python interpreter setup for full testing.
    // =========================================================================

    /// QA-195: the macro layer's mutable accessor republishes the geometry
    /// mirror, so a macro-generated mutator keeps `cursor_position()`
    /// current without waiting for PTY output.
    #[test]
    fn term_mut_publishes_the_geometry_mirror() {
        let inner = pty_session::PtySession::new(80, 24, 100);
        let term = PyPtyTerminal {
            terminal: inner.terminal(),
            writer: inner.terminal_writer(),
            inner: parking_lot::Mutex::new(inner),
            spawner_pid: AtomicU32::new(0),
        };
        term.term_mut().process(b"\x1b[5;10H");
        assert_eq!(term.inner.lock().cursor_position(), (9, 4));
    }

    // -------------------------------------------------------------------------
    // Creation and initialization tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_pty_session_creation() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        assert_eq!(session.size(), (80, 24));
        assert!(!session.is_running());
    }

    #[test]
    fn test_pty_session_creation_different_sizes() {
        let session1 = pty_session::PtySession::new(40, 20, 500);
        assert_eq!(session1.size(), (40, 20));

        let session2 = pty_session::PtySession::new(200, 60, 5000);
        assert_eq!(session2.size(), (200, 60));
    }

    #[test]
    fn test_pty_session_initial_state() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        assert!(!session.is_running());
        assert_eq!(session.update_generation(), 0);
        assert_eq!(session.cursor_position(), (0, 0));
        assert!(session.content().is_empty() || session.content().trim().is_empty());
    }

    // -------------------------------------------------------------------------
    // Environment variable tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_set_env_basic() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_env("TEST_VAR", "test_value");
        // Should not panic
    }

    #[test]
    fn test_set_env_multiple() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_env("VAR1", "value1");
        session.set_env("VAR2", "value2");
        session.set_env("VAR3", "value3");
        // Should handle multiple env vars
    }

    #[test]
    fn test_set_env_empty_value() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_env("EMPTY_VAR", "");
        // Should handle empty values
    }

    #[test]
    fn test_set_env_unicode() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_env("UNICODE_VAR", "Hello 世界 🌍");
        // Should handle unicode
    }

    #[test]
    fn test_set_env_special_chars() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_env("PATH_VAR", "/usr/bin:/usr/local/bin");
        session.set_env("QUOTE_VAR", "value with \"quotes\"");
        // Should handle special characters
    }

    // -------------------------------------------------------------------------
    // Working directory tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_set_cwd() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let path = std::path::Path::new("/tmp");
        session.set_cwd(path);
        // Should not panic
    }

    #[test]
    fn test_set_cwd_home() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        if let Ok(home) = std::env::var("HOME") {
            session.set_cwd(std::path::Path::new(&home));
        }
    }

    // -------------------------------------------------------------------------
    // Resize tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_resize() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.resize(100, 30).ok();
        assert_eq!(session.size(), (100, 30));
    }

    #[test]
    fn test_resize_multiple() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);

        session.resize(100, 30).ok();
        assert_eq!(session.size(), (100, 30));

        session.resize(120, 40).ok();
        assert_eq!(session.size(), (120, 40));

        session.resize(60, 20).ok();
        assert_eq!(session.size(), (60, 20));
    }

    #[test]
    fn test_resize_small() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.resize(10, 5).ok();
        assert_eq!(session.size(), (10, 5));
    }

    #[test]
    fn test_resize_large() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.resize(500, 200).ok();
        assert_eq!(session.size(), (500, 200));
    }

    #[test]
    fn test_resize_with_pixels() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.resize_with_pixels(100, 30, 1000, 600).ok();
        assert_eq!(session.size(), (100, 30));
    }

    // -------------------------------------------------------------------------
    // Terminal access tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_terminal_access() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let terminal = session.terminal();
        let _guard = terminal.write();
    }

    #[test]
    fn test_terminal_content_empty() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let content = session.content();
        assert!(content.is_empty() || content.chars().all(|c| c.is_whitespace()));
    }

    #[test]
    fn test_terminal_process_direct() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            term.process(b"Hello, World!");
            let content = term.content();
            assert!(content.contains("Hello, World!"));
        }
    }

    // -------------------------------------------------------------------------
    // Update generation tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_update_generation_initial() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        assert_eq!(session.update_generation(), 0);
    }

    #[test]
    fn test_update_generation_stable() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let gen1 = session.update_generation();
        let gen2 = session.update_generation();
        assert_eq!(gen1, gen2);
    }

    #[test]
    fn test_has_updates_since() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let gen = session.update_generation();
        assert!(!session.has_updates_since(gen));
    }

    // -------------------------------------------------------------------------
    // Bell count tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_bell_count_initial() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        assert_eq!(session.bell_count(), 0);
    }

    #[test]
    fn test_bell_count_after_bell() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            term.process(b"\x07"); // BEL character
        }
        assert_eq!(session.bell_count(), 1);
    }

    // -------------------------------------------------------------------------
    // Scrollback tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_scrollback_empty() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        assert_eq!(session.scrollback_len(), 0);
    }

    #[test]
    fn test_scrollback_content_empty() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let scrollback = session.scrollback();
        assert!(scrollback.is_empty());
    }

    // -------------------------------------------------------------------------
    // Get line tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_get_line_valid() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            term.process(b"Line0\nLine1\nLine2");
        }
        let line = session.get_line(0);
        assert!(line.is_some());
    }

    #[test]
    fn test_get_line_out_of_bounds() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let line = session.get_line(100);
        assert!(line.is_none());
    }

    // -------------------------------------------------------------------------
    // Export tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_export_text_empty() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let text = session.export_text();
        // Empty terminal might have whitespace or be empty
        assert!(text.chars().all(|c| c.is_whitespace()) || text.is_empty());
    }

    #[test]
    fn test_export_text_with_content() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            term.process(b"Test content here");
        }
        let text = session.export_text();
        assert!(text.contains("Test content here"));
    }

    #[test]
    fn test_export_styled_with_content() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            // Add colored text
            term.process(b"\x1b[31mRed text\x1b[0m");
        }
        let styled = session.export_styled();
        assert!(styled.contains("Red text"));
    }

    // -------------------------------------------------------------------------
    // Write without running tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_write_without_running() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let result = session.write(b"test");
        assert!(result.is_err());
    }

    #[test]
    fn test_write_str_without_running() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let result = session.write_str("test");
        assert!(result.is_err());
    }

    // -------------------------------------------------------------------------
    // Kill without running tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_kill_without_running() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let result = session.kill();
        assert!(result.is_err());
    }

    // -------------------------------------------------------------------------
    // Wait without running tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_wait_without_running() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let result = session.wait();
        assert!(result.is_err());
    }

    #[test]
    fn test_try_wait_without_running() {
        let mut session = pty_session::PtySession::new(80, 24, 1000);
        let result = session.try_wait();
        assert!(result.is_err());
    }

    // -------------------------------------------------------------------------
    // Default shell tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_get_default_shell() {
        let shell = pty_session::PtySession::get_default_shell();
        assert!(!shell.is_empty());
    }

    #[test]
    fn test_get_default_shell_valid() {
        #[cfg(unix)]
        let shell = pty_session::PtySession::get_default_shell();
        #[cfg(unix)]
        assert!(
            shell.contains("sh") || shell.contains("zsh") || shell.contains("fish"),
            "Shell should be a known shell: {}",
            shell
        );
    }

    // -------------------------------------------------------------------------
    // Output callback tests
    // -------------------------------------------------------------------------

    /// A PtyTerminal whose reader sleeps `stall` after its first chunk.
    #[cfg(unix)]
    fn stalled_reader(stall: std::time::Duration) -> PyPtyTerminal {
        let term = PyPtyTerminal::new(80, 24, 100).expect("terminal");
        let first = std::sync::atomic::AtomicBool::new(true);
        term.session()
            .set_output_callback(std::sync::Arc::new(move |_: &[u8]| {
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(stall);
                }
            }));
        term
    }

    #[cfg(unix)]
    #[test]
    fn wait_returns_after_a_late_reader_applied_the_last_line() {
        pyo3::Python::attach(|py| {
            let term = stalled_reader(std::time::Duration::from_millis(1000));
            let script = "echo A; sleep 0.3; echo FINAL";
            let args = Some(vec!["-c".into(), script.into()]);
            term.spawn(py, "/bin/sh", args, None, None).expect("spawn");
            assert_eq!(term.wait(py).expect("wait"), 0);
            assert!(term.terminal.read().content().contains("FINAL"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn wait_is_bounded_when_the_reader_does_not_finish() {
        pyo3::Python::attach(|py| {
            let term = stalled_reader(std::time::Duration::from_secs(8));
            term.spawn(py, "/bin/echo", Some(vec!["x".into()]), None, None)
                .expect("spawn");
            let started = std::time::Instant::now();
            assert_eq!(term.wait(py).expect("wait"), 0);
            assert!(started.elapsed() < std::time::Duration::from_secs(6));
        });
    }

    /// Dropping the last reference waits up to 2 s for the reader thread;
    /// other Python threads must run meanwhile.
    #[cfg(unix)]
    #[test]
    fn dropping_the_terminal_releases_the_gil() {
        use std::time::{Duration, Instant};

        pyo3::Python::attach(|py| {
            let term = Py::new(py, stalled_reader(Duration::from_secs(8))).expect("object");
            let args = Some(vec!["ready".into()]);
            term.get()
                .spawn(py, "/bin/echo", args, None, None)
                .expect("spawn");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !term.get().terminal.read().content().contains("ready") {
                assert!(Instant::now() < deadline, "no output");
                py.detach(|| std::thread::sleep(Duration::from_millis(10)));
            }
            let (go, started) = std::sync::mpsc::channel::<()>();
            let other = std::thread::spawn(move || {
                started.recv().expect("signal");
                let asked = Instant::now();
                pyo3::Python::attach(|_| asked.elapsed())
            });
            go.send(()).expect("signal");
            let dropping = Instant::now();
            drop(term);
            let dropped = dropping.elapsed();
            let waited = py.detach(|| other.join().expect("join"));
            assert!(
                dropped > Duration::from_secs(1),
                "the reader did not stall the drop: {dropped:?}"
            );
            assert!(
                waited < Duration::from_secs(1),
                "the drop held the GIL for {waited:?}"
            );
        });
    }

    /// Leaving a `with` block kills the child, which takes over half a second
    /// when the child ignores SIGHUP; other Python threads must run meanwhile.
    #[cfg(unix)]
    #[test]
    fn leaving_the_context_releases_the_gil() {
        use std::time::{Duration, Instant};

        pyo3::Python::attach(|py| {
            let term = PyPtyTerminal::new(80, 24, 100).expect("terminal");
            let term = Py::new(py, term).expect("object");
            let script = "trap '' HUP; echo ready; while :; do sleep 1; done";
            let args = Some(vec!["-c".into(), script.into()]);
            term.get()
                .spawn(py, "/bin/sh", args, None, None)
                .expect("spawn");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !term.get().terminal.read().content().contains("ready") {
                assert!(Instant::now() < deadline, "no output");
                py.detach(|| std::thread::sleep(Duration::from_millis(10)));
            }
            let (go, started) = std::sync::mpsc::channel::<()>();
            let other = std::thread::spawn(move || {
                started.recv().expect("signal");
                let asked = Instant::now();
                pyo3::Python::attach(|_| asked.elapsed())
            });
            let none = || py.None();
            go.send(()).expect("signal");
            let leaving = Instant::now();
            term.bind(py)
                .call_method1("__exit__", (none(), none(), none()))
                .expect("exit");
            let left = leaving.elapsed();
            assert!(!term.get().session().is_running(), "the child survived");
            let waited = py.detach(|| other.join().expect("join"));
            assert!(
                left > Duration::from_millis(200),
                "the kill did not wait for the child: {left:?}"
            );
            assert!(
                waited * 2 < left,
                "the exit held the GIL for {waited:?} of {left:?}"
            );
        });
    }

    #[test]
    fn test_set_output_callback() {
        use std::sync::Arc;

        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_output_callback(Arc::new(|_data| {
            // Just verify callback can be set
        }));
        // Should not panic
    }

    #[test]
    fn test_clear_output_callback() {
        use std::sync::Arc;

        let mut session = pty_session::PtySession::new(80, 24, 1000);
        session.set_output_callback(Arc::new(|_data| {}));
        session.clear_output_callback();
        // Should not panic
    }

    // -------------------------------------------------------------------------
    // Writer access tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_get_writer_without_running() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let writer = session.get_writer();
        assert!(writer.is_none());
    }

    // -------------------------------------------------------------------------
    // Cursor position tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_cursor_position_initial() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        let (col, row) = session.cursor_position();
        assert_eq!(col, 0);
        assert_eq!(row, 0);
    }

    #[test]
    fn test_cursor_position_after_write() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            term.process(b"Hello");
            let cursor = term.cursor();
            assert_eq!(cursor.col, 5);
            assert_eq!(cursor.row, 0);
        }
    }

    // -------------------------------------------------------------------------
    // Terminal state tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_terminal_process_escape_sequences() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            // Test cursor movement
            term.process(b"\x1b[5;10H"); // Move to row 5, col 10
            let cursor = term.cursor();
            assert_eq!(cursor.row, 4); // 0-indexed
            assert_eq!(cursor.col, 9); // 0-indexed
        }
    }

    #[test]
    fn test_terminal_alt_screen() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            assert!(!term.is_alt_screen_active());

            // Enter alt screen
            term.process(b"\x1b[?1049h");
            assert!(term.is_alt_screen_active());

            // Exit alt screen
            term.process(b"\x1b[?1049l");
            assert!(!term.is_alt_screen_active());
        }
    }

    #[test]
    fn test_terminal_colors() {
        let session = pty_session::PtySession::new(80, 24, 1000);
        {
            let terminal = session.terminal();
            let mut term = terminal.write();
            // Set red foreground
            term.process(b"\x1b[31mRed\x1b[0m");
            let cell = term.active_grid().get(0, 0);
            assert!(cell.is_some());
            if let Some(cell) = cell {
                assert_eq!(cell.c(), 'R');
            }
        }
    }

    // =========================================================================
    // Helper function tests (conversions module)
    // =========================================================================

    #[test]
    fn test_parse_sixel_mode_disabled() {
        let result = super::super::conversions::parse_sixel_mode("disabled");
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_sixel_mode_pixels() {
        let result = super::super::conversions::parse_sixel_mode("pixels");
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_sixel_mode_halfblocks() {
        let result = super::super::conversions::parse_sixel_mode("halfblocks");
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_sixel_mode_invalid() {
        let result = super::super::conversions::parse_sixel_mode("invalid_mode");
        assert!(result.is_err());
    }

    /// RC-093: the object works, and can be killed, from another thread
    /// while its creator waits.
    #[cfg(unix)]
    #[test]
    fn usable_and_killable_from_another_thread() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            term.get()
                .inner
                .lock()
                .spawn("/bin/sh", &["-c", "sleep 30"])
                .expect("spawn");
            let remote = term.clone_ref(py);
            let other = std::thread::spawn(move || {
                Python::attach(|py| {
                    let remote = remote.bind(py);
                    remote.call_method0("is_running").expect("is_running");
                    remote.call_method0("kill").expect("kill");
                })
            });
            term.bind(py).call_method0("wait").expect("wait");
            py.detach(|| other.join().expect("join"));
        });
    }

    /// A `cwd` argument does not stick to the session, and `__exit__` leaves
    /// a process spawned by another process alone.
    #[cfg(unix)]
    #[test]
    fn cwd_is_per_spawn_and_exit_skips_a_foreign_child() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(200, 24, 100).expect("terminal")).expect("object");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            py.run(
                cr#"
term.spawn("/bin/sh", args=["-c", "exit 0"], cwd="/usr")
term.wait()
term.spawn("/bin/sh", args=["-c", "echo cwd=$(pwd).; sleep 30"])
import time
for _ in range(500):
    if "cwd=" in term.content():
        break
    time.sleep(0.01)
assert "cwd=" in term.content() and "cwd=/usr." not in term.content()
"#,
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            term.get()
                .spawner_pid
                .store(std::process::id().wrapping_add(1), Ordering::SeqCst);
            py.run(
                c"term.__exit__(None, None, None)\nassert term.is_running()\nterm.kill()",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    /// RC-093: writing and polling work while another thread is in `wait()`.
    #[cfg(unix)]
    #[test]
    fn write_during_wait() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            term.get()
                .inner
                .lock()
                .spawn("/bin/sh", &["-c", "read x; exit 3"])
                .expect("spawn");
            let remote = term.clone_ref(py);
            let other = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(300));
                Python::attach(|py| {
                    let remote = remote.bind(py);
                    remote.call_method0("try_wait").expect("try_wait");
                    remote.call_method1("resize", (90, 30)).expect("resize");
                    remote.call_method1("paste", ("",)).expect("paste");
                    remote.call_method1("write_str", ("go\n",)).expect("write");
                })
            });
            let code = term.bind(py).call_method0("wait").expect("wait");
            assert_eq!(code.extract::<i32>().expect("int"), 3);
            py.detach(|| other.join().expect("join"));
        });
    }

    /// RC-093: while a `write()` is blocked on a child that reads nothing,
    /// a call from another thread must wait without the GIL.
    #[cfg(unix)]
    fn assert_interpreter_runs_during(call: &std::ffi::CStr) {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            globals
                .set_item(
                    "CoprocessConfig",
                    py.get_type::<crate::python_bindings::types::PyCoprocessConfig>(),
                )
                .expect("bind");
            py.run(
                c"
import threading, time
term.spawn('/bin/sh', args=['-c', 'stty raw -echo; printf ready; exec sleep 4'])
deadline = time.monotonic() + 5
while 'ready' not in term.content() and time.monotonic() < deadline:
    time.sleep(0.01)
assert 'ready' in term.content()
pid = term.child_pid()
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            // Runs without the GIL, so it can end a frozen interpreter.
            let pid: u32 = globals
                .get_item("pid")
                .expect("lookup")
                .expect("pid")
                .extract()
                .expect("int");
            let (done, finished) = std::sync::mpsc::channel::<()>();
            let watchdog = std::thread::spawn(move || {
                let wait = finished.recv_timeout(std::time::Duration::from_secs(20));
                if wait == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    let _ = std::process::Command::new("/bin/kill")
                        .args(["-9", &pid.to_string()])
                        .status();
                }
            });
            globals
                .set_item("call", py.eval(call, Some(&globals), None).expect("call"))
                .expect("bind");
            py.run(
                c"
sent = [0]
def writer():
    try:
        for _ in range(200):
            term.write(b'x' * 65536)
            sent[0] += 1
    except (OSError, RuntimeError):
        pass  # the child exited

def caller():
    try:
        call()
    except (OSError, RuntimeError, ValueError):
        pass

gap = [0.0]
stop = threading.Event()
def ticker():
    last = time.monotonic()
    while not stop.is_set():
        time.sleep(0.02)
        now = time.monotonic()
        gap[0] = max(gap[0], now - last)
        last = now

threads = [threading.Thread(target=writer, daemon=True)]
threads[0].start()
seen, deadline = -1, time.monotonic() + 3
while seen != sent[0] and time.monotonic() < deadline:
    seen = sent[0]
    time.sleep(0.3)
assert seen == sent[0] and threads[0].is_alive(), 'write never blocked: %d' % seen
threads += [threading.Thread(target=f, daemon=True) for f in (ticker, caller)]
for thread in threads[1:]:
    thread.start()
time.sleep(1.0)
stop.set()
for thread in threads:
    thread.join(15)
assert not any(thread.is_alive() for thread in threads), 'a thread is stuck'
term.kill()
assert gap[0] < 1.0, 'the interpreter froze for %.1fs' % gap[0]
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            done.send(()).ok();
            py.detach(|| watchdog.join().expect("watchdog"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn kill_interrupts_a_blocked_write_from_another_thread() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            py.run(
                c"
import threading, time
term.spawn('/bin/sh', args=['-c', 'stty raw -echo; printf ready; exec sleep 20'])
deadline = time.monotonic() + 5
while 'ready' not in term.content() and time.monotonic() < deadline:
    time.sleep(0.01)
assert 'ready' in term.content()
sent, raised = [0], []
def writer():
    try:
        for _ in range(200):
            term.write(b'x' * 65536)
            sent[0] += 1
    except (OSError, RuntimeError) as error:
        raised.append(error)
blocked = threading.Thread(target=writer, daemon=True)
blocked.start()
seen, deadline = -1, time.monotonic() + 3
while seen != sent[0] and time.monotonic() < deadline:
    seen = sent[0]
    time.sleep(0.3)
assert seen == sent[0] and blocked.is_alive(), 'write never blocked: %d' % seen
start = time.monotonic()
term.kill()
killed_in = time.monotonic() - start
blocked.join(5)
assert killed_in < 5, 'kill() waited %.1fs for the write' % killed_in
assert not blocked.is_alive(), 'the write never returned'
assert raised, 'the blocked write returned without an error'
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    /// Call every method that needed an exclusive borrow while another thread
    /// is inside `waiter`, and require that none is refused for the borrow.
    #[cfg(unix)]
    fn assert_nothing_is_borrowed_during(waiter: &std::ffi::CStr) {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            py.run(
                c"
import threading, time
term.spawn('/bin/sh', args=['-c', 'exec sleep 20'])
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            globals
                .set_item(
                    "waiter",
                    py.eval(waiter, Some(&globals), None).expect("waiter"),
                )
                .expect("bind");
            py.run(
                c"
def run():
    try:
        waiter()
    except (OSError, RuntimeError):
        pass

thread = threading.Thread(target=run, daemon=True)
thread.start()
time.sleep(0.3)
borrowed = []
calls = {
    'set_link_color': lambda: term.set_link_color(1, 2, 3),
    'set_max_transfer_size': lambda: term.set_max_transfer_size(1024),
    'start_recording': lambda: term.start_recording('t'),
    'flush_synchronized_updates': lambda: term.flush_synchronized_updates(),
    'resize_pixels': lambda: term.resize_pixels(90, 30, 900, 600),
    'tick_macro': lambda: term.tick_macro(),
    'write_to_coprocess': lambda: term.write_to_coprocess(9, b'x'),
    'spawn': lambda: term.spawn('/bin/sh', args=['-c', 'exec sleep 20']),
    'spawn_shell': lambda: term.spawn_shell(),
}
try:
    for name, call in calls.items():
        assert thread.is_alive(), 'the waiter returned before ' + name
        try:
            call()
        except (OSError, ValueError):
            pass
        except RuntimeError as error:
            if 'borrowed' in str(error):
                borrowed.append(name)
finally:
    term.kill()
    thread.join(10)
assert not thread.is_alive(), 'the waiter is stuck'
assert not borrowed, 'Already borrowed: %s' % borrowed
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn no_method_is_borrowed_during_wait() {
        assert_nothing_is_borrowed_during(c"lambda: term.wait()");
    }

    #[cfg(unix)]
    #[test]
    fn no_method_is_borrowed_during_wait_for_update() {
        assert_nothing_is_borrowed_during(
            c"lambda: term.wait_for_update(term.update_generation() + 10**9, timeout=4.0)",
        );
    }

    #[cfg(unix)]
    #[test]
    fn no_method_is_borrowed_during_wait_for_text() {
        assert_nothing_is_borrowed_during(c"lambda: term.wait_for_text('never', timeout=4.0)");
    }

    #[test]
    fn a_flush_delivers_with_the_terminal_unlocked() {
        use crate::observer::TerminalObserver;
        use crate::terminal::{Terminal, TerminalEvent};

        struct Probe {
            terminal: std::sync::Arc<parking_lot::RwLock<Terminal>>,
            locked: std::sync::Mutex<Vec<bool>>,
        }
        impl TerminalObserver for Probe {
            fn on_event(&self, event: &TerminalEvent) {
                if matches!(event, TerminalEvent::BellRang(_)) {
                    let locked = self.terminal.try_write().is_none();
                    self.locked.lock().expect("probe").push(locked);
                }
            }
        }

        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(20, 5, 100).expect("terminal")).expect("object");
            let probe = std::sync::Arc::new(Probe {
                terminal: term.get().terminal.clone(),
                locked: Default::default(),
            });
            {
                let mut t = term.get().terminal.write();
                t.add_observer(probe.clone());
                t.process(b"\x1b[?2026h");
                t.process(b"\x07");
                assert!(probe.locked.lock().expect("probe").is_empty());
            }
            term.bind(py)
                .call_method0("flush_synchronized_updates")
                .expect("flush");
            assert_eq!(*probe.locked.lock().expect("probe"), [false]);
        });
    }

    /// A terminal lock holder may need the GIL back before it lets go (a
    /// finalizer run while a getter builds its result), so a setter must not
    /// wait for that lock with the GIL held.
    #[test]
    fn a_setter_waits_for_the_terminal_lock_without_the_gil() {
        Python::attach(|py| {
            let term =
                Py::new(py, PyPtyTerminal::new(80, 24, 100).expect("terminal")).expect("object");
            let terminal = term.get().terminal.clone();
            let (locked, is_locked) = std::sync::mpsc::channel();
            let holder = std::thread::spawn(move || {
                let _guard = terminal.read();
                locked.send(()).expect("signal");
                std::thread::sleep(std::time::Duration::from_millis(1500));
            });
            is_locked.recv().expect("holder");
            let globals = pyo3::types::PyDict::new(py);
            globals.set_item("term", &term).expect("bind");
            py.run(
                c"
import threading, time
gap, stop = [0.0], threading.Event()
def ticker():
    last = time.monotonic()
    while not stop.is_set():
        time.sleep(0.02)
        now = time.monotonic()
        gap[0] = max(gap[0], now - last)
        last = now
thread = threading.Thread(target=ticker, daemon=True)
thread.start()
time.sleep(0.1)
term.set_link_color(1, 2, 3)
stop.set()
thread.join(5)
assert gap[0] < 1.0, 'the interpreter froze for %.1fs' % gap[0]
",
                Some(&globals),
                None,
            )
            .unwrap_or_else(|e| panic!("{e}"));
            holder.join().expect("holder");
        });
    }

    #[cfg(unix)]
    #[test]
    fn start_coprocess_does_not_freeze_behind_a_blocked_write() {
        assert_interpreter_runs_during(c"lambda: term.start_coprocess(CoprocessConfig('true'))");
    }

    #[cfg(unix)]
    #[test]
    fn stop_coprocess_does_not_freeze_behind_a_blocked_write() {
        assert_interpreter_runs_during(c"lambda: term.stop_coprocess(9)");
    }

    #[cfg(unix)]
    #[test]
    fn read_from_coprocess_does_not_freeze_behind_a_blocked_write() {
        assert_interpreter_runs_during(c"lambda: term.read_from_coprocess(9)");
    }

    #[cfg(unix)]
    #[test]
    fn read_coprocess_errors_does_not_freeze_behind_a_blocked_write() {
        assert_interpreter_runs_during(c"lambda: term.read_coprocess_errors(9)");
    }
}
