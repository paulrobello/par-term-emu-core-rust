//! Row streaming between the pane and its viewers: the drain thread that
//! applies `%output` and layout changes to the mirror and forwards them,
//! and the `send-keys -H` input path back to the pane.

use super::control::{block_number, closing_flag, InputConn, MuxLines, INPUT_SEND_TIMEOUT};
use super::mirror::{
    adopt_redialed, apply_polled_row, apply_resize_seed, apply_user_title, cwd_changed_message,
    follow_active_workspace, publish_process_state, query_viewer_status, record_cwd, redial,
    reseed_after_respawn, Follow, MirrorLink, PaneMetrics, RedialError, Sink, RESOLVE_WINDOW,
};
use super::MUX_REPLY_TIMEOUT;
use crate::cell_borders::CellBorderFeatures;
use crate::streaming::inline_image_frame_struct;
use crate::streaming::protocol::{terminal_event_to_server_message, ServerMessage};
use crate::streaming::server::StreamingServer;
use crate::streaming::session::OutputChunk;
use crate::streaming::session::RESIZE_UNIT;
use crate::streaming::watcher_common::{next_backoff, BACKOFF_INITIAL, BACKOFF_STABLE};
use crate::terminal::TerminalEvent;
use crate::tmux_control::{TmuxControlParser, TmuxNotification};
use parking_lot::{Mutex, MutexGuard};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes of input per `send-keys -H` command. Hex triples the size on the
/// wire, so a 256 KiB paste becomes many bounded lines instead of one.
const INPUT_CHUNK: usize = 1024;

