//! Session state and registry for the streaming server (ARC-004).
//!
//! Split out of `server.rs`: per-session state (terminal handle, broadcast
//! channels, metrics), the session snapshot type behind `/sessions`, and the
//! thread-safe session registry. `SessionState` is renamed to
//! `StreamSessionState` (ARC-010) to stop colliding with the terminal
//! multiplexing `SessionState` in the Python bindings and `par-term`.

use crate::cell_borders::CellBorderFeatures;
use crate::mouse::{MouseEncoding, MouseMode};
use crate::streaming::cell_borders::{holds_borders, snapshot, BorderStream};
use crate::streaming::error::{Result, StreamingError};
use crate::streaming::inline_image::event_messages_locked;
use crate::streaming::inline_image_frame_struct;
use crate::streaming::protocol::{
    CellBorderUpdate, DamageRange, InlineImageFrame, ServerMessage, ThemeInfo,
};
use crate::terminal::{keyboard_push_sequences, Terminal};
use parking_lot::{Mutex, RwLock};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

/// Longest feature list a `cell_border_support` declaration may carry (the
/// protocol's own payload cap): a longer list is dropped whole, so a client
/// cannot make the server split an unbounded string.
///
/// cap: Bytes of a cell_border_support feature list the server parses.
const MAX_CELL_BORDER_FEATURES_BYTES: usize = crate::cell_borders::MAX_CELL_BORDER_PAYLOAD_BYTES;

/// Shared handle to the PTY's write half, set once a PTY is attached to a
/// streaming session (QA-114: named alias in place of the inline nested
/// type, replacing its `#[allow(clippy::type_complexity)]`).
type PtyWriterHandle = Arc<Mutex<Box<dyn std::io::Write + Send>>>;

/// Graphics-id -> pane attribution a mux mirror factory shares with the
/// session so `build_connect_message` can stamp `Connected.graphics`.
type GraphicsPaneMap = Arc<Mutex<HashMap<u64, String>>>;

/// The images on `terminal`'s screen as frames, newest first, within the
/// connect caps, each tagged with its pane when `graphics_panes` names one.
fn replay_frames(
    terminal: &Terminal,
    graphics_panes: Option<&GraphicsPaneMap>,
    max_bytes: usize,
) -> Vec<InlineImageFrame> {
    let max_bytes = max_bytes.min(MAX_CONNECT_REPLAY_BYTES);
    let store = terminal.all_graphics();
    let mut graphics: Vec<InlineImageFrame> = Vec::new();
    let mut replay_bytes = 0usize;
    for graphic in store.iter().rev() {
        if graphics.len() >= MAX_CONNECT_REPLAY_FRAMES {
            break;
        }
        let Some(mut frame) = inline_image_frame_struct(terminal, graphic.id, None) else {
            continue;
        };
        if let Some(panes) = graphics_panes {
            frame.pane = panes.lock().get(&graphic.id).cloned();
        }
        if replay_bytes + frame.data.len() > max_bytes {
            break;
        }
        replay_bytes += frame.data.len();
        graphics.push(frame);
    }
    let skipped = store.len() - graphics.len();
    if skipped > 0 {
        crate::debug_error!(
            "STREAMING",
            "connect replay capped: {skipped} of {} graphic(s) skipped (frames <= {MAX_CONNECT_REPLAY_FRAMES}, bytes <= {max_bytes})",
            store.len()
        );
    }
    graphics
}

/// Byte budget for the per-session PTY input queue (QA-131): the total
/// size of chunks waiting to be written to the PTY, each charged
/// [`INPUT_CHUNK_OVERHEAD`] on top of its bytes. A child that never
/// reads stdin makes the drain task stall, and past this budget further
/// client input is dropped, counted in
/// [`SessionMetrics::dropped_messages`], logged once per second, and
/// reported to the client that sent it. There is no separate chunk limit:
/// a burst of one-byte frames is ordinary typing and must arrive whole.
/// cap: Client input bytes queued per session pending write to the PTY.
const MAX_QUEUED_INPUT_BYTES: usize = 4 * 1024 * 1024;
/// What a queued chunk costs beyond its bytes: its `Vec`, channel slot and
/// allocation. Without it, one-byte chunks would fit the budget by the
/// million.
const INPUT_CHUNK_OVERHEAD: usize = 64;

/// Graphics frames the connect handshake's `Connected.graphics` replay may
/// seed, NEWEST first (the ones likeliest still on screen).
/// cap: Graphics frames replayed to one client in the connect handshake.
const MAX_CONNECT_REPLAY_FRAMES: usize = 24;
/// Aggregate frame payload the connect handshake's `Connected.graphics`
/// replay may carry; never exceeds the 8 MiB single-frame
/// ([`MAX_INLINE_IMAGE_BYTES`]) wire cap. A frame that would push the
/// aggregate past this stops the replay.
/// cap: Aggregate replay payload bytes carried in one connect handshake.
const MAX_CONNECT_REPLAY_BYTES: usize = 8 * 1024 * 1024;

/// What the screen, images and borders of one server frame may add up to:
/// under the decoder's limit, with room for the rest of the message and for
/// output batched into the same frame.
pub(crate) const FRAME_BUDGET: usize = crate::streaming::proto::MAX_DECOMPRESSED_SIZE - 512 * 1024;

/// Where the history lines of a screen restore `sequence` stop when the
/// oldest are dropped until it is `limit` bytes. The sequence opens with
/// `ESC[H` and then one `CR line LF` per history line, oldest first.
fn history_cut(sequence: &str, limit: usize) -> usize {
    const HOME: &str = "\x1b[H";
    let mut end = HOME.len();
    if !sequence.starts_with("\x1b[H\r") {
        return end;
    }
    while sequence.len() - (end - HOME.len()) > limit && sequence[end..].starts_with('\r') {
        match sequence[end..].find('\n') {
            Some(newline) => end += newline + 1,
            None => break,
        }
    }
    end
}

/// Shrink a screen restore sequence to `limit` bytes by dropping its oldest
/// history. The visible screen always stays.
/// OSC 104 and 110 to 112: a viewer's terminal returns to its own colors.
pub(crate) const RESET_PROGRAM_COLORS: &str = "\x1b]104\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07";

pub(crate) fn trim_history(mut sequence: String, limit: usize) -> String {
    if sequence.len() > limit {
        let end = history_cut(&sequence, limit);
        if end > 3 {
            sequence.replace_range(3..end, "");
        }
    }
    sequence
}

/// The most a screen restore may take of a frame of its own.
#[cfg_attr(not(feature = "mux"), allow(dead_code))]
pub(crate) fn screen_frame_budget() -> usize {
    FRAME_BUDGET
}

/// About what a border update takes on the wire.
fn border_bytes(update: &CellBorderUpdate) -> usize {
    let runs: usize = update.rows.iter().map(|row| row.runs.len()).sum();
    update.sets.len() * 256 + update.rows.len() * 8 + runs * 16
}

/// Times one connection may change what it says it is.
/// cap: viewer_identity changes accepted from one connection.
const MAX_IDENTITY_CHANGES: u8 = 4;

/// An image frame with more pixels than this goes to the broadcast as a
/// reference. The ring is bounded by count, so this bounds its bytes.
/// cap: Largest image payload held in a session's broadcast ring itself.
const RING_IMAGE_BYTES: usize = 256 * 1024;
/// Pixels kept for the references still in the ring, oldest dropped first.
/// cap: Image bytes a session keeps for viewers that have not read them yet.
const PARKED_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// The pixels of the image frames a session's broadcast refers to. A viewer
/// that falls further behind than the budget misses those images.
#[derive(Debug, Default)]
pub(crate) struct ImageStore(Mutex<ParkedImages>);

#[derive(Debug, Default)]
struct ParkedImages {
    next: u64,
    pixels: VecDeque<Parked>,
}

#[derive(Debug)]
struct Parked {
    key: u64,
    /// Subscribers that have not taken the pixels yet.
    readers: usize,
    data: Vec<u8>,
}

impl ImageStore {
    #[cfg(test)]
    fn held_bytes(&self) -> usize {
        self.0.lock().pixels.iter().map(|p| p.data.len()).sum()
    }

    /// Send `msg` to the broadcast, with the pixels of a large image frame
    /// kept here for its subscribers; `false` when there are none. The
    /// reference left in `format` is keyed by this parking, since a caller
    /// may reuse an image id.
    fn send(&self, tx: &broadcast::Sender<ServerMessage>, mut msg: ServerMessage) -> bool {
        let ServerMessage::InlineImage { format, data, .. } = &mut msg else {
            return tx.send(msg).is_ok();
        };
        if data.len() <= RING_IMAGE_BYTES {
            return tx.send(msg).is_ok();
        }
        // Held across the send, so no reader looks before the entry exists.
        let mut parked = self.0.lock();
        let key = parked.next;
        parked.next += 1;
        format.push_str(&format!("\0{key}"));
        let data = std::mem::take(data);
        let Ok(readers) = tx.send(msg) else {
            // Nobody is subscribed, so no earlier reference is left either.
            parked.pixels.clear();
            return false;
        };
        parked.pixels.push_back(Parked { key, readers, data });
        let mut held: usize = parked.pixels.iter().map(|p| p.data.len()).sum();
        while held > PARKED_IMAGE_BYTES && parked.pixels.len() > 1 {
            held -= parked.pixels.pop_front().map_or(0, |p| p.data.len());
        }
        true
    }

    /// Put the pixels back; `None` when they are no longer held. The last
    /// reader takes them.
    fn restore(&self, mut msg: ServerMessage) -> Option<ServerMessage> {
        if let ServerMessage::InlineImage { format, data, .. } = &mut msg {
            if let Some(at) = format.find('\0') {
                let key: u64 = format[at + 1..].parse().ok()?;
                format.truncate(at);
                let mut parked = self.0.lock();
                let at = parked.pixels.iter().position(|p| p.key == key)?;
                let entry = &mut parked.pixels[at];
                entry.readers = entry.readers.saturating_sub(1);
                *data = if entry.readers == 0 {
                    parked.pixels.remove(at)?.data
                } else {
                    entry.data.clone()
                };
            }
        }
        Some(msg)
    }
}

/// How long the input drain waits for the PTY writer mutex before logging
/// that input is waiting; it keeps waiting after the log.
const WRITER_LOCK_WAIT: Duration = Duration::from_secs(1);

/// Get current time as epoch milliseconds
pub(crate) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// =============================================================================
// Session Metrics
// =============================================================================

/// Per-session metrics for observability
pub struct SessionMetrics {
    /// Total messages sent to clients
    pub messages_sent: AtomicUsize,
    /// Total output bytes sent to clients
    pub bytes_sent: AtomicUsize,
    /// Total input bytes received from clients
    pub input_bytes: AtomicUsize,
    /// Total errors encountered
    pub errors: AtomicUsize,
    /// Total messages dropped (e.g., no receivers)
    pub dropped_messages: AtomicUsize,
    /// Last broadcast time (epoch millis)
    pub last_broadcast_time: AtomicU64,
    /// Last client-disconnect time (epoch millis); 0 = no disconnect yet.
    /// Drives the reconnect heuristic for `ptec.streamer.client_reconnects`.
    pub last_disconnect_time: AtomicU64,
}

impl SessionMetrics {
    /// Create new zeroed metrics
    fn new() -> Self {
        Self {
            messages_sent: AtomicUsize::new(0),
            bytes_sent: AtomicUsize::new(0),
            input_bytes: AtomicUsize::new(0),
            errors: AtomicUsize::new(0),
            dropped_messages: AtomicUsize::new(0),
            last_broadcast_time: AtomicU64::new(0),
            last_disconnect_time: AtomicU64::new(0),
        }
    }
}

// =============================================================================
// Session State
// =============================================================================

/// One chunk of pane output queued into a session's output broadcaster
/// (card 01a19ca4): the decoded text plus, when the producer had it, the
/// chunk's damage. A producer without damage information sends
/// [`OutputChunk::plain`]; its chunks carry no damage fields on the wire
/// and a client full-scans — the conservative default.
#[derive(Debug, Clone, Default)]
pub struct OutputChunk {
    /// Decoded text of the output chunk (lossy UTF-8 of the raw bytes).
    pub data: String,
    /// Inclusive viewport row ranges the chunk changed, ascending.
    pub damage: Vec<DamageRange>,
    /// The pane's damage generation after this chunk applied. `Some` marks
    /// the damage authoritative (empty `damage` = no viewport row
    /// changed); `None` = no damage information.
    pub damage_generation: Option<u64>,
    /// A size change, queued in order with the output around it. A chunk
    /// that carries one carries no output.
    pub(crate) resize: Option<(u16, u16)>,
    /// A frame about the pane (mode, title, image, ...), queued in order
    /// with the output that raised it. Such a chunk carries no output, and
    /// is not counted in `output_applied`.
    pub(crate) event: Option<Box<ServerMessage>>,
}

impl OutputChunk {
    /// The terminal changed size here in the output stream.
    pub fn resize(cols: u16, rows: u16) -> Self {
        Self {
            resize: Some((cols, rows)),
            ..Self::plain(String::new())
        }
    }

    /// A pane event at this point in the output stream.
    pub(crate) fn event(msg: ServerMessage) -> Self {
        Self {
            event: Some(Box::new(msg)),
            ..Self::plain(String::new())
        }
    }

    /// A chunk without damage information.
    pub fn plain(data: String) -> Self {
        Self {
            data,
            damage: Vec::new(),
            damage_generation: None,
            resize: None,
            event: None,
        }
    }

    /// A chunk with authoritative damage: generation present even when
    /// `ranges` is empty (which then means "no viewport row changed").
    pub fn with_damage(data: String, generation: u64, ranges: Vec<(u32, u32)>) -> Self {
        Self {
            data,
            damage: ranges
                .into_iter()
                .map(|(start_row, end_row)| DamageRange { start_row, end_row })
                .collect(),
            damage_generation: Some(generation),
            resize: None,
            event: None,
        }
    }

    /// Merge the chunk's damage, keeping just the maximum generation
    /// and the union of overlapping or adjacent inclusive ranges.
    fn merge_into(self, batch: &mut DamageBatch) {
        let Some(generation) = self.damage_generation else {
            *batch = Some(None);
            return;
        };
        let Some((current, ranges)) = batch.get_or_insert_with(|| Some((generation, Vec::new())))
        else {
            return;
        };
        *current = (*current).max(generation);
        if self.damage.is_empty() {
            return;
        }
        if ranges.is_empty() {
            *ranges = self.damage;
        } else {
            ranges.extend(self.damage);
        }
        ranges.sort_unstable_by_key(|r| r.start_row);
        ranges.dedup_by(|next, current| {
            if next.start_row > current.end_row.saturating_add(1) {
                return false;
            }
            current.end_row = current.end_row.max(next.end_row);
            true
        });
    }
}

/// One batch's damage accumulator in [`StreamSessionState::output_broadcaster_loop`]:
/// `None` = nothing accumulated yet; `Some(None)` = poisoned by a chunk
/// without damage information; `Some(Some((generation, ranges)))` = every
/// chunk carried damage.
type DamageBatch = Option<Option<(u64, Vec<DamageRange>)>>;

/// The broadcaster's pending output frame.
#[derive(Default)]
struct OutputBatch {
    buffer: String,
    damage: DamageBatch,
    /// Events that change no screen content; they follow the frame.
    held: Vec<ServerMessage>,
}

/// How long a shutdown waits for output still on its way to the broadcaster.
/// The connection loop sends its own `Shutdown` after 250 ms.
const SHUTDOWN_DRAIN: Duration = Duration::from_millis(150);

/// Whether only the latest of these matters, so one batch keeps one per key.
fn same_state(a: &ServerMessage, b: &ServerMessage) -> bool {
    use ServerMessage as M;
    match (a, b) {
        (M::ModeChanged { mode: a, .. }, M::ModeChanged { mode: b, .. }) => a == b,
        (M::Title { .. }, M::Title { .. }) => true,
        (M::BadgeChanged { .. }, M::BadgeChanged { .. }) => true,
        (M::PointerShapeChanged { .. }, M::PointerShapeChanged { .. }) => true,
        _ => false,
    }
}

/// The one path from a locally owned terminal to a session's broadcaster.
///
/// [`Self::applied`] and [`Self::resize`] only queue, so they can run under
/// the terminal's write lock: queue order is then apply order. [`Self::pump`]
/// sends the queue on and may block.
#[derive(Debug)]
pub struct OutputProducer {
    sender: mpsc::Sender<OutputChunk>,
    /// Shared with the session: see `StreamSessionState::images_hidden`.
    images_hidden: Arc<AtomicBool>,
    /// Shared with the session: see `StreamSessionState::announces_state`.
    announces_state: Arc<AtomicBool>,
    /// Shared with the session: the text queued so far, for a joiner's cut.
    applied: Arc<AtomicU64>,
    state: Mutex<ProducerState>,
    /// Held across a pop and its send, so two pumps cannot reorder.
    pump: Mutex<()>,
}

#[derive(Debug)]
struct ProducerState {
    queue: VecDeque<OutputChunk>,
    decoder: OutputDecoder,
    size: (usize, usize),
}

impl OutputProducer {
    /// Queue the output just applied to the terminal, now `size` large.
    pub fn applied(&self, data: &[u8], size: (usize, usize)) {
        let mut state = self.state.lock();
        if !data.is_empty() {
            let text = state.decoder.decode(data);
            self.push_text(&mut state, text);
        }
        if state.size != size {
            self.push_resize(&mut state, size);
        }
    }

    /// Decode output that no viewer is to get, keeping the character it
    /// cuts in two for what follows.
    #[cfg(any(feature = "python", feature = "python-test"))]
    pub(crate) fn discard(&self, data: &[u8]) {
        let mut state = self.state.lock();
        state.decoder.decode(data);
    }

    /// Queue text the terminal never sees, without waiting. It counts like
    /// the terminal's output: a joiner's cut is a byte offset into the whole
    /// stream. A full queue drops the text.
    #[cfg(any(feature = "python", feature = "python-test"))]
    pub(crate) fn try_inject(
        &self,
        text: String,
    ) -> std::result::Result<(), mpsc::error::TrySendError<()>> {
        let mut state = self.state.lock();
        // Behind what is already counted and not yet sent.
        if !state.queue.is_empty() {
            if self.sender.is_closed() {
                return Err(mpsc::error::TrySendError::Closed(()));
            }
            if self.sender.capacity() == 0 {
                return Err(mpsc::error::TrySendError::Full(()));
            }
            self.push_text(&mut state, text);
            return Ok(());
        }
        let permit = self.sender.try_reserve()?;
        self.applied.fetch_add(text.len() as u64, Ordering::Release);
        permit.send(OutputChunk::plain(text));
        Ok(())
    }

    /// Queue the events `terminal` raised, behind the output that raised
    /// them, then its size if that changed. Call with the terminal locked, so
    /// that no later output gets between, then [`Self::pump`] unlocked.
    pub fn queue_events(&self, terminal: &mut Terminal) {
        self.announces_state.store(true, Ordering::Relaxed);
        let messages: Vec<ServerMessage> = terminal
            .poll_events()
            .into_iter()
            .flat_map(|event| event_messages_locked(terminal, event, None))
            // The size is announced from the terminal: an event's can be stale.
            .filter(|msg| !matches!(msg, ServerMessage::Resize { .. }))
            .collect();
        self.state
            .lock()
            .queue
            .extend(messages.into_iter().map(OutputChunk::event));
        self.applied(&[], terminal.size());
        if !terminal.is_alt_screen_active() && self.images_hidden.swap(false, Ordering::Relaxed) {
            let frames = replay_frames(terminal, None, MAX_CONNECT_REPLAY_BYTES);
            self.state.lock().queue.extend(
                frames
                    .into_iter()
                    .rev()
                    .map(|frame| OutputChunk::event(ServerMessage::from(frame))),
            );
        }
    }

    /// Queue an announcement of `size` even though it did not change.
    pub fn resize(&self, size: (usize, usize)) {
        let mut state = self.state.lock();
        self.push_resize(&mut state, size);
    }

    /// The output ended: a character it cut off is dropped, as the terminal
    /// drops it for the next program.
    pub fn finish(&self) {
        self.state.lock().decoder.reset(&[]);
    }

    fn push_resize(&self, state: &mut ProducerState, size: (usize, usize)) {
        state.size = size;
        self.applied.fetch_add(RESIZE_UNIT, Ordering::Release);
        state
            .queue
            .push_back(OutputChunk::resize(size.0 as u16, size.1 as u16));
    }

    fn push_text(&self, state: &mut ProducerState, text: String) {
        if !text.is_empty() {
            self.applied.fetch_add(text.len() as u64, Ordering::Release);
            state.queue.push_back(OutputChunk::plain(text));
        }
    }

    /// Send everything queued, waiting while the channel is full. Never call
    /// this from an async task or with the terminal locked.
    pub fn pump(&self) {
        let _order = self.pump.lock();
        loop {
            let next = self.state.lock().queue.pop_front();
            let Some(chunk) = next else { break };
            if self.sender.blocking_send(chunk).is_err() {
                self.state.lock().queue.clear();
                break;
            }
        }
    }
}

/// What [`Terminal::eight_bit_st_rewriter`] returns.
type StRewriter = Box<dyn FnMut(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

/// Turns a pane's output into the text a viewer's parser reads the same way,
/// holding the character the last read cut in two.
pub(crate) struct OutputDecoder {
    pending: Vec<u8>,
    /// [`Terminal::eight_bit_st_rewriter`].
    rewrite: StRewriter,
}

impl Default for OutputDecoder {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            rewrite: Terminal::eight_bit_st_rewriter(),
        }
    }
}

impl std::fmt::Debug for OutputDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputDecoder")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl OutputDecoder {
    pub(crate) fn decode(&mut self, data: &[u8]) -> String {
        let rewritten = (self.rewrite)(data);
        let data = rewritten.as_deref().unwrap_or(data);
        if self.pending.is_empty() {
            if let Ok(text) = std::str::from_utf8(data) {
                return text.to_owned();
            }
        }
        self.pending.extend_from_slice(data);
        take_complete_utf8(&mut self.pending)
    }

    /// Drop what is held and start behind `unfinished`, the
    /// [`Terminal::unfinished_sequence`] of the screen the viewers now have.
    pub(crate) fn reset(&mut self, unfinished: &[u8]) {
        *self = Self::default();
        (self.rewrite)(unfinished);
    }

    /// Whether no character is held.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// The character held at the end of the output, as replacement text.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn take_tail(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned()
    }
}

/// Decode all of `pending` except an unfinished sequence at its end.
pub(crate) fn take_complete_utf8(pending: &mut Vec<u8>) -> String {
    let mut end = 0;
    for chunk in pending.utf8_chunks() {
        end += chunk.valid().len();
        let invalid = chunk.invalid();
        // An error at the very end that more bytes could still complete.
        let unfinished = !invalid.is_empty()
            && end + invalid.len() == pending.len()
            && std::str::from_utf8(invalid).is_err_and(|e| e.error_len().is_none());
        if !unfinished {
            end += invalid.len();
        }
    }
    let text = decode_as_parsed(&pending[..end]);
    pending.drain(..end);
    text
}

/// Decode terminal bytes as the parser reads them, which is not lossy UTF-8
/// decoding: a stray byte in 0x80-0x9F is a C1 control it ignores, and every
/// other invalid sequence is one U+FFFD. The exception, 0x9C ending a string,
/// is rewritten before the bytes get here ([`OutputDecoder`]). A viewer fed
/// anything else puts the rest of the line in other columns.
pub(crate) fn decode_as_parsed(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !matches!(chunk.invalid(), [] | [0x80..=0x9F]) {
            text.push('\u{FFFD}');
        }
    }
    text
}

/// What `terminal` has received and its screen does not show: an unfinished
/// escape sequence and an open synchronized update.
fn pending_input(terminal: &Terminal) -> String {
    let mut bytes = terminal.unfinished_sequence();
    if terminal.synchronized_updates() {
        bytes.splice(..0, *b"\x1b[?2026h");
        bytes.extend_from_slice(terminal.synchronized_update_buffer());
    }
    if let Some(rewritten) = Terminal::eight_bit_st_rewriter()(&bytes) {
        bytes = rewritten;
    }
    // An unfinished character is the producer's: it arrives with the rest.
    if let Err(error) = std::str::from_utf8(&bytes) {
        if error.error_len().is_none() {
            bytes.truncate(error.valid_up_to());
        }
    }
    decode_as_parsed(&bytes)
}

/// One resize in the `output_applied` / `output_sent` counts, which hold the
/// number of queued resizes above the text bytes so one atomic read sees both.
pub(crate) const RESIZE_UNIT: u64 = 1 << 40;

