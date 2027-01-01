//! The mirror side of a session: the [`MirrorLink`] to its pane, the
//! viewer-status protocol, the seed (screen replay plus graphics
//! placements), and the `workspace-active` follow that re-seeds in place.

use super::control::{
    closing_flag, command, command_with_closing, pane_title, parse_cell_token, parse_cwd_token,
    parse_cwdhost_token, parse_label_token, parse_pane_info, DaemonId, MuxLines,
};
use super::lifecycle::{debug_log_active_workspace, query_active_workspace_pane};
use super::stream::{chunk_for, forward, send_chunk};
use crate::mux::ipc::connect_local_stream_bounded;
use crate::mux::LocalStream;
use crate::streaming::protocol::{
    terminal_event_to_server_message, InlineImageFrame, ServerMessage, MAX_INLINE_IMAGE_BYTES,
};
use crate::streaming::server::StreamingServer;
use crate::streaming::session::{
    default_tab_stops, screen_frame_budget, trim_history, OutputChunk, OutputDecoder,
    StreamSessionState, RESET_PROGRAM_COLORS, RESIZE_UNIT, SCREEN_RESET,
};
use crate::streaming::{apply_inline_image, inline_image_frame_struct};
use crate::terminal::{keyboard_push_sequences, ProgressBarAction, Terminal, TerminalEvent};
use interprocess::TryClone as _;
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The pane descriptor cells that change together on a retarget: the
/// pane, its window, and the viewer-status, process-state and cwd
/// snapshots a new session connects with. One guard covers all five so a
/// workspace retarget swaps them as one value (ARC-002) — the invariant
/// "these cells describe one pane" is enforced by the guard, not by the
/// update order of five separate locks.
pub(super) struct MirrorTarget {
    pub(super) pane: u32,
    pub(super) window: String,
    pub(super) status: Option<(ServerMessage, Vec<String>)>,
    /// The pane's process lifecycle (`pane_process_state`), seeded from
    /// the pane-info row at attach and kept current by the drain loop, so
    /// a session created after a transition still connects with the
    /// pane's current state.
    pub(super) process: Option<ServerMessage>,
    /// The pane's cwd and its OSC 7 hostname (card 01a1ce6a), seeded from
    /// the attach's pane-info row and kept current by the drain loop from
    /// pane-info rows (the poll, a re-seed or a retarget). The mirror terminal
    /// ignores OSC 7, so no `%output` sets this. Serves `Connected.cwd`
    /// and the dedupe state for cwd-change broadcasts.
    pub(super) cwd: Option<(String, Option<String>)>,
}

/// Status queries still unanswered, per pane, so a link that leaves a pane and
/// returns still knows which of its replies are out of date.
#[derive(Default)]
pub(super) struct CwdPolls(HashMap<u32, PanePolls>);

/// One pane's unanswered queries, and how many of the next replies are older
/// than a row a re-seed or retarget has since read on its own connection.
#[derive(Default)]
struct PanePolls {
    unanswered: u32,
    stale: u32,
}

impl CwdPolls {
    pub(super) fn sent(&mut self, pane: u32) {
        self.0.entry(pane).or_default().unanswered += 1;
    }

    /// Take back the count of a query whose write failed.
    fn unsent(&mut self, pane: u32) {
        if let Some(polls) = self.0.get_mut(&pane) {
            polls.unanswered = polls.unanswered.saturating_sub(1);
            polls.stale = polls.stale.min(polls.unanswered);
        }
    }

    /// A row newer than every query still unanswered for `pane` was applied.
    fn superseded(&mut self, pane: u32) {
        if let Some(polls) = self.0.get_mut(&pane) {
            polls.stale = polls.unanswered;
        }
    }

    /// Count the reply `row` is; `false` when its directory is out of date.
    fn answered_by(&mut self, row: &str) -> bool {
        let pane = row
            .strip_prefix('%')
            .and_then(|r| r.split(' ').next())
            .and_then(|id| id.parse::<u32>().ok());
        let Some((pane, polls)) = pane.and_then(|p| Some((p, self.0.get_mut(&p)?))) else {
            return true;
        };
        polls.unanswered = polls.unanswered.saturating_sub(1);
        let fresh = polls.stale == 0;
        polls.stale = polls.stale.saturating_sub(1);
        if polls.unanswered == 0 {
            self.0.remove(&pane);
        }
        fresh
    }

    /// Whether no query for `pane` is waiting for its reply.
    pub(super) fn is_answered(&self, pane: u32) -> bool {
        !self.0.contains_key(&pane)
    }

    #[cfg(test)]
    fn unanswered(&self, pane: u32) -> u32 {
        self.0.get(&pane).map_or(0, |polls| polls.unanswered)
    }
}

/// The commands written on a link's connection against the replies read
/// there, which come in order. Counted under the writer lock.
#[derive(Default)]
pub(super) struct Commands {
    state: Mutex<CommandCounts>,
    ended: Condvar,
}

#[derive(Default)]
struct CommandCounts {
    written: u64,
    ended: u64,
    /// The number of the last `refresh-client -C` written.
    claim: u64,
}

impl Commands {
    pub(super) fn wrote(&self) {
        self.state.lock().written += 1;
    }

    /// A `refresh-client -C` was written.
    pub(super) fn claimed(&self) {
        let mut state = self.state.lock();
        state.written += 1;
        state.claim = state.written;
    }

    pub(super) fn ended(&self) {
        self.state.lock().ended += 1;
        self.ended.notify_all();
    }

    /// The connection was replaced.
    fn reset(&self) {
        *self.state.lock() = CommandCounts::default();
        self.ended.notify_all();
    }
}

/// How often a wait for a size claim's reply looks whether it can still come.
const CLAIM_CHECK: Duration = Duration::from_millis(50);

/// One streaming session's link to its pane.
pub(super) struct MirrorLink {
    /// The session-shared pane handle: `setup_session` gives follows-active
    /// links' sessions an `Arc` clone as their `connected_pane`, so the
    /// Connected handshake names the pane being mirrored right now.
    /// [`MirrorLink::set_target`] mirrors the descriptor's pane into it
    /// under the descriptor guard and is its only writer, so the handle
    /// never disagrees with `target`.
    pub(super) pane: Arc<Mutex<u32>>,
    /// The pane descriptor (pane, window, status, process, cwd) under one
    /// guard (ARC-002): a workspace retarget swaps all five as one value,
    /// so input, size contributions, viewer-status, process state and cwd
    /// either all still describe the old pane or all describe the new one.
    pub(super) target: Mutex<MirrorTarget>,
    /// Orders the status poll's directory against newer rows.
    pub(super) cwd_polls: Mutex<CwdPolls>,
    /// The daemon's `upload-commit` takes a drop cell.
    pub(super) drop_commits: bool,
    /// What the seed requests add to stay within the mirror's scrollback
    /// ([`history_flag`]).
    pub(super) history: String,
    /// Set at creation: only [`ACTIVE_WORKSPACE_SESSION_ID`](super::ACTIVE_WORKSPACE_SESSION_ID) mirrors
    /// follow every change of the active pane, window, session or workspace;
    /// `pane-N` mirrors stay pinned.
    pub(super) follows_active: bool,
    /// The daemon's build stamp from the connect-time version exchange, or
    /// `unknown` for a legacy daemon: carried on this session's log lines
    /// so version skew is diagnosable from the streamer log.
    pub(super) daemon_stamp: String,
    pub(super) terminal: Arc<RwLock<Terminal>>,
    /// The daemon the pane was found on; a reconnect goes to no other.
    pub(super) daemon: DaemonId,
    /// The size a viewer last asked for. A new daemon connection has made no
    /// size claim, so it is sent again.
    pub(super) viewer_size: Mutex<Option<(u16, u16)>>,
    pub(super) writer: Arc<Mutex<Option<LocalStream>>>,
    pub(super) commands: Commands,
    /// False once the daemon connection closed or the pane went away.
    pub(super) alive: AtomicBool,
    /// Set by teardown so the drain thread stops forwarding.
    pub(super) closed: AtomicBool,
    /// When teardown closed a link whose pane was still there: input queued
    /// before it is written for [`CLOSED_INPUT_WINDOW`] more.
    pub(super) closed_at: OnceLock<Instant>,
    /// Output chunks buffered until `setup_session` connects the
    /// broadcaster (`Buffering`), then the broadcaster's sender (`Live`).
    pub(super) sink: Mutex<Sink>,
    /// Trailing bytes of a multi-byte UTF-8 sequence severed at a relay
    /// chunk seam: `forward` holds them back until the sequence's
    /// continuation bytes arrive with the next chunk, so `from_utf8_lossy`
    /// never sees a half-glyph. Pane output is a byte stream — a glyph has
    /// no obligation to align with the daemon's `%output` line boundaries.
    pub(super) decoder: Mutex<OutputDecoder>,
    /// Graphics ids already streamed as InlineImage frames. A placement
    /// raises `GraphicsAdded` exactly once per mirror, but re-fits re-seed
    /// and a future seed carrying graphics could re-raise an id — this is
    /// the once-only guard, so a graphic is sent once, never on every poll.
    pub(super) sent_images: Mutex<HashSet<u64>>,
    /// Pane attribution per graphics id in this mirror's store: seed
    /// frames carry the seed request's pane, live frames the pane served
    /// at placement time. Shared with the streaming session so
    /// `build_connect_message` stamps `Connected.graphics`; a re-seed
    /// replaces the entries of the frames it replaces.
    pub(super) graphics_panes: Arc<Mutex<HashMap<u64, String>>>,
    pub(super) session: RwLock<Option<std::sync::Weak<StreamSessionState>>>,
    /// The replay fence (card 01a20beb): the seed reply's export-time
    /// damage generation (`gen=<N>` on its closing flags). A `%output`
    /// chunk stamped at or before it was already on the replayed screen,
    /// so the drain drops it — the daemon's fan-out can dispatch a
    /// pre-reply-stamped chunk after the reply, and applying it would
    /// double-feed the seeded screen. `None` (pre-fence daemon, or an
    /// unfenced re-seed) feeds as always. Every re-seed re-arms it from
    /// the new seed reply, exactly the attach pump's resync shape.
    pub(super) output_fence: Mutex<Option<u64>>,
    /// A width change reflowed around images. A viewer's terminal holds
    /// none after a reset, so its lines moved differently from the mirror's,
    /// and only a replay corrects it.
    pub(super) reflowed_images: AtomicBool,
    /// The last seed showed the alternate screen, so the mirror lacks the
    /// main screen's images and needs another when the pane leaves it.
    pub(super) seeded_on_alt: AtomicBool,
    /// Cumulative output text this mirror has handed to the sink. The drain
    /// advances it under the terminal's write lock, in the same step that
    /// applies the chunk, and the session shares it so a joining viewer's
    /// snapshot read under that lock names exactly how much of the stream it
    /// already holds (ST-022).
    pub(super) output_applied: Arc<AtomicU64>,
    /// The pane's user title, which stays over the titles its program sets.
    /// Taken under the terminal's lock.
    pub(super) label: Mutex<Option<UserTitle>>,
}

/// A `select-pane -T` title, and what the program's own title is under it.
/// The terminal holds `label` whenever its lock is free, and `program` while
/// the program's output is applied, so that the titles the program saves and
/// restores are its own.
pub(super) struct UserTitle {
    pub(super) label: String,
    pub(super) program: String,
}

/// How long a torn-down mirror still writes the input it had accepted.
const CLOSED_INPUT_WINDOW: Duration = Duration::from_secs(2);

impl MirrorLink {
    /// Whether input can no longer go to the pane: it is gone, or the mirror
    /// was torn down [`CLOSED_INPUT_WINDOW`] ago.
    pub(super) fn refuses_input(&self) -> bool {
        // Read first: after a teardown the drain ends, which clears it.
        let alive = self.alive.load(Ordering::Acquire);
        if !self.closed.load(Ordering::SeqCst) {
            return !alive;
        }
        self.closed_at
            .get()
            .is_none_or(|at| at.elapsed() >= CLOSED_INPUT_WINDOW)
    }

    /// Whether the seed replay already painted a chunk stamped
    /// `generation` — the mirror's form of the attach pump's
    /// `replay_covers`: the daemon's fan-out dispatch can lag its grid
    /// apply, so a chunk stamped at or before the replay's export
    /// generation arrives after the reply while its bytes sit on the
    /// replayed screen. `None` on either side (a pre-fence daemon) feeds
    /// as always.
    pub(super) fn replay_covers(&self, generation: Option<u64>) -> bool {
        let (Some(generation), Some(fence)) = (generation, *self.output_fence.lock()) else {
            return false;
        };
        generation <= fence
    }
}

impl MirrorLink {
    pub(super) fn pane(&self) -> u32 {
        self.target.lock().pane
    }

    pub(super) fn window(&self) -> String {
        self.target.lock().window.clone()
    }

    /// The session-shared pane handle (`connected_pane` of a follows-active
    /// session): kept in sync by [`MirrorLink::set_target`] under the
    /// descriptor guard.
    pub(super) fn shared_pane(&self) -> Arc<Mutex<u32>> {
        Arc::clone(&self.pane)
    }

    /// Claim a graphics id for streaming; `false` when this mirror already
    /// sent it, so a re-raised announce never re-streams the frame.
    pub(super) fn claim_image(&self, image_id: u64) -> bool {
        self.sent_images.lock().insert(image_id)
    }

    /// Swap the mirror to a new pane descriptor. The drain thread is the
    /// only writer: it swaps the five descriptor cells under the one guard
    /// and mirrors the pane into the session-shared handle, so a retarget
    /// is never observed half-applied (ARC-002).
    pub(super) fn set_target(&self, target: MirrorTarget) {
        let mut guard = self.target.lock();
        *self.pane.lock() = target.pane;
        *guard = target;
    }

    /// The session-style id (`pane-N`) of the pane served right now.
    pub(super) fn pane_label(&self) -> String {
        format!("pane-{}", self.pane())
    }
}

pub(super) enum Sink {
    /// Chunks buffered until `setup_session` connects the broadcaster;
    /// each keeps its damage.
    Buffering(Vec<OutputChunk>),
    Live(tokio::sync::mpsc::Sender<OutputChunk>),
    Closed,
}

pub(super) fn parse_viewer_status(line: &str) -> Option<(ServerMessage, Vec<String>)> {
    let (_, cols, rows) = parse_pane_info(line)?;
    let tokens: HashMap<_, _> = line
        .split_whitespace()
        .skip(3)
        .filter_map(|token| token.split_once('='))
        .collect();
    let owner = |key| {
        tokens
            .get(key)
            .filter(|v| **v != "-")
            .map(|v| (*v).to_string())
    };
    let viewers = tokens
        .get("viewers")?
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Some((
        ServerMessage::PaneSizeStatus {
            cols: cols as u16,
            rows: rows as u16,
            column_viewer: owner("constraint_cols"),
            row_viewer: owner("constraint_rows"),
        },
        viewers,
    ))
}

pub(super) fn apply_viewer_status(link: &MirrorLink, line: &str) {
    let Some((size, viewers)) = parse_viewer_status(line) else {
        return;
    };
    let session = {
        let mut target = link.target.lock();
        target.status = Some((size.clone(), viewers.clone()));
        link.session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
    };
    if let Some(session) = session {
        session.update_mux_status(size, viewers);
    }
}

/// The pane-info row's `exited=<code|?>` token: `Some((true, code))` for
/// a held-dead pane (code `None` when the daemon had no status to read),
/// `None` when the pane is running — the token rides only on a dead pane,
/// so absence is the daemon's own running verdict, not an inference.
pub(super) fn parse_pane_exited_token(line: &str) -> Option<(bool, Option<i32>)> {
    line.split_whitespace()
        .find_map(|field| field.strip_prefix("exited="))
        .map(|value| (true, value.parse::<i32>().ok()))
}

/// Record the pane's process lifecycle on the link and push it to the
/// session's viewers (`update_pane_process` broadcasts only on change).
/// The link's copy serves the next session created for this pane, so a
/// viewer connecting after a transition still reads the current state.
pub(super) fn publish_process_state(
    link: &MirrorLink,
    pane_id: &str,
    exited: bool,
    exit_code: Option<i32>,
) {
    let message = ServerMessage::PaneProcessState {
        pane_id: pane_id.to_string(),
        state: if exited { "exited" } else { "running" }.to_string(),
        exit_code: exited.then_some(exit_code).flatten(),
    };
    let session = {
        let mut target = link.target.lock();
        target.process = Some(message.clone());
        link.session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
    };
    if let Some(session) = session {
        session.update_pane_process(message);
    }
}

/// One cwd change to broadcast: the prior path (when known), the new path,
/// and its OSC 7 hostname (`None` when the cwd did not come from an OSC 7
/// report).
pub(super) struct CwdUpdate {
    pub(super) old: Option<String>,
    pub(super) new: String,
    pub(super) host: Option<String>,
}

