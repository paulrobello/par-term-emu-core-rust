//! PTY session management.
//!
//! `PtySession` owns a shell process running under a pseudoterminal and feeds
//! its output into a [`Terminal`]. All terminal state lives behind an
//! `Arc<RwLock<Terminal>>` (using `parking_lot::RwLock` for performance and to
//! avoid lock poisoning), shared between the public API and a background
//! reader thread: the reader thread takes the write lock to `process()` PTY
//! output, while API queries take read locks.
//!
//! ## Reader thread
//!
//! A dedicated background thread reads raw bytes from the PTY master and calls
//! `term.process(..)` while holding the terminal lock. It also forwards
//! device-query responses (DA/DSR/DECRQM/etc.) back to the child through the
//! shared writer. Raw output callbacks (if registered) fire after each read
//! is applied to the terminal, so callback consumers that also read terminal
//! state never see bytes the state lacks; the child's bytes are passed
//! unmodified, for recording, logging, or streaming to clients.
//!
//! ## Lifetime signaling
//!
//! The `running` flag is an `Arc<AtomicBool>` that the session sets to `true`
//! on spawn and clears on PTY EOF or when `try_wait()` observes an exited
//! child. It is a **best-effort** indicator: there is a window where the child
//! has exited but the flag has not yet been cleared. For a precise exit
//! status, call `try_wait()` (non-blocking) or `wait()` (blocking) instead.
//!
//! ## Generation counter
//!
//! A monotonically increasing generation counter is bumped whenever observable
//! terminal state changes (new output, resize, mode change, etc.). Callers
//! that poll state can compare the generation to detect whether anything has
//! changed since their last read without diffing the full grid.

use crate::coprocess::{CoprocessConfig, CoprocessId, CoprocessManager};
use crate::debug;
use crate::pty_error::PtyError;
use crate::terminal::Terminal;
use parking_lot::{Mutex, RwLock};
use portable_pty::{native_pty_system, Child, CommandBuilder, PtyPair, PtySize};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc,
};
use std::thread::JoinHandle;

mod image_strip;
#[cfg(test)]
mod image_strip_session_tests;
#[cfg(test)]
mod inject_tests;
mod reader;
pub use reader::OutputInjector;

/// A synchronized update `terminal` holds, without the image data the output
/// callbacks were not given. Held bytes are not parsed yet, so the terminal
/// still holds what was open when the update began.
pub fn strip_held_images<'a>(terminal: &Terminal, data: &'a [u8]) -> std::borrow::Cow<'a, [u8]> {
    let strip = !terminal.graphics_enabled();
    // With graphics off, a part with no opener in `data` is a download's or
    // an image's.
    let download = terminal
        .graphics
        .iterm_multipart_buffer
        .as_ref()
        .is_some_and(|open| open.is_file_transfer);
    let mut filter = image_strip::ImageStrip::new(strip && !download);
    let withheld = terminal.forward_withholds_sequence();
    // Payload holds no ESC, so an open sequence starts at the last one, or
    // the one before when that ESC may end it.
    let body = data.strip_suffix(b"\x1b").unwrap_or(data);
    let last = body.iter().rposition(|&byte| byte == 0x1b).unwrap_or(0);
    // The callbacks get none of a withheld sequence.
    let data = if withheld { &data[..last] } else { data };
    let kept = filter.feed(data, strip, terminal.max_osc_data_length());
    if withheld || !filter.withholds() {
        return kept;
    }
    // They have the start of this one and are given its rest.
    let mut kept = kept.into_owned();
    kept.extend_from_slice(&data[last..]);
    kept.into()
}
mod sync_timer;

/// Keeps a reader thread that was given up on away from what the next child
/// shares with it.
#[derive(Default)]
struct ReaderGate {
    /// Set by the cleanup that detaches the reader.
    retired: AtomicBool,
    /// Held by the reader from its check of `retired` until it is done with
    /// the shared screen and flags.
    busy: parking_lot::Mutex<()>,
    /// Held over one application of output and its callbacks, so the reader
    /// and the release thread deliver in the order they applied. Holds the
    /// delivery state.
    delivery: parking_lot::Mutex<Delivery>,
    /// Shows a synchronized update that nothing closes.
    sync_timer: Arc<sync_timer::SyncTimer>,
}

