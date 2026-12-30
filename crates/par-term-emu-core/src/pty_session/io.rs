//! PTY I/O: output callbacks, input writes (and the cloneable input
//! handle mux uses), resize, and SIGWINCH delivery.

use super::*;
use crate::terminal::ObserverDispatchBatch;
use parking_lot::Condvar;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Capacity of the per-session input queue: the number of `write` chunks a
/// caller may run ahead of the tty before backpressure blocks it. 16 chunks
/// of 64 KiB caps the queue at 1 MiB per session.
const INPUT_QUEUE_CHUNKS: usize = 16;

/// Most bytes of device-query replies that wait for the tty. The reader must
/// not block, so a child that does not read them loses the rest.
const REPLY_QUEUE_BYTES: usize = 1024 * 1024;

/// Per-session background input writer (card 01a218f2). `PtySession::write`
/// and [`PtyInputHandle::write`] enqueue onto a bounded queue instead of
/// blocking on the tty round trip under the writer mutex; a dedicated
/// thread drains it into the PTY under the same writer mutex `get_writer()`
/// consumers use, so all tty input stays mutually serialized. The reader
/// thread's query replies are queued here too and take turns with it. Input recording happens at enqueue
/// time, synchronous on the caller thread under the recording-flag gate —
/// the exact recording semantics the pre-queue code had (after
/// `stop_recording()` returns, every `write` that returned `Ok` before it
/// is in the recording; byte-exact). A tty write failure latches a sticky
/// error that the next `write` reports; the thread keeps consuming
/// (discarding) so senders never block on a broken tty. Closing the queue
/// wakes a sender blocked on a full queue with an error, whatever the drain
/// thread is doing: a tty another process holds open can block it for ever.
pub(super) struct InputWriterQueue {
    shared: Arc<QueueShared>,
    /// Held across record and enqueue, so recordings keep the queue order.
    /// Its holder may be blocked on a full queue: closing must not take it.
    turn: Mutex<()>,
    error: Arc<Mutex<Option<String>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    terminal: Arc<RwLock<Terminal>>,
    recording: Arc<AtomicBool>,
}

/// What the senders and the drain thread share. `state` is never held
/// across a tty write or another lock.
#[derive(Default)]
struct QueueShared {
    state: Mutex<QueueState>,
    changed: Condvar,
}

#[derive(Default)]
struct QueueState {
    chunks: VecDeque<Vec<u8>>,
    /// Device-query replies. They take turns with `chunks`.
    replies: VecDeque<Vec<u8>>,
    reply_bytes: usize,
    /// Set from the first dropped reply until one is accepted again.
    reply_overflow: bool,
    /// Whether the last thing popped was a reply.
    replied_last: bool,
    /// No more chunks are accepted.
    closed: bool,
    /// A kill is in progress: senders wait for its outcome.
    held: bool,
}

impl QueueShared {
    fn update(&self, change: impl FnOnce(&mut QueueState)) {
        change(&mut self.state.lock());
        self.changed.notify_all();
    }

    /// Block while the queue is full or held, at most until `deadline`.
    /// `false` when the deadline passed first.
    fn wait_for_room(
        &self,
        state: &mut parking_lot::MutexGuard<'_, QueueState>,
        deadline: Option<Instant>,
    ) -> bool {
        while !state.closed && (state.held || state.chunks.len() >= INPUT_QUEUE_CHUNKS) {
            match deadline {
                None => self.changed.wait(state),
                Some(deadline) if Instant::now() < deadline => {
                    self.changed.wait_until(state, deadline);
                }
                Some(_) => return false,
            }
        }
        true
    }

    /// Block while the queue is full or held. `false` once it is closed.
    fn push(&self, chunk: Vec<u8>) -> bool {
        let mut state = self.state.lock();
        self.wait_for_room(&mut state, None);
        if state.closed {
            return false;
        }
        state.chunks.push_back(chunk);
        self.changed.notify_all();
        true
    }

    /// Queue a reply without waiting. A reply that does not fit is dropped
    /// whole: part of an escape sequence would be worse than none.
    fn push_reply(&self, reply: Vec<u8>) {
        let mut state = self.state.lock();
        if state.closed {
            return;
        }
        // An empty queue takes any size: a clipboard reply can be large.
        if state.reply_bytes > 0 && state.reply_bytes + reply.len() > REPLY_QUEUE_BYTES {
            // Once per episode: the child controls the rate.
            if !std::mem::replace(&mut state.reply_overflow, true) {
                log::warn!(
                    "par-term-emu: dropping device-query replies: the child is not \
                     reading its input"
                );
            }
            return;
        }
        state.reply_overflow = false;
        state.reply_bytes += reply.len();
        state.replies.push_back(reply);
        self.changed.notify_all();
    }