/// One accepted input chunk, with what writing it takes once the session is
/// torn down.
pub(crate) struct QueuedInput {
    bytes: Vec<u8>,
    /// The writer attached when the chunk was accepted.
    writer: Option<PtyWriterHandle>,
    /// The pane a workspace-following mirror showed then, and the handle that
    /// names the pane it shows now.
    pane: Option<u32>,
    shown: Option<Arc<Mutex<u32>>>,
    /// Set for an entry that writes nothing and holds the queue for the
    /// holder of an [`InputHold`].
    hold: Option<QueuedHold>,
}

/// The drain's end of an [`InputHold`].
struct QueuedHold {
    /// Taken by a waiting holder alone: one that gave up is skipped.
    turn: std::sync::mpsc::SyncSender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

/// The turn in the session's input queue: the input accepted before it has
/// been written, and what comes later waits until this is dropped or the
/// shown pane changes.
pub(crate) struct InputHold(#[allow(dead_code)] Option<std::sync::mpsc::Sender<()>>);

/// How long `upload_commit` waits for the input sent before it to be written.
pub(crate) const UPLOAD_INPUT_WAIT: Duration = Duration::from_secs(10);

/// How often a held input queue looks whether the shown pane changed.
const HOLD_PANE_CHECK: Duration = Duration::from_millis(100);

/// What opens a full-screen push to a client that may stand inside an
/// unfinished sequence: ESC \ ends a Kitty APC, which would read ESC c as
/// payload.
pub(crate) const SCREEN_RESET: &str = "\x1b\\\x1bc";

/// Whether `data` opens with a full reset.
fn opens_with_reset(data: &str) -> bool {
    data.starts_with(SCREEN_RESET) || data.starts_with("\x1bc")
}

/// The main screen's keyboard state while the alternate screen is shown, to go
/// ahead of a screen restore: it is applied before the restore enters the
/// alternate screen, and leaving it brings it back. Empty otherwise.
pub(crate) fn hidden_keyboard_sequences(terminal: &Terminal) -> String {
    terminal
        .hidden_keyboard_state()
        .map_or_else(String::new, |(stack, flags)| {
            keyboard_push_sequences(newest_keyboard_entries(stack), flags)
        })
}

/// Bounds what one program's pushes can add to a frame.
fn newest_keyboard_entries(stack: &[u16]) -> &[u16] {
    &stack[stack.len().saturating_sub(MAX_REPLAYED_KEYBOARD_ENTRIES)..]
}

/// The protocol state a screen restore leaves to its caller: the keyboard flag
/// stack, so the viewer follows a program's pop, the current flags, and the
/// modes that change what later output does. The web page relies on
/// `CSI > 4 ;` being in every refresh, so it is written even when it is 0.
pub(crate) fn keyboard_state_sequences(terminal: &Terminal) -> String {
    let newest = newest_keyboard_entries(terminal.keyboard_stack());
    let mut out = keyboard_push_sequences(newest, terminal.keyboard_flags());
    out.push_str(&format!("\x1b[>4;{}m", terminal.modify_other_keys_mode()));
    // Only when on: every frame that carries this follows a reset.
    if terminal.sixel_display_mode() {
        out.push_str("\x1b[?80h");
    }
    if terminal.attribute_change_extent_is_stream() {
        out.push_str("\x1b[1*x");
    }
    out
}

const MAX_REPLAYED_KEYBOARD_ENTRIES: usize = 16;

/// Where one viewer's subscription stood: the session's broadcast count and
/// the messages its receiver held.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutputPosition {
    sent: u64,
    queued: usize,
}

/// The output text a joining viewer's snapshot already holds, still to
/// arrive on its subscription. [`StreamSessionState::join_output`] sizes it;
/// [`OutputCut::apply`] drops it from the head of the stream so the first
/// streamed byte follows the snapshot's last byte exactly.
#[derive(Debug, Default)]
pub(crate) struct OutputCut {
    skip: u64,
    /// Resizes still to arrive that the snapshot's size already reflects.
    resizes: u64,
    /// Messages already in the viewer's receiver when the snapshot was
    /// taken: their output and resizes are all in it. They come first.
    queued: usize,
    /// The part of an escape sequence the snapshot's terminal has received
    /// and its screen does not show; it leads the next output delivered.
    prefix: String,
    /// Where the image references on this subscription find their pixels.
    images: Arc<ImageStore>,
}

impl OutputCut {
    /// Pass `msg` through, minus the covered head of an `Output` frame. A
    /// trimmed frame loses its damage fields (the client full-scans); a
    /// frame the snapshot covers whole is dropped.
    pub(crate) fn apply(&mut self, msg: ServerMessage) -> Option<ServerMessage> {
        let msg = self.cut(msg)?;
        let msg = self.images.restore(msg)?;
        // A full reset replaces the screen, and inside an unfinished APC it
        // would be read as payload.
        if matches!(&msg, ServerMessage::Output { data, .. } if opens_with_reset(data)) {
            self.prefix.clear();
        }
        match msg {
            ServerMessage::Output { ref data, .. }
                if !self.prefix.is_empty() && !data.is_empty() =>
            {
                let mut text = std::mem::take(&mut self.prefix);
                text.push_str(data);
                Some(ServerMessage::output_with_damage(text, None, Vec::new()))
            }
            msg => Some(msg),
        }
    }

    fn cut(&mut self, msg: ServerMessage) -> Option<ServerMessage> {
        if self.queued > 0 {
            self.queued -= 1;
            let covered = matches!(
                msg,
                ServerMessage::Output { .. } | ServerMessage::Resize { .. }
            );
            return (!covered).then_some(msg);
        }
        if self.resizes > 0 && matches!(msg, ServerMessage::Resize { .. }) {
            self.resizes -= 1;
            return None;
        }
        if self.skip == 0 {
            return Some(msg);
        }
        let ServerMessage::Output { data, .. } = &msg else {
            return Some(msg);
        };
        let skip = usize::try_from(self.skip).unwrap_or(usize::MAX);
        if data.len() <= skip {
            self.skip -= data.len() as u64;
            return None;
        }
        let mut at = skip;
        while !data.is_char_boundary(at) {
            at += 1;
        }
        self.skip = 0;
        Some(ServerMessage::output_with_damage(
            data[at..].to_string(),
            None,
            Vec::new(),
        ))
    }
}

/// Per-session state extracted from StreamingServer for multi-session support
pub struct StreamSessionState {
    /// Unique session identifier
    pub id: String,
    /// Terminal instance for this session
    pub terminal: Arc<RwLock<Terminal>>,
    /// Images were replayed to a viewer while the alternate screen was up,
    /// so it lacks the main screen's and gets them when that returns.
    images_hidden: Arc<AtomicBool>,
    /// A producer announces the terminal's title, badge and pointer shape, so
    /// a lag resync repeats them. An embedder that announces them by hand may
    /// hold values the terminal does not.
    announces_state: Arc<AtomicBool>,
    /// Broadcast channel for sending output to all clients in this session
    pub(crate) broadcast_tx: broadcast::Sender<ServerMessage>,
    /// Channel for sending output data into the broadcaster loop (bounded for backpressure)
    pub(crate) output_tx: mpsc::Sender<OutputChunk>,
    /// Receiver end of the output channel (consumed by broadcaster loop)
    pub(crate) output_rx: Arc<tokio::sync::Mutex<mpsc::Receiver<OutputChunk>>>,
    /// PTY writer for sending client input (optional, only set if PTY is available)
    pub(crate) pty_writer: RwLock<Option<PtyWriterHandle>>,
    /// Serialized PTY input path (QA-110): every input-bearing client
    /// message enqueues bytes here; one blocking drain task (spawned on
    /// first use) owns all PTY writes, so channel order is byte order on
    /// the PTY. `None` until the first input after PTY attach.
    ///
    /// Bounded (QA-131): [`Self::queued_input_bytes`] caps the total size
    /// of the queued chunks, so a client feeding a child that never reads
    /// stdin drops input instead of growing session memory without limit.
    pub(crate) pty_input_tx: RwLock<Option<std::sync::mpsc::Sender<QueuedInput>>>,
    /// How long `upload_commit` waits for its turn in the input queue.
    #[cfg(test)]
    pub(crate) upload_input_wait: parking_lot::Mutex<Duration>,
    /// Holds queued so far, for a test to wait on.
    #[cfg(test)]
    pub(crate) queued_input_holds: std::sync::atomic::AtomicUsize,
    /// Bytes currently sitting in the PTY input queue (QA-131), plus
    /// [`INPUT_CHUNK_OVERHEAD`] per chunk. Counted up by
    /// [`Self::enqueue_pty_input`], down by the drain task as it takes
    /// each chunk.
    queued_input_bytes: AtomicUsize,
    /// Last `debug_error!` about a dropped PTY input chunk, epoch millis —
    /// drops are logged at most once per second so a sustained overflow
    /// cannot flood the log.
    last_input_drop_log_ms: AtomicU64,
    /// [`Self::shutdown`] has run: a write that fails from here on is input
    /// that the teardown dropped.
    shut_down: AtomicBool,
    /// Channel for sending resize requests
    pub(crate) resize_tx: mpsc::UnboundedSender<(u16, u16)>,
    /// Receiver for resize requests
    pub(crate) resize_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>>,
    /// Number of clients connected to this session
    pub(crate) client_count: AtomicUsize,
    /// Presence is session-scoped and excludes mirror control connections.
    viewers: parking_lot::Mutex<std::collections::BTreeMap<uuid::Uuid, String>>,
    mux_viewers: parking_lot::Mutex<Vec<String>>,
    /// `viewer_identity` changes each present viewer has used.
    identity_changes: parking_lot::Mutex<BTreeMap<uuid::Uuid, u8>>,
    /// Pixels behind the image references in the broadcast ring.
    images: Arc<ImageStore>,
    /// The cell-border features each present viewer declared it can draw
    /// (`cell_border_support`). The session advertises the protocol while
    /// this holds any entry (plan D13).
    cell_border_viewers: parking_lot::Mutex<BTreeMap<uuid::Uuid, CellBorderFeatures>>,
    /// What the session's border update stream has told its viewers.
    border_stream: parking_lot::Mutex<BorderStream>,
    pane_size_status: parking_lot::RwLock<Option<ServerMessage>>,
    /// The mirrored pane's process lifecycle (`pane_process_state`), kept
    /// current by the mux mirror so a connecting viewer reads the state
    /// without waiting for the next transition. `None` for direct-PTY
    /// sessions and pre-transition mirrors.
    pane_process_status: parking_lot::RwLock<Option<ServerMessage>>,
    /// When the last client disconnected (for idle timeout)
    pub(crate) last_client_disconnect: parking_lot::RwLock<Option<tokio::time::Instant>>,
    /// When this session was created (Unix epoch seconds)
    created_at: u64,
    /// Shutdown signal for this session's broadcaster loop
    pub(crate) shutdown: Arc<tokio::sync::Notify>,
    /// The `Shutdown` still to be sent: its reason, and the `output_applied`
    /// count that goes ahead of it.
    pending_shutdown: Mutex<Option<(String, Option<u64>)>>,
    /// The reason of the `Shutdown` once broadcast. Held across that
    /// broadcast and across a viewer's subscribe, so a viewer either
    /// subscribes ahead of it or reads it here.
    sent_shutdown: Mutex<Option<String>>,
    /// The broadcaster's pending frame. It takes each chunk off the queue
    /// under this lock, so an empty queue and batch mean nothing is on its way.
    output_batch: Mutex<OutputBatch>,
    /// Optional theme for this session
    pub(crate) theme: RwLock<Option<ThemeInfo>>,
    /// Whether to send initial screen content on connect
    pub(crate) send_initial_screen: bool,
    /// Graphics-id -> pane attribution shared with a mux mirror factory:
    /// `build_connect_message` stamps each replayed `Connected.graphics`
    /// frame with its pane. `None` for direct-PTY sessions.
    pub(crate) graphics_panes: RwLock<Option<GraphicsPaneMap>>,
    /// Current pane of a workspace-active mirror, shared by its factory
    /// (`follows_active` links only) so `build_connect_message` reports the
    /// resolved `pane-N` as `Connected.session_id` — a client dialing
    /// `?session=workspace-active` learns which pane landed without a
    /// control round-trip. Retargets write this mutex (`set_target`), so a
    /// later handshake names the pane being mirrored right now. `None` for
    /// every other session: the requested id echoes verbatim.
    pub(crate) connected_pane: RwLock<Option<Arc<Mutex<u32>>>>,
    /// The pane's cwd and OSC 7 hostname as a mux mirror factory pushed
    /// them (attach pane-info row, kept current by the drain loop — card
    /// 01a1ce6a). `Connected.cwd` falls back to it when the session's
    /// terminal has no OSC 7 cwd of its own. `None` for direct-PTY
    /// sessions and mux sessions whose daemon predates the pane-info cwd
    /// tokens.
    pub(crate) mux_cwd: Mutex<Option<(String, Option<String>)>>,
    /// The daemon behind this session takes an upload's drop cell. A mirror
    /// does not outlive its daemon connection, so this cannot go stale.
    pub(crate) drop_cells: AtomicBool,
    /// Cumulative output text the producer has applied to `terminal`,
    /// advanced under the terminal's write lock so a snapshot read under
    /// that lock sees it exact. `None` for sessions whose producer does not
    /// keep it (direct-PTY): their joiners get no cut.
    pub(crate) output_applied: RwLock<Option<Arc<AtomicU64>>>,
    /// Cumulative output text the broadcaster has put on `broadcast_tx`.
    /// Held across the send, so a subscriber that locks it learns the
    /// stream offset its first frame starts at.
    output_sent: Mutex<u64>,
    /// ST-003 (adversarial round 1): the connection that owns the
    /// session's in-progress client upload — the one `upload_started` was
    /// sent to. `upload_chunk`/`upload_commit`/`upload_abort` from any
    /// other connection are refused, so a second viewer of the pane cannot
    /// feed bytes into, or seal, another viewer's staged file. `None`
    /// between uploads.
    upload_owner: parking_lot::Mutex<Option<UploadClaim>>,
    /// One permit: the session's turn at building a whole-history reply.
    pub(crate) snapshot_turn: Arc<tokio::sync::Semaphore>,
    /// Per-session metrics
    pub metrics: SessionMetrics,
}

/// The session's claim on its one in-progress upload.
#[derive(Clone, Copy)]
struct UploadClaim {
    owner: uuid::Uuid,
    began: std::time::Instant,
    last_chunk: std::time::Instant,
}

impl UploadClaim {
    fn new(owner: uuid::Uuid) -> Self {
        let now = std::time::Instant::now();
        Self {
            owner,
            began: now,
            last_chunk: now,
        }
    }

    /// Whether the daemon has dropped the upload by `now`.
    fn expired(&self, now: std::time::Instant) -> bool {
        use crate::streaming::protocol::{UPLOAD_CLAIM_IDLE_TIMEOUT, UPLOAD_CLAIM_TOTAL_TIMEOUT};
        now.duration_since(self.last_chunk) > UPLOAD_CLAIM_IDLE_TIMEOUT
            || now.duration_since(self.began) > UPLOAD_CLAIM_TOTAL_TIMEOUT
    }
}

/// How [`StreamSessionState::claim_upload`] got the claim.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UploadClaimed {
    Free,
    /// It replaced an expired claim, whose upload the pipe may still hold.
    TakenOver,
}

/// The theme made of the colours configured on `terminal`, if any are.
fn terminal_theme(terminal: &Terminal) -> Option<ThemeInfo> {
    let (foreground, background, palette) = terminal.configured_colors()?;
    Some(ThemeInfo {
        name: "terminal".to_string(),
        background,
        foreground,
        normal: std::array::from_fn(|i| palette[i]),
        bright: std::array::from_fn(|i| palette[i + 8]),
    })
}

/// Puts default tab stops back after a reset: our terminal keeps custom ones
/// across RIS, and a restore sequence names only stops that differ.
pub(crate) fn default_tab_stops(cols: usize) -> String {
    let stops: String = (0..cols)
        .step_by(8)
        .map(|col| format!("\x1b[{}G\x1bH", col + 1))
        .collect();
    format!("\x1b[3g{stops}\r")
}

impl StreamSessionState {
    /// Create a new session state
    pub fn new(
        id: String,
        terminal: Arc<RwLock<Terminal>>,
        theme: Option<ThemeInfo>,
        send_initial_screen: bool,
    ) -> Self {
        let (output_tx, output_rx) = mpsc::channel(1000);
        let (broadcast_tx, _) = broadcast::channel(100);
        let (resize_tx, resize_rx) = mpsc::unbounded_channel();

        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        Self {
            id,
            terminal,
            broadcast_tx,
            output_tx,
            output_rx: Arc::new(tokio::sync::Mutex::new(output_rx)),
            pty_writer: RwLock::new(None),
            pty_input_tx: RwLock::new(None),
            #[cfg(test)]
            queued_input_holds: Default::default(),
            #[cfg(test)]
            upload_input_wait: parking_lot::Mutex::new(UPLOAD_INPUT_WAIT),
            queued_input_bytes: AtomicUsize::new(0),
            last_input_drop_log_ms: AtomicU64::new(0),
            shut_down: AtomicBool::new(false),
            resize_tx,
            resize_rx: Arc::new(tokio::sync::Mutex::new(resize_rx)),
            client_count: AtomicUsize::new(0),
            viewers: parking_lot::Mutex::new(std::collections::BTreeMap::new()),
            mux_viewers: parking_lot::Mutex::new(Vec::new()),
            identity_changes: Default::default(),
            images: Default::default(),
            cell_border_viewers: parking_lot::Mutex::new(BTreeMap::new()),
            border_stream: parking_lot::Mutex::new(BorderStream::default()),
            pane_size_status: parking_lot::RwLock::new(None),
            pane_process_status: parking_lot::RwLock::new(None),
            last_client_disconnect: parking_lot::RwLock::new(None),
            created_at,
            shutdown: Arc::new(tokio::sync::Notify::new()),
            theme: RwLock::new(theme),
            send_initial_screen,
            graphics_panes: RwLock::new(None),
            images_hidden: Arc::default(),
            announces_state: Arc::default(),
            connected_pane: RwLock::new(None),
            mux_cwd: Mutex::new(None),
            drop_cells: AtomicBool::new(false),
            output_applied: RwLock::new(None),
            output_sent: Mutex::new(0),
            pending_shutdown: Mutex::new(None),
            sent_shutdown: Mutex::new(None),
            output_batch: Mutex::default(),
            upload_owner: parking_lot::Mutex::new(None),
            snapshot_turn: Arc::new(tokio::sync::Semaphore::new(1)),
            metrics: SessionMetrics::new(),
        }
    }

    /// Try to claim the session's single in-progress upload for
    /// `client_id` (ST-003). `None` while a live claim is held, by this
    /// connection or another; an expired one is replaced.
    pub(crate) fn claim_upload(&self, client_id: uuid::Uuid) -> Option<UploadClaimed> {
        let mut claim = self.upload_owner.lock();
        let claimed = match *claim {
            Some(held) if !held.expired(std::time::Instant::now()) => return None,
            Some(_) => UploadClaimed::TakenOver,
            None => UploadClaimed::Free,
        };
        *claim = Some(UploadClaim::new(client_id));
        Some(claimed)
    }

    /// Whether `client_id` holds the claim, restarting its idle time if so.
    /// One step, so another begin cannot take the claim over between the
    /// check and the verb it admits.
    pub(crate) fn touch_upload(&self, client_id: uuid::Uuid) -> bool {
        match self.upload_owner.lock().as_mut() {
            Some(claim) if claim.owner == client_id => {
                claim.last_chunk = std::time::Instant::now();
                true
            }
            _ => false,
        }
    }

    /// The daemon answered `client_id`'s begin.
    /// The daemon's idle limit runs from that answer, so the claim's age does
    /// too. A claim that is gone or another's stays as it is.
    pub(crate) fn upload_opened(&self, client_id: uuid::Uuid) {
        let mut claim = self.upload_owner.lock();
        if claim.is_some_and(|held| held.owner == client_id) {
            *claim = Some(UploadClaim::new(client_id));
        }
    }

    /// Release the upload claim if `client_id` holds it: a settled (or
    /// failed) begin/commit/abort, or the owner's disconnect.
    pub(crate) fn release_upload(&self, client_id: uuid::Uuid) {
        let mut claim = self.upload_owner.lock();
        if claim.is_some_and(|held| held.owner == client_id) {
            *claim = None;
        }
    }

    /// The connection that owns the session's in-progress upload, if any.
    pub(crate) fn upload_owner(&self) -> Option<uuid::Uuid> {
        self.upload_owner.lock().map(|claim| claim.owner)
    }

    /// Register a connected client in the viewer set and broadcast the new
    /// presence to the session. Called from the WS handshake on connect.
    pub(crate) fn viewer_join(&self, id: uuid::Uuid, kind: &str) {
        self.viewers.lock().insert(id, kind.to_string());
        let _ = self.broadcast_tx.send(self.viewer_presence());
    }

    /// Drop a disconnected client from the viewer set and broadcast the new
    /// presence. Called by `ViewerGuard` on session teardown.
    pub(crate) fn viewer_leave(&self, id: uuid::Uuid) {
        self.viewers.lock().remove(&id);
        self.identity_changes.lock().remove(&id);
        if self.cell_border_viewers.lock().remove(&id).is_some() {
            self.apply_cell_border_gate();
        }
        let _ = self.broadcast_tx.send(self.viewer_presence());
    }

    /// Re-identify an already-present viewer as `kind`. Only `web` and
    /// `mobile` are accepted — an absent id or an `attach` kind is ignored,
    /// since attach identity is authoritative from the mux mirror, not
    /// from client self-reporting.
    pub(crate) fn viewer_identity(&self, id: uuid::Uuid, kind: &str) {
        // Every change broadcasts presence to all viewers, so an unchanged
        // one sends nothing and one connection gets only a few.
        let changes = self
            .viewers
            .lock()
            .get(&id)
            .is_some_and(|current| current != kind);
        if !matches!(kind, "web" | "mobile") || !changes {
            return;
        }
        {
            let mut counts = self.identity_changes.lock();
            let count = counts.entry(id).or_insert(0);
            if *count >= MAX_IDENTITY_CHANGES {
                return;
            }
            *count += 1;
        }
        self.viewer_join(id, kind);
    }

    /// Record which cell-border features a present viewer can draw
    /// (`cell_border_support`), then re-evaluate the session's advertisement.
    /// An absent viewer is ignored, like `viewer_identity`; an empty or
    /// unknown-only feature list withdraws the viewer's declaration.
    /// Returns whether this call is a fresh declaration — the viewer was
    /// undeclared and now declares — so the server can answer it with the
    /// session's border snapshot.
    pub(crate) fn viewer_cell_border_support(&self, id: uuid::Uuid, features: &str) -> bool {
        if features.len() > MAX_CELL_BORDER_FEATURES_BYTES {
            crate::debug_error!(
                "STREAMING",
                "Dropping {}-byte cell_border_support declaration on session {}",
                features.len(),
                self.id
            );
            return false;
        }
        let present = self.viewers.lock().contains_key(&id);
        if !present {
            return false;
        }
        let features: CellBorderFeatures = features.parse().unwrap_or_default();
        let mut declared = self.cell_border_viewers.lock();
        let newly = match features.is_empty() {
            true => {
                declared.remove(&id);
                false
            }
            false => declared.insert(id, features).is_none(),
        };
        drop(declared);
        self.apply_cell_border_gate();
        newly
    }

    /// Whether the present viewer `id` declared cell-border support.
    pub(crate) fn viewer_declares_cell_borders(&self, id: uuid::Uuid) -> bool {
        self.viewers.lock().contains_key(&id) && self.cell_border_viewers.lock().contains_key(&id)
    }

    /// The border snapshot for a viewer: `None` when the session holds no
    /// borders.
    pub(crate) fn border_snapshot_message(&self) -> Option<ServerMessage> {
        Self::border_snapshot_message_locked(&self.terminal.read())
    }

    /// The border snapshot of a locked terminal as a frame: `None` when it
    /// holds no borders.
    pub(crate) fn border_snapshot_message_locked(terminal: &Terminal) -> Option<ServerMessage> {
        Self::border_snapshot_locked(terminal)
            .map(|CellBorderUpdate { sets, rows }| ServerMessage::cell_borders(sets, rows))
    }

    /// The border snapshot of a locked terminal: `None` when it holds no
    /// borders.
    pub(crate) fn border_snapshot_locked(terminal: &Terminal) -> Option<CellBorderUpdate> {
        holds_borders(terminal).then(|| snapshot(terminal))
    }