#[derive(Default)]
struct Delivery {
    /// Damage generation of the last output announced.
    damage_gen: u64,
    /// An update was released here and copies of the terminal, fed the
    /// forwarded bytes, have not been told yet.
    marker_owed: bool,
    /// Injected bytes waiting for the output to be between sequences.
    injection_owed: Option<&'static [u8]>,
    /// No more output is coming.
    ended: bool,
    /// What of the output the callbacks are not given.
    images: image_strip::ImageStrip,
}

/// Spawn a named PTY worker thread (input writer, reader). A spawn failure
/// is returned, never panicked, so `spawn()` can roll the half-built
/// session back and report it.
fn spawn_worker(
    name: &str,
    body: impl FnOnce() + Send + 'static,
) -> std::io::Result<JoinHandle<()>> {
    #[cfg(test)]
    if let Some(err) = test_seam::take(name) {
        return Err(err);
    }
    std::thread::Builder::new().name(name.into()).spawn(body)
}

/// Deterministic startup-failure injection. Thread-local because
/// `spawn()` runs entirely on the calling thread, so parallel tests cannot
/// trip each other's injection.
#[cfg(test)]
mod test_seam {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static FAIL_AT: RefCell<Option<&'static str>> = const { RefCell::new(None) };
        static LAST_CHILD_PID: Cell<Option<u32>> = const { Cell::new(None) };
    }

    /// Fail the next startup step named `point` on this thread.
    #[cfg(unix)]
    pub(super) fn fail_next(point: &'static str) {
        FAIL_AT.with(|f| *f.borrow_mut() = Some(point));
    }

    /// Consume the injection if it targets `point`.
    pub(super) fn take(point: &str) -> Option<std::io::Error> {
        FAIL_AT.with(|f| {
            let mut slot = f.borrow_mut();
            (*slot == Some(point)).then(|| {
                *slot = None;
                std::io::Error::other(format!("injected {point} failure"))
            })
        })
    }

    pub(super) fn record_child_pid(pid: Option<u32>) {
        LAST_CHILD_PID.with(|c| c.set(pid));
    }

    #[cfg(unix)]
    pub(super) fn last_child_pid() -> Option<u32> {
        LAST_CHILD_PID.with(Cell::get)
    }
}

// `PtySession` methods by concern (ARC-003): spawn/lifecycle, input and
// resize I/O, terminal queries, update generation, coprocess forwarding.
mod coprocess;
mod io;
use io::InputWriterQueue;
mod lifecycle;
#[doc(hidden)]
pub use lifecycle::dropped_by_name;
pub use lifecycle::EXIT_STATUS_GRACE;
#[cfg(unix)]
mod preflight;
mod query;
#[doc(hidden)]
pub use query::HistorySearch;
mod updates;
#[doc(hidden)]
pub use io::pixel_extent;
#[cfg(unix)]
use io::{send_sigwinch, still_our_child};
// The cloneable input handle par-mux and the Python bindings write through.
#[doc(hidden)]
pub use io::PtyInputHandle;

/// Callback function for PTY output
///
/// Called whenever raw data is read from the PTY master, after the bytes have
/// been applied to the terminal. The bytes are the PTY's, for capturing the
/// raw ANSI stream for logging, recording, or streaming to clients; because
/// the terminal state already includes them, a callback that reads terminal
/// state (e.g. to compose a snapshot for a client) is always consistent with
/// the bytes it observes.
///
/// One addition: when a synchronized update (DEC 2026) is shown because it
/// is over age or the output ended, the callback also gets `CSI ? 2026 l`,
/// followed by any sequence that marker interrupts, so that a terminal fed
/// these bytes shows the update too. That chunk can arrive on its own, from
/// another thread than the reader. Bytes given to an [`OutputInjector`]
/// reach the callback the same way.
///
/// # Arguments
/// * `data` - The bytes read from the PTY, plus the additions above
pub type OutputCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// The damage-aware [`OutputCallback`]: called with the raw PTY bytes, the
/// pane terminal's damage generation after those bytes applied, the
/// chunk's APPLY STAMP (card 01a205ba — the reader's post-apply generation
/// bump, unique per chunk and monotone per pane even when the chunk
/// changed no grid rows), and the inclusive viewport row ranges
/// (ascending, 0-based, viewport-relative) they changed since this
/// consumer's previous chunk. Installed via
/// [`PtySession::set_output_callback_with_damage`]; when set, the reader
/// invokes it INSTEAD of any plain callback. The damage generation is
/// present on every chunk, so `ranges` empty means "no viewport row
/// changed", never "unknown" — the unknown case only exists for consumers
/// (and chunks) without damage information.
pub type OutputDamageCallback = Arc<dyn Fn(&[u8], u64, u64, &[(u32, u32)]) + Send + Sync>;