/// Record `cwd`/`host` as the pane's state (card 01a1ce6a). Returns the
/// update to broadcast — `None` when nothing changed, so the 1s pane-info
/// poll stays silent while the directory is unchanged. Also pushes the new
/// state to a live session, so `Connected` for the NEXT client names the
/// pane's cwd.
pub(super) fn record_cwd(
    link: &MirrorLink,
    cwd: String,
    host: Option<String>,
) -> Option<CwdUpdate> {
    let (session, update) = {
        let mut target = link.target.lock();
        if target.cwd.as_ref() == Some(&(cwd.clone(), host.clone())) {
            return None;
        }
        let old = target.cwd.as_ref().map(|(c, _)| c.clone());
        target.cwd = Some((cwd.clone(), host.clone()));
        (
            link.session
                .read()
                .as_ref()
                .and_then(std::sync::Weak::upgrade),
            CwdUpdate {
                old,
                new: cwd.clone(),
                host: host.clone(),
            },
        )
    };
    if let Some(session) = session {
        session.update_mux_cwd(update.new.clone(), update.host.clone());
    }
    Some(update)
}

/// The `CwdChanged` message for `update`, with the sender's SEC-128
/// locality verdict computed from the OSC 7 hostname.
pub(super) fn cwd_changed_message(update: &CwdUpdate) -> ServerMessage {
    let is_local = par_term_emu_core::shell_integration::osc7_host_is_local(update.host.as_deref());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    ServerMessage::cwd_changed_full(
        update.old.clone(),
        update.new.clone(),
        update.host.clone(),
        None,
        now,
        is_local,
    )
}

/// The pane's user title changed to `label`, empty for cleared: the mirror
/// shows it, or the program's title again, and the viewers are told.
pub(super) fn apply_user_title(
    link: &MirrorLink,
    label: String,
    socket: &std::path::Path,
    timeout: Duration,
) {
    // The daemon holds the program's title; ask on a connection of its own,
    // as a retarget does.
    let asked = label.is_empty().then(|| {
        let asked = (|| -> io::Result<String> {
            let stream = connect_local_stream_bounded(socket, Instant::now() + timeout)?;
            let mut writer = stream.try_clone()?;
            let reader = MuxLines::spawn(stream)?;
            pane_title(&mut writer, &reader, link.pane(), timeout)
        })();
        asked.map_err(|err| {
            crate::debug_error!("STREAMING", "pane-title after a cleared label: {err}");
        })
    });
    let (changed, title, badge) = {
        let mut term = link.terminal.write();
        let badge_before = term.evaluate_badge();
        let mut held = link.label.lock();
        let program = match held.take() {
            Some(held) => held.program,
            None => term.title().to_string(),
        };
        let title = match asked {
            Some(asked) => asked.unwrap_or(program),
            None => {
                *held = Some(UserTitle {
                    label: label.clone(),
                    program,
                });
                label
            }
        };
        let changed = term.title() != title;
        term.set_title(title.clone());
        // A badge can show the title.
        let badge = term.evaluate_badge();
        let badge = (badge != badge_before).then_some(badge);
        (changed, title, badge)
    };
    if changed {
        send_chunk(link, OutputChunk::event(ServerMessage::title(title)));
    }
    if let Some(badge) = badge {
        send_chunk(
            link,
            OutputChunk::event(ServerMessage::badge_changed(badge)),
        );
    }
}

/// A pane's grid `(cols, rows)` and cell pixel size `(width, height)`.
pub(super) type PaneMetrics = ((usize, usize), (u32, u32));

/// What one `pane-info` row from the status poll asks of the mirror.
#[derive(Default)]
pub(super) struct PolledRow {
    /// The directory change to broadcast.
    pub(super) cwd: Option<CwdUpdate>,
    /// The pane's grid and cell pixel size, when the row is current and of
    /// the pane served now. The caller checks that the row was the whole
    /// reply: a screen replay can show a line that reads like one.
    pub(super) size: Option<PaneMetrics>,
}

/// Apply one `pane-info` row from the mirror connection's status poll.
pub(super) fn apply_polled_row(link: &MirrorLink, line: &str, pane_prefix: &str) -> PolledRow {
    let info = parse_pane_info(line);
    // Counted before the pane filter: a row read after the link moved on is
    // still that query's reply.
    let fresh = info.is_some() && link.cwd_polls.lock().answered_by(line);
    if !line.starts_with(pane_prefix) {
        return PolledRow::default();
    }
    apply_viewer_status(link, line);
    if !fresh {
        return PolledRow::default();
    }
    let live = line.strip_prefix('%').and_then(|r| r.split(' ').next());
    let live = live.and_then(|id| id.parse::<u32>().ok()) == Some(link.pane());
    PolledRow {
        // Every `cd` reaches a mirror's viewers through this row, within one
        // poll (card 01a1ce6a criterion 2).
        cwd: apply_pane_cwd(link, line),
        size: info
            .filter(|_| live)
            .map(|(_, cols, rows)| ((cols, rows), parse_cell_token(line))),
    }
}

/// Parse the cwd tokens off a `pane-info` reply row and, when they name a
/// different (path, host) than the link's last state, record the change
/// for the caller to broadcast.
pub(super) fn apply_pane_cwd(link: &MirrorLink, line: &str) -> Option<CwdUpdate> {
    let cwd = super::control::parse_cwd_token(line)?;
    let host = super::control::parse_cwdhost_token(line);
    record_cwd(link, cwd, host)
}

impl MirrorLink {
    /// Wait for the reply to the last size claim, so that a burst of resizes
    /// leaves one unanswered. Ends too when no reply is to be expected, and
    /// after [`MUX_REPLY_TIMEOUT`](super::MUX_REPLY_TIMEOUT). Blocks.
    pub(super) fn await_size_claim(&self) {
        let deadline = Instant::now() + super::MUX_REPLY_TIMEOUT;
        loop {
            {
                let mut state = self.commands.state.lock();
                if state.ended >= state.claim {
                    return;
                }
                self.commands.ended.wait_for(&mut state, CLAIM_CHECK);
            }
            let lost = self.writer.try_lock().is_some_and(|w| w.is_none());
            if lost || self.closed.load(Ordering::Relaxed) || Instant::now() >= deadline {
                return;
            }
        }
    }

    /// Ask the daemon for the size a viewer last asked for, on the pane
    /// shown now. Size and pane are read under the writer lock, so the last
    /// claim written is the newest size. With no connection the reconnect
    /// sends it.
    pub(super) fn claim_viewer_size(&self) {
        let mut guard = self.writer.lock();
        let size = *self.viewer_size.lock();
        if let (Some(writer), Some((cols, rows))) = (guard.as_mut(), size) {
            let pane = self.pane();
            // A failed write shows at the next poll.
            if writeln!(writer, "refresh-client -t %{pane} -C {cols}x{rows}")
                .and_then(|()| writer.flush())
                .is_ok()
            {
                self.commands.claimed();
            }
        }
    }

    /// Wake a drain thread parked in its status-poll wait: the daemon's
    /// reply to a status query is a line the drain's receive returns on, and
    /// a closed link then ends the loop at once instead of at the next
    /// once-a-second poll (ST-001: a reconnecting viewer otherwise stacks
    /// one dead mirror, with its whole terminal, per poll interval). Never
    /// blocks: a writer held by a resize or the drain itself means the
    /// drain is already awake.
    pub(super) fn wake_drain(&self) {
        let Some(mut writer) = self.writer.try_lock() else {
            return;
        };
        if let Some(writer) = writer.as_mut() {
            let pane = self.pane();
            // Counted before the write: the drain thread can read the reply
            // as soon as the line is out.
            self.cwd_polls.lock().sent(pane);
            if writeln!(writer, "pane-info -t %{pane} -M").is_ok() {
                self.commands.wrote();
                let _ = writer.flush();
            } else {
                self.cwd_polls.lock().unsent(pane);
            }
        }
    }
}

pub(super) fn query_viewer_status(link: &MirrorLink) -> io::Result<()> {
    let mut writer = link.writer.lock();
    let writer = writer
        .as_mut()
        .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
    let pane = link.pane();
    // Counted before the write, as in `wake_drain`.
    link.cwd_polls.lock().sent(pane);
    writeln!(writer, "pane-info -t %{pane} -M")
        .inspect_err(|_| link.cwd_polls.lock().unsent(pane))?;
    link.commands.wrote();
    writer.flush()
}

/// The seed command: `refresh-client -t %N -G` — the screen replay plus a
/// `%graphics-begin`/`%graphics-end` section carrying the pane's graphics
/// placements, so a mirror's `Connected.graphics` replays images placed
/// before attach. An `%error` first line means an older daemon rejected
/// the unknown flag: retry the plain form, which seeds screen-only,
/// exactly the pre-`-G` behavior. The reply's closing-flag generation
/// rides with the lines (the replay fence, card 01a20beb); `None` when
/// the daemon pre-dates the fence.
pub(super) fn seed_reply(
    writer: &mut LocalStream,
    reader: &MuxLines,
    pane: u32,
    history: &str,
    timeout: Duration,
) -> io::Result<Seed> {
    let mut reply = command_with_closing(
        writer,
        reader,
        &format!("refresh-client -t %{pane} -G{history}"),
        timeout,
    )?;
    if reply
        .0
        .first()
        .is_some_and(|line| line.starts_with("%error"))
    {
        reply = command_with_closing(
            writer,
            reader,
            &format!("refresh-client -t %{pane}"),
            timeout,
        )?;
    }
    Ok(Seed::parse(&reply.0, &reply.1))
}

/// The `refresh-client` flag that asks for no more history than `terminal`
/// keeps, for a daemon that takes it.
pub(super) fn history_flag(terminal: &Terminal, advertised: bool) -> String {
    if advertised {
        format!(" -H {}", terminal.grid().max_scrollback())
    } else {
        String::new()
    }
}

/// A seed reply, taken apart.
pub(super) struct Seed {
    pub(super) screen: String,
    /// The sequences for what the screen does not carry: modifyOtherKeys,
    /// the program's colours, pointer shape and badge. Empty when the pane has
    /// none of them.
    state: String,
    /// The kitty keyboard flags the closing line names.
    keyboard: Option<u16>,
    /// The flag stack under them (`kbdstack=`), empty when not named.
    stack: Vec<u16>,
    /// The main screen's flag stack and flags (`kbdmain=`), named while the
    /// pane shows the alternate screen.
    pub(super) hidden: Option<(Vec<u16>, u16)>,
    pub(super) graphics: Vec<SeedGraphicFrame>,
    /// The replay fence (card 01a20beb); `None` from a daemon without one.
    pub(super) generation: Option<u64>,
}

impl Seed {
    pub(super) fn parse(lines: &[String], closing: &str) -> Self {
        let (screen, graphics) = split_graphics_seed(lines);
        Self {
            state: seed_state(lines, closing),
            keyboard: closing_flag(closing, "kbd").and_then(|flags| flags.try_into().ok()),
            stack: seed_keyboard_stack(closing),
            hidden: seed_hidden_keyboard(closing),
            screen,
            graphics,
            generation: closing_flag(closing, "gen"),
        }
    }
}

impl Seed {
    /// The state for a terminal just reset. The flags are pushed, so the
    /// program's own pop clears them.
    pub(super) fn pushed_state(&self) -> String {
        let keys = self.keyboard.map(|flags| pushed_flags(&self.stack, flags));
        keys.unwrap_or_default() + &self.state
    }
}

/// The sequences for `flags` over `stack` on a screen that holds no keyboard
/// state. Without a named stack the flags are one push.
fn pushed_flags(stack: &[u16], flags: u16) -> String {
    match (stack, flags) {
        ([], 0) => String::new(),
        ([], flags) => format!("\x1b[>{flags}u"),
        (stack, flags) => keyboard_push_sequences(stack, flags),
    }
}

/// The entries `kbdstack=` names, 1 to 16 digit strings that fit u16; none
/// when it is malformed. `par_mux`'s `Reply` reads the same grammar.
fn seed_keyboard_stack(closing: &str) -> Vec<u16> {
    closing
        .split_whitespace()
        .find_map(|token| token.strip_prefix("kbdstack="))
        .and_then(|list| {
            let entries = list.split(',').take(17).map(|n| {
                let digits = n.bytes().all(|b| b.is_ascii_digit());
                digits.then(|| n.parse().ok()).flatten()
            });
            entries.collect::<Option<Vec<u16>>>()
        })
        .filter(|stack| stack.len() <= 16)
        .unwrap_or_default()
}

/// The stack and, last, the flags `kbdmain=` names; `None` when it is
/// missing or malformed.
fn seed_hidden_keyboard(closing: &str) -> Option<(Vec<u16>, u16)> {
    let list = closing
        .split_whitespace()
        .find_map(|token| token.strip_prefix("kbdmain="))?;
    let mut numbers = list
        .split(',')
        .take(18)
        .map(|n| n.parse().ok())
        .collect::<Option<Vec<u16>>>()?;
    if numbers.len() > 17 {
        return None;
    }
    let flags = numbers.pop()?;
    Some((numbers, flags))
}

/// What goes ahead of a screen replay so that a viewer's main screen has the
/// keyboard state `term` holds under its alternate screen; empty when none.
fn hidden_keyboard_sequences(term: &Terminal) -> String {
    term.hidden_keyboard_state()
        .map_or_else(String::new, |(stack, flags)| {
            keyboard_push_sequences(stack, flags)
        })
}

/// The longest badge and pointer shape a seed may name, as base64.
const MAX_SEED_BADGE_BYTES: usize = 8 * 1024;
const MAX_SEED_POINTER_BYTES: usize = 88;
/// 64 KiB of a user variable's name or value, as base64.
const MAX_SEED_USER_VAR_BYTES: usize = 88 * 1024;

/// The longest colour list a seed may name, as base64: every palette entry
/// and the three default colours fit.
const MAX_SEED_COLOR_BYTES: usize = 8 * 1024;

/// The sequences `colors=` names, when every one of them sets a palette entry
/// or a default colour to `#rrggbb`; nothing else reaches the mirror.
fn seed_colors(closing: &str) -> Option<String> {
    use base64::Engine as _;
    let value = closing
        .split_whitespace()
        .find_map(|token| token.strip_prefix("colors="))
        .filter(|value| value.len() <= MAX_SEED_COLOR_BYTES)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let sets_a_color = |sequence: &str| {
        let body = sequence.strip_prefix("\x1b]")?.strip_suffix('\x07')?;
        let (target, hex) = body.rsplit_once(";#")?;
        let named = matches!(target, "10" | "11" | "12")
            || target
                .strip_prefix("4;")
                .is_some_and(|index| index.parse::<u8>().is_ok());
        (named && hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())
    };
    text.split_inclusive('\x07')
        .all(|sequence| sets_a_color(sequence).is_some())
        .then_some(text)
}

/// The sequences that set what `closing` (`mok=`, `colors=`) and the graphics
/// section (`%modes`, `%uservar`, `%badge`, `%pointer`, base64) name. A program chooses
/// the section values, so one that could end its sequence early is dropped.
fn seed_state(lines: &[String], closing: &str) -> String {
    use base64::Engine as _;
    let mut state = String::new();
    if let Some(mode @ 1..=2) = closing_flag(closing, "mok") {
        state += &format!("\x1b[>4;{mode}m");
    }
    state += &seed_colors(closing).unwrap_or_default();
    let section = lines
        .iter()
        .rposition(|line| line == GRAPHICS_SEED_BEGIN)
        .map_or(&[][..], |begin| &lines[begin + 1..]);
    let section = section.iter().take_while(|line| *line != GRAPHICS_SEED_END);
    let text = |value: &str, limit: usize| {
        if value.len() > limit {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value)
            .ok()?;
        String::from_utf8(bytes).ok()
    };
    for line in section {
        if let Some(modes) = line.strip_prefix("%modes ") {
            for mode in modes.split_whitespace() {
                match mode {
                    "sdm=1" => state += "\x1b[?80h",
                    "sace=1" => state += "\x1b[1*x",
                    _ => {}
                }
            }
        } else if let Some((name, value)) = line
            .strip_prefix("%uservar ")
            .and_then(|rest| rest.split_once(' '))
        {
            let name = text(name, MAX_SEED_USER_VAR_BYTES).filter(|name| {
                !name.is_empty() && !name.contains(|c: char| c.is_control() || c == ';' || c == '=')
            });
            if let Some(name) = name.filter(|_| text(value, MAX_SEED_USER_VAR_BYTES).is_some()) {
                state += &format!("\x1b]1337;SetUserVar={name}={value}\x07");
            }
        } else if let Some(value) = line.strip_prefix("%badge ") {
            if text(value, MAX_SEED_BADGE_BYTES).is_some() {
                state += &format!("\x1b]1337;SetBadgeFormat={value}\x07");
            }
        } else if let Some(value) = line.strip_prefix("%pointer ") {
            if let Some(shape) = text(value, MAX_SEED_POINTER_BYTES)
                .filter(|shape| !shape.chars().any(char::is_control))
            {
                state += &format!("\x1b]22;{shape}\x07");
            }
        }
    }
    state
}