    /// Apply the one gating rule (plan D13): the terminal advertises the
    /// protocol while any present viewer can draw borders, with the features
    /// every declaring viewer can draw, and withdraws the advertisement when
    /// none does. Storing, once enabled, stays enabled: the state stays
    /// faithful to an application that detected support earlier, so a viewer
    /// joining later sees the application's borders rather than a stub of
    /// them.
    fn apply_cell_border_gate(&self) {
        // A mirror only stores borders. Its drain reports the live viewer
        // intersection to the daemon, which owns the application-facing PTY.
        if self.graphics_panes.read().is_some() {
            return;
        }
        let common = self.viewer_cell_border_features();
        let mut terminal = self.terminal.write();
        terminal.set_cell_border_features(common);
    }

    pub(super) fn viewer_cell_border_features(&self) -> Option<CellBorderFeatures> {
        let present = self.viewers.lock();
        let declared = self.cell_border_viewers.lock();
        let mut common: Option<CellBorderFeatures> = None;
        for (id, features) in declared.iter() {
            if !present.contains_key(id) {
                continue;
            }
            common = Some(match common {
                None => *features,
                Some(so_far) => so_far & *features,
            });
        }
        common
    }

    /// Build the `ViewerPresence` message: this session's own viewers merged
    /// with the mirror's viewer list, sorted, formatted `kind:id`.
    pub(crate) fn viewer_presence(&self) -> ServerMessage {
        let mut viewers = self.mux_viewers.lock().clone();
        viewers.extend(
            self.viewers
                .lock()
                .iter()
                .map(|(id, kind)| format!("{kind}:{id}")),
        );
        viewers.sort();
        ServerMessage::ViewerPresence {
            count: viewers.len() as u32,
            viewers,
        }
    }

    /// Fold the mirror's reconciled pane size and viewer list into the
    /// session, broadcasting each only when it changed.
    // Only the mux-gated mirror reconciler calls this; the streaming-only
    // build otherwise lints the method as dead (same shape as parse_titles_output).
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn update_mux_status(&self, size: ServerMessage, viewers: Vec<String>) {
        let mut status = self.pane_size_status.write();
        let unchanged = matches!((status.as_ref(), &size),
            (Some(ServerMessage::PaneSizeStatus { cols: a, rows: b, column_viewer: c, row_viewer: d }),
             ServerMessage::PaneSizeStatus { cols, rows, column_viewer, row_viewer })
             if a == cols && b == rows && c == column_viewer && d == row_viewer);
        if !unchanged {
            *status = Some(size.clone());
            let _ = self.broadcast_tx.send(size);
        }
        drop(status);
        let mut previous = self.mux_viewers.lock();
        if *previous != viewers {
            *previous = viewers;
            drop(previous);
            let _ = self.broadcast_tx.send(self.viewer_presence());
        }
    }

    /// The last pane-size status folded in by `update_mux_status`, if any;
    /// `None` until the mirror reports one.
    pub(crate) fn pane_size_status(&self) -> Option<ServerMessage> {
        self.pane_size_status.read().clone()
    }