/// Called when a session's child is gone. It runs on the PTY reader thread
/// when the reader reaches EOF or a terminal read error (the output has
/// ended, the first and usual sign), and on whatever thread observes the
/// exit status through [`PtySession::try_wait`], [`PtySession::wait`] or
/// [`PtySession::kill`]. It may run more than once per child and carries
/// nothing: it only says "look now". A consumer that reaps on a schedule
/// reaps at once through it instead; one that never calls
/// [`PtySession::set_exit_callback`] is unaffected.
pub type ExitCallback = Arc<dyn Fn() + Send + Sync>;

/// Wait-free geometry mirror (ENH-023). The reader thread and every resize
/// path publish `(cols, rows, cursor)` here while already holding the
/// terminal write lock, so hot polling consumers (`size()`,
/// `cursor_position()`) never contend with output processing for these two
/// queries. Each value is individually consistent; the size/cursor pair can
/// straddle a concurrent resize — callers needing a consistent pair use
/// [`PtySession::snapshot_geometry`].
#[derive(Debug, Default)]
struct GeometryMirror {
    cols: AtomicU32,
    rows: AtomicU32,
    /// Cursor column in the low 32 bits, row in the high 32.
    cursor: AtomicU64,
}

impl GeometryMirror {
    /// Publish the terminal's current geometry. Called while holding the
    /// terminal write lock, so the values a reader Acquires are always ones
    /// the terminal actually held at some point.
    fn publish(&self, term: &Terminal) {
        let (cols, rows) = term.size();
        let cursor = term.cursor();
        self.cols.store(cols as u32, Ordering::Release);
        self.rows.store(rows as u32, Ordering::Release);
        self.cursor.store(
            ((cursor.row as u64) << 32) | cursor.col as u64,
            Ordering::Release,
        );
    }

    fn size(&self) -> (usize, usize) {
        (
            self.cols.load(Ordering::Acquire) as usize,
            self.rows.load(Ordering::Acquire) as usize,
        )
    }

    fn cursor(&self) -> (usize, usize) {
        let packed = self.cursor.load(Ordering::Acquire);
        ((packed & 0xFFFF_FFFF) as usize, (packed >> 32) as usize)
    }
}

/// Listeners added with [`PtySession::add_output_listener`].
#[derive(Default)]
struct OutputListeners {
    next_id: u64,
    entries: Vec<(u64, OutputCallback)>,
}

/// The applied-output hooks: the one callback
/// [`PtySession::set_applied_output_callback`] installs, and the listeners a
/// [`TerminalWriter`] adds next to it.
#[derive(Default)]
struct AppliedHooks {
    callback: Option<AppliedOutputCallback>,
    next_id: u64,
    listeners: Vec<(u64, AppliedOutputCallback)>,
}

/// Call every applied-output hook, without holding their lock.
fn notify_applied(hooks: &Mutex<AppliedHooks>, data: Option<&[u8]>, size: (usize, usize)) {
    let (callback, listeners) = {
        let hooks = hooks.lock();
        let listeners: Vec<_> = hooks.listeners.iter().map(|(_, l)| Arc::clone(l)).collect();
        (hooks.callback.clone(), listeners)
    };
    for hook in callback.into_iter().chain(listeners) {
        isolate("applied output callback", || hook(data, size));
    }
}