/// A resolved active-workspace pane, everything the re-seed needs.
struct WorkspaceTarget {
    session: String,
    pane: u32,
    window: String,
    cols: usize,
    rows: usize,
    /// The `pane-info -M` reply line, re-parsed into the viewer-status
    /// snapshot the viewers of the new pane start from.
    status_line: String,
    /// The new pane's title, empty when it has none.
    title: String,
    /// The `refresh-client -t %NEW -G` replay's screen part — the reply
    /// with its graphics section split off.
    screen: String,
    /// The seed's graphics placements, ingested after the screen replay.
    graphics: Vec<SeedGraphicFrame>,
    /// [`Seed::state`].
    state: String,
    /// The seed reply's closing-flag generation — the replay fence the
    /// re-seed arms (card 01a20beb). `None` feeds unfenced (pre-fence
    /// daemon) until the next seeded re-seed.
    generation: Option<u64>,
    hidden: Option<(Vec<u16>, u16)>,
}

/// One graphics placement the seed carried: the daemon's store entry in
/// the frame shape [`apply_inline_image`] ingests.
#[derive(Clone)]
pub(super) struct SeedGraphicFrame {
    id: u64,
    col: u32,
    row: u32,
    width: u32,
    height: u32,
    data: Vec<u8>,
    /// `(cols, rows)` of a placement with a display size, from its
    /// `%gfxcells` line.
    cells: Option<(u32, u32)>,
    kitty: SeedKitty,
}

/// What a seed frame says about Kitty.
#[derive(Clone, Copy)]
enum SeedKitty {
    /// A placement of another protocol, or from a daemon that names no ids.
    None,
    /// From a placement's `%gfxkitty` line.
    Placement {
        image: u32,
        placement: Option<u32>,
        z: i32,
        /// Set by a `%gfxchild` line.
        parent: Option<SeedParent>,
    },
    /// A `%gfximage` line: stored data, shown nowhere.
    Stored { image: u32 },
}

/// The placement a relative one follows, and its offset from it in cells.
#[derive(Clone, Copy)]
struct SeedParent {
    image: u32,
    placement: Option<u32>,
    dx: i32,
    dy: i32,
}

/// Daemon placement ids plus this offset keep seed graphics out of the
/// mirror process's own graphic-id counter range: a placement parsed
/// after attach draws ids from the mirror's counter (small numbers), and
/// an unchanged seed id colliding with it would put two graphics under
/// one id in the mirror store.
pub(super) const SEED_GRAPHICS_ID_OFFSET: u64 = 1 << 62;

/// Marker lines framing the seed's graphics section — the daemon side
/// writes them (crates/par-mux `graphics_seed_section`); keep the two
/// spellings in sync. A pane can print any text, so the split anchors on
/// the LAST begin marker.
const GRAPHICS_SEED_BEGIN: &str = "%graphics-begin";
const GRAPHICS_SEED_END: &str = "%graphics-end";

/// Split a seed reply into its screen part and its graphics frames. The
/// section is optional: a flagless reply (older daemon, or no graphics
/// on the pane) is all screen.
pub(super) fn split_graphics_seed(lines: &[String]) -> (String, Vec<SeedGraphicFrame>) {
    let Some(begin) = lines.iter().rposition(|line| line == GRAPHICS_SEED_BEGIN) else {
        return (lines.join("\n"), Vec::new());
    };
    let Some(span) = lines[begin + 1..]
        .iter()
        .position(|line| line == GRAPHICS_SEED_END)
    else {
        return (lines.join("\n"), Vec::new());
    };
    let screen = lines[..begin].join("\n");
    let section = &lines[begin + 1..begin + 1 + span];
    let mut frames: Vec<SeedGraphicFrame> = section
        .iter()
        .filter_map(|line| parse_seed_graphic(line))
        .collect();
    for (id, cells) in section.iter().filter_map(|line| parse_seed_cells(line)) {
        if let Some(frame) = frames.iter_mut().find(|frame| frame.id == id) {
            frame.cells = Some(cells);
        }
    }
    for (id, kitty) in section.iter().filter_map(|line| parse_seed_kitty(line)) {
        if let Some(frame) = frames.iter_mut().find(|frame| frame.id == id) {
            frame.kitty = kitty;
        }
    }
    frames.extend(section.iter().filter_map(|line| parse_seed_image(line)));
    (screen, frames)
}

/// Parse one `%gfx <id> <col> <row> <width> <height> <base64-rgba>` line;
/// `None` skips a malformed line rather than failing the whole seed.
fn parse_seed_graphic(line: &str) -> Option<SeedGraphicFrame> {
    use base64::Engine as _;
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() != 7 || fields[0] != "%gfx" {
        return None;
    }
    let id = fields[1].parse().ok()?;
    let col = fields[2].parse().ok()?;
    let row = fields[3].parse().ok()?;
    let width = fields[4].parse().ok()?;
    let height = fields[5].parse().ok()?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(fields[6])
        .ok()?;
    Some(SeedGraphicFrame {
        id,
        col,
        row,
        width,
        height,
        data,
        cells: None,
        kitty: SeedKitty::None,
    })
}

/// Parse one `%gfxkitty <id> <image-id> <placement-id or -> <z>` line, or a
/// `%gfxchild` line: the same four, then `<parent-image>
/// <parent-placement or -> <dx> <dy>`.
fn parse_seed_kitty(line: &str) -> Option<(u64, SeedKitty)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let optional = |field: &str| match field {
        "-" => Some(None),
        id => id.parse().ok().map(Some),
    };
    let (id, image, placement, z, parent) = match fields[..] {
        ["%gfxkitty", id, image, placement, z] => (id, image, placement, z, None),
        ["%gfxchild", id, image, placement, z, parent, pid, dx, dy] => {
            let parent = SeedParent {
                image: parent.parse().ok()?,
                placement: optional(pid)?,
                dx: dx.parse().ok()?,
                dy: dy.parse().ok()?,
            };
            (id, image, placement, z, Some(parent))
        }
        _ => return None,
    };
    let kitty = SeedKitty::Placement {
        image: image.parse().ok()?,
        placement: optional(placement)?,
        z: z.parse().ok()?,
        parent,
    };
    Some((id.parse().ok()?, kitty))
}

/// Parse one `%gfximage <image-id> <width> <height> <base64-rgba>` line.
fn parse_seed_image(line: &str) -> Option<SeedGraphicFrame> {
    use base64::Engine as _;
    let fields: Vec<&str> = line.split_whitespace().collect();
    let ["%gfximage", image, width, height, data] = fields[..] else {
        return None;
    };
    Some(SeedGraphicFrame {
        id: 0,
        col: 0,
        row: 0,
        width: width.parse().ok()?,
        height: height.parse().ok()?,
        data: base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()?,
        cells: None,
        kitty: SeedKitty::Stored {
            image: image.parse().ok()?,
        },
    })
}

/// Parse one `%gfxcells <id> <cols> <rows>` line.
fn parse_seed_cells(line: &str) -> Option<(u64, (u32, u32))> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let ["%gfxcells", id, cols, rows] = fields[..] else {
        return None;
    };
    Some((id.parse().ok()?, (cols.parse().ok()?, rows.parse().ok()?)))
}

/// Ingest the seed's placements into the mirror store so
/// `Connected.graphics` replays them. Oldest first, so the store stays
/// chronological and the connect replay (newest first) matches the
/// daemon's own selection. Seed ids ride [`SEED_GRAPHICS_ID_OFFSET`]; a
/// frame over the wire cap is skipped exactly like an oversize live
/// frame. Returns the store ids actually ingested, so the caller can tag
/// each with the seed's pane in its side map.
pub(super) fn ingest_graphics_seed(
    terminal: &mut Terminal,
    frames: &[SeedGraphicFrame],
) -> Vec<u64> {
    let mut ingested: Vec<u64> = Vec::new();
    // Oldest first, and ahead of every placement: storing an image deletes
    // the placements of its id.
    for frame in frames.iter().rev() {
        if let SeedKitty::Stored { image } = frame.kitty {
            let (width, height) = (frame.width as usize, frame.height as usize);
            let bytes = width.checked_mul(height).and_then(|n| n.checked_mul(4));
            if bytes == Some(frame.data.len()) && frame.data.len() <= MAX_INLINE_IMAGE_BYTES {
                terminal.graphics_store_mut().store_kitty_image(
                    image,
                    width,
                    height,
                    frame.data.clone(),
                );
            }
        }
    }
    for frame in frames.iter().rev() {
        if matches!(frame.kitty, SeedKitty::Stored { .. }) {
            continue;
        }
        if frame.data.len() > MAX_INLINE_IMAGE_BYTES {
            crate::debug_error!(
                "STREAMING",
                "seed graphic {} not ingested: {} payload bytes exceed the {}-byte cap",
                frame.id,
                frame.data.len(),
                MAX_INLINE_IMAGE_BYTES
            );
            continue;
        }
        let message = ServerMessage::from(InlineImageFrame {
            image_id: SEED_GRAPHICS_ID_OFFSET + frame.id,
            pane_id: None,
            format: "rgba".to_string(),
            width: frame.width,
            height: frame.height,
            data: frame.data.clone(),
            col: frame.col,
            row: frame.row,
            pane: None,
            cols: frame.cells.map(|(cols, _)| cols),
            rows: frame.cells.map(|(_, rows)| rows),
        });
        let _ = apply_inline_image(terminal, &message);
        if let SeedKitty::Placement {
            image,
            placement,
            z,
            ..
        } = frame.kitty
        {
            // So that the program's later `a=d` and `a=p` by id find it.
            if let Some(graphic) = terminal
                .graphics_store_mut()
                .all_graphics_mut()
                .iter_mut()
                .find(|graphic| graphic.id == SEED_GRAPHICS_ID_OFFSET + frame.id)
            {
                graphic.protocol = crate::graphics::GraphicProtocol::Kitty;
                graphic.kitty_image_id = Some(image);
                graphic.kitty_placement_id = placement;
                graphic.placement.z_index = z;
            }
        }
        ingested.push(SEED_GRAPHICS_ID_OFFSET + frame.id);
    }
    // Once every placement has its ids. A child whose parent was left out is
    // not made one: the store deletes a child without a parent.
    for frame in frames {
        let SeedKitty::Placement {
            parent: Some(parent),
            ..
        } = frame.kitty
        else {
            continue;
        };
        let graphics = terminal.graphics_store_mut().all_graphics_mut();
        let present = graphics.iter().any(|g| {
            g.kitty_image_id == Some(parent.image)
                && parent
                    .placement
                    .is_none_or(|p| g.kitty_placement_id == Some(p))
        });
        if let Some(graphic) = graphics
            .iter_mut()
            .find(|g| present && g.id == SEED_GRAPHICS_ID_OFFSET + frame.id)
        {
            graphic.parent_image_id = Some(parent.image);
            graphic.parent_placement_id = parent.placement;
            graphic.relative_x_offset = parent.dx;
            graphic.relative_y_offset = parent.dy;
        }
    }
    ingested
}

/// What re-resolving the active workspace's pane found.
pub(super) enum Follow {
    /// The mirror was swapped to another pane or window.
    Moved,
    /// The mirrored pane is the active one.
    Current,
    /// There is no pane to show, or it could not be asked for.
    Lost,
}

/// Re-resolve the daemon's active workspace pane and, when it moved (the
/// answer), re-seed the mirror IN PLACE — same streaming session, no reconnect
/// (card 01a16ab7): reset the mirror terminal, replay the new pane's
/// screen, and push a fresh screen-restore sequence to the attached
/// viewers as an `Output` frame.
///
/// Resolution runs over a short-lived daemon connection: the resolution
/// commands must not interleave with the mirror connection's own
/// status-query reply blocks, where a reply block read here could be
/// misattributed. The drain being briefly blocked IS the ordering
/// guarantee: everything it applies before the retarget belongs to the
/// old pane, and after the seed everything it applies is filtered to the
/// new pane id.
pub(super) fn follow_active_workspace(
    link: &Arc<MirrorLink>,
    session_id: &str,
    socket: &std::path::Path,
    timeout: Duration,
    server: &Option<std::sync::Weak<StreamingServer>>,
) -> Follow {
    if link.closed.load(Ordering::Relaxed) {
        return Follow::Lost;
    }
    // Another kill can land between the resolution's commands, which then
    // answer `%error`: ask again from the start.
    let deadline = Instant::now() + RESOLVE_WINDOW;
    loop {
        match resolve_workspace_target(socket, link, timeout) {
            Ok(Some(target)) => {
                apply_workspace_target(link, session_id, server, target);
                return Follow::Moved;
            }
            Ok(None) => return Follow::Current,
            // `Other` is the daemon's `%error` or a listing with no active
            // pane. No session, and a lost daemon, have other kinds.
            Err(err)
                if err.kind() == io::ErrorKind::Other
                    && Instant::now() < deadline
                    && !link.closed.load(Ordering::Relaxed) =>
            {
                std::thread::sleep(RESOLVE_PAUSE);
            }
            Err(err) => {
                crate::debug_error!("STREAMING", "workspace-active re-resolution failed: {err}");
                return Follow::Lost;
            }
        }
    }
}

/// How long a re-resolution that the daemon refuses is retried, and the pause
/// between two attempts.
pub(super) const RESOLVE_WINDOW: Duration = Duration::from_secs(2);
pub(super) const RESOLVE_PAUSE: Duration = Duration::from_millis(20);

/// Resolve the daemon's active workspace pane over its own short-lived
/// connection, with everything the re-seed needs, or `None` when the
/// followed pane is already the active one. Errors leave the current pane
/// mirrored: the next notification that the active pane may have moved
/// retries.
fn resolve_workspace_target(
    socket: &std::path::Path,
    link: &MirrorLink,
    timeout: Duration,
) -> io::Result<Option<WorkspaceTarget>> {
    let stream = connect_local_stream_bounded(socket, Instant::now() + timeout)?;
    let mut writer = stream.try_clone()?;
    let reader = MuxLines::spawn(stream)?;
    let (session, pane) = query_active_workspace_pane(&mut writer, &reader, timeout)?;
    let info = command(
        &mut writer,
        &reader,
        &format!("pane-info -t %{pane} -M"),
        timeout,
    )?;
    let (window, cols, rows) = info
        .first()
        .and_then(|l| parse_pane_info(l))
        .ok_or_else(|| io::Error::other(format!("bad pane-info reply {info:?}")))?;
    // `break-pane` keeps the pane and changes its window.
    if pane == link.pane() && window == link.window() {
        return Ok(None);
    }
    let status_line = info.first().cloned().unwrap_or_default();
    let title = pane_title(&mut writer, &reader, pane, timeout)?;
    let seed = seed_reply(&mut writer, &reader, pane, &link.history, timeout)?;
    Ok(Some(WorkspaceTarget {
        state: seed.pushed_state(),
        hidden: seed.hidden,
        title,
        session,
        pane,
        window,
        cols,
        rows,
        status_line,
        screen: seed.screen,
        graphics: seed.graphics,
        generation: seed.generation,
    }))
}