    /// Record the pane's cwd and its OSC 7 hostname (card 01a1ce6a).
    /// `Connected.cwd` falls back to this when the session's terminal has
    /// no OSC 7 cwd of its own; a later `record_cwd` keeps it current so
    /// even the first client connecting after a `cd` sees the pane's new
    /// directory in the handshake.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn update_mux_cwd(&self, cwd: String, host: Option<String>) {
        *self.mux_cwd.lock() = Some((cwd, host));
    }

    /// The mirrored pane has no known directory: stop naming the last one.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn clear_mux_cwd(&self) {
        *self.mux_cwd.lock() = None;
    }

    /// Record the pane's process lifecycle and broadcast it to the
    /// session's viewers when it changed. A `pane_id` change alone (a
    /// workspace-active retarget landing on a same-state pane) counts as
    /// a change, so a retargeted viewer's stored state names the pane
    /// being mirrored now.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn update_pane_process(&self, msg: ServerMessage) {
        let mut status = self.pane_process_status.write();
        let unchanged = matches!(
            (status.as_ref(), &msg),
            (
                Some(ServerMessage::PaneProcessState {
                    pane_id: a,
                    state: b,
                    exit_code: c,
                }),
                ServerMessage::PaneProcessState {
                    pane_id,
                    state,
                    exit_code,
                }
            ) if a == pane_id && b == state && c == exit_code
        );
        if !unchanged {
            *status = Some(msg.clone());
            let _ = self.broadcast_tx.send(msg);
        }
    }

    /// The current pane process lifecycle for the connect handshake's
    /// initial burst.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) fn pane_process_status(&self) -> Option<ServerMessage> {
        self.pane_process_status.read().clone()
    }

    /// Try to add a client to this session. Returns true if successful.
    /// When `max_per_session > 0`, uses CAS loop to enforce the limit atomically.
    pub fn try_add_client(&self, max_per_session: usize) -> bool {
        if max_per_session == 0 {
            self.client_count.fetch_add(1, Ordering::SeqCst);
            return true;
        }
        loop {
            let current = self.client_count.load(Ordering::Relaxed);
            if current >= max_per_session {
                return false;
            }
            if self
                .client_count
                .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                return true;
            }
        }
    }

    /// Remove a client from this session.
    pub fn remove_client(&self) {
        let prev = self.client_count.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            // Was the last client - record disconnect time
            *self.last_client_disconnect.write() = Some(tokio::time::Instant::now());
        }
    }

    /// Build a Connected message from current terminal state.
    ///
    /// The `initial_screen` payload (when `send_initial_screen` is set) is
    /// the screen-restore encoding — main-screen scrollback first, then the
    /// styled visible screen with cursor and modes — so a late joiner
    /// replays history above the live screen (card 01a0efb2). The mux-backed
    /// factory seeds its mirrors from `refresh-client`, which carries the
    /// same shape, so a mux-pane session hands over its whole history too.
    ///
    /// Graphics already on screen replay through `Connected.graphics`: every
    /// store graphic becomes a cap-checked frame (oversize logged and
    /// skipped) carrying its cell position, so a late joiner renders the
    /// images it missed. Mux-backed sessions stamp each frame with its
    /// pane (the mirror factory's side map, keyed by graphics id; a
    /// `workspace-active` re-seed retags the entries it replaces);
    /// direct-PTY sessions replay untagged. A workspace-active dial's
    /// `session_id` is the resolved `pane-N` of the pane being mirrored at
    /// handshake time, not the sentinel; every other id echoes verbatim.
    /// The replay itself is bounded
    /// twice over (SECURITY.md's caps table): NEWEST graphics seed first —
    /// the ones likeliest still on screen — and the walk stops at the
    /// first frame that would bust the frame count or the aggregate byte
    /// budget; the skipped tail is logged, never truncated.
    ///
    /// `allow_pane_create` is the server's `allow_pane_create` config flag
    /// (streamer CLI `--allow-pane-create`). `Connected.pane_create_allowed`
    /// is set to `Some(allow_pane_create && !readonly)` — mirroring the
    /// `handle_pane_create` refusal ladder — so a client knows before its
    /// first request whether `PaneCreateRequest` can succeed. A plain
    /// builder-built `Connected` leaves the field `None` (absent on the
    /// wire): how old servers degrade.
    pub fn build_connect_message(
        &self,
        client_id: &str,
        readonly: bool,
        allow_pane_create: bool,
    ) -> ServerMessage {
        self.connect_message_at(client_id, readonly, allow_pane_create)
            .0
    }

    /// The directory a viewer is told, with its OSC 7 host and SEC-128
    /// locality: the session terminal's own OSC 7 state first, else the mux
    /// factory's daemon-known pane path (card 01a1ce6a criterion 1 — a
    /// mirror's screen replay rarely carries an OSC 7). A cwd with no host is
    /// local by construction.
    fn directory_locked(
        &self,
        terminal: &Terminal,
    ) -> (Option<String>, Option<String>, Option<bool>) {
        let (cwd, host) = match terminal.current_directory() {
            Some(cwd) => (
                cwd.to_string(),
                terminal.shell_integration().hostname().map(str::to_string),
            ),
            None => match &*self.mux_cwd.lock() {
                Some(known) => known.clone(),
                None => return (None, None, None),
            },
        };
        let local = par_term_emu_core::shell_integration::osc7_host_is_local(host.as_deref());
        (Some(cwd), host, Some(local))
    }

    /// [`Self::build_connect_message`] plus the producer's applied-output
    /// offset read under the same terminal lock as the snapshot.
    fn connect_message_at(
        &self,
        client_id: &str,
        readonly: bool,
        allow_pane_create: bool,
    ) -> (ServerMessage, Option<u64>, String) {
        let terminal = self.terminal.read();
        let applied = self
            .output_applied
            .read()
            .as_ref()
            .map(|applied| applied.load(Ordering::Acquire));
        let (cols, rows) = terminal.size();
        let pending = pending_input(&terminal);

        // One frame holds the borders, the images and the screen, and the
        // decoder limits it. The visible screen goes first, then the images;
        // history gets what is left (STREAMSTATE-06).
        let mut borders = Self::border_snapshot_locked(&terminal);
        if let Some(update) = &mut borders {
            if border_bytes(update) > FRAME_BUDGET / 4 {
                update.rows.retain(|row| row.row >= 0);
            }
        }
        let room = FRAME_BUDGET.saturating_sub(borders.as_ref().map_or(0, border_bytes));
        // A client may reuse a reset terminal, which keeps its tab stops.
        let screen = self.send_initial_screen.then(|| {
            let prefix = default_tab_stops(cols) + &hidden_keyboard_sequences(&terminal);
            prefix + "\0" + &terminal.export_screen_restore_sequence()
        });
        let colors = screen.as_ref().map_or_else(String::new, |_| {
            terminal.program_color_sequences() + &keyboard_state_sequences(&terminal)
        });
        let split = screen.as_deref().and_then(|s| s.split_once('\0'));
        let visible = split.map_or(0, |(tabs, restore)| {
            tabs.len() + restore.len() + colors.len() - (history_cut(restore, 0) - 3)
        });
        let graphics = self.graphics_replay(&terminal, room.saturating_sub(visible));
        let image_bytes: usize = graphics.iter().map(|g| g.data.len() + 128).sum();
        let initial_screen = split.map(|(tabs, restore)| {
            let limit = room.saturating_sub(image_bytes + tabs.len() + colors.len());
            tabs.to_string() + &trim_history(restore.to_string(), limit) + &colors
        });

        let badge = terminal.evaluate_badge();
        let faint_alpha = Some(terminal.faint_text_alpha());
        let (cwd, cwd_hostname, cwd_is_local) = self.directory_locked(&terminal);
        let mok_mode = Some(terminal.modify_other_keys_mode() as u32);

        let handshake_id = match &*self.connected_pane.read() {
            Some(pane) => format!("pane-{}", *pane.lock()),
            None => self.id.clone(),
        };

        let message = ServerMessage::connected_builder(cols as u16, rows as u16, handshake_id)
            .initial_screen(initial_screen)
            // Without one of its own the session takes the colours its
            // host configured on the terminal.
            .theme(
                self.theme
                    .read()
                    .clone()
                    .or_else(|| terminal_theme(&terminal)),
            )
            .badge(badge)
            .faint_text_alpha(faint_alpha)
            .cwd(cwd)
            .cwd_hostname(cwd_hostname)
            .cwd_is_local(cwd_is_local)
            .modify_other_keys(mok_mode)
            .client_id(Some(client_id.to_string()))
            .readonly(Some(readonly))
            .pointer_shape(terminal.pointer_shape().map(str::to_string))
            .graphics(graphics)
            .pane_create_allowed(Some(allow_pane_create && !readonly))
            // ENH-045: the session terminal's own resize mode — a
            // mirroring client gates its reflow on this to stay in
            // lockstep (mux panes under [daemon] xterm-resize-reflow).
            .pane_resize_reflow(Some(terminal.xterm_resize()))
            // The borders of `initial_screen`, read under the same lock
            // as the screen; absent when the session holds none.
            .cell_borders(borders)
            .drop_cell_supported(Some(self.drop_cells.load(Ordering::Relaxed) && !readonly))
            .build();
        (message, applied, pending)
    }

    /// Open a viewer's view of the session: subscribe to the broadcast, then
    /// snapshot the terminal. The snapshot runs ahead of the broadcast (the
    /// producer applies a chunk to the terminal before the broadcaster
    /// batches and sends it), so the returned [`OutputCut`] drops the first
    /// frames' text the snapshot already holds. Subscribing first means
    /// nothing applied after the snapshot can be missing from the stream.
    /// A viewer that joins after the `Shutdown` was broadcast gets a receiver
    /// holding only that message.
    pub(crate) fn join_output(
        &self,
        client_id: &str,
        readonly: bool,
        allow_pane_create: bool,
    ) -> (ServerMessage, broadcast::Receiver<ServerMessage>, OutputCut) {
        let (rx, sent) = {
            let sent = self.output_sent.lock();
            let ended = self.sent_shutdown.lock();
            let rx = match ended.as_ref() {
                Some(reason) => {
                    let (tx, rx) = broadcast::channel(1);
                    let _ = tx.send(ServerMessage::shutdown(reason.clone()));
                    rx
                }
                None => self.broadcast_tx.subscribe(),
            };
            (rx, *sent)
        };
        let (connect, applied, pending) =
            self.connect_message_at(client_id, readonly, allow_pane_create);
        // Without a count the stream does not line up with the snapshot.
        let prefix = applied.map(|_| pending).unwrap_or_default();
        // The counts wrap, so only their difference means anything; a
        // negative one (output sent without being counted) cuts nothing.
        let covered = applied
            .map(|applied| applied.wrapping_sub(sent))
            .filter(|&covered| covered <= u64::MAX / 2)
            .unwrap_or(0);
        let cut = OutputCut {
            skip: covered % RESIZE_UNIT,
            resizes: covered / RESIZE_UNIT,
            queued: 0,
            prefix,
            images: Arc::clone(&self.images),
        };
        (connect, rx, cut)
    }

    /// Snapshot the terminal again for a viewer that keeps its subscription
    /// `rx` (a refresh, a lag resync), with the cut that replaces its old
    /// one: everything already in `rx`, then the output applied but not yet
    /// broadcast. `snapshot` runs under the terminal lock.
    ///
    /// The broadcast position is read first, so nothing sent in between can
    /// be lost. A receiver that has lagged reports more than it holds, and
    /// its next `recv` fails with `Lagged`, which replaces this cut.
    #[cfg(test)]
    pub(crate) fn resnapshot<T>(
        &self,
        rx: &broadcast::Receiver<ServerMessage>,
        snapshot: impl FnOnce(&Terminal) -> T,
    ) -> (T, OutputCut) {
        self.resnapshot_at(self.output_position(rx), snapshot)
    }

    /// Where the subscription `rx` stands, for [`Self::resnapshot_at`].
    pub(crate) fn output_position(
        &self,
        rx: &broadcast::Receiver<ServerMessage>,
    ) -> OutputPosition {
        let sent = self.output_sent.lock();
        OutputPosition {
            sent: *sent,
            queued: rx.len(),
        }
    }

    /// [`Self::resnapshot`] for a position read before, on the task that owns
    /// the receiver.
    pub(crate) fn resnapshot_at<T>(
        &self,
        OutputPosition { sent, queued }: OutputPosition,
        snapshot: impl FnOnce(&Terminal) -> T,
    ) -> (T, OutputCut) {
        let terminal = self.terminal.read();
        let cut = self
            .output_applied
            .read()
            .as_ref()
            .map(|applied| applied.load(Ordering::Acquire).wrapping_sub(sent))
            .filter(|&covered| covered <= u64::MAX / 2)
            .map(|covered| OutputCut {
                skip: covered % RESIZE_UNIT,
                resizes: covered / RESIZE_UNIT,
                queued,
                prefix: pending_input(&terminal),
                images: Arc::clone(&self.images),
            })
            .unwrap_or_else(|| OutputCut {
                images: Arc::clone(&self.images),
                ..OutputCut::default()
            });
        (snapshot(&terminal), cut)
    }

    /// The frames for a viewer that lagged, and the cut for what follows. A
    /// counted session leads with the size, since the covered resizes are
    /// dropped and the restore carries none.
    #[cfg(test)]
    pub(crate) fn lag_resync(
        &self,
        rx: &broadcast::Receiver<ServerMessage>,
    ) -> (Vec<ServerMessage>, OutputCut) {
        self.lag_resync_at(self.output_position(rx))
    }

    /// [`Self::lag_resync`] for a position read before.
    pub(crate) fn lag_resync_at(&self, at: OutputPosition) -> (Vec<ServerMessage>, OutputCut) {
        self.resnapshot_at(at, |terminal| {
            let mut frames = Vec::new();
            if self.output_applied.read().is_some() {
                let (cols, rows) = terminal.size();
                frames.push(ServerMessage::resize(cols as u16, rows as u16));
            }
            frames.extend(self.lag_resync_frames_locked(terminal));
            frames
        })
    }

    /// Everything applied has been broadcast.
    #[cfg(test)]
    pub(crate) fn all_sent(&self) -> bool {
        let sent = *self.output_sent.lock();
        let applied = self.output_applied.read();
        applied
            .as_ref()
            .is_some_and(|applied| applied.load(Ordering::Acquire) == sent)
    }

    /// The stored graphics as frames, newest first, within the connect caps.
    pub(crate) fn graphics_replay(
        &self,
        terminal: &Terminal,
        max_bytes: usize,
    ) -> Vec<InlineImageFrame> {
        if terminal.is_alt_screen_active() {
            self.images_hidden.store(true, Ordering::Relaxed);
        }
        let graphics_panes = self.graphics_panes.read().clone();
        replay_frames(terminal, graphics_panes.as_ref(), max_bytes)
    }

    /// Whether a viewer is owed the main screen's images, which `terminal`
    /// shows again. Answers yes once.
    #[cfg(feature = "mux")]
    pub(crate) fn take_hidden_images(&self, terminal: &Terminal) -> bool {
        !terminal.is_alt_screen_active() && self.images_hidden.swap(false, Ordering::Relaxed)
    }

    /// The full-screen resync frame a client that lost broadcast frames
    /// (`RecvError::Lagged`) applies to converge with the terminal again.
    ///
    /// The dropped frames may include pane output, and a lost frame is the
    /// bare-ESC corruption: an escape byte that arrived inside the dropped
    /// chunk never reaches the client's parser, and the next sequence's
    /// tail (`22Gth`) paints as literal text. The screen-restore sequence
    /// is the same in-band resync vehicle a workspace retarget pushes
    /// (mux_factory mirror.rs); carried as an `Output` frame with no
    /// damage generation, so the client full-scans instead of trusting a
    /// stale row map.
    pub fn screen_resync_frame(&self) -> ServerMessage {
        Self::screen_resync_locked(&self.terminal.read())
    }

    fn screen_resync_locked(terminal: &Terminal) -> ServerMessage {
        // The restore describes a fresh terminal, so reset the stale one
        // first: modes turned off in the lost frames would otherwise stay.
        let tabs = default_tab_stops(terminal.size().0) + &hidden_keyboard_sequences(terminal);
        // A reset keeps a viewer's default colors.
        let colors = terminal.program_color_sequences();
        let keys = keyboard_state_sequences(terminal);
        let restore = trim_history(
            terminal.export_screen_restore_sequence(),
            FRAME_BUDGET
                - SCREEN_RESET.len()
                - tabs.len()
                - RESET_PROGRAM_COLORS.len()
                - colors.len()
                - keys.len(),
        );
        let data = format!("{SCREEN_RESET}{RESET_PROGRAM_COLORS}{tabs}{restore}{colors}{keys}");
        ServerMessage::output_with_damage(data, None, Vec::new())
    }

    /// The whole-replacement frames a client that lagged the broadcast
    /// receives before the rest of the stream (card 01a1ce56): the
    /// screen, its borders, the mux pane-size status, the pane's process
    /// lifecycle, and viewer presence. Every frame is a whole replacement or
    /// a stored snapshot, so send-then-overwrite converges — dropped
    /// roster/tree deltas are resynced separately by the ws loop's server
    /// snapshots.
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub fn lag_resync_frames(&self) -> Vec<ServerMessage> {
        self.lag_resync_frames_locked(&self.terminal.read())
    }

    /// One `set` for each named progress bar `terminal` holds.
    fn progress_bar_messages(terminal: &Terminal) -> impl Iterator<Item = ServerMessage> + '_ {
        terminal.named_progress_bars().values().map(|bar| {
            ServerMessage::progress_bar_changed(
                crate::terminal::ProgressBarAction::Set,
                bar.id.clone(),
                Some(bar.state),
                Some(bar.percent),
                bar.label.clone(),
            )
        })
    }

    /// Whether the session tells its viewers of state changes, so also of a
    /// bar's removal.
    fn announces_changes(&self) -> bool {
        self.graphics_panes.read().is_some() || self.announces_state.load(Ordering::Relaxed)
    }

    /// The held progress bars, for a viewer that joins.
    pub(crate) fn held_progress_bar_messages(&self) -> Vec<ServerMessage> {
        if !self.announces_changes() {
            return Vec::new();
        }
        Self::progress_bar_messages(&self.terminal.read()).collect()
    }

    fn lag_resync_frames_locked(&self, terminal: &Terminal) -> Vec<ServerMessage> {
        let mut frames = vec![Self::screen_resync_locked(terminal)];
        // The reset dropped the viewer's images too.
        let graphics = self.graphics_replay(terminal, MAX_CONNECT_REPLAY_BYTES);
        frames.extend(graphics.into_iter().rev().map(ServerMessage::from));
        // The lost frames may have changed these; no restore names them.
        if self.announces_changes() {
            frames.push(ServerMessage::title(terminal.title().to_string()));
            frames.push(ServerMessage::badge_changed(terminal.evaluate_badge()));
            frames.push(ServerMessage::pointer_shape_changed(
                terminal.pointer_shape().map(str::to_string),
            ));
            // All of them again: which removals were lost is unknown.
            use crate::terminal::ProgressBarAction;
            frames.push(ServerMessage::progress_bar_changed(
                ProgressBarAction::RemoveAll,
                String::new(),
                None,
                None,
                None,
            ));
            frames.extend(Self::progress_bar_messages(terminal));
            let (cwd, hostname, is_local) = self.directory_locked(terminal);
            if let Some(new_cwd) = cwd {
                frames.push(ServerMessage::CwdChanged {
                    old_cwd: None,
                    new_cwd,
                    hostname,
                    username: None,
                    timestamp: None,
                    is_local,
                });
            }
        }
        if let Some(borders) = Self::border_snapshot_message_locked(terminal) {
            frames.push(borders);
        }
        if let Some(status) = self.pane_size_status() {
            frames.push(status);
        }
        if let Some(process) = self.pane_process_status() {
            frames.push(process);
        }
        frames.push(self.viewer_presence());
        frames
    }

    /// Build ModeChanged messages for all active (non-default) terminal modes.
    ///
    /// Used to sync terminal mode state to clients connecting to existing sessions.
    /// Returns a list of `ServerMessage::ModeChanged` for each mode that differs
    /// from its default value.
    pub fn build_mode_sync_messages(&self) -> Vec<ServerMessage> {
        let terminal = self.terminal.read();
        let mut messages = Vec::new();

        // Mouse tracking mode
        let mouse_mode = terminal.mouse_mode();
        if mouse_mode != MouseMode::Off {
            match mouse_mode {
                MouseMode::X10 => Some("mouse_x10"),
                MouseMode::Normal => Some("mouse_normal"),
                MouseMode::ButtonEvent => Some("mouse_button_event"),
                MouseMode::AnyEvent => Some("mouse_any_event"),
                MouseMode::Off => {
                    crate::debug_error!("STREAMING", "mouse mode changed to Off during mode sync");
                    None
                }
            }
            .into_iter()
            .for_each(|name| messages.push(ServerMessage::mode_changed(name.to_string(), true)));
        }

        // Mouse encoding (if not default)
        let mouse_encoding = terminal.mouse_encoding();
        if mouse_encoding != MouseEncoding::Default {
            match mouse_encoding {
                MouseEncoding::Utf8 => Some("mouse_utf8"),
                MouseEncoding::Sgr => Some("mouse_sgr"),
                MouseEncoding::Urxvt => Some("mouse_urxvt"),
                MouseEncoding::Default => {
                    crate::debug_error!(
                        "STREAMING",
                        "mouse encoding changed to Default during mode sync"
                    );
                    None
                }
            }
            .into_iter()
            .for_each(|name| messages.push(ServerMessage::mode_changed(name.to_string(), true)));
        }

        // Bracketed paste mode (DECSET 2004)
        if terminal.bracketed_paste() {
            messages.push(ServerMessage::mode_changed(
                "bracketed_paste".to_string(),
                true,
            ));
        }

        // Application cursor keys (DECCKM)
        if terminal.application_cursor() {
            messages.push(ServerMessage::mode_changed(
                "application_cursor".to_string(),
                true,
            ));
        }

        // Application keypad mode (DECPAM, ESC =)
        if terminal.application_keypad() {
            messages.push(ServerMessage::mode_changed(
                "application_keypad".to_string(),
                true,
            ));
        }

        // Focus tracking (DECSET 1004)
        if terminal.focus_tracking() {
            messages.push(ServerMessage::mode_changed(
                "focus_tracking".to_string(),
                true,
            ));
        }

        // Cursor visibility (DECTCEM) - default is visible, so send if hidden
        if !terminal.cursor().visible {
            messages.push(ServerMessage::mode_changed(
                "cursor_visible".to_string(),
                false,
            ));
        }

        // Alternate screen buffer
        if terminal.is_alt_screen_active() {
            messages.push(ServerMessage::mode_changed(
                "alternate_screen".to_string(),
                true,
            ));
        }

        // Origin mode (DECOM)
        if terminal.origin_mode() {
            messages.push(ServerMessage::mode_changed("origin_mode".to_string(), true));
        }

        // Insert mode (IRM)
        if terminal.insert_mode() {
            messages.push(ServerMessage::mode_changed("insert_mode".to_string(), true));
        }

        // Auto-wrap mode (DECAWM) - default is true, so send if disabled
        if !terminal.auto_wrap_mode() {
            messages.push(ServerMessage::mode_changed("auto_wrap".to_string(), false));
        }

        messages
    }

    /// Set the PTY writer for handling client input
    pub fn set_pty_writer(&self, writer: PtyWriterHandle) {
        *self.pty_writer.write() = Some(writer);
    }

    /// Enqueue client input bytes for the session's PTY (QA-110).
    ///
    /// Every input-bearing client message (Input, Paste, Mouse,
    /// FocusChange) routes through this one channel; a single blocking
    /// drain task owns the PTY writes, so bytes reach the PTY in the order
    /// the session loop accepted them. The previous shape — one
    /// `spawn_blocking` writer per Input/Paste plus direct writes from the
    /// async task for Mouse/FocusChange — raced for the PTY mutex with no
    /// arrival-order guarantee (back-to-back keystrokes could arrive
    /// "ba"), and let a blocked write freeze a tokio worker (the SEC-005
    /// worker-freeze).
    ///
    /// The drain task holds only a [`Weak`](std::sync::Weak) reference to
    /// this state: when the session is dropped its sender drops too, the
    /// channel closes, and the task exits once it has written what was
    /// already queued. Each chunk carries the writer it was accepted for, so
    /// a shutdown does not lose it.
    ///
    /// Bounded (QA-131): the queued chunks total at most
    /// [`MAX_QUEUED_INPUT_BYTES`]. A child that never reads stdin
    /// stalls the drain task inside `write_all`; past the budget the input
    /// is dropped here — counted in
    /// [`SessionMetrics::dropped_messages`] and logged at most once per
    /// second — instead of growing session memory without limit. Ordering
    /// of what survives is preserved either way.
    ///
    /// Returns whether the input was queued.
    pub(crate) fn enqueue_pty_input(self: &Arc<Self>, bytes: Vec<u8>) -> bool {
        let Some(tx) = self.input_queue() else {
            self.note_dropped_input(bytes.len(), "no drain thread");
            return false;
        };
        self.try_enqueue_pty_input(&tx, bytes)
    }

    /// The sender of the input queue, its drain thread started on first use.
    fn input_queue(self: &Arc<Self>) -> Option<std::sync::mpsc::Sender<QueuedInput>> {
        // Fast path: the drain task is up.
        if let Some(tx) = self.pty_input_tx.read().as_ref() {
            return Some(tx.clone());
        }

        // First input after attach: create the channel and start the drain
        // thread. The write lock makes create-once race-safe.
        //
        // std channel, not tokio: a parked tokio `blocking_recv` can miss a
        // send's wakeup for as long as nothing else stirs the runtime;
        // std's condvar wakeup has no runtime context to lose.
        let mut guard = self.pty_input_tx.write();
        if guard.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<QueuedInput>();
            let weak = Arc::downgrade(self);
            let id = self.id.clone();
            // A detached std thread: it owns one blocking job for the
            // session's lifetime and exits once the channel is empty and
            // closed (the sender dies with the session).
            let spawned = std::thread::Builder::new()
                .name("pty-input-drain".to_string())
                .spawn(move || Self::drain_pty_input(&weak, &id, &rx));
            match spawned {
                Ok(_joined) => *guard = Some(tx),
                Err(spawn_err) => {
                    // The channel dies with the failed thread; leave the
                    // sender unset so a later enqueue retries the slow
                    // path instead of queuing into a drain that will never
                    // run.
                    crate::debug_error!(
                        "STREAMING",
                        "PTY input drain thread failed to spawn for session {}: {}",
                        self.id,
                        spawn_err
                    );
                }
            }
        }
        guard.clone()
    }

    /// [`UPLOAD_INPUT_WAIT`], which a test can change.
    pub(crate) fn upload_input_wait(&self) -> Duration {
        #[cfg(test)]
        return *self.upload_input_wait.lock();
        #[cfg(not(test))]
        UPLOAD_INPUT_WAIT
    }

    /// Wait up to `limit` for a turn in the input queue, behind all input
    /// accepted so far. `None` when that input is still not written. Blocks.
    pub(crate) fn hold_input(self: &Arc<Self>, limit: Duration) -> Option<InputHold> {
        let Some(tx) = self.input_queue() else {
            return Some(InputHold(None));
        };
        // A rendezvous: the drain's send fails once this side has given up.
        let (turn, turn_rx) = std::sync::mpsc::sync_channel(0);
        let (release_tx, release) = std::sync::mpsc::channel();
        let shown = self.connected_pane.read().clone();
        let queued = QueuedInput {
            bytes: Vec::new(),
            writer: None,
            pane: shown.as_ref().map(|shown| *shown.lock()),
            shown,
            hold: Some(QueuedHold { turn, release }),
        };
        if tx.send(queued).is_err() {
            return Some(InputHold(None));
        }
        #[cfg(test)]
        self.queued_input_holds.fetch_add(1, Ordering::SeqCst);
        match turn_rx.recv_timeout(limit) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            // Disconnected: the drain is gone and writes nothing more.
            _ => Some(InputHold(Some(release_tx))),
        }
    }

    /// Body of the per-session drain thread: write each queued chunk to its
    /// PTY writer, in queue order, until the channel closes. It holds no
    /// strong reference to the session while it waits.
    fn drain_pty_input(
        weak: &std::sync::Weak<Self>,
        id: &str,
        rx: &std::sync::mpsc::Receiver<QueuedInput>,
    ) {
        use std::io::Write;
        while let Ok(QueuedInput {
            bytes,
            writer,
            pane,
            shown,
            hold,
        }) = rx.recv()
        {
            if let Some(QueuedHold { turn, release }) = hold {
                // Every chunk before this one was flushed.
                if turn.send(()).is_ok() {
                    while release.recv_timeout(HOLD_PANE_CHECK)
                        == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        && pane == shown.as_ref().map(|shown| *shown.lock())
                    {}
                }
                continue;
            }
            // Off the queue: release the budget whether this chunk is
            // written or not.
            let writer = match weak.upgrade() {
                Some(session) => {
                    session
                        .queued_input_bytes
                        .fetch_sub(bytes.len() + INPUT_CHUNK_OVERHEAD, Ordering::Relaxed);
                    writer.or_else(|| session.pty_writer.read().as_ref().cloned())
                }
                None => writer,
            };
            let dropped = |why: &str| match weak.upgrade() {
                Some(session) => session.note_dropped_input(bytes.len(), why),
                None => crate::debug_error!(
                    "STREAMING",
                    "PTY input for session {} dropped ({}): {} bytes",
                    id,
                    why,
                    bytes.len()
                ),
            };
            let Some(writer) = writer else {
                dropped("no PTY writer");
                continue;
            };
            // Bounded lock wait: a writer held elsewhere must not strand
            // later chunks silently. The chunk is never dropped on a
            // timeout, which would lose or reorder keystrokes.
            let mut logged_wait = false;
            let mut w = loop {
                if let Some(guard) = writer.try_lock_for(WRITER_LOCK_WAIT) {
                    break guard;
                }
                if !logged_wait {
                    logged_wait = true;
                    crate::debug_error!(
                        "STREAMING",
                        "PTY writer for session {} held > {:?}; input waiting",
                        id,
                        WRITER_LOCK_WAIT
                    );
                }
            };
            // Read after the lock wait, which a pane switch can end: what
            // was typed at the old pane's program is not for the new one.
            if pane != shown.as_ref().map(|shown| *shown.lock()) {
                dropped("the shown pane changed");
                continue;
            }
            if let Err(e) = w.write_all(&bytes).and_then(|_| w.flush()) {
                match weak.upgrade() {
                    Some(session) if !session.shut_down.load(Ordering::Acquire) => {
                        crate::debug_error!(
                            "STREAMING",
                            "PTY input write error for session {}: {}",
                            id,
                            e
                        );
                        session.metrics.errors.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => dropped("the writer gave up after teardown"),
                }
            }
        }
    }

    /// Queue `bytes` for the PTY through the session's serialized input
    /// path, the same path client `Input` messages take: they reach the PTY
    /// in order with client input, under the same queue bounds, and the
    /// call never blocks on the PTY writer.
    pub fn send_input(self: &Arc<Self>, bytes: Vec<u8>) {
        self.enqueue_pty_input(bytes);
    }

    /// Enqueue one chunk under the QA-131 budget, dropping and counting on
    /// overflow instead of blocking or growing. Returns whether it was
    /// queued.
    fn try_enqueue_pty_input(
        &self,
        tx: &std::sync::mpsc::Sender<QueuedInput>,
        bytes: Vec<u8>,
    ) -> bool {
        let len = bytes.len();
        let cost = len + INPUT_CHUNK_OVERHEAD;
        let reserved =
            self.queued_input_bytes
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |queued| {
                    Some(queued + cost).filter(|total| *total <= MAX_QUEUED_INPUT_BYTES)
                });
        if reserved.is_err() {
            self.note_dropped_input(len, "over the byte budget");
            return false;
        }
        let shown = self.connected_pane.read().clone();
        let queued = QueuedInput {
            bytes,
            writer: self.pty_writer.read().as_ref().cloned(),
            pane: shown.as_ref().map(|shown| *shown.lock()),
            shown,
            hold: None,
        };
        if tx.send(queued).is_err() {
            self.queued_input_bytes.fetch_sub(cost, Ordering::Relaxed);
            // The drain task is gone (session dropped): the write side
            // closing is an error condition, not backpressure.
            self.metrics.errors.fetch_add(1, Ordering::Relaxed);
            crate::debug_error!(
                "STREAMING",
                "PTY input queue closed for session {}; dropping {} bytes",
                self.id,
                len
            );
            return false;
        }
        true
    }

    /// Count a dropped input chunk in metrics and log it, at most once per
    /// second so sustained overflow cannot flood the log.
    fn note_dropped_input(&self, len: usize, why: &str) {
        self.metrics
            .dropped_messages
            .fetch_add(1, Ordering::Relaxed);
        let now = now_millis();
        let last = self.last_input_drop_log_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= 1000
            && self
                .last_input_drop_log_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            crate::debug_error!(
                "STREAMING",
                "PTY input for session {} dropped ({}): {} bytes; total dropped messages now {}",
                self.id,
                why,
                len,
                self.metrics.dropped_messages.load(Ordering::Relaxed)
            );
        }
    }

    /// The producer for a session that owns its terminal. It counts output
    /// for joining viewers, so route all of the session's output through it.
    pub fn output_producer(&self) -> Arc<OutputProducer> {
        let applied = Arc::new(AtomicU64::new(0));
        *self.output_applied.write() = Some(Arc::clone(&applied));
        let mut decoder = OutputDecoder::default();
        decoder.reset(&self.terminal.read().unfinished_sequence());
        Arc::new(OutputProducer {
            sender: self.output_tx.clone(),
            images_hidden: Arc::clone(&self.images_hidden),
            announces_state: Arc::clone(&self.announces_state),
            applied,
            state: Mutex::new(ProducerState {
                queue: VecDeque::new(),
                decoder,
                size: self.terminal.read().size(),
            }),
            pump: Mutex::new(()),
        })
    }

    /// Get a clone of the output sender channel. Chunks may carry damage
    /// ([`OutputChunk::with_damage`]); damage-less chunks are the
    /// conservative default (no damage fields on the wire).
    pub fn get_output_sender(&self) -> mpsc::Sender<OutputChunk> {
        self.output_tx.clone()
    }

    /// Get a clone of the resize receiver
    pub fn get_resize_receiver(
        &self,
    ) -> Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>> {
        Arc::clone(&self.resize_rx)
    }

    /// Every message broadcast to this session's clients from now on.
    #[doc(hidden)]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerMessage> {
        self.broadcast_tx.subscribe()
    }

    /// Broadcast a message to all clients in this session
    pub fn broadcast(&self, msg: ServerMessage) {
        if self.images.send(&self.broadcast_tx, msg) {
            self.metrics.messages_sent.fetch_add(1, Ordering::Relaxed);
        } else {
            // No receivers — normal when 0 clients connected
            self.metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Run the output broadcaster loop for this session
    ///
    /// Batches queued [`OutputChunk`]s on the 16 ms window (and the 8 KiB
    /// size cap), merging their damage as it goes (card 01a19ca4): chunks
    /// without damage information poison the batch (the flush emits no
    /// damage fields and a client full-scans); chunks that all carry
    /// damage flush with the maximum generation and the coalesced union
    /// of their ranges — every row any chunk changed is redrawn, and no
    /// row that stayed clean is claimed.
    ///
    /// A batch never mixes kinds: a plain chunk arriving into a batch that
    /// already holds damage-bearing chunks — or a damage-bearing chunk
    /// arriving into a plain-poisoned batch — flushes first. Under load the
    /// daemon's mark chunks (OSC 7/133 fragments that change no rows, so the
    /// mux gate sends no damage line) arrive as plain chunks between
    /// damage-bearing ones; letting them merge would erase the pending
    /// frames' damage and force a client full-scan.
    pub async fn output_broadcaster_loop(&self) {
        let mut rx = self.output_rx.lock().await;
        let mut last_flush = tokio::time::Instant::now();

        const BATCH_WINDOW: Duration = Duration::from_millis(16);

        loop {
            let pending = self.output_batch.lock().damage.is_some();
            tokio::select! {
                _ = self.shutdown.notified() => {
                    crate::debug_info!("STREAMING", "Session {} broadcaster received shutdown signal", self.id);
                    self.finish_output(&mut rx).await;
                    break;
                }
                flushed = std::future::poll_fn(|cx| {
                    let mut batch = self.output_batch.lock();
                    rx.poll_recv(cx)
                        .map(|chunk| chunk.map(|chunk| self.take_chunk(chunk, &mut batch)))
                }) => {
                    match flushed {
                        Some(true) => {
                            self.metrics.last_broadcast_time.store(now_millis(), Ordering::Relaxed);
                            last_flush = tokio::time::Instant::now();
                        }
                        Some(false) => {}
                        None => {
                            self.flush_pending(&mut self.output_batch.lock());
                            break;
                        }
                    }
                }
                _ = tokio::time::sleep_until(last_flush + BATCH_WINDOW), if pending => {
                    self.flush_pending(&mut self.output_batch.lock());
                    self.metrics.last_broadcast_time.store(now_millis(), Ordering::Relaxed);
                    last_flush = tokio::time::Instant::now();
                }
            }
        }
        // Nothing drains the queue now: fail the producers' sends rather
        // than leave them parked on a full channel.
        rx.close();
    }

    /// Add one queued chunk to the stream. Returns whether a frame went out.
    fn take_chunk(&self, chunk: OutputChunk, batch: &mut OutputBatch) -> bool {
        const MAX_BATCH_SIZE: usize = 8192;

        if let Some((cols, rows)) = chunk.resize {
            // Output applied before the resize goes first.
            let flushed = batch.damage.is_some();
            if flushed {
                self.flush_output_batch(batch);
            }
            let mut sent = self.output_sent.lock();
            self.broadcast(ServerMessage::resize(cols, rows));
            *sent = sent.wrapping_add(RESIZE_UNIT);
            return flushed;
        }
        if let Some(msg) = chunk.event {
            use ServerMessage as M;
            let pending = batch.damage.is_some();
            match *msg {
                // These change nothing on screen, so they wait for the frame
                // rather than cut it short.
                msg @ (M::ModeChanged { .. }
                | M::Title { .. }
                | M::BadgeChanged { .. }
                | M::PointerShapeChanged { .. }
                | M::Bell)
                    if pending =>
                {
                    batch.held.retain(|held| !same_state(held, &msg));
                    batch.held.push(msg);
                    return false;
                }
                // Anything else is drawn on the output before it.
                msg => {
                    if pending {
                        self.flush_output_batch(batch);
                    }
                    self.broadcast(msg);
                    return pending;
                }
            }
        }
        if chunk.data.is_empty() && chunk.damage_generation.is_none() {
            return false;
        }
        #[cfg(feature = "mux")]
        if opens_with_reset(&chunk.data) && self.graphics_panes.read().is_some() {
            if batch.damage.is_some() {
                self.flush_output_batch(batch);
            }
            let ris_len = chunk.data.len() as u64;
            {
                let mut sent = self.output_sent.lock();
                self.broadcast(ServerMessage::output_with_damage(
                    chunk.data,
                    None,
                    Vec::new(),
                ));
                *sent = sent.wrapping_add(ris_len);
            }
            // RIS invalidates the old border table and rows even when
            // the replacement screen has no borders.
            let CellBorderUpdate { sets, rows } =
                self.border_stream.lock().replace(&self.terminal.read());
            self.broadcast(ServerMessage::cell_borders(sets, rows));
            return true;
        }
        // A batch never mixes kinds (see the loop's doc): the batch's kind
        // follows its damage state — `Some(Some(_))` holds only
        // damage-bearing chunks, `Some(None)` was poisoned by a plain chunk.
        // On a mismatch with data pending, flush first so the pending frames
        // keep their damage; the incoming chunk then starts a fresh
        // same-kind batch.
        let chunk_damaged = chunk.damage_generation.is_some();
        let batch_damaged = matches!(batch.damage, Some(Some(_)));
        let mut flushed = false;
        if batch.damage.is_some() && chunk_damaged != batch_damaged {
            self.flush_output_batch(batch);
            flushed = true;
        }
        batch.buffer.push_str(&chunk.data);
        chunk.merge_into(&mut batch.damage);
        if batch.buffer.len() > MAX_BATCH_SIZE {
            self.flush_output_batch(batch);
            flushed = true;
        }
        flushed
    }

    fn flush_pending(&self, batch: &mut OutputBatch) {
        if batch.damage.is_some() {
            self.flush_output_batch(batch);
        }
    }

    /// Send what is still queued, then the pending `Shutdown`. Waits, within
    /// [`SHUTDOWN_DRAIN`], for output counted before the shutdown that has
    /// not reached the queue yet.
    async fn finish_output(&self, rx: &mut mpsc::Receiver<OutputChunk>) {
        let target = self
            .pending_shutdown
            .lock()
            .as_ref()
            .and_then(|(_, target)| *target);
        let deadline = tokio::time::Instant::now() + SHUTDOWN_DRAIN;
        while tokio::time::Instant::now() < deadline {
            let chunk = match rx.try_recv() {
                Ok(chunk) => chunk,
                Err(_) => {
                    let held = self.output_batch.lock().buffer.len() as u64;
                    if self.all_out(target, held) {
                        break;
                    }
                    match tokio::time::timeout_at(deadline, rx.recv()).await {
                        Ok(Some(chunk)) => chunk,
                        _ => break,
                    }
                }
            };
            self.take_chunk(chunk, &mut self.output_batch.lock());
        }
        self.flush_pending(&mut self.output_batch.lock());
        self.send_shutdown();
    }

    /// Whether the text and resizes counted up to `target` have gone out,
    /// taking `held` more bytes as gone.
    fn all_out(&self, target: Option<u64>, held: u64) -> bool {
        let sent = self.output_sent.lock().wrapping_add(held);
        let missing = target.map_or(0, |target| target.wrapping_sub(sent));
        missing == 0 || missing > u64::MAX / 2
    }

    fn send_shutdown(&self) {
        let mut sent = self.sent_shutdown.lock();
        if let Some((reason, _)) = self.pending_shutdown.lock().take() {
            // A later shutdown of an ended session says nothing more.
            if sent.is_none() {
                self.broadcast(ServerMessage::shutdown(reason.clone()));
                *sent = Some(reason);
            }
        }
    }

    /// The `Shutdown` already broadcast, for a viewer whose lag may have
    /// dropped it.
    pub(crate) fn sent_shutdown(&self) -> Option<ServerMessage> {
        self.sent_shutdown
            .lock()
            .clone()
            .map(ServerMessage::shutdown)
    }

    /// Emit the batch as one `output` frame with its merged damage, then the
    /// border row update for the rows the batch changed (a session that holds
    /// borders only), then the held events, and clear the batch. Metrics match
    /// the pre-damage loop: `bytes_sent` counts the text length only.
    fn flush_output_batch(&self, batch: &mut OutputBatch) {
        let data_len = batch.buffer.len();
        let (generation, ranges) = match batch.damage.take() {
            Some(Some((gen, ranges))) => (Some(gen), ranges),
            _ => (None, Vec::new()),
        };
        let msg = ServerMessage::output_with_damage(
            std::mem::take(&mut batch.buffer),
            generation,
            ranges,
        );
        {
            let mut sent = self.output_sent.lock();
            self.broadcast(msg);
            *sent = sent.wrapping_add(data_len as u64);
        }
        if let Some(msg) = self.border_update_message() {
            self.broadcast(msg);
        }
        for msg in batch.held.drain(..) {
            self.broadcast(msg);
        }
        self.metrics
            .bytes_sent
            .fetch_add(data_len, Ordering::Relaxed);
    }

    /// The border row update following the output just broadcast: the
    /// rows damaged in the terminal since the previous flush. `None` for a
    /// session without borders or when nothing changed.
    fn border_update_message(&self) -> Option<ServerMessage> {
        let mut stream = self.border_stream.lock();
        stream
            .update(&self.terminal.read())
            .map(|CellBorderUpdate { sets, rows }| ServerMessage::cell_border_rows(sets, rows))
    }

    /// Signal this session to shut down. Viewers get `Shutdown` behind the
    /// output queued before this call.
    pub fn shutdown(&self, reason: String) {
        crate::debug_info!("STREAMING", "Shutting down session {}: {}", self.id, reason);
        let applied = self
            .output_applied
            .read()
            .as_ref()
            .map(|applied| applied.load(Ordering::Acquire));
        *self.pending_shutdown.lock() = Some((reason, applied));
        self.shut_down.store(true, Ordering::Release);
        // Detach the PTY writer so input arriving after shutdown hits the
        // server's writer-detached guard (dropped, logged, counted) instead
        // of queueing bytes for a process that is gone.
        self.pty_writer.write().take();
        // The broadcaster loop is the only waiter. `notify_one` stores a
        // permit, so a shutdown that lands before the loop first parks
        // still ends it instead of pinning the session (ST-001).
        self.shutdown.notify_one();
        // With nothing on its way, the viewers are told before this returns.
        // Without a running loop the queue is sent from here.
        if let Ok(mut rx) = self.output_rx.try_lock() {
            let mut batch = self.output_batch.lock();
            while let Ok(chunk) = rx.try_recv() {
                self.take_chunk(chunk, &mut batch);
            }
            self.flush_pending(&mut batch);
            self.send_shutdown();
        } else {
            let batch = self.output_batch.lock();
            if batch.damage.is_none()
                && self.output_tx.capacity() == self.output_tx.max_capacity()
                && self.all_out(applied, 0)
            {
                self.send_shutdown();
            }
        }
    }

    /// Get the number of clients connected to this session
    pub fn client_count(&self) -> usize {
        self.client_count.load(Ordering::Relaxed)
    }

    /// Check if this session is idle (no clients and past timeout)
    pub fn is_idle(&self, timeout: Duration) -> bool {
        if self.client_count() > 0 {
            return false;
        }
        if let Some(last_disconnect) = *self.last_client_disconnect.read() {
            last_disconnect.elapsed() >= timeout
        } else {
            false
        }
    }

    /// Get session info for the /sessions endpoint
    pub fn session_info(&self) -> SessionInfo {
        let terminal = self.terminal.read();
        let (cols, rows) = terminal.size();
        let cwd = terminal.current_directory().map(|s| s.to_string());

        let idle_seconds = if self.client_count() == 0 {
            self.last_client_disconnect
                .read()
                .map(|t| t.elapsed().as_secs())
                .unwrap_or(0)
        } else {
            0
        };

        SessionInfo {
            id: self.id.clone(),
            created: self.created_at,
            clients: self.client_count(),
            idle_seconds,
            cols: cols as u16,
            rows: rows as u16,
            cwd,
            messages_sent: self.metrics.messages_sent.load(Ordering::Relaxed),
            bytes_sent: self.metrics.bytes_sent.load(Ordering::Relaxed),
            input_bytes: self.metrics.input_bytes.load(Ordering::Relaxed),
            errors: self.metrics.errors.load(Ordering::Relaxed),
            dropped_messages: self.metrics.dropped_messages.load(Ordering::Relaxed),
        }
    }
}

impl std::fmt::Debug for StreamSessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSessionState")
            .field("id", &self.id)
            .field("client_count", &self.client_count())
            .field("created_at", &self.created_at)
            .field("send_initial_screen", &self.send_initial_screen)
            .finish()
    }
}