/// Call every listener with `data`, without holding the lock, so a listener
/// may add or remove listeners.
fn notify_listeners(listeners: &Mutex<OutputListeners>, data: &[u8]) {
    let current: Vec<OutputCallback> = listeners
        .lock()
        .entries
        .iter()
        .map(|(_, callback)| Arc::clone(callback))
        .collect();
    for callback in current {
        isolate("output listener", || callback(data));
    }
}

/// Run `f`, turning a panic into an error log and `None`. The panic message
/// is not logged: it can quote terminal output, which can hold secrets.
fn isolate<T>(what: &str, f: impl FnOnce() -> T) -> Option<T> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    if result.is_none() {
        log::error!("par-term-emu: {what} panicked; the PTY reader continues");
        debug::log(
            debug::DebugLevel::Error,
            "PTY_PANIC",
            &format!("{what} panicked; the PTY reader continues"),
        );
    }
    result
}

/// Sees output and size changes in the order the terminal applied them.
///
/// `Some(bytes)` runs while the terminal is write-locked, right after `bytes`
/// were applied, or with no bytes after a [`PtySession`] resize; the size is
/// the terminal's size at that moment. It must not block or lock the
/// terminal. `None` marks the end of a child's output and runs on the reader
/// thread with no lock held.
pub type AppliedOutputCallback = Arc<dyn Fn(Option<&[u8]>, (usize, usize)) + Send + Sync>;