/// Swap the mirror to the new pane: retarget, reset the terminal, replay
/// the seed, refresh the viewer-status snapshot, then redraw the viewers
/// in place with the same screen-restore sequence a fresh connect would
/// carry.
fn apply_workspace_target(
    link: &Arc<MirrorLink>,
    session_id: &str,
    server: &Option<std::sync::Weak<StreamingServer>>,
    target: WorkspaceTarget,
) {
    if link.closed.load(Ordering::Relaxed) {
        return;
    }
    // The respawn path reuses this apply with an unnamed target; only a
    // workspace retarget logs the active-workspace resolution.
    if !target.session.is_empty() {
        debug_log_active_workspace(&target.session, target.pane);
    }
    let mut batches = Vec::new();
    let mut resized = false;
    let had_badge;
    let had_bars;
    let closed;
    let old_pointer;
    let retitled;
    let ingested: Vec<u64>;
    {
        let mut term = link.terminal.write();
        let old_title = term.title().to_string();
        old_pointer = term.pointer_shape().map(str::to_string);
        // The reset drops these, and the news of it is discarded below.
        had_bars = !term.named_progress_bars().is_empty();
        closed = cut_off_zone(&term);
        term.reset();
        // Before the seed, whose images take the new pane's rows.
        let (cell_w, cell_h) = parse_cell_token(&target.status_line);
        term.set_cell_dimensions(cell_w, cell_h);
        // The reset keeps the badge and the colors, and the seed names
        // neither.
        had_badge = term.badge_format().is_some();
        term.set_badge_format(None);
        if term.size() != (target.cols, target.rows) {
            resized = true;
            // Counted under the lock, for a joiner's cut.
            link.output_applied
                .fetch_add(RESIZE_UNIT, Ordering::Release);
            batches.push(term.resize_deferred(target.cols, target.rows));
        }
        // After the resize, so the default stops cover the new width.
        let seeded =
            default_tab_stops(target.cols) + RESET_PROGRAM_COLORS + &target.screen + &target.state;
        batches.push(term.process_deferred(seeded.as_bytes()));
        term.drain_responses();
        if let Some((stack, flags)) = &target.hidden {
            term.set_hidden_keyboard_state(stack, *flags);
        }
        term.set_title(target.title.clone());
        // The daemon names only the user title here, so the program's is
        // unknown until it sets one.
        *link.label.lock() = (parse_label_token(&target.status_line) && !target.title.is_empty())
            .then(|| UserTitle {
                label: target.title.clone(),
                program: String::new(),
            });
        retitled = old_title != target.title;
        ingested = ingest_graphics_seed(&mut term, &target.graphics);
        link.seeded_on_alt
            .store(term.is_alt_screen_active(), Ordering::Relaxed);
        // The new seed is drawn at its own width.
        link.reflowed_images.store(false, Ordering::Relaxed);
        // What the replay raised is not news to anyone.
        term.poll_events();
        // The re-seed's export generation re-arms the fence: chunks the
        // daemon stamped at or before this replay are on the screen just
        // applied, and their late fan-out dispatch must not double-feed
        // the mirror (card 01a20beb). The drain thread runs this apply
        // (both re-seed paths are notification arms), so the write
        // serializes with the feed checks.
        *link.output_fence.lock() = target.generation;
    }
    {
        // The re-seed replaced the store: pane attribution follows it, so
        // stale entries (old-pane seeds, pre-switch live frames) are
        // dropped and the new seed's ids tag the NEW pane.
        let pane_label = format!("pane-{}", target.pane);
        let mut map = link.graphics_panes.lock();
        map.retain(|id, _| ingested.contains(id));
        for id in &ingested {
            map.insert(*id, pane_label.clone());
        }
    }
    for batch in batches {
        batch.deliver();
    }
    // The descriptor swap (ARC-002): parse everything the new pane's
    // pane-info row carries, then swap pane/window/status/process/cwd as
    // ONE value under the descriptor guard — input, size contributions,
    // viewer-status, process state and cwd either all still describe the
    // old pane or all describe the new one. The seed is applied above, so
    // the swap lands immediately before the restore push instead of
    // before the seed (the old order left input targeting the new pane
    // while viewers still painted the old one).
    let status = (!target.status_line.is_empty())
        .then(|| parse_viewer_status(&target.status_line))
        .flatten();
    // The re-seed lands on whatever state the pane is in now — a retarget
    // follows the daemon's active pane, a respawn restarts it — and the
    // pane-info row is the evidence, so viewers of the OLD pane state
    // converge without a reconnect.
    let (exited, code) = parse_pane_exited_token(&target.status_line).unwrap_or((false, None));
    let process = ServerMessage::PaneProcessState {
        pane_id: format!("%{}", target.pane),
        state: if exited { "exited" } else { "running" }.to_string(),
        exit_code: exited.then_some(code).flatten(),
    };
    // The pane (possibly a different one) the mirror now serves: its cwd
    // replaces the old pane's, and connected viewers learn the switch as a
    // CwdChanged (card 01a1ce6a). A row without cwd tokens (older daemon)
    // clears the state so the next Connected does not name the previous
    // pane's directory. The dedupe reads the stored (old-pane) path BEFORE
    // the swap, with record_cwd's rule: a real pane move broadcasts, a
    // same-path retarget stays silent; the token-less arm clears without a
    // broadcast, exactly the old arm's behavior.
    let (new_cwd, cwd_update) = {
        let stored = link.target.lock().cwd.clone();
        match parse_cwd_token(&target.status_line) {
            Some(cwd) => {
                let host = parse_cwdhost_token(&target.status_line);
                let changed = stored.as_ref() != Some(&(cwd.clone(), host.clone()));
                let update = changed.then(|| CwdUpdate {
                    old: stored.as_ref().map(|(c, _)| c.clone()),
                    new: cwd.clone(),
                    host: host.clone(),
                });
                (Some((cwd, host)), update)
            }
            None => (None, None),
        }
    };
    if new_cwd.is_none() {
        if let Some(session) = link
            .session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            session.clear_mux_cwd();
        }
    }
    link.cwd_polls.lock().superseded(target.pane);
    link.set_target(MirrorTarget {
        pane: target.pane,
        window: target.window.clone(),
        status: status.clone(),
        process: Some(process.clone()),
        cwd: new_cwd,
    });
    // Session pushes with the owned values, no descriptor re-locks — the
    // same updates the per-cell helpers ran, in the same order.
    if let Some((size, viewers)) = status {
        if let Some(session) = link
            .session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            session.update_mux_status(size, viewers);
        }
    }
    if let Some(session) = link
        .session
        .read()
        .as_ref()
        .and_then(std::sync::Weak::upgrade)
    {
        session.update_pane_process(process);
    }
    if let Some(update) = cwd_update {
        if let Some(session) = link
            .session
            .read()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            session.update_mux_cwd(update.new.clone(), update.host.clone());
        }
        if let Some(server) = server.as_ref().and_then(std::sync::Weak::upgrade) {
            server.send_to_session(session_id, cwd_changed_message(&update));
        }
    }
    // The reset drops the viewers' images, so the new pane's follow it, as
    // in the lag resync.
    let session = link
        .session
        .read()
        .as_ref()
        .and_then(std::sync::Weak::upgrade);
    let (hidden, restore, images, new_badge, new_pointer) = {
        let term = link.terminal.read();
        let images = session.map_or_else(Vec::new, |session| {
            session.graphics_replay(&term, usize::MAX)
        });
        let hidden = hidden_keyboard_sequences(&term);
        let restore = term.export_screen_restore_sequence();
        let restore = trim_history(restore, screen_frame_budget().saturating_sub(hidden.len()));
        let pointer = term.pointer_shape().map(str::to_string);
        (hidden, restore, images, term.evaluate_badge(), pointer)
    };
    // Ahead of the screen reset.
    if let Some(closed) = closed {
        send_chunk(link, closed);
    }
    if had_bars {
        let removed = ServerMessage::progress_bar_changed(
            ProgressBarAction::RemoveAll,
            String::new(),
            None,
            None,
            None,
        );
        send_chunk(link, OutputChunk::event(removed));
    }
    if resized {
        // Queued behind any output and resize still on its way out.
        send_chunk(
            link,
            OutputChunk::resize(target.cols as u16, target.rows as u16),
        );
    }
    // Queued, so an old pane's title or badge still on its way cannot land
    // after these.
    if retitled {
        send_chunk(link, OutputChunk::event(ServerMessage::title(target.title)));
    }
    // Neither the reset nor the replay says that the old program's shape is
    // gone.
    if new_pointer != old_pointer {
        send_chunk(
            link,
            OutputChunk::event(ServerMessage::pointer_shape_changed(new_pointer)),
        );
    }
    // The old pane's partial UTF-8 and parser state cannot carry over.
    link.decoder.lock().reset(&[]);
    let tabs = default_tab_stops(target.cols);
    // A viewer keeps its badge across the reset, as bytes or as a message.
    let mut badge = "";
    if had_badge {
        badge = "\x1b]1337;SetBadgeFormat=\x07";
        send_chunk(link, OutputChunk::event(ServerMessage::badge_changed(None)));
    }
    if new_badge.is_some() {
        send_chunk(
            link,
            OutputChunk::event(ServerMessage::badge_changed(new_badge)),
        );
    }
    let state = &target.state;
    forward(
        link,
        format!("{SCREEN_RESET}{tabs}{RESET_PROGRAM_COLORS}{badge}{hidden}{restore}{state}")
            .as_bytes(),
        None,
    );
    for image in images.into_iter().rev() {
        send_chunk(link, OutputChunk::event(ServerMessage::from(image)));
    }
}

/// A screen replay's history lines, oldest first, and everything after them.
fn split_history(sequence: &str) -> (Vec<&str>, &str) {
    let mut lines = Vec::new();
    if !sequence.starts_with("\x1b[H\r") {
        return (lines, sequence);
    }
    let mut rest = &sequence["\x1b[H".len()..];
    while let Some((line, after)) = rest.strip_prefix('\r').and_then(|r| r.split_once('\n')) {
        lines.push(line);
        rest = after;
    }
    // The move to the last row and the line feeds that push history off.
    let rest = rest.split_once('H').map_or(rest, |(_, after)| after);
    (lines, rest.trim_start_matches('\n'))
}

/// Whether two replays show the same screen and the same history, as far back
/// as both reach: the mirror's scrollback limit need not be the pane's.
fn same_screen(mirror: &str, pane: &str) -> bool {
    let (mine, my_screen) = split_history(mirror);
    let (theirs, their_screen) = split_history(pane);
    let common = mine.len().min(theirs.len());
    my_screen == their_screen
        && (common > 0 || mine.len() == theirs.len())
        && mine[mine.len() - common..] == theirs[theirs.len() - common..]
}

/// The pane's replay as a mirror that was fed it exports it. The pane keeps a
/// history row at the width it scrolled off at, and a narrower mirror wraps it.
pub(super) fn redrawn(term: &Terminal, replay: &str) -> String {
    let (cols, rows) = term.size();
    let mut drawn = Terminal::with_scrollback(cols, rows, term.grid().max_scrollback());
    drawn.set_cell_border_features(term.cell_border_features());
    let (cell_w, cell_h) = term.cell_dimensions();
    drawn.set_cell_dimensions(cell_w, cell_h);
    drawn.process(replay.as_bytes());
    drawn.export_screen_restore_sequence()
}

/// What a reset drops and a replay does not name, as the sequences that set it
/// again on a terminal just reset. The caller sets the keyboard flags.
fn unreplayed_state(term: &Terminal) -> impl Fn() -> String {
    let saved = term.saved_state_sequences();
    let title = term.title().to_string();
    let pointer = term.pointer_shape().map(str::to_string);
    let other_keys = term.modify_other_keys_mode();
    let colors = term.program_color_sequences();
    move || {
        // The saved titles and palettes first: the current ones go over what
        // building them leaves, an empty title too.
        let mut out = saved.clone();
        if !title.is_empty() || !saved.is_empty() {
            out += &format!("\x1b]2;{title}\x07");
        }
        if let Some(shape) = &pointer {
            out += &format!("\x1b]22;{shape}\x07");
        }
        if other_keys != 0 {
            out += &format!("\x1b[>4;{other_keys}m");
        }
        out + &colors
    }
}

/// Ingest the seed's images the mirror does not already show, and return
/// their frames, oldest first.
fn missing_images(
    link: &MirrorLink,
    term: &mut Terminal,
    seed: &[SeedGraphicFrame],
    pane: u32,
    pane_label: &str,
) -> Vec<InlineImageFrame> {
    // One drawn since the pane left the alternate screen arrived as output,
    // under an id of the mirror's own.
    let new: Vec<SeedGraphicFrame> = seed
        .iter()
        .filter(|frame| !matches!(frame.kitty, SeedKitty::Stored { .. }))
        .filter(|frame| {
            !term.all_graphics().iter().any(|shown| {
                shown.position.0 == frame.col as usize
                    && inline_image_frame_struct(term, shown.id, None)
                        .is_some_and(|mine| shows(&mine, frame))
            })
        })
        .cloned()
        .collect();
    let ingested = ingest_graphics_seed(term, &new);
    let mut map = link.graphics_panes.lock();
    for id in &ingested {
        map.insert(*id, pane_label.to_string());
    }
    ingested
        .iter()
        .filter_map(|&id| inline_image_frame_struct(term, id, Some(pane)))
        .map(|mut frame| {
            frame.pane = Some(pane_label.to_string());
            frame
        })
        .collect()
}

/// Whether the mirror's image `mine` is the one the seed carries. Both hold
/// the visible part, not the stored pixels. The two sides of a sized image may
/// cut its scrolled rows a few pixel rows apart, less than one cell row: one
/// buffer is then the end of the other.
fn shows(mine: &InlineImageFrame, seed: &SeedGraphicFrame) -> bool {
    if (mine.col, mine.row, mine.width) != (seed.col, seed.row, seed.width) {
        return false;
    }
    if mine.height == seed.height && mine.data == seed.data {
        return true;
    }
    let (Some(cols), Some(rows), Some(cells)) = (mine.cols, mine.rows, seed.cells) else {
        return false;
    };
    (cols, rows) == cells
        && mine.height.abs_diff(seed.height) <= mine.height.max(seed.height).div_ceil(rows.max(1))
        && (mine.data.ends_with(&seed.data) || seed.data.ends_with(&mine.data))
}

/// Keyboard flags and their stack, modifyOtherKeys level, badge text, pointer shape and the
/// program's colours.
type NamedState = ((u16, Vec<u16>), u8, Option<String>, Option<String>, String);

/// What a replay names beside the screen, as the mirror has it.
fn named_state(term: &Terminal) -> NamedState {
    (
        (term.keyboard_flags(), term.keyboard_stack().to_vec()),
        term.modify_other_keys_mode(),
        term.evaluate_badge(),
        term.pointer_shape().map(str::to_string),
        term.program_color_sequences(),
    )
}

/// Replace the mirror's screen with the pane's, when they differ: after a
/// resize, and as the second replay after a retarget or respawn. The keyboard
/// state, colours, badge and pointer shape a reply names are applied either way, since
/// a program can change them without drawing. One it does not name is kept:
/// an older daemon sends no `%badge` or `%pointer` line.
pub(super) fn apply_resize_seed(link: &Arc<MirrorLink>, reply: &[String], closing: &str) {
    if link.closed.load(Ordering::Relaxed) {
        return;
    }
    let Seed {
        screen,
        mut state,
        keyboard,
        stack,
        hidden,
        graphics,
        generation,
    } = Seed::parse(reply, closing);
    // An off keyboard mode is named by the closing line only, and a reset
    // viewer may keep it.
    if closing_flag(closing, "mok") == Some(0) {
        state += "\x1b[>4;0m";
    }
    let mut batches = Vec::new();
    // Taken before the terminal is locked.
    let pane = link.pane();
    let pane_label = link.pane_label();
    let session = link
        .session
        .read()
        .as_ref()
        .and_then(std::sync::Weak::upgrade);
    let (images, chunk, told, closed) = {
        let mut term = link.terminal.write();
        // The daemon owes this connection what the replay does not show, and
        // sends it ahead of the first chunk past the stamp.
        *link.output_fence.lock() = generation;
        let before = named_state(&term);
        let own_hidden = term
            .hidden_keyboard_state()
            .map(|(stack, flags)| (stack.to_vec(), flags));
        // A viewer can only be given another main-screen state by a replay.
        if (hidden.is_none() || hidden == own_hidden)
            && !link.reflowed_images.swap(false, Ordering::Relaxed)
            && term.unfinished_sequence().is_empty()
            && term.unfinished_character().is_empty()
            && !term.synchronized_updates()
            && link.decoder.lock().is_empty()
        {
            let mine = term.export_screen_restore_sequence();
            if same_screen(&mine, &screen) || same_screen(&mine, &redrawn(&term, &screen)) {
                let shown = !term.is_alt_screen_active()
                    && link.seeded_on_alt.swap(false, Ordering::Relaxed);
                let frames = if shown {
                    missing_images(link, &mut term, &graphics, pane, &pane_label)
                } else {
                    Vec::new()
                };
                // For the screen that stays: `=` changes the flags in place.
                // A terminal holding none gets them pushed, so that the
                // program's pop clears them.
                let none_held = term.keyboard_flags() == 0 && term.keyboard_stack().is_empty();
                let sets = match keyboard {
                    Some(flags) if none_held && (flags != 0 || !stack.is_empty()) => {
                        pushed_flags(&stack, flags) + &state
                    }
                    Some(flags) => format!("\x1b[={flags}u{state}"),
                    None => state.clone(),
                };
                let batch = term.process_deferred(sets.as_bytes());
                term.drain_responses();
                term.poll_events();
                let mut told = named_changes(&before, &term);
                // Counted under the lock, for a joiner's cut.
                if named_state(&term) != before {
                    told.insert(0, chunk_for(link, sets.as_bytes(), None));
                }
                drop(term);
                batch.deliver();
                let frames = frames.into_iter().map(ServerMessage::from);
                for chunk in frames.map(OutputChunk::event).chain(told) {
                    send_chunk(link, chunk);
                }
                return;
            }
        }
        let kept = unreplayed_state(&term);
        let closed = cut_off_zone(&term);
        // Part of `kept`, and pushed after the history it must leave room for.
        let saved_len = term.saved_state_sequences().len();
        // The same program's: its own remove has to find them.
        let bars: Vec<_> = term.named_progress_bars().values().cloned().collect();
        // Pushed once, so one pop of the program's clears them.
        let flags = match keyboard.unwrap_or_else(|| term.keyboard_flags()) {
            0 if keyboard.is_some() && stack.is_empty() => "\x1b[=0u".to_string(),
            flags => pushed_flags(&stack, flags),
        };
        term.reset();
        let cols = term.size().0;
        let kept = kept() + &flags + &state;
        let seeded = default_tab_stops(cols) + &screen + &kept;
        batches.push(term.process_deferred(seeded.as_bytes()));
        term.drain_responses();
        // An older daemon names none. Does nothing on the main screen.
        if let Some((stack, flags)) = hidden.or(own_hidden) {
            term.set_hidden_keyboard_state(&stack, flags);
        }
        let ingested = ingest_graphics_seed(&mut term, &graphics);
        for bar in bars {
            term.set_named_progress_bar(bar);
        }
        term.poll_events();
        link.seeded_on_alt
            .store(term.is_alt_screen_active(), Ordering::Relaxed);
        // Cut and counted under the lock, for a joiner's snapshot.
        link.decoder.lock().reset(&[]);
        let tabs = default_tab_stops(cols);
        let hidden = hidden_keyboard_sequences(&term);
        let budget = screen_frame_budget().saturating_sub(saved_len + hidden.len());
        let restore = trim_history(term.export_screen_restore_sequence(), budget);
        let push = format!("{SCREEN_RESET}{tabs}{hidden}{restore}{kept}");
        {
            // Before the replay, which reads each frame's pane from it.
            let mut map = link.graphics_panes.lock();
            map.retain(|id, _| ingested.contains(id));
            for id in &ingested {
                map.insert(*id, pane_label.clone());
            }
        }
        // The reset drops the viewers' images.
        let images = session.map_or_else(Vec::new, |session| {
            session.graphics_replay(&term, usize::MAX)
        });
        let told = named_changes(&before, &term);
        (images, chunk_for(link, push.as_bytes(), None), told, closed)
    };
    for batch in batches {
        batch.deliver();
    }
    for chunk in closed.into_iter().chain([chunk]).chain(told) {
        send_chunk(link, chunk);
    }
    for image in images.into_iter().rev() {
        send_chunk(link, OutputChunk::event(ServerMessage::from(image)));
    }
}