/// Session information returned by the /sessions endpoint
#[derive(Debug, Clone, serde::Serialize)]
pub struct SessionInfo {
    /// Session identifier
    pub id: String,
    /// Creation timestamp (Unix epoch seconds)
    pub created: u64,
    /// Number of connected clients
    pub clients: usize,
    /// Seconds since last client disconnected (0 if clients are connected)
    pub idle_seconds: u64,
    /// Terminal columns
    pub cols: u16,
    /// Terminal rows
    pub rows: u16,
    /// Current working directory
    pub cwd: Option<String>,
    /// Total messages sent to clients
    pub messages_sent: usize,
    /// Total output bytes sent
    pub bytes_sent: usize,
    /// Total input bytes received
    pub input_bytes: usize,
    /// Total errors encountered
    pub errors: usize,
    /// Total messages dropped
    pub dropped_messages: usize,
}

// =============================================================================
// Session Registry
// =============================================================================

/// Thread-safe registry of active sessions
pub struct SessionRegistry {
    sessions: parking_lot::RwLock<HashMap<String, Arc<StreamSessionState>>>,
    max_sessions: usize,
}

impl SessionRegistry {
    /// The reserved id of the metadata query session (`ws_session.rs`). It is
    /// infrastructure, not a viewer seat: `/sessions` reporting already
    /// excludes it (http.rs), so the max_sessions cap must not count it
    /// either, or a connected metadata listener displaces a real session.
    pub const METADATA_SESSION_ID: &'static str = "metadata";

    /// Create a new session registry
    pub fn new(max_sessions: usize) -> Self {
        Self {
            sessions: parking_lot::RwLock::new(HashMap::new()),
            max_sessions,
        }
    }

    /// Get a session by ID
    pub fn get(&self, id: &str) -> Option<Arc<StreamSessionState>> {
        self.sessions.read().get(id).cloned()
    }

    /// Insert a session. Returns error if max_sessions would be exceeded.
    /// The reserved metadata query session is cap-exempt AND its presence
    /// does not consume a viewer seat — real sessions always get the full
    /// `max_sessions` seats.
    pub fn insert(&self, id: String, session: Arc<StreamSessionState>) -> Result<()> {
        let mut sessions = self.sessions.write();
        let cap_exempt = id == Self::METADATA_SESSION_ID;
        let real_count = sessions
            .keys()
            .filter(|existing| existing.as_str() != Self::METADATA_SESSION_ID)
            .count();
        if !cap_exempt && real_count >= self.max_sessions && !sessions.contains_key(&id) {
            return Err(StreamingError::MaxSessionsReached);
        }
        sessions.insert(id, session);
        Ok(())
    }

    /// Remove a session by ID
    pub fn remove(&self, id: &str) -> Option<Arc<StreamSessionState>> {
        self.sessions.write().remove(id)
    }

    /// Snapshot of every registered session
    pub fn all(&self) -> Vec<Arc<StreamSessionState>> {
        self.sessions.read().values().cloned().collect()
    }

    /// Get the number of active sessions
    pub fn session_count(&self) -> usize {
        self.sessions.read().len()
    }

    /// Get IDs of sessions that are idle past the given timeout
    pub fn idle_sessions(&self, timeout: Duration) -> Vec<String> {
        self.sessions
            .read()
            .iter()
            .filter(|(_, s)| s.is_idle(timeout))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// List all sessions for the /sessions endpoint
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        self.sessions
            .read()
            .values()
            .map(|s| s.session_info())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Card 01a1ce56 criterion 2: the lag-resync recovery frames carry the
    /// pane's CURRENT process lifecycle, so a viewer that lagged across an
    /// exit transition converges on `exited` — this is the exact frame set
    /// the ws loop sends after a broadcast `Lagged`.
    #[test]
    fn lag_resync_frames_carry_the_current_process_state() {
        let session = StreamSessionState::new(
            "lag-resync".into(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        );
        // No mux state yet: screen + presence only.
        assert_eq!(session.lag_resync_frames().len(), 2);

        // The exit transition the viewer lagged across.
        session.update_pane_process(ServerMessage::PaneProcessState {
            pane_id: "%3".into(),
            state: "exited".into(),
            exit_code: Some(5),
        });
        assert!(session.lag_resync_frames().iter().any(|f| matches!(
            f,
            ServerMessage::PaneProcessState { state, exit_code: Some(5), .. }
                if state == "exited"
        )));

        // A respawn transition replaces the stored state.
        session.update_pane_process(ServerMessage::PaneProcessState {
            pane_id: "%3".into(),
            state: "running".into(),
            exit_code: None,
        });
        assert!(session.lag_resync_frames().iter().any(|f| matches!(
            f,
            ServerMessage::PaneProcessState { state, .. } if state == "running"
        )));
    }

    #[test]
    fn viewer_presence_composes_attach_web_mobile_and_pushes_leave() {
        let session = StreamSessionState::new(
            "presence".into(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        );
        let mut rx = session.broadcast_tx.subscribe();
        let id = uuid::Uuid::new_v4();
        session.viewer_join(id, "web");
        assert!(
            matches!(rx.try_recv().unwrap(), ServerMessage::ViewerPresence { count: 1, viewers, .. } if viewers == vec![format!("web:{id}")])
        );
        session.viewer_identity(id, "mobile");
        assert!(
            matches!(rx.try_recv().unwrap(), ServerMessage::ViewerPresence { count: 1, viewers, .. } if viewers == vec![format!("mobile:{id}")])
        );
        session.viewer_identity(id, "attach");
        assert!(
            rx.try_recv().is_err(),
            "cannot impersonate an attach viewer"
        );
        session.update_mux_status(
            ServerMessage::PaneSizeStatus {
                cols: 80,
                rows: 24,
                column_viewer: Some("attach:7".into()),
                row_viewer: Some("attach:7".into()),
            },
            vec!["attach:7".into()],
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerMessage::PaneSizeStatus { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerMessage::ViewerPresence { count: 2, .. }
        ));
        session.viewer_leave(id);
        assert!(
            matches!(rx.try_recv().unwrap(), ServerMessage::ViewerPresence { count: 1, viewers, .. } if viewers == vec!["attach:7"])
        );
    }

    #[tokio::test]
    async fn test_session_state_creation() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("test-session".to_string(), terminal, None, true);
        assert_eq!(session.id, "test-session");
        assert_eq!(session.client_count(), 0);
        assert!(session.created_at > 0);
    }

    /// The `Output` frames of a flush that is expected to produce `count`:
    /// waits for that many, then briefly for one too many.
    async fn output_frames(
        rx: &mut tokio::sync::broadcast::Receiver<ServerMessage>,
        count: usize,
    ) -> Vec<ServerMessage> {
        let mut frames = Vec::new();
        let mut deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        while let Ok(Ok(msg)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            if matches!(msg, ServerMessage::Output { .. }) {
                frames.push(msg);
                if frames.len() == count {
                    deadline = tokio::time::Instant::now() + Duration::from_millis(80);
                }
            }
        }
        frames
    }

    /// Card 01a16c40: the documented `Output.timestamp` contract. The field
    /// is reserved but never populated, so every `output` frame the live
    /// broadcaster emits carries no timestamp — standalone PTY sessions and
    /// mux-backed pane mirrors both feed this loop, and JSON consumers see
    /// the key omitted outright. Pinning the loop means wiring a clock into
    /// the broadcast path cannot drift in silently.
    #[tokio::test]
    async fn output_broadcaster_frames_carry_no_timestamp() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "ts".to_string(),
            terminal,
            None,
            true,
        ));
        let mut rx = session.broadcast_tx.subscribe();
        let tx = session.get_output_sender();
        let broadcaster_session = Arc::clone(&session);
        let broadcaster =
            tokio::spawn(async move { broadcaster_session.output_broadcaster_loop().await });

        tx.send(OutputChunk::plain("hello ".to_string()))
            .await
            .expect("queued");
        tx.send(OutputChunk::plain("world".to_string()))
            .await
            .expect("queued");
        let mut saw_output = false;
        for msg in output_frames(&mut rx, 1).await {
            if let ServerMessage::Output {
                ref data,
                timestamp,
                ..
            } = msg
            {
                saw_output = true;
                assert_eq!(data.as_str(), "hello world");
                assert!(
                    timestamp.is_none(),
                    "live output frames never carry a timestamp"
                );
                assert!(
                    !serde_json::to_string(&msg)
                        .expect("serializable")
                        .contains("timestamp"),
                    "JSON omits the absent field"
                );
            }
        }
        assert!(
            saw_output,
            "the batch-window flush produced an output frame"
        );