/// A PTY session that manages a shell process and terminal state
pub struct PtySession {
    terminal: Arc<RwLock<Terminal>>,
    /// Master end of the PTY. The master sees EOF (EIO) once the child's side
    /// of the slave is gone; see `held_slave` for how macOS keeps it readable.
    pty_master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    /// Our copy of the slave, kept open on macOS only. There, when the last
    /// slave descriptor closes, output the master has not read yet is
    /// discarded, so a child that exits before the reader's first `read()`
    /// loses all of its output. Holding a slave fd prevents that, and the
    /// master still reads EOF when the child (the session leader) exits,
    /// because that revokes its controlling tty. Linux keeps unread output
    /// readable after the slave closes and, with a slave held, would never
    /// report EIO, so it drops the slave right after spawn.
    held_slave: Option<Box<dyn portable_pty::SlavePty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    reader_thread: Option<JoinHandle<()>>,
    writer: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
    running: Arc<AtomicBool>,
    /// Lock-free mirror of the terminal's shared recording-active flag,
    /// cloned from the Terminal at construction. The input write path
    /// tests it with one atomic load and takes the exclusive Terminal
    /// lock only when recording is actually on (card 01a218f2).
    recording_flag: Arc<AtomicBool>,
    /// Background input writer queue, created by `spawn`: input writes
    /// enqueue here instead of blocking on the tty round trip under the
    /// writer mutex (card 01a218f2). `None` before a spawn — the same
    /// `NotStartedError` condition as a missing writer.
    input_queue: Option<Arc<InputWriterQueue>>,
    env_vars: Vec<(String, String)>,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    /// Cell pixel dimensions used for `TIOCGWINSZ` `pixel_width`/`pixel_height`
    /// reporting. Updated by `resize_with_pixels`; falls back to a coarse 10×20
    /// default for callers that have not yet supplied real cell pixels (e.g.
    /// the initial `PtySession::new` before any layout pass).
    cell_pixel_width: u16,
    cell_pixel_height: u16,
    update_generation: Arc<std::sync::atomic::AtomicU64>,
    /// Epoch ms of the last processed PTY output read (0 = none yet). The
    /// reader thread stamps it next to the generation bump and
    /// [`PtySession::mark_updated`] stamps it for process-fed sessions, so
    /// an embedder can tell a quiet-but-alive pane from one whose output
    /// has stopped (the par-mux roster's staleness signal).
    last_output_at: Arc<std::sync::atomic::AtomicU64>,
    /// When the PTY reader saw the end of the output, as wall-clock
    /// milliseconds; 0 until then. Stamped before `running` flips, so a
    /// reaper that sees the flag down also sees the stamp. It is how
    /// [`PtySession::poll_running`] tells a child still tearing down from
    /// one that closed its tty and lives.
    exit_seen_at: Arc<std::sync::atomic::AtomicU64>,
    /// Signalled by the reader thread once applied content is visible (the
    /// post-write-guard generation bump) and on EOF — what
    /// [`PtySession::wait_for_update`] blocks on instead of sleep-polling.
    update_signal: Arc<(parking_lot::Mutex<()>, parking_lot::Condvar)>,
    /// Whether to reply to XTWINOPS queries (cached from env var PAR_TERM_REPLY_XTWINOPS)
    reply_xtwinops: Arc<AtomicBool>,
    /// Wait-free mirror of `(cols, rows, cursor)` for the polling getters
    /// (ENH-023) — see [`GeometryMirror`].
    geometry: Arc<GeometryMirror>,
    /// Optional callback for raw PTY output (for streaming, logging, etc.)
    /// Wrapped in Arc<Mutex> so it can be updated after the reader thread starts
    output_callback: Arc<Mutex<Option<OutputCallback>>>,
    /// Optional damage-aware output callback (see [`OutputDamageCallback`]).
    /// When set, the reader calls it instead of `output_callback`.
    output_damage_callback: Arc<Mutex<Option<OutputDamageCallback>>>,
    /// Additional raw-output listeners, keyed by the id
    /// `add_output_listener` returned.
    output_listeners: Arc<Mutex<OutputListeners>>,
    /// See [`AppliedOutputCallback`].
    applied_output_callback: Arc<Mutex<AppliedHooks>>,
    /// Set by [`PtySession::set_strip_undisplayed_images`].
    strip_images: Arc<AtomicBool>,
    /// Optional callback for the child's exit (see [`ExitCallback`]).
    /// Shared with the reader thread, which is usually the first to see it.
    exit_callback: Arc<Mutex<Option<ExitCallback>>>,
    /// Coprocess manager for piping terminal output to external processes
    coprocess_manager: Arc<Mutex<CoprocessManager>>,
    /// PID of the spawned child process (shell or command), set after spawn
    child_pid: Option<u32>,
    /// The process that spawned the child. A forked copy of this session
    /// must not signal it.
    owner_pid: u32,
    /// Exit code once `try_wait`/`wait`/`kill` (or a respawn's cleanup) has
    /// reaped the child (SEC-125). `Some` means the PID is released to the
    /// OS and may be recycled, so nothing may signal it again. Every reap
    /// records under this lock and every signal is sent while holding it,
    /// so an "unreaped" check cannot go stale before the kill(2). Shared
    /// with the reader thread for its alt-screen pulse; each spawn installs
    /// a fresh record so a still-draining old reader keeps its own child's.
    reaped: Arc<Mutex<Option<i32>>>,
    /// The current reader thread's gate. Each reader gets a fresh one.
    reader_gate: Arc<ReaderGate>,
    /// The current child's input, for the writers [`Self::input_writer`] hands
    /// out.
    current_input: Arc<Mutex<Option<PtyInputHandle>>>,
    /// Test seam: the reader thread sleeps this long before its first read,
    /// so a test can make the child exit before any output is read.
    #[cfg(test)]
    first_read_delay: Option<std::time::Duration>,
    /// Test seam: processing a chunk that contains this marker panics.
    #[cfg(test)]
    panic_on_output: Option<&'static str>,
    /// Test seam: the parent environment a spawn inherits, in place of the
    /// real process env, so env-drop tests need no process-global `set_var`
    /// (QA-196).
    #[cfg(test)]
    parent_env_override: Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>,
    /// Test seam: SIGWINCH deliveries this session attempted.
    #[cfg(all(test, unix))]
    signals_sent: Arc<std::sync::atomic::AtomicUsize>,
    /// Test seam: `1` fails the next `master.resize` (the ioctl half), `2`
    /// fails the next SIGWINCH delivery, so the resize-ordering contract
    /// (card 01a1dd15) is testable without a real failing master.
    #[cfg(all(test, unix))]
    fail_next_resize_step: Arc<std::sync::atomic::AtomicUsize>,
}

/// Exclusive terminal access that republishes the session's wait-free
/// geometry mirror when dropped, so `size()`/`cursor_position()` never go
/// stale after a mutation (QA-195). Returned by
/// [`PtySession::terminal_write`].
pub struct TerminalWriteGuard<'a> {
    guard: parking_lot::RwLockWriteGuard<'a, Terminal>,
    geometry: &'a GeometryMirror,
}