/// The `zone_closed` of a zone a reset cuts off, which no marker will send.
fn cut_off_zone(term: &Terminal) -> Option<OutputChunk> {
    let zone = term.open_zone()?;
    let closed = TerminalEvent::ZoneClosed {
        zone_id: zone.id,
        zone_type: zone.zone_type,
        abs_row_start: zone.abs_row_start,
        abs_row_end: zone.abs_row_end,
        exit_code: None,
    };
    terminal_event_to_server_message(closed).map(OutputChunk::event)
}

/// The messages for a badge or pointer shape that changed since `before`.
fn named_changes(before: &NamedState, term: &Terminal) -> Vec<OutputChunk> {
    let (_, _, badge, pointer, _) = named_state(term);
    let mut told = Vec::new();
    if badge != before.2 {
        told.push(ServerMessage::badge_changed(badge));
    }
    if pointer != before.3 {
        told.push(ServerMessage::pointer_shape_changed(pointer));
    }
    told.into_iter().map(OutputChunk::event).collect()
}

/// Re-seed the mirror in place after `%pane-respawned`: the daemon gave
/// the pane a fresh terminal, so the held pane's frozen screen is stale
/// and incremental output would paint over it. The seed runs over a
/// short-lived connection (the mirror's own reader cannot absorb a reply
/// block mid-drain), then the same in-place apply a retarget uses resets
/// the mirror and pushes the fresh screen to the viewers. The pane-info
/// row fetched here also re-derives the process state — `running` — so
/// the exited state clears on the same connection, no reconnect.
pub(super) fn reseed_after_respawn(
    link: &Arc<MirrorLink>,
    session_id: &str,
    socket: &std::path::Path,
    timeout: Duration,
    server: &Option<std::sync::Weak<StreamingServer>>,
) {
    if link.closed.load(Ordering::Relaxed) {
        return;
    }
    let pane = link.pane();
    let result = (|| -> io::Result<WorkspaceTarget> {
        let stream = connect_local_stream_bounded(socket, Instant::now() + timeout)?;
        let mut writer = stream.try_clone()?;
        let reader = MuxLines::spawn(stream)?;
        read_pane_target(&mut writer, &reader, link, pane, timeout)
    })();
    match result {
        Ok(target) => apply_workspace_target(link, session_id, server, target),
        Err(err) => {
            // The state still clears: the notification is the evidence.
            publish_process_state(link, &format!("%{pane}"), false, None);
            crate::debug_error!("STREAMING", "respawn re-seed failed: {err}")
        }
    }
}

/// Read what a re-seed of `pane` needs over `writer`/`reader`. The
/// `pane-info` goes first: it declares the pane, so the output behind the
/// replay is sent on this connection.
fn read_pane_target(
    writer: &mut LocalStream,
    reader: &MuxLines,
    link: &MirrorLink,
    pane: u32,
    timeout: Duration,
) -> io::Result<WorkspaceTarget> {
    let info = command(writer, reader, &format!("pane-info -t %{pane} -M"), timeout)?;
    let (window, cols, rows) = info
        .first()
        .and_then(|l| parse_pane_info(l))
        .ok_or_else(|| io::Error::other(format!("bad pane-info reply {info:?}")))?;
    let status_line = info.first().cloned().unwrap_or_default();
    let title = pane_title(writer, reader, pane, timeout)?;
    let seed = seed_reply(writer, reader, pane, &link.history, timeout)?;
    Ok(WorkspaceTarget {
        state: seed.pushed_state(),
        hidden: seed.hidden,
        title,
        session: String::new(),
        pane,
        window,
        cols,
        rows,
        status_line,
        screen: seed.screen,
        graphics: seed.graphics,
        generation: seed.generation,
    })
}

/// A daemon connection that replaces the mirror's lost one.
pub(super) struct Redialed {
    writer: LocalStream,
    pub(super) reader: MuxLines,
    target: WorkspaceTarget,
    /// The viewers' size as this connection last claimed it.
    claimed: Option<(u16, u16)>,
}

/// Why no connection replaced the lost one.
pub(super) enum RedialError {
    /// The daemon did not answer; another attempt may.
    Unreachable(io::Error),
    /// Another daemon serves the socket now.
    Replaced,
    /// The daemon answers, and has no pane to show.
    PaneGone(io::Error),
}

/// One attempt to reach the same daemon again and read the pane to show: the
/// mirrored one, or for a `workspace-active` mirror the active one, since a
/// switch may have gone unheard.
pub(super) fn redial(
    link: &MirrorLink,
    socket: &std::path::Path,
    deadline: Instant,
    timeout: Duration,
) -> Result<Redialed, RedialError> {
    use RedialError::{PaneGone, Replaced, Unreachable};
    let stream = connect_local_stream_bounded(socket, deadline).map_err(Unreachable)?;
    if DaemonId::of(&stream, socket) != link.daemon {
        return Err(Replaced);
    }
    let mut writer = stream.try_clone().map_err(Unreachable)?;
    let reader = MuxLines::spawn(stream).map_err(Unreachable)?;
    reader.pushed.replace(Some(Vec::new()));
    // `Other` is the daemon's `%error`; `NotFound` is no active session.
    let refused = |err: io::Error| match err.kind() {
        io::ErrorKind::Other | io::ErrorKind::NotFound => PaneGone(err),
        _ => Unreachable(err),
    };
    let (session, pane) = if link.follows_active {
        query_active_workspace_pane(&mut writer, &reader, timeout).map_err(refused)?
    } else {
        (String::new(), link.pane())
    };
    let claimed = *link.viewer_size.lock();
    if let Some((cols, rows)) = claimed {
        // Claimed ahead of the replay, which then has the size.
        command(
            &mut writer,
            &reader,
            &format!("pane-info -t %{pane} -M"),
            timeout,
        )
        .map_err(refused)?;
        command(
            &mut writer,
            &reader,
            &format!("refresh-client -t %{pane} -C {cols}x{rows}"),
            timeout,
        )
        .map_err(refused)?;
    }
    let mut target =
        read_pane_target(&mut writer, &reader, link, pane, timeout).map_err(refused)?;
    target.session = session;
    Ok(Redialed {
        writer,
        reader,
        target,
        claimed,
    })
}

/// Put `redialed` in the lost connection's place: the mirror and its viewers
/// are redrawn from the pane, and writes go out on the new connection. `false`
/// when the mirror was closed meanwhile.
pub(super) fn adopt_redialed(
    link: &Arc<MirrorLink>,
    session_id: &str,
    server: &Option<std::sync::Weak<StreamingServer>>,
    redialed: Redialed,
) -> (MuxLines, bool) {
    let Redialed {
        writer,
        reader,
        target,
        claimed,
    } = redialed;
    link.decoder.lock().reset(&[]);
    *link.cwd_polls.lock() = CwdPolls::default();
    apply_workspace_target(link, session_id, server, target);
    {
        let mut slot = link.writer.lock();
        let writer = slot.insert(writer);
        link.commands.reset();
        // A resize asked for meanwhile found no connection to go out on.
        let size = *link.viewer_size.lock();
        if let Some((cols, rows)) = size.filter(|_| size != claimed) {
            let pane = link.pane();
            // A failed write shows at the next poll.
            if writeln!(writer, "refresh-client -t %{pane} -C {cols}x{rows}").is_ok() {
                link.commands.claimed();
            }
        }
    }
    // Teardown marks the link closed and then wakes the writer it finds: one
    // that ran before this writer was in place is seen here.
    (reader, !link.closed.load(Ordering::SeqCst))
}

#[cfg(test)]
mod retarget_tests {
    use super::super::stream::tests::buffering_link;
    use super::*;
    use crate::color::Color;
    use crate::streaming::session::OutputCut;
    use tokio::sync::broadcast::Receiver;

    struct Viewer {
        screen: Terminal,
        rx: Receiver<ServerMessage>,
        cut: OutputCut,
    }

    impl Viewer {
        fn join(session: &StreamSessionState) -> Self {
            let (connect, rx, cut) = session.join_output("viewer", false, false);
            let ServerMessage::Connected {
                cols,
                rows,
                initial_screen,
                ..
            } = connect
            else {
                panic!("connect message");
            };
            let mut screen = Terminal::new(cols.into(), rows.into());
            screen.process(initial_screen.unwrap_or_default().as_bytes());
            Self { screen, rx, cut }
        }