        session.shutdown("done".to_string());
        broadcaster.await.expect("broadcaster task");
    }

    /// STREAMSTATE-05: output queued before a shutdown reaches the viewers
    /// ahead of the `Shutdown` frame.
    #[tokio::test]
    async fn shutdown_goes_behind_the_queued_output() {
        for running in [true, false] {
            let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
            let session = Arc::new(StreamSessionState::new(
                "tail".to_string(),
                terminal,
                None,
                true,
            ));
            let mut rx = session.broadcast_tx.subscribe();
            let tx = session.get_output_sender();
            let broadcaster = running.then(|| {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await })
            });
            tokio::task::yield_now().await;
            for i in 0..50 {
                tx.try_send(OutputChunk::plain(format!("{i};")))
                    .expect("queued");
            }
            session.shutdown("done".to_string());

            let mut text = String::new();
            loop {
                let next = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv());
                match next.await.expect("a frame").expect("open") {
                    ServerMessage::Output { data, .. } => text.push_str(&data),
                    ServerMessage::Shutdown { reason } => {
                        assert_eq!(reason, "done");
                        break;
                    }
                    _ => {}
                }
            }
            let expected: String = (0..50).map(|i| format!("{i};")).collect();
            assert_eq!(text, expected, "broadcaster running: {running}");
            if let Some(broadcaster) = broadcaster {
                broadcaster.await.expect("broadcaster task");
            }
        }
    }

    /// A viewer that joins while the `Shutdown` is still behind queued output
    /// receives both in order; one that joins after it was sent receives it.
    /// Each gets it once, however often the session is shut down.
    #[tokio::test]
    async fn a_late_viewer_receives_the_shutdown() {
        let session = Arc::new(StreamSessionState::new(
            "late".to_string(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        ));
        let queue = Arc::clone(&session.output_rx);
        let held = queue.lock().await;
        let tx = session.get_output_sender();
        tx.try_send(OutputChunk::plain("tail".to_string()))
            .expect("queued");
        session.shutdown("done".to_string());
        let (_, mut during, _) = session.join_output("during", false, false);
        drop(held);
        session.output_broadcaster_loop().await;
        session.shutdown("again".to_string());
        let (_, mut after, _) = session.join_output("after", false, false);

        let drain = |rx: &mut broadcast::Receiver<ServerMessage>| {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|msg| match msg {
                    ServerMessage::Output { data, .. } => Some(data),
                    ServerMessage::Shutdown { reason } => Some(reason),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(drain(&mut during), ["tail", "done"]);
        assert_eq!(drain(&mut after), ["done"]);
    }

    /// A streamer-owned PTY whose program leaves a synchronized update open:
    /// viewers are told to close it, and a later viewer's seed has the text.
    #[cfg(all(unix, feature = "mux"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unclosed_synchronized_update_reaches_viewers() {
        let mut pty = par_term_emu_core::pty_session::PtySession::new(80, 24, 100);
        let session = Arc::new(StreamSessionState::new(
            "sync".to_string(),
            pty.terminal(),
            None,
            true,
        ));
        // As the streamer's `forward_output` wires it.
        let producer = session.output_producer();
        let pump = Arc::clone(&producer);
        pty.set_output_callback(Arc::new(move |_| pump.pump()));
        pty.set_applied_output_callback(Arc::new(move |data, size| {
            if let Some(data) = data {
                producer.applied(data, size);
            }
        }));
        let worker = Arc::clone(&session);
        let broadcaster = tokio::spawn(async move { worker.output_broadcaster_loop().await });
        let (_, mut rx, _) = session.join_output("live", true, false);
        let started = std::time::Instant::now();
        pty.spawn(
            "/bin/sh",
            &["-c", "printf '\\033[?2026h%sHELD' SYNC-; sleep 30"],
        )
        .expect("spawn");

        let mut text = String::new();
        while !text.contains("\x1b[?2026l") {
            let next = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv()).await;
            let Ok(Ok(message)) = next else {
                panic!("the viewer was never told to close the update: {text:?}");
            };
            if let ServerMessage::Output { data, .. } = message {
                assert!(!data.is_empty(), "an empty output frame");
                text.push_str(&data);
            }
        }
        println!("viewer released after {:?}", started.elapsed());
        assert!(text.contains("SYNC-HELD"), "{text:?}");

        let (connect, _, prefix) = session.connect_message_at("late", true, false);
        let ServerMessage::Connected { initial_screen, .. } = connect else {
            panic!("not a Connected message");
        };
        assert!(initial_screen.expect("a screen").contains("SYNC-HELD"));
        assert!(!prefix.contains("2026"), "{prefix:?}");
        pty.kill().expect("kill");
        broadcaster.abort();
    }

    /// A release in the middle of a character must not reach the producer,
    /// whose pending bytes the marker would turn into U+FFFD.
    #[cfg(all(unix, feature = "mux"))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_mid_character_keeps_the_character_for_viewers() {
        let mut pty = par_term_emu_core::pty_session::PtySession::new(80, 24, 100);
        let session = Arc::new(StreamSessionState::new(
            "cut".to_string(),
            pty.terminal(),
            None,
            true,
        ));
        let producer = session.output_producer();
        let pump = Arc::clone(&producer);
        pty.set_output_callback(Arc::new(move |_| pump.pump()));
        pty.set_applied_output_callback(Arc::new(move |data, size| {
            if let Some(data) = data {
                producer.applied(data, size);
            }
        }));
        let worker = Arc::clone(&session);
        let broadcaster = tokio::spawn(async move { worker.output_broadcaster_loop().await });
        let (_, mut rx, _) = session.join_output("live", true, false);
        pty.spawn(
            "/bin/sh",
            &[
                "-c",
                "printf '\\033[?2026h%sHELD\\303' SYNC-; sleep 2; printf '\\251X'; sleep 30",
            ],
        )
        .expect("spawn");

        let mut text = String::new();
        while !text.contains("\x1b[?2026l") {
            let next = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv()).await;
            let Ok(Ok(message)) = next else {
                panic!("the viewer was never told to close the update: {text:?}");
            };
            if let ServerMessage::Output { data, .. } = message {
                text.push_str(&data);
            }
        }
        assert!(text.contains("HELD\u{e9}X"), "{text:?}");
        pty.kill().expect("kill");
        broadcaster.abort();
    }

    /// R3-093: a viewer fed the decoded text shows what the terminal that
    /// parsed the bytes shows, wherever the reads cut them.
    #[test]
    fn decoded_output_draws_what_the_parser_draws() {
        let cases: [&[u8]; 14] = [
            b"\x80",              // lone continuation, C1 range
            b"\x9f",              // lone continuation, C1 range
            b"\xa0",              // lone continuation above C1
            b"\x80\x80\x80",      // several of them
            b"\xc0\xaf",          // overlong two bytes
            b"\xe0\x80\x80",      // overlong three bytes
            b"\xed\xa0\x80",      // surrogate
            b"\xf4\x90\x80\x80",  // past U+10FFFF
            b"\xf5\x80\x80\x80",  // lead byte that never is one
            b"\xff\xfe",          // never UTF-8
            b"\xe9 ",             // Latin-1 before a space
            b"\xf0\x9f\x98z",     // cut short by ASCII
            b"\xe2\x94\x1b[31mr", // cut short by an escape
            b"\xc3\xc3\xa9",      // cut short by another lead
        ];
        for bad in cases {
            let input = [b"A".as_slice(), bad, b"|END"].concat();
            let screen = |term: &Terminal| {
                let cursor = term.cursor();
                (term.content(), cursor.col, cursor.row)
            };
            for cut in 0..=input.len() {
                let mut server = Terminal::new(40, 3);
                let mut viewer = Terminal::new(40, 3);
                let mut pending = Vec::new();
                for part in [&input[..cut], &input[cut..]] {
                    server.process(part);
                    pending.extend_from_slice(part);
                    viewer.process(take_complete_utf8(&mut pending).as_bytes());
                }
                assert_eq!(screen(&viewer), screen(&server), "{bad:?} cut at {cut}");
            }
        }
    }

    #[test]
    fn a_split_character_waits_and_a_bad_byte_does_not() {
        let cases: [(&[u8], &str, &[u8]); 6] = [
            (b"a\xe2\x94", "a", b"\xe2\x94"),
            (b"a\xff", "a\u{FFFD}", b""),
            (b"\xffz", "\u{FFFD}z", b""),
            (b"\xe2z", "\u{FFFD}z", b""),
            (b"\xc0\xaf", "\u{FFFD}\u{FFFD}", b""),
            (b"\xf0\x9f\x98", "", b"\xf0\x9f\x98"),
        ];
        for (input, text, held) in cases {
            let mut pending = input.to_vec();
            assert_eq!(take_complete_utf8(&mut pending), text, "{input:?}");
            assert_eq!(pending, held, "{input:?}");
        }
    }

    fn producing_session() -> (Arc<StreamSessionState>, Arc<RwLock<Terminal>>) {
        let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 10_000)));
        let session = Arc::new(StreamSessionState::new(
            "producer".into(),
            Arc::clone(&terminal),
            None,
            true,
        ));
        (session, terminal)
    }

    /// s3-04: a viewer who joins on the alternate screen gets the main
    /// screen's images when the terminal leaves it, and only then.
    #[test]
    fn leaving_the_alternate_screen_sends_images_a_joiner_missed() {
        for joined in [true, false] {
            let (session, terminal) = producing_session();
            let producer = session.output_producer();
            let mut term = terminal.write();
            term.process(b"\x1b_Ga=T,f=24,q=2,s=1,v=1;/wAA\x1b\\\x1b[?1049h");
            producer.queue_events(&mut term);
            producer.state.lock().queue.clear();
            drop(term);
            if joined {
                session.build_connect_message("late", false, false);
            }
            let mut term = terminal.write();
            term.process(b"\x1b[?1049l");
            for round in 0..2 {
                producer.queue_events(&mut term);
                let frames = producer
                    .state
                    .lock()
                    .queue
                    .drain(..)
                    .filter(|chunk| {
                        matches!(
                            chunk.event.as_deref(),
                            Some(ServerMessage::InlineImage { .. })
                        )
                    })
                    .count();
                assert_eq!(frames, usize::from(joined && round == 0), "joined {joined}");
            }
        }
    }

    /// Output text and resizes as a viewer receives them, neighbouring text
    /// joined.
    async fn received(rx: &mut broadcast::Receiver<ServerMessage>, until: &str) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        let mut text = false;
        while !seen.last().is_some_and(|s| s.ends_with(until)) {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .unwrap_or_else(|_| panic!("no {until:?}: {seen:?}"))
                .expect("broadcast open");
            match msg {
                ServerMessage::Output { data, .. } => {
                    match seen.last_mut().filter(|_| text) {
                        Some(last) => last.push_str(&data),
                        None => seen.push(data),
                    }
                    text = true;
                }
                ServerMessage::Resize { cols, rows } => {
                    seen.push(format!("{cols}x{rows}"));
                    text = false;
                }
                _ => {}
            }
        }
        seen
    }

    /// Output, a resize and the tail of a cut character reach the viewer in
    /// the order they happened. Everything is queued before the broadcaster
    /// starts, so no timing decides the order.
    #[tokio::test]
    async fn resizes_and_held_tails_keep_their_place_in_the_stream() {
        let (session, _terminal) = producing_session();
        let producer = session.output_producer();
        let mut rx = session.broadcast_tx.subscribe();
        producer.applied(b"before\xe2\x94", (80, 24));
        producer.applied(b"\x80", (80, 24));
        producer.applied(&[], (100, 30));
        producer.applied(b"cut\xe2", (100, 30));
        producer.finish();
        producer.applied(b"next", (100, 30));
        let pump = Arc::clone(&producer);
        tokio::task::spawn_blocking(move || pump.pump())
            .await
            .expect("pump");
        let broadcaster = {
            let session = Arc::clone(&session);
            tokio::spawn(async move { session.output_broadcaster_loop().await })
        };
        assert_eq!(
            received(&mut rx, "next").await,
            ["before\u{2500}", "100x30", "cutnext"]
        );
        session.shutdown("done".into());
        broadcaster.await.expect("broadcaster");
    }

    /// More reads than the channel holds are delivered late, never dropped,
    /// so the count a joiner's cut relies on stays exact.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_full_channel_delays_output_and_a_later_join_loses_nothing() {
        const READS: usize = 3_000;
        let (session, terminal) = producing_session();
        let producer = session.output_producer();
        let reader = {
            let producer = Arc::clone(&producer);
            tokio::task::spawn_blocking(move || {
                for n in 1..=READS {
                    let line = format!("L{n}\r\n");
                    {
                        let mut term = terminal.write();
                        term.process(line.as_bytes());
                        producer.applied(line.as_bytes(), term.size());
                    }
                    producer.pump();
                }
            })
        };
        // Let the producer fill the channel before anything drains it.
        while session.output_tx.capacity() > 0 {
            tokio::task::yield_now().await;
        }
        let broadcaster = {
            let session = Arc::clone(&session);
            tokio::spawn(async move { session.output_broadcaster_loop().await })
        };
        reader.await.expect("reader");
        let (_, mut rx, mut cut) = session.join_output("viewer", false, false);
        producer.applied(b"END", (80, 24));
        let pump = Arc::clone(&producer);
        tokio::task::spawn_blocking(move || pump.pump())
            .await
            .expect("pump");
        let mut streamed = String::new();
        while !streamed.ends_with("END") {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .expect("the tail arrives")
                .expect("broadcast open");
            if let Some(ServerMessage::Output { data, .. }) = cut.apply(msg) {
                streamed.push_str(&data);
            }
        }
        assert_eq!(streamed, "END");
        session.shutdown("done".into());
        broadcaster.await.expect("broadcaster");
    }

    /// A full reset redraws everything, and must not be read as the payload
    /// of the sequence the prefix left open.
    #[test]
    fn a_reset_drops_an_unused_prefix() {
        let cut = OutputCut {
            prefix: "\x1b_Ga=T;AAAA".to_string(),
            ..OutputCut::default()
        };
        for reset in [SCREEN_RESET, "\x1bc"] {
            let mut cut = OutputCut {
                prefix: cut.prefix.clone(),
                ..OutputCut::default()
            };
            let restore = ServerMessage::output(format!("{reset}retargeted"));
            let Some(ServerMessage::Output { data, .. }) = cut.apply(restore) else {
                panic!("delivered");
            };
            assert!(data.starts_with(reset), "{data:?}");
            let mut viewer = Terminal::new(40, 5);
            viewer.process(data.as_bytes());
            if reset == SCREEN_RESET {
                assert!(viewer.content().starts_with("retargeted"), "{data:?}");
            }
        }
    }

    /// A refresh's cut is the difference of two counts that wrap.
    #[test]
    fn a_refresh_cut_survives_the_counts_wrapping() {
        let (session, _terminal) = producing_session();
        session.output_producer();
        *session.output_sent.lock() = u64::MAX - 1;
        if let Some(applied) = &*session.output_applied.read() {
            applied.store(3, Ordering::Release);
        }
        let rx = session.broadcast_tx.subscribe();
        let (_, mut cut) = session.resnapshot(&rx, |_| ());
        assert!(cut
            .apply(ServerMessage::output("12345".to_string()))
            .is_none());
        assert!(cut.apply(ServerMessage::output("6".to_string())).is_some());
    }

    /// Resizes the snapshot already reflects are dropped with the covered
    /// text, the one at the very end of it included; later ones arrive.
    #[tokio::test]
    async fn a_joiner_is_not_resized_back_through_what_its_snapshot_holds() {
        for text_after_last_resize in ["c", ""] {
            let (session, terminal) = producing_session();
            let producer = session.output_producer();
            let apply = |text: &str, size: (usize, usize)| {
                let mut term = terminal.write();
                term.resize(size.0, size.1);
                term.process(text.as_bytes());
                producer.applied(text.as_bytes(), size);
            };
            apply("a", (80, 24));
            apply("", (60, 20));
            apply("b", (60, 20));
            apply("", (100, 30));
            apply(text_after_last_resize, (100, 30));
            let (_, mut rx, mut cut) = session.join_output("viewer", false, false);
            apply("", (90, 25));
            apply("NEW", (90, 25));
            let pump = Arc::clone(&producer);
            tokio::task::spawn_blocking(move || pump.pump())
                .await
                .expect("pump");
            let broadcaster = {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await })
            };
            let mut seen = Vec::new();
            while seen.last().map(String::as_str) != Some("NEW") {
                let msg = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                    .await
                    .expect("the new output arrives")
                    .expect("broadcast open");
                match cut.apply(msg) {
                    Some(ServerMessage::Output { data, .. }) => seen.push(data),
                    Some(ServerMessage::Resize { cols, rows }) => {
                        seen.push(format!("{cols}x{rows}"))
                    }
                    _ => {}
                }
            }
            assert_eq!(seen, ["90x25", "NEW"], "{text_after_last_resize:?}");
            session.shutdown("done".into());
            broadcaster.await.expect("broadcaster");
        }
    }

    #[test]
    fn a_lag_resync_replays_the_images_its_reset_clears() {
        let (session, terminal) = producing_session();
        terminal
            .write()
            .process(b"\x1b_Ga=T,f=24,s=1,v=1,i=7;/wAA\x1b\\");
        assert_eq!(terminal.read().all_graphics().len(), 1);
        let frames = session.lag_resync_frames();
        assert!(frames
            .iter()
            .any(|f| matches!(f, ServerMessage::InlineImage { .. })));
    }

    /// A viewer that lagged is not a fresh terminal: the resync must end
    /// every mode that was turned off while its frames were lost.
    #[test]
    fn a_lag_resync_converges_a_viewer_with_stale_modes() {
        let (session, terminal) = producing_session();
        let history: String = (1..=60).map(|n| format!("L{n}\r\n")).collect();
        terminal.write().process(history.as_bytes());
        let mut viewer = Terminal::with_scrollback(80, 24, 10_000);
        let join = |viewer: &mut Terminal| {
            let restore = terminal.read().export_screen_restore_sequence();
            viewer.process(restore.as_bytes());
        };
        join(&mut viewer);
        let stale: &[u8] = b"\x1b[?1049h\x1b[4h\x1b[?69h\x1b[10;20s\x1b[3;10r\x1b[?6h\x1b(0";
        viewer.process(stale);
        terminal.write().process(b"\x1b]2;now\x07after\r\n");

        for frame in session.lag_resync_frames() {
            if let ServerMessage::Output { data, .. } = frame {
                viewer.process(data.as_bytes());
            }
        }

        let probe = "\x1b[1;1Hqqqq\x1b[1;1Hxx";
        viewer.process(probe.as_bytes());
        terminal.write().process(probe.as_bytes());
        let term = terminal.read();
        assert!(!viewer.is_alt_screen_active(), "alternate screen");
        assert_eq!(viewer.content(), term.content());
        assert_eq!(
            viewer.grid().scrollback_len(),
            term.grid().scrollback_len(),
            "history"
        );
        assert_eq!(
            viewer.export_screen_restore_sequence(),
            term.export_screen_restore_sequence()
        );
    }

    /// The restore leaves colors out, so the frames add the ones a program
    /// set, and a host's theme never.
    #[test]
    fn a_session_without_program_colors_sends_no_color_sequence_on_connect() {
        let (session, terminal) = producing_session();
        {
            let mut term = terminal.write();
            term.set_default_fg(crate::color::Color::Rgb(1, 2, 3));
            term.set_default_bg(crate::color::Color::Rgb(4, 5, 6));
            term.set_cursor_color(crate::color::Color::Rgb(7, 8, 9));
            term.set_ansi_palette_color(1, crate::color::Color::Rgb(10, 11, 12))
                .expect("index");
        }
        let (ServerMessage::Connected { initial_screen, .. }, ..) =
            session.join_output("viewer", false, false)
        else {
            panic!("connect message");
        };
        let screen = initial_screen.expect("a screen");
        for osc in ["]4;", "]10;", "]11;", "]12;"] {
            assert!(!screen.contains(osc), "{screen:?}");
        }
    }

    /// A lag resync repeats the title, badge and pointer shape that a
    /// session announces from its terminal, and only then.
    #[test]
    fn a_lag_resync_repeats_the_state_a_producer_announces() {
        let (session, terminal) = producing_session();
        terminal
            .write()
            .process(b"\x1b]0;TITLE\x07\x1b]1337;SetBadgeFormat=QkFER0U=\x07\x1b]22;pointer\x07");
        assert_eq!(session.lag_resync_frames().len(), 2, "no producer");

        session
            .output_producer()
            .queue_events(&mut terminal.write());
        let frames = session.lag_resync_frames();
        assert!(frames
            .iter()
            .any(|f| matches!(f, ServerMessage::Title { title } if title == "TITLE")));
        assert!(frames.iter().any(
            |f| matches!(f, ServerMessage::BadgeChanged { badge: Some(badge) } if badge == "BADGE")
        ));
        assert!(frames.iter().any(|f| matches!(
            f,
            ServerMessage::PointerShapeChanged { shape: Some(shape) } if shape == "pointer"
        )));
    }

    /// r7-new-code-11: a joining viewer is sent the bars held, and only by a
    /// session that would announce their removal.
    #[test]
    fn a_joining_viewer_is_sent_the_held_progress_bars() {
        let (session, terminal) = producing_session();
        terminal.write().process(b"\x1b]934;set;one;percent=10\x07");
        assert!(
            session.held_progress_bar_messages().is_empty(),
            "no producer"
        );
        let producer = session.output_producer();
        producer.queue_events(&mut terminal.write());
        terminal.write().process(b"\x1b]934;set;two;percent=20\x07");
        let mut bars: Vec<_> = session
            .held_progress_bar_messages()
            .into_iter()
            .map(|frame| match frame {
                ServerMessage::ProgressBarChanged {
                    action,
                    id,
                    percent,
                    ..
                } => (action, id, percent),
                other => panic!("{other:?}"),
            })
            .collect();
        bars.sort();
        let set = |id: &str, percent| ("set".to_string(), id.to_string(), Some(percent));
        assert_eq!(bars, [set("one", 10), set("two", 20)]);
        terminal
            .write()
            .process(b"\x1b]934;remove;one\x07\x1b]934;remove;two\x07");
        assert!(session.held_progress_bar_messages().is_empty());
    }

    /// r7-mirror-02: a string the pane ends with an 8-bit ST ends for the
    /// viewers too, also one that was open when the producer started.
    #[test]
    fn an_8_bit_st_reaches_a_viewer_as_a_terminator() {
        for string in [&b"\x1bPq~"[..], b"\x1bP$qm", b"\x1b_Ga=q,i=1;AAAA"] {
            let whole = [string, b"\x9cafter"].concat();
            for at in 0..=whole.len() {
                let mut decoder = OutputDecoder::default();
                let text = decoder.decode(&whole[..at]) + &decoder.decode(&whole[at..]);
                assert_eq!(
                    text.as_bytes(),
                    [string, b"\x1b\\after"].concat(),
                    "at {at}"
                );
            }
            let mut joined = OutputDecoder::default();
            joined.reset(string);
            assert_eq!(joined.decode(b"\x9cafter"), "\x1b\\after");
        }
        let mut decoder = OutputDecoder::default();
        let plain = "\x1b]0;\u{dc}\x07 \u{dc}";
        assert_eq!(decoder.decode(plain.as_bytes()), plain);
    }

    /// A lag resync replaces the viewer's progress bars with the ones held,
    /// so a removal among the lost frames is made good.
    #[test]
    fn a_lag_resync_replaces_the_progress_bars() {
        let (session, terminal) = producing_session();
        terminal.write().process(
            b"\x1b]934;set;kept;percent=10;label=K\x07\x1b]934;set;gone;percent=20\x07\x1b]934;remove;gone\x07",
        );
        let bars = |session: &StreamSessionState| -> Vec<(String, String, Option<u8>)> {
            session
                .lag_resync_frames()
                .into_iter()
                .filter_map(|frame| match frame {
                    ServerMessage::ProgressBarChanged {
                        action,
                        id,
                        percent,
                        ..
                    } => Some((action, id, percent)),
                    _ => None,
                })
                .collect()
        };
        assert!(bars(&session).is_empty(), "no producer");

        session
            .output_producer()
            .queue_events(&mut terminal.write());
        let remove_all = ("remove_all".to_string(), String::new(), None);
        assert_eq!(
            bars(&session),
            [
                remove_all.clone(),
                ("set".to_string(), "kept".to_string(), Some(10))
            ]
        );
        terminal.write().process(b"\x1b]934;remove;kept\x07");
        assert_eq!(bars(&session), [remove_all]);
    }

    /// A viewer's theme is the host's: `set_theme`'s, else the colours
    /// configured on the terminal, never a program's.
    #[test]
    fn the_connect_theme_is_the_hosts_colors() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("s".into(), Arc::clone(&terminal), None, true);
        let theme =
            |session: &StreamSessionState| match session.build_connect_message("v", false, false) {
                ServerMessage::Connected { theme, .. } => theme,
                other => panic!("not connected: {other:?}"),
            };
        terminal
            .write()
            .process(b"\x1b]11;#010203\x07\x1b]4;1;#040506\x07");
        assert!(theme(&session).is_none(), "a program's colours");

        {
            let mut term = terminal.write();
            term.set_default_bg(crate::color::Color::Rgb(7, 8, 9));
            term.set_ansi_palette_color(2, crate::color::Color::Rgb(10, 11, 12))
                .expect("index");
            term.process(b"\x1b]11;#010203\x07");
        }
        let held = theme(&session).expect("configured colours");
        assert_eq!(held.name, "terminal");
        assert_eq!(held.background, (7, 8, 9));
        assert_eq!(
            held.foreground,
            crate::color::Color::Named(crate::color::NamedColor::White).to_rgb()
        );
        assert_eq!(held.normal[2], (10, 11, 12));
        assert_eq!(held.normal[1], (0xB4, 0x3C, 0x2A), "OSC 4 is the program's");

        *session.theme.write() = Some(ThemeInfo {
            name: "set".into(),
            ..held
        });
        assert_eq!(theme(&session).expect("set").name, "set");
    }

    /// A lag resync repeats a mirror's working directory as the handshake
    /// names it, and nothing when none is known.
    #[test]
    fn a_lag_resync_repeats_the_mirrors_directory() {
        let (session, _) = producing_session();
        *session.graphics_panes.write() = Some(Default::default());
        let directory = || {
            session
                .lag_resync_frames()
                .into_iter()
                .find_map(|f| match f {
                    ServerMessage::CwdChanged {
                        old_cwd: None,
                        new_cwd,
                        hostname,
                        username: None,
                        timestamp: None,
                        is_local,
                    } => Some((new_cwd, hostname, is_local)),
                    _ => None,
                })
        };
        session.update_mux_cwd("/srv/x".into(), Some("elsewhere.invalid".into()));
        let ServerMessage::Connected {
            cwd,
            cwd_hostname,
            cwd_is_local,
            ..
        } = session.build_connect_message("viewer", false, false)
        else {
            panic!("connect message");
        };
        let want = (cwd.expect("cwd"), cwd_hostname, cwd_is_local);
        assert_eq!(want.2, Some(false));
        assert_eq!(directory(), Some(want));

        session.clear_mux_cwd();
        assert_eq!(directory(), None);
    }

    /// A viewer that joins now, one that refreshes and one that lagged, each
    /// holding what `session` sent it.
    fn late_viewers(
        session: &StreamSessionState,
        terminal: &RwLock<Terminal>,
    ) -> [(&'static str, Terminal); 3] {
        let (ServerMessage::Connected { initial_screen, .. }, ..) =
            session.join_output("viewer", false, false)
        else {
            panic!("connect message");
        };
        let mut joined = Terminal::new(80, 24);
        joined.process(initial_screen.expect("a screen").as_bytes());

        let replies = crate::streaming::server::StreamingServer::build_refresh_replies(
            &terminal.read(),
            false,
        );
        let Some(ServerMessage::Refresh { screen_content, .. }) = replies.first() else {
            panic!("refresh");
        };
        let mut refreshed = Terminal::new(80, 24);
        refreshed.process(screen_content.as_bytes());

        let mut lagged = Terminal::new(80, 24);
        for frame in session.lag_resync_frames() {
            if let ServerMessage::Output { data, .. } = frame {
                lagged.process(data.as_bytes());
            }
        }
        [
            ("join", joined),
            ("refresh", refreshed),
            ("lag resync", lagged),
        ]
    }

    /// A viewer that arrives while a full-screen program runs has the shell's
    /// keyboard flags again when the program ends.
    #[test]
    fn late_viewers_get_the_main_screens_keyboard_state() {
        let (session, terminal) = producing_session();
        terminal
            .write()
            .process(b"\x1b[>3u\x1b[>5uMAIN\x1b[?1049h\x1b[2JALT\x1b[>8u");
        for (name, mut viewer) in late_viewers(&session, &terminal) {
            assert_eq!(viewer.keyboard_flags(), 8, "{name}");
            viewer.process(b"\x1b[?1049l");
            assert_eq!(viewer.keyboard_flags(), 5, "{name}");
            viewer.process(b"\x1b[<u");
            assert_eq!(viewer.keyboard_flags(), 3, "{name}");
        }
    }

    /// Sixel display mode and the DECSACE extent change what later output
    /// does, so a late viewer has to hold them.
    #[test]
    fn late_viewers_get_the_sixel_display_mode_and_the_decsace_extent() {
        let (session, terminal) = producing_session();
        let mut text = "\x1b[H".to_string() + &"x".repeat(160);
        text.push_str("\x1b[?80h\x1b[1*x\x1b[5;1H");
        terminal.write().process(text.as_bytes());
        let after: &[u8] = b"\x1b[1;5;2;10;7$r\x1bPq#0;2;100;0;0#0!40~-!40~-!40~-\x1b\\AFTER";
        let seen = |term: &Terminal| {
            let reversed = (0..2)
                .flat_map(|row| (0..80).map(move |col| (col, row)))
                .filter(|&(col, row)| {
                    let cell = term.active_grid().get(col, row);
                    cell.is_some_and(|cell| cell.flags().reverse())
                })
                .count();
            (reversed, term.cursor().row)
        };
        let viewers = late_viewers(&session, &terminal);
        terminal.write().process(after);
        let want = seen(&terminal.read());
        for (name, mut viewer) in viewers {
            viewer.process(after);
            assert_eq!(seen(&viewer), want, "{name}");
        }
    }

    /// With both modes off nothing is added.
    #[test]
    fn modes_that_are_off_add_nothing_to_the_replayed_state() {
        let terminal = Terminal::new(80, 24);
        assert_eq!(
            keyboard_state_sequences(&terminal),
            keyboard_push_sequences(&[], 0) + "\x1b[>4;0m"
        );
    }

    /// A viewer gets the whole keyboard stack, so it follows a nested
    /// program's pop back to the shell's flags. Only the newest 16 entries
    /// are sent.
    #[test]
    fn a_viewer_follows_a_keyboard_pop() {
        let (session, terminal) = producing_session();
        terminal.write().process(b"\x1b[>5u\x1b[>7u");
        let mut viewer = Terminal::new(80, 24);
        for frame in session.lag_resync_frames() {
            if let ServerMessage::Output { data, .. } = frame {
                viewer.process(data.as_bytes());
            }
        }
        assert_eq!(viewer.keyboard_flags(), 7);
        viewer.process(b"\x1b[<1u");
        assert_eq!(viewer.keyboard_flags(), 5);

        for flags in 1..=20 {
            terminal.write().push_keyboard_flags(flags);
        }
        let mut viewer = Terminal::new(80, 24);
        viewer.process(keyboard_state_sequences(&terminal.read()).as_bytes());
        assert_eq!(viewer.keyboard_flags(), 20);
        assert_eq!(viewer.keyboard_stack().len(), 16);
    }

    /// A join, a refresh and a lag resync show the program's colors, also on
    /// a viewer that still holds colors the program has since reset.
    #[test]
    fn program_colors_reach_joining_refreshing_and_lagged_viewers() {
        let (session, terminal) = producing_session();
        terminal.write().process(
            b"\x1b]4;1;#102030\x07\x1b]10;#405060\x07\x1b]11;#708090\x07\x1b]12;#a0b0c0\x07",
        );
        terminal.write().process(b"\x1b[>5u\x1b[>4;2m");
        let keys = |term: &Terminal| (term.keyboard_flags(), term.modify_other_keys_mode());
        let colors = |term: &Terminal| {
            (
                term.get_ansi_color(1),
                term.get_ansi_color(2),
                term.default_fg(),
                term.default_bg(),
                term.cursor_color(),
            )
        };
        let want = colors(&terminal.read());

        let (ServerMessage::Connected { initial_screen, .. }, ..) =
            session.join_output("viewer", false, false)
        else {
            panic!("connect message");
        };
        let mut joined = Terminal::new(80, 24);
        joined.process(initial_screen.expect("a screen").as_bytes());
        assert_eq!(colors(&joined), want, "join");
        assert_eq!(keys(&joined), (5, 2), "join");

        let stale: &[u8] = b"\x1b]4;2;#ffffff\x07\x1b]10;#ffffff\x07";
        let mut refreshed = Terminal::new(80, 24);
        refreshed.process(stale);
        let replies = crate::streaming::server::StreamingServer::build_refresh_replies(
            &terminal.read(),
            false,
        );
        let Some(ServerMessage::Refresh { screen_content, .. }) = replies.first() else {
            panic!("refresh");
        };
        refreshed.process(b"\x1bc");
        refreshed.process(screen_content.as_bytes());
        assert_eq!(colors(&refreshed), want, "refresh");
        assert_eq!(keys(&refreshed), (5, 2), "refresh");

        let mut lagged = Terminal::new(80, 24);
        lagged.process(stale);
        for frame in session.lag_resync_frames() {
            if let ServerMessage::Output { data, .. } = frame {
                lagged.process(data.as_bytes());
            }
        }
        assert_eq!(colors(&lagged), want, "lag resync");
        assert_eq!(keys(&lagged), (5, 2), "lag resync");

        // The program's pop leaves no flags behind on any viewer.
        for viewer in [&mut joined, &mut refreshed, &mut lagged] {
            viewer.process(b"\x1b[<u");
            assert_eq!(viewer.keyboard_flags(), 0);
        }
        terminal.write().process(b"\x1b[<u");
        assert_eq!(terminal.read().keyboard_flags(), 0);
    }

    /// The pane's tab stops went back to default while the viewer lagged.
    #[test]
    fn a_lag_resync_drops_tab_stops_the_pane_no_longer_has() {
        let (session, terminal) = producing_session();
        let mut viewer = Terminal::new(80, 24);
        viewer.process(b"\x1b[3g\x1b[5G\x1bH\r");

        for frame in session.lag_resync_frames() {
            if let ServerMessage::Output { data, .. } = frame {
                viewer.process(data.as_bytes());
            }
        }

        viewer.process(b"\r\tx");
        terminal.write().process(b"\r\tx");
        let term = terminal.read();
        assert_eq!(viewer.cursor().col, term.cursor().col);
        assert_eq!(viewer.get_tab_stops(), term.get_tab_stops());
    }

    /// Millions of resizes wrap the shared counts; the cut stays exact.
    #[tokio::test]
    async fn a_joiners_cut_survives_the_counts_wrapping() {
        let (session, _terminal) = producing_session();
        let producer = session.output_producer();
        producer.applied.store(u64::MAX - 1, Ordering::Release);
        *session.output_sent.lock() = u64::MAX - 1;
        producer.resize((100, 30));
        producer.applied(b"held", (100, 30));
        let (_, _rx, cut) = session.join_output("viewer", false, false);
        assert_eq!((cut.skip, cut.resizes), (4, 1));
    }

    /// The forwarder reports the size on every wake: only a change queues.
    #[test]
    fn a_size_is_announced_when_it_changes_or_is_asked_for() {
        let (session, _terminal) = producing_session();
        let producer = session.output_producer();
        producer.applied(&[], (80, 24));
        producer.applied(&[], (100, 30));
        producer.applied(&[], (100, 30));
        producer.resize((100, 30));
        let queued: Vec<_> = producer
            .state
            .lock()
            .queue
            .iter()
            .map(|c| c.resize)
            .collect();
        assert_eq!(queued, [Some((100, 30)), Some((100, 30))]);
    }

    /// A resize waiting in the queue does not move a joiner's cut.
    #[tokio::test]
    async fn a_queued_resize_leaves_the_joiners_cut_exact() {
        let (session, _terminal) = producing_session();
        let producer = session.output_producer();
        producer.applied(b"old", (80, 24));
        producer.applied(b"older", (100, 30));
        let (_, mut rx, mut cut) = session.join_output("viewer", false, false);
        producer.applied(b"NEW", (100, 30));
        let pump = Arc::clone(&producer);
        tokio::task::spawn_blocking(move || pump.pump())
            .await
            .expect("pump");
        let broadcaster = {
            let session = Arc::clone(&session);
            tokio::spawn(async move { session.output_broadcaster_loop().await })
        };
        let mut streamed = String::new();
        while !streamed.ends_with("NEW") {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .expect("the new output arrives")
                .expect("broadcast open");
            if let Some(ServerMessage::Output { data, .. }) = cut.apply(msg) {
                streamed.push_str(&data);
            }
        }
        assert_eq!(streamed, "NEW");
        session.shutdown("done".into());
        broadcaster.await.expect("broadcaster");
    }

    /// A closed session's producer must not stay parked on a full channel.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_releases_a_producer_waiting_on_a_full_channel() {
        let (session, _terminal) = producing_session();
        let producer = session.output_producer();
        for _ in 0..1_500 {
            producer.applied(b"x", (80, 24));
        }
        let pump = tokio::task::spawn_blocking(move || producer.pump());
        while session.output_tx.capacity() > 0 {
            tokio::task::yield_now().await;
        }
        session.shutdown("closed".into());
        session.output_broadcaster_loop().await;
        tokio::time::timeout(std::time::Duration::from_secs(90), pump)
            .await
            .expect("pump returns")
            .expect("pump");
    }

    /// Highest and lowest `L<n>` counter in `text`, plus whether the
    /// counters it holds run consecutively.
    fn counter_span(text: &str) -> Option<(u64, u64, bool)> {
        let mut nums = Vec::new();
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'L' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
                let end = text[i + 1..]
                    .find(|c: char| !c.is_ascii_digit())
                    .map_or(text.len(), |e| i + 1 + e);
                nums.push(text[i + 1..end].parse::<u64>().expect("digits"));
                i = end;
            } else {
                i += 1;
            }
        }
        let first = *nums.first()?;
        let last = *nums.last()?;
        let consecutive = nums.windows(2).all(|w| w[1] == w[0] + 1);
        Some((first, last, consecutive))
    }

    /// ST-022: a viewer joining a session whose producer is mid-flood must
    /// see the first streamed line directly after the snapshot's last line:
    /// no line lost in the gap between the snapshot and the subscription,
    /// none replayed from output the snapshot already holds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_joining_viewer_streams_on_from_exactly_where_its_snapshot_ends() {
        const LINES: u64 = 60_000;
        let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 200_000)));
        let session = Arc::new(StreamSessionState::new(
            "st022".into(),
            Arc::clone(&terminal),
            None,
            true,
        ));
        let applied = Arc::new(AtomicU64::new(0));
        *session.output_applied.write() = Some(Arc::clone(&applied));
        let broadcaster = {
            let session = Arc::clone(&session);
            tokio::spawn(async move { session.output_broadcaster_loop().await })
        };

        // Line progress places the joins, not a clock: at its line a joiner is
        // told to join, the producer keeps the flood going for JOIN_WINDOW
        // lines so output is in flight around the join, and only then waits
        // for it. A busy host cannot push a join past the end of the flood.
        const JOIN_AT: [u64; 8] = [500, 7_000, 14_000, 21_000, 28_000, 35_000, 42_000, 49_000];
        const JOIN_WINDOW: u64 = 3_000;
        let hang = Duration::from_secs(90);
        let mut go = Vec::new();
        let mut joined = Vec::new();
        let mut joiners = Vec::new();
        for _ in JOIN_AT {
            let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
            let (joined_tx, joined_rx) = std::sync::mpsc::channel::<()>();
            go.push(Some(go_tx));
            joined.push(joined_rx);
            let session = Arc::clone(&session);
            joiners.push(tokio::spawn(async move {
                go_rx
                    .await
                    .expect("the producer reaches this joiner's line");
                let (connect, mut rx, mut cut) = session.join_output("viewer", false, false);
                joined_tx.send(()).expect("the producer waits");
                let ServerMessage::Connected { initial_screen, .. } = connect else {
                    panic!("connect message");
                };
                let snapshot = initial_screen.expect("initial screen");
                let mut streamed = String::new();
                let end = format!("L{LINES}\r\n");
                let deadline = tokio::time::Instant::now() + hang;
                while !streamed.ends_with(&end) {
                    let msg = tokio::time::timeout_at(deadline, rx.recv())
                        .await
                        .expect("the stream reaches the last line")
                        .expect("the viewer keeps up with the broadcast");
                    if let Some(ServerMessage::Output { data, .. }) = cut.apply(msg) {
                        streamed.push_str(&data);
                    }
                }
                (counter_span(&snapshot), counter_span(&streamed))
            }));
        }

        // The producer is the mirror drain's shape: apply, count and cut the
        // chunk under the terminal lock, send it after releasing the lock.
        let producer = {
            let tx = session.get_output_sender();
            let terminal = Arc::clone(&terminal);
            let applied = Arc::clone(&applied);
            tokio::task::spawn_blocking(move || {
                for n in 1..=LINES {
                    for (i, at) in JOIN_AT.into_iter().enumerate() {
                        if n == at {
                            let go = go[i].take().expect("one join per line");
                            go.send(()).expect("the joiner waits");
                        }
                        if n == at + JOIN_WINDOW {
                            joined[i].recv_timeout(hang).expect("the joiner joins");
                        }
                    }
                    let text = format!("L{n}\r\n");
                    let chunk = {
                        let mut term = terminal.write();
                        term.process(text.as_bytes());
                        applied.fetch_add(text.len() as u64, Ordering::Release);
                        OutputChunk::plain(text)
                    };
                    tx.blocking_send(chunk).expect("broadcaster consumes");
                    if n % 97 == 0 {
                        std::thread::yield_now();
                    }
                }
            })
        };

        producer.await.expect("producer");

        let mut judged = 0;
        for joiner in joiners {
            let (snapshot, streamed) = joiner.await.expect("joiner");
            let (Some((_, snapshot_last, _)), Some((streamed_first, streamed_last, consecutive))) =
                (snapshot, streamed)
            else {
                panic!("a joiner saw no lines: {snapshot:?} / {streamed:?}");
            };
            judged += 1;
            assert_eq!(
                streamed_first,
                snapshot_last + 1,
                "snapshot ends at L{snapshot_last}, the stream resumes at L{streamed_first}"
            );
            assert!(consecutive, "the streamed lines run consecutively");
            assert_eq!(streamed_last, LINES, "the stream reaches the last line");
        }
        assert!(judged >= 3, "joins landed mid-flood: {judged}");

        session.shutdown("done".to_string());
        broadcaster.await.expect("broadcaster task");
    }

    /// `OutputCut` drops exactly the covered head of the stream: whole frames
    /// first, then the head of the straddling frame, on a character boundary.
    #[test]
    fn an_output_cut_drops_the_covered_head_and_nothing_else() {
        let frame = |data: &str| ServerMessage::output(data.to_string());
        let data_of = |msg: Option<ServerMessage>| match msg {
            Some(ServerMessage::Output { data, .. }) => Some(data),
            Some(_) => panic!("not an output frame"),
            None => None,
        };

        let mut cut = OutputCut {
            skip: 7,
            resizes: 0,
            queued: 0,
            ..Default::default()
        };
        assert_eq!(data_of(cut.apply(frame("abc"))), None, "whole frame");
        assert!(
            cut.apply(ServerMessage::title("t".into())).is_some(),
            "non-output frames pass and keep the cut pending"
        );
        assert_eq!(
            data_of(cut.apply(frame("defgh"))).as_deref(),
            Some("h"),
            "the straddling frame keeps its tail"
        );
        assert_eq!(data_of(cut.apply(frame("ij"))).as_deref(), Some("ij"));

        let mut cut = OutputCut {
            skip: 1,
            resizes: 0,
            queued: 0,
            ..Default::default()
        };
        assert_eq!(
            data_of(cut.apply(frame("éa"))).as_deref(),
            Some("a"),
            "a cut inside a character moves to the next boundary"
        );
    }

    /// ST-001: a shutdown that lands before the broadcaster loop is parked in
    /// its `select!` must still end the loop. `notify_waiters` stores no
    /// permit, so a loop that had not yet polled `notified()` slept forever
    /// holding an `Arc` to the session, its terminal and its scrollback.
    #[tokio::test]
    async fn shutdown_before_the_broadcaster_parks_still_ends_the_loop() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "early-shutdown".to_string(),
            terminal,
            None,
            true,
        ));
        let broadcaster_session = Arc::clone(&session);
        let broadcaster =
            tokio::spawn(async move { broadcaster_session.output_broadcaster_loop().await });
        // The spawned task has not been polled yet: shut down first.
        session.shutdown("closed before the loop first polled".to_string());
        tokio::time::timeout(std::time::Duration::from_secs(90), broadcaster)
            .await
            .expect("the broadcaster loop must end after a shutdown that preceded its first poll")
            .expect("broadcaster task");
        assert_eq!(
            Arc::strong_count(&session),
            1,
            "the loop released the session"
        );
    }

    /// One drained broadcaster `Output` frame as a test tuple: (data,
    /// damage generation, (start_row, end_row) ranges).
    type Frame = (String, Option<u64>, Vec<(u32, u32)>);

    #[tokio::test]
    async fn output_broadcaster_preserves_damage_only_chunk() {
        let session = Arc::new(StreamSessionState::new(
            "damage-only".into(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        ));
        let mut rx = session.broadcast_tx.subscribe();
        let tx = session.get_output_sender();
        let worker = Arc::clone(&session);
        let broadcaster = tokio::spawn(async move { worker.output_broadcaster_loop().await });

        tx.send(OutputChunk::with_damage(String::new(), 9, vec![(2, 4)]))
            .await
            .unwrap();
        let msg = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
            .await
            .expect("damage-only frame within the batch window")
            .unwrap();
        let ServerMessage::Output {
            data,
            damage,
            damage_generation,
            ..
        } = msg
        else {
            panic!("expected output");
        };
        assert!(data.is_empty());
        assert_eq!(damage_generation, Some(9));
        assert_eq!(damage.len(), 1);
        assert_eq!((damage[0].start_row, damage[0].end_row), (2, 4));
        session.shutdown("done".into());
        broadcaster.await.unwrap();
    }

    /// A batch never mixes kinds: a plain chunk queued between two
    /// damage-bearing chunks must not erase their damage. The three chunks
    /// below land inside one 16 ms window, so the pre-boundary code merged
    /// them into one frame and flushed it damageless — under load the
    /// daemon's mark chunks (OSC 7/133, no rows changed, no damage line
    /// from the mux gate) arrive exactly like this and every frame a client
    /// drained carried `damage_generation: None`. The damage-bearing chunks
    /// must flush with their own generation and ranges; the plain chunk
    /// flushes as its own damageless frame.
    #[tokio::test]
    async fn output_broadcaster_plain_chunk_does_not_poison_pending_damage() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "poison".to_string(),
            terminal,
            None,
            true,
        ));
        let mut rx = session.broadcast_tx.subscribe();
        let tx = session.get_output_sender();
        let broadcaster_session = Arc::clone(&session);
        let broadcaster =
            tokio::spawn(async move { broadcaster_session.output_broadcaster_loop().await });

        tx.send(OutputChunk::with_damage("A".into(), 5, vec![(0, 2)]))
            .await
            .expect("queued");
        tx.send(OutputChunk::plain("\x1b]7;file:///tmp cwd\x07".into()))
            .await
            .expect("queued");
        tx.send(OutputChunk::with_damage("B".into(), 6, vec![(4, 6)]))
            .await
            .expect("queued");
        let mut frames: Vec<Frame> = Vec::new();
        for msg in output_frames(&mut rx, 3).await {
            if let ServerMessage::Output {
                data,
                damage,
                damage_generation,
                ..
            } = msg
            {
                frames.push((
                    data,
                    damage_generation,
                    damage
                        .iter()
                        .map(|r| (r.start_row, r.end_row))
                        .collect::<Vec<_>>(),
                ));
            }
        }
        assert_eq!(
            frames,
            vec![
                ("A".to_string(), Some(5), vec![(0, 2)]),
                ("\x1b]7;file:///tmp cwd\x07".to_string(), None, Vec::new()),
                ("B".to_string(), Some(6), vec![(4, 6)]),
            ],
            "a plain chunk splits the batch instead of erasing the pending damage"
        );

        session.shutdown("done".to_string());
        broadcaster.await.expect("broadcaster task");
    }

    /// The boundary also protects the reverse order: damage arriving into a
    /// plain-poisoned batch flushes the plain frame first instead of staying
    /// poisoned, so the damage chunk keeps its generation and ranges. A
    /// plain-only stream still coalesces into one damageless frame (the
    /// conservative default is unchanged).
    #[tokio::test]
    async fn output_broadcaster_damage_chunk_flushes_pending_plain_batch() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "split-plain".to_string(),
            terminal,
            None,
            true,
        ));
        let mut rx = session.broadcast_tx.subscribe();
        let tx = session.get_output_sender();
        let broadcaster_session = Arc::clone(&session);
        let broadcaster =
            tokio::spawn(async move { broadcaster_session.output_broadcaster_loop().await });

        tx.send(OutputChunk::plain("\x1b]133;D\x07".into()))
            .await
            .expect("queued");
        tx.send(OutputChunk::with_damage("C".into(), 7, vec![(1, 3)]))
            .await
            .expect("queued");
        let mut frames: Vec<Frame> = Vec::new();
        for msg in output_frames(&mut rx, 2).await {
            if let ServerMessage::Output {
                data,
                damage,
                damage_generation,
                ..
            } = msg
            {
                frames.push((
                    data,
                    damage_generation,
                    damage
                        .iter()
                        .map(|r| (r.start_row, r.end_row))
                        .collect::<Vec<_>>(),
                ));
            }
        }
        assert_eq!(
            frames,
            vec![
                ("\x1b]133;D\x07".to_string(), None, Vec::new()),
                ("C".to_string(), Some(7), vec![(1, 3)]),
            ],
            "damage after a plain chunk flushes the plain frame instead of inheriting its poison"
        );

        session.shutdown("done".to_string());
        broadcaster.await.expect("broadcaster task");
    }

    /// The Lagged recovery a ws client gets after losing broadcast frames:
    /// an `Output` frame carrying the current screen-restore sequence, with
    /// no damage generation so the client full-scans. A lost output frame
    /// is the bare-ESC corruption, so the resync must carry the full
    /// screen, not a delta.
    #[test]
    fn screen_resync_frame_carries_the_current_screen_without_damage() {
        let mut terminal = Terminal::new(80, 24);
        terminal.process(b"before resync\r\nresync marker");
        let terminal = Arc::new(RwLock::new(terminal));
        let session = StreamSessionState::new("resync".to_string(), terminal, None, true);

        match session.screen_resync_frame() {
            ServerMessage::Output {
                data,
                damage_generation,
                ..
            } => {
                assert!(
                    data.contains("resync marker"),
                    "the resync replays the current screen, got {data:?}"
                );
                assert!(
                    damage_generation.is_none(),
                    "no damage generation: the client must full-scan"
                );
            }
            other => panic!("expected an Output frame, got {other:?}"),
        }
    }

    const BORDER_QUERY: &[u8] = b"\x1bP1+bcell-border;q\x1b\\";
    const FULL_BORDER_REPLY: &str =
        "\x1bP1+bcell-border;ok;1;pen,rect,half,center,palette,priority,style,round,outside,radius\x1b\\";
    const RECT_CENTER_REPLY: &str = "\x1bP1+bcell-border;ok;1;rect,center\x1b\\";

    /// The application's capability query, answered by the session terminal
    /// as the PTY would see it.
    fn border_query_reply(session: &StreamSessionState) -> String {
        let mut terminal = session.terminal.write();
        terminal.process(BORDER_QUERY);
        String::from_utf8_lossy(&terminal.drain_responses()).into_owned()
    }

    /// A session advertises the cell-border protocol while any present
    /// viewer declares support — so the application's capability query is
    /// answered — with the features every declaring viewer can draw, and
    /// withdraws the answer when the last declaring viewer leaves. An absent
    /// viewer's declaration changes nothing.
    #[test]
    fn cell_border_gate_follows_the_declaring_viewers() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("borders".to_string(), terminal, None, true);
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let all = "pen,rect,half,center,palette,priority,style,round,outside,radius";
        assert_eq!(
            border_query_reply(&session),
            "",
            "no viewer: never answered"
        );

        session.viewer_cell_border_support(a, all);
        assert_eq!(
            border_query_reply(&session),
            "",
            "an absent viewer cannot declare"
        );

        session.viewer_join(a, "web");
        session.viewer_cell_border_support(a, all);
        assert!(
            session.terminal.read().cell_borders_enabled(),
            "the protocol is enabled for the stream"
        );
        assert_eq!(border_query_reply(&session), FULL_BORDER_REPLY);

        session.viewer_join(b, "web");
        session.viewer_cell_border_support(b, "rect,center");
        assert_eq!(border_query_reply(&session), RECT_CENTER_REPLY);
        assert!(session.viewer_declares_cell_borders(b));

        // An empty list withdraws b's declaration: a alone draws everything.
        session.viewer_cell_border_support(b, "");
        assert!(!session.viewer_declares_cell_borders(b));
        assert_eq!(border_query_reply(&session), FULL_BORDER_REPLY);

        // A list of unknown names only is empty too.
        session.viewer_cell_border_support(b, "teleport");
        assert!(!session.viewer_declares_cell_borders(b));

        session.viewer_leave(a);
        assert_eq!(
            border_query_reply(&session),
            "",
            "no declaring viewer: withdrawn"
        );
        assert!(
            session.terminal.read().cell_borders_enabled(),
            "storing stays on once enabled: the state stays faithful"
        );
        session.viewer_leave(b);
    }

    /// `cell_border_support` is capped at the protocol's payload length: a
    /// longer declaration is dropped whole and leaves the gate as it was.
    #[test]
    fn an_oversized_cell_border_declaration_is_dropped() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("cap".to_string(), terminal, None, true);
        let a = uuid::Uuid::new_v4();
        session.viewer_join(a, "web");
        let long = "pen,".repeat(100);
        session.viewer_cell_border_support(a, &long);
        assert!(!session.viewer_declares_cell_borders(a));
        assert_eq!(border_query_reply(&session), "");
        session.viewer_leave(a);
    }

    /// A bordered session's `Connected` carries the snapshot taken with the
    /// screen; a session without borders carries none.
    #[test]
    fn connect_message_carries_the_border_snapshot() {
        let mut terminal = Terminal::new(80, 24);
        terminal.set_cell_borders(true);
        terminal.process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;fg;0;0;1;4\x1b\\");
        let terminal = Arc::new(RwLock::new(terminal));
        let session = StreamSessionState::new("snap".to_string(), terminal, None, true);
        match session.build_connect_message("client-1", false, false) {
            ServerMessage::Connected {
                cell_borders,
                initial_screen,
                ..
            } => {
                let borders = cell_borders.expect("a bordered session carries its snapshot");
                assert_eq!(borders.sets.len(), 1);
                assert_eq!(borders.sets[0].id, 1);
                assert_eq!(borders.sets[0].set.strokes[0].width, 16);
                assert_eq!(
                    borders
                        .rows
                        .iter()
                        .map(|r| (r.row, r.runs[0].col, r.runs[0].len))
                        .collect::<Vec<_>>(),
                    vec![(1, 2, 4)]
                );
                assert!(initial_screen.is_some());
            }
            other => panic!("expected Connected, got {other:?}"),
        }
        let plain = StreamSessionState::new(
            "plain".to_string(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        );
        match plain.build_connect_message("client-2", false, false) {
            ServerMessage::Connected { cell_borders, .. } => assert!(cell_borders.is_none()),
            other => panic!("expected Connected, got {other:?}"),
        }
    }

    /// The output broadcaster follows each Output frame of a bordered
    /// session with the border row update for the rows it changed, and
    /// sends nothing border-related for a session without borders.
    #[tokio::test]
    async fn output_broadcaster_follows_output_with_border_rows() {
        let mut terminal = Terminal::new(80, 24);
        terminal.set_cell_borders(true);
        let terminal = Arc::new(RwLock::new(terminal));
        let session = Arc::new(StreamSessionState::new(
            "rows".to_string(),
            Arc::clone(&terminal),
            None,
            true,
        ));
        let tx = session.get_output_sender();
        let mut rx = session.broadcast_tx.subscribe();
        let broadcaster = tokio::spawn({
            let session = Arc::clone(&session);
            async move { session.output_broadcaster_loop().await }
        });

        // Text alone on a session without borders: one frame, no borders.
        tx.send(OutputChunk::plain("hello".to_string()))
            .await
            .unwrap();
        let first = rx.recv().await.unwrap();
        assert!(matches!(first, ServerMessage::Output { .. }));
        assert!(
            rx.try_recv().is_err(),
            "no border frame for a borderless session"
        );

        // A border command reaching the terminal between two chunks.
        terminal
            .write()
            .process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;fg;0;0;1;4\x1b\\");
        tx.send(OutputChunk::plain(String::new())).await.unwrap();
        tx.send(OutputChunk::plain("!".to_string())).await.unwrap();
        let mut frames = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        while frames.len() < 2 {
            let Ok(frame) = tokio::time::timeout_at(deadline, rx.recv()).await else {
                break;
            };
            match frame {
                Ok(ServerMessage::ViewerPresence { .. }) => continue,
                Ok(frame) => frames.push(frame),
                Err(_) => break,
            }
        }
        assert!(
            matches!(frames[0], ServerMessage::Output { .. }),
            "the output frame first"
        );
        match &frames[1] {
            ServerMessage::CellBorderRows { sets, rows } => {
                assert_eq!(
                    sets.len(),
                    1,
                    "the set is defined with the first row that uses it"
                );
                assert_eq!(
                    rows.iter()
                        .map(|r| (r.row, r.runs.len()))
                        .collect::<Vec<_>>(),
                    vec![(1, 1)]
                );
            }
            other => panic!("expected border rows after the output, got {other:?}"),
        }
        session.shutdown("done".to_string());
        let _ = broadcaster.await;
    }

    /// Card 01a0efb2: `initial_screen` carries the terminal's scrollback,
    /// not just the live screen, so a late joiner sees history. The payload
    /// must replay into a fresh same-size terminal with the history in its
    /// scrollback and the live screen intact.
    #[tokio::test]
    async fn connect_message_initial_screen_carries_scrollback_history() {
        let mut terminal = Terminal::new(80, 24);
        for line in 0..30 {
            terminal.process(format!("HISTORY-{line:02}\r\n").as_bytes());
        }
        terminal.process(b"LIVE-PROMPT> ");
        let terminal = Arc::new(RwLock::new(terminal));
        let session = StreamSessionState::new("hist".to_string(), terminal, None, true);

        let screen = match session.build_connect_message("client-1", false, false) {
            ServerMessage::Connected { initial_screen, .. } => {
                initial_screen.expect("send_initial_screen=true produces a payload")
            }
            other => panic!("expected Connected, got {other:?}"),
        };
        assert!(
            screen.contains("HISTORY-05"),
            "scrolled-off history rides initial_screen"
        );

        let mut fresh = Terminal::new(80, 24);
        fresh.process(screen.as_bytes());
        assert!(
            fresh
                .export_scrollback(crate::terminal::ExportFormat::Plain, None)
                .contains("HISTORY-05"),
            "the replayed history sits in the fresh terminal's scrollback"
        );
        let visible = fresh.export_visible_screen_styled();
        assert!(visible.contains("LIVE-PROMPT"), "the live screen is intact");
        assert!(
            !visible.contains("HISTORY-05"),
            "history is not on the visible screen"
        );
    }

    /// A viewer that connects after the program asked for file drops learns it
    /// from the initial screen, and from a resync.
    #[tokio::test]
    async fn a_late_viewer_reads_the_drop_target_mode() {
        let mut terminal = Terminal::new(80, 24);
        terminal.process(b"\x1b[?2032h");
        let terminal = Arc::new(RwLock::new(terminal));
        let session = StreamSessionState::new("drop".to_string(), terminal, None, true);

        let ServerMessage::Connected { initial_screen, .. } =
            session.build_connect_message("client-1", false, false)
        else {
            panic!("expected Connected");
        };
        let ServerMessage::Output { data, .. } = session.screen_resync_frame() else {
            panic!("expected Output");
        };
        for screen in [initial_screen.expect("initial screen"), data] {
            let mut viewer = Terminal::new(80, 24);
            viewer.process(screen.as_bytes());
            assert!(viewer.drop_target_reporting());
        }
    }

    #[tokio::test]
    async fn test_session_state_client_count() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("sess".to_string(), terminal, None, true);

        assert_eq!(session.client_count(), 0);
        assert!(session.try_add_client(0)); // 0 = unlimited
        assert_eq!(session.client_count(), 1);
        assert!(session.try_add_client(0));
        assert_eq!(session.client_count(), 2);
        session.remove_client();
        assert_eq!(session.client_count(), 1);
        session.remove_client();
        assert_eq!(session.client_count(), 0);
    }
    #[tokio::test]
    async fn test_session_state_idle_detection() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("sess".to_string(), terminal, None, true);

        // No clients, no disconnect time yet → not idle
        assert!(!session.is_idle(Duration::from_secs(1)));

        // Add and remove a client to set disconnect time
        session.try_add_client(0);
        session.remove_client();

        // Just disconnected, should not be idle with long timeout
        assert!(!session.is_idle(Duration::from_secs(3600)));

        // Should be idle with zero timeout
        assert!(session.is_idle(Duration::from_secs(0)));
    }

    /// Kanban 01a1c25c: the pane-create capability rides `Connected`.
    /// Three wire shapes: (a) a builder-built `Connected` without the
    /// capability leaves the field `None` — absent on the wire, the same
    /// degradation a pre-feature server produces; (b) allow + writable
    /// stamps `Some(true)` and survives the pb round trip as present-true;
    /// (c) a read-only connection forces `Some(false)` even when the
    /// config flag is on.
    #[test]
    fn connect_message_pane_create_allowed_wire_shapes() {
        use crate::streaming::proto::pb;
        use prost::Message as _;

        // (a) unset: absent on the wire
        let unset = ServerMessage::connected_builder(80, 24, "s".to_string()).build();
        let ServerMessage::Connected {
            pane_create_allowed,
            ..
        } = &unset
        else {
            panic!("expected Connected");
        };
        assert_eq!(pane_create_allowed, &None, "unset stays absent");
        let wire: pb::ServerMessage = (&unset).into();
        let bytes = wire.encode_to_vec();
        let back = ServerMessage::try_from(pb::ServerMessage::decode(&*bytes).unwrap()).unwrap();
        let ServerMessage::Connected {
            pane_create_allowed,
            ..
        } = back
        else {
            panic!("expected Connected");
        };
        assert_eq!(pane_create_allowed, None);

        // (b) allow + writable: present and true
        let session = StreamSessionState::new(
            "pca".to_string(),
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            None,
            true,
        );
        let allowed = session.build_connect_message("client-1", false, true);
        let ServerMessage::Connected {
            pane_create_allowed,
            ..
        } = allowed
        else {
            panic!("expected Connected");
        };
        assert_eq!(pane_create_allowed, Some(true));

        // (c) read-only forces false even with the allow flag on
        let readonly = session.build_connect_message("client-1", true, true);
        let ServerMessage::Connected {
            pane_create_allowed,
            ..
        } = readonly
        else {
            panic!("expected Connected");
        };
        assert_eq!(pane_create_allowed, Some(false));
    }

    #[tokio::test]
    async fn pty_input_queue_is_bounded_against_a_stalled_writer() {
        /// A writer that blocks mid-write until the gate receiver is
        /// dropped: the bounded `sync_channel` fills on the first byte and
        /// every later `send` parks. That is the "child never reads stdin"
        /// stall the byte budget exists for.
        struct StalledWriter(std::sync::mpsc::SyncSender<u8>);
        impl std::io::Write for StalledWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                for byte in buf {
                    self.0.send(*byte).map_err(std::io::Error::other)?;
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "stall".to_string(),
            terminal,
            None,
            true,
        ));
        let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel::<u8>(1);
        session.set_pty_writer(Arc::new(Mutex::new(Box::new(StalledWriter(gate_tx)))));

        // 10 MiB of input in 64 KiB chunks against a drain task that
        // stalls inside the first write: the queue must stay inside its
        // byte budget and the overflow must be counted, not absorbed.
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..160 {
            session.enqueue_pty_input(chunk.clone());
        }
        assert!(
            session.queued_input_bytes.load(Ordering::Relaxed) <= MAX_QUEUED_INPUT_BYTES,
            "queued bytes {} must stay under the {} byte budget",
            session.queued_input_bytes.load(Ordering::Relaxed),
            MAX_QUEUED_INPUT_BYTES
        );
        assert!(
            session.metrics.dropped_messages.load(Ordering::Relaxed) > 0,
            "input past the budget must be dropped and counted"
        );

        // One-byte chunks fill the budget by their overhead, so they cannot
        // pile up by the million.
        let queued = (0..200_000)
            .filter(|_| session.enqueue_pty_input(vec![b'x']))
            .count();
        assert!(
            queued <= MAX_QUEUED_INPUT_BYTES / INPUT_CHUNK_OVERHEAD,
            "{queued} one-byte chunks queued"
        );
        assert!(session.queued_input_bytes.load(Ordering::Relaxed) <= MAX_QUEUED_INPUT_BYTES);

        // Release the stalled writer so the drain task can drain what
        // remains and exit with the session instead of parking a blocking
        // thread past the end of the test.
        drop(gate_rx);
        session.enqueue_pty_input(b"tail".to_vec());
    }
    /// A `Write` whose bytes the test can read back through a shared handle.
    #[derive(Clone, Default)]
    struct SharedSink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Block until the sink holds exactly `want`, or panic after 5 s.
    fn wait_for_bytes(sink: &SharedSink, want: &[u8]) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        while sink.0.lock().as_slice() != want {
            assert!(
                std::time::Instant::now() < deadline,
                "writer holds {:?}, want {:?}",
                String::from_utf8_lossy(&sink.0.lock()),
                String::from_utf8_lossy(want)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn send_input_is_written_through_the_drain() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "send-input".to_string(),
            terminal,
            None,
            true,
        ));
        let sink = SharedSink::default();
        session.set_pty_writer(Arc::new(Mutex::new(Box::new(sink.clone()))));

        session.send_input(b"echo hi\n".to_vec());
        wait_for_bytes(&sink, b"echo hi\n");
        assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 0);
    }

    /// A drain that has emptied its queue goes on writing.
    #[test]
    fn a_drain_that_emptied_its_queue_goes_on_writing() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "idle".to_string(),
            terminal,
            None,
            true,
        ));
        let sink = SharedSink::default();
        session.set_pty_writer(Arc::new(Mutex::new(Box::new(sink.clone()))));

        session.send_input(b"a".to_vec());
        wait_for_bytes(&sink, b"a");
        session.send_input(b"b".to_vec());
        wait_for_bytes(&sink, b"ab");
        assert_eq!(session.metrics.errors.load(Ordering::Relaxed), 0);
        assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 0);
    }

    /// A writer held elsewhere delays input but never drops or reorders it:
    /// the drain keeps waiting past its lock timeout and writes every chunk
    /// in order once the holder releases.
    #[test]
    fn a_held_writer_delays_input_without_dropping_it() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "held".to_string(),
            terminal,
            None,
            true,
        ));
        let sink = SharedSink::default();
        let writer: PtyWriterHandle = Arc::new(Mutex::new(Box::new(sink.clone())));
        session.set_pty_writer(Arc::clone(&writer));

        let held = writer.lock();
        session.send_input(b"1".to_vec());
        session.send_input(b"2".to_vec());
        std::thread::sleep(WRITER_LOCK_WAIT + Duration::from_millis(200));
        assert!(sink.0.lock().is_empty(), "nothing is written while held");
        drop(held);

        wait_for_bytes(&sink, b"12");
        assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 0);
    }

    /// Input queued for the pane that was shown is not typed into the pane
    /// shown after a switch.
    #[test]
    fn input_queued_before_a_pane_switch_is_dropped() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "switch".to_string(),
            terminal,
            None,
            true,
        ));
        let shown = Arc::new(Mutex::new(1));
        *session.connected_pane.write() = Some(Arc::clone(&shown));
        let sink = SharedSink::default();
        let writer: PtyWriterHandle = Arc::new(Mutex::new(Box::new(sink.clone())));
        session.set_pty_writer(Arc::clone(&writer));

        let held = writer.lock();
        session.send_input(b"old".to_vec());
        session.send_input(b"queued".to_vec());
        *shown.lock() = 2;
        session.send_input(b"new".to_vec());
        drop(held);

        wait_for_bytes(&sink, b"new");
        assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 2);
    }

    /// Small frames that arrive faster than the pane reads all reach the PTY,
    /// in order.
    #[test]
    fn a_burst_of_small_chunks_is_delivered_whole() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "burst".to_string(),
            terminal,
            None,
            true,
        ));
        let sink = SharedSink::default();
        let writer: PtyWriterHandle = Arc::new(Mutex::new(Box::new(sink.clone())));
        session.set_pty_writer(Arc::clone(&writer));

        let held = writer.lock();
        let mut want = Vec::new();
        for i in 0..2000 {
            let chunk = format!("{i},").into_bytes();
            want.extend_from_slice(&chunk);
            session.send_input(chunk);
        }
        drop(held);

        wait_for_bytes(&sink, &want);
        assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 0);
    }

    /// Input accepted before teardown is written although the session is
    /// shut down and dropped first, and the drain does not keep it alive.
    #[test]
    fn input_queued_before_teardown_is_written_after_the_session_is_gone() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "gone".to_string(),
            terminal,
            None,
            true,
        ));
        let sink = SharedSink::default();
        let writer: PtyWriterHandle = Arc::new(Mutex::new(Box::new(sink.clone())));
        session.set_pty_writer(Arc::clone(&writer));

        let held = writer.lock();
        session.send_input(b"1".to_vec());
        session.send_input(b"2".to_vec());
        session.shutdown("pane closed".to_string());
        let weak = Arc::downgrade(&session);
        drop(session);
        // The drain may hold the session for an instant while it takes a
        // chunk, never while it waits for the writer.
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while weak.upgrade().is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the drain keeps the session alive"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(held);

        wait_for_bytes(&sink, b"12");
    }

    /// A chunk the writer gives up on after shutdown is dropped input, not a
    /// session error; input that arrives after shutdown is refused.
    #[test]
    fn input_the_writer_gives_up_after_teardown_is_counted_as_dropped() {
        struct Closed;
        impl std::io::Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "gave-up".to_string(),
            terminal,
            None,
            true,
        ));
        let writer: PtyWriterHandle = Arc::new(Mutex::new(Box::new(Closed)));
        session.set_pty_writer(Arc::clone(&writer));

        let held = writer.lock();
        session.send_input(b"queued".to_vec());
        session.shutdown("pane closed".to_string());
        session.send_input(b"late".to_vec());
        drop(held);

        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        while session.metrics.dropped_messages.load(Ordering::Relaxed) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "dropped {} errors {}",
                session.metrics.dropped_messages.load(Ordering::Relaxed),
                session.metrics.errors.load(Ordering::Relaxed)
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.metrics.errors.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn test_session_registry_basic() {
        let registry = SessionRegistry::new(10);
        assert_eq!(registry.session_count(), 0);

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "s1".to_string(),
            terminal,
            None,
            true,
        ));

        registry
            .insert("s1".to_string(), Arc::clone(&session))
            .unwrap();
        assert_eq!(registry.session_count(), 1);

        let retrieved = registry.get("s1");
        assert!(retrieved.is_some());
        assert_eq!(retrieved.unwrap().id, "s1");

        assert!(registry.get("s2").is_none());

        let removed = registry.remove("s1");
        assert!(removed.is_some());
        assert_eq!(registry.session_count(), 0);
    }
    #[tokio::test]
    async fn test_session_registry_max_sessions() {
        let registry = SessionRegistry::new(2);

        for i in 0..2 {
            let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
            let session = Arc::new(StreamSessionState::new(
                format!("s{}", i),
                terminal,
                None,
                true,
            ));
            registry.insert(format!("s{}", i), session).unwrap();
        }

        // Third insert should fail
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "s2".to_string(),
            terminal,
            None,
            true,
        ));
        let result = registry.insert("s2".to_string(), session);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            StreamingError::MaxSessionsReached
        ));
    }

    /// The reserved metadata query session is infrastructure, not a viewer
    /// seat (card 01a1eba6): it must insert even when the registry is full,
    /// and its presence must not shrink the seat count for real sessions.
    #[tokio::test]
    async fn test_session_registry_metadata_session_is_cap_exempt() {
        let registry = SessionRegistry::new(2);
        let mk = |id: &str| {
            Arc::new(StreamSessionState::new(
                id.to_string(),
                Arc::new(RwLock::new(Terminal::new(80, 24))),
                None,
                true,
            ))
        };
        registry
            .insert(
                SessionRegistry::METADATA_SESSION_ID.to_string(),
                mk("metadata"),
            )
            .expect("metadata inserts into an empty registry");
        registry.insert("a".to_string(), mk("a")).expect("a");
        registry.insert("b".to_string(), mk("b")).expect("b");
        assert!(registry.session_count() == 3);
        // The registry is full of real sessions; the metadata id still
        // re-inserts (it is a lookup shell, re-created per listener).
        registry
            .insert(
                SessionRegistry::METADATA_SESSION_ID.to_string(),
                mk("metadata"),
            )
            .expect("metadata re-inserts at full cap");
        // Real sessions remain capped at max_sessions.
        assert!(matches!(
            registry.insert("c".to_string(), mk("c")),
            Err(StreamingError::MaxSessionsReached)
        ));
        // Registry holds: metadata + the two real sessions ("c" was refused).
        assert!(registry.session_count() == 3);
    }
    #[tokio::test]
    async fn test_session_registry_list_sessions() {
        let registry = SessionRegistry::new(10);

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "s1".to_string(),
            terminal,
            None,
            true,
        ));
        registry.insert("s1".to_string(), session).unwrap();

        let sessions = registry.list_sessions();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "s1");
        assert_eq!(sessions[0].cols, 80);
        assert_eq!(sessions[0].rows, 24);
    }
    #[tokio::test]
    async fn test_session_info_serialization() {
        let info = SessionInfo {
            id: "test".to_string(),
            created: 1234567890,
            clients: 2,
            idle_seconds: 0,
            cols: 80,
            rows: 24,
            cwd: Some("/home/user".to_string()),
            messages_sent: 0,
            bytes_sent: 0,
            input_bytes: 0,
            errors: 0,
            dropped_messages: 0,
        };

        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains("\"id\":\"test\""));
        assert!(json.contains("\"clients\":2"));
        assert!(json.contains("\"cols\":80"));
    }
    #[tokio::test]
    async fn test_session_registry_get_nonexistent() {
        let registry = SessionRegistry::new(10);
        assert!(registry.get("nonexistent").is_none());
    }
    #[tokio::test]
    async fn test_session_registry_remove_existing() {
        let registry = SessionRegistry::new(10);
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "test".to_string(),
            terminal,
            None,
            true,
        ));

        registry
            .insert("test".to_string(), Arc::clone(&session))
            .unwrap();
        assert_eq!(registry.session_count(), 1);

        let removed = registry.remove("test");
        assert!(removed.is_some());
        assert_eq!(removed.unwrap().id, "test");
        assert_eq!(registry.session_count(), 0);
    }
    #[tokio::test]
    async fn test_session_registry_remove_nonexistent() {
        let registry = SessionRegistry::new(10);
        assert!(registry.remove("nonexistent").is_none());
    }
    #[tokio::test]
    async fn test_session_registry_replace_existing() {
        let registry = SessionRegistry::new(2);
        let terminal1 = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session1 = Arc::new(StreamSessionState::new(
            "test".to_string(),
            terminal1,
            None,
            true,
        ));

        registry
            .insert("test".to_string(), Arc::clone(&session1))
            .unwrap();
        assert_eq!(registry.session_count(), 1);

        // Replace with new session (same ID, should not count toward limit)
        let terminal2 = Arc::new(RwLock::new(Terminal::new(100, 30)));
        let session2 = Arc::new(StreamSessionState::new(
            "test".to_string(),
            terminal2,
            None,
            true,
        ));
        let result = registry.insert("test".to_string(), session2);
        assert!(result.is_ok());
        assert_eq!(registry.session_count(), 1);

        let retrieved = registry.get("test").unwrap();
        assert_eq!(retrieved.terminal.write().grid().cols(), 100);
    }
    #[tokio::test]
    async fn test_session_registry_multiple_sessions() {
        let registry = SessionRegistry::new(10);

        for i in 0..5 {
            let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
            let session = Arc::new(StreamSessionState::new(
                format!("s{}", i),
                terminal,
                None,
                true,
            ));
            registry.insert(format!("s{}", i), session).unwrap();
        }
        assert_eq!(registry.session_count(), 5);

        // Verify all sessions can be retrieved
        for i in 0..5 {
            assert!(registry.get(&format!("s{}", i)).is_some());
        }

        // Remove some sessions
        registry.remove("s1");
        registry.remove("s3");
        assert_eq!(registry.session_count(), 3);

        assert!(registry.get("s0").is_some());
        assert!(registry.get("s1").is_none());
        assert!(registry.get("s2").is_some());
        assert!(registry.get("s3").is_none());
        assert!(registry.get("s4").is_some());
    }
    #[tokio::test]
    async fn test_session_registry_zero_capacity() {
        let registry = SessionRegistry::new(0);
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = Arc::new(StreamSessionState::new(
            "test".to_string(),
            terminal,
            None,
            true,
        ));

        let result = registry.insert("test".to_string(), session);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            StreamingError::MaxSessionsReached
        ));
    }

    #[tokio::test]
    async fn shutdown_detaches_the_pty_writer() {
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("writer-detach".to_string(), terminal, None, true);
        session.set_pty_writer(Arc::new(Mutex::new(Box::new(Vec::<u8>::new()))));
        assert!(session.pty_writer.read().is_some());

        session.shutdown("pane closed".to_string());

        // Input arriving after shutdown must hit the server's
        // writer-detached guard (dropped, logged, counted), not queue
        // bytes for a process that is gone.
        assert!(session.pty_writer.read().is_none());
    }
}