/// The handles one [`TerminalWriteGuard`] needs, cloned out of a session by
/// [`PtySession::terminal_writer`].
#[doc(hidden)]
pub struct TerminalWriter {
    terminal: Arc<RwLock<Terminal>>,
    geometry: Arc<GeometryMirror>,
    applied: Arc<Mutex<AppliedHooks>>,
}

impl TerminalWriter {
    /// Add an [`AppliedOutputCallback`] next to the one
    /// [`PtySession::set_applied_output_callback`] installs. It runs under
    /// the same terms, and also from [`PtySession::fire_output_callback`].
    /// Returns an id for [`Self::remove_applied_listener`].
    pub fn add_applied_listener(&self, listener: AppliedOutputCallback) -> u64 {
        let mut hooks = self.applied.lock();
        hooks.next_id += 1;
        let id = hooks.next_id;
        hooks.listeners.push((id, listener));
        id
    }

    /// Remove a listener; `false` if `id` is not registered.
    pub fn remove_applied_listener(&self, id: u64) -> bool {
        let mut hooks = self.applied.lock();
        let before = hooks.listeners.len();
        hooks.listeners.retain(|(entry, _)| *entry != id);
        hooks.listeners.len() != before
    }

    /// Lock the terminal as [`PtySession::terminal_write`] does, giving up
    /// after `wait`, for a caller that holds another lock while it waits.
    pub fn write_within(&self, wait: std::time::Duration) -> Option<TerminalWriteGuard<'_>> {
        Some(TerminalWriteGuard {
            guard: self.terminal.try_write_for(wait)?,
            geometry: &self.geometry,
        })
    }
}

impl std::ops::Deref for TerminalWriteGuard<'_> {
    type Target = Terminal;
    fn deref(&self) -> &Terminal {
        &self.guard
    }
}

impl std::ops::DerefMut for TerminalWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Terminal {
        &mut self.guard
    }
}

impl Drop for TerminalWriteGuard<'_> {
    fn drop(&mut self) {
        self.geometry.publish(&self.guard);
    }
}

impl PtySession {
    /// Create a new PTY session with the specified dimensions
    ///
    /// # Arguments
    /// * `cols` - Number of columns (width)
    /// * `rows` - Number of rows (height)
    /// * `max_scrollback` - Maximum number of scrollback lines
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        // Check environment variable once at initialization
        let reply_xtwinops = std::env::var("PAR_TERM_REPLY_XTWINOPS")
            .ok()
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);

        let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(
            cols,
            rows,
            max_scrollback,
        )));
        // PM-006: the image cell-span math (how many rows the cursor
        // advances after a Sixel/OSC 1337 image) reads the core's cell
        // dimensions, whose construction default (1, 2) disagrees with
        // the PTY winsize pixel extent this session derives at 10x20 —
        // a 120-px sixel scrolled ~60 rows instead of 6. Seed the same
        // default the PTY advertises until a client reports
        // `refresh-client -p` cell pixels.
        terminal.write().set_cell_dimensions(10, 20);
        let recording_flag = terminal.read().recording_flag();
        let session = Self {
            terminal,
            pty_master: None,
            held_slave: None,
            child: None,
            reader_thread: None,
            writer: None,
            running: Arc::new(AtomicBool::new(false)),
            recording_flag,
            input_queue: None,
            env_vars: Vec::new(),
            cwd: None,
            cols: cols as u16,
            rows: rows as u16,
            cell_pixel_width: 10,
            cell_pixel_height: 20,
            update_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_output_at: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            exit_seen_at: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            update_signal: Arc::new((parking_lot::Mutex::new(()), parking_lot::Condvar::new())),
            reply_xtwinops: Arc::new(AtomicBool::new(reply_xtwinops)),
            geometry: Arc::new(GeometryMirror::default()),
            output_callback: Arc::new(Mutex::new(None)),
            output_damage_callback: Arc::new(Mutex::new(None)),
            output_listeners: Arc::default(),
            applied_output_callback: Arc::default(),
            strip_images: Arc::default(),
            exit_callback: Arc::new(Mutex::new(None)),
            coprocess_manager: Arc::new(Mutex::new(CoprocessManager::new())),
            child_pid: None,
            owner_pid: std::process::id(),
            reaped: Arc::new(Mutex::new(None)),
            reader_gate: Arc::default(),
            current_input: Arc::default(),
            #[cfg(test)]
            first_read_delay: None,
            #[cfg(test)]
            panic_on_output: None,
            #[cfg(test)]
            parent_env_override: None,
            #[cfg(all(test, unix))]
            signals_sent: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(all(test, unix))]
            fail_next_resize_step: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        session.geometry.publish(&session.terminal.read());
        session
    }

    // === Coprocess Management ===
}