    /// The next thing to write, and whether it is a reply, or `None` once
    /// closed and empty.
    fn pop(&self) -> Option<(Vec<u8>, bool)> {
        let mut state = self.state.lock();
        loop {
            // Alternate while both wait: a child that keeps asking must not
            // starve host input, nor a long input queue its replies.
            if !(state.replied_last && !state.chunks.is_empty()) {
                if let Some(reply) = state.replies.pop_front() {
                    state.reply_bytes -= reply.len();
                    state.replied_last = true;
                    return Some((reply, true));
                }
            }
            if let Some(chunk) = state.chunks.pop_front() {
                state.replied_last = false;
                self.changed.notify_all();
                return Some((chunk, false));
            }
            if state.closed {
                return None;
            }
            self.changed.wait(&mut state);
        }
    }
}

impl InputWriterQueue {
    /// Create the queue and start its drain thread over the PTY writer.
    /// Called from `spawn`; `writer` is the same handle `get_writer()`
    /// consumers share. A drain-thread spawn failure is
    /// returned: a queue without a drain thread would accept `spawn` and
    /// then fail every write.
    pub(super) fn start(
        writer: Arc<Mutex<Box<dyn Write + Send>>>,
        terminal: Arc<RwLock<Terminal>>,
        recording: Arc<AtomicBool>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(QueueShared::default());
        let thread_shared = Arc::clone(&shared);
        let error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let thread_error = Arc::clone(&error);
        let handle = super::spawn_worker("pty-input-writer", move || {
            input_writer_thread(&thread_shared, writer, thread_error)
        })
        .inspect_err(|e| {
            debug::log(
                debug::DebugLevel::Error,
                "PTY_INPUT",
                &format!("input writer thread spawn failed: {e}"),
            );
        })?;
        Ok(Self {
            shared,
            turn: Mutex::new(()),
            error,
            thread: Mutex::new(Some(handle)),
            terminal,
            recording,
        })
    }

    /// Make senders wait until [`Self::release`] or [`Self::abort`].
    pub(super) fn hold(&self) {
        self.shared.update(|state| state.held = true);
    }

    /// Undo [`Self::hold`].
    pub(super) fn release(&self) {
        self.shared.update(|state| state.held = false);
    }

    /// Close and drop the pending chunks: the child they were for is gone.
    /// Never waits on a blocked sender or the drain thread.
    pub(super) fn abort(&self) {
        self.shared.update(|state| {
            state.closed = true;
            state.chunks.clear();
            state.replies.clear();
        });
    }

    /// Close the queue and join the drain thread with a bounded timeout —
    /// the drop/restart counterpart of the reader thread's 2 s join. The
    /// thread writes the pending chunks and exits; one still blocked in
    /// `write_all` on a live tty is detached (the master close that follows
    /// fails it fast). `master` is the PTY's master end.
    pub(super) fn shutdown(&self, master: Option<&(dyn portable_pty::MasterPty + Send)>) {
        self.shared.update(|state| {
            state.closed = true;
            state.replies.clear();
        });
        let handle = self.thread.lock().take();
        if let Some(handle) = handle {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                discard_unreadable_input(master);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                debug::log(
                    debug::DebugLevel::Info,
                    "PTY_INPUT",
                    "input writer thread did not finish within 2s, detaching",
                );
            }
        }
    }

    /// Enqueue `data` for the drain thread. Backpressure: blocks while
    /// [`INPUT_QUEUE_CHUNKS`] chunks are pending. A latched tty failure is
    /// reported sticky; a failed enqueue reports the latched error or, if
    /// the queue is closed without one, a generic `IoError`.
    pub(super) fn write(&self, data: &[u8]) -> Result<(), PtyError> {
        self.write_parts(&[data])
    }

    /// Queue a device-query reply for the drain thread. Never blocks on the
    /// tty or on host input, and is not recorded as input.
    pub(super) fn push_reply(&self, reply: Vec<u8>) {
        self.shared.push_reply(reply);
    }

    /// [`Self::write`] for several parts that nothing may split: they are
    /// one chunk, so neither another writer nor a reply lands between them.
    pub(super) fn write_parts(&self, parts: &[&[u8]]) -> Result<(), PtyError> {
        let turn = self.turn.lock();
        self.write_in_turn(turn, parts)
    }

    /// [`Self::write_parts`] that gives up after `wait`, returning `None`
    /// with nothing queued or recorded.
    fn write_parts_within(&self, parts: &[&[u8]], wait: Duration) -> Option<Result<(), PtyError>> {
        let deadline = Instant::now() + wait;
        let turn = self.turn.try_lock_until(deadline)?;
        // Room made now stays: only a holder of the turn adds chunks.
        let room = self
            .shared
            .wait_for_room(&mut self.shared.state.lock(), Some(deadline));
        room.then(|| self.write_in_turn(turn, parts))
    }

    fn write_in_turn(
        &self,
        _turn: parking_lot::MutexGuard<'_, ()>,
        parts: &[&[u8]],
    ) -> Result<(), PtyError> {
        if let Some(err) = self.error.lock().clone() {
            return Err(PtyError::IoError(std::io::Error::other(err)));
        }
        // Record at enqueue time, synchronous on the caller — the flag
        // gate means the exclusive Terminal lock is paid only while a
        // recording is actually running (card 01a218f2 criterion 2).
        if self.recording.load(Ordering::SeqCst) {
            let mut terminal = self.terminal.write();
            parts.iter().for_each(|data| terminal.record_input(data));
        }
        if !self.shared.push(parts.concat()) {
            let latched = self.error.lock().clone();
            return Err(input_writer_gone_error(latched));
        }
        // The documented write-side twin of the reader's `log_pty_read`
        // (QA-005): the drain thread logs nothing, so enqueue time is the
        // write's only synchronous observation point.
        parts.iter().for_each(|data| debug::log_pty_write(data));
        Ok(())
    }
}

