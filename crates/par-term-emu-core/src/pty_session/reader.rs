//! The PTY reader thread: reads the master, applies output to the
//! terminal under the write lock, answers device queries, and fans the raw
//! bytes out to coprocesses, the output callback, and observers.

use super::PtySession;
#[cfg(unix)]
use super::{send_sigwinch, still_our_child};
use crate::debug;
use crate::terminal::MAX_SYNC_UPDATE_AGE;
use parking_lot::{Condvar, Mutex};
use std::borrow::Cow;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
#[cfg(test)]
use std::thread;
use std::time::{Duration, Instant};

/// Whether a PTY read error means the pty is dead and the reader must
/// stop. On Unix, reading the master after the child's slave side is gone
/// yields EIO (always on Linux; macOS/BSD may return a zero-byte read or
/// EIO depending on pending-output state), so EIO is the same
/// terminal-dead condition as EOF, not a retryable error — retrying it
/// busy-spins the reader on a dead pty.
fn read_error_is_terminal(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    let eio = err.raw_os_error() == Some(libc::EIO);
    #[cfg(not(unix))]
    let eio = false;
    err.kind() == std::io::ErrorKind::BrokenPipe || eio
}

/// Drop every XTWINOPS reply (`CSI … t`) from a drained device-query
/// response stream, keeping all other bytes in order (QA-706). A CSI runs
/// from `ESC [` to the first ASCII-alphabetic byte; a CSI with no
/// alphabetic byte before the end of the stream is kept whole. Pure byte
/// logic: the reader calls it inside the write guard, before the staged
/// reply is written (ARC-027).
fn filter_xtwinops_replies(responses: &[u8]) -> Vec<u8> {
    let mut filtered = Vec::with_capacity(responses.len());
    let mut i = 0;
    while i < responses.len() {
        if responses[i] == 0x1B && i + 1 < responses.len() && responses[i + 1] == b'[' {
            // Collect until a final byte; drop if final is 't'
            let mut j = i + 2;
            let mut dropped = false;
            while j < responses.len() {
                let b = responses[j];
                if (b as char).is_ascii_alphabetic() {
                    // Alphabetic final byte for CSI
                    if b == b't' {
                        dropped = true;
                    }
                    j += 1;
                    break;
                }
                j += 1;
            }
            if !dropped {
                filtered.extend_from_slice(&responses[i..j]);
            }
            i = j;
        } else {
            filtered.push(responses[i]);
            i += 1;
        }
    }
    filtered
}

fn end_of_output(
    applied_output: &Mutex<super::AppliedHooks>,
    terminal: &parking_lot::RwLock<crate::terminal::Terminal>,
) {
    let size = terminal.read().size();
    super::notify_applied(applied_output, None, size);
}

/// Wake every [`UpdateWaiter`](super::UpdateWaiter). Under its mutex, or the
/// wake-up can fall between a waiter's check and its sleep and be lost.
fn wake_waiters(update_signal: &(Mutex<()>, Condvar)) {
    let _guard = update_signal.0.lock();
    update_signal.1.notify_all();
}

/// Shared exit path for a dead PTY (a zero-byte read or a terminal read
/// error): publish the exit, wake anyone blocked on the update signal,
/// then advance the generation. The notify must come first — `running` is
/// part of `wait_for_update`'s exit condition, so a blocked waiter must
/// not sit out its timeout after the child is gone. The bump after the
/// notify is what a generation-poll observer (a frontend sleep-polling
/// `update_generation()`) sees on its next poll: without it, a child that
/// dies without producing output never advances the counter and such a
/// poller never notices the death. Last, the exit callback: an embedder
/// that reaps on a schedule wakes for it.
fn reader_dead(
    running: &AtomicBool,
    update_signal: &(Mutex<()>, Condvar),
    update_generation: &AtomicU64,
    exit_callback: &Mutex<Option<super::ExitCallback>>,
    exit_seen_at: &AtomicU64,
    input_queue: Option<&super::io::InputWriterQueue>,
    current: parking_lot::MutexGuard<'_, ()>,
) {
    // Before the flag: a reaper that sees the flag down must also see the
    // stamp, or it reads the moment as "the output ended long ago".
    exit_seen_at.store(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
        Ordering::SeqCst,
    );
    running.store(false, Ordering::SeqCst);
    // Linux does not fail a tty write that was blocked when the last slave
    // closed, so a sender waiting for queue space would wait for ever.
    if let Some(queue) = input_queue {
        queue.abort();
    }
    wake_waiters(update_signal);
    let old_gen = update_generation.fetch_add(1, Ordering::SeqCst);
    debug::log_generation_change(old_gen, old_gen + 1, "reader EOF");
    drop(current);
    // The lock is released before the callback runs: it is embedder code.
    let callback = exit_callback.lock().clone();
    if let Some(callback) = callback {
        super::isolate("exit callback", || callback());
    }
}