        /// Apply messages until the retargeted screen has arrived.
        async fn catch_up(&mut self) {
            loop {
                let msg = tokio::time::timeout(std::time::Duration::from_secs(90), self.rx.recv())
                    .await
                    .expect("the restore arrives")
                    .expect("broadcast open");
                match self.cut.apply(msg) {
                    Some(ServerMessage::Resize { cols, rows }) => {
                        self.screen.resize(cols.into(), rows.into());
                    }
                    Some(ServerMessage::Output { data, .. }) => {
                        self.screen.process(data.as_bytes());
                        if data.contains("retargeted") {
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// The drain's shape for a mirror: apply under the lock, then forward.
    fn printed(link: &MirrorLink, text: &str) {
        link.terminal.write().process(text.as_bytes());
        super::super::stream::forward(link, text.as_bytes(), None);
    }

    fn resized(link: &MirrorLink, cols: u16, rows: u16) {
        {
            let mut term = link.terminal.write();
            link.output_applied
                .fetch_add(RESIZE_UNIT, Ordering::Release);
            term.resize(cols.into(), rows.into());
        }
        send_chunk(link, OutputChunk::resize(cols, rows));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mirror_viewer_completes_a_split_sequence() {
        crate::streaming::server::refresh_tests::split_everywhere(|| {
            let link = buffering_link();
            let server = Arc::new(StreamingServer::new(
                Arc::clone(&link.terminal),
                "127.0.0.1:0".to_string(),
            ));
            let session = server.get_session("default").expect("session");
            *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
            *link.sink.lock() = Sink::Live(session.get_output_sender());
            let terminal = Arc::clone(&link.terminal);
            let print = move |text: &str| printed(&link, text);
            (session, terminal, Box::new(print))
        })
        .await;
    }

    /// A mirror's refresh cuts output and resizes still unsent, and those
    /// already waiting in the viewer's receiver.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mirror_refresh_draws_nothing_twice() {
        use crate::streaming::server::refresh_tests::Viewer;
        for broadcast_first in [false, true] {
            let link = buffering_link();
            let server = Arc::new(StreamingServer::new(
                Arc::clone(&link.terminal),
                "127.0.0.1:0".to_string(),
            ));
            let session = server.get_session("default").expect("session");
            *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
            *link.sink.lock() = Sink::Live(session.get_output_sender());
            let mut viewer = Viewer::join(&session);
            let broadcast = || {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await });
            };
            if broadcast_first {
                broadcast();
            }
            let producer = Arc::clone(&link);
            tokio::task::spawn_blocking(move || {
                for n in 0..40 {
                    printed(&producer, &format!("line {n}\r\n"));
                }
                resized(&producer, 100, 30);
                printed(&producer, "after\r\n");
            })
            .await
            .expect("producer");
            if broadcast_first {
                while viewer.rx.len() < 3 {
                    tokio::task::yield_now().await;
                }
            }
            viewer.refresh(&session);
            if !broadcast_first {
                broadcast();
            }
            let producer = Arc::clone(&link);
            tokio::task::spawn_blocking(move || printed(&producer, "END\r\n"))
                .await
                .expect("producer");
            viewer.catch_up(&session).await;
            viewer.assert_matches(&link.terminal);
        }
    }

    /// A retarget's resize stays behind a layout resize still queued, for a
    /// viewer already there and for one joining between the two.
    #[test]
    fn a_retarget_resize_does_not_overtake_a_queued_layout_resize() {
        let link = buffering_link();
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&link.terminal),
            "127.0.0.1:0".to_string(),
        ));
        let session = server.get_session("default").expect("session");
        *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
        *link.session.write() = Some(Arc::downgrade(&session));
        *link.sink.lock() = Sink::Live(session.get_output_sender());
        let mut early = Viewer::join(&session);

        // A layout resize, queued as the drain queues it.
        {
            let mut term = link.terminal.write();
            link.output_applied
                .fetch_add(RESIZE_UNIT, Ordering::Release);
            term.resize(100, 30);
        }
        send_chunk(&link, OutputChunk::resize(100, 30));
        let mut between = Viewer::join(&session);

        apply_workspace_target(
            &link,
            "default",
            &Some(Arc::downgrade(&server)),
            WorkspaceTarget {
                session: String::new(),
                pane: 2,
                window: "@1".to_string(),
                cols: 60,
                rows: 20,
                status_line: String::new(),
                screen: "retargeted".to_string(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            },
        );

        // Joining after the retarget, with all of it still queued.
        let mut late = Viewer::join(&session);
        forward(&link, b"END", None);

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let broadcaster = {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await })
            };
            let mut sizes = Vec::new();
            for (name, viewer) in [("early", &mut early), ("between", &mut between)] {
                viewer.catch_up().await;
                sizes.push((name, viewer.screen.size()));
                assert!(viewer.screen.content().contains("retargeted"), "{name}");
            }
            assert_eq!(sizes, [("early", (60, 20)), ("between", (60, 20))]);
            // Its snapshot holds everything queued but the sentinel.
            let next = loop {
                let msg = tokio::time::timeout(std::time::Duration::from_secs(90), late.rx.recv())
                    .await
                    .expect("the sentinel arrives")
                    .expect("broadcast open");
                match late.cut.apply(msg) {
                    Some(ServerMessage::Resize { cols, rows }) => break format!("{cols}x{rows}"),
                    Some(ServerMessage::Output { data, .. }) => break data,
                    _ => {}
                }
            };
            assert_eq!(next, "END");
            session.shutdown("done".into());
            broadcaster.await.expect("broadcaster");
        });
    }

    /// Tab stops one pane set do not follow the viewers to the next.
    #[test]
    fn a_retarget_drops_the_old_panes_tab_stops() {
        let link = buffering_link();
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&link.terminal),
            "127.0.0.1:0".to_string(),
        ));
        let session = server.get_session("default").expect("session");
        *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
        *link.session.write() = Some(Arc::downgrade(&session));
        *link.sink.lock() = Sink::Live(session.get_output_sender());
        link.terminal.write().process(b"\x1b[3g\x1b[5G\x1bH\r");
        let mut viewer = Viewer::join(&session);

        apply_workspace_target(
            &link,
            "default",
            &Some(Arc::downgrade(&server)),
            WorkspaceTarget {
                session: String::new(),
                pane: 2,
                window: "@1".to_string(),
                cols: 100,
                rows: 24,
                status_line: String::new(),
                screen: "retargeted".to_string(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            },
        );

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let broadcaster = {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await })
            };
            viewer.catch_up().await;
            session.shutdown("done".into());
            broadcaster.await.expect("broadcaster");
        });
        // Default stops, up to the new width.
        let pane = Terminal::new(100, 24).get_tab_stops();
        assert_eq!(link.terminal.read().get_tab_stops(), pane, "mirror");
        assert_eq!(viewer.screen.get_tab_stops(), pane, "viewer");
        viewer.screen.process(b"\r\t");
        assert_eq!(viewer.screen.cursor().col, 8);
    }

    #[test]
    fn a_reseed_takes_the_new_panes_title() {
        let link = buffering_link();
        link.terminal.write().set_title("old".to_string());

        apply_workspace_target(
            &link,
            "s",
            &None,
            WorkspaceTarget {
                session: String::new(),
                pane: 2,
                window: "@0".to_string(),
                cols: 80,
                rows: 24,
                status_line: String::new(),
                screen: String::new(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: "next".to_string(),
            },
        );
        assert_eq!(link.terminal.read().title(), "next");
    }

    /// A retarget and a respawn apply the same way: viewers are told a
    /// pointer shape that changed, and nothing when it did not.
    #[test]
    fn a_reseed_announces_a_changed_pointer_shape() {
        for (next_pane, state, announced) in [
            (2, "", Some(None)),
            (1, "", Some(None)),
            (2, "\x1b]22;text\x07", Some(Some("text".to_string()))),
            (2, "\x1b]22;wait\x07", None),
        ] {
            let link = buffering_link();
            link.terminal.write().process(b"\x1b]22;wait\x07");
            apply_workspace_target(
                &link,
                "s",
                &None,
                WorkspaceTarget {
                    session: String::new(),
                    pane: next_pane,
                    window: "@0".to_string(),
                    cols: 80,
                    rows: 24,
                    status_line: String::new(),
                    screen: String::new(),
                    graphics: Vec::new(),
                    state: state.to_string(),
                    hidden: None,
                    generation: None,
                    title: String::new(),
                },
            );
            let Sink::Buffering(chunks) = &*link.sink.lock() else {
                panic!("buffering sink");
            };
            let shapes: Vec<_> = chunks
                .iter()
                .filter_map(|chunk| match chunk.event.as_deref() {
                    Some(ServerMessage::PointerShapeChanged { shape }) => Some(shape.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                shapes,
                Vec::from_iter(announced),
                "pane {next_pane} {state:?}"
            );
        }
    }

    /// A respawn re-seed whose row has the new directory, with a reply from
    /// before it still queued: the handshake keeps the new one.
    #[test]
    fn a_reply_queued_behind_a_reseed_does_not_restore_the_old_directory() {
        let link = buffering_link();
        let session = Arc::new(StreamSessionState::new(
            "s".to_string(),
            Arc::clone(&link.terminal),
            None,
            true,
        ));
        *link.session.write() = Some(Arc::downgrade(&session));
        link.cwd_polls.lock().sent(1);

        apply_workspace_target(
            &link,
            "s",
            &None,
            WorkspaceTarget {
                session: String::new(),
                pane: 1,
                window: "@0".to_string(),
                cols: 80,
                rows: 24,
                status_line: "%1 @0 80x24 cwd=L25ldw==".to_string(),
                screen: String::new(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            },
        );
        assert!(apply_polled_row(&link, "%1 @0 80x24 cwd=L29sZA==", "%1 ")
            .cwd
            .is_none());

        let ServerMessage::Connected { cwd, .. } = session.join_output("v", false, false).0 else {
            panic!("connect message");
        };
        assert_eq!(cwd.as_deref(), Some("/new"));
        // A `cd` only the next poll can see.
        link.cwd_polls.lock().sent(1);
        let update = apply_polled_row(&link, "%1 @0 80x24 cwd=L21vdmVk", "%1 ").cwd;
        assert_eq!(update.map(|u| u.new).as_deref(), Some("/moved"));
    }

    /// A reply read while the link is on another pane still settles its
    /// query, so a switch back does not discard a later fresh reply.
    #[test]
    fn a_reply_read_after_the_link_moved_on_is_still_counted() {
        let link = buffering_link();
        link.cwd_polls.lock().sent(1);
        assert!(apply_polled_row(&link, "%1 @0 80x24 cwd=L29sZA==", "%2 ")
            .cwd
            .is_none());
        assert_eq!(link.cwd_polls.lock().unanswered(1), 0);
    }

    /// The link goes from pane 1 to 2 and back while a reply from the first
    /// visit is unread. That reply must not replace the directory the return
    /// read, and the next one must.
    #[test]
    fn a_reply_from_an_earlier_visit_does_not_restore_the_old_directory() {
        let link = buffering_link();
        let visit = |pane: u32, cwd: &str| {
            let target = WorkspaceTarget {
                session: String::new(),
                pane,
                window: "@0".to_string(),
                cols: 80,
                rows: 24,
                status_line: format!("%{pane} @0 80x24 cwd={cwd}"),
                screen: String::new(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            };
            apply_workspace_target(&link, "s", &None, target);
        };
        link.cwd_polls.lock().sent(1);
        visit(2, "L290aGVy");
        link.cwd_polls.lock().sent(2);
        visit(1, "L25ldw==");
        link.cwd_polls.lock().sent(1);

        assert!(apply_polled_row(&link, "%1 @0 80x24 cwd=L29sZA==", "%1 ")
            .cwd
            .is_none());
        assert!(apply_polled_row(&link, "%2 @0 80x24 cwd=L290aGVy", "%1 ")
            .cwd
            .is_none());
        let update = apply_polled_row(&link, "%1 @0 80x24 cwd=L21vdmVk", "%1 ").cwd;
        assert_eq!(update.map(|u| u.new).as_deref(), Some("/moved"));
    }

    /// A query must be counted before its line is written, or the drain can
    /// answer it first. Holding the counter therefore has to hold back the
    /// line, for both writers. Unix only: Windows named pipes take no receive
    /// timeout.
    #[cfg(unix)]
    #[test]
    fn a_status_query_is_counted_before_it_is_written() {
        use interprocess::local_socket::traits::Stream as _;
        use std::io::Read;
        use std::time::Duration;

        let dir = tempfile::Builder::new()
            .prefix("par-count-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let writer = crate::mux::connect_local_stream(&socket).expect("connect");
        let (mut daemon, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
        let link = buffering_link();
        *link.writer.lock() = Some(writer);

        let queries: [fn(&MirrorLink); 2] = [
            |link| query_viewer_status(link).expect("query"),
            MirrorLink::wake_drain,
        ];
        for query in queries {
            let counter = link.cwd_polls.lock();
            let thread_link = std::sync::Arc::clone(&link);
            let thread = std::thread::spawn(move || query(&thread_link));
            let mut bytes = [0u8; 64];
            daemon
                .set_recv_timeout(Some(Duration::from_millis(200)))
                .expect("timeout");
            assert!(daemon.read(&mut bytes).is_err(), "written before counted");
            drop(counter);
            thread.join().expect("query thread");
            daemon
                .set_recv_timeout(Some(Duration::from_secs(30)))
                .expect("timeout");
            assert!(daemon.read(&mut bytes).expect("query line") > 0);
        }
        assert_eq!(link.cwd_polls.lock().unanswered(link.pane()), 2);
    }

    /// The old pane's badge and colors stay behind; a viewer's theme returns.
    #[test]
    fn a_retarget_drops_the_old_panes_badge_and_colours() {
        let link = buffering_link();
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&link.terminal),
            "127.0.0.1:0".to_string(),
        ));
        let session = server.get_session("default").expect("session");
        *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
        *link.session.write() = Some(Arc::downgrade(&session));
        *link.sink.lock() = Sink::Live(session.get_output_sender());
        let pane: &[u8] = b"\x1b]1337;SetBadgeFormat=cGFuZQ==\x07\
            \x1b]10;#010203\x07\x1b]11;#040506\x07\x1b]12;#070809\x07\x1b]4;1;#0a0b0c\x07";
        link.terminal.write().process(pane);
        let mut viewer = Viewer::join(&session);
        viewer
            .screen
            .process(b"\x1b]1337;SetBadgeFormat=cGFuZQ==\x07");
        // A viewer with a theme of its own.
        let mut themed = Viewer::join(&session);
        themed.screen.set_default_fg(Color::Rgb(9, 8, 7));
        themed.screen.set_default_bg(Color::Rgb(6, 5, 4));
        themed.screen.set_cursor_color(Color::Rgb(3, 2, 1));
        // Both saw the old pane's colors.
        viewer.screen.process(pane);
        themed.screen.process(pane);
        let mut messages = Viewer::join(&session);

        apply_workspace_target(
            &link,
            "default",
            &Some(Arc::downgrade(&server)),
            WorkspaceTarget {
                session: String::new(),
                pane: 2,
                window: "@1".to_string(),
                cols: 80,
                rows: 24,
                status_line: "%2 @1 80x24 cell=8x16".to_string(),
                screen: "retargeted".to_string(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            },
        );

        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        runtime.block_on(async {
            let broadcaster = {
                let session = Arc::clone(&session);
                tokio::spawn(async move { session.output_broadcaster_loop().await })
            };
            viewer.catch_up().await;
            themed.catch_up().await;
            session.shutdown("done".into());
            broadcaster.await.expect("broadcaster");
        });
        let mut told = false;
        let mut pushed = String::new();
        while let Ok(msg) = messages.rx.try_recv() {
            told |= matches!(msg, ServerMessage::BadgeChanged { badge: None });
            if let ServerMessage::Output { data, .. } = msg {
                pushed += &data;
            }
        }
        // Not every viewer drops its palette on a reset (xterm.js keeps it).
        assert!(pushed.contains("\x1b]104\x07"), "{pushed:?}");
        assert!(told, "a message viewer is told the badge is gone");

        let colors = |term: &Terminal| (term.default_fg(), term.default_bg(), term.cursor_color());
        // A new terminal's, so reset cells and the pen stay default (R3-034).
        let plain = colors(&Terminal::new(80, 24));
        let mirror = link.terminal.read();
        assert_eq!(mirror.badge_format(), None, "mirror badge");
        assert_eq!(mirror.cell_dimensions(), (8, 16), "the new pane's cell");
        assert_eq!(colors(&mirror), plain, "mirror");
        assert_eq!(colors(&viewer.screen), plain, "viewer");
        let red = Terminal::new(80, 24).get_ansi_color(1);
        assert_eq!(mirror.get_ansi_color(1), red, "mirror palette");
        assert_eq!(viewer.screen.get_ansi_color(1), red, "viewer palette");
        assert_eq!(viewer.screen.badge_format(), None, "viewer badge");
        let restore = mirror.export_screen_restore_sequence();
        assert!(!restore.contains("38;2;"), "{restore:?}");
        assert!(!restore.contains("48;2;"), "{restore:?}");
        assert_eq!(themed.screen.default_fg(), Color::Rgb(9, 8, 7));
        assert_eq!(themed.screen.default_bg(), Color::Rgb(6, 5, 4));
        assert_eq!(themed.screen.cursor_color(), Color::Rgb(3, 2, 1));
    }

    /// r5-mirror-04: the reset of a resize seed keeps the saved titles and
    /// palettes, so the program's pops find them on the mirror and a viewer.
    #[test]
    fn a_resize_seed_keeps_the_saved_titles_and_palettes() {
        let state: &[u8] = b"\x1b]2;outer\x07\x1b[22t\x1b]11;#010101\x07\x1b[#P\
            \x1b]2;inner\x07\x1b[22t\x1b]11;#020202\x07\x1b[#P\
            \x1b]2;now\x07\x1b]11;#030303\x07";
        let link = buffering_link();
        link.terminal.write().process(state);
        let mut viewer = Terminal::new(80, 24);
        viewer.process(state);

        apply_resize_seed(&link, &["\x1b[Hseed".to_string()], "%end 0 1 1 gen=2");

        let push = match &*link.sink.lock() {
            Sink::Buffering(chunks) => chunks.last().expect("push").data.clone(),
            _ => panic!("buffering sink"),
        };
        viewer.process(push.as_bytes());
        let mut mirror = link.terminal.write();
        for (term, who) in [(&mut *mirror, "mirror"), (&mut viewer, "viewer")] {
            assert_eq!(term.title(), "now", "{who}");
            assert_eq!(term.default_bg(), Color::Rgb(3, 3, 3), "{who}");
            for (title, shade) in [("inner", 2), ("outer", 1)] {
                term.process(b"\x1b[23t\x1b[#Q");
                assert_eq!(term.title(), title, "{who}");
                assert_eq!(term.default_bg(), Color::Rgb(shade, shade, shade), "{who}");
            }
        }
    }

    #[test]
    fn a_resize_seed_without_saved_state_pushes_no_title_or_stack() {
        let link = buffering_link();
        apply_resize_seed(&link, &["\x1b[Hseed".to_string()], "%end 0 1 1 gen=2");
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        let push = &chunks.last().expect("push").data;
        for absent in ["\x1b]2;", "\x1b[22t", "\x1b[#P"] {
            assert!(!push.contains(absent), "{push:?}");
        }
    }

    const ALT: &str = "\x1b[H\x1b[?1049h\x1b[2J\x1b[Halt";

    /// The main screen's keyboard state after `term` leaves the alternate one.
    fn left_alt(term: &mut Terminal) -> (Vec<u16>, u16) {
        term.process(b"\x1b[?1049l");
        (term.keyboard_stack().to_vec(), term.keyboard_flags())
    }

    fn pushed_screen(link: &MirrorLink) -> String {
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        chunks
            .iter()
            .rfind(|chunk| chunk.data.starts_with(SCREEN_RESET))
            .expect("a push")
            .data
            .clone()
    }

    /// r5-new-code-01: a mirror seeded on the alternate screen, and its
    /// viewers, have the main screen's keyboard state the seed names.
    #[test]
    fn a_seed_on_the_alternate_screen_has_the_main_screens_keyboard_state() {
        for retarget in [false, true] {
            let link = buffering_link();
            if retarget {
                let mut target = blank_target("");
                target.screen = ALT.to_string();
                target.hidden = Seed::parse(&[], "%end 0 1 1 kbdmain=3,1,8").hidden;
                apply_workspace_target(&link, "s", &None, target);
            } else {
                apply_resize_seed(&link, &[ALT.to_string()], "%end 0 1 1 gen=2 kbdmain=3,1,8");
            }
            let mut viewer = Terminal::new(80, 24);
            viewer.process(pushed_screen(&link).as_bytes());
            assert!(viewer.is_alt_screen_active());
            for term in [&mut *link.terminal.write(), &mut viewer] {
                assert_eq!(left_alt(term), (vec![3, 1], 8), "retarget={retarget}");
            }
        }
    }

    #[test]
    fn a_resize_seed_without_the_token_keeps_the_mirrors_main_screen_state() {
        let link = buffering_link();
        link.terminal.write().process(b"\x1b[>5u\x1b[?1049h");

        apply_resize_seed(&link, &[ALT.to_string()], "%end 0 1 1 gen=2");

        let mut viewer = Terminal::new(80, 24);
        viewer.process(pushed_screen(&link).as_bytes());
        for term in [&mut *link.terminal.write(), &mut viewer] {
            assert_eq!(left_alt(term), (vec![0], 5));
        }
    }

    #[test]
    fn a_malformed_main_screen_keyboard_token_counts_as_missing() {
        let read = |token: &str| Seed::parse(&[], &format!("%end 0 1 1 {token}")).hidden;
        assert_eq!(read("kbdmain=5"), Some((vec![], 5)));
        assert_eq!(read("kbdmain=0,5"), Some((vec![0], 5)));
        let over = format!("kbdmain={}9", "1,".repeat(17));
        for bad in ["kbdmain=", "kbdmain=1,", "kbdmain=65536", over.as_str()] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    /// One closing line gives the mirror and a `par_mux::MuxClient` the same
    /// keyboard flag stack.
    #[test]
    fn the_mirror_and_a_mux_client_read_the_same_keyboard_stack() {
        use std::io::{BufRead as _, Write as _};
        let sixteen = vec!["1"; 16].join(",");
        let cases: Vec<(String, Vec<u16>)> = vec![
            ("kbdstack=3,1,8 kbd=5".into(), vec![3, 1, 8]),
            (format!("kbdstack={sixteen}"), vec![1; 16]),
            ("kbd=5".into(), vec![]),
            ("kbdstack=".into(), vec![]),
            ("kbdstack=x".into(), vec![]),
            ("kbdstack=1,,2".into(), vec![]),
            (format!("kbdstack={sixteen},1"), vec![]),
            (format!("kbdstack={sixteen},1,x"), vec![]),
            ("kbdstack=65536".into(), vec![]),
            ("kbdstack=+1".into(), vec![]),
            ("kbdstack=1,+2".into(), vec![]),
        ];
        let dir = tempfile::Builder::new()
            .prefix("par-kbd-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let closings: Vec<String> = cases
            .iter()
            .enumerate()
            .map(|(n, (flags, _))| format!("%end 1 {n} 1 {flags}"))
            .collect();
        let served = closings.clone();
        let server = std::thread::spawn(move || {
            let (stream, _) = crate::mux::ipc::accept_connection(&listener).expect("accept");
            let mut writer = stream.try_clone().expect("clone");
            let mut lines = std::io::BufReader::new(stream).lines();
            for (n, closing) in served.iter().enumerate() {
                lines.next().unwrap().unwrap();
                write!(writer, "%begin 1 {n} 1\nscreen\n{closing}\n").unwrap();
            }
            // Held open until the client hangs up.
            let _ = lines.next();
        });
        let mut client = crate::mux::MuxClient::connect(&socket).expect("connect");
        for ((_, want), closing) in cases.iter().zip(&closings) {
            let reply = client.send_checked("refresh-client -t %1").expect("reply");
            assert_eq!(&reply.keyboard_stack, want, "client: {closing}");
            assert_eq!(&Seed::parse(&[], closing).stack, want, "mirror: {closing}");
        }
        drop(client);
        server.join().expect("server thread");
    }

    /// The messages queued on `link`, each as its `Debug` text, and `reset`
    /// for the chunk that resets the viewers' screens.
    fn queued(link: &MirrorLink) -> Vec<String> {
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        chunks
            .iter()
            .filter_map(|chunk| match &chunk.event {
                Some(event) => Some(format!("{event:?}")),
                None => chunk.data.starts_with(SCREEN_RESET).then(|| "reset".into()),
            })
            .collect()
    }

    fn at(queued: &[String], what: &str) -> usize {
        queued
            .iter()
            .position(|m| m.starts_with(what))
            .unwrap_or_else(|| panic!("no {what}: {queued:?}"))
    }

    const BAR_AND_ZONE: &[u8] =
        b"\x1b]934;set;build;percent=40\x1b\\\x1b]133;A\x07$ \x1b]133;C\x07\r\nworking\r\n";

    /// r5-mirror-02: a resize seed keeps the program's bars, so that its own
    /// remove is told, and closes the zone its reset cuts off.
    #[test]
    fn a_resize_seed_keeps_the_bars_and_closes_the_open_zone() {
        let link = buffering_link();
        link.terminal.write().process(BAR_AND_ZONE);
        link.terminal.write().poll_events();

        apply_resize_seed(&link, &["\x1b[Hseed".to_string()], "%end 0 1 1 gen=2");

        let queued = queued(&link);
        assert!(
            at(&queued, "ZoneClosed") < at(&queued, "reset"),
            "{queued:?}"
        );
        assert!(
            !queued.iter().any(|m| m.starts_with("ProgressBarChanged")),
            "{queued:?}"
        );
        let mut term = link.terminal.write();
        term.process(b"\x1b]934;remove;build\x1b\\");
        let events = format!("{:?}", term.poll_events());
        assert!(events.contains("Remove"), "{events}");
    }

    /// r5-mirror-02: a switch, respawn or reconnect shows another program, or
    /// one whose news was missed: the bars go and the open zone closes.
    #[test]
    fn a_retarget_removes_the_bars_and_closes_the_open_zone() {
        for session in ["", "$0"] {
            let link = buffering_link();
            link.terminal.write().process(BAR_AND_ZONE);
            link.terminal.write().poll_events();

            apply_workspace_target(&link, "s", &None, blank_target(session));

            let queued = queued(&link);
            let reset = at(&queued, "reset");
            assert!(at(&queued, "ZoneClosed") < reset, "{queued:?}");
            assert!(at(&queued, "ProgressBarChanged") < reset, "{queued:?}");
            assert!(queued[at(&queued, "ProgressBarChanged")].contains("remove_all"));
            assert!(link.terminal.read().named_progress_bars().is_empty());
        }
    }

    #[test]
    fn a_reseed_of_a_pane_without_bars_or_zones_tells_of_none() {
        for retarget in [false, true] {
            let link = buffering_link();
            // A zone already closed is not closed again.
            link.terminal
                .write()
                .process(b"\x1b]133;A\x07$ \x1b]133;C\x07\r\n\x1b]133;D;0\x07");
            link.terminal.write().poll_events();
            if retarget {
                apply_workspace_target(&link, "s", &None, blank_target(""));
            } else {
                apply_resize_seed(&link, &["\x1b[Hseed".to_string()], "%end 0 1 1 gen=2");
            }
            let queued = queued(&link);
            assert!(queued.iter().any(|m| m == "reset"), "{queued:?}");
            assert!(
                !queued
                    .iter()
                    .any(|m| m.starts_with("ProgressBarChanged") || m.starts_with("ZoneClosed")),
                "{queued:?}"
            );
        }
    }

    fn blank_target(session: &str) -> WorkspaceTarget {
        WorkspaceTarget {
            session: session.to_string(),
            pane: 2,
            window: "@0".to_string(),
            cols: 80,
            rows: 24,
            status_line: String::new(),
            screen: String::new(),
            graphics: Vec::new(),
            state: String::new(),
            hidden: None,
            generation: None,
            title: String::new(),
        }
    }

    /// A reset drops these and the replay names none of them, so the re-seed
    /// sets them again on the mirror and its viewers.
    #[test]
    fn a_resize_seed_keeps_what_the_replay_does_not_name() {
        let link = buffering_link();
        let state: &[u8] = b"\x1b]2;mine\x07\x1b]22;pointer\x07\x1b[=1u\x1b[>4;2m\
            \x1b]4;1;#010203\x07\x1b]10;#040506\x07\x1b]11;#070809\x07\x1b]12;#0a0b0c\x07";
        link.terminal.write().process(state);
        let mut viewer = Terminal::new(80, 24);
        viewer.process(state);
        apply_resize_seed(&link, &["\x1b[Hseed".to_string()], "%end 0 1 1 gen=2");
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        let push = &chunks.last().expect("push").data;
        assert!(push.starts_with(SCREEN_RESET));
        viewer.process(push.as_bytes());
        for (term, who) in [(&*link.terminal.read(), "mirror"), (&viewer, "viewer")] {
            assert_eq!(term.title(), "mine", "{who}");
            assert_eq!(term.pointer_shape(), Some("pointer"), "{who}");
            assert_eq!(term.keyboard_flags(), 1, "{who}");
            assert_eq!(term.modify_other_keys_mode(), 2, "{who}");
            assert_eq!(term.get_ansi_color(1), Some(Color::Rgb(1, 2, 3)), "{who}");
            assert_eq!(term.default_fg(), Color::Rgb(4, 5, 6), "{who}");
            assert_eq!(term.default_bg(), Color::Rgb(7, 8, 9), "{who}");
            assert_eq!(term.cursor_color(), Color::Rgb(10, 11, 12), "{who}");
        }
    }

    /// r3-mirror-01: a viewer left inside a Kitty image command by the old
    /// pane still reads the push that replaces its screen.
    #[test]
    fn a_push_that_replaces_the_screen_ends_an_open_image_command() {
        let pushed = |apply: fn(&Arc<MirrorLink>)| {
            let link = buffering_link();
            apply(&link);
            let Sink::Buffering(chunks) = &*link.sink.lock() else {
                panic!("buffering sink");
            };
            chunks.iter().map(|c| c.data.clone()).collect::<String>()
        };
        let retarget = pushed(|link| {
            apply_workspace_target(
                link,
                "s",
                &None,
                WorkspaceTarget {
                    session: String::new(),
                    pane: 2,
                    window: "@0".to_string(),
                    cols: 80,
                    rows: 24,
                    status_line: String::new(),
                    screen: "seeded".to_string(),
                    graphics: Vec::new(),
                    state: String::new(),
                    hidden: None,
                    generation: None,
                    title: String::new(),
                },
            )
        });
        let resize = pushed(|link| {
            apply_resize_seed(link, &["\x1b[Hseeded".to_string()], "%end 0 1 1 gen=2")
        });
        for (push, who) in [(retarget, "retarget"), (resize, "resize")] {
            let mut viewer = Terminal::new(80, 24);
            viewer.process(b"old\x1b_Ga=T,f=32,s=9,v=9;AAAA");
            viewer.process(push.as_bytes());
            assert_eq!(viewer.content().trim_end(), "seeded", "{who}");
        }
    }

    /// r3-mirror-06: replayed keyboard flags are pushed, so the program's own
    /// pop (`CSI < u`) clears them on the mirror and its viewers.
    #[test]
    fn replayed_keyboard_flags_leave_with_the_programs_pop() {
        let retargeted = |link: &Arc<MirrorLink>| {
            apply_workspace_target(
                link,
                "s",
                &None,
                WorkspaceTarget {
                    session: String::new(),
                    pane: 2,
                    window: "@0".to_string(),
                    cols: 80,
                    rows: 24,
                    status_line: String::new(),
                    screen: "seeded".to_string(),
                    graphics: Vec::new(),
                    state: Seed::parse(&[], "%end 0 1 1 gen=2 kbd=5").pushed_state(),
                    hidden: None,
                    generation: None,
                    title: String::new(),
                },
            )
        };
        let resized = |link: &Arc<MirrorLink>| {
            apply_resize_seed(
                link,
                &["\x1b[Hseeded".to_string()],
                "%end 0 1 1 gen=2 kbd=5",
            )
        };
        let kept = |link: &Arc<MirrorLink>| {
            link.terminal.write().process(b"\x1b[=5u");
            apply_resize_seed(link, &["\x1b[Hseeded".to_string()], "%end 0 1 1 gen=2")
        };
        for (apply, who) in [
            (&retargeted as &dyn Fn(&Arc<MirrorLink>), "retarget"),
            (&resized, "resize"),
            (&kept, "kept"),
        ] {
            let link = buffering_link();
            apply(&link);
            let (mut viewer, _) = viewer_after(&link, b"");
            let mut mirror = link.terminal.write();
            for (term, side) in [(&mut *mirror, "mirror"), (&mut viewer, "viewer")] {
                assert_eq!(term.keyboard_flags(), 5, "{who} {side}");
                term.process(b"\x1b[<u");
                assert_eq!(term.keyboard_flags(), 0, "{who} {side} after the pop");
            }
        }
    }

    /// r4-mirror-07: a program can push between the two replays, so flags a
    /// mirror without any takes from the second one are pushed too.
    #[test]
    fn flags_named_by_a_second_replay_leave_with_the_programs_pop() {
        let link = buffering_link();
        let reply = same_screen_reply(&link, &[]);
        apply_resize_seed(&link, &reply, "%end 0 1 1 gen=2 kbd=5");
        let (mut viewer, _) = viewer_after(&link, b"");
        let mut mirror = link.terminal.write();
        for (term, who) in [(&mut *mirror, "mirror"), (&mut viewer, "viewer")] {
            assert_eq!(term.keyboard_flags(), 5, "{who}");
            term.process(b"\x1b[<u");
            assert_eq!(term.keyboard_flags(), 0, "{who} after the pop");
        }
    }

    /// r4-mirror-05: a nested program's pop returns to the shell's flags on
    /// the mirror and its viewers, whichever seed gave them.
    #[test]
    fn a_seeded_keyboard_stack_pops_to_the_outer_programs_flags() {
        const CLOSING: &str = "%end 0 1 1 gen=2 kbdstack=1 kbd=5";
        let retargeted = |link: &Arc<MirrorLink>| {
            apply_workspace_target(
                link,
                "s",
                &None,
                WorkspaceTarget {
                    session: String::new(),
                    pane: 2,
                    window: "@0".to_string(),
                    cols: 80,
                    rows: 24,
                    status_line: String::new(),
                    screen: "seeded".to_string(),
                    graphics: Vec::new(),
                    state: Seed::parse(&[], CLOSING).pushed_state(),
                    hidden: None,
                    generation: None,
                    title: String::new(),
                },
            )
        };
        let redrawn_screen = |link: &Arc<MirrorLink>| {
            apply_resize_seed(link, &["\x1b[Hseeded".to_string()], CLOSING)
        };
        let same = |link: &Arc<MirrorLink>| {
            let reply = same_screen_reply(link, &[]);
            apply_resize_seed(link, &reply, CLOSING)
        };
        for (apply, who) in [
            (&retargeted as &dyn Fn(&Arc<MirrorLink>), "retarget"),
            (&redrawn_screen, "resize"),
            (&same, "same screen"),
        ] {
            let link = buffering_link();
            apply(&link);
            let (mut viewer, _) = viewer_after(&link, b"");
            let mut mirror = link.terminal.write();
            for (term, side) in [(&mut *mirror, "mirror"), (&mut viewer, "viewer")] {
                assert_eq!(term.keyboard_flags(), 5, "{who} {side}");
                term.process(b"\x1b[<u");
                assert_eq!(term.keyboard_flags(), 1, "{who} {side} after the pop");
            }
        }
    }

    /// r3-mirror-04: a seeded Kitty image is deleted and shown again by id
    /// as it is in the pane.
    #[test]
    fn a_seeded_kitty_image_answers_its_id() {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode([9u8; 10 * 40 * 4]);
        // Pixels of the frames are those of `data`.
        let lines = [
            "\x1b[H".to_string(),
            GRAPHICS_SEED_BEGIN.to_string(),
            format!("%gfx 3 0 0 10 40 {data}"),
            "%gfxkitty 3 5 - -2".to_string(),
            format!("%gfximage 5 10 40 {data}"),
            format!("%gfximage 6 10 40 {data}"),
            GRAPHICS_SEED_END.to_string(),
        ];
        // The added lines leave the placement's own line as it was.
        let frames = split_graphics_seed(&lines).1;
        assert_eq!(
            (frames[0].id, frames[0].width, frames[0].height),
            (3, 10, 40)
        );
        let shown = |term: &Terminal| {
            let mut all: Vec<_> = term
                .all_graphics()
                .iter()
                .map(|g| (g.kitty_image_id, g.position, g.width, g.height))
                .collect();
            all.sort_unstable();
            (all, term.cursor().col, term.cursor().row)
        };
        for command in ["a=d,d=I,i=5", "a=p,i=6", "a=p,i=5"] {
            let mut source = Terminal::new(80, 24);
            source.process(
                format!(
                    "\x1b_Ga=t,f=32,s=10,v=40,i=6;{data}\x1b\\\
                     \x1b_Ga=T,f=32,s=10,v=40,i=5,z=-2,C=1;{data}\x1b\\"
                )
                .as_bytes(),
            );
            let mut seeded = Terminal::new(80, 24);
            ingest_graphics_seed(&mut seeded, &split_graphics_seed(&lines).1);
            assert_eq!(shown(&seeded), shown(&source), "before {command}");
            for term in [&mut source, &mut seeded] {
                term.process(format!("\x1b_G{command}\x1b\\").as_bytes());
            }
            assert_eq!(shown(&seeded), shown(&source), "{command}");
        }
    }

    /// The colours a replay's closing line names, `OSC 11;#102030` here.
    const NAMED: &str = "%end 0 1 1 gen=2 colors=G10xMTsjMTAyMDMwBw== kbd=0 mok=0";

    /// r4-mirror-01: the programs' colours reach the mirror and its viewers
    /// on every seed, the same screen's included.
    #[test]
    fn a_seed_names_the_programs_colours() {
        let retargeted = |link: &Arc<MirrorLink>| {
            apply_workspace_target(
                link,
                "s",
                &None,
                WorkspaceTarget {
                    session: String::new(),
                    pane: 2,
                    window: "@0".to_string(),
                    cols: 80,
                    rows: 24,
                    status_line: String::new(),
                    screen: "seeded".to_string(),
                    graphics: Vec::new(),
                    state: Seed::parse(&[], NAMED).pushed_state(),
                    hidden: None,
                    generation: None,
                    title: String::new(),
                },
            )
        };
        let redrawn_screen =
            |link: &Arc<MirrorLink>| apply_resize_seed(link, &["\x1b[Hseeded".to_string()], NAMED);
        let same = |link: &Arc<MirrorLink>| {
            let reply = same_screen_reply(link, &[]);
            apply_resize_seed(link, &reply, NAMED)
        };
        for (apply, who) in [
            (&retargeted as &dyn Fn(&Arc<MirrorLink>), "retarget"),
            (&redrawn_screen, "resize"),
            (&same, "same screen"),
        ] {
            let link = buffering_link();
            apply(&link);
            let (viewer, _) = viewer_after(&link, b"");
            for (term, side) in [(&*link.terminal.read(), "mirror"), (&viewer, "viewer")] {
                assert_eq!(term.default_bg(), Color::Rgb(16, 32, 48), "{who} {side}");
            }
        }
    }

    /// Only the colour settings themselves are taken from `colors=`.
    #[test]
    fn a_malformed_colour_list_is_not_fed_to_the_mirror() {
        use base64::Engine as _;
        let state = |text: &str| {
            let named = base64::engine::general_purpose::STANDARD.encode(text);
            Seed::parse(&[], &format!("%end 0 1 1 gen=2 colors={named}")).pushed_state()
        };
        let good = "\x1b]4;255;#010203\x07\x1b]12;#0a0B0c\x07";
        assert_eq!(state(good), good);
        for bad in [
            "INJECTED",
            "\x1b]2;title\x07",
            "\x1b]4;256;#010203\x07",
            "\x1b]11;#01020\x07",
            "\x1b]11;?\x07",
            "\x1b]11;#010203\x07INJECTED",
            "\x1b]11;#010203\x1b[2J\x07",
        ] {
            assert_eq!(state(bad), "", "{bad:?}");
        }
        let huge = "\x1b]11;#010203\x07".repeat(2000);
        assert_eq!(state(&huge), "");
        assert_eq!(Seed::parse(&[], "%end 0 1 1 colors=!!!").pushed_state(), "");
    }

    /// r4-mirror-04: a badge's user variable survives a resize re-seed, and a
    /// new value with the same screen is told.
    #[test]
    fn a_seed_names_the_badges_user_variables() {
        let reply = |value: &str| {
            [
                GRAPHICS_SEED_BEGIN.to_string(),
                format!("%uservar YnJhbmNo {value}"),
                // `on \(branch)`
                "%badge b24gXChicmFuY2gp".to_string(),
                GRAPHICS_SEED_END.to_string(),
            ]
        };
        let link = buffering_link();
        let mut lines = vec!["\x1b[Hseed".to_string()];
        lines.extend(reply("bWFpbg=="));
        apply_resize_seed(&link, &lines, "%end 0 1 1 gen=2");
        let badge = |term: &Terminal| term.evaluate_badge();
        assert_eq!(badge(&link.terminal.read()).as_deref(), Some("on main"));
        assert_eq!(
            badge(&viewer_after(&link, b"").0).as_deref(),
            Some("on main")
        );
        let lines = same_screen_reply(&link, &reply("ZGV2"));
        apply_resize_seed(&link, &lines, "%end 0 1 1 gen=3");
        assert_eq!(badge(&link.terminal.read()).as_deref(), Some("on dev"));
        let (viewer, events) = viewer_after(&link, b"");
        assert_eq!(badge(&viewer).as_deref(), Some("on dev"));
        assert!(events.iter().any(|message| matches!(
            message,
            ServerMessage::BadgeChanged { badge: Some(text) } if text == "on dev"
        )));
    }

    /// r4-mirror-06: with the modes seeded, the program's later output lands
    /// on the mirror where it does in the pane.
    #[test]
    fn a_seeded_mirror_has_the_sixel_display_and_extent_modes() {
        let mut pane = Terminal::new(80, 24);
        pane.process(b"\x1b[?80h\x1b[1*xone\r\ntwo\r\nthree");
        let mut reply: Vec<String> = pane
            .export_screen_restore_sequence()
            .split('\n')
            .map(str::to_string)
            .collect();
        reply.extend([
            GRAPHICS_SEED_BEGIN.to_string(),
            "%modes sdm=1 sace=1 later=9".to_string(),
            GRAPHICS_SEED_END.to_string(),
        ]);
        let link = buffering_link();
        apply_resize_seed(&link, &reply, "%end 0 1 1 gen=2");
        let (mut viewer, _) = viewer_after(&link, b"");
        let later = b"\x1bPq#0;2;100;0;0#0!40~-!40~-!40~-!40~-\x1b\\AFTER\x1b[1;2;2;2;1$r";
        pane.process(later);
        let shown = |term: &Terminal| {
            let images: Vec<_> = term.all_graphics().iter().map(|g| g.position).collect();
            (images, term.export_screen_restore_sequence())
        };
        let mut mirror = link.terminal.write();
        for (term, who) in [(&mut *mirror, "mirror"), (&mut viewer, "viewer")] {
            term.process(later);
            assert_eq!(shown(term), shown(&pane), "{who}");
        }
    }

    /// r4-mirror-11: a seeded relative placement goes and moves with its
    /// parent, and stays when the parent was not seeded.
    #[test]
    fn a_seeded_child_follows_its_parent() {
        let parent = [
            "%gfx 1 0 1 1 1 /wAA/w==".to_string(),
            "%gfxkitty 1 5 1 0".to_string(),
        ];
        let child = [
            "%gfx 2 4 2 1 1 /wAA/w==".to_string(),
            "%gfxchild 2 6 2 0 5 1 4 1".to_string(),
        ];
        let seeded = |lines: &[&[String]]| {
            let mut section = vec![GRAPHICS_SEED_BEGIN.to_string()];
            lines.iter().for_each(|l| section.extend_from_slice(l));
            section.push(GRAPHICS_SEED_END.to_string());
            let mut term = Terminal::new(80, 24);
            ingest_graphics_seed(&mut term, &split_graphics_seed(&section).1);
            term
        };
        let shown = |term: &Terminal| {
            let mut all: Vec<_> = term
                .all_graphics()
                .iter()
                .map(|g| (g.kitty_image_id, g.position))
                .collect();
            all.sort_unstable();
            all
        };
        let mut term = seeded(&[&child, &parent]);
        assert_eq!(shown(&term), [(Some(5), (0, 1)), (Some(6), (4, 2))]);
        term.process(b"\x1b[24;1H\n");
        assert_eq!(shown(&term), [(Some(5), (0, 0)), (Some(6), (4, 1))]);
        term.process(b"\x1b_Ga=d,d=I,i=5\x1b\\");
        assert_eq!(shown(&term), []);
        let mut alone = seeded(&[&child]);
        alone.process(b"\x1b_Ga=T,f=24,s=1,v=1,i=9,C=1;AAAA\x1b\\\x1b_Ga=d,d=I,i=9\x1b\\");
        assert_eq!(shown(&alone), [(Some(6), (4, 2))]);
    }

    /// The replay of `link`'s own screen, so only `flags` differs.
    fn same_screen_reply(link: &MirrorLink, extra: &[String]) -> Vec<String> {
        let screen = link.terminal.read().export_screen_restore_sequence();
        let mut reply: Vec<String> = screen.split('\n').map(str::to_string).collect();
        reply.extend_from_slice(extra);
        reply
    }

    /// What a viewer that had `before` shows after the chunks of `link`, and
    /// the messages sent beside them.
    fn viewer_after(link: &MirrorLink, before: &[u8]) -> (Terminal, Vec<ServerMessage>) {
        let mut viewer = Terminal::new(80, 24);
        viewer.process(before);
        let mut events = Vec::new();
        if let Sink::Buffering(chunks) = &*link.sink.lock() {
            for chunk in chunks {
                viewer.process(chunk.data.as_bytes());
                events.extend(chunk.event.as_deref().cloned());
            }
        }
        (viewer, events)
    }

    /// State that changed without any drawing, between the first seed and the
    /// replay on the mirror's own connection.
    #[test]
    fn a_second_replay_of_the_same_screen_applies_the_state_it_names() {
        use base64::Engine as _;
        let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
        for (before, flags, want) in [
            (&b"\x1b[=1u\x1b[>4;2m"[..], "kbd=0 mok=0", (0, 0)),
            (&b""[..], "kbd=1 mok=2", (1, 2)),
        ] {
            let link = buffering_link();
            link.terminal.write().process(before);
            let section = [
                GRAPHICS_SEED_BEGIN.to_string(),
                format!("%badge {}", encode("new badge")),
                format!("%pointer {}", encode("pointer")),
                GRAPHICS_SEED_END.to_string(),
            ];
            let reply = same_screen_reply(&link, &section);
            apply_resize_seed(&link, &reply, &format!("%end 0 1 1 gen=2 {flags}"));
            let (viewer, events) = viewer_after(&link, before);
            for (term, who) in [(&*link.terminal.read(), "mirror"), (&viewer, "viewer")] {
                let got = (term.keyboard_flags(), term.modify_other_keys_mode());
                assert_eq!(got, want, "{who} {flags}");
                assert_eq!(term.badge_format(), Some("new badge"), "{who} {flags}");
                assert_eq!(term.pointer_shape(), Some("pointer"), "{who} {flags}");
            }
            assert!(events
                .iter()
                .any(|msg| matches!(msg, ServerMessage::BadgeChanged { badge: Some(_) })));
            assert!(events
                .iter()
                .any(|msg| matches!(msg, ServerMessage::PointerShapeChanged { .. })));
        }
    }

    #[test]
    fn a_reseed_distinguishes_a_cleared_badge_from_an_omitted_record() {
        let prior = b"\x1b]1337;SetBadgeFormat=aGk=\x07";
        for (before, explicit, want) in [
            (&prior[..], true, None),
            (&prior[..], false, Some("hi")),
            (&b""[..], true, None),
            (&b""[..], false, None),
        ] {
            let link = buffering_link();
            link.terminal.write().process(before);
            let section = [
                GRAPHICS_SEED_BEGIN.into(),
                "%badge ".into(),
                GRAPHICS_SEED_END.into(),
            ];
            let reply = same_screen_reply(&link, if explicit { &section } else { &[] });
            apply_resize_seed(&link, &reply, "%end 0 1 1 gen=2");
            let (viewer, events) = viewer_after(&link, before);
            assert_eq!(link.terminal.read().badge_format(), want);
            assert_eq!(viewer.badge_format(), want);
            assert_eq!(
                events
                    .iter()
                    .any(|event| matches!(event, ServerMessage::BadgeChanged { badge: None })),
                explicit && !before.is_empty(),
            );
        }
    }

    /// A replay that draws another screen clears what its closing line says is
    /// off, and keeps what it does not name.
    #[test]
    fn a_replay_that_resets_takes_the_closing_lines_keyboard_state() {
        let state: &[u8] =
            b"\x1b]22;pointer\x07\x1b[=1u\x1b[>4;2m\x1b]1337;SetBadgeFormat=aGk=\x07";
        for (flags, want) in [(" kbd=0 mok=0", (0, 0)), ("", (1, 2))] {
            let link = buffering_link();
            link.terminal.write().process(state);
            let closing = format!("%end 0 1 1 gen=2{flags}");
            apply_resize_seed(&link, &["\x1b[Hseed".to_string()], &closing);
            let (viewer, _) = viewer_after(&link, state);
            for (term, who) in [(&*link.terminal.read(), "mirror"), (&viewer, "viewer")] {
                let got = (term.keyboard_flags(), term.modify_other_keys_mode());
                assert_eq!(got, want, "{who} {flags:?}");
                assert_eq!(term.pointer_shape(), Some("pointer"), "{who}");
                assert_eq!(term.badge_format(), Some("hi"), "{who}");
            }
        }
    }

    /// s3-02: the reset drops the viewers' images, so the re-seed sends them
    /// again, behind the screen.
    #[test]
    fn a_resize_seed_that_resets_viewers_sends_the_images_again() {
        let link = buffering_link();
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&link.terminal),
            "127.0.0.1:0".to_string(),
        ));
        let session = server.get_session("default").expect("session");
        *session.graphics_panes.write() = Some(Arc::clone(&link.graphics_panes));
        *link.session.write() = Some(Arc::downgrade(&session));
        let reply = [
            "\x1b[Hseed",
            "%graphics-begin",
            "%gfx 5 0 0 1 1 AQIDBA==",
            "%graphics-end",
        ]
        .map(str::to_string);
        apply_resize_seed(&link, &reply, "%end 0 1 1 gen=2");
        let Sink::Buffering(chunks) = &*link.sink.lock() else {
            panic!("buffering sink");
        };
        let after_reset: Vec<_> = chunks
            .iter()
            .skip_while(|chunk| !chunk.data.starts_with(SCREEN_RESET))
            .filter_map(|chunk| chunk.event.as_deref())
            .collect();
        let [ServerMessage::InlineImage { image_id, pane, .. }] = after_reset[..] else {
            panic!("one frame behind the reset, got {after_reset:?}");
        };
        assert_eq!(*image_id, SEED_GRAPHICS_ID_OFFSET + 5);
        assert_eq!(pane.as_deref(), Some("pane-1"));
    }

    /// s3-04: an image the mirror already shows, here a cropped one, is not
    /// added a second time.
    #[test]
    fn a_seed_adds_only_the_images_the_mirror_lacks() {
        let link = buffering_link();
        let mut term = Terminal::new(80, 24);
        term.process(b"\x1b_Ga=T,f=24,s=2,v=1,x=1,w=1,q=2;AQIDBAUG\x1b\\");
        let shown = inline_image_frame_struct(&term, term.all_graphics()[0].id, None)
            .expect("the visible frame");
        let seeded = |col| SeedGraphicFrame {
            id: 5,
            col,
            row: shown.row,
            width: shown.width,
            height: shown.height,
            data: shown.data.clone(),
            cells: None,
            kitty: SeedKitty::None,
        };
        let same = missing_images(&link, &mut term, &[seeded(shown.col)], 1, "pane-1");
        assert!(same.is_empty(), "{same:?}");
        assert_eq!(term.all_graphics().len(), 1);
        let other = missing_images(&link, &mut term, &[seeded(shown.col + 4)], 1, "pane-1");
        assert_eq!(other.len(), 1);
        assert_eq!(term.all_graphics().len(), 2);
    }

    /// The pane's seed of its images, as the daemon writes it.
    fn seed_of(pane: &Terminal) -> Vec<String> {
        use base64::Engine as _;
        let mut lines = vec!["\x1b[H".to_string(), GRAPHICS_SEED_BEGIN.to_string()];
        for graphic in pane.all_graphics() {
            let frame = inline_image_frame_struct(pane, graphic.id, None).expect("a frame");
            let data = base64::engine::general_purpose::STANDARD.encode(&frame.data);
            let (id, col, row) = (graphic.id, frame.col, frame.row);
            let (width, height) = (frame.width, frame.height);
            lines.push(format!("%gfx {id} {col} {row} {width} {height} {data}"));
            if let (Some(cols), Some(rows)) = (frame.cols, frame.rows) {
                lines.push(format!("%gfxcells {id} {cols} {rows}"));
            }
        }
        lines.push(GRAPHICS_SEED_END.to_string());
        lines
    }

    fn terminal_showing(keys: &str) -> Terminal {
        use base64::Engine as _;
        let mut term = Terminal::new(20, 12);
        term.set_cell_dimensions(10, 20);
        // Every pixel row has its own shade, so a wrong cut shows.
        let pixels: Vec<u8> = (0..30u8).flat_map(|y| [y; 120]).collect();
        let data = base64::engine::general_purpose::STANDARD.encode(pixels);
        term.process(format!("\x1b_Ga=T,f=32,s=30,v=30{keys};{data}\x1b\\").as_bytes());
        term
    }

    fn scroll(term: &mut Terminal, rows: usize) {
        term.process(format!("\x1b[12;1H{}", "\n".repeat(rows)).as_bytes());
    }

    /// s3-03: the mirror keeps a seeded sized image for the rows the pane
    /// does, and a later seed finds it there.
    #[test]
    fn a_seeded_sized_image_keeps_its_cells_while_both_scroll() {
        // The keys, then the rows scrolled before the first seed and after it.
        for (keys, before, after) in [
            (",c=10,r=8", 0, 3),
            (",c=10", 0, 2),
            (",c=10,r=8", 3, 2),
            (",r=7", 2, 3),
        ] {
            let link = buffering_link();
            let mut pane = terminal_showing(keys);
            scroll(&mut pane, before);
            let mut mirror = Terminal::new(20, 12);
            mirror.set_cell_dimensions(10, 20);
            let (_, seed) = split_graphics_seed(&seed_of(&pane));
            assert_eq!(
                missing_images(&link, &mut mirror, &seed, 1, "pane-1").len(),
                1
            );

            scroll(&mut pane, after);
            scroll(&mut mirror, after);
            let shown = |term: &Terminal| {
                let id = term.all_graphics()[0].id;
                inline_image_frame_struct(term, id, None).expect("a frame")
            };
            let (theirs, ours) = (shown(&pane), shown(&mirror));
            let at = |f: &InlineImageFrame| (f.col, f.row, f.cols, f.rows);
            assert_eq!(at(&ours), at(&theirs), "{keys} {before} {after}");

            let (_, seed) = split_graphics_seed(&seed_of(&pane));
            let again = missing_images(&link, &mut mirror, &seed, 1, "pane-1");
            assert!(again.is_empty(), "{keys} {before} {after}: {again:?}");
        }
    }

    /// s3-03: a daemon that sends no span gets the image at its pixel size,
    /// and does not have a sized image of the mirror's own added twice.
    #[test]
    fn a_seed_without_cell_lines_still_ingests() {
        let link = buffering_link();
        let pane = terminal_showing(",c=10,r=8");
        let mut lines = seed_of(&pane);
        lines.retain(|line| !line.starts_with("%gfxcells "));
        let (_, seed) = split_graphics_seed(&lines);
        let mut mirror = Terminal::new(20, 12);
        let frames = missing_images(&link, &mut mirror, &seed, 1, "pane-1");
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].cols, frames[0].rows), (None, None));
        assert_eq!((frames[0].width, frames[0].height), (30, 30));

        let mut own = terminal_showing(",c=10,r=8");
        assert!(missing_images(&link, &mut own, &seed, 1, "pane-1").is_empty());
    }

    /// The daemon's span lines are invisible to a streamer that takes only
    /// seven-field `%gfx` lines.
    #[test]
    fn a_cell_line_is_not_a_graphic_line() {
        assert!(parse_seed_graphic("%gfxcells 5 10 8").is_none());
    }

    /// Either side may hold less history; a resize alone is then no difference.
    #[test]
    fn scrollback_limits_that_differ_do_not_reset_viewers() {
        let text: String = (0..200).map(|i| format!("row {i}\r\n")).collect();
        for (mirror_limit, pane_limit) in [(50, 100), (100, 50)] {
            let filled = |limit| {
                let mut term = Terminal::with_scrollback(80, 24, limit);
                term.process(text.as_bytes());
                term.export_screen_restore_sequence()
            };
            assert!(same_screen(&filled(mirror_limit), &filled(pane_limit)));
        }
        let mut other = Terminal::with_scrollback(80, 24, 50);
        other.process(text.replace("row 170", "row ???").as_bytes());
        let mut full = Terminal::with_scrollback(80, 24, 100);
        full.process(text.as_bytes());
        let full = full.export_screen_restore_sequence();
        assert!(!same_screen(&other.export_screen_restore_sequence(), &full));
    }

    /// STREAMSTATE-10: a new pane with no known directory leaves none behind.
    #[test]
    fn a_retarget_to_a_pane_without_a_directory_clears_it() {
        let link = buffering_link();
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&link.terminal),
            "127.0.0.1:0".to_string(),
        ));
        let session = server.get_session("default").expect("session");
        *link.session.write() = Some(Arc::downgrade(&session));
        link.target.lock().cwd = Some(("/old".to_string(), None));
        session.update_mux_cwd("/old".to_string(), None);
        apply_workspace_target(
            &link,
            "default",
            &Some(Arc::downgrade(&server)),
            WorkspaceTarget {
                session: String::new(),
                pane: 2,
                window: "@1".to_string(),
                cols: 80,
                rows: 24,
                status_line: "%2 @1 80x24".to_string(),
                screen: String::new(),
                graphics: Vec::new(),
                state: String::new(),
                hidden: None,
                generation: None,
                title: String::new(),
            },
        );
        assert_eq!(*session.mux_cwd.lock(), None);
    }
}