/// The size a tmux layout string gives `pane`, as (cols, rows).
///
/// A leaf is `WxH,X,Y,ID`; a container is `WxH,X,Y` followed by `{` or `[`.
/// Splitting on the brackets leaves runs of comma-separated fields in which
/// every leaf is four fields and a container header (three fields) sits last.
fn pane_size_in_layout(layout: &str, pane: u32) -> Option<(usize, usize)> {
    let body = layout
        .split_once(',')
        .map_or(layout, |(_checksum, rest)| rest);
    body.split(['{', '}', '[', ']'])
        .flat_map(|run| {
            let fields: Vec<&str> = run.split(',').filter(|f| !f.is_empty()).collect();
            fields
                .chunks(4)
                .filter_map(|leaf| match leaf {
                    [size, _x, _y, id] => {
                        let (w, h) = size.split_once('x')?;
                        Some((id.parse::<u32>().ok()?, w.parse().ok()?, h.parse().ok()?))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .find(|(id, _, _)| *id == pane)
        .map(|(_, w, h)| (w, h))
}

/// One `send-keys -H` command line carrying `chunk` for `pane`.
///
/// Encodes into one pre-sized buffer — this runs per input byte on the
/// paste path, and a per-byte `format!` allocated one String each
/// (ENH-031). Output must stay byte-identical to the daemon's
/// `send-keys -H` grammar.
fn send_keys_line(pane: u32, chunk: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut line = String::with_capacity(24 + 3 * chunk.len());
    use std::fmt::Write as _;
    let _ = write!(line, "send-keys -t %{pane} -H");
    for &b in chunk {
        line.push(' ');
        line.push(HEX[(b >> 4) as usize] as char);
        line.push(HEX[(b & 0x0f) as usize] as char);
    }
    line
}

/// The pre-ENH-031 per-byte `format!` encoder, kept as the equivalence
/// reference for `send_keys_line`.
#[cfg(test)]
fn send_keys_line_reference(pane: u32, chunk: &[u8]) -> String {
    let mut line = format!("send-keys -t %{pane} -H");
    for byte in chunk {
        line.push_str(&format!(" {byte:02x}"));
    }
    line
}

/// One pane's input connection, opened by the first input. Its lock is held
/// for a whole write or flush, so that no other writer's input gets into it.
pub(super) type InputEntry = Arc<Mutex<Option<InputConn>>>;

/// The input connections of a factory, one for each pane, shared by its
/// sessions: the daemon reads two connections to one pane side by side.
pub(super) type InputConns = Arc<Mutex<HashMap<u32, InputEntry>>>;

/// Drop the connections no writer holds and nothing waits for. One with an
/// unanswered line stays, so that later input goes behind it.
pub(super) fn drop_idle_inputs(conns: &InputConns) {
    let mut unused = Vec::new();
    conns.lock().retain(|_, entry| {
        // Only a clone made under the map lock can raise the count.
        let spent = Arc::strong_count(entry) == 1
            && entry.try_lock().is_some_and(|slot| {
                slot.as_ref()
                    .is_none_or(|conn| conn.is_broken() || conn.is_idle())
            });
        if spent {
            unused.push(Arc::clone(entry));
        }
        !spent
    });
    // Closing writes to the daemon: not under the map lock.
    drop(unused);
}

/// A `Write` that turns bytes into `send-keys -t %N -H <hex>` commands on the
/// pane's input connection. Hex bypasses the command grammar's quoting
/// entirely. The pane is read at write time so a `workspace-active` mirror's
/// input follows its retarget; one write() call stays on one pane even across
/// a mid-paste switch.
///
/// A send to a program that does not read blocks the daemon's side of its
/// connection, which must not delay another pane: a send still waiting at the
/// switch is given up. The connection is kept until it is answered, so that a
/// pane shown again gets later input behind what was already sent.
pub(super) struct SendKeysWriter {
    pub(super) link: Arc<MirrorLink>,
    pub(super) socket: PathBuf,
    pub(super) conns: InputConns,
    /// The entry written last, which `flush` waits on.
    pub(super) held: Option<(u32, InputEntry)>,
}

impl Drop for SendKeysWriter {
    fn drop(&mut self) {
        self.held = None;
        drop_idle_inputs(&self.conns);
    }
}

/// Wait for `entry` as long as `abandoned` says no.
fn lock_input<'a>(
    entry: &'a InputEntry,
    abandoned: &impl Fn() -> bool,
) -> Option<MutexGuard<'a, Option<InputConn>>> {
    loop {
        if let Some(slot) = entry.try_lock_for(INPUT_SEND_TIMEOUT) {
            return Some(slot);
        }
        if abandoned() {
            return None;
        }
    }
}

/// Whether `sent` ends inside a bracketed paste.
fn paste_is_open(sent: &[u8]) -> bool {
    let last = |marker: &[u8]| sent.windows(marker.len()).rposition(|w| w == marker);
    last(b"\x1b[200~") > last(PASTE_END)
}

const PASTE_END: &[u8] = b"\x1b[201~";

impl Write for SendKeysWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let link = &self.link;
        let pane = link.pane();
        let gone = || link.refuses_input() || link.pane() != pane;
        if gone() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let entry = Arc::clone(self.conns.lock().entry(pane).or_default());
        self.held = Some((pane, Arc::clone(&entry)));
        drop_idle_inputs(&self.conns);
        let mut slot = lock_input(&entry, &gone).ok_or(io::ErrorKind::BrokenPipe)?;
        if gone() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if slot
            .as_ref()
            .is_some_and(|conn| conn.is_broken() || conn.daemon != link.daemon)
        {
            *slot = None;
        }
        let conn = match &mut *slot {
            Some(conn) => conn,
            empty => {
                let conn = InputConn::open(&self.socket)?;
                if conn.daemon != link.daemon {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                empty.insert(conn)
            }
        };
        let line_for = |bytes: &[u8]| {
            let mut line = send_keys_line(pane, bytes);
            line.push('\n');
            line
        };
        for (index, chunk) in buf.chunks(INPUT_CHUNK).enumerate() {
            if let Err(err) = conn.send(line_for(chunk).as_bytes(), gone) {
                // A program left inside a paste takes what is typed later for
                // pasted text. The marker goes behind what was sent.
                if !conn.is_broken() && paste_is_open(&buf[..index * INPUT_CHUNK]) {
                    let _ = conn.queue(line_for(PASTE_END).as_bytes(), || true);
                }
                if conn.is_broken() {
                    *slot = None;
                }
                return Err(err);
            }
        }
        Ok(buf.len())
    }

    /// Wait until the daemon has answered every line sent, giving up as
    /// `write` does: an upload's path goes out behind this.
    fn flush(&mut self) -> io::Result<()> {
        let Some((pane, entry)) = &self.held else {
            return Ok(());
        };
        let link = &self.link;
        let gone = || link.refuses_input() || link.pane() != *pane;
        if let Some(conn) = lock_input(entry, &gone)
            .as_ref()
            .and_then(|slot| slot.as_ref())
        {
            conn.wait_answered(gone);
        }
        Ok(())
    }
}

// Bound lookahead when the socket reader has not delivered the adjacent
// damage line. The daemon writes the pair at once, so it is short: a chunk
// that changes no row has no damage line, and a cursor move must not wait for
// one (STREAMSTATE-09). A missed pair costs the client a full scan.
const DAMAGE_PAIR_WINDOW: Duration = Duration::from_millis(5);

/// Read the daemon connection in order: apply the pane's `%output` to the
/// mirror and forward it to viewers, re-fit on `%layout-change`, and mark the
/// link dead when the pane or the connection goes away.
///
/// The server is held weakly: this thread's own lifetime is tied to the
/// mirror link the factory owns, and the factory is owned by the server —
/// a strong capture here would close the loop that kept the server (and
/// every session's state) alive after the last real owner dropped.
pub(super) fn spawn_drain(
    link: Arc<MirrorLink>,
    reader: MuxLines,
    session_id: String,
    socket: PathBuf,
    server: Option<std::sync::Weak<StreamingServer>>,
    cell_border_reports: bool,
) {
    let mut drain = Drain {
        link,
        reader,
        session_id,
        socket,
        server,
        parser: TmuxControlParser::new(true),
        reply_scan: ReplyScan::default(),
        cell_border_reports,
        reported_borders: None,
        next_status: Instant::now(),
        reseed: Reseed::default(),
        hold: Hold::default(),
        pane_closed: false,
        follow_due: false,
        query_due: false,
        backoff: BACKOFF_INITIAL,
        connected_at: Instant::now(),
        // Reused scratch for the Output guard's live pane-id comparison so
        // the per-notification check allocates nothing (QA-004).
        pane_guard_buf: String::new(),
    };
    let terminal = Arc::downgrade(&drain.link.terminal);
    std::thread::spawn(move || {
        drain.run();
        drain.finish();
        return_freed_memory(&terminal);
    });
}

/// How long a finished drain waits for the session to let go of the
/// mirror's terminal before it trims anyway.
const TERMINAL_RELEASE_WAIT: Duration = Duration::from_secs(2);

/// Hand a closed mirror's memory back to the system (ST-001). The mirror's
/// terminal (scrollback and screen, tens of MB on a busy pane) is freed
/// piecemeal into glibc's arenas, which keep the pages until asked: without
/// this, every viewer that connects and leaves ratchets the process RSS up
/// by a terminal's worth. The terminal is shared with the session state, so
/// the trim waits, bounded, until both owners are gone. Returns whether the
/// terminal was gone when it trimmed.
fn return_freed_memory(
    terminal: &std::sync::Weak<parking_lot::RwLock<crate::terminal::Terminal>>,
) -> bool {
    let deadline = Instant::now() + TERMINAL_RELEASE_WAIT;
    while terminal.strong_count() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    crate::mux::allocator::trim_memory();
    terminal.strong_count() == 0
}

/// A resize is over once no layout line has followed it for this long.
const RESEED_QUIET: Duration = Duration::from_millis(100);
/// A drag that never pauses is still re-seeded this often.
const RESEED_MAX_DELAY: Duration = Duration::from_millis(500);

/// The screen re-seed a resize owes the mirror. The daemon resizes and then
/// reports it, and pane output is not ordered against that, so the mirror may
/// have applied a chunk on the other side of the resize than the pane did. A
/// height shrink and a rewrap both give another screen then.
#[derive(Default)]
struct Reseed {
    /// The first and latest resize no request covers yet.
    due: Option<(Instant, Instant)>,
    /// When to give up on the request that is out.
    give_up: Option<Instant>,
    /// The pane whose replay may be applied; a retarget or respawn clears it.
    wanted: Option<u32>,
    /// `due` does not wait for a resize burst to end.
    at_once: bool,
}

impl Reseed {
    fn resized(&mut self, now: Instant) {
        let first = self.due.map_or(now, |(first, _)| first);
        self.due = Some((first, now));
    }

    /// Another pane or terminal is mirrored now, seeded over a connection of
    /// its own. The daemon owes that connection the unfinished sequence the
    /// seed does not show, so a second replay is due on this one. `stamped`:
    /// the daemon stamps replays; one that does not cannot be asked safely.
    fn replaced(&mut self, now: Instant, stamped: bool) {
        self.due = stamped.then_some((now, now));
        self.at_once = stamped;
        self.wanted = None;
    }

    /// When the drain has to look again. One request is out at a time.
    fn wake_at(&self) -> Option<Instant> {
        self.give_up.or_else(|| {
            self.due.map(|(first, last)| {
                if self.at_once {
                    first
                } else {
                    (last + RESEED_QUIET).min(first + RESEED_MAX_DELAY)
                }
            })
        })
    }

    /// The pane shows its main screen again and the mirror lacks what was on
    /// it: ask at once. A request already out keeps its reply.
    fn screen_shown(&mut self, now: Instant) {
        self.due = Some((now, now));
        self.at_once = true;
    }

    /// A replay arrived: `true` when it is to be applied. One that a later
    /// resize or its own deadline overtook still is: the daemon now sends what
    /// it does not show ahead of the next chunk, so dropping it would feed
    /// those bytes twice. The next replay corrects the size.
    fn answered(&mut self, pane: u32) -> bool {
        self.give_up = None;
        self.wanted == Some(pane)
    }

    /// An `%error` reply. It may be another command's, and then the replay
    /// still arrives and is applied.
    fn failed(&mut self) {
        self.give_up = None;
    }
}

/// How long pane output waits for the size a layout change asked for.
const RESIZE_HOLD: Duration = Duration::from_secs(1);
/// Lines held at most, so a lost reply cannot hold output without bound.
const RESIZE_HOLD_LINES: usize = 512;

/// Pane output behind a layout change, kept until the pane's size is known:
/// a program's redraw beats the reply, and belongs to the new size.
#[derive(Default)]
struct Hold {
    until: Option<Instant>,
    lines: Vec<String>,
    /// A screen replay answered meanwhile: it shows the pane at its new
    /// size, so it is applied behind the resize.
    seed: Option<(Vec<String>, String)>,
}

impl Hold {
    /// Full or timed out. What is held goes out before anything later.
    fn is_over(&self) -> bool {
        self.until
            .is_some_and(|until| self.lines.len() >= RESIZE_HOLD_LINES || Instant::now() >= until)
    }

    /// Keep `line` when it is `pane`'s output or damage and a size is awaited.
    fn keeps(&mut self, pane: u32, line: String) -> Option<String> {
        if self.until.is_none() {
            return Some(line);
        }
        let of_pane = ["%output %", "%pane-damage %"].iter().any(|kind| {
            line.strip_prefix(kind)
                .and_then(|rest| rest.split(' ').next())
                .and_then(|id| id.parse::<u32>().ok())
                == Some(pane)
        });
        if of_pane {
            self.lines.push(line);
            return None;
        }
        Some(line)
    }

    /// Put what was held back at the front of `queue`, in order.
    fn release(&mut self, queue: &mut VecDeque<String>) {
        self.until = None;
        for line in self.lines.drain(..).rev() {
            queue.push_front(line);
        }
    }
}

/// What one wait for daemon lines produced.
enum Pull {
    /// Every line the socket had delivered, in order.
    Batch(VecDeque<String>),
    /// The status-poll deadline passed with no line: poll again.
    Idle,
    /// The link was closed or the daemon connection ended.
    Stop,
}

/// The drain thread's state: the mirror link, the daemon connection, and
/// the per-connection parse state. [`Drain::run`] is a dispatcher; each
/// concern lives in its own method.
struct Drain {
    link: Arc<MirrorLink>,
    reader: MuxLines,
    session_id: String,
    socket: PathBuf,
    server: Option<std::sync::Weak<StreamingServer>>,
    parser: TmuxControlParser,
    reply_scan: ReplyScan,
    cell_border_reports: bool,
    reported_borders: Option<(u32, CellBorderFeatures)>,
    next_status: Instant,
    reseed: Reseed,
    hold: Hold,
    /// The daemon reported the pane gone, or said goodbye: the end of the
    /// stream is not a lost connection.
    pane_closed: bool,
    /// A notification says the active pane may have moved: a
    /// `workspace-active` mirror resolves again once the batch is handled, so
    /// a burst costs one connection.
    follow_due: bool,
    /// A layout changed while a `pane-info` query was unanswered.
    query_due: bool,
    /// The wait before the next reconnect, and when the connection in use
    /// was opened.
    backoff: Duration,
    connected_at: Instant,
    pane_guard_buf: String,
}

impl Drain {
    fn run(&mut self) {
        // What the daemon pushed during the handshake comes first.
        let mut backlog: VecDeque<String> = self.reader.pushed.take().unwrap_or_default().into();
        if !backlog.is_empty() {
            self.await_broadcaster();
        }
        loop {
            if self.link.closed.load(Ordering::Relaxed) {
                break;
            }
            // The reply scan's pane filter is a pass-level snapshot; the
            // notification arms read the link live so a retarget that
            // happens mid-batch takes effect for the remaining lines.
            // Reply-scan filter prefix, hoisted: the per-line comparison
            // must not allocate (QA-004).
            let pane_prefix = format!("%{} ", self.link.pane());
            let written = self.sync_cell_border_report().is_ok()
                && self.poll_status()
                && self.poll_reseed().is_ok();
            let pulled = if !backlog.is_empty() {
                Pull::Batch(std::mem::take(&mut backlog))
            } else if written {
                self.pull_batch()
            } else {
                self.pull_rest()
            };
            let mut queue = match pulled {
                Pull::Batch(queue) => queue,
                Pull::Idle => VecDeque::new(),
                Pull::Stop => match self.reconnect() {
                    Some(pushed) => {
                        backlog = pushed;
                        continue;
                    }
                    None => break,
                },
            };
            // No reply came: what was held goes out at the old size. Inside a
            // reply block the released lines would read as its body.
            if !self.reply_scan.open.is_some() && self.hold.is_over() {
                self.release_held(&mut queue);
            }
            while let Some(line) = queue.pop_front() {
                self.handle_line(&pane_prefix, line, &mut queue);
            }
            // Not `follow_or_end`: a failed resolution leaves the shown pane.
            if self.follow_due && self.link.alive.load(Ordering::Relaxed) {
                self.follow();
            }
            if !self.link.alive.load(Ordering::Relaxed) {
                break;
            }
        }
        // The stream ended with a size still awaited: the output is not lost.
        // A reply block left open never ends.
        self.reply_scan = ReplyScan::default();
        let mut held = VecDeque::new();
        self.release_held(&mut held);
        let pane_prefix = format!("%{} ", self.link.pane());
        while let Some(line) = held.pop_front() {
            self.handle_line(&pane_prefix, line, &mut held);
        }
    }

    /// Replace a connection that ended with no word about the pane, which is
    /// what an eviction looks like. Returns what the daemon pushed on the new
    /// one, or `None` when the stream is over.
    fn reconnect(&mut self) -> Option<VecDeque<String>> {
        if self.link.closed.load(Ordering::Relaxed) || !self.link.alive.load(Ordering::Relaxed) {
            return None;
        }
        self.await_broadcaster();
        self.link.writer.lock().take();
        crate::debug_error!(
            "STREAMING",
            "mux connection for pane %{} ended, reconnecting",
            self.link.pane()
        );
        // A connection that did not last is not replaced at once: each
        // reconnect costs the daemon a replay.
        let held = self.connected_at.elapsed();
        if held < BACKOFF_STABLE && !self.pause(self.backoff) {
            return None;
        }
        self.backoff = next_backoff(self.backoff, Some(held));
        let deadline = Instant::now() + MUX_REPLY_TIMEOUT;
        let resolve_by = Instant::now() + RESOLVE_WINDOW;
        let mut wait = BACKOFF_INITIAL;
        let redialed = loop {
            match redial(&self.link, &self.socket, deadline, MUX_REPLY_TIMEOUT) {
                Ok(redialed) => break redialed,
                Err(RedialError::Replaced) => return None,
                // Another kill can land between the commands that resolve the
                // active pane: ask again.
                Err(RedialError::PaneGone(err))
                    if self.link.follows_active
                        && err.kind() == io::ErrorKind::Other
                        && Instant::now() < resolve_by => {}
                Err(RedialError::PaneGone(err)) => {
                    crate::debug_error!("STREAMING", "reconnect found no pane: {err}");
                    self.end();
                    return None;
                }
                Err(RedialError::Unreachable(err)) if Instant::now() >= deadline => {
                    crate::debug_error!("STREAMING", "reconnect failed: {err}");
                    return None;
                }
                Err(RedialError::Unreachable(_)) => {}
            }
            if !self.pause(wait) {
                return None;
            }
            wait = next_backoff(wait, None);
        };
        // What belonged to the old connection.
        self.parser = TmuxControlParser::new(true);
        self.reply_scan = ReplyScan::default();
        self.hold = Hold::default();
        self.reseed = Reseed::default();
        self.reported_borders = None;
        self.query_due = false;
        self.next_status = Instant::now();
        let (reader, open) = adopt_redialed(&self.link, &self.session_id, &self.server, redialed);
        self.reader = reader;
        self.connected_at = Instant::now();
        open.then(|| self.reader.pushed.take().unwrap_or_default().into())
    }

    /// Sleep for `wait`; `false` as soon as the link is closed.
    fn pause(&self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            if self.link.closed.load(Ordering::Relaxed) {
                return false;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(Duration::from_millis(20)));
        }
    }

    /// Wait for `setup_session`: before it the server has no session to
    /// close or to announce a change to.
    fn await_broadcaster(&self) {
        let deadline = Instant::now() + MUX_REPLY_TIMEOUT;
        while matches!(*self.link.sink.lock(), Sink::Buffering(_))
            && !self.link.closed.load(Ordering::Relaxed)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reconcile on the existing drain tick, including idle panes. Only
    /// this thread writes reports, so a retarget and a viewer change cannot
    /// race each other into sending an old pane report after the new one.
    fn sync_cell_border_report(&mut self) -> io::Result<()> {
        if !self.cell_border_reports {
            return Ok(());
        }
        let pane = self.link.pane();
        let desired = self
            .link
            .session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|session| session.viewer_cell_border_features())
            .filter(|features| !features.is_empty())
            .map(|features| (pane, features));
        if desired == self.reported_borders {
            return Ok(());
        }
        let mut guard = self.link.writer.lock();
        let writer = guard.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        // Clear the old target first: if the new pane vanished before the
        // daemon handles the report, it must not retain the old one.
        if self.reported_borders.is_some_and(|(old, _)| old != pane) || desired.is_none() {
            writeln!(writer, "set-client-cell-borders -c")?;
            self.link.commands.wrote();
        }
        if let Some((pane, features)) = desired {
            writeln!(writer, "set-client-cell-borders -t %{pane} -f {features}")?;
            self.link.commands.wrote();
        }
        writer.flush()?;
        self.reported_borders = desired;
        Ok(())
    }

    /// Send the once-a-second `pane-info` poll when due. `false` when the
    /// daemon connection is gone.
    fn poll_status(&mut self) -> bool {
        if Instant::now() >= self.next_status {
            if query_viewer_status(&self.link).is_err() {
                return false;
            }
            self.next_status = Instant::now() + Duration::from_secs(1);
        }
        true
    }

    /// Ask for the pane's screen once a resize burst is over, or at once after
    /// a retarget or respawn. The request goes
    /// on the mirror's own connection, so its reply is ordered with `%output`
    /// and an unfinished sequence comes with the next chunk.
    fn poll_reseed(&mut self) -> io::Result<()> {
        let now = Instant::now();
        if self.reseed.wake_at().is_none_or(|at| now < at) {
            return Ok(());
        }
        if self.reseed.give_up.take().is_some() {
            crate::debug_error!("STREAMING", "no reply to the screen re-seed");
            return Ok(());
        }
        let pane = self.link.pane();
        let mut guard = self.link.writer.lock();
        let writer = guard.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        writeln!(writer, "refresh-client -t %{pane} -G{}", self.link.history)?;
        self.link.commands.wrote();
        writer.flush()?;
        self.reseed.due = None;
        self.reseed.at_once = false;
        self.reseed.give_up = Some(now + MUX_REPLY_TIMEOUT);
        self.reseed.wanted = Some(pane);
        Ok(())
    }

    /// Wait for the next line, then batch every line the socket already
    /// delivered (card 01a19ca4): the daemon writes a pane's `%output` and
    /// its `%pane-damage` as ONE fan-out write, so batching what has
    /// arrived keeps the pair adjacent for [`Drain::on_output`]. A missed
    /// pairing only costs the hint - output whose damage fields are absent
    /// decodes as "unknown, full scan" - never correctness.
    fn pull_batch(&mut self) -> Pull {
        let first = match self.reader.rx.recv_timeout(
            self.reseed
                .wake_at()
                .map_or(self.next_status, |at| at.min(self.next_status))
                .saturating_duration_since(Instant::now()),
        ) {
            Ok(Ok(line)) => line,
            Err(RecvTimeoutError::Timeout) => return Pull::Idle,
            _ => return Pull::Stop,
        };
        if self.link.closed.load(Ordering::Relaxed) {
            return Pull::Stop;
        }
        let mut queue: VecDeque<String> = VecDeque::new();
        queue.push_back(first);
        while let Ok(more) = self.reader.rx.try_recv() {
            match more {
                Ok(line) => queue.push_back(line),
                Err(_) => break,
            }
        }
        Pull::Batch(queue)
    }

    /// What is left to read on a connection that takes no more writes. The
    /// daemon's `%exit` can still be on its way.
    fn pull_rest(&mut self) -> Pull {
        let mut queue = VecDeque::new();
        while let Ok(Ok(line)) = self.reader.rx.recv_timeout(Duration::from_secs(1)) {
            queue.push_back(line);
            if queue.len() >= RESIZE_HOLD_LINES {
                break;
            }
        }
        if queue.is_empty() {
            Pull::Stop
        } else {
            Pull::Batch(queue)
        }
    }

    /// Run one line through the reply scan, then dispatch the notifications
    /// it parses into.
    fn handle_line(&mut self, pane_prefix: &str, line: String, queue: &mut VecDeque<String>) {
        let line = if self.reply_scan.open.is_some() {
            line
        } else if self.hold.is_over() {
            queue.push_front(line);
            self.release_held(queue);
            return;
        } else {
            match self.hold.keeps(self.link.pane(), line) {
                Some(line) => line,
                None => {
                    if self.hold.is_over() {
                        self.release_held(queue);
                    }
                    return;
                }
            }
        };
        let Some(line) = self.reply_scan.consume(
            &self.link,
            &self.server,
            &self.session_id,
            pane_prefix,
            line,
        ) else {
            // Ahead of the check below, which then awaits this query's size.
            if self.reply_scan.open.is_none() {
                self.send_due_query();
            }
            let size = self.reply_scan.size.take();
            let resized = size.is_some_and(|metrics| self.resize_mirror(metrics));
            // A new size is the one awaited. A reply that keeps the size is,
            // once no other query is out.
            let answered = resized
                || (size.is_some() && self.link.cwd_polls.lock().is_answered(self.link.pane()));
            if answered || self.reply_scan.failed {
                self.release_held(queue);
            }
            if std::mem::take(&mut self.reply_scan.failed) {
                self.reseed.failed();
            }
            if let Some(seed) = self.reply_scan.seed.take() {
                if self.hold.until.is_some() {
                    self.hold.seed = Some(seed);
                } else {
                    self.apply_seed(seed);
                }
            }
            return;
        };
        let mut framed = line.into_bytes();
        framed.push(b'\n');
        for notification in self.parser.parse(&framed) {
            self.on_notification(notification, queue);
        }
    }

    fn apply_seed(&mut self, (body, closing): (Vec<String>, String)) {
        if self.reseed.answered(self.link.pane()) {
            apply_resize_seed(&self.link, &body, &closing);
        }
    }

    /// Stop holding output: the replay first, whose stamp drops what it
    /// already shows of the held lines.
    fn release_held(&mut self, queue: &mut VecDeque<String>) {
        if let Some(seed) = self.hold.seed.take() {
            self.apply_seed(seed);
        }
        self.hold.release(queue);
    }

    fn on_notification(&mut self, notification: TmuxNotification, queue: &mut VecDeque<String>) {
        match notification {
            // The pane filter reads the link live, not the pass's
            // snapshot: a batch can carry `%workspaces-changed`
            // followed by more `%output`, and lines for the OLD
            // pane must not survive the retarget that happened
            // mid-batch.
            TmuxNotification::Output {
                pane_id: id,
                data,
                generation,
            } if id == live_pane_id(&self.link, &mut self.pane_guard_buf) => {
                self.on_output(&id, &data, generation, queue);
            }
            TmuxNotification::LayoutChange {
                window_id,
                window_layout,
                ..
            } if window_id == self.link.window() => {
                // All that `join-pane` sends.
                self.follow_due = self.link.follows_active;
                self.on_layout_change(&window_layout);
            }
            TmuxNotification::ClientAttached { .. } | TmuxNotification::ClientLeft { .. } => {
                self.next_status = Instant::now();
            }
            // A desktop switch-workspace (or any roster move)
            // re-resolves the followed pane; pinned (`pane-N`)
            // mirrors never enter this arm. Re-resolution is
            // idempotent — a rename or add resolves to the same
            // pane and applies nothing.
            TmuxNotification::WorkspacesChanged if self.link.follows_active => {
                self.follow();
            }
            TmuxNotification::WindowClose { window_id } if window_id == self.link.window() => {
                self.follow_or_end();
            }
            // The active pane also moves inside a workspace.
            TmuxNotification::SessionWindowChanged { .. }
            | TmuxNotification::WindowPaneChanged { .. }
            | TmuxNotification::ClientSessionChanged { .. }
            | TmuxNotification::SessionsChanged
            | TmuxNotification::WindowAdd { .. }
            | TmuxNotification::WindowClose { .. }
                if self.link.follows_active =>
            {
                self.follow_due = true;
            }
            // Held-pane process lifecycle: the daemon names the
            // pane (and the status when it read one) as the
            // process exits under remain-on-exit; the pane, its
            // window and this mirror stream all stay open. The
            // pane filter reads the link live, so a retarget that
            // happened mid-batch drops the old pane's exit.
            TmuxNotification::PaneExited { pane_id, exit_code }
                if pane_id == format!("%{}", self.link.pane()) =>
            {
                publish_process_state(&self.link, &pane_id, true, exit_code);
            }
            TmuxNotification::PaneTitleChanged { pane_id, title }
                if pane_id == format!("%{}", self.link.pane()) =>
            {
                apply_user_title(&self.link, title, &self.socket, MUX_REPLY_TIMEOUT);
            }
            // respawn-pane: same pane id, fresh terminal. The
            // re-seed clears the frozen screen AND the exited
            // state on this same stream, no reconnect.
            TmuxNotification::PaneRespawned { pane_id }
                if pane_id == format!("%{}", self.link.pane()) =>
            {
                reseed_after_respawn(
                    &self.link,
                    &self.session_id,
                    &self.socket,
                    MUX_REPLY_TIMEOUT,
                    &self.server,
                );
                self.replaced();
            }
            TmuxNotification::Exit { .. } => self.end(),
            _ => {}
        }
    }

    /// Move a `workspace-active` mirror to the active pane.
    fn follow(&mut self) -> Follow {
        self.follow_due = false;
        let moved = follow_active_workspace(
            &self.link,
            &self.session_id,
            &self.socket,
            MUX_REPLY_TIMEOUT,
            &self.server,
        );
        if matches!(moved, Follow::Moved) {
            self.replaced();
        }
        moved
    }

    /// The shown pane left its window, or a line from before a retarget says
    /// so. A `workspace-active` mirror ends only when there is no pane to
    /// show; any other mirror ends.
    fn follow_or_end(&mut self) {
        if !self.link.follows_active || matches!(self.follow(), Follow::Lost) {
            self.end();
        }
    }

    fn end(&mut self) {
        self.pane_closed = true;
        self.link.alive.store(false, Ordering::Relaxed);
    }

    fn replaced(&mut self) {
        // The daemon sends this connection the output of the pane it declared
        // only, and the pane was read on another connection. Declared ahead of
        // the replay below, which then covers what came in between. A failed
        // write ends the drain at its next poll.
        let _ = query_viewer_status(&self.link);
        // A resize written for the pane left behind was refused. Claimed
        // ahead of the replay, which then has the size.
        self.link.claim_viewer_size();
        let stamped = self.link.output_fence.lock().is_some();
        self.reseed.replaced(Instant::now(), stamped);
    }

    /// Apply one `%output` to the mirror terminal and forward it, with its
    /// adjacent `%pane-damage` when the daemon sent one.
    ///
    /// The replay fence (card 01a20beb) is checked FIRST: a chunk stamped
    /// at or before the seed reply's export generation is already on the
    /// replayed screen — the daemon's fan-out can dispatch it after the
    /// reply — so neither apply nor forward it. Unstamped chunks
    /// (pre-fence daemon) feed as always.
    ///
    /// The damage line is the VERY next line (one fan-out write). Peek at
    /// the queue's front: this pane's `%pane-damage` is parsed through the
    /// same parser and consumed here; anything else stays for the next
    /// iteration. An unpaired damage notification is dropped by the
    /// dispatcher's `_` arm - its `%output` already applied, and absent
    /// fields just mean scan.
    fn on_output(
        &mut self,
        id: &str,
        data: &[u8],
        generation: Option<u64>,
        queue: &mut VecDeque<String>,
    ) {
        if self.link.replay_covers(generation) {
            return;
        }
        let rx = &self.reader.rx;
        let damage = take_adjacent_damage(&mut self.parser, queue, id, |timeout| {
            rx.recv_timeout(timeout)
        });
        // Taken before the terminal is locked.
        let session = self
            .link
            .session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade);
        let (dispatch_batch, events, chunk, images, left_alt) = {
            let mut term = self.link.terminal.write();
            let was_alt = term.is_alt_screen_active();
            // What viewers have, of a badge that shows the user's title.
            let labelled_badge = self
                .link
                .label
                .lock()
                .is_some()
                .then(|| term.evaluate_badge());
            // The program's output acts on its own title, not the user's.
            if let Some(user) = self.link.label.lock().as_ref() {
                term.set_title(user.program.clone());
            }
            let batch = term.process_deferred(data);
            term.drain_responses();
            // The chunk is cut and counted under the same lock that
            // applied it, so a viewer's snapshot read under the lock sees
            // an exact offset into the stream (ST-022). The send itself
            // stays outside: a full channel parks it.
            let chunk = chunk_for(&self.link, data, damage);
            // The events the batch raised drain under the same
            // lock: a GraphicsAdded fetches its pixels here,
            // once, never per subscriber.
            let images = match &session {
                Some(session) if session.take_hidden_images(&term) => {
                    session.graphics_replay(&term, usize::MAX)
                }
                _ => Vec::new(),
            };
            let left_alt = was_alt && !term.is_alt_screen_active();
            let mut events = term.poll_events();
            // A user title stays: the program's own is put back under the
            // same lock, and not announced.
            if let Some(user) = self.link.label.lock().as_mut() {
                user.program = term.title().to_string();
                term.set_title(user.label.clone());
                events.retain(|event| !matches!(event, TerminalEvent::TitleChanged(_)));
                // Evaluated with the program's title in place: say it again
                // with the label back.
                if let Some(before) = labelled_badge {
                    events.retain(|event| !matches!(event, TerminalEvent::BadgeChanged(_)));
                    let badge = term.evaluate_badge();
                    if badge != before {
                        events.push(TerminalEvent::BadgeChanged(badge));
                    }
                }
            }
            (batch, events, chunk, images, left_alt)
        };
        dispatch_batch.deliver();
        send_chunk(&self.link, chunk);
        for image in images.into_iter().rev() {
            send_chunk(&self.link, OutputChunk::event(ServerMessage::from(image)));
        }
        forward_pane_events(&self.link, &self.server, &self.session_id, events);
        // A daemon that stamps no replay cannot be asked safely.
        if left_alt
            && self.link.seeded_on_alt.load(Ordering::Relaxed)
            && self.link.output_fence.lock().is_some()
        {
            self.reseed.screen_shown(Instant::now());
        }
    }

    /// Ask for the pane's size after a layout change, or mark the link dead
    /// when the layout no longer holds the pane. The layout's rectangle is
    /// not the pane's grid: borders and zoom change that without moving it
    /// (STREAMSTATE-01). The reply is ordered with `%output`.
    fn on_layout_change(&mut self, window_layout: &str) {
        if pane_size_in_layout(window_layout, self.link.pane()).is_none() {
            // The window's new layout no longer holds the
            // pane: it was killed, reaped or moved away.
            self.follow_or_end();
            return;
        }
        // One query at a time: a burst of layouts would leave one each. The
        // reply to the one out asks for the last layout.
        if !self.link.cwd_polls.lock().is_answered(self.link.pane()) {
            // The poll stays due: a reply that never counts does not stop it.
            self.query_due = true;
        } else if query_viewer_status(&self.link).is_ok() {
            self.next_status = Instant::now() + Duration::from_secs(1);
        } else {
            return;
        }
        self.hold.until = Some(Instant::now() + RESIZE_HOLD);
    }

    /// Send the query a layout change is owed, once none is unanswered.
    fn send_due_query(&mut self) {
        if self.query_due && self.link.cwd_polls.lock().is_answered(self.link.pane()) {
            // A failed write ends the drain at its next poll.
            self.query_due = query_viewer_status(&self.link).is_err();
        }
    }

    /// Re-fit the mirror to the grid and cell size the daemon reports for its
    /// pane; `true` when the grid changed.
    fn resize_mirror(&mut self, ((cols, rows), cell): PaneMetrics) -> bool {
        // Observer delivery waits for the guard to drop
        // (ARC-001).
        let mut events = Vec::new();
        let dispatch_batch = {
            let mut term = self.link.terminal.write();
            if term.cell_dimensions() != cell {
                term.set_cell_dimensions(cell.0, cell.1);
                // Images since the change took the old number of rows.
                if self.link.output_fence.lock().is_some() {
                    self.reseed.resized(Instant::now());
                }
            }
            (term.size() != (cols, rows)).then(|| {
                // The alternate screen hides the main screen's images, so
                // there any image the mirror has seen counts.
                let images = term.graphics_count() > 0
                    || (term.is_alt_screen_active() && !self.link.graphics_panes.lock().is_empty());
                if images && term.size().0 != cols {
                    self.link.reflowed_images.store(true, Ordering::Relaxed);
                }
                // Counted under the lock, for a joiner's cut.
                self.link
                    .output_applied
                    .fetch_add(RESIZE_UNIT, Ordering::Release);
                let batch = term.resize_deferred(cols, rows);
                // A badge can show the size.
                events = term.poll_events();
                batch
            })
        };
        let resized = dispatch_batch.is_some();
        if let Some(batch) = dispatch_batch {
            batch.deliver();
            // A daemon that stamps no replay cannot be re-seeded safely.
            if self.link.output_fence.lock().is_some() {
                self.reseed.resized(Instant::now());
            }
            // Queued behind the output, so viewers see both in the order
            // the mirror applied them.
            send_chunk(&self.link, OutputChunk::resize(cols as u16, rows as u16));
        }
        forward_pane_events(&self.link, &self.server, &self.session_id, events);
        resized
    }

    /// End of the pane's byte stream: flush a held partial sequence so a
    /// glyph severed at the final chunk edge surfaces as the replacement
    /// char instead of vanishing with the link (card 01a1b3c3). The tail
    /// goes out lossy DIRECTLY — a re-feed through `forward` would
    /// re-stash an incomplete lead sequence and the tail would never
    /// reach the viewer. Then mark the link dead and close the session.
    fn finish(self) {
        let link = &self.link;
        let text = link.decoder.lock().take_tail();
        if !text.is_empty() {
            link.output_applied
                .fetch_add(text.len() as u64, Ordering::Release);
            send_chunk(link, OutputChunk::plain(text));
        }
        // Pairs with the load in `MirrorLink::refuses_input`.
        link.alive.store(false, Ordering::Release);
        link.writer.lock().take();
        if !link.closed.load(Ordering::Relaxed) {
            if let Some(server) = self.server.as_ref().and_then(std::sync::Weak::upgrade) {
                let reason = if self.pane_closed {
                    "mux pane closed"
                } else {
                    "mux connection lost"
                };
                server.close_session(&self.session_id, reason.to_string());
            }
        }
    }
}