/// What one application of output to the terminal starts from.
#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    /// Bytes read from the PTY.
    Chunk(&'a [u8]),
    /// The release timer fired.
    Overdue,
    /// The output ended.
    End,
    /// Bytes an [`OutputInjector`] puts into the output.
    Inject(&'static [u8]),
}

/// Everything that applying output touches, shared by the reader and its
/// release thread.
pub(super) struct Applier {
    terminal: Arc<parking_lot::RwLock<crate::terminal::Terminal>>,
    update_generation: Arc<AtomicU64>,
    update_signal: Arc<(Mutex<()>, Condvar)>,
    reply_xtwinops: Arc<AtomicBool>,
    geometry: Arc<super::GeometryMirror>,
    output_callback: Arc<Mutex<Option<super::OutputCallback>>>,
    output_damage_callback: Arc<Mutex<Option<super::OutputDamageCallback>>>,
    output_listeners: Arc<Mutex<super::OutputListeners>>,
    applied_output: Arc<Mutex<super::AppliedHooks>>,
    strip_images: Arc<AtomicBool>,
    input_queue: Option<Arc<super::io::InputWriterQueue>>,
    pub(super) gate: Arc<super::ReaderGate>,
    #[cfg(unix)]
    child_pid: Option<u32>,
    #[cfg(unix)]
    reaped: Arc<Mutex<Option<i32>>>,
    #[cfg(all(test, unix))]
    signals_sent: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    panic_on_output: Option<&'static str>,
}

/// Adds bytes to a session's output as if the child had printed them, with
/// nothing written to the child and no output activity stamped. From
/// [`PtySession::output_injector`].
pub struct OutputInjector {
    applier: Arc<Applier>,
    /// Without a reader thread no later output can end an open sequence.
    reading: bool,
}

impl OutputInjector {
    /// Apply `bytes` (whole sequences) to the terminal and hand them to the
    /// output callbacks, in order with the child's output. While that output
    /// ends inside a sequence, a character or a synchronized update, they
    /// wait for the first later chunk that does not. Only the last bytes
    /// given while waiting are kept.
    ///
    /// Blocks while output is being delivered, so call it without any lock
    /// an output callback takes.
    pub fn inject(&self, bytes: &'static [u8]) {
        if !self.reading {
            self.applier.gate.delivery.lock().ended = true;
        }
        self.applier.apply(Input::Inject(bytes));
    }
}

impl PtySession {
    /// While graphics are off ([`crate::terminal::Terminal::set_graphics_enabled`]), give the
    /// output callbacks and listeners the output without its inline image
    /// data. Off by default; a multiplexer forwarding to its viewers turns
    /// it on. The terminal and the applied-output hooks get every byte.
    pub fn set_strip_undisplayed_images(&self, strip: bool) {
        self.strip_images.store(strip, Ordering::SeqCst);
    }

    /// A handle for [`OutputInjector::inject`] that borrows nothing from the
    /// session.
    pub fn output_injector(&self) -> OutputInjector {
        OutputInjector {
            applier: Arc::new(self.applier(Arc::clone(&self.reader_gate), None)),
            reading: self.reader_thread.is_some(),
        }
    }

    pub(super) fn applier(&self, gate: Arc<super::ReaderGate>, child_pid: Option<u32>) -> Applier {
        // Only the unix SIGWINCH pulse on alt-screen entry signals the child.
        #[cfg(not(unix))]
        let _ = child_pid;
        Applier {
            terminal: Arc::clone(&self.terminal),
            update_generation: Arc::clone(&self.update_generation),
            update_signal: Arc::clone(&self.update_signal),
            reply_xtwinops: Arc::clone(&self.reply_xtwinops),
            geometry: Arc::clone(&self.geometry),
            output_callback: Arc::clone(&self.output_callback),
            output_damage_callback: Arc::clone(&self.output_damage_callback),
            output_listeners: Arc::clone(&self.output_listeners),
            applied_output: Arc::clone(&self.applied_output_callback),
            strip_images: Arc::clone(&self.strip_images),
            input_queue: self.input_queue.clone(),
            gate,
            #[cfg(unix)]
            child_pid,
            #[cfg(unix)]
            reaped: Arc::clone(&self.reaped),
            #[cfg(all(test, unix))]
            signals_sent: Arc::clone(&self.signals_sent),
            #[cfg(test)]
            panic_on_output: self.panic_on_output,
        }
    }
}

impl Applier {
    /// Start the damage chain at the screen as it is. The terminal lock is
    /// given up before `delivery` is taken: an injection holds `delivery`
    /// while it takes the terminal.
    pub(super) fn anchor_damage(&self) {
        let generation = self.terminal.read().damage_generation();
        self.gate.delivery.lock().damage_gen = generation;
    }

    fn arm(self: &Arc<Self>, deadline: Instant) {
        let applier = Arc::clone(self);
        self.gate.sync_timer.arm(deadline, move || {
            applier.apply(Input::Overdue);
        });
    }

    /// Before the first read: the parser must not take this child's output
    /// for the rest of the last child's sequence. On the reader thread,
    /// because `spawn()` must not wait for the terminal lock.
    fn end_inherited_input(&self) {
        // As in `apply`: what is sent here keeps its place among the output.
        let mut delivery = self.gate.delivery.lock();
        let current = self.gate.busy.lock();
        let (shown, batch, ending, damage_gen, rows) = {
            let mut term = self.terminal.write();
            if self.gate.retired.load(Ordering::SeqCst) {
                return;
            }
            term.set_forward_withheld(false);
            // Copies of this terminal hold the same unfinished input and are
            // told to end it too. Looked at before it is cleared; an open
            // sequence may also sit in the output an update holds.
            let held = !term.synchronized_update_buffer().is_empty();
            let mut ending = Vec::new();
            if held || !term.unfinished_sequence().is_empty() {
                // CAN ends a sequence, and ST a Kitty string, which CAN does
                // not reach.
                ending.extend_from_slice(b"\x18\x1b\\");
            }
            if term.synchronized_updates() {
                ending.extend_from_slice(b"\x1b[?2026l");
            }
            // Held output is parsed here: as in `apply`, a panic must not
            // end this thread.
            let ended = super::isolate("terminal parser", || term.end_unfinished_input());
            self.geometry.publish(&term);
            if !ending.is_empty() {
                // A replay holds the unfinished input too.
                term.record_output(&ending);
                super::notify_applied(&self.applied_output, Some(&ending), term.size());
            }
            let (shown, batch) = ended.unwrap_or_default();
            (
                shown,
                batch,
                ending,
                term.damage_generation(),
                term.size().1,
            )
        };
        drop(current);
        if shown {
            self.update_generation.fetch_add(1, Ordering::SeqCst);
            wake_waiters(&self.update_signal);
        }
        if !ending.is_empty() && !self.gate.retired.load(Ordering::SeqCst) {
            // Now, not with the next output: the new program may print none.
            let ranges = if damage_gen == delivery.damage_gen {
                Vec::new()
            } else {
                vec![(0, rows.saturating_sub(1) as u32)]
            };
            delivery.damage_gen = damage_gen;
            let stamp_gen = self.update_generation.load(Ordering::SeqCst);
            self.send_output(&ending, damage_gen, stamp_gen, &ranges);
        }
        batch.deliver();
    }

    /// Hand `bytes` to the output callback and listeners. The damage-aware
    /// callback, when set, takes the plain one's place.
    fn send_output(&self, bytes: &[u8], damage_gen: u64, stamp_gen: u64, ranges: &[(u32, u32)]) {
        let damage_callback = self.output_damage_callback.lock().clone();
        if let Some(ref callback) = damage_callback {
            super::isolate("output callback", || {
                callback(bytes, damage_gen, stamp_gen, ranges)
            });
        } else {
            let callback_guard = self.output_callback.lock();
            if let Some(ref callback) = *callback_guard {
                super::isolate("output callback", || callback(bytes));
            }
        }
        if !bytes.is_empty() {
            super::notify_listeners(&self.output_listeners, bytes);
        }
    }

    /// Apply `input`, then do everything that follows a change of the
    /// screen. `false` once this reader is retired.
    pub(super) fn apply(self: &Arc<Self>, input: Input<'_>) -> bool {
        let mut delivery = self.gate.delivery.lock();
        let current = self.gate.busy.lock();
        // Retiring stops a stale reader, not the session's own injections.
        let retired =
            || !matches!(input, Input::Inject(_)) && self.gate.retired.load(Ordering::SeqCst);
        if retired() {
            return false;
        }
        if matches!(input, Input::End) {
            delivery.ended = true;
        }
        let mut forward: Cow<'_, [u8]>;
        // Process the bytes through the terminal.
        //
        // ARC-001: use `process_deferred` instead of `process` so
        // observer callbacks (which may re-enter Python under the
        // GIL, or otherwise block) are NOT invoked while the write
        // guard below is held — that would stall every concurrent
        // reader of this terminal (streaming clients, Python
        // queries), nullifying the Mutex->RwLock migration
        // (ARC-009). The returned batch is delivered after the
        // write guard is dropped.
        // Pending device-query replies, staged inside the
        // write guard below and queued after it is dropped.
        let mut response_bytes: Vec<u8> = Vec::new();
        // Assigned inside the write guard below; the output
        // callback dispatch after it reads the pair.
        let (stamp_gen, damage_gen, damage_ranges): (u64, u64, Vec<(u32, u32)>);
        // Set when `forward` holds image data the callbacks are not given.
        let mut stripped: Option<Vec<u8>> = None;
        let mut injected_batch = None;
        let dispatch_batch = {
            let mut term = self.terminal.write();
            // The cleanup stops waiting for a reader that
            // is stuck here behind someone's read guard.
            if retired() {
                return false;
            }
            let held_since = term.held_update_since();
            let release = match input {
                Input::Chunk(_) | Input::Inject(_) => false,
                Input::Overdue => match held_since {
                    Some(since) if since.elapsed() > MAX_SYNC_UPDATE_AGE => true,
                    _ => return true,
                },
                Input::End
                    if held_since.is_some()
                        || delivery.marker_owed
                        || delivery.injection_owed.is_some() =>
                {
                    true
                }
                Input::End => return true,
            };
            let chunk = match input {
                Input::Chunk(chunk) => chunk,
                Input::Overdue | Input::End => &[],
                Input::Inject(bytes) => {
                    delivery.injection_owed = Some(bytes);
                    &[]
                }
            };
            let was_alt_screen = term.is_alt_screen_active();
            // A panic must not end this thread: the pane
            // would stay "running" and lose all later output.
            // The guard stays outside, so the bookkeeping
            // below still runs.
            let processed = super::isolate("terminal parser", || {
                #[cfg(test)]
                if let Some(marker) = self.panic_on_output {
                    if String::from_utf8_lossy(chunk).contains(marker) {
                        panic!("injected parser panic");
                    }
                }
                if release {
                    term.release_update_deferred()
                } else if matches!(input, Input::Inject(_)) {
                    Default::default()
                } else {
                    term.process_deferred(chunk)
                }
            });
            let parser_panicked = processed.is_none();
            let batch = processed.unwrap_or_default();
            // Copies of this terminal (viewers, client
            // panes) hold the same bytes and see no timer:
            // forward what ends their update too. Also when
            // this chunk found it over age.
            let held_until = term.held_update_since();
            forward = Cow::Borrowed(chunk);
            delivery.marker_owed |= held_since.is_some_and(|since| {
                held_until != Some(since) && (release || since.elapsed() > MAX_SYNC_UPDATE_AGE)
            });
            if delivery.marker_owed {
                // Never into an image or title half sent: the marker
                // would become part of it. Never into any sequence while
                // the program is still writing. It then goes with the first
                // chunk that ends between sequences.
                let open = term.unfinished_sequence();
                // Nor into a character: the copy would print U+FFFD.
                let whole = term.unfinished_character().is_empty();
                let fits = if release {
                    matches!(input, Input::End)
                        || (whole
                            && !matches!(
                                open.as_slice(),
                                [0x1b, b']' | b'P' | b'_' | b'^' | b'X', ..]
                            ))
                } else {
                    // With an update open, neither says where its bytes end.
                    held_until.is_none() && whole && open.is_empty()
                };
                if fits {
                    let marker = term.update_release_bytes();
                    // A replay sees no timer either.
                    term.record_output(&marker);
                    forward.to_mut().extend(marker);
                    delivery.marker_owed = false;
                }
            }
            if let Some(bytes) = delivery.injection_owed {
                let whole = term.held_update_since().is_none()
                    && term.unfinished_character().is_empty()
                    && term.unfinished_sequence().is_empty();
                if whole || delivery.ended {
                    let mut bytes = Cow::Borrowed(bytes);
                    // An update holding nothing yet would hold these.
                    if term.synchronized_updates() {
                        bytes = Cow::Owned([b"\x1b[?2026l", &*bytes, b"\x1b[?2026h"].concat());
                    }
                    if !whole {
                        // CAN ends what the child left open and never will,
                        // and ST a Kitty string, which CAN does not reach.
                        bytes = Cow::Owned([b"\x18\x1b\\", &*bytes].concat());
                    }
                    injected_batch =
                        super::isolate("terminal parser", || term.process_deferred(&bytes));
                    forward.to_mut().extend_from_slice(&bytes);
                    delivery.injection_owed = None;
                }
            }
            // The chunk that began the hold armed the reader's own release.
            if let Some(since) = held_until.filter(|_| !matches!(input, Input::Inject(_))) {
                self.arm(since + MAX_SYNC_UPDATE_AGE + Duration::from_millis(1));
            }
            // Process trigger scans on dirty rows
            super::isolate("trigger scan", || {
                crate::terminal::TriggerEngine::process_trigger_scans(&mut term)
            });
            let is_alt_screen = term.is_alt_screen_active();

            // Check for device query responses and stage them for
            // writing back to the PTY after the write guard drops.
            // This enables nested TUI applications (vim, htop, etc.) to work correctly
            if !matches!(input, Input::Inject(_)) && term.has_pending_responses() {
                let mut responses = term.drain_responses();

                // Optional: filter out XTWINOPS (CSI t) replies to avoid shells
                // echoing them visibly when ECHOCTL is enabled. Controlled by env
                // PAR_TERM_REPLY_XTWINOPS (default: 1). Set to 0 to suppress.
                // (Cached from env var at PtySession initialization)
                if !self.reply_xtwinops.load(Ordering::Relaxed) {
                    responses = filter_xtwinops_replies(&responses);
                }

                if !responses.is_empty() {
                    response_bytes = responses;
                }
            }

            // Send resize pulse (SIGWINCH) when entering alternate screen
            // This helps applications like tmux recalculate their layout correctly
            // (iTerm2 does this, which is why tmux works correctly there)
            if !was_alt_screen && is_alt_screen {
                debug::log(
                    debug::DebugLevel::Trace,
                    "ALT_SCREEN",
                    "Entered alternate screen - sending SIGWINCH resize pulse",
                );
                // Best-effort pulse: skipped when the reap
                // record is contended or says reaped, so a
                // released PID is never signalled (SEC-125).
                // try_lock keeps the terminal-then-record
                // lock order deadlock-free.
                #[cfg(unix)]
                if let (Some(pid), Some(record)) = (self.child_pid, self.reaped.try_lock()) {
                    if record.is_none() && still_our_child(pid, std::process::id()) {
                        #[cfg(test)]
                        self.signals_sent.fetch_add(1, Ordering::SeqCst);
                        // Current dimensions, not stale captured values
                        let (current_cols, current_rows) = term.size();
                        if let Err(err) = send_sigwinch(
                            pid,
                            "ALT_SCREEN",
                            &format!("alt-screen entry {current_cols}x{current_rows}"),
                        ) {
                            log::warn!("par-term-emu: alt-screen SIGWINCH pulse failed: {err}");
                        }
                    }
                }
            }

            // Second generation bump, now that the grid reflects
            // this read's bytes (still inside the write guard, so any
            // reader observing this new value either cannot yet take
            // the terminal lock — and falls back to its cell cache —
            // or takes it after the guard drops and sees the applied
            // content). This guarantees the counter always moves PAST
            // any value a renderer could have stamped with stale
            // content during the pre-processing window above, so the
            // next frame regenerates and catches up instead of
            // freezing. Skipped only if processing panics — in which
            // case the pre-processing bump above already preserved the
            // issue #60 liveness guarantee.
            let applied_gen = self.update_generation.fetch_add(1, Ordering::SeqCst);
            // Fence with the post-apply bump: a seed exported
            // during the early bump must still accept this chunk.
            stamp_gen = applied_gen + 1;
            debug::log_generation_change(applied_gen, stamp_gen, "content applied");
            // Still inside the write guard: refresh the
            // wait-free geometry mirror so `size()` and
            // `cursor_position()` track processed output
            // without ever taking this lock (ENH-023).
            self.geometry.publish(&term);
            super::notify_applied(&self.applied_output, Some(&forward), term.size());

            // Damage for this chunk (card 01a19ca4),
            // computed while the write guard still covers
            // the state it describes, so the ranges can
            // never race a concurrent mutator. Computed
            // unconditionally: O(rows) per read, and a
            // callback installed between here and the
            // dispatch below still receives a consistent
            // (generation, ranges) pair for its first
            // chunk.
            damage_gen = term.damage_generation();
            damage_ranges = if parser_panicked {
                // Rows may have changed without being marked.
                vec![(0, term.size().1.saturating_sub(1) as u32)]
            } else if damage_gen != delivery.damage_gen {
                let mut ranges = Vec::new();
                // The grid-level iterator (the Terminal
                // forwarder is ffi-gated): maximal inclusive
                // runs of rows damaged since the previous
                // chunk's generation, ascending.
                term.active_grid().for_each_damage_range_since(
                    delivery.damage_gen,
                    |start, end| {
                        ranges.push((start, end));
                    },
                );
                ranges
            } else {
                Vec::new()
            };
            if !forward.is_empty() {
                delivery.damage_gen = damage_gen;
            }
            // Under the guard: the graphics mode is the one these bytes met,
            // and a screen seed sees what is withheld from them.
            if self.strip_images.load(Ordering::SeqCst) {
                let strip = !term.graphics_enabled();
                if let Cow::Owned(kept) =
                    delivery
                        .images
                        .feed(&forward, strip, term.max_osc_data_length())
                {
                    stripped = Some(kept);
                }
                term.set_forward_withheld(delivery.images.withholds());
            }

            batch
        }; // write guard (`term`) dropped here
           // The callbacks below are embedder code and may call
           // back into the session.
        drop(current);

        // Applied content is now visible to read locks.
        // Wake wait_for_update callers here — after the
        // guard drop — so a woken reader takes the terminal
        // lock without contending with this thread.
        wake_waiters(&self.update_signal);

        // Device-query replies go to the input writer thread:
        // this thread is the only reader of the output, so it
        // must never wait for the child to read. Queued before
        // dispatch_batch.deliver() below so replies (which
        // nested TUI apps like vim/htop block on) stay prompt.
        if !response_bytes.is_empty() {
            debug::log_device_query("pending", &response_bytes);
            if let Some(queue) = &self.input_queue {
                queue.push_reply(response_bytes);
            }
        }

        // Call output callback if set (for streaming, logging,
        // etc.). Fires after the bytes are applied to the
        // terminal above, so a callback that reads terminal
        // state (e.g. the mux daemon composing a reattach
        // seed for a client it forwards these bytes to)
        // observes state that already includes them — the
        // forwarded output can never race ahead of the
        // seed. The PTY's bytes, plus what closes a
        // synchronized update released here. The damage-aware
        // callback, when set, takes the chunk's slot instead
        // of the plain one, with the (generation, ranges)
        // pair computed under the write guard above.
        if retired() {
            return false;
        }
        if !forward.is_empty() || matches!(input, Input::Chunk(_)) {
            let sent = stripped.as_deref().unwrap_or(&forward);
            self.send_output(sent, damage_gen, stamp_gen, &damage_ranges);
        }

        // ARC-001: deliver observer callbacks now that the write
        // guard is released, so slow/re-entrant observers don't
        // block concurrent readers of this terminal.
        dispatch_batch.deliver();
        if let Some(batch) = injected_batch {
            batch.deliver();
        }
        true
    }
}

impl PtySession {
    /// Start the reader thread that processes PTY output
    pub(super) fn start_reader_thread(
        &mut self,
        mut reader: Box<dyn Read + Send>,
        child_pid: Option<u32>,
    ) -> std::io::Result<()> {
        let terminal = Arc::clone(&self.terminal);
        let running = Arc::clone(&self.running);
        let update_generation = Arc::clone(&self.update_generation);
        let last_output_at = Arc::clone(&self.last_output_at);
        let update_signal = Arc::clone(&self.update_signal);
        let exit_callback = Arc::clone(&self.exit_callback);
        let exit_seen_at = Arc::clone(&self.exit_seen_at);
        let applied_output = Arc::clone(&self.applied_output_callback);
        let coprocess_manager = Arc::clone(&self.coprocess_manager);
        let input_queue = self.input_queue.clone();
        let gate = Arc::new(super::ReaderGate::default());
        self.reader_gate = Arc::clone(&gate);
        #[cfg(test)]
        let first_read_delay = self.first_read_delay;

        let applier = Arc::new(self.applier(Arc::clone(&gate), child_pid));

        let handle = super::spawn_worker("pty-reader", move || {
            let mut buffer = [0u8; 16384];
            applier.end_inherited_input();
            // The damage chain anchor (card 01a19ca4): every chunk's ranges
            // are computed since the previous chunk's generation, so a
            // consumer sees exactly the rows each chunk changed. Reader
            // start is the only discontinuity — the first chunk's ranges
            // may over-cover (harmless: over-coverage redraws extra rows,
            // under-coverage would leave stale ones).
            applier.anchor_damage();
            #[cfg(test)]
            if let Some(delay) = first_read_delay {
                thread::sleep(delay);
            }

            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => {
                        // EOF - process has exited
                        if gate.retired.load(Ordering::SeqCst) {
                            break;
                        }
                        // Not under the gate: it is embedder code.
                        if !applier.apply(Input::End) {
                            break;
                        }
                        applier.gate.sync_timer.close();
                        end_of_output(&applied_output, &terminal);
                        let current = gate.busy.lock();
                        if gate.retired.load(Ordering::SeqCst) {
                            break;
                        }
                        reader_dead(
                            &running,
                            &update_signal,
                            &update_generation,
                            &exit_callback,
                            &exit_seen_at,
                            input_queue.as_deref(),
                            current,
                        );
                        break;
                    }
                    Ok(n) => {
                        debug::log_pty_read(n);
                        let current = gate.busy.lock();
                        if gate.retired.load(Ordering::SeqCst) {
                            break;
                        }
                        // The last-activity stamp: one relaxed store per read,
                        // the clock the par-mux roster's staleness signal
                        // reads. Same granularity as the generation bump.
                        last_output_at.store(
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64,
                            Ordering::Relaxed,
                        );

                        // Bump generation counter IMMEDIATELY on successful read,
                        // before any processing. This guarantees the counter always
                        // advances when PTY data arrives, even if processing encounters
                        // a panic or unexpected code path (e.g., Windows ConPTY after
                        // Ctrl+C where subsequent sequences may cause issues) — issue #60.
                        //
                        // This pre-processing bump alone is NOT sufficient: it advances
                        // the counter BEFORE the grid is written below, so a concurrent
                        // renderer that acquires the terminal lock in the window between
                        // here and the `terminal.write()` below reads the not-yet-updated
                        // grid but stamps its cell cache with this already-advanced
                        // generation. If this is the last read of a burst, the counter
                        // never advances again and that stale content is served until the
                        // next PTY read — the "some regions don't update" freeze in TUI
                        // apps (joe, vim) that repaint via partial line edits. A second
                        // bump after the grid write (see end of the write-guard block)
                        // closes that window.
                        let old_gen = update_generation.fetch_add(1, Ordering::SeqCst);
                        debug::log_generation_change(old_gen, old_gen + 1, "PTY read");

                        // Feed terminal output to coprocesses
                        {
                            let mut mgr = coprocess_manager.lock();
                            super::isolate("coprocess feed", || mgr.feed_output(&buffer[..n]));
                        }
                        drop(current);

                        if !applier.apply(Input::Chunk(&buffer[..n])) {
                            break;
                        }
                    }
                    Err(e) => {
                        // Log error but continue (could be temporary)
                        crate::debug_error!("PTY", "PTY read error: {}", e);
                        // BrokenPipe, and on Unix EIO (the pty's form of
                        // EOF once the child's slave side is gone — see
                        // `read_error_is_terminal`), mean the pty is dead:
                        // exit like EOF rather than spinning on retries.
                        if read_error_is_terminal(&e) {
                            if gate.retired.load(Ordering::SeqCst) {
                                break;
                            }
                            if !applier.apply(Input::End) {
                                break;
                            }
                            applier.gate.sync_timer.close();
                            end_of_output(&applied_output, &terminal);
                            let current = gate.busy.lock();
                            if gate.retired.load(Ordering::SeqCst) {
                                break;
                            }
                            reader_dead(
                                &running,
                                &update_signal,
                                &update_generation,
                                &exit_callback,
                                &exit_seen_at,
                                input_queue.as_deref(),
                                current,
                            );
                            break;
                        }
                    }
                }
            }
        })?;

        self.reader_thread = Some(handle);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_time::TEST_DEADLINE;
    use std::sync::atomic::AtomicUsize;

    /// XTWINOPS replies (`CSI … t`) drop; every other reply and the bytes
    /// between them pass through in order.
    #[test]
    fn xtwinops_filter_drops_only_csi_t_replies() {
        assert_eq!(filter_xtwinops_replies(b""), b"");
        assert_eq!(filter_xtwinops_replies(b"\x1b[8;24;80t"), b"");
        assert_eq!(
            filter_xtwinops_replies(b"\x1b[?1;2c\x1b[4;600;800t\x1b[0n"),
            b"\x1b[?1;2c\x1b[0n"
        );
        assert_eq!(
            filter_xtwinops_replies(b"a\x1b[3tb\x1b]11;rgb:0/0/0\x07"),
            b"ab\x1b]11;rgb:0/0/0\x07"
        );
        assert_eq!(filter_xtwinops_replies(b"\x1b[12;5R"), b"\x1b[12;5R");
    }

    /// The scan's edge cases, pinned as they behave: a CSI cut off before
    /// any alphabetic byte is kept whole, a lone trailing ESC passes, and
    /// a non-alphabetic final (`~`) does not end the CSI, so the scan runs
    /// on to the next alphabetic byte and a following `t` drops both.
    #[test]
    fn xtwinops_filter_edge_cases_keep_their_current_shape() {
        assert_eq!(filter_xtwinops_replies(b"\x1b[8;24"), b"\x1b[8;24");
        assert_eq!(filter_xtwinops_replies(b"x\x1b"), b"x\x1b");
        assert_eq!(filter_xtwinops_replies(b"\x1b["), b"\x1b[");
        assert_eq!(filter_xtwinops_replies(b"\x1b[2~\x1b[1t"), b"");
        assert_eq!(
            filter_xtwinops_replies(b"\x1b[2~\x1b[0n"),
            b"\x1b[2~\x1b[0n"
        );
    }

    /// A terminal error must include BrokenPipe (the pre-existing fatal
    /// kind) and, on Unix, EIO — the pty's form of EOF after the child's
    /// slave side is gone (Linux always; macOS/BSD when no output is
    /// pending). Retryable errors (WouldBlock, Interrupted, UnexpectedEof)
    /// must not be classified as fatal, so ordinary transient failures
    /// keep the existing retry behavior.
    #[test]
    fn read_error_classifier_treats_broken_pipe_and_eio_as_terminal() {
        assert!(read_error_is_terminal(&std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "broken pipe"
        )));
        #[cfg(unix)]
        assert!(read_error_is_terminal(&std::io::Error::from_raw_os_error(
            libc::EIO
        )));
        for kind in [
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::Interrupted,
            std::io::ErrorKind::UnexpectedEof,
        ] {
            let err = std::io::Error::new(kind, "transient");
            assert!(
                !read_error_is_terminal(&err),
                "{kind:?} must stay retryable"
            );
        }
    }

    #[test]
    fn replay_fence_does_not_cover_a_read_waiting_to_apply() {
        struct GatedRead(Option<std::sync::mpsc::Receiver<()>>);
        impl Read for GatedRead {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some(gate) = self.0.take() else {
                    return Ok(0);
                };
                gate.recv_timeout(TEST_DEADLINE).expect("release read");
                buf[..4].copy_from_slice(b"BACK");
                Ok(4)
            }
        }
        let mut session = PtySession::new(80, 24, 0);
        let (start, gate) = std::sync::mpsc::channel();
        let (report, chunks) = std::sync::mpsc::channel();
        session.set_output_callback_with_damage(Arc::new(move |bytes, _, stamp, _| {
            report
                .send((bytes.to_vec(), stamp))
                .expect("test receives callback");
        }));
        let manager = Arc::clone(&session.coprocess_manager);
        // The reader stops after its early generation bump but before it
        // requests the terminal write lock. A seed can still take a read lock.
        let block_apply = manager.lock();
        session
            .start_reader_thread(Box::new(GatedRead(Some(gate))), None)
            .expect("the reader starts");
        let before = session.update_generation();
        start.send(()).unwrap();
        let deadline = std::time::Instant::now() + TEST_DEADLINE;
        while session.update_generation() == before {
            assert!(
                std::time::Instant::now() < deadline,
                "PTY read did not start"
            );
            thread::yield_now();
        }
        let terminal = session.terminal();
        let (seed, fence) = {
            let term = terminal.read();
            (term.content(), session.update_generation())
        };
        drop(block_apply);
        let (bytes, stamp) = chunks.recv_timeout(TEST_DEADLINE).unwrap();
        assert_eq!(bytes, b"BACK");
        assert!(!seed.contains("BACK"));
        assert!(terminal.read().content().contains("BACK"));
        assert!(
            stamp > fence,
            "seed missed BACK but its fence {fence} suppresses chunk {stamp}"
        );
    }

    /// BINDINGS-04: a reader left over from a previous child neither writes
    /// to the screen nor marks the new child as exited.
    #[cfg(unix)]
    #[test]
    fn a_detached_reader_does_not_touch_the_next_child() {
        /// One chunk once released, then EOF. Reports when it is dropped.
        struct Stale {
            gate: Option<std::sync::mpsc::Receiver<()>>,
            gone: std::sync::mpsc::Sender<()>,
        }
        impl Read for Stale {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let Some(gate) = self.gate.take() else {
                    return Ok(0);
                };
                gate.recv_timeout(TEST_DEADLINE).expect("release read");
                buf[..3].copy_from_slice(b"OLD");
                Ok(3)
            }
        }
        impl Drop for Stale {
            fn drop(&mut self) {
                let _ = self.gone.send(());
            }
        }
        let mut session = PtySession::new(80, 24, 100);
        let (release, gate) = std::sync::mpsc::channel();
        let (gone, finished) = std::sync::mpsc::channel();
        let stale = Stale {
            gate: Some(gate),
            gone,
        };
        session
            .start_reader_thread(Box::new(stale), None)
            .expect("the reader starts");
        // The blocked reader is detached after the bounded join.
        session.spawn("/bin/cat", &[]).expect("spawn");
        release.send(()).expect("release");
        finished
            .recv_timeout(TEST_DEADLINE)
            .expect("the old reader ends");
        assert!(session.is_running(), "the new child was marked as exited");
        assert!(
            !session.content().contains("OLD"),
            "old output reached the new screen"
        );
    }

    /// BINDINGS-04: an embedder callback that does not return must not hang
    /// the respawn that retires its reader.
    #[cfg(unix)]
    #[test]
    fn a_blocked_applied_output_callback_does_not_hang_a_respawn() {
        // In a chunk, under the terminal lock, and at the end of output.
        for at_end in [false, true] {
            let mut session = PtySession::new(80, 24, 100);
            let (entered, inside) = std::sync::mpsc::channel();
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let blocked = Mutex::new(blocked);
            let gave_up = Arc::new(AtomicBool::new(false));
            let timed_out = Arc::clone(&gave_up);
            session.set_applied_output_callback(Arc::new(move |data, _| {
                if data.is_none() == at_end {
                    let _ = entered.send(());
                    if blocked.lock().recv_timeout(TEST_DEADLINE)
                        == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    {
                        timed_out.store(true, Ordering::SeqCst);
                    }
                }
            }));
            session
                .start_reader_thread(Box::new(std::io::Cursor::new(b"x")), None)
                .expect("the reader starts");
            inside
                .recv_timeout(TEST_DEADLINE)
                .expect("the callback runs");
            session.spawn("/bin/cat", &[]).expect("spawn");
            assert!(
                !gave_up.load(Ordering::SeqCst),
                "spawn waited for the callback to return (at_end={at_end})"
            );
            drop(release);
        }
    }

    /// BINDINGS-12: a waiter that has checked the generation and not yet
    /// slept still gets the reader's wake-up.
    #[test]
    fn the_reader_wakes_a_waiter_that_is_about_to_sleep() {
        let signal = Arc::new((Mutex::new(()), Condvar::new()));
        let generation = Arc::new(AtomicU64::new(0));
        // Where a waiter stands between its check and its wait.
        let mut waiting = signal.0.lock();
        let reader = thread::spawn({
            let (signal, generation) = (Arc::clone(&signal), Arc::clone(&generation));
            move || {
                reader_dead(
                    &AtomicBool::new(true),
                    &signal,
                    &generation,
                    &Mutex::new(None),
                    &AtomicU64::new(0),
                    None,
                    Mutex::new(()).lock(),
                )
            }
        });
        // The bump follows the notify, so this ends early only if the notify
        // did not need the waiter's mutex.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while generation.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        let timed_out = signal.1.wait_for(&mut waiting, TEST_DEADLINE).timed_out();
        drop(waiting);
        reader.join().expect("join");
        assert!(!timed_out, "the wake-up was lost");
    }

    /// A fake source that always fails with the given error, so the
    /// terminal-error path can be exercised without a real dead pty.
    struct FailingReader {
        err: std::io::Error,
        reads: Arc<AtomicUsize>,
    }

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Err(match self.err.raw_os_error() {
                Some(code) => std::io::Error::from_raw_os_error(code),
                None => std::io::Error::new(self.err.kind(), "injected"),
            })
        }
    }

    /// Regression test: the reader must treat a terminal read error as the
    /// dead-pty condition — store `running = false` and stop looping, so a
    /// dead pty cannot busy-spin the reader thread. Injected EIO on Unix
    /// (what a real dead pty read returns on Linux); BrokenPipe elsewhere,
    /// the one fatal kind the loop already recognized. Before the fix, EIO
    /// fell through to the retry path and the loop spun on the failing
    /// source forever.
    #[test]
    fn injected_terminal_read_error_stops_the_reader_without_spinning() {
        let mut session = PtySession::new(80, 24, 100);
        // Start from the live state a spawned session would have, so the
        // flip to false below is observable.
        session.running.store(true, Ordering::SeqCst);
        let reads = Arc::new(AtomicUsize::new(0));
        let injected = {
            #[cfg(unix)]
            {
                std::io::Error::from_raw_os_error(libc::EIO)
            }
            #[cfg(not(unix))]
            {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "injected")
            }
        };
        let reader = FailingReader {
            err: injected,
            reads: Arc::clone(&reads),
        };
        let gen_before = session.update_generation();

        session
            .start_reader_thread(Box::new(reader), None)
            .expect("the reader starts");

        // The reader must exit promptly: running flips and the read count
        // stops growing (a spinning loop would keep incrementing `reads`).
        let deadline = std::time::Instant::now() + TEST_DEADLINE;
        while session.is_running() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            !session.is_running(),
            "a terminal read error must flip running to false"
        );

        // Let any concurrent final read land, then confirm the loop has
        // stopped consuming its source.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let settled = reads.load(Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(
            reads.load(Ordering::SeqCst),
            settled,
            "the reader must not spin on a dead pty"
        );
        assert!(
            session.update_generation() > gen_before,
            "the dead-pty exit must advance the generation"
        );
        let _ = session.reader_thread.take().unwrap().join();
    }

    /// Regression test: a child that exits without producing any output
    /// must be observable by a generation-poll consumer within one poll —
    /// the reader's EOF arm advances `update_generation` after the notify,
    /// so a poller that wakes (or sleep-polls) sees the counter move even
    /// though no bytes were ever read. Before the fix, a quiet death left
    /// the counter frozen.
    #[cfg(unix)]
    #[test]
    fn quiet_child_death_advances_the_generation() {
        let mut session = PtySession::new(80, 24, 100);
        // Read before spawning: the child can exit and the reader bump
        // the counter before spawn() returns, and a later read would
        // already include the bump this test waits for.
        let since = session.update_generation();
        assert!(session.spawn("/usr/bin/true", &[]).is_ok());

        // A generation-poll observer: bounded-window poll for the flip.
        let deadline = std::time::Instant::now() + TEST_DEADLINE;
        let observed = loop {
            let gen = session.update_generation();
            if gen > since || std::time::Instant::now() >= deadline {
                break gen;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(
            observed > since,
            "a quiet child death must advance the generation within the window"
        );
        assert!(
            !session.is_running(),
            "the child is gone; running must be false"
        );
        let _ = session.wait();
    }
}