#[cfg(test)]
fn batch_ranges(batch: &DamageBatch) -> (u64, Vec<(u32, u32)>) {
    let Some(Some((generation, ranges))) = batch else {
        panic!("expected a batch with damage");
    };
    (
        *generation,
        ranges.iter().map(|r| (r.start_row, r.end_row)).collect(),
    )
}

#[test]
fn output_batch_damage_merges_union_max_generation_and_a_plain_chunk_poisons() {
    // Two damaged chunks: the union coalesces (touching ranges merge),
    // the generation takes the max.
    let mut batch: DamageBatch = None;
    OutputChunk::with_damage("a".into(), 5, vec![(0, 2)]).merge_into(&mut batch);
    OutputChunk::with_damage("b".into(), 9, vec![(10, 11), (2, 5)]).merge_into(&mut batch);
    assert_eq!(batch_ranges(&batch), (9, vec![(0, 5), (10, 11)]));

    // One chunk without damage information poisons the batch: absent
    // fields on the flush, the conservative direction.
    OutputChunk::plain("c".into()).merge_into(&mut batch);
    assert!(matches!(batch, Some(None)));

    // A fresh batch poisoned from the first chunk stays poisoned.
    let mut fresh: DamageBatch = None;
    OutputChunk::plain("x".into()).merge_into(&mut fresh);
    assert!(matches!(fresh, Some(None)));
}