impl Drop for InputWriterQueue {
    fn drop(&mut self) {
        // The drain thread owns its half of `shared` and would wait for ever.
        self.shared.update(|state| state.closed = true);
    }
}

/// Build the error for a failed enqueue — the latched tty failure when one
/// exists, otherwise a generic "drain thread is gone" `IoError`.
fn input_writer_gone_error(latched: Option<String>) -> PtyError {
    PtyError::IoError(std::io::Error::other(
        latched.unwrap_or_else(|| "PTY input is closed".into()),
    ))
}

/// End a write blocked on a full tty that no process has open any more.
///
/// On Linux such a write never fails: the slave can be opened again, so the
/// kernel keeps the unread input and the writer waits for room. Nobody is
/// left to read it, so it is discarded, and resuming the master's output
/// wakes the writer. A slave that is still open is left alone.
#[cfg(target_os = "linux")]
fn discard_unreadable_input(master: Option<&(dyn portable_pty::MasterPty + Send)>) {
    let Some(fd) = master.and_then(|master| master.as_raw_fd()) else {
        return;
    };
    let mut poll = libc::pollfd {
        fd,
        events: 0,
        revents: 0,
    };
    // SAFETY: the borrowed master keeps `fd` open across the calls, and
    // `poll` is one valid entry.
    unsafe {
        if libc::poll(&mut poll, 1, 0) == 1 && poll.revents & libc::POLLHUP != 0 {
            libc::tcflush(fd, libc::TCOFLUSH);
            libc::tcflow(fd, libc::TCOOFF);
            libc::tcflow(fd, libc::TCOON);
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn discard_unreadable_input(_master: Option<&(dyn portable_pty::MasterPty + Send)>) {}

/// The drain loop: FIFO order, tty-only work, sticky error latch with
/// discard-on-error so senders never block on a broken tty.
fn input_writer_thread(
    shared: &QueueShared,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    error: Arc<Mutex<Option<String>>>,
) {
    /// Closes on any exit, a panic included, so no sender waits on a queue
    /// nothing drains.
    struct CloseOnExit<'a>(&'a QueueShared);
    impl Drop for CloseOnExit<'_> {
        fn drop(&mut self) {
            self.0.update(|state| state.closed = true);
        }
    }
    let _close = CloseOnExit(shared);
    while let Some((data, is_reply)) = shared.pop() {
        // A reply is best-effort: it neither latches an error nor obeys one.
        if !is_reply && error.lock().is_some() {
            continue;
        }
        let result = {
            let mut w = writer.lock();
            w.write_all(&data).and_then(|()| w.flush())
        };
        if let (false, Err(e)) = (is_reply, result) {
            *error.lock() = Some(e.to_string());
        }
    }
}

/// The shared handles one PTY input write needs — the input queue and the
/// liveness flag — cloned out of a session so the write can happen with no
/// broader lock held. [`PtyInputHandle::write`] mirrors
/// [`PtySession::write`] exactly: same liveness check, same input
/// recording, same errors.
#[derive(Clone)]
#[doc(hidden)]
pub struct PtyInputHandle {
    queue: Arc<InputWriterQueue>,
    running: Arc<AtomicBool>,
}

impl PtyInputHandle {
    /// Write input bytes to the PTY — [`PtySession::write`] without
    /// `&mut self`, for a caller holding a broader lock (the mux
    /// dispatcher's tree mutex, the Python bindings' session lock) that must
    /// release it before a write.
    ///
    /// # Arguments
    /// * `data` - Bytes to write to the PTY
    ///
    /// # Returns
    /// `Ok(())` once the bytes are enqueued for the drain thread (not yet
    /// necessarily on the tty); the same errors as [`PtySession::write`] —
    /// `NotStartedError` when the session is not running, `IoError` for a
    /// latched tty failure (sticky, may report one call after the failing
    /// write) or a gone drain thread.
    #[doc(hidden)]
    pub fn write(&self, data: &[u8]) -> Result<(), PtyError> {
        self.write_parts(&[data])
    }

    /// [`Self::write`] for several chunks that no other writer may split,
    /// such as a bracketed paste.
    fn write_parts(&self, parts: &[&[u8]]) -> Result<(), PtyError> {
        if !self.running.load(Ordering::SeqCst) {
            return Err(PtyError::NotStartedError);
        }
        self.queue.write_parts(parts)
    }

    /// [`Self::write_parts`] for a caller that must stay responsive: `None`
    /// when the queue had no room within `wait`, with nothing queued.
    #[doc(hidden)]
    pub fn write_parts_within(
        &self,
        parts: &[&[u8]],
        wait: Duration,
    ) -> Option<Result<(), PtyError>> {
        if !self.running.load(Ordering::SeqCst) {
            return Some(Err(PtyError::NotStartedError));
        }
        self.queue.write_parts_within(parts, wait)
    }
}

/// The input of whichever child the session has when a write happens: what
/// [`PtySession::input_writer`] returns.
struct CurrentInput(Arc<Mutex<Option<PtyInputHandle>>>);

impl Write for CurrentInput {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        // A statement of its own: the slot is free while the write waits.
        let input = self.0.lock().clone();
        input
            .ok_or(PtyError::NotStartedError)
            .and_then(|input| input.write(data))
            .map_err(std::io::Error::other)?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Pixel extent of `cells` cells at `cell_px` pixels each, saturated to the
/// `u16` a `winsize`/`PtySize` field can hold (QA-182: `cols * cell_w` in
/// `u16` overflowed at 2000 columns of 40 px cells).
#[doc(hidden)]
pub fn pixel_extent(cells: u16, cell_px: u16) -> u16 {
    u16::try_from(u32::from(cells) * u32::from(cell_px)).unwrap_or(u16::MAX)
}

/// Whether nothing else reaped the child, which releases its PID for another
/// process: the kernel does where SIGCHLD is ignored. `WNOWAIT` leaves the
/// status for the session.
#[cfg(unix)]
pub(super) fn still_our_child(pid: u32, owner: u32) -> bool {
    // A forked copy of the host cannot ask.
    if std::process::id() != owner {
        return true;
    }
    // SAFETY: an all-zero `siginfo_t` is valid and `waitid` only writes it.
    let failed = unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) != 0
    };
    !(failed && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
}

/// Deliver SIGWINCH to the child's process group, falling back to the PID.
///
/// The single delivery path for every resize trigger — the reader thread's
/// alt-screen pulse, [`PtySession::resize`], and
/// [`PtySession::resize_with_pixels`] — so a resize reaches the child the
/// same way regardless of which API the caller used. The group is signalled
/// first so grandchildren (apps launched from the shell) also recalculate;
/// the direct PID is the fallback for a child that left its group.
///
/// Callers hold the session's reap-record lock, have seen it empty (SEC-125)
/// and have checked [`still_our_child`]; see [`PtySession::signal_winch`].
#[cfg(unix)]
pub(super) fn send_sigwinch(pid: u32, tag: &str, context: &str) -> std::io::Result<()> {
    // SAFETY: `kill(2)` has no memory-safety preconditions. The caller holds
    // the session's reap-record lock and has seen the child unreaped, and
    // only this session reaps its child (always recording under that lock),
    // so `pid` is still our child — live or a zombie — and cannot have been
    // recycled for an unrelated process. The negative form addresses only
    // that child's process group.
    unsafe {
        if libc::kill(-(pid as libc::pid_t), libc::SIGWINCH) == 0 {
            debug::log(
                debug::DebugLevel::Debug,
                tag,
                &format!("SIGWINCH sent to process group -{pid} ({context})"),
            );
            return Ok(());
        }
        let group_err = std::io::Error::last_os_error();
        if libc::kill(pid as libc::pid_t, libc::SIGWINCH) == 0 {
            debug::log(
                debug::DebugLevel::Debug,
                tag,
                &format!("SIGWINCH sent to PID {pid} (group failed: {group_err}; {context})"),
            );
            return Ok(());
        }
        let pid_err = std::io::Error::last_os_error();
        debug::log(
            debug::DebugLevel::Error,
            tag,
            &format!("SIGWINCH delivery failed for {context}: group {group_err}, pid {pid_err}"),
        );
        log::warn!(
            "par-term-emu: SIGWINCH delivery failed for {context}: group {group_err}, pid {pid_err}"
        );
        Err(pid_err)
    }
}

impl PtySession {
    /// Set a callback to be called whenever raw output is received from the PTY
    ///
    /// The callback is called with each chunk of output after the terminal has
    /// applied it (see [`OutputCallback`]). This is useful for streaming,
    /// logging, or recording.
    ///
    /// # Example
    /// ```no_run
    /// use par_term_emu_core::pty_session::PtySession;
    /// use std::sync::Arc;
    ///
    /// let mut pty = PtySession::new(80, 24, 1000);
    /// pty.set_output_callback(Arc::new(|data| {
    ///     println!("Received {} bytes", data.len());
    /// }));
    /// ```
    pub fn set_output_callback(&mut self, callback: OutputCallback) {
        *self.output_callback.lock() = Some(callback);
    }

    /// Add a raw-output listener next to whatever else receives the output,
    /// for a consumer that must not replace another's callback. It runs on
    /// the reader thread after the bytes are applied to the terminal, and
    /// from [`Self::fire_output_callback`].
    ///
    /// Returns an id for [`Self::remove_output_listener`].
    pub fn add_output_listener(&self, callback: OutputCallback) -> u64 {
        let mut listeners = self.output_listeners.lock();
        listeners.next_id += 1;
        let id = listeners.next_id;
        listeners.entries.push((id, callback));
        id
    }

    /// Remove a listener added with [`Self::add_output_listener`]. Returns
    /// `false` if it is not registered.
    pub fn remove_output_listener(&self, id: u64) -> bool {
        let mut listeners = self.output_listeners.lock();
        let before = listeners.entries.len();
        listeners.entries.retain(|(entry, _)| *entry != id);
        listeners.entries.len() != before
    }

    /// Set the damage-aware output callback
    /// ([`OutputDamageCallback`]). When set, the reader thread invokes it
    /// INSTEAD of any plain callback set with `set_output_callback`, with
    /// the same bytes plus the damage generation and the inclusive
    /// viewport row ranges the chunk changed since this consumer's previous
    /// chunk (ascending, 0-based, viewport-relative). Wholesale changes
    /// (scrolls, alt-screen switches, RIS, resize, snapshot restore) report
    /// the whole viewport, so a consumer's stale row set never survives
    /// them.
    pub fn set_output_callback_with_damage(&mut self, callback: OutputDamageCallback) {
        *self.output_damage_callback.lock() = Some(callback);
    }

    /// Set the callback for the child's exit ([`ExitCallback`]). It runs
    /// when the PTY reader reaches EOF or a terminal read error, and when
    /// `try_wait`, `wait` or `kill` observes the exit; never on a session
    /// whose child is still running.
    ///
    /// # Example
    /// ```no_run
    /// use par_term_emu_core::pty_session::PtySession;
    /// use std::sync::Arc;
    ///
    /// let mut pty = PtySession::new(80, 24, 1000);
    /// pty.set_exit_callback(Arc::new(|| {
    ///     println!("The pane's process is gone");
    /// }));
    /// ```
    pub fn set_exit_callback(&mut self, callback: ExitCallback) {
        *self.exit_callback.lock() = Some(callback);
    }

    /// Run the exit callback, if one is set, without holding its lock.
    pub(super) fn notify_exit(&self) {
        let callback = self.exit_callback.lock().clone();
        if let Some(callback) = callback {
            super::isolate("exit callback", || callback());
        }
    }

    /// Remove the output callback
    pub fn clear_output_callback(&mut self) {
        *self.output_callback.lock() = None;
        *self.output_damage_callback.lock() = None;
    }

    /// Fire the output callback with data that did not come from the PTY
    /// reader thread (e.g. tmux/mux mirror output fed by the frontend).
    ///
    /// Mirrors the reader thread's invocation so streaming/logging
    /// consumers see daemon-fed output identically. No in-crate caller:
    /// embedders that feed daemon-sourced bytes into a mirror session call
    /// it (par-term's mux mirror, `process_mux_output`), so it is not dead.
    pub fn fire_output_callback(&self, data: &[u8]) {
        // The added applied listeners see these bytes on the same terms as
        // the reader's; the single applied callback never did.
        let listeners: Vec<_> = {
            let hooks = self.applied_output_callback.lock();
            hooks.listeners.iter().map(|(_, l)| Arc::clone(l)).collect()
        };
        if !listeners.is_empty() {
            let term = self.terminal.write();
            for listener in listeners {
                super::isolate("applied output callback", || {
                    listener(Some(data), term.size())
                });
            }
        }
        {
            let guard = self.output_callback.lock();
            if let Some(ref callback) = *guard {
                callback(data);
            }
        }
        notify_listeners(&self.output_listeners, data);
    }

    /// Get a clone of the PTY writer for external use (e.g., streaming server)
    ///
    /// This allows external code to write input to the PTY in a thread-safe way.
    /// Returns None if the PTY is not running.
    pub fn get_writer(&self) -> Option<Arc<Mutex<Box<dyn Write + Send>>>> {
        self.writer.clone()
    }

    /// A writer to the PTY input that stays valid across respawns, for a
    /// consumer that keeps one, such as a server forwarding client input.
    /// [`Self::get_writer`] returns the current child's writer instead.
    ///
    /// Each `write` goes to whichever child the session has when it is made,
    /// including one spawned after this call. It joins the same queue as
    /// [`Self::write`], so it keeps that method's ordering, recording and
    /// backpressure, and needs no access to the session. A call takes the
    /// whole buffer or fails, and `flush` does nothing.
    ///
    /// The returned mutex is held while a write waits for queue space, so
    /// other users of the same writer wait with it.
    ///
    /// # Errors
    /// A write fails with an [`std::io::Error`] wrapping a [`PtyError`]:
    /// [`PtyError::NotStartedError`] before the first spawn, once the child
    /// is no longer running, and after the session is dropped, or
    /// [`PtyError::IoError`] after a tty write failure or when a kill or
    /// respawn closes the queue under a waiting write. The writer works
    /// again after the next successful spawn.
    pub fn input_writer(&self) -> Arc<Mutex<Box<dyn Write + Send>>> {
        Arc::new(Mutex::new(Box::new(CurrentInput(Arc::clone(
            &self.current_input,
        )))))
    }

    /// Write data to the PTY (send to the child process)
    ///
    /// The bytes are enqueued onto the session's bounded input queue; a
    /// dedicated thread writes them to the tty in FIFO order, so a large
    /// upload (or any write the kernel backpressures) never blocks this
    /// call on the tty round trip (card 01a218f2). `write` blocks only
    /// while 16 chunks are pending — the backpressure window — and takes
    /// no Terminal lock when recording is off (when recording is on, the
    /// enqueue-time `record_input` takes the lock, exactly like the
    /// pre-queue code).
    ///
    /// # Arguments
    /// * `data` - Bytes to write
    ///
    /// # Errors
    /// [`PtyError::NotStartedError`] when the session is not running.
    /// [`PtyError::IoError`] for a tty write failure — sticky, and may
    /// report one call after the failing write (the enqueue-time call
    /// returns `Ok` and the failure is latched for the next call).
    pub fn write(&mut self, data: &[u8]) -> Result<(), PtyError> {
        if !self.is_running() {
            return Err(PtyError::NotStartedError);
        }
        let Some(queue) = &self.input_queue else {
            return Err(PtyError::NotStartedError);
        };
        queue.write(data)
    }

    /// Write a string to the PTY (convenience method)
    ///
    /// # Arguments
    /// * `s` - String to write
    pub fn write_str(&mut self, s: &str) -> Result<(), PtyError> {
        self.write(s.as_bytes())
    }

    /// The input path detached from `&mut self`: the input queue and the
    /// liveness flag as shared handles, so a caller holding a broader lock
    /// (the mux dispatcher's tree mutex) can clone them under the lock,
    /// release it, and only then write, leaving `kill` reachable while the
    /// write is blocked — the enqueue blocks only on the
    /// queue's backpressure window, never on the tty round trip (QA-225,
    /// card 01a218f2). `None` when the session has no PTY input queue
    /// (never spawned), the same [`PtyError::NotStartedError`] condition
    /// [`PtySession::write`] reports.
    #[doc(hidden)]
    pub fn input_handle(&self) -> Option<PtyInputHandle> {
        Some(PtyInputHandle {
            queue: self.input_queue.as_ref()?.clone(),
            running: Arc::clone(&self.running),
        })
    }

    /// Resize the PTY and terminal
    ///
    /// The PTY half runs first: a failed ioctl (or SIGWINCH delivery)
    /// returns before the grid reflows, so the grid can never run ahead of
    /// the child's kernel winsize (card 01a1dd15). On success both halves
    /// land at the same size; on failure a caller retry re-runs the pair.
    ///
    /// # Arguments
    /// * `cols` - New number of columns
    /// * `rows` - New number of rows
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        let result = self.resize_pty(cols, rows);
        if result.is_ok() {
            self.resize_terminal(cols, rows).deliver();
        }
        result
    }

    /// [`Self::resize`] without delivering observer events: the batch is
    /// returned for the caller to deliver once every lock it holds around
    /// this session is released (a mux tree mutex, for one). Same PTY-first
    /// ordering as [`Self::resize`]: on a failed PTY resize the terminal is
    /// left untouched and the batch comes back empty — the old
    /// reflow-first ordering delivered real events for a resize the child
    /// never agreed to (card 01a1dd15).
    ///
    /// A size the terminal and the kernel winsize both already hold leaves
    /// the PTY alone, so the child gets no SIGWINCH. The terminal half
    /// still hands over the observer events it has queued.
    #[cfg(feature = "mux")]
    #[doc(hidden)]
    pub fn resize_deferred(
        &mut self,
        cols: u16,
        rows: u16,
    ) -> (Result<(), PtyError>, ObserverDispatchBatch) {
        if self.holds_size(cols, rows, None) {
            let batch = self
                .terminal
                .write()
                .resize_deferred(cols as usize, rows as usize);
            return (Ok(()), batch);
        }
        let result = self.resize_pty(cols, rows);
        if let Ok(()) = result {
            let batch = self.resize_terminal(cols, rows);
            return (result, batch);
        }
        (result, ObserverDispatchBatch::default())
    }

    /// Whether the terminal and the kernel winsize both already hold
    /// `cols`x`rows` and, when `pixels` is given, that text-area size, so a
    /// resize to it would change nothing and only signal the child. The two
    /// are compared separately: a restored snapshot sizes the terminal
    /// without the PTY, and a failed resize leaves the terminal behind.
    #[cfg(feature = "mux")]
    fn holds_size(&self, cols: u16, rows: u16, pixels: Option<(u16, u16)>) -> bool {
        let Some(master) = self.pty_master.as_ref() else {
            return false;
        };
        let Ok(pty) = master.get_size() else {
            return false;
        };
        let term = self.terminal.read();
        term.size() == (cols as usize, rows as usize)
            && (pty.cols, pty.rows) == (cols, rows)
            && pixels.is_none_or(|(width, height)| {
                term.pixel_size() == (width as usize, height as usize)
                    && (cfg!(windows) || (pty.pixel_width, pty.pixel_height) == (width, height))
            })
    }

    /// The terminal half of a resize: grid and geometry, with observer
    /// events returned undelivered so delivery waits for the guard to drop
    /// (ARC-001).
    fn resize_terminal(&mut self, cols: u16, rows: u16) -> ObserverDispatchBatch {
        self.cols = cols;
        self.rows = rows;
        let mut term = self.terminal.write();
        let batch = term.resize_deferred(cols as usize, rows as usize);
        self.geometry.publish(&term);
        super::notify_applied(&self.applied_output_callback, Some(&[]), term.size());
        batch
    }

    /// Set the [`AppliedOutputCallback`](super::AppliedOutputCallback).
    pub fn set_applied_output_callback(&mut self, callback: super::AppliedOutputCallback) {
        self.applied_output_callback.lock().callback = Some(callback);
    }

    /// The PTY half of [`Self::resize_deferred`]: the pixel-aware PTY
    /// resize at the tracked cell pixel size (updated by
    /// `resize_with_pixels`; the construction default until one runs).
    fn resize_pty(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        let pixel_width = pixel_extent(cols, self.cell_pixel_width);
        let pixel_height = pixel_extent(rows, self.cell_pixel_height);
        self.resize_pty_with_pixels(cols, rows, pixel_width, pixel_height)
    }

    /// Resize the PTY and terminal, including pixel dimensions
    ///
    /// This sets both character dimensions and pixel area for XTWINOPS 14 and
    /// updates the PTY's ws_xpixel/ws_ypixel so children can query it.
    pub fn resize_with_pixels(
        &mut self,
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> Result<(), PtyError> {
        let result = self.resize_pty_with_pixels(cols, rows, pixel_width, pixel_height);
        if result.is_ok() {
            self.resize_terminal_with_pixels(cols, rows, pixel_width, pixel_height)
                .deliver();
        }
        result
    }

    /// [`Self::resize_with_pixels`] without delivering observer events —
    /// the pixel-aware counterpart of [`Self::resize_deferred`], with the
    /// same PTY-first ordering and the same empty-batch-on-failure
    /// contract. As there, a size and text area both sides already hold
    /// leaves the PTY alone.
    #[cfg(feature = "mux")]
    #[doc(hidden)]
    pub fn resize_with_pixels_deferred(
        &mut self,
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> (Result<(), PtyError>, ObserverDispatchBatch) {
        if self.holds_size(cols, rows, Some((pixel_width, pixel_height))) {
            let batch = self
                .terminal
                .write()
                .resize_deferred(cols as usize, rows as usize);
            return (Ok(()), batch);
        }
        let result = self.resize_pty_with_pixels(cols, rows, pixel_width, pixel_height);
        if let Ok(()) = result {
            let batch = self.resize_terminal_with_pixels(cols, rows, pixel_width, pixel_height);
            return (result, batch);
        }
        (result, ObserverDispatchBatch::default())
    }

    /// The terminal half of a pixel-aware resize: grid, pixel size, and
    /// geometry, with observer events returned undelivered so delivery
    /// waits for the guard to drop (ARC-001).
    fn resize_terminal_with_pixels(
        &mut self,
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> ObserverDispatchBatch {
        self.cols = cols;
        self.rows = rows;
        // Cache per-cell pixel size so plain `resize()` (without pixels) and
        // future spawns can reuse it without falling back to the 10×20 default.
        if cols > 0 && rows > 0 {
            self.cell_pixel_width = (pixel_width / cols).max(1);
            self.cell_pixel_height = (pixel_height / rows).max(1);
        }
        let mut term = self.terminal.write();
        let batch = term.resize_deferred(cols as usize, rows as usize);
        term.set_pixel_size(pixel_width as usize, pixel_height as usize);
        self.geometry.publish(&term);
        super::notify_applied(&self.applied_output_callback, Some(&[]), term.size());
        batch
    }

    /// The PTY half of [`Self::resize_with_pixels_deferred`]: kernel
    /// winsize with pixels, then SIGWINCH.
    fn resize_pty_with_pixels(
        &mut self,
        cols: u16,
        rows: u16,
        pixel_width: u16,
        pixel_height: u16,
    ) -> Result<(), PtyError> {
        // Test seam (card 01a1dd15): inject an ioctl failure without a real
        // failing master.
        #[cfg(all(test, unix))]
        if self
            .fail_next_resize_step
            .load(std::sync::atomic::Ordering::Relaxed)
            == 1
        {
            return Err(PtyError::ResizeError(
                "injected master.resize failure".into(),
            ));
        }
        // Resize the PTY (sends SIGWINCH to child)
        if let Some(ref master) = self.pty_master {
            let pty_size = PtySize {
                rows,
                cols,
                pixel_width,
                pixel_height,
            };
            debug::log(
                debug::DebugLevel::Debug,
                "PTY_RESIZE",
                &format!(
                    "Calling master.resize({}, {}) with pixels {}x{}",
                    cols, rows, pixel_width, pixel_height
                ),
            );
            master.resize(pty_size).map_err(|e| {
                debug::log(
                    debug::DebugLevel::Error,
                    "PTY_RESIZE",
                    &format!("Failed to resize PTY: {}", e),
                );
                log::warn!("par-term-emu: PTY ioctl resize to {cols}x{rows} failed: {e}");
                PtyError::ResizeError(e.to_string())
            })?;
            debug::log(
                debug::DebugLevel::Debug,
                "PTY_RESIZE",
                "master.resize() completed successfully",
            );
            debug::log(
                debug::DebugLevel::Trace,
                "PTY_RESIZE",
                &format!(
                    "PTY resize complete: internal state now cols={}, rows={} (pixels {}x{})",
                    self.cols, self.rows, pixel_width, pixel_height
                ),
            );
        }

        // Manually deliver SIGWINCH after the pty resize: portable-pty's
        // resize() updates the kernel winsize but may not reliably deliver
        // the signal in all scenarios. Group-then-PID delivery and failure
        // logging live in [`send_sigwinch`]. A delivery failure surfaces to
        // the caller (card 01a1dd15): the kernel winsize has already moved,
        // so the caller's reflow (which only runs after this returns Ok)
        // is skipped and the grid cannot run ahead of a child that was
        // never notified.
        #[cfg(unix)]
        if let Err(err) = self.signal_winch(
            "PTY_RESIZE",
            &format!("resize {cols}x{rows} ({pixel_width}x{pixel_height} px)"),
        ) {
            log::warn!(
                "par-term-emu: SIGWINCH delivery failed after PTY resize to {cols}x{rows}: {err}"
            );
            return Err(PtyError::ResizeError(format!(
                "SIGWINCH delivery failed: {err}"
            )));
        }

        Ok(())
    }

    /// Deliver SIGWINCH to the child unless it has been reaped (SEC-125):
    /// the reap record stays locked across the delivery, so no reap can
    /// release the PID between the check and the `kill(2)`. The delivery
    /// result propagates, so a failed resize is observable and the reflow
    /// can be skipped (card 01a1dd15).
    #[cfg(unix)]
    pub(super) fn signal_winch(&self, tag: &str, context: &str) -> std::io::Result<()> {
        let record = self.reaped.lock();
        if record.is_some() {
            return Ok(());
        }
        if let Some(pid) = self
            .child_pid
            .filter(|&pid| still_our_child(pid, self.owner_pid))
        {
            #[cfg(test)]
            if self
                .fail_next_resize_step
                .load(std::sync::atomic::Ordering::Relaxed)
                == 2
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected SIGWINCH failure",
                ));
            }
            #[cfg(test)]
            self.signals_sent.fetch_add(1, Ordering::SeqCst);
            send_sigwinch(pid, tag, context)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::debug::test_support::{install_facade_capture, lock_facade};

    /// BINDINGS-03: replies that keep arriving do not starve host input,
    /// and each side stays in order.
    #[test]
    fn a_stream_of_replies_does_not_starve_host_input() {
        let shared = QueueShared::default();
        let mut sent = 0u8;
        let mut reply = |shared: &QueueShared| {
            sent += 1;
            shared.push_reply(vec![b'r', sent]);
        };
        reply(&shared);
        reply(&shared);
        for chunk in [b"h1", b"h2", b"h3"] {
            assert!(shared.push(chunk.to_vec()));
        }
        let mut popped = Vec::new();
        for _ in 0..6 {
            popped.push(shared.pop().expect("open").0);
            // The child never stops asking.
            reply(&shared);
        }
        let expected: [&[u8]; 6] = [b"r\x01", b"h1", b"r\x02", b"h2", b"r\x03", b"h3"];
        assert_eq!(popped, expected);
    }

    /// The enqueue path logs the write synchronously (QA-005): an
    /// in-memory writer stands in for the tty, and the PTY_WRITE record
    /// with the payload's hex must be in the capture as soon as `write`
    /// returns Ok.
    #[test]
    fn the_input_writer_logs_a_pty_write_record_on_the_enqueue_path() {
        let _facade = lock_facade();
        let capture = install_facade_capture();
        capture.lock().clear();
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(std::io::Cursor::new(Vec::new()))));
        let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 100)));
        let queue = InputWriterQueue::start(writer, terminal, Arc::new(AtomicBool::new(false)))
            .expect("the drain thread starts");
        queue.write(b"echo QA-005").expect("the enqueue succeeds");
        // Other tests' writes reach the same capture: match on this payload.
        let buffer = capture.lock();
        assert!(
            buffer
                .iter()
                .any(|(message, category)| category == "PTY_WRITE"
                    && message.contains("wrote 11 bytes")
                    && message.contains("65 63 68 6f 20 51 41 2d 30 30 35")),
            "the enqueue path emits a PTY_WRITE record for the payload"
        );
    }

    /// A terminal sized without its PTY, as a restored snapshot leaves it,
    /// is not at the target: the re-fit must still reach the kernel.
    #[cfg(feature = "mux")]
    #[test]
    fn a_terminal_sized_without_its_pty_does_not_hold_the_size() {
        let mut session = PtySession::new(80, 24, 100);
        session.spawn_shell().expect("the shell spawns");
        assert!(session.holds_size(80, 24, None));
        session.terminal.write().resize(60, 10);
        assert!(!session.holds_size(60, 10, None));
        session.resize(60, 10).expect("resize");
        assert!(session.holds_size(60, 10, None));
        assert!(!session.holds_size(60, 10, Some((12, 24))));
    }
}