/// Upgrade the weakly held server, `None` when the factory runs without one
/// or the server is already gone.
fn upgrade_server(
    server: &Option<std::sync::Weak<StreamingServer>>,
) -> Option<Arc<StreamingServer>> {
    server.as_ref().and_then(std::sync::Weak::upgrade)
}

/// Tracks the daemon's `%begin` .. `%end`/`%error` reply blocks across the
/// drain loop's lines.
#[derive(Default)]
struct ReplyScan {
    /// The command number of the open reply block.
    open: Option<u32>,
    body: Vec<String>,
    /// A finished screen replay and its closing line; no other reply carries
    /// `gen=`.
    seed: Option<(Vec<String>, String)>,
    /// An `%error` reply just ended.
    failed: bool,
    /// The pane metrics of the last row read in the open reply.
    row_size: Option<PaneMetrics>,
    /// The pane metrics a finished `pane-info` reply reported.
    size: Option<PaneMetrics>,
}

impl ReplyScan {
    /// Feed one line through the reply-block scan. Returns the line back
    /// when it is outside a reply block (a notification to parse), `None`
    /// when the scan consumed it.
    ///
    /// Reply blocks (input and resize acks) carry nothing to mirror, but an
    /// %error-terminated one means the daemon rejected a command this mirror
    /// sent (bad send-keys payload, unknown pane): without the log the
    /// rejection is invisible on both sides of the socket — no PTY_WRITE, no
    /// log — and looks identical to input lost inside the streamer.
    fn consume(
        &mut self,
        link: &MirrorLink,
        server: &Option<std::sync::Weak<StreamingServer>>,
        session_id: &str,
        pane_prefix: &str,
        line: String,
    ) -> Option<String> {
        let Some(open) = self.open else {
            let Some(number) = block_number(&line, "%begin") else {
                return Some(line);
            };
            self.open = Some(number);
            self.body.clear();
            self.row_size = None;
            return None;
        };
        if block_number(&line, "%end") == Some(open) {
            self.open = None;
            link.commands.ended();
            if closing_flag(&line, "gen").is_some() {
                self.seed = Some((std::mem::take(&mut self.body), line));
            } else if self.body.len() == 1 {
                self.size = self.row_size.take();
            }
        } else if block_number(&line, "%error") == Some(open) {
            self.open = None;
            link.commands.ended();
            self.failed = true;
            crate::debug_error!(
                "STREAMING",
                "mux daemon {} rejected a command for pane %{}: {}",
                link.daemon_stamp,
                link.pane(),
                self.body.join(" | ")
            );
        } else {
            let row = apply_polled_row(link, &line, pane_prefix);
            self.row_size = row.size;
            if let Some(update) = row.cwd {
                if let Some(server) = upgrade_server(server) {
                    server.send_to_session(session_id, cwd_changed_message(&update));
                }
            }
            self.body.push(line);
        }
        None
    }
}