#[test]
fn output_batch_coalesces_the_first_damaged_chunk() {
    let mut batch = None;
    OutputChunk::with_damage("a".into(), 5, vec![(6, 7), (0, 2), (3, 4), (1, 3)])
        .merge_into(&mut batch);
    assert_eq!(batch_ranges(&batch), (5, vec![(0, 4), (6, 7)]));
}
#[cfg(test)]
mod review_tests {
    use super::*;
    use crate::streaming::proto::{decode_server_message, encode_server_message};

    fn session(cols: usize, rows: usize, scrollback: usize) -> StreamSessionState {
        let terminal = Terminal::with_scrollback(cols, rows, scrollback);
        StreamSessionState::new(
            "review".to_string(),
            Arc::new(RwLock::new(terminal)),
            None,
            true,
        )
    }

    pub(super) fn image(id: u64, side: u32) -> ServerMessage {
        ServerMessage::InlineImage {
            image_id: id,
            pane_id: None,
            format: "rgba".to_string(),
            width: side,
            height: side,
            data: vec![7; (side * side * 4) as usize],
            col: 0,
            row: 0,
            pane: None,
            cols: None,
            rows: None,
        }
    }

    fn round_trips(msg: &ServerMessage, what: &str) {
        let bytes = encode_server_message(msg).expect("encode");
        decode_server_message(&bytes).unwrap_or_else(|e| panic!("{what}: {e}"));
    }

    /// STREAMSTATE-06: the connect, resync and restore frames fit the limit
    /// the decoder enforces, and the visible screen survives.
    #[test]
    fn screen_frames_fit_the_decoder_limit() {
        for images in [0, 2] {
            let session = session(200, 50, 4000);
            {
                let mut term = session.terminal.write();
                for line in 0..3000u32 {
                    let row: String = (0..199)
                        .map(|c| format!("\x1b[38;2;{};{};{}mx", c, line % 251, (c + line) % 241))
                        .collect();
                    term.process(format!("{row}\r\n").as_bytes());
                }
                term.process(b"LAST-LINE");
                for id in 0..images {
                    assert!(crate::streaming::apply_inline_image(
                        &mut term,
                        &image(100 + id, 1024)
                    )
                    .is_some());
                }
                assert!(term.export_screen_restore_sequence().len() > 9 * 1024 * 1024);
            }
            let connect = session.build_connect_message("v", false, false);
            round_trips(&connect, "connected");
            let ServerMessage::Connected {
                initial_screen,
                graphics,
                ..
            } = connect
            else {
                panic!("connected");
            };
            assert!(initial_screen.unwrap().contains("LAST-LINE"));
            assert!(images == 0 || !graphics.is_empty(), "an image is kept");
            let resync = session.screen_resync_frame();
            round_trips(&resync, "resync");
            let ServerMessage::Output { data, .. } = resync else {
                panic!("output");
            };
            assert!(data.contains("LAST-LINE"));
        }
    }

    /// STREAMSTATE-07: repeating an identity broadcasts nothing, and one
    /// connection cannot flip it without end.
    #[test]
    fn a_repeated_viewer_identity_broadcasts_nothing() {
        let session = session(80, 24, 0);
        let id = uuid::Uuid::new_v4();
        session.viewer_join(id, "web");
        let mut rx = session.broadcast_tx.subscribe();
        for _ in 0..200 {
            session.viewer_identity(id, "web");
        }
        assert_eq!(rx.len(), 0);
        for i in 0..200 {
            session.viewer_identity(id, if i % 2 == 0 { "mobile" } else { "web" });
        }
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert!((1..=8).contains(&sent), "{sent} presence frames");
    }

    /// STREAMSTATE-08: a viewer that stops reading holds a bounded number of
    /// image bytes, and a current viewer still gets every frame's pixels.
    #[test]
    fn a_stalled_viewer_holds_a_bounded_number_of_image_bytes() {
        let session = session(80, 24, 0);
        let (_, mut stalled, mut stalled_cut) = session.join_output("slow", false, false);
        let (_, mut current, mut cut) = session.join_output("fast", false, false);
        for id in 0..64 {
            session.broadcast(image(id, 1024));
            let msg = cut.apply(current.try_recv().expect("sent")).expect("kept");
            assert!(
                matches!(msg, ServerMessage::InlineImage { ref data, .. } if data.len() == 4 << 20),
                "frame {id}"
            );
        }
        let mut held = 0;
        while let Ok(msg) = stalled.try_recv() {
            if let Some(ServerMessage::InlineImage { data, .. }) = stalled_cut.apply(msg) {
                held += data.len();
            }
        }
        assert!(held > 0 && held <= 64 << 20, "{held} bytes held");
    }

    /// STREAMSTATE-08: pixels go once every subscriber has them.
    #[test]
    fn image_bytes_are_released_once_read() {
        let session = session(80, 24, 0);
        session.broadcast(image(1, 1024));
        assert_eq!(session.images.held_bytes(), 0, "nobody subscribed");
        let (_, mut a, mut cut_a) = session.join_output("a", false, false);
        let (_, mut b, mut cut_b) = session.join_output("b", false, false);
        session.broadcast(image(2, 1024));
        for (rx, cut) in [(&mut a, &mut cut_a), (&mut b, &mut cut_b)] {
            let msg = cut.apply(rx.try_recv().expect("sent")).expect("kept");
            assert!(
                matches!(msg, ServerMessage::InlineImage { ref data, .. } if data.len() == 4 << 20)
            );
        }
        assert_eq!(session.images.held_bytes(), 0, "both have read it");
    }
}

#[cfg(test)]
mod upload_claim_tests {
    use super::*;
    use crate::streaming::protocol::{UPLOAD_CLAIM_IDLE_TIMEOUT, UPLOAD_CLAIM_TOTAL_TIMEOUT};

    /// The daemon's idle limit starts at its answer to the begin, not at the
    /// claim.
    #[test]
    fn an_opened_upload_restarts_the_claims_age() {
        let server = crate::streaming::server::StreamingServer::new(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
        );
        let session = server.get_session("default").expect("default session");
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let age = || {
            let past = std::time::Instant::now()
                .checked_sub(UPLOAD_CLAIM_TOTAL_TIMEOUT + Duration::from_secs(1))
                .expect("clock");
            let mut claim = session.upload_owner.lock();
            let claim = claim.as_mut().expect("claimed");
            (claim.began, claim.last_chunk) = (past, past);
        };

        assert_eq!(session.claim_upload(a), Some(UploadClaimed::Free));
        age();
        session.upload_opened(a);
        assert_eq!(session.claim_upload(b), None);

        // Only the owner's begin counts, and it brings no claim back.
        age();
        session.upload_opened(b);
        assert_eq!(session.claim_upload(b), Some(UploadClaimed::TakenOver));
        session.release_upload(b);
        session.upload_opened(a);
        assert_eq!(session.upload_owner(), None);
    }

    /// A claim the daemon has dropped is taken over; a live one never is.
    #[test]
    fn only_an_expired_upload_claim_is_taken_over() {
        let server = crate::streaming::server::StreamingServer::new(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
        );
        let session = server.get_session("default").expect("default session");
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let age = |began: Duration, idle: Duration| {
            let mut claim = session.upload_owner.lock();
            let claim = claim.as_mut().expect("claimed");
            let now = std::time::Instant::now();
            claim.began = now.checked_sub(began).expect("clock");
            claim.last_chunk = now.checked_sub(idle).expect("clock");
        };
        let second = Duration::from_secs(1);

        assert_eq!(session.claim_upload(a), Some(UploadClaimed::Free));
        age(
            UPLOAD_CLAIM_TOTAL_TIMEOUT - second,
            UPLOAD_CLAIM_IDLE_TIMEOUT - second,
        );
        assert_eq!(session.claim_upload(b), None);
        assert_eq!(session.claim_upload(a), None);
        age(
            UPLOAD_CLAIM_IDLE_TIMEOUT + second,
            UPLOAD_CLAIM_IDLE_TIMEOUT + second,
        );
        assert!(session.touch_upload(a), "the owner holds an expired claim");
        assert_eq!(
            session.claim_upload(b),
            None,
            "a chunk restarts the idle time"
        );
        age(second, UPLOAD_CLAIM_IDLE_TIMEOUT + second);
        assert_eq!(session.claim_upload(b), Some(UploadClaimed::TakenOver));
        assert_eq!(session.upload_owner(), Some(b));
        age(second, second * 2);
        let new_claim = || {
            let claim = session.upload_owner.lock().expect("claimed");
            (claim.owner, claim.began, claim.last_chunk)
        };
        let before = new_claim();
        assert!(!session.touch_upload(a), "the old owner holds nothing");
        assert_eq!(new_claim(), before);
        age(UPLOAD_CLAIM_TOTAL_TIMEOUT + second, Duration::ZERO);
        assert_eq!(session.claim_upload(a), Some(UploadClaimed::TakenOver));
    }
}