impl Drop for PtySession {
    fn drop(&mut self) {
        // A forked child: the process, tty and threads are the parent's.
        // Killing, locking or joining would reach them or hang, and dropping
        // the writer types an end-of-file into the shared tty. Leak them all;
        // the coprocess manager guards its own drop the same way.
        if std::process::id() != self.owner_pid {
            std::mem::forget((
                self.writer.take(),
                self.pty_master.take(),
                self.held_slave.take(),
                self.child.take(),
                self.input_queue.take(),
                self.reader_thread.take(),
            ));
            return;
        }

        // Stop all coprocesses
        {
            let mut mgr = self.coprocess_manager.lock();
            mgr.stop_all();
        }

        // Kill the child process if still running
        if self.is_running() {
            let _ = self.kill();
        }

        // Signal the reader thread to stop (best-effort: it is typically blocked
        // in `read()` and only actually unblocks once the master fd / child
        // process closes below).
        self.running.store(false, Ordering::SeqCst);

        // Shut down the input writer queue before the writer/master drops,
        // so the drain thread's pending writes fail fast against a closed
        // tty instead of blocking (card 01a218f2). Bounded join: a thread
        // still blocked in write_all on a live tty is detached, and the
        // master close below fails it (same policy as the reader thread).
        self.current_input.lock().take();
        if let Some(queue) = self.input_queue.take() {
            queue.shutdown(self.pty_master.as_deref());
        }

        // Force-close the writer AND the PTY master fd BEFORE waiting for the
        // reader thread (ARC-018). The reader is blocked on `read()`; combined
        // with the child kill above (which closes the slave side), closing our
        // copy of the master lets the blocked read return EOF so the thread
        // joins promptly instead of being detached at the timeout. This mirrors
        // the already-correct restart path `cleanup_previous_session()`.
        if let Some(writer) = self.writer.take() {
            drop(writer);
        }
        if let Some(master) = self.pty_master.take() {
            drop(master);
        }
        self.held_slave = None;

        // No release starts from here on, and one in progress is waited for.
        // Dropped from a callback, the thread that would have to finish is
        // this one or is waiting for this one: retire it instead.
        let timer = &self.reader_gate.sync_timer;
        let in_release = timer.on_timer_thread();
        let in_reader = self
            .reader_thread
            .as_ref()
            .is_some_and(|handle| handle.thread().id() == std::thread::current().id());
        if in_release || in_reader {
            self.reader_gate.retired.store(true, Ordering::SeqCst);
        }
        timer.close();
        if in_release {
            // The reader may be waiting for this release to end.
            self.reader_thread = None;
        } else if !in_reader {
            timer.wait_released(std::time::Duration::from_secs(2));
        }

        // Wait for the reader thread to finish with timeout
        if let Some(handle) = self.reader_thread.take() {
            use std::time::Duration;

            // Give it 2 seconds to finish gracefully
            let timeout = Duration::from_secs(2);
            let start = std::time::Instant::now();

            // Poll for thread completion
            while !handle.is_finished() && start.elapsed() < timeout {
                std::thread::sleep(Duration::from_millis(10));
            }

            if handle.is_finished() {
                let _ = handle.join();
                debug_log!("PTY_SHUTDOWN", "Reader thread joined successfully");
            } else {
                debug_info!(
                    "PTY_SHUTDOWN",
                    "Reader thread did not finish within {}s timeout, abandoning join",
                    timeout.as_secs()
                );
                // Thread will be detached and cleaned up by OS
                // This prevents indefinite hang during shutdown
            }
        }

        // A child that exited by itself has not been reaped. Last, because an
        // exiting session leader stalls on macOS while its tty is open.
        self.reap_exited();

        debug_log!("PTY_SHUTDOWN", "PtySession dropped");
    }
}