/// Forward the events one `%output` batch raised on the pane's terminal,
/// queued behind that output.
fn forward_pane_events(
    link: &MirrorLink,
    server: &Option<std::sync::Weak<StreamingServer>>,
    session_id: &str,
    events: Vec<TerminalEvent>,
) {
    for event in events {
        match event {
            // A bare BEL in the pane rings THIS pane's mirror only: the
            // drain thread owns one session_id per pane, so the frame
            // reaches exactly the clients subscribed to it (per-client
            // EventType filters apply in ws_session's should_send).
            TerminalEvent::BellRang(_)
            | TerminalEvent::TitleChanged(_)
            | TerminalEvent::BadgeChanged(_)
            | TerminalEvent::PointerShapeChanged(_)
            | TerminalEvent::ModeChanged(..) => {
                if let Some(msg) = terminal_event_to_server_message(event) {
                    send_chunk(link, OutputChunk::event(msg));
                }
            }
            // Mirror terminals never set `accept_osc7`, so they do not raise
            // this: a mirror's directory comes only from pane-info rows, up to
            // one poll after the `cd`. Were it raised, this would forward it
            // with the SEC-128 locality verdict and keep the link's copy.
            TerminalEvent::CwdChanged(cwd) => {
                record_cwd(link, cwd.new_cwd.clone(), cwd.hostname.clone());
                if let Some(server) = upgrade_server(server) {
                    if let Some(msg) =
                        terminal_event_to_server_message(TerminalEvent::CwdChanged(cwd))
                    {
                        server.send_to_session(session_id, msg);
                    }
                }
            }
            TerminalEvent::GraphicsAdded { image_id, row } => {
                forward_graphics_added(link, image_id, row);
            }
            // Mirror terminals raise no directory of their own: see above.
            TerminalEvent::EnvironmentChanged { ref key, .. } if key == "cwd" => {}
            TerminalEvent::UserVarChanged { .. }
            | TerminalEvent::HyperlinkAdded { .. }
            | TerminalEvent::ProgressBarChanged { .. }
            | TerminalEvent::ScreenCleared { .. }
            | TerminalEvent::ShellIntegrationEvent { .. }
            | TerminalEvent::ZoneOpened { .. }
            | TerminalEvent::ZoneClosed { .. }
            | TerminalEvent::ZoneScrolledOut { .. }
            | TerminalEvent::SubShellDetected { .. }
            | TerminalEvent::RemoteHostTransition { .. }
            | TerminalEvent::EnvironmentChanged { .. } => {
                if let Some(msg) = terminal_event_to_server_message(event) {
                    send_chunk(link, OutputChunk::event(msg));
                }
            }
            // Mirrors stream text via %output itself. File transfers, upload
            // requests, sizes and triggers are the daemon's, or are reported
            // by the bridge.
            _ => {}
        }
    }
}

/// Forget images the mirror no longer stores, once they outnumber the stored
/// ones, so the cost per image stays constant.
fn prune_evicted_images(link: &MirrorLink) {
    let live: std::collections::HashSet<u64> = {
        let term = link.terminal.read();
        let stored = term.all_graphics().len() + term.all_scrollback_graphics().len();
        if link.sent_images.lock().len() <= 2 * stored + 64 {
            return;
        }
        let placed = term.all_graphics().iter();
        let gone = term.all_scrollback_graphics().iter();
        placed.chain(gone).map(|g| g.id).collect()
    };
    link.sent_images.lock().retain(|id| live.contains(id));
    link.graphics_panes.lock().retain(|id, _| live.contains(id));
}

/// Queue the inline-image frame for a newly added graphic, once per image.
fn forward_graphics_added(link: &MirrorLink, image_id: u64, row: usize) {
    if !link.claim_image(image_id) {
        return;
    }
    prune_evicted_images(link);
    let pane_label = link.pane_label();
    link.graphics_panes
        .lock()
        .insert(image_id, pane_label.clone());
    let Some(mut frame) =
        inline_image_frame_struct(&link.terminal.read(), image_id, Some(link.pane()))
    else {
        return;
    };
    frame.pane = Some(pane_label.clone());
    let announce = ServerMessage::graphics_added_with_pane(row as u16, Some(pane_label));
    send_chunk(link, OutputChunk::event(announce));
    send_chunk(link, OutputChunk::event(ServerMessage::from(frame)));
}

/// Hand pane output to the session broadcaster, or buffer it until
/// `setup_session` connects one. `damage` is the chunk the daemon reported
/// for these bytes (`None` = not supplied - the chunk goes out without
/// damage fields, which every client reads as "full scan").
pub(super) fn forward(link: &MirrorLink, data: &[u8], damage: Option<(u64, Vec<(u32, u32)>)>) {
    send_chunk(link, chunk_for(link, data, damage));
}

/// Decode `data` into the chunk `forward` sends and count its text into
/// the link's `output_applied` offset. Callers that apply the bytes to the
/// terminal call this under its write lock.
pub(super) fn chunk_for(
    link: &MirrorLink,
    data: &[u8],
    damage: Option<(u64, Vec<(u32, u32)>)>,
) -> OutputChunk {
    let text = link.decoder.lock().decode(data);
    link.output_applied
        .fetch_add(text.len() as u64, Ordering::Release);
    match damage {
        Some((generation, ranges)) => OutputChunk::with_damage(text, generation, ranges),
        None => OutputChunk::plain(text),
    }
}

/// Deliver one finished chunk: buffer it while no broadcaster is
/// connected, block-send it while one is, mark the sink closed when the
/// receiver is gone. Shared by `forward` and the stream-end flush.
pub(super) fn send_chunk(link: &MirrorLink, chunk: OutputChunk) {
    let sender = {
        let mut sink = link.sink.lock();
        match &mut *sink {
            Sink::Buffering(buffer) => {
                buffer.push(chunk);
                return;
            }
            Sink::Live(sender) => sender.clone(),
            Sink::Closed => return,
        }
    };
    // The send runs OUTSIDE the sink lock: the drain thread parks here
    // while the broadcaster drains a full channel, and teardown_session
    // must not be pinned behind that park. `try_send` here was the
    // dropped-ESC corruption: a full channel silently discarded the
    // chunk, and an escape byte riding it never reached the viewer,
    // so the sequence tail painted as literal text. Blocking is the
    // lossless contract: the broadcaster loop never stops consuming
    // (its select polls recv alongside the flush timer), so the park
    // ends. Only a dropped receiver errs, and that session is gone.
    if sender.blocking_send(chunk).is_err() {
        *link.sink.lock() = Sink::Closed;
    }
}

/// The live pane-id prefix for the notification guards, written into a
/// reused buffer so the per-notification comparison allocates nothing
/// (QA-004). Reads the link live rather than the pass snapshot: a
/// mid-batch retarget must drop the OLD pane's remaining output lines.
fn live_pane_id<'a>(link: &MirrorLink, buf: &'a mut String) -> &'a str {
    use std::fmt::Write as _;
    buf.clear();
    let _ = write!(buf, "%{}", link.pane());
    buf
}

/// Look ahead one line, waiting only when the queue is empty. A nonmatching
/// front stays in place so later notifications cannot overtake it.
fn take_adjacent_damage(
    parser: &mut TmuxControlParser,
    queue: &mut VecDeque<String>,
    pane_id: &str,
    receive: impl FnOnce(Duration) -> Result<io::Result<String>, RecvTimeoutError>,
) -> Option<(u64, Vec<(u32, u32)>)> {
    if queue.is_empty() {
        if let Ok(Ok(line)) = receive(DAMAGE_PAIR_WINDOW) {
            queue.push_back(line);
        }
    }
    let damage = adjacent_damage(parser, queue.front()?, pane_id);
    if damage.is_some() {
        queue.pop_front();
    }
    damage
}