/// The shareable half of a [`PtySession`]'s wait primitives (ENH-011):
/// the update condvar, the generation counter, the running flag, and the
/// terminal — everything [`UpdateWaiter::wait_for_update`] blocks on, none
/// of it needing `&PtySession` (which is not `Sync`).
#[derive(Clone)]
pub struct UpdateWaiter {
    terminal: Arc<RwLock<Terminal>>,
    signal: Arc<(parking_lot::Mutex<()>, parking_lot::Condvar)>,
    generation: Arc<std::sync::atomic::AtomicU64>,
    running: Arc<AtomicBool>,
}

impl UpdateWaiter {
    /// Whether the session's child is still running, so output can still
    /// arrive: the flag [`PtySession::is_running`] reports, readable without
    /// access to the session. It tells a `None` from
    /// [`Self::wait_for_update`] that means the child is gone (`false`) from
    /// one that means the timeout passed (`true`). The waiter follows the
    /// session across respawns, so it reads `true` again after a new spawn.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Block until the update generation advances past `since` or `timeout`
    /// elapses.
    ///
    /// Signalled by the reader thread's content-applied generation bump, so
    /// wakeups are immediate against a sleep poll — and race-free: the
    /// signal fires only after the terminal write guard has dropped, so a
    /// woken caller sees applied content, not in-flight bytes.
    ///
    /// # Arguments
    /// * `since` - The generation to wait past (from `update_generation()`)
    /// * `timeout` - Maximum time to block
    ///
    /// # Returns
    /// The new generation, or `None` on timeout or child exit with no new
    /// content (nothing further can arrive, so waiting would just hang).
    pub fn wait_for_update(&self, since: u64, timeout: std::time::Duration) -> Option<u64> {
        let deadline = std::time::Instant::now() + timeout;
        let (lock, signal) = &*self.signal;
        let mut guard = lock.lock();
        loop {
            let now = self.generation.load(Ordering::SeqCst);
            if now > since {
                return Some(now);
            }
            if !self.running.load(Ordering::SeqCst) && now == since {
                return None;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            signal.wait_for(&mut guard, remaining);
        }
    }

    /// Block until `predicate` holds on the terminal, re-checking after
    /// every applied update, or until `timeout` elapses.
    ///
    /// # Arguments
    /// * `timeout` - Maximum time to block
    /// * `predicate` - Checked against a read-locked terminal; must not block
    ///
    /// # Returns
    /// `true` if the predicate held within the timeout.
    pub fn wait_until(
        &self,
        timeout: std::time::Duration,
        predicate: impl Fn(&Terminal) -> bool,
    ) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut gen = self.generation.load(Ordering::SeqCst);
        loop {
            if predicate(&self.terminal.read()) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return false;
            }
            match self.wait_for_update(gen, remaining) {
                Some(next) => gen = next,
                // Timed out or the child exited: either way, content that
                // raced the final generation check deserves one last look.
                None => return predicate(&self.terminal.read()),
            }
        }
    }
}

#[cfg(test)]
mod sync_timer_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod cell_dimension_seed_tests {
    use super::*;

    /// PM-006: the pane terminal's cell dimensions match the PTY winsize's
    /// 10x20-pixel default, so the image cell-span math advances the
    /// cursor the way the pane program and a host terminal lay out (a
    /// 120-px sixel advances 6 rows, not ~60) until a client reports
    /// `refresh-client -p` cell pixels.
    #[test]
    fn the_pane_terminal_seeds_the_ptys_cell_pixel_default() {
        let session = PtySession::new(80, 24, 1000);
        let (w, h) = session.terminal().read().cell_dimensions();
        assert_eq!(
            (w, h),
            (10, 20),
            "image cell-span math agrees with the winsize"
        );
    }
}