/// Parse `line` as the adjacent `%pane-damage` notification for `pane_id`,
/// through `parser` (same parser state, typed result). `None` when the line
/// is anything else - it is left for the queue's next iteration.
fn adjacent_damage(
    parser: &mut TmuxControlParser,
    line: &str,
    pane_id: &str,
) -> Option<(u64, Vec<(u32, u32)>)> {
    // Hand-rolled prefix check instead of `format!`: this runs on the
    // pane-output hot path once per line (QA-004).
    let rest = line.strip_prefix("%pane-damage ")?.strip_prefix(pane_id)?;
    if !rest.starts_with(' ') {
        return None;
    }
    let mut framed = line.as_bytes().to_vec();
    framed.push(b'\n');
    parser.parse(&framed).into_iter().find_map(|n| match n {
        TmuxNotification::OutputDamage {
            generation, ranges, ..
        } => Some((generation, ranges)),
        _ => None,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::streaming::mux_factory::mirror::MirrorTarget;
    use crate::terminal::Terminal;
    use parking_lot::{Mutex, RwLock};
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::AtomicBool;

    /// A mirror link whose sink is `Buffering`, so a test can read back
    /// exactly the chunks `forward` produced.
    pub(in super::super) fn buffering_link() -> Arc<MirrorLink> {
        Arc::new(MirrorLink {
            pane: Arc::new(Mutex::new(1)),
            target: Mutex::new(MirrorTarget {
                pane: 1,
                window: "@0".to_string(),
                status: None,
                process: None,
                cwd: None,
            }),
            follows_active: false,
            daemon_stamp: "test".to_string(),
            cwd_polls: Default::default(),
            drop_commits: false,
            history: String::new(),
            terminal: Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 100))),
            writer: Arc::new(Mutex::new(None)),
            commands: Default::default(),
            daemon: Default::default(),
            viewer_size: Default::default(),
            decoder: Default::default(),
            alive: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            closed_at: Default::default(),
            sink: Mutex::new(Sink::Buffering(Vec::new())),
            sent_images: Mutex::new(HashSet::new()),
            graphics_panes: Arc::new(Mutex::new(HashMap::new())),
            session: RwLock::new(None),
            output_fence: Mutex::new(None),
            output_applied: Arc::new(AtomicU64::new(0)),
            label: Default::default(),
            reflowed_images: AtomicBool::new(false),
            seeded_on_alt: AtomicBool::new(false),
        })
    }

    fn buffered_text(link: &MirrorLink) -> String {
        match &*link.sink.lock() {
            Sink::Buffering(v) => v.iter().map(|c| c.data.as_str()).collect(),
            Sink::Live(_) | Sink::Closed => String::new(),
        }
    }

    /// A retarget swaps the five descriptor cells as ONE value under one
    /// guard (ARC-002): a reader holding the descriptor guard — the same
    /// guard input routing takes via [`MirrorLink::pane`] — must always
    /// see a coherent snapshot (pane, window, status, process and cwd all
    /// from one side), never a half-applied swap where input types into
    /// the new pane while viewers still paint the old one. Regression
    /// against the 17-cell layout whose separate locks allowed that tear.
    #[test]
    fn a_retarget_is_never_observed_half_applied() {
        let link = buffering_link();
        // The constructor's placeholder descriptor (window "@0", the rest
        // None) matches neither swap side; land the link on a coherent A
        // before the writer starts so every observation is classified.
        link.set_target(MirrorTarget {
            pane: 1,
            window: "@1".to_string(),
            status: Some((ServerMessage::Bell, Vec::new())),
            process: Some(ServerMessage::Bell),
            cwd: Some(("cwd-1".to_string(), None)),
        });
        let writer = Arc::clone(&link);
        let handle = std::thread::spawn(move || {
            for i in 0..4_000u32 {
                let (pane, window, status, process, cwd) = if i % 2 == 0 {
                    (
                        1u32,
                        "@1".to_string(),
                        Some((ServerMessage::Bell, Vec::new())),
                        Some(ServerMessage::Bell),
                        Some(("cwd-1".to_string(), None)),
                    )
                } else {
                    (
                        2u32,
                        "@2".to_string(),
                        Some((ServerMessage::Pong, Vec::new())),
                        Some(ServerMessage::Pong),
                        Some(("cwd-2".to_string(), None)),
                    )
                };
                writer.set_target(MirrorTarget {
                    pane,
                    window,
                    status,
                    process,
                    cwd,
                });
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let mut checks = 0u64;
        while checks < 20_000 && std::time::Instant::now() < deadline {
            let guard = link.target.lock();
            let coherent = match guard.pane {
                1 => {
                    guard.window == "@1"
                        && matches!(guard.status, Some((ServerMessage::Bell, _)))
                        && matches!(guard.process, Some(ServerMessage::Bell))
                        && guard.cwd.as_ref().map(|(d, _)| d.as_str()) == Some("cwd-1")
                }
                2 => {
                    guard.window == "@2"
                        && matches!(guard.status, Some((ServerMessage::Pong, _)))
                        && matches!(guard.process, Some(ServerMessage::Pong))
                        && guard.cwd.as_ref().map(|(d, _)| d.as_str()) == Some("cwd-2")
                }
                _ => false,
            };
            drop(guard);
            assert!(
                coherent,
                "torn retarget observed: pane/window/status/process/cwd from different swaps"
            );
            checks += 1;
        }
        handle.join().expect("the writer thread finishes");
        assert!(link.pane() == 1 || link.pane() == 2);
        assert!(checks >= 1_000, "the reader made real progress: {checks}");
    }

    /// The badge texts and resizes buffered for the viewers, in order.
    fn buffered_badges(link: &MirrorLink) -> Vec<String> {
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        chunks
            .iter()
            .filter_map(|chunk| {
                if let Some((cols, rows)) = chunk.resize {
                    return Some(format!("{cols}x{rows}"));
                }
                match chunk.event.as_deref()? {
                    ServerMessage::BadgeChanged { badge } => badge.clone(),
                    _ => None,
                }
            })
            .collect()
    }

    /// r7-mirror-05: a badge that shows the size follows the resize.
    #[test]
    fn a_resize_tells_viewers_the_badge_it_changed() {
        let mut harness = DrainHarness::start();
        harness
            .link
            .terminal
            .write()
            .process(b"\x1b]1337;SetBadgeFormat=XChjb2x1bW5zKQ==\x07");
        harness.link.terminal.write().poll_events();
        harness.resize_pane(100, 30);
        harness.run(&[]);
        assert_eq!(buffered_badges(&harness.link), ["100x30", "100"]);
    }

    /// r7-mirror-06: under a user title the badge shows that title, whatever
    /// the program calls itself.
    #[test]
    fn a_badge_under_a_user_title_shows_the_user_title() {
        let link = buffering_link();
        link.terminal
            .write()
            .process(b"\x1b]1337;SetBadgeFormat=XCh0aXRsZSk=\x07");
        link.terminal.write().poll_events();
        apply_user_title(
            &link,
            "mine".to_string(),
            std::path::Path::new("unused"),
            Duration::from_secs(1),
        );
        assert_eq!(buffered_badges(&link), ["mine"]);

        let mut harness = DrainHarness::start_with(link, None);
        harness.run(&[
            "%output %1 \\033]0;program\\007",
            "%output %1 \\033]0;other\\007x",
        ]);
        assert_eq!(buffered_badges(&harness.link), ["mine"]);
    }

    /// r4-mirror-12: what a pane's output raises reaches the viewers as the
    /// same messages a shell session sends.
    #[test]
    fn a_panes_events_are_forwarded() {
        let link = buffering_link();
        let mut source = crate::terminal::Terminal::new(40, 5);
        source.process(
            b"\x1b]1337;SetUserVar=a=dg==\x07\x1b]934;set;id=b;state=normal;percent=40\x07\
              \x1b]8;;http://x.test/\x07L\x1b]8;;\x07\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b]133;C\x07\
              out\r\n\x1b]133;D;3\x07\x1b[2J",
        );
        let mut events = source.poll_events();
        events.push(TerminalEvent::EnvironmentChanged {
            key: "cwd".to_string(),
            value: "/elsewhere".to_string(),
            old_value: None,
        });
        events.push(TerminalEvent::UploadRequested {
            format: "tgz".to_string(),
        });
        forward_pane_events(&link, &None, "s", events);
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        let sent: Vec<String> = chunks
            .iter()
            .filter_map(|chunk| chunk.event.as_deref())
            .map(|message| format!("{message:?}"))
            .collect();
        for want in [
            "UserVarChanged",
            "ProgressBarChanged",
            "HyperlinkAdded",
            "ShellIntegrationEvent",
            "ZoneOpened",
            "ZoneClosed",
            "ScreenCleared",
        ] {
            assert!(sent.iter().any(|m| m.starts_with(want)), "{want}: {sent:?}");
        }
        for unwanted in ["/elsewhere", "UploadRequested"] {
            assert!(!sent.iter().any(|m| m.contains(unwanted)), "{sent:?}");
        }
    }

    /// A glyph severed at a relay chunk seam must survive: the first chunk
    /// ends mid-sequence, the second opens with its continuation bytes.
    /// Pre-fix, `from_utf8_lossy` ran per chunk and stamped U+FFFD on both
    /// sides of the seam (card 01a1b3c3).
    #[test]
    fn a_glyph_split_across_relay_chunks_stays_intact() {
        let link = buffering_link();
        let glyph = "\u{1F33F}"; // 🌿, F0 9F 8C BF
        let b = glyph.as_bytes();
        forward(&link, &b[..2], None);
        forward(&link, &b[2..], None);
        forward(&link, b" ok", None);
        let joined = buffered_text(&link);
        assert!(joined.contains(glyph), "split glyph lost: {joined:?}");
        assert!(
            !joined.contains('\u{FFFD}'),
            "seam replacement injected: {joined:?}"
        );
    }

    /// Seam buffering must not change lossy semantics: genuinely invalid
    /// bytes still map to one replacement char each, and nothing stays
    /// buffered behind them.
    #[test]
    fn an_invalid_byte_still_maps_to_one_replacement_char() {
        let link = buffering_link();
        forward(&link, b"a\xffb", None);
        forward(&link, b"\xc0\xff", None);
        let joined = buffered_text(&link);
        assert_eq!(joined, "a\u{FFFD}b\u{FFFD}\u{FFFD}");
    }

    /// A partial sequence still held when the pane's byte stream ends
    /// flushes as the replacement char at the seam instead of vanishing
    /// with the link.
    #[test]
    fn a_final_partial_sequence_flushes_at_stream_end() {
        let link = buffering_link();
        let b = "\u{1F33F}".as_bytes();
        forward(&link, &b[..2], None);
        // The reader-loop exit takes the held bytes and sends their lossy
        // form directly — a re-feed through `forward` would re-stash an
        // incomplete lead sequence and the tail would never surface.
        let tail = link.decoder.lock().take_tail().into_bytes();
        send_chunk(
            &link,
            OutputChunk::plain(String::from_utf8_lossy(&tail).into_owned()),
        );
        let joined = buffered_text(&link);
        assert_eq!(joined, "\u{FFFD}");
    }

    /// Regression for the dropped-ESC corruption: the old
    /// `let _ = sender.try_send(chunk)` in [`forward`] silently discarded
    /// a chunk whenever the session's output channel was full, and an
    /// escape byte riding the dropped chunk never reached the viewer —
    /// the next chunk's `[22Gth` painted as literal text. A saturated
    /// channel with a consumer that starts draining only after production
    /// has finished must still deliver every chunk, in order.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forward_drops_nothing_when_the_output_channel_is_full() {
        let link = Arc::new(MirrorLink {
            pane: Arc::new(Mutex::new(3)),
            target: Mutex::new(MirrorTarget {
                pane: 3,
                window: "@0".to_string(),
                status: None,
                process: None,
                cwd: None,
            }),
            follows_active: false,
            daemon_stamp: "test".to_string(),
            cwd_polls: Default::default(),
            drop_commits: false,
            history: String::new(),
            terminal: Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 100))),
            writer: Arc::new(Mutex::new(None)),
            commands: Default::default(),
            daemon: Default::default(),
            viewer_size: Default::default(),
            alive: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            closed_at: Default::default(),
            sink: Mutex::new(Sink::Closed),
            decoder: Default::default(),
            sent_images: Mutex::new(HashSet::new()),
            graphics_panes: Arc::new(Mutex::new(HashMap::new())),
            output_fence: Mutex::new(None),
            output_applied: Arc::new(AtomicU64::new(0)),
            label: Default::default(),
            reflowed_images: AtomicBool::new(false),
            seeded_on_alt: AtomicBool::new(false),
            session: RwLock::new(None),
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        *link.sink.lock() = Sink::Live(tx);

        // Capacity 2, six chunks, the consumer starts draining only after a
        // delay: the producer must park, not drop. Every receive is bounded,
        // so the pre-fix behavior (chunks silently dropped) fails the test
        // on a timeout instead of hanging it.
        const N: usize = 6;
        let payloads: [&[u8]; N] = [b"m0", b"m1", b"pre \x1b", b"[22Gth", b"m4", b"m5"];
        let producer = {
            let link = Arc::clone(&link);
            tokio::task::spawn_blocking(move || {
                for payload in payloads {
                    forward(&link, payload, None);
                }
            })
        };
        let mut got = Vec::new();
        for _ in 0..N {
            let chunk = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .expect("every chunk arrives within 5s (none dropped)")
                .expect("channel stays open");
            got.push(chunk);
        }
        producer.await.expect("producer thread");
        assert_eq!(got.len(), N, "no chunk may be dropped");
        let joined: String = got.iter().map(|c| c.data.as_str()).collect();
        assert_eq!(joined, "m0m1pre \x1b[22Gthm4m5", "chunk order preserved");
        // The corruption signature: the escape sequence survived a full
        // channel intact.
        assert!(joined.contains("pre \x1b[22G"), "escape sequence intact");
    }

    #[test]
    fn damage_pair_delayed_matching_damage() {
        let mut parser = TmuxControlParser::new(true);
        let mut queue = VecDeque::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let damage = take_adjacent_damage(&mut parser, &mut queue, "%3", |timeout| {
            assert_eq!(timeout, DAMAGE_PAIR_WINDOW);
            // Deliver only after the helper has observed an empty queue.
            tx.send(Ok("%pane-damage %3 42 0-5".to_string())).unwrap();
            rx.recv_timeout(timeout)
        });
        assert_eq!(damage, Some((42, vec![(0, 5)])));
        assert!(queue.is_empty());
    }

    #[test]
    fn damage_pair_immediate_nonmatching_preserves_fifo() {
        let mut parser = TmuxControlParser::new(true);
        let mut queue = VecDeque::from([
            "%pane-damage %4 41 1-2".to_string(),
            "%pane-damage %3 42 0-5".to_string(),
        ]);
        let before = queue.clone();
        assert_eq!(
            take_adjacent_damage(&mut parser, &mut queue, "%3", |_| {
                panic!("a nonempty queue must not receive or wait")
            }),
            None
        );
        assert_eq!(queue, before);
    }

    #[test]
    fn damage_pair_unpaired_then_split_matching_recovers() {
        let mut parser = TmuxControlParser::new(true);
        let mut queue = VecDeque::new();
        assert_eq!(
            take_adjacent_damage(&mut parser, &mut queue, "%3", |_| {
                Ok(Ok("%output %3 next".to_string()))
            }),
            None
        );
        assert_eq!(queue.pop_front().as_deref(), Some("%output %3 next"));
        assert!(queue.is_empty());
        assert_eq!(
            take_adjacent_damage(&mut parser, &mut queue, "%3", |_| {
                Ok(Ok("%pane-damage %3 43 2-3".to_string()))
            }),
            Some((43, vec![(2, 3)]))
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn damage_pair_timeout_falls_back_without_losing_future_hints() {
        let mut parser = TmuxControlParser::new(true);
        let mut queue = VecDeque::new();
        assert_eq!(
            take_adjacent_damage(&mut parser, &mut queue, "%3", |timeout| {
                assert_eq!(timeout, DAMAGE_PAIR_WINDOW);
                Err(RecvTimeoutError::Timeout)
            }),
            None
        );
        assert!(queue.is_empty());
        assert_eq!(
            take_adjacent_damage(&mut parser, &mut queue, "%3", |_| {
                Ok(Ok("%pane-damage %3 44".to_string()))
            }),
            Some((44, vec![]))
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn send_keys_line_matches_reference() {
        // Every byte value on its own...
        for b in 0..=u8::MAX {
            assert_eq!(
                send_keys_line(7, &[b]),
                send_keys_line_reference(7, &[b]),
                "byte {b}"
            );
        }
        // ...and mixed chunks, including INPUT_CHUNK-sized ones (the
        // paste path splits there) and the empty chunk.
        let mixed: Vec<u8> = (0..=u8::MAX).cycle().take(3 * 1024).collect();
        for chunk in [&mixed[..0], &mixed[..1], &mixed, &mixed[..INPUT_CHUNK]] {
            assert_eq!(
                send_keys_line(42, chunk),
                send_keys_line_reference(42, chunk),
                "chunk len {}",
                chunk.len()
            );
        }
        assert_eq!(
            send_keys_line(0, &[0xde, 0xad, 0xbe, 0xef]),
            "send-keys -t %0 -H de ad be ef"
        );
    }

    /// ENH-031 measurement: 256 KiB encode, new vs the per-byte
    /// `format!` reference. `#[ignore]`d — a timing loop, not a gate.
    #[test]
    #[ignore = "timing measurement, run explicitly"]
    fn send_keys_line_256kib_timing() {
        let chunk: Vec<u8> = (0..=u8::MAX).cycle().take(256 * 1024).collect();
        let rounds = 20;

        let start = std::time::Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(send_keys_line(3, &chunk));
        }
        let new_elapsed = start.elapsed();

        let start = std::time::Instant::now();
        for _ in 0..rounds {
            std::hint::black_box(send_keys_line_reference(3, &chunk));
        }
        let reference_elapsed = start.elapsed();

        println!(
            "256 KiB encode x{rounds}: nibble-table {new_elapsed:?}, reference {reference_elapsed:?}, speedup {:.1}x",
            reference_elapsed.as_secs_f64() / new_elapsed.as_secs_f64()
        );
    }

    #[test]
    fn layout_leaf_sizes_are_found_by_pane_id() {
        let single = "b25d,80x24,0,0,0";
        assert_eq!(pane_size_in_layout(single, 0), Some((80, 24)));
        let split = "0000,81x24,0,0{40x24,0,0,1,40x24,41,0,2}";
        assert_eq!(pane_size_in_layout(split, 1), Some((40, 24)));
        assert_eq!(pane_size_in_layout(split, 2), Some((40, 24)));
        let nested = "0000,80x24,0,0[80x12,0,0,3,80x11,0,13{40x11,0,13,4,39x11,41,13,5}]";
        assert_eq!(pane_size_in_layout(nested, 3), Some((80, 12)));
        assert_eq!(pane_size_in_layout(nested, 5), Some((39, 11)));
        assert_eq!(pane_size_in_layout(nested, 9), None);
    }

    #[test]
    fn input_becomes_hex_send_keys_the_daemon_parses() {
        let line = send_keys_line(7, b"a\x1b\"'\n");
        assert_eq!(
            crate::mux::parse_command(&line).expect("the daemon accepts the line"),
            crate::mux::MuxCommand::SendKeys {
                pane: crate::mux::ids::Target::Id(crate::mux::PaneId(7)),
                keys: crate::mux::command::SendKeysPayload(vec![
                    crate::mux::command::SendKeysPart::Bytes(b"a\x1b\"'\n".to_vec())
                ]),
            }
        );
    }

    // --- spawn_drain wire pins (ARC-002) --------------------------------
    //
    // These drive the real drain thread over a real local-socket pair and
    // pin what viewers observe: chunk order and damage stamping, reply-block
    // consumption, and which notifications are routed to the link.

    /// A drain thread fed from the test through the socket the daemon would
    /// write. `status_peer` receives the drain's own status queries.
    struct DrainHarness {
        link: Arc<MirrorLink>,
        daemon: crate::mux::LocalStream,
        status_peer: crate::mux::LocalStream,
        _dir: tempfile::TempDir,
    }

    /// Answer the connection a re-resolution opens. The daemon's active pane
    /// is `active`, or it has no session at all.
    fn answer_resolution(stream: crate::mux::LocalStream, active: Option<(u32, &str)>) {
        use std::io::BufRead;
        let mut writer = interprocess::TryClone::try_clone(&stream).expect("clone");
        for line in std::io::BufReader::new(stream).lines() {
            let Ok(line) = line else { break };
            let body = match (line.split(' ').next(), active) {
                (Some("switch-client"), Some(_)) => "$0\n".to_string(),
                (Some("list-panes"), Some((pane, _))) => format!("%{pane} 1 *\n"),
                (Some("pane-info"), Some((pane, window))) => {
                    format!("%{pane} {window} 80x24\n")
                }
                _ => String::new(),
            };
            if write!(writer, "%begin 0 1 1\n{body}%end 0 1 1\n").is_err() {
                break;
            }
        }
    }

    impl DrainHarness {
        fn start() -> Self {
            Self::start_with(buffering_link(), None)
        }

        /// A `workspace-active` mirror of pane 1 in `@0`.
        fn following(active: Option<(u32, &'static str)>) -> Self {
            let mut link = buffering_link();
            Arc::get_mut(&mut link).expect("sole owner").follows_active = true;
            Self::start_with(link, Some(active))
        }

        fn start_with(
            link: Arc<MirrorLink>,
            resolver: Option<Option<(u32, &'static str)>>,
        ) -> Self {
            let dir = tempfile::Builder::new()
                .prefix("par-drain-")
                .tempdir()
                .expect("temp dir");
            let socket = dir.path().join("s");
            let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
            let reader_end = crate::mux::connect_local_stream(&socket).expect("connect reader");
            let (daemon, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
            let writer_end = crate::mux::connect_local_stream(&socket).expect("connect writer");
            let (status_peer, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
            *link.writer.lock() = Some(writer_end);
            let lines = MuxLines::spawn(reader_end).expect("reader");
            spawn_drain(
                Arc::clone(&link),
                lines,
                "pane-1".to_string(),
                socket,
                None,
                false,
            );
            if let Some(active) = resolver {
                std::thread::spawn(move || {
                    while let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) {
                        answer_resolution(stream, active);
                    }
                });
            }
            Self {
                link,
                daemon,
                status_peer,
                _dir: dir,
            }
        }

        fn send(&mut self, lines: &[&str]) {
            for line in lines {
                writeln!(self.daemon, "{line}").expect("daemon write");
            }
            self.daemon.flush().expect("daemon flush");
        }

        /// What a daemon sends for a resize: the layout, then the reply to
        /// the size query the drain answers it with.
        fn resize_pane(&mut self, cols: usize, rows: usize) {
            self.send(&[
                &format!("%layout-change @0 f00d,{cols}x{rows},0,0,1 f00d,{cols}x{rows},0,0,1 *"),
                "%begin 0 5 1",
                &format!("%1 @0 {cols}x{rows}"),
                "%end 0 5 1",
            ]);
        }

        /// Send `lines` then `%exit`, and wait for the drain to observe the
        /// exit: every earlier line has been applied by then.
        fn run(&mut self, lines: &[&str]) {
            self.send(lines);
            self.send(&["%exit"]);
            self.wait_dead();
        }

        fn wait_for(&self, what: &str, mut ready: impl FnMut(&Self) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !ready(self) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn wait_dead(&self) {
            self.wait_for("the drain to mark the link dead", |h| {
                !h.link.alive.load(Ordering::Relaxed)
            });
        }

        #[cfg(unix)]
        /// The next re-seed request the drain writes, or `None` after `wait`.
        fn reseed_request(&mut self, wait: Duration) -> Option<String> {
            use interprocess::local_socket::traits::Stream as _;
            use std::io::Read;
            self.status_peer
                .set_recv_timeout(Some(Duration::from_millis(20)))
                .expect("timeout");
            let deadline = Instant::now() + wait;
            let mut text = String::new();
            let mut bytes = [0u8; 4096];
            while Instant::now() < deadline {
                if let Ok(n) = self.status_peer.read(&mut bytes) {
                    text.push_str(&String::from_utf8_lossy(&bytes[..n]));
                }
                if let Some(line) = text.lines().find(|l| l.starts_with("refresh-client")) {
                    return Some(line.to_string());
                }
            }
            None
        }

        #[cfg(unix)]
        /// Answer a re-seed request with `pane`'s replay, stamped `stamp`.
        fn reply_seed(&mut self, pane: &Terminal, stamp: u64) {
            let body = pane.export_screen_restore_sequence();
            let end = format!("%end 0 9 1 gen={stamp}");
            self.send(&["%begin 0 9 1"]);
            for line in body.split('\n') {
                self.send(&[line]);
            }
            self.send(&[&end]);
        }

        fn chunks(&self) -> Vec<PinnedChunk> {
            match &*self.link.sink.lock() {
                Sink::Buffering(v) => v
                    .iter()
                    .filter(|c| c.event.is_none())
                    .map(|c| {
                        (
                            c.data.clone(),
                            c.damage_generation,
                            c.damage.iter().map(|d| (d.start_row, d.end_row)).collect(),
                        )
                    })
                    .collect(),
                Sink::Live(_) | Sink::Closed => Vec::new(),
            }
        }
    }

    /// One buffered chunk as the wire pins read it: text, damage
    /// generation, damage ranges.
    type PinnedChunk = (String, Option<u64>, Vec<(u32, u32)>);

    /// `(include_scrollback, alternate)` of the clears viewers are told of
    /// and of those a `Terminal` reports, for one byte stream.
    #[test]
    fn the_mirror_names_the_cleared_screen_as_a_terminal_does() {
        let bytes = "\x1bc\x1b[2J\x1b[?1049h\x1b[2J\x1b[?2J\x1b[3J\x1b[?1049l\x1b[2J\x1b[3J";
        let mut terminal = Terminal::with_scrollback(80, 24, 100);
        terminal.process(bytes.as_bytes());
        let want: Vec<(bool, bool)> = terminal
            .poll_screen_clears()
            .iter()
            .map(|clear| (clear.include_scrollback, clear.alternate))
            .collect();

        let mut h = DrainHarness::start();
        h.run(&[&format!("%output %1 {}", bytes.replace('\x1b', "\\033"))]);
        let Sink::Buffering(chunks) = &*h.link.sink.lock() else {
            panic!("buffering sink");
        };
        let told: Vec<(bool, bool)> = chunks
            .iter()
            .filter_map(|chunk| match chunk.event.as_deref() {
                Some(ServerMessage::ScreenCleared {
                    include_scrollback,
                    alternate,
                    ..
                }) => Some((*include_scrollback, *alternate)),
                _ => None,
            })
            .collect();

        assert_eq!(told, want);
        assert_eq!(
            want,
            [
                (true, false),
                (false, false),
                (false, true),
                (false, true),
                (false, false),
                (true, false),
            ]
        );
    }

    #[test]
    fn drain_emits_chunks_in_order_stamping_paired_damage_only() {
        let mut h = DrainHarness::start();
        h.run(&[
            "%output %1 hello",
            "%pane-damage %1 42 0-5 9-9",
            "%output %1 world",
            "%output %1 \\033[1mx",
            "%pane-damage %1 43",
            // Damage for another pane is not paired and not emitted.
            "%output %1 tail",
            "%pane-damage %2 44 0-0",
        ]);
        assert_eq!(
            h.chunks(),
            vec![
                ("hello".to_string(), Some(42), vec![(0, 5), (9, 9)]),
                ("world".to_string(), None, vec![]),
                ("\x1b[1mx".to_string(), Some(43), vec![]),
                ("tail".to_string(), None, vec![]),
            ]
        );
    }

    // --- the replay fence (card 01a20beb) -------------------------------

    /// ST-001: the memory trim waits for the session to let go of the
    /// mirror's terminal, so it runs after the last owner is gone.
    #[test]
    fn the_freed_memory_trim_waits_for_the_terminal_owners_to_leave() {
        let terminal = Arc::new(parking_lot::RwLock::new(crate::terminal::Terminal::new(
            80, 24,
        )));
        let weak = Arc::downgrade(&terminal);
        let started = Instant::now();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(terminal);
        });
        assert!(
            return_freed_memory(&weak),
            "the terminal was gone at the trim"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(140),
            "the trim waited for the second owner: {:?}",
            started.elapsed()
        );
        holder.join().expect("holder");
    }

    /// ST-001: closing a mirror ends its drain at once. A drain parked in
    /// its once-a-second status wait kept the whole mirror terminal alive
    /// until the next poll, so viewers reconnecting faster than that stacked
    /// one dead mirror per poll interval.
    #[test]
    fn teardown_ends_a_parked_drain_without_waiting_for_the_status_poll() {
        let h = DrainHarness::start();
        // A daemon that answers every query line the drain writes.
        use interprocess::TryClone as _;
        let mut peer = h.status_peer.try_clone().expect("peer clone");
        let mut daemon = h.daemon.try_clone().expect("daemon clone");
        std::thread::spawn(move || {
            use std::io::BufRead;
            let mut lines = std::io::BufReader::new(&mut peer).lines();
            while let Some(Ok(_)) = lines.next() {
                if writeln!(daemon, "%noop")
                    .and_then(|()| daemon.flush())
                    .is_err()
                {
                    break;
                }
            }
        });
        // Let the first poll go by so the drain is parked for the next second.
        std::thread::sleep(Duration::from_millis(150));
        h.link.closed.store(true, Ordering::Relaxed);
        h.link.wake_drain();
        let deadline = Instant::now() + Duration::from_secs(90);
        while h.link.alive.load(Ordering::Relaxed) {
            assert!(
                Instant::now() < deadline,
                "the drain outlived its closed link"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The mixed-era leak the fence exists for: the seed reply covers gen N
    /// and a chunk the daemon stamped gen <= N can be DISPATCHED after the
    /// reply (fan-out runs after the pane lock drops). The drain must drop
    /// it - applying it would double-feed the seeded screen - while chunks
    /// stamped after the fence, and unstamped chunks from a pre-fence
    /// daemon, feed as always.
    #[test]
    fn a_chunk_stamped_at_or_before_the_seed_fence_is_dropped() {
        let mut h = DrainHarness::start();
        *h.link.output_fence.lock() = Some(7);
        h.run(&[
            "%output %1 gen=7 already-on-screen",
            "%output %1 gen=6 older",
            "%output %1 gen=8 fresh",
            "%output %1 unstamped",
        ]);
        assert_eq!(
            h.chunks(),
            vec![
                ("fresh".to_string(), None, vec![]),
                ("unstamped".to_string(), None, vec![]),
            ],
            "covered chunks are neither applied nor forwarded"
        );
        let content = h.link.terminal.read().content();
        assert!(
            content.contains("fresh") && content.contains("unstamped"),
            "post-fence output feeds the mirror: {content:?}"
        );
        assert!(
            !content.contains("already-on-screen") && !content.contains("older"),
            "the replayed screen must not be double-fed: {content:?}"
        );
    }

    /// A link whose seed reply carried no `gen=` (pre-fence daemon) feeds
    /// stamped chunks too: no fence means no coverage claim.
    #[test]
    fn an_unfenced_link_feeds_stamped_chunks() {
        let mut h = DrainHarness::start();
        assert_eq!(*h.link.output_fence.lock(), None);
        h.run(&["%output %1 gen=3 stamped"]);
        assert_eq!(
            h.chunks(),
            vec![("stamped".to_string(), None, vec![])],
            "no fence on the link: the chunk feeds"
        );
    }

    #[test]
    fn drain_ends_a_reply_block_only_on_its_own_number() {
        let mut h = DrainHarness::start();
        h.run(&[
            "%begin 0 7 1",
            "%begin 0 8 1",
            "%error 0 8 1",
            "%end 0 8 1",
            "%output %1 forged",
            "%end 0 7 1",
            "%output %1 real",
        ]);
        assert_eq!(h.chunks(), vec![("real".to_string(), None, vec![])]);
    }

    #[test]
    fn drain_routes_only_the_links_pane_and_applies_output_to_the_terminal() {
        let mut h = DrainHarness::start();
        h.run(&["%output %2 other", "%output %1 mine", "%output %12 prefix"]);
        assert_eq!(h.chunks(), vec![("mine".to_string(), None, vec![])]);
        let content = h.link.terminal.read().content();
        assert!(content.contains("mine"));
        assert!(!content.contains("other"));
    }

    #[test]
    fn drain_consumes_reply_blocks_and_applies_the_pane_status_row() {
        let mut h = DrainHarness::start();
        h.run(&[
            "%begin 1 1 0",
            // Inside a reply block even an output-looking line is body.
            "%output %1 inside-reply",
            "%1 @0 80x24 viewers=a,b constraint_cols=a constraint_rows=-",
            "%2 @0 80x24 viewers=zzz",
            "%end 1 1 0",
            "%output %1 after",
            "%begin 2 2 0",
            "%error 2 2 0",
            "%output %1 after-error",
        ]);
        assert_eq!(
            h.chunks().iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
            vec!["after", "after-error"]
        );
        let status = h
            .link
            .target
            .lock()
            .status
            .clone()
            .expect("status row applied");
        assert_eq!(status.1, vec!["a".to_string(), "b".to_string()]);
        match status.0 {
            ServerMessage::PaneSizeStatus {
                cols,
                rows,
                column_viewer,
                row_viewer,
            } => {
                assert_eq!((cols, rows), (80, 24));
                assert_eq!(column_viewer.as_deref(), Some("a"));
                assert_eq!(row_viewer, None);
            }
            other => panic!("unexpected status message: {other:?}"),
        }
    }

    #[test]
    fn drain_layout_change_refits_for_its_window_and_marks_a_missing_pane_dead() {
        let mut h = DrainHarness::start();
        h.send(&[
            // Another window's layout is ignored.
            "%layout-change @9 abc,10x10,0,0,1 abc,10x10,0,0,1 *",
            "%layout-change @0 abc,100x30,0,0,1 abc,100x30,0,0,1 *",
            "%begin 0 5 1",
            "%1 @0 100x30",
            "%end 0 5 1",
        ]);
        h.wait_for("the layout refit", |h| {
            h.link.terminal.read().size() == (100, 30)
        });
        assert!(h.link.alive.load(Ordering::Relaxed));
        h.send(&["%layout-change @0 abc,50x10,0,0,7 abc,50x10,0,0,7 *"]);
        h.wait_dead();
        assert_eq!(h.link.terminal.read().size(), (100, 30));
    }

    /// The redraw a program sends on SIGWINCH follows the layout line and
    /// beats the size reply. It belongs to the new size.
    #[test]
    fn drain_applies_output_behind_a_layout_change_at_the_new_size() {
        let mut h = DrainHarness::start();
        h.send(&[
            "%layout-change @0 abc,100x30,0,0,1 abc,100x30,0,0,1 *",
            "%output %1 \\033[1;90HX",
            "%pane-damage %1 4 0-0",
            "%begin 0 5 1",
            "%1 @0 100x30",
            "%end 0 5 1",
        ]);
        h.run(&[]);
        let term = h.link.terminal.read();
        assert_eq!(term.content().lines().next().unwrap().trim_end().len(), 90);
    }

    /// STREAMSTATE-09: a chunk that changes no row has no damage line, and
    /// must not wait long for one.
    #[test]
    fn drain_forwards_an_unpaired_chunk_without_delay() {
        let mut h = DrainHarness::start();
        let mut best = Duration::MAX;
        // The best of several, so one descheduling does not decide it.
        for sent in 1..=8 {
            let start = Instant::now();
            h.send(&["%output %1 \\010"]);
            while buffered_text(&h.link).len() < sent {
                // timing: hang guard.
                assert!(start.elapsed() < Duration::from_secs(90), "never sent");
                std::thread::sleep(Duration::from_millis(1));
            }
            best = best.min(start.elapsed());
        }
        assert!(best < Duration::from_millis(100), "{best:?}");
        h.run(&[]);
    }

    /// STREAMSTATE-13: entries for images the store evicted go.
    #[test]
    fn drain_prunes_the_entries_of_evicted_images() {
        let mut h = DrainHarness::start();
        let image = "%output %1 \\033_Ga=T,f=32,q=2,s=1,v=1;AAAAAA==\\033\\134";
        for _ in 0..3000 {
            h.send(&[image]);
        }
        h.run(&[]);
        let stored = h.link.terminal.read().all_graphics().len();
        assert!(stored > 0 && stored <= 1000, "{stored} stored");
        for (len, what) in [
            (h.link.sent_images.lock().len(), "sent_images"),
            (h.link.graphics_panes.lock().len(), "graphics_panes"),
        ] {
            assert!(len >= stored && len <= 2300, "{what}: {len}");
        }
    }

    const LAYOUT: &str = "%layout-change @0 abc,100x30,0,0,1 abc,100x30,0,0,1 *";

    fn numbered(count: usize) -> (Vec<String>, String) {
        let lines = (0..count).map(|i| format!("%output %1 {i};")).collect();
        (lines, (0..count).map(|i| format!("{i};")).collect())
    }

    /// A pane that floods output while its size is awaited keeps its order.
    #[test]
    fn a_full_resize_hold_releases_in_order() {
        let mut h = DrainHarness::start();
        let (lines, sent) = numbered(RESIZE_HOLD_LINES + 100);
        h.send(&[LAYOUT]);
        h.send(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        h.wait_for("every line", |h| buffered_text(&h.link).len() >= sent.len());
        assert_eq!(buffered_text(&h.link), sent);
        h.run(&[]);
    }

    /// A hold that expires between two lines of one batch keeps their order.
    #[test]
    fn an_expired_resize_hold_releases_ahead_of_the_next_line() {
        let dir = tempfile::Builder::new()
            .prefix("par-hold-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let reader = crate::mux::connect_local_stream(&socket).expect("connect");
        let (_daemon, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
        let mut drain = Drain {
            link: buffering_link(),
            reader: MuxLines::spawn(reader).expect("reader"),
            session_id: "pane-1".to_string(),
            socket,
            server: None,
            parser: TmuxControlParser::new(true),
            reply_scan: ReplyScan::default(),
            cell_border_reports: false,
            reported_borders: None,
            next_status: Instant::now(),
            reseed: Reseed::default(),
            hold: Hold::default(),
            pane_closed: false,
            follow_due: false,
            query_due: false,
            backoff: BACKOFF_INITIAL,
            connected_at: Instant::now(),
            pane_guard_buf: String::new(),
        };
        let (lines, sent) = numbered(3);
        drain.hold.until = Some(Instant::now() + RESIZE_HOLD);
        let mut queue = VecDeque::new();
        drain.handle_line("%1 ", lines[0].clone(), &mut queue);
        drain.handle_line("%1 ", lines[1].clone(), &mut queue);
        drain.hold.until = Some(Instant::now());
        queue.push_back(lines[2].clone());
        while let Some(line) = queue.pop_front() {
            drain.handle_line("%1 ", line, &mut queue);
        }
        assert_eq!(buffered_text(&drain.link), sent);
    }

    #[test]
    fn drain_queues_a_resize_behind_the_output_that_preceded_it() {
        let mut h = DrainHarness::start();
        h.run(&[
            "%output %1 before",
            "%layout-change @0 abc,100x30,0,0,1 abc,100x30,0,0,1 *",
            "%begin 0 5 1",
            "%1 @0 100x30",
            "%end 0 5 1",
            "%output %1 after",
        ]);
        let Sink::Buffering(chunks) = &*h.link.sink.lock() else {
            panic!("the link buffers");
        };
        let order: Vec<_> = chunks.iter().map(|c| (c.data.as_str(), c.resize)).collect();
        assert_eq!(
            order,
            [("before", None), ("", Some((100, 30))), ("after", None)]
        );
        // The count a joiner's cut reads holds the resize and the text.
        assert_eq!(
            h.link.output_applied.load(Ordering::Acquire),
            RESIZE_UNIT + "beforeafter".len() as u64
        );
    }

    #[test]
    fn drain_lifecycle_notifications_are_routed_by_window_and_pane() {
        let mut h = DrainHarness::start();
        // Foreign window close / pane exit leave the link alive.
        h.send(&[
            "%window-close @9",
            "%pane-exited %9 3",
            "%output %1 still-here",
        ]);
        h.wait_for("the output", |h| !h.chunks().is_empty());
        assert!(h.link.alive.load(Ordering::Relaxed));
        assert!(h.link.target.lock().process.is_none());
        // The link's own pane exit is published; its window close kills it.
        h.send(&["%pane-exited %1 3"]);
        h.wait_for("the pane exit", |h| h.link.target.lock().process.is_some());
        match h.link.target.lock().process.clone() {
            Some(ServerMessage::PaneProcessState {
                pane_id,
                state,
                exit_code,
            }) => {
                assert_eq!((pane_id.as_str(), state.as_str()), ("%1", "exited"));
                assert_eq!(exit_code, Some(3));
            }
            other => panic!("unexpected process state: {other:?}"),
        }
        assert!(h.link.alive.load(Ordering::Relaxed));
        h.send(&["%window-close @0"]);
        h.wait_dead();
    }

    /// A layout from before a retarget does not hold the newer pane, which is
    /// still the active one.
    #[test]
    fn a_stale_layout_after_a_retarget_keeps_a_following_mirror() {
        let mut h = DrainHarness::following(Some((1, "@0")));
        h.send(&[
            "%layout-change @0 abc,80x24,0,0,7 abc,80x24,0,0,7 *",
            "%output %1 still-here",
        ]);
        h.wait_for("the output", |h| !h.chunks().is_empty());
        assert!(h.link.alive.load(Ordering::Relaxed), "the session ended");
    }

    #[test]
    fn a_following_mirror_with_no_pane_left_ends() {
        for line in ["%layout-change @0 abc,80x24,0,0,7 x *", "%window-close @0"] {
            let mut h = DrainHarness::following(None);
            h.send(&[line]);
            h.wait_dead();
        }
    }

    #[test]
    fn drain_flushes_a_severed_glyph_at_stream_end_after_all_chunks() {
        let mut h = DrainHarness::start();
        // F0 9F 8C is the head of a 4-byte glyph, held back across the chunk.
        h.run(&["%output %1 ok", "%output %1 \\360\\237\\214"]);
        h.wait_for("the tail flush", |h| h.chunks().len() >= 3);
        let texts: Vec<String> = h.chunks().into_iter().map(|c| c.0).collect();
        assert_eq!(
            texts,
            vec!["ok".to_string(), String::new(), "\u{FFFD}".to_string()]
        );
    }

    #[test]
    fn drain_issues_the_pane_status_query_first() {
        let mut h = DrainHarness::start();
        let mut peer = std::io::BufReader::new(&mut h.status_peer);
        let mut first = String::new();
        std::io::BufRead::read_line(&mut peer, &mut first).expect("status query");
        assert_eq!(first, "pane-info -t %1 -M\n");
        h.send(&["%exit"]);
        h.wait_dead();
    }

    /// Unix only: the harness reads the drain's requests with a receive
    /// timeout, which Windows named pipes do not take.
    #[cfg(unix)]
    mod resize_reseed {
        use super::*;

        /// An 80x24 mirror and pane holding the same text, stamped 1.
        fn resize_rig(seed: &str) -> (DrainHarness, Terminal) {
            let h = DrainHarness::start();
            let mut pane = Terminal::with_scrollback(80, 24, 100);
            pane.process(seed.as_bytes());
            h.link.terminal.write().process(seed.as_bytes());
            *h.link.output_fence.lock() = Some(1);
            (h, pane)
        }

        fn output_line(text: impl AsRef<[u8]>, stamp: u64) -> String {
            let escaped: String = text
                .as_ref()
                .iter()
                .map(|&b| match b {
                    0x20..=0x7e if b != b'\\' => (b as char).to_string(),
                    _ => format!("\\{b:03o}"),
                })
                .collect();
            format!("%output %1 gen={stamp} {escaped}")
        }

        /// What a viewer joining at 80x24 makes of the chunks sent so far.
        fn viewer_of(h: &DrainHarness, seed: &str) -> Terminal {
            let mut viewer = Terminal::with_scrollback(80, 24, 100);
            viewer.process(seed.as_bytes());
            let Sink::Buffering(chunks) = &*h.link.sink.lock() else {
                panic!("buffering sink");
            };
            for chunk in chunks {
                match chunk.resize {
                    Some((cols, rows)) => viewer.resize(cols.into(), rows.into()),
                    None => viewer.process(chunk.data.as_bytes()),
                }
            }
            viewer
        }

        fn screen(term: &Terminal) -> (String, String) {
            (term.content(), term.export_screen_restore_sequence())
        }

        /// The pane applies the resize and the output in one order, the mirror in
        /// the other. After the re-seed the mirror and its viewers hold the pane's
        /// screen.
        fn crossing(seed: &str, output: &str, size: (usize, usize), output_first_in_pane: bool) {
            let (mut h, mut pane) = resize_rig(seed);
            if output_first_in_pane {
                pane.process(output.as_bytes());
                pane.resize(size.0, size.1);
            } else {
                pane.resize(size.0, size.1);
                pane.process(output.as_bytes());
            }
            if output_first_in_pane {
                h.resize_pane(size.0, size.1);
                h.send(&[&output_line(output, 2)]);
            } else {
                h.send(&[&output_line(output, 2)]);
                h.resize_pane(size.0, size.1);
            }
            h.wait_for("both applied", |h| h.chunks().len() == 2);
            assert_ne!(
                h.link.terminal.read().content(),
                pane.content(),
                "the orders must differ for this case to test anything"
            );
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed");
            h.reply_seed(&pane, 2);
            h.wait_for("the replay", |h| h.chunks().len() == 3);
            assert_eq!(screen(&h.link.terminal.read()), screen(&pane), "mirror");
            assert_eq!(screen(&viewer_of(&h, seed)), screen(&pane), "viewer");
            h.run(&[]);
        }

        /// s3-10: rows an image covers are content to a reflow, so a viewer
        /// without the image moves its lines differently from the pane, while
        /// the mirror, which holds it, agrees with the pane.
        #[test]
        fn a_width_change_under_an_image_sends_viewers_a_replay() {
            let text = format!("{}\r\n", "A".repeat(70)).repeat(3);
            let image = "\x1b_Ga=T,f=24,s=1,v=1,c=1,r=20,C=1,q=2;/wAA\x1b\\";
            let (mut h, mut pane) = resize_rig(&(text.clone() + image));
            pane.resize(40, 24);
            h.resize_pane(40, 24);
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed");
            // A replayed screen keeps no wrap marks, so the rows are compared.
            let rows = |term: &Terminal| term.export_screen_restore_sequence();
            assert_ne!(rows(&viewer_of(&h, &text)), rows(&pane));
            h.reply_seed(&pane, 2);
            h.wait_for("the replay", |h| h.chunks().len() == 2);
            assert_eq!(rows(&viewer_of(&h, &text)), rows(&pane));
            h.run(&[]);
        }

        fn numbered(count: usize) -> String {
            (1..=count).map(|i| format!("LINE-{i:02}\r\n")).collect()
        }

        const FULL_ALT: &str = "\x1b[?1049h\x1b[Ha\r\nb\r\nc\r\nd\r\ne\x1b[24;1Hz";

        #[test]
        fn a_height_shrink_that_output_crossed_ends_on_the_panes_screen() {
            // The mirror writes before it shrinks: its row moves.
            crossing(FULL_ALT, "\x1b[HX", (80, 3), false);
            // And the other way round.
            crossing(FULL_ALT, "\x1b[HX", (80, 3), true);
            // On the main screen the row lands in scrollback with or without it.
            let history = numbered(40) + "$ ";
            crossing(&history, "\x1b[HX", (80, 10), false);
            crossing(&history, "\x1b[HX", (80, 10), true);
        }

        #[test]
        fn a_width_change_that_output_crossed_ends_on_the_panes_screen() {
            // Column 60 is cut off by the narrowing, or clamped to column 40.
            crossing(FULL_ALT, "\x1b[1;60HZ", (40, 24), false);
            crossing(FULL_ALT, "\x1b[1;60HZ", (40, 24), true);
        }

        #[test]
        fn a_resize_nothing_crossed_sends_viewers_no_replay() {
            let seed = numbered(40) + "$ ";
            let (mut h, mut pane) = resize_rig(&seed);
            pane.resize(80, 10);
            h.resize_pane(80, 10);
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed");
            h.reply_seed(&pane, 5);
            h.wait_for("the reply", |h| *h.link.output_fence.lock() == Some(5));
            h.run(&[]);
            assert_eq!(h.chunks().len(), 1, "the resize alone");
        }

        /// History wider than the pane wraps in a mirror that was replayed. That
        /// alone is no difference at the next resize.
        #[test]
        fn wrapped_wide_history_does_not_send_a_replay_at_every_resize() {
            let wide: String = (0..40)
                .map(|i| format!("{i:02}{}\r\n", "w".repeat(70)))
                .collect();
            let (mut h, mut pane) = resize_rig(&(wide + "$ "));
            h.link.terminal.write().process(b"\x1b[HDIVERGED");
            for (step, (rows, chunks)) in [(24, 2), (10, 3), (12, 4)].into_iter().enumerate() {
                let stamp = step as u64 + 5;
                pane.resize(40, rows);
                h.resize_pane(40, rows);
                h.reseed_request(std::time::Duration::from_secs(90))
                    .expect("a re-seed");
                h.reply_seed(&pane, stamp);
                h.wait_for("the reply", |h| *h.link.output_fence.lock() == Some(stamp));
                // The replay's chunk follows the fence, outside the lock.
                h.wait_for("the chunks", |h| h.chunks().len() >= chunks);
            }
            h.run(&[]);
            assert_eq!(h.chunks().len(), 4, "one replay and three resizes");
        }

        /// Content a replay could spell differently on each side, each in
        /// history and on screen. The reply goes through the real line reader.
        #[test]
        fn a_resize_nothing_crossed_sends_no_replay_for_any_content() {
            let filler = numbered(30);
            let cases: &[(&str, &str)] = &[
                ("blank rows", "a\r\n\r\n\r\nb\r\n\r\n"),
                ("a blank first row", "\r\n"),
                ("trailing spaces and a bare return", "pad   \r\nover\rOVER\r\n"),
                ("background blanks", "\x1b[41m   \x1b[0m\r\n\x1b[44m\x1b[K\x1b[0m\r\n"),
                ("wide and combined characters", "漢字 e\u{301} 👍🏽\r\n"),
                ("a wide character at the margin", &format!("{}漢\r\n", "x".repeat(79))),
                ("a wrapped line", &format!("{}\r\n", "w".repeat(200))),
                ("hyperlinks", "\x1b]8;id=a;http://x/1\x07one\x1b]8;;\x07 \x1b]8;;http://x/2\x07two\x1b]8;;\x07\r\n"),
                ("cell borders", "boxed\r\x1bP1+bcell-border;set;3;16;fg;0;1;1;1\x1b\\\r\n"),
            ];
            for (name, case) in cases {
                // Once above the history's end, once at the bottom of the
                // screen with blank rows under it.
                let text = format!("{case}{filler}{case}$ \x1b[K\r\n\r\n\r\n");
                for attached in [false, true] {
                    let (mut h, mut pane) = resize_rig(&text);
                    for term in [&mut pane, &mut *h.link.terminal.write()] {
                        term.reset();
                        term.set_cell_borders(true);
                        term.process(text.as_bytes());
                    }
                    if attached {
                        // The mirror as an attach leaves it: fed a replay.
                        let mut mirror = h.link.terminal.write();
                        mirror.reset();
                        mirror.process(pane.export_screen_restore_sequence().as_bytes());
                    }
                    if *name == "cell borders" {
                        assert!(pane
                            .export_screen_restore_sequence()
                            .contains("cell-border"));
                    }
                    pane.resize(80, 10);
                    h.resize_pane(80, 10);
                    h.reseed_request(std::time::Duration::from_secs(90))
                        .expect("a re-seed");
                    h.reply_seed(&pane, 5);
                    h.wait_for("the reply", |h| *h.link.output_fence.lock() == Some(5));
                    h.run(&[]);
                    assert_eq!(h.chunks().len(), 1, "{name}, attached {attached}");
                }
            }
        }

        /// Instants are given, not slept, so host load cannot split the burst.
        #[test]
        fn a_resize_burst_asks_for_one_reseed() {
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            let mut reseed = Reseed::default();
            assert_eq!(reseed.wake_at(), None);
            // Each resize puts the request off by the quiet period.
            for ms in [0, 40, 80] {
                reseed.resized(at(ms));
                assert_eq!(reseed.wake_at(), Some(at(ms) + RESEED_QUIET));
            }
            // A drag that never pauses is still served.
            for ms in (120..900).step_by(40) {
                reseed.resized(at(ms));
            }
            assert_eq!(reseed.wake_at(), Some(at(0) + RESEED_MAX_DELAY));
        }

        /// A burst back to the starting size still asks: the orders may have
        /// differed on the way.
        #[test]
        fn a_burst_that_ends_at_the_starting_size_still_asks() {
            let (mut h, _pane) = resize_rig("$ ");
            h.resize_pane(80, 12);
            h.resize_pane(80, 24);
            assert!(h
                .reseed_request(std::time::Duration::from_secs(90))
                .is_some());
            h.run(&[]);
        }

        /// The replay ends inside an open synchronized update, which the daemon
        /// sends with the next chunk; badge, title and process state stay.
        #[test]
        fn a_reseed_keeps_what_the_replay_does_not_name() {
            let seed = "\x1b]0;mine\x07\x1b]1337;SetBadgeFormat=cGFuZQ==\x07$ ";
            let (mut h, mut pane) = resize_rig(seed);
            publish_process_state(&h.link, "%1", true, Some(3));
            h.link.target.lock().cwd = Some(("/work".to_string(), None));
            let process = format!("{:?}", h.link.target.lock().process);
            pane.resize(80, 10);
            pane.process(b"new\x1b[?2026h");
            h.resize_pane(80, 10);
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed");
            h.reply_seed(&pane, 3);
            h.wait_for("the replay", |h| h.chunks().len() == 2);
            // Stamped inside the replay: dropped. Then the owed tail and the rest.
            h.run(&[
                &output_line("new", 3),
                &output_line("\x1b[?2026hlate\x1b[?2026l", 4),
            ]);
            let term = h.link.terminal.read();
            assert_eq!(term.content().matches("newlate").count(), 1);
            assert_eq!(term.title(), "mine");
            assert_eq!(term.badge_format(), Some("pane"));
            assert_eq!(format!("{:?}", h.link.target.lock().process), process);
            let cwd = h.link.target.lock().cwd.clone();
            assert_eq!(cwd, Some(("/work".to_string(), None)));
        }

        /// A respawned pane already inside a sequence: the rest of it, sent
        /// before or after the replay, is not left on the screen as text.
        #[test]
        fn a_respawn_inside_a_split_sequence_ends_on_the_panes_screen() {
            let cases: [(&[u8], &[u8]); 4] = [
                (b"\x1b]2;ti", b"tle\x07END"),
                (b"\x1bP1+bfo", b"o\x1b\\END"),
                (b"\x1b[3", b"1mEND"),
                (b"\xe6\xbc", b"\xa2END"),
            ];
            for (head, rest) in cases {
                for rest_first in [false, true] {
                    let (mut h, mut pane) = resize_rig("$ ");
                    pane.process(head);
                    h.send(&["%pane-respawned %1"]);
                    h.reseed_request(std::time::Duration::from_secs(90))
                        .expect("a replay asked for on the mirror's connection");
                    if rest_first {
                        pane.process(rest);
                        h.send(&[&output_line(rest, 2)]);
                        h.reply_seed(&pane, 2);
                    } else {
                        h.reply_seed(&pane, 1);
                        pane.process(rest);
                        h.send(&[&output_line([head, rest].concat(), 2)]);
                    }
                    h.run(&[]);
                    assert_eq!(
                        screen(&h.link.terminal.read()),
                        screen(&pane),
                        "mirror, {head:?}, rest first {rest_first}"
                    );
                    assert_eq!(
                        screen(&viewer_of(&h, "$ ")),
                        screen(&pane),
                        "viewer, {head:?}, rest first {rest_first}"
                    );
                }
            }
        }

        /// A daemon that stamps no replay also orders none: nothing is asked.
        #[test]
        fn a_respawn_on_an_unstamped_daemon_asks_for_no_second_replay() {
            let (mut h, _pane) = resize_rig("$ ");
            *h.link.output_fence.lock() = None;
            h.send(&["%pane-respawned %1"]);
            assert_eq!(h.reseed_request(Duration::from_millis(700)), None);
            h.run(&[]);
        }

        /// An `%error`, or no reply, leaves the mirror at the new size and fed.
        #[test]
        fn a_failed_reseed_leaves_the_mirror_usable() {
            let (mut h, _pane) = resize_rig("$ ");
            h.resize_pane(80, 10);
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed");
            h.send(&["%begin 0 9 1", "no such pane: %1", "%error 0 9 1"]);
            // The next resize is not held back by the failed request.
            h.resize_pane(80, 10);
            h.resize_pane(80, 12);
            h.reseed_request(std::time::Duration::from_secs(90))
                .expect("a re-seed after a failed one");
            h.run(&[&output_line("after", 2)]);
            let term = h.link.terminal.read();
            assert_eq!(term.size(), (80, 12));
            assert!(term.content().contains("$ after"));
        }
    }
}
