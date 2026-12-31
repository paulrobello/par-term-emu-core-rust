//! Per-message client handlers: refresh/snapshot builders, input, resize,
//! subscribe, mouse, focus, paste, selection, clipboard.

use super::*;
use crate::streaming::client::encode_frame;
use crate::streaming::session::{
    default_tab_stops, trim_history, OutputCut, OutputPosition, UploadClaimed, FRAME_BUDGET,
    RESET_PROGRAM_COLORS,
};
use crate::terminal::semantic_snapshot::SemanticSnapshot;

/// The admission outcome shared by the four upload verbs: the session's
/// pipe, or the refusal reply (read-only connection, or no mux backing).
enum UploadAdmission {
    Pipe(std::sync::Arc<dyn UploadForwarder>),
    Refused(Box<ServerMessage>),
}

/// Bytes `text` takes as a JSON string, quotes included.
fn json_len(text: &str) -> usize {
    serde_json::to_string(text).map_or(0, |json| json.len())
}

/// The reply carrying `snapshot` in at most `limit` bytes of JSON. One that
/// is larger loses its oldest text first: the zones' text, then the commands'
/// output, then whole leading lines of the scrollback. The frame has to stay
/// within what a decoder accepts.
fn snapshot_reply(mut snapshot: SemanticSnapshot, limit: usize) -> ServerMessage {
    let json = serde_json::to_string(&snapshot).unwrap_or_default();
    if json.len() <= limit {
        return ServerMessage::semantic_snapshot(json);
    }
    let mut excess = json.len() - limit;
    drop(json);
    for zone in &mut snapshot.zones {
        if excess == 0 {
            break;
        }
        excess = excess.saturating_sub(json_len(&zone.text) - json_len(""));
        zone.text.clear();
    }
    for command in &mut snapshot.commands {
        if excess == 0 {
            break;
        }
        if let Some(output) = command.output.take() {
            excess = excess.saturating_sub(r#","output":"#.len() + json_len(&output));
        }
    }
    if let Some(history) = &mut snapshot.scrollback_text {
        let mut cut = 0;
        for line in history.split_inclusive('\n') {
            if excess == 0 {
                break;
            }
            excess = excess.saturating_sub(json_len(line) - json_len(""));
            cut += line.len();
        }
        history.drain(..cut);
    }
    let json = serde_json::to_string(&snapshot).unwrap_or_default();
    if json.len() <= limit {
        ServerMessage::semantic_snapshot(json)
    } else {
        ServerMessage::error(format!(
            "Snapshot too large: more than {limit} bytes of JSON without its history text"
        ))
    }
}

/// The bundled frontend rejects a snapshot above 1 MiB.
const MAX_REFRESH_CONTENT_BYTES: usize = 1024 * 1024;

/// Half the cores stay free for serving viewers.
static SNAPSHOT_SLOTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Arc::new(tokio::sync::Semaphore::new((cores / 2).max(1)))
    });

/// One turn at building a whole-history reply, for [`off_runtime`].
pub(super) struct SnapshotSlot {
    _session: Option<tokio::sync::OwnedSemaphorePermit>,
    _server: tokio::sync::OwnedSemaphorePermit,
}

pub(super) async fn snapshot_slot(session: &StreamSessionState) -> Option<SnapshotSlot> {
    turn_then_slot(&session.snapshot_turn, &SNAPSHOT_SLOTS).await
}

/// The session's turn first, the server-wide slot second, in that order
/// everywhere. A session then has one build at most waiting or running, so the
/// queue of `slots` shares its turns between the sessions.
async fn turn_then_slot(
    turn: &Arc<tokio::sync::Semaphore>,
    slots: &Arc<tokio::sync::Semaphore>,
) -> Option<SnapshotSlot> {
    let _session = Arc::clone(turn).acquire_owned().await.ok();
    let _server = Arc::clone(slots).acquire_owned().await.ok()?;
    Some(SnapshotSlot { _session, _server })
}

/// Run `build` on the blocking pool: a whole-history export and its encoding
/// would hold a runtime worker that other viewers need. `None` if it failed,
/// which ends the connection.
pub(super) async fn off_runtime<T: Send + 'static>(
    slot: Option<SnapshotSlot>,
    build: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let built = tokio::task::spawn_blocking(move || {
        // Held by the work itself: a caller that goes away must not free
        // the slot while it still runs.
        let _slot = slot;
        build()
    })
    .await;
    built
        .map_err(|e| crate::debug_error!("STREAMING", "Failed to build a reply: {}", e))
        .ok()
}

/// The wire bytes of `messages`, in order; one that cannot be encoded is
/// logged and left out.
pub(super) fn encode_frames(messages: impl IntoIterator<Item = ServerMessage>) -> Vec<Vec<u8>> {
    messages
        .into_iter()
        .filter_map(|msg| {
            encode_frame(&msg)
                .map_err(|e| crate::debug_error!("STREAMING", "Failed to encode a reply: {}", e))
                .ok()
        })
        .collect()
}

/// How long `upload_commit` waits for the input sent before it to be written.
const UPLOAD_INPUT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Why a commit that waited that long aborted its upload.
const UPLOAD_INPUT_NOT_READ: &str =
    "upload failed: the program has not read the input sent before \
                                     the upload; the upload was aborted";

impl StreamingServer {
    /// Build the refresh reply from the session's current visible terminal
    /// state: the `Refresh` frame, and — for a connection that draws cell
    /// borders, when the session holds any — the border snapshot that
    /// rebuilds its border state for the new screen, both read under one
    /// lock so they describe the same terminal.
    pub(crate) fn build_refresh_replies(
        terminal: &Terminal,
        with_borders: bool,
    ) -> Vec<ServerMessage> {
        // The client resets before applying a refresh, so the content must
        // restore history, cursor and modes as `initial_screen` does.
        // A reset keeps our terminal's custom tab stops. The prefix goes on
        // after the trim, which needs the restore sequence at the start.
        // The web page relies on the content starting with OSC 104: it takes
        // the input modes from such content alone, so the content must set
        // every one that is on. The page's reset turns the others off.
        let (cols, rows) = terminal.size();
        let hidden = crate::streaming::session::hidden_keyboard_sequences(terminal);
        let tabs = default_tab_stops(cols) + &hidden;
        // The reset keeps the viewer's default colors.
        let colors = terminal.program_color_sequences();
        let keys = crate::streaming::session::keyboard_state_sequences(terminal);
        let history_limit = MAX_REFRESH_CONTENT_BYTES
            .saturating_sub(RESET_PROGRAM_COLORS.len() + tabs.len() + colors.len() + keys.len());
        let restore = trim_history(terminal.export_screen_restore_sequence(), history_limit);
        let content = [RESET_PROGRAM_COLORS, &tabs, &restore, &colors, &keys].concat();
        let mut replies = vec![ServerMessage::refresh(cols as u16, rows as u16, content)];
        if with_borders {
            if let Some(borders) = StreamSessionState::border_snapshot_message_locked(terminal) {
                replies.push(borders);
            }
        }
        replies
    }

    /// Answer `RequestRefresh`: the reply frames (screen, borders, stored
    /// images) and the viewer's new cut. The caller applies the viewer's
    /// subscription filter.
    /// `output` is the connection's own broadcast receiver.
    #[cfg(test)]
    pub(crate) fn refresh_replies(
        session: &StreamSessionState,
        with_borders: bool,
        output: &tokio::sync::broadcast::Receiver<ServerMessage>,
    ) -> (Vec<ServerMessage>, OutputCut) {
        Self::refresh_replies_at(session, with_borders, session.output_position(output))
    }

    /// [`Self::refresh_replies`] for a position read earlier, off the thread
    /// that holds the receiver.
    pub(super) fn refresh_replies_at(
        session: &StreamSessionState,
        with_borders: bool,
        at: OutputPosition,
    ) -> (Vec<ServerMessage>, OutputCut) {
        session.resnapshot_at(at, |terminal| {
            let mut replies = Self::build_refresh_replies(terminal, with_borders);
            // The client resets on a refresh, which drops its images. Sent
            // oldest first, so a later image is drawn over an earlier one.
            let graphics = session.graphics_replay(terminal, usize::MAX);
            replies.extend(graphics.into_iter().rev().map(ServerMessage::from));
            replies
        })
    }

    /// Build a semantic-snapshot message (or an error message for an invalid
    /// scope). Pure (no side effects, no async) so the tungstenite and axum
    /// WebSocket handlers share one implementation.
    ///
    /// Returns `Some(msg)` for a valid scope (including the snapshot payload),
    /// `Some(error_msg)` for an invalid scope string, and `None` only when a
    /// valid scope produced no payload (currently never).
    pub(super) fn build_snapshot_message(
        terminal_for_refresh: &Arc<RwLock<Terminal>>,
        scope: &str,
        max_commands: Option<u32>,
    ) -> ServerMessage {
        use crate::terminal::semantic_snapshot::SnapshotScope;
        let scope = match scope {
            "visible" => SnapshotScope::Visible,
            "recent" => SnapshotScope::Recent(max_commands.unwrap_or(10) as usize),
            "full" => SnapshotScope::Full,
            other => {
                return ServerMessage::error(format!(
                    "Invalid snapshot scope '{}': must be 'visible', 'recent', or 'full'",
                    other
                ))
            }
        };
        // The lock ends with this statement: serializing and cutting a large
        // history must not hold the pane up.
        let snapshot = terminal_for_refresh.read().get_semantic_snapshot(scope);
        snapshot_reply(snapshot, FRAME_BUDGET)
    }

    /// Handle one decoded `ClientMessage` from a connected client.
    ///
    /// This is the single arm-set for client-message dispatch, shared by every
    /// WebSocket transport (the tungstenite `run_ws_session` loop and the
    /// axum HTTP-served loop). Each arm delegates to one per-variant handler
    /// below (`handle_input`, `handle_resize`, …; `SnapshotRequest` lives
    /// in its pure `build_*` builder). The
    /// match is exhaustive over `ClientMessage` with no wildcard arm on
    /// purpose: adding a variant must be handled here — once — and forgetting
    /// an arm is a compile error instead of a silently dropped message.
    /// (ARC-001: the axum path previously dropped
    /// Mouse/FocusChange/Paste/SelectionRequest/ClipboardRequest via a
    /// `_ => {}` wildcard.)
    ///
    /// `ctx` is the connection's identity and write permission.
    /// `subscriptions`, `rate_limiter` and `notices` are the caller's per-connection
    /// state, mutated in place. Returns the direct replies to send back to
    /// this client; messages that only write to the PTY or broadcast to the
    /// session produce no direct reply.
    ///
    /// The function is async for exactly one reason: the four upload verbs
    /// run their pipe ops on the blocking pool (`upload_op_off_runtime`)
    /// so a wedged daemon stalls only that connection's loop, never a
    /// tokio worker. Every other arm is synchronous work on terminal or
    /// per-connection state.
    pub(super) async fn handle_client_message(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        ctx: ConnCtx<'_>,
        subscriptions: &mut Option<
            std::collections::HashSet<crate::streaming::protocol::EventType>,
        >,
        rate_limiter: &mut Option<InputRateLimiter>,
        notices: &mut ConnNotices,
        msg: crate::streaming::protocol::ClientMessage,
    ) -> Vec<ServerMessage> {
        let ConnCtx {
            transport_label,
            client_id,
            read_only,
        } = ctx;
        // IMP-001/IMP-007: a read-only connection that sends a write-class
        // frame (Input, Paste, Mouse, FocusChange, SelectionRequest, Resize)
        // gets one `Error` with code `read_only` — the first one — instead
        // of every frame vanishing without a trace. Rate-limited to once
        // per connection so a client that ignores it cannot turn a typo'd
        // writability assumption into an Error storm. Upload verbs and
        // pane-create keep their own, more specific refusals.
        if read_only
            && matches!(
                msg,
                crate::streaming::protocol::ClientMessage::Input { .. }
                    | crate::streaming::protocol::ClientMessage::Paste { .. }
                    | crate::streaming::protocol::ClientMessage::Mouse { .. }
                    | crate::streaming::protocol::ClientMessage::FocusChange { .. }
                    | crate::streaming::protocol::ClientMessage::SelectionRequest { .. }
                    | crate::streaming::protocol::ClientMessage::Resize { .. }
            )
        {
            if !notices.read_only {
                notices.read_only = true;
                return vec![ServerMessage::Error {
                    message: "read-only connection: write frames are ignored".to_string(),
                    code: Some("read_only".to_string()),
                }];
            }
            return Vec::new();
        }
        // Input on a session whose PTY writer is detached (never attached,
        // or detached by shutdown) has nowhere to go: it is dropped, logged
        // and counted in dropped_messages, and the connection stays open.
        // Closing it would not help: the session is still writer-less when
        // the client reconnects, so a reconnecting client loops.
        if !read_only
            && !Self::session_has_writer(session)
            && matches!(
                msg,
                crate::streaming::protocol::ClientMessage::Input { .. }
                    | crate::streaming::protocol::ClientMessage::Paste { .. }
                    | crate::streaming::protocol::ClientMessage::Mouse { .. }
                    | crate::streaming::protocol::ClientMessage::FocusChange { .. }
            )
        {
            crate::debug_error!(
                "STREAMING",
                "Dropping input from {} {} on session {} with no PTY writer",
                transport_label,
                client_id,
                session.id
            );
            session
                .metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
            return Vec::new();
        }
        let mut replies = Vec::new();
        match msg {
            crate::streaming::protocol::ClientMessage::ViewerIdentity { kind } => {
                session.viewer_identity(client_id, &kind);
            }
            crate::streaming::protocol::ClientMessage::CellBorderSupport { features } => {
                // A fresh declaration is answered with the session's
                // border snapshot (None, i.e. nothing, without borders):
                // the frame replaces the client's whole border state, so
                // a viewer that declares after connecting — and never
                // requests a refresh — still learns the session's table.
                if session.viewer_cell_border_support(client_id, &features) {
                    replies.extend(session.border_snapshot_message());
                }
            }
            crate::streaming::protocol::ClientMessage::Input { data } => {
                replies.extend(Self::handle_input(
                    session,
                    transport_label,
                    client_id,
                    read_only,
                    rate_limiter,
                    notices,
                    data,
                ));
            }
            crate::streaming::protocol::ClientMessage::Resize { cols, rows } => {
                Self::handle_resize(session, transport_label, client_id, read_only, cols, rows);
            }
            crate::streaming::protocol::ClientMessage::Ping => {
                replies.push(Self::handle_ping());
            }
            // Answered by the session loop, which owns the viewer's
            // receiver ([`Self::refresh_replies`]).
            crate::streaming::protocol::ClientMessage::RequestRefresh => {}
            crate::streaming::protocol::ClientMessage::Subscribe { events } => {
                Self::handle_subscribe(subscriptions, events);
            }
            crate::streaming::protocol::ClientMessage::Mouse {
                col,
                row,
                button,
                shift,
                ctrl,
                alt,
                event_type,
            } => {
                replies.extend(Self::handle_mouse(
                    session,
                    read_only,
                    notices,
                    MouseInput {
                        col,
                        row,
                        button,
                        shift,
                        ctrl,
                        alt,
                        event_type,
                    },
                ));
            }
            crate::streaming::protocol::ClientMessage::FocusChange { focused } => {
                replies.extend(Self::handle_focus_change(
                    session, read_only, notices, focused,
                ));
            }
            crate::streaming::protocol::ClientMessage::Paste { content } => {
                replies.extend(Self::handle_paste(
                    session,
                    transport_label,
                    client_id,
                    read_only,
                    rate_limiter,
                    notices,
                    content,
                ));
            }
            crate::streaming::protocol::ClientMessage::SelectionRequest {
                start_col,
                start_row,
                end_col,
                end_row,
                mode,
            } => {
                self.handle_selection_request(
                    session,
                    ctx,
                    (start_col, start_row),
                    (end_col, end_row),
                    mode,
                );
            }
            crate::streaming::protocol::ClientMessage::ClipboardRequest {
                operation,
                content,
                target,
            } => {
                replies.extend(
                    self.handle_clipboard_request(
                        session, ctx, notices, operation, content, target,
                    ),
                );
            }
            crate::streaming::protocol::ClientMessage::SnapshotRequest {
                scope,
                max_commands,
            } => {
                let msg = Self::build_snapshot_message(&session.terminal, &scope, max_commands);
                replies.push(msg);
            }
            crate::streaming::protocol::ClientMessage::UploadBegin {
                filename,
                total_bytes,
            } => {
                replies.extend(
                    self.handle_upload_begin(
                        session,
                        transport_label,
                        client_id,
                        read_only,
                        &filename,
                        total_bytes,
                    )
                    .await,
                );
            }
            crate::streaming::protocol::ClientMessage::UploadChunk { data } => {
                replies.extend(
                    self.handle_upload_chunk(session, transport_label, client_id, read_only, &data)
                        .await,
                );
            }
            crate::streaming::protocol::ClientMessage::UploadCommit { drop_col, drop_row } => {
                replies.extend(
                    self.handle_upload_commit(
                        session,
                        transport_label,
                        client_id,
                        read_only,
                        drop_col.zip(drop_row),
                    )
                    .await,
                );
            }
            crate::streaming::protocol::ClientMessage::UploadAbort => {
                replies.extend(
                    self.handle_upload_abort(session, transport_label, client_id, read_only)
                        .await,
                );
            }
            crate::streaming::protocol::ClientMessage::MuxTreeRequest => {
                // Read-only by construction: the reply reads the tree
                // watcher's cache — no daemon command, no selection or
                // sizing touched. Without a watcher there is no tree
                // source, and the requester is told so instead of waiting.
                match self.tree_snapshot() {
                    Some(tree) => replies.push(tree),
                    None => replies.push(ServerMessage::Error {
                        message: "mux tree unavailable (no daemon attached)".to_string(),
                        code: Some("mux_tree_unavailable".to_string()),
                    }),
                }
            }
            crate::streaming::protocol::ClientMessage::PaneCreateRequest {
                correlation_id,
                session_id,
                name,
            } => {
                self.handle_pane_create(
                    session,
                    transport_label,
                    client_id,
                    read_only,
                    &correlation_id,
                    &session_id,
                    name.as_deref(),
                    &mut replies,
                )
                .await;
            }
        }
        replies
    }

    // --- Client uploads (mux-backed sessions) ---------------------------
    // Module rule (QA-001): every blocking interaction with the mux
    // session factory — session creation, metadata resolution, upload
    // pipe ops — runs on the blocking pool, never on a tokio worker. The
    // pipe's op queue is a std mpsc bounded by the reply deadline, so a
    // wedged daemon must stall only that one connection's loop.

    /// The sync upload refusal reply: nothing was staged, so the daemon
    /// id is 0 and the reason rides `error`.
    fn upload_refusal(reason: String) -> ServerMessage {
        ServerMessage::UploadFinished {
            upload_id: 0,
            path: None,
            error: Some(reason),
        }
    }

    /// The read-only upload refusal shared by all four verbs.
    fn upload_read_only_refusal() -> ServerMessage {
        Self::upload_refusal("read-only connections cannot upload".to_string())
    }

    /// The shared pipe admission for the four upload verbs (QA-007):
    /// resolve the session's `upload_pipe`, refusing through the shared
    /// error-report shape when the session has no mux backing.
    fn upload_pipe_or_refusal(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        verb: &'static str,
    ) -> UploadAdmission {
        match self
            .session_factory
            .as_ref()
            .and_then(|factory| factory.upload_pipe(&session.id))
        {
            Some(pipe) => UploadAdmission::Pipe(pipe),
            None => {
                crate::debug_error!(
                    "STREAMING",
                    "Upload{verb} from {} {} refused: session {} has no mux upload pipe",
                    transport_label,
                    client_id,
                    session.id
                );
                UploadAdmission::Refused(Box::new(Self::upload_refusal(
                    "uploads require a mux-backed pane session".to_string(),
                )))
            }
        }
    }

    /// Run one upload pipe op on the blocking pool (QA-001). `op` owns
    /// the pipe plus the verb's arguments and builds the replies; a join
    /// failure becomes the shared error-report shape.
    async fn upload_op_off_runtime<F>(op: F) -> Vec<ServerMessage>
    where
        F: FnOnce() -> Vec<ServerMessage> + Send + 'static,
    {
        match tokio::task::spawn_blocking(op).await {
            Ok(replies) => replies,
            Err(join_err) => vec![Self::upload_refusal(format!(
                "upload worker join failed: {join_err}"
            ))],
        }
    }

    /// The ST-003 refusal for chunk/commit/abort from a connection that
    /// does not own the session's in-progress upload: a foreign connection
    /// is named as such; a stray verb with nothing in progress is told so.
    fn foreign_upload_refusal(session: &Arc<StreamSessionState>) -> String {
        if session.upload_owner().is_some() {
            "the session's in-progress upload belongs to another connection".to_string()
        } else {
            "no upload in progress on this session".to_string()
        }
    }

    /// ST-011: a daemon refusal rides the control channel's internal
    /// syntax (`"upload-commit -t %0 6" failed: upload 6 is incomplete...`),
    /// which names ids and verb grammar a viewer should never need. Map
    /// the refusal classes to short client-facing reasons; the raw text
    /// stays in the server log beside the handler.
    ///
    /// Only the daemon's own message is matched: the text before it quotes
    /// the command line, which carries the viewer's file name.
    fn client_facing_upload_error(raw: &str) -> String {
        if raw == UPLOAD_INPUT_NOT_READ {
            return raw.to_string();
        }
        const BAD_NAME: &str = "upload file name refused: it must be a plain name of \
                                1 to 200 bytes with no line breaks";
        // A commit's command line holds no file name, but the path in its
        // reply does; every other command line is the other way round.
        let split = if raw.starts_with("\"upload-commit ") {
            raw.split_once("\" failed: ")
        } else {
            raw.rsplit_once("\" failed: ")
        };
        let raw = match split {
            Some((_, daemon)) => daemon,
            // A local error that quotes a command line (a reply timeout).
            None if raw.contains("upload-begin ") => return "upload failed".to_string(),
            None => raw,
        };
        // A failed paste leaves the committed file; only its path is passed
        // on, the same kind a successful commit returns.
        if raw.starts_with("upload-commit: ") {
            if let Some((_, path)) = raw.rsplit_once("the file remains at ") {
                return format!("upload failed: the file remains at {path}");
            }
        }
        if raw.starts_with("upload filename ") {
            BAD_NAME.to_string()
        } else if raw.contains("is incomplete") {
            "upload incomplete: chunks still missing; the upload was aborted".to_string()
        } else if raw.contains("exceeds the") && raw.contains("cap") {
            "upload exceeds the total-size cap".to_string()
        } else if raw.contains("chunk pushes upload") {
            "chunk exceeds the declared total; the upload was aborted".to_string()
        } else if raw.contains("requires a base64 chunk") {
            "chunk must be base64; the upload was aborted".to_string()
        } else {
            "upload failed".to_string()
        }
    }

    /// `UploadBegin`: open the session's daemon-side staging and reply
    /// `upload_started` (or an `upload_finished` error). The session's
    /// single in-progress upload is claimed for THIS connection before the
    /// daemon verb is queued (ST-003, adversarial round 1), so a second
    /// connection's verbs can never interleave into a begin still in
    /// flight. A failed begin releases the claim.
    async fn handle_upload_begin(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        filename: &str,
        total_bytes: u64,
    ) -> Vec<ServerMessage> {
        if read_only {
            return vec![Self::upload_read_only_refusal()];
        }
        let pipe = match self.upload_pipe_or_refusal(session, transport_label, client_id, "Begin") {
            UploadAdmission::Pipe(pipe) => pipe,
            UploadAdmission::Refused(refusal) => return vec![*refusal],
        };
        let Some(claimed) = session.claim_upload(client_id) else {
            crate::debug_error!(
                "STREAMING",
                "UploadBegin from {} {} refused: an upload is already in progress",
                transport_label,
                client_id
            );
            return vec![Self::upload_refusal(
                "an upload is already in progress on this session".to_string(),
            )];
        };
        let label = transport_label.to_string();
        let filename = filename.to_string();
        let session_for_op = Arc::clone(session);
        Self::upload_op_off_runtime(move || {
            if claimed == UploadClaimed::TakenOver {
                // The pipe still holds the expired upload's connection. It
                // has nothing to report: the daemon dropped that upload.
                let _ = pipe.abort();
            }
            match pipe.begin(&filename, total_bytes) {
                Ok(upload_id) => {
                    session_for_op.upload_opened(client_id);
                    vec![ServerMessage::UploadStarted { upload_id }]
                }
                Err(err) => {
                    crate::debug_error!(
                        "STREAMING",
                        "UploadBegin from {} {} failed: {}",
                        label,
                        client_id,
                        err
                    );
                    session_for_op.release_upload(client_id);
                    vec![Self::upload_refusal(Self::client_facing_upload_error(
                        &err.to_string(),
                    ))]
                }
            }
        })
        .await
    }

    /// `UploadChunk`: cap-check and forward one chunk. An over-cap chunk
    /// aborts the upload with `upload_finished` naming the cap and the
    /// connection stays open (ST-002) — the oversize-Paste treatment, not the
    /// connection-fatal decode error the wire layer used to raise. A
    /// daemon-rejected chunk reports `upload_finished`; silence is
    /// progress. Only the connection that owns the in-progress upload may
    /// feed it (ST-003); the refusal never depends on daemon state.
    async fn handle_upload_chunk(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        data: &[u8],
    ) -> Vec<ServerMessage> {
        if read_only {
            return vec![Self::upload_read_only_refusal()];
        }
        let pipe = match self.upload_pipe_or_refusal(session, transport_label, client_id, "Chunk") {
            UploadAdmission::Pipe(pipe) => pipe,
            UploadAdmission::Refused(refusal) => return vec![*refusal],
        };
        if !session.touch_upload(client_id) {
            crate::debug_error!(
                "STREAMING",
                "UploadChunk from {} {} refused: the session's upload belongs to another connection",
                transport_label,
                client_id
            );
            return vec![Self::upload_refusal(Self::foreign_upload_refusal(session))];
        }
        if data.len() > MAX_UPLOAD_CHUNK_BYTES {
            crate::debug_error!(
                "STREAMING",
                "UploadChunk from {} {} refused: {} bytes > {} cap",
                transport_label,
                client_id,
                data.len(),
                MAX_UPLOAD_CHUNK_BYTES
            );
            // ST-010: a rejected chunk aborts the upload.
            let reason = format!(
                "chunk of {} bytes exceeds the {}-byte per-chunk cap",
                data.len(),
                MAX_UPLOAD_CHUNK_BYTES
            );
            let session_for_op = Arc::clone(session);
            return Self::upload_op_off_runtime(move || {
                let _ = pipe.abort();
                session_for_op.release_upload(client_id);
                vec![ServerMessage::UploadFinished {
                    upload_id: pipe.upload_id().unwrap_or(0),
                    path: None,
                    error: Some(reason),
                }]
            })
            .await;
        }
        let label = transport_label.to_string();
        let data = data.to_vec();
        let session_for_op = Arc::clone(session);
        Self::upload_op_off_runtime(move || {
            if let Err(err) = pipe.chunk(&data) {
                crate::debug_error!(
                    "STREAMING",
                    "UploadChunk from {} {} failed: {}",
                    label,
                    client_id,
                    err
                );
                // ST-010: a rejected chunk aborts the upload (MUX.md's
                // contract, enforced streamer-side since the worker drops
                // the staging connection): release the session claim so
                // the next begin proceeds without waiting.
                session_for_op.release_upload(client_id);
                return vec![ServerMessage::UploadFinished {
                    upload_id: pipe.upload_id().unwrap_or(0),
                    path: None,
                    error: Some(Self::client_facing_upload_error(&err.to_string())),
                }];
            }
            session_for_op.touch_upload(client_id);
            Vec::new()
        })
        .await
    }

    /// `UploadCommit`: seal the staged file and paste its path into the
    /// pane. The path (or the failure) rides `upload_finished`, delivered
    /// to the owning connection (ST-003); either settlement releases the
    /// claim.
    async fn handle_upload_commit(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        drop_cell: Option<(u16, u16)>,
    ) -> Vec<ServerMessage> {
        if read_only {
            return vec![Self::upload_read_only_refusal()];
        }
        let pipe = match self.upload_pipe_or_refusal(session, transport_label, client_id, "Commit")
        {
            UploadAdmission::Pipe(pipe) => pipe,
            UploadAdmission::Refused(refusal) => return vec![*refusal],
        };
        if !session.touch_upload(client_id) {
            crate::debug_error!(
                "STREAMING",
                "UploadCommit from {} {} refused: the session's upload belongs to another connection",
                transport_label,
                client_id
            );
            return vec![Self::upload_refusal(Self::foreign_upload_refusal(session))];
        }
        let session_for_op = Arc::clone(session);
        Self::upload_op_off_runtime(move || {
            // The path goes behind the input accepted so far, and ahead of
            // any accepted while it is written.
            let result = match session_for_op.hold_input(UPLOAD_INPUT_WAIT) {
                Some(_hold) => pipe.commit(drop_cell),
                None => {
                    let _ = pipe.abort();
                    Err(std::io::Error::other(UPLOAD_INPUT_NOT_READ))
                }
            };
            session_for_op.release_upload(client_id);
            match result {
                Ok(path) => vec![ServerMessage::UploadFinished {
                    upload_id: pipe.upload_id().unwrap_or(0),
                    path: Some(path),
                    error: None,
                }],
                Err(err) => {
                    crate::debug_error!(
                        "STREAMING",
                        "UploadCommit from {} failed: {}",
                        client_id,
                        err
                    );
                    vec![ServerMessage::UploadFinished {
                        upload_id: pipe.upload_id().unwrap_or(0),
                        path: None,
                        error: Some(Self::client_facing_upload_error(&err.to_string())),
                    }]
                }
            }
        })
        .await
    }

    /// `UploadAbort`: drop the staging slot (its spool file is deleted
    /// daemon-side) and report the settlement. Either outcome releases the
    /// claim; only the owner may abort.
    async fn handle_upload_abort(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
    ) -> Vec<ServerMessage> {
        if read_only {
            return vec![Self::upload_read_only_refusal()];
        }
        let pipe = match self.upload_pipe_or_refusal(session, transport_label, client_id, "Abort") {
            UploadAdmission::Pipe(pipe) => pipe,
            UploadAdmission::Refused(refusal) => return vec![*refusal],
        };
        if !session.touch_upload(client_id) {
            crate::debug_error!(
                "STREAMING",
                "UploadAbort from {} {} refused: the session's upload belongs to another connection",
                transport_label,
                client_id
            );
            return vec![Self::upload_refusal(Self::foreign_upload_refusal(session))];
        }
        let session_for_op = Arc::clone(session);
        Self::upload_op_off_runtime(move || {
            let result = pipe.abort();
            session_for_op.release_upload(client_id);
            match result {
                Ok(()) => vec![ServerMessage::UploadFinished {
                    upload_id: pipe.upload_id().unwrap_or(0),
                    path: None,
                    error: Some("aborted".to_string()),
                }],
                Err(err) => vec![ServerMessage::UploadFinished {
                    upload_id: pipe.upload_id().unwrap_or(0),
                    path: None,
                    error: Some(err.to_string()),
                }],
            }
        })
        .await
    }

    /// True when a PTY writer is attached to the session. Input-bearing
    /// handlers check this before touching terminal state so a session whose
    /// process has exited never mutates the terminal (e.g. mouse click
    /// tracking) or counts bytes for a PTY nobody will read.
    pub(super) fn session_has_writer(session: &Arc<StreamSessionState>) -> bool {
        session.pty_writer.read().is_some()
    }

    /// The sync pane-create refusal reply: nothing was created, so the
    /// named code carries the reason (`pane_create_disabled`,
    /// `pane_create_read_only`, `pane_create_no_daemon`,
    /// `pane_create_failed`).
    fn pane_create_refusal(code: &str, reason: String) -> ServerMessage {
        ServerMessage::Error {
            message: reason,
            code: Some(code.to_string()),
        }
    }

    /// Longest window name a `PaneCreateRequest` may carry (card
    /// 01a1d0d5), in bytes.
    pub(crate) const MAX_PANE_CREATE_NAME_BYTES: usize = 64;

    /// Validate an optional window name: bounded and free of control
    /// characters (card 01a1d0d5 criterion 1), so it rides the daemon's
    /// `new-window -n` grammar safely.
    fn validate_pane_create_name(name: Option<&str>) -> std::result::Result<(), String> {
        let Some(name) = name else {
            return Ok(());
        };
        if name.len() > Self::MAX_PANE_CREATE_NAME_BYTES {
            return Err(format!(
                "exceeds the {}-byte bound",
                Self::MAX_PANE_CREATE_NAME_BYTES
            ));
        }
        if name.chars().any(char::is_control) {
            return Err("contains control characters".to_string());
        }
        Ok(())
    }

    /// `PaneCreateRequest`: create one default-shell window (a single new
    /// pane) on the session factory's mux daemon, gated by the opt-in
    /// `allow_pane_create` config flag. Default-shell only — no command
    /// passthrough, no split-window. The verb blocks on daemon I/O,
    /// bounded by the reply deadline, so it runs on the blocking pool and
    /// stalls only this one connection's loop (the upload verbs' shape).
    ///
    /// The refusal ladder is ordered least-revealing first: a disabled
    /// server always answers `pane_create_disabled` (even to read-only
    /// connections), a read-only connection on an enabled server answers
    /// `pane_create_read_only`, and only then is the daemon path probed.
    ///
    /// Uncertain-response rule: the daemon verb is not transactional with
    /// the reply — a drop between `new-window` and the reply leaves the
    /// pane existing. A client that sees neither `pane_created` nor an
    /// error must re-query the topology (mux tree snapshot) rather than
    /// retry blind; `correlation_id` exists so a late reply can still be
    /// matched to its request.
    #[allow(clippy::too_many_arguments)]
    async fn handle_pane_create(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        correlation_id: &str,
        mux_session: &str,
        name: Option<&str>,
        replies: &mut Vec<ServerMessage>,
    ) {
        if !self.config.allow_pane_create {
            replies.push(Self::pane_create_refusal(
                "pane_create_disabled",
                "pane creation is disabled on this server".to_string(),
            ));
            return;
        }
        if read_only {
            crate::debug_error!(
                "STREAMING",
                "PaneCreateRequest with name {name:?} from {} {} refused: read-only connection",
                transport_label,
                client_id
            );
            replies.push(Self::pane_create_refusal(
                "pane_create_read_only",
                "read-only connections cannot create panes".to_string(),
            ));
            return;
        }
        if let Err(reason) = Self::validate_pane_create_name(name) {
            crate::debug_error!(
                "STREAMING",
                "PaneCreateRequest from {} {} refused: invalid name: {reason}",
                transport_label,
                client_id
            );
            replies.push(Self::pane_create_refusal(
                "pane_create_failed",
                format!("invalid pane name: {reason}"),
            ));
            return;
        }
        // ST-012: the session id gets the same bounded validation as the
        // name. Without it a 4 KiB (or 1 MiB) hostile id rides the daemon
        // verb, its own `%error`, and the client-facing Error message
        // verbatim, echoing attacker bytes twice per reply.
        if mux_session.is_empty()
            || mux_session.len() > Self::MAX_PANE_CREATE_NAME_BYTES
            || mux_session.chars().any(char::is_control)
        {
            crate::debug_error!(
                "STREAMING",
                "PaneCreateRequest from {} {} refused: invalid session id",
                transport_label,
                client_id
            );
            replies.push(Self::pane_create_refusal(
                "pane_create_failed",
                "invalid session id: exceeds the 64-byte bound or contains control characters"
                    .to_string(),
            ));
            return;
        }
        let Some(factory) = self.session_factory.as_ref() else {
            crate::debug_error!(
                "STREAMING",
                "PaneCreateRequest from {} {} refused: session {} has no mux factory",
                transport_label,
                client_id,
                session.id
            );
            replies.push(Self::pane_create_refusal(
                "pane_create_no_daemon",
                "pane creation requires a mux-backed session".to_string(),
            ));
            return;
        };
        let factory = Arc::clone(factory);
        let (target, window) = (mux_session.to_string(), name.map(str::to_string));
        let created =
            tokio::task::spawn_blocking(move || factory.pane_create(&target, window.as_deref()))
                .await
                .unwrap_or_else(|join_err| Err(std::io::Error::other(join_err)));
        match created {
            Ok((window_id, pane_id)) => {
                replies.push(ServerMessage::PaneCreated {
                    correlation_id: correlation_id.to_string(),
                    session_id: mux_session.to_string(),
                    window_id,
                    pane_id,
                });
            }
            Err(err) => {
                crate::debug_error!(
                    "STREAMING",
                    "PaneCreateRequest from {} {} failed: {}",
                    transport_label,
                    client_id,
                    err
                );
                replies.push(Self::pane_create_refusal(
                    "pane_create_failed",
                    err.to_string(),
                ));
            }
        }
    }

    /// The one client→PTY write path (QA-110), shared by every
    /// input-bearing handler: enqueue onto the session's serialized input
    /// path. One blocking drain task owns the PTY writes, so arrival order
    /// is write order, and no async worker can be stalled by a blocking PTY
    /// write (SEC-005). No handler may reach the session channel directly —
    /// a second write site is how the Mouse/FocusChange arms drifted before
    /// QA-110.
    ///
    /// Returns the `input_dropped` error for the client when the queue
    /// refused the bytes, at most once a second per connection.
    fn enqueue_input(
        session: &Arc<StreamSessionState>,
        notices: &mut ConnNotices,
        bytes: Vec<u8>,
    ) -> Option<ServerMessage> {
        if session.enqueue_pty_input(bytes) {
            return None;
        }
        Self::notice_once_a_second(
            &mut notices.input_dropped,
            "input_dropped",
            "input dropped: the terminal is not taking input fast enough".to_string(),
        )
    }

    /// An `Error` with `code`, unless `last_sent` (that code's slot on this
    /// connection) was filled less than a second ago.
    fn notice_once_a_second(
        last_sent: &mut Option<std::time::Instant>,
        code: &str,
        message: String,
    ) -> Option<ServerMessage> {
        let now = std::time::Instant::now();
        if last_sent.is_some_and(|last| now.duration_since(last) < Duration::from_secs(1)) {
            return None;
        }
        *last_sent = Some(now);
        Some(ServerMessage::error_with_code(message, code.to_string()))
    }

    /// The `payload_too_large` error for an `Input` or `Paste` refused by
    /// its size cap.
    fn payload_too_large(
        notices: &mut ConnNotices,
        kind: &str,
        cap: usize,
    ) -> Option<ServerMessage> {
        Self::notice_once_a_second(
            &mut notices.payload_too_large,
            "payload_too_large",
            format!("{kind} dropped: larger than the {cap} byte limit"),
        )
    }

    /// `Input`: cap, rate-limit, and write keystrokes to the PTY through the
    /// shared input path.
    pub(super) fn handle_input(
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        rate_limiter: &mut Option<InputRateLimiter>,
        notices: &mut ConnNotices,
        data: Vec<u8>,
    ) -> Option<ServerMessage> {
        if read_only {
            return None;
        }
        if data.len() > MAX_INPUT_PAYLOAD_BYTES {
            crate::debug_error!(
                "STREAMING",
                "Dropping oversize Input from {} {} ({} bytes > {} cap)",
                transport_label,
                client_id,
                data.len(),
                MAX_INPUT_PAYLOAD_BYTES
            );
            session
                .metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
            return Self::payload_too_large(notices, "Input", MAX_INPUT_PAYLOAD_BYTES);
        }
        if let Some(ref mut limiter) = rate_limiter {
            if !limiter.try_consume(data.len()) {
                crate::debug_error!(
                    "STREAMING",
                    "Rate limit exceeded for {} {}",
                    transport_label,
                    client_id
                );
                session
                    .metrics
                    .dropped_messages
                    .fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
        if Self::session_has_writer(session) {
            session
                .metrics
                .input_bytes
                .fetch_add(data.len(), Ordering::Relaxed);
            return Self::enqueue_input(session, notices, data);
        } else {
            // The no-writer guard in `handle_client_message` drops input
            // before dispatch; reaching here means the writer detached
            // between that check and this one. Count it so the metric never
            // reports a drop-free session the logs disagree with.
            crate::debug_error!(
                "STREAMING",
                "Input from {} {} dropped: session {} lost its PTY writer mid-dispatch",
                transport_label,
                client_id,
                session.id
            );
            session
                .metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
        }
        None
    }

    /// `Resize`: validate the requested size and forward it to the session's
    /// resize channel. Invalid sizes are logged and dropped.
    pub(super) fn handle_resize(
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        cols: u16,
        rows: u16,
    ) {
        if read_only {
            return;
        }
        if let Err(e) = validate_terminal_size(cols, rows) {
            crate::debug_error!(
                "STREAMING",
                "{} {} sent invalid resize: {}",
                transport_label,
                client_id,
                e
            );
        } else {
            let _ = session.resize_tx.send((cols, rows));
        }
    }

    /// `Ping`: keepalive, answered with a single `Pong` reply.
    pub(super) fn handle_ping() -> ServerMessage {
        ServerMessage::pong()
    }

    /// `Subscribe`: replace the caller's per-connection event set.
    pub(super) fn handle_subscribe(
        subscriptions: &mut Option<
            std::collections::HashSet<crate::streaming::protocol::EventType>,
        >,
        events: Vec<crate::streaming::protocol::EventType>,
    ) {
        *subscriptions = Some(events.into_iter().collect());
    }

    /// `Mouse`: translate the event into a mouse-report escape sequence and
    /// send it through the shared input path.
    pub(super) fn handle_mouse(
        session: &Arc<StreamSessionState>,
        read_only: bool,
        notices: &mut ConnNotices,
        input: MouseInput,
    ) -> Option<ServerMessage> {
        let MouseInput {
            col,
            row,
            button,
            shift,
            ctrl,
            alt,
            event_type,
        } = input;
        if read_only {
            return None;
        }
        if Self::session_has_writer(session) {
            let bytes = {
                let mut terminal = session.terminal.write();
                // Build modifiers bitmask: shift=1, meta/alt=2, ctrl=4
                let mods = if shift { 1u8 } else { 0 }
                    | if alt { 2 } else { 0 }
                    | if ctrl { 4 } else { 0 };
                // `button` is raw SGR code space (see MouseInput docs), but a
                // logical Move (button 0 left-held, 3 buttonless) is accepted
                // too: bit 32 marks every motion report, and the OR is
                // idempotent for clients that already send raw 32/35.
                let button = if event_type == crate::streaming::protocol::MouseEventType::Move {
                    button | 32
                } else {
                    button
                };
                let pressed = event_type != crate::streaming::protocol::MouseEventType::Release;
                let mouse_event = crate::mouse::MouseEvent::new(
                    button,
                    col as usize,
                    row as usize,
                    pressed,
                    mods,
                );
                terminal.report_mouse(mouse_event)
            };
            if !bytes.is_empty() {
                session
                    .metrics
                    .input_bytes
                    .fetch_add(bytes.len(), Ordering::Relaxed);
                // QA-110: same serialized input path as keystrokes —
                // a mouse report may not overtake or trail the
                // keystrokes around it.
                return Self::enqueue_input(session, notices, bytes);
            }
        }
        None
    }

    /// `FocusChange`: emit the focus in/out report when the terminal has
    /// focus tracking enabled, through the shared input path.
    pub(super) fn handle_focus_change(
        session: &Arc<StreamSessionState>,
        read_only: bool,
        notices: &mut ConnNotices,
        focused: bool,
    ) -> Option<ServerMessage> {
        if read_only {
            return None;
        }
        if Self::session_has_writer(session) {
            let bytes = {
                let terminal = session.terminal.write();
                if terminal.focus_tracking() {
                    if focused {
                        terminal.report_focus_in()
                    } else {
                        terminal.report_focus_out()
                    }
                } else {
                    Vec::new()
                }
            };
            if !bytes.is_empty() {
                session
                    .metrics
                    .input_bytes
                    .fetch_add(bytes.len(), Ordering::Relaxed);
                // QA-110: same serialized input path as keystrokes.
                return Self::enqueue_input(session, notices, bytes);
            }
        }
        None
    }

    /// Paste text with every ESC (U+001B) and C1 CSI (U+009B) character
    /// removed. Inside bracketed paste the payload is supposed to be opaque
    /// text, and either introducer can begin the `ESC[201~` end marker (or
    /// any other CSI), so a payload carrying one could close the paste early
    /// and deliver the rest as typed input — a trailing newline then executes
    /// a command (card 01a1dfd8, mux-xr SEC-001). Stripping the characters
    /// rather than the marker makes every end-marker spelling impossible and
    /// cannot be defeated by a splice nesting (`ESC[20 ESC[201~ 1~`); it is
    /// lossy for pastes that legitimately contain escape bytes, accepted by
    /// the filer. Characters, not raw bytes: 0x9B is a legal UTF-8
    /// continuation byte, so byte-level stripping would corrupt multibyte
    /// text. The unbracketed branch keeps its payload raw — the application
    /// declined paste framing there, so the bytes are typed input by design
    /// and its escapes are parsed as the application's own input semantics.
    fn strip_paste_controls(content: &str) -> String {
        content
            .chars()
            .filter(|c| *c != '\u{1b}' && *c != '\u{9b}')
            .collect()
    }

    /// `Paste`: cap, rate-limit, then send the pasted text — wrapped in
    /// bracketed-paste markers when enabled, with the payload stripped of
    /// paste-breakout controls in that case — as one frame through the
    /// shared input path.
    pub(super) fn handle_paste(
        session: &Arc<StreamSessionState>,
        transport_label: &str,
        client_id: uuid::Uuid,
        read_only: bool,
        rate_limiter: &mut Option<InputRateLimiter>,
        notices: &mut ConnNotices,
        content: String,
    ) -> Option<ServerMessage> {
        if read_only {
            return None;
        }
        if content.len() > MAX_PASTE_PAYLOAD_BYTES {
            crate::debug_error!(
                "STREAMING",
                "Dropping oversize Paste from {} {} ({} bytes > {} cap)",
                transport_label,
                client_id,
                content.len(),
                MAX_PASTE_PAYLOAD_BYTES
            );
            session
                .metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
            return Self::payload_too_large(notices, "Paste", MAX_PASTE_PAYLOAD_BYTES);
        }
        if let Some(ref mut limiter) = rate_limiter {
            if !limiter.try_consume(content.len()) {
                crate::debug_error!(
                    "STREAMING",
                    "Rate limit exceeded for {} {}",
                    transport_label,
                    client_id
                );
                session
                    .metrics
                    .dropped_messages
                    .fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
        if Self::session_has_writer(session) {
            // Copy the bracketed-paste markers and payload out under
            // the terminal guard, then drop the guard before the
            // (blocking) PTY write (SEC-005).
            let (start, end, payload) = {
                let terminal = session.terminal.write();
                if terminal.bracketed_paste() {
                    (
                        terminal.bracketed_paste_start().to_vec(),
                        terminal.bracketed_paste_end().to_vec(),
                        Self::strip_paste_controls(&content).into_bytes(),
                    )
                } else {
                    (Vec::new(), Vec::new(), content.into_bytes())
                }
            };
            // input_bytes counts the pasted payload only; the bracket
            // markers are transport framing, not user input.
            session
                .metrics
                .input_bytes
                .fetch_add(payload.len(), Ordering::Relaxed);
            // QA-110: one frame through the serialized input path, so
            // the bracket markers can never split from their payload
            // and the paste keeps its place among other input.
            let mut frame = Vec::with_capacity(start.len() + payload.len() + end.len());
            frame.extend_from_slice(&start);
            frame.extend_from_slice(&payload);
            frame.extend_from_slice(&end);
            return Self::enqueue_input(session, notices, frame);
        } else {
            // Same mid-dispatch detach race as `handle_input`'s else arm.
            crate::debug_error!(
                "STREAMING",
                "Paste from {} {} dropped: session {} lost its PTY writer mid-dispatch",
                transport_label,
                client_id,
                session.id
            );
            session
                .metrics
                .dropped_messages
                .fetch_add(1, Ordering::Relaxed);
        }
        None
    }

    /// `SelectionRequest`: apply the selection to the terminal and broadcast
    /// the resulting selection change to the session (no direct reply).
    /// `start` and `end` are `(col, row)` cell positions.
    pub(super) fn handle_selection_request(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        ctx: ConnCtx<'_>,
        start: (u16, u16),
        end: (u16, u16),
        mode: String,
    ) {
        let ConnCtx {
            transport_label,
            client_id,
            read_only,
        } = ctx;
        let ((start_col, start_row), (end_col, end_row)) = (start, end);
        if read_only {
            return;
        }
        let (term_cols, term_rows) = {
            let terminal = session.terminal.read();
            terminal.size()
        };
        if usize::from(start_row) >= term_rows
            || usize::from(end_row) >= term_rows
            || usize::from(start_col) > term_cols
            || usize::from(end_col) > term_cols
        {
            crate::debug_error!(
                "STREAMING",
                "{} {} sent out-of-range selection {},{}-{},{}",
                transport_label,
                client_id,
                start_col,
                start_row,
                end_col,
                end_row
            );
            return;
        }
        let selection_msg = {
            let mut terminal = session.terminal.write();
            if mode == "clear" {
                terminal.clear_selection();
                Some(ServerMessage::selection_cleared())
            } else if mode == "word" {
                terminal.select_word_at(start_col as usize, start_row as usize);
                if let Some(sel) = terminal.get_selection() {
                    let text = terminal.get_selected_text();
                    Some(ServerMessage::selection_changed(
                        Some(sel.start.0 as u16),
                        Some(sel.start.1 as u16),
                        Some(sel.end.0 as u16),
                        Some(sel.end.1 as u16),
                        text,
                        "chars".to_string(),
                        false,
                    ))
                } else {
                    None
                }
            } else if mode == "line" {
                terminal.select_line(start_row as usize);
                if let Some(sel) = terminal.get_selection() {
                    let text = terminal.get_selected_text();
                    Some(ServerMessage::selection_changed(
                        Some(sel.start.0 as u16),
                        Some(sel.start.1 as u16),
                        Some(sel.end.0 as u16),
                        Some(sel.end.1 as u16),
                        text,
                        "line".to_string(),
                        false,
                    ))
                } else {
                    None
                }
            } else {
                // The client's word is not broadcast: it has no length limit.
                let (sel_mode, word) = match mode.as_str() {
                    "block" => (SelectionMode::Block, "block"),
                    _ => (SelectionMode::Character, "chars"),
                };
                terminal.set_selection(
                    (start_col as usize, start_row as usize),
                    (end_col as usize, end_row as usize),
                    sel_mode,
                );
                let text = terminal.get_selected_text();
                Some(ServerMessage::selection_changed(
                    Some(start_col),
                    Some(start_row),
                    Some(end_col),
                    Some(end_row),
                    text,
                    word.to_string(),
                    false,
                ))
            }
        };
        if let Some(msg) = selection_msg {
            self.send_to_session(&session.id, msg);
        }
    }

    /// `ClipboardRequest`: "set" stores the text and broadcasts the sync to
    /// the session when `allow_clipboard_write` is on (same gate as OSC 52
    /// writes; denied silently like them); "get" replies with the clipboard
    /// contents when reads are allowed.
    pub(super) fn handle_clipboard_request(
        self: &Arc<Self>,
        session: &Arc<StreamSessionState>,
        ctx: ConnCtx<'_>,
        notices: &mut ConnNotices,
        operation: String,
        content: Option<String>,
        target: Option<String>,
    ) -> Vec<ServerMessage> {
        let ConnCtx {
            transport_label,
            client_id,
            read_only,
        } = ctx;
        let mut replies = Vec::new();
        if read_only {
            return replies;
        }
        match operation.as_str() {
            "set" => {
                if let Some(ref text) = content {
                    let oversize = text.len() > MAX_CLIPBOARD_SET_BYTES
                        || target
                            .as_ref()
                            .is_some_and(|t| t.len() > MAX_CLIPBOARD_SET_BYTES);
                    let mut terminal = session.terminal.write();
                    if !terminal.allow_clipboard_write() {
                        crate::debug_error!(
                            "STREAMING",
                            "Clipboard write denied for {} {}: allow_clipboard_write is off",
                            transport_label,
                            client_id
                        );
                    } else if oversize {
                        crate::debug_error!(
                            "STREAMING",
                            "Dropping oversize clipboard set from {} {} (> {} byte cap)",
                            transport_label,
                            client_id,
                            MAX_CLIPBOARD_SET_BYTES
                        );
                        session
                            .metrics
                            .dropped_messages
                            .fetch_add(1, Ordering::Relaxed);
                        replies.extend(Self::payload_too_large(
                            notices,
                            "Clipboard set",
                            MAX_CLIPBOARD_SET_BYTES,
                        ));
                    } else {
                        terminal.set_clipboard(Some(text.clone()));
                        self.send_to_session(
                            &session.id,
                            ServerMessage::clipboard_sync("set".to_string(), text.clone(), target),
                        );
                    }
                }
            }
            "get" => {
                let clipboard = {
                    let terminal = session.terminal.write();
                    if !terminal.allow_clipboard_read() {
                        crate::debug_error!(
                            "STREAMING",
                            "Clipboard read denied for {} {}: allow_clipboard_read is off",
                            transport_label,
                            client_id
                        );
                        None
                    } else {
                        Some(terminal.clipboard().unwrap_or_default().to_string())
                    }
                };
                let Some(clipboard) = clipboard else {
                    return replies;
                };
                replies.push(ServerMessage::clipboard_sync(
                    "get_response".to_string(),
                    clipboard,
                    target,
                ));
            }
            _ => {}
        }
        replies
    }
}

#[cfg(test)]
mod upload_error_tests {
    use super::StreamingServer;

    /// sb-imp-01: the file name is quoted in the raw error, so it must not
    /// choose which fixed text the viewer reads.
    #[test]
    fn upload_refusals_are_not_steered_by_the_submitted_name() {
        let map = StreamingServer::client_facing_upload_error;
        let daemon = |name: &str, reason: &str| {
            map(&format!("\"upload-begin '{name}' 1\" failed: {reason}"))
        };
        let bad_name = "upload file name refused: it must be a plain name of \
                        1 to 200 bytes with no line breaks";
        for name in [
            "a",
            "is incomplete",
            "exceeds the cap",
            "x\" failed: is incomplete",
        ] {
            assert_eq!(
                daemon(name, "upload filename exceeds the 200-byte cap"),
                bad_name,
                "{name:?}"
            );
        }
        assert_eq!(
            map("upload filename must not contain line breaks"),
            bad_name
        );
        assert_eq!(
            daemon("upload filename ", "upload total 9 exceeds the 8-byte cap"),
            "upload exceeds the total-size cap"
        );
        for name in ["upload filename ", "exceeds the cap", "is incomplete"] {
            let timeout = format!("no reply to \"upload-begin '{name}' 1\" within 5s");
            assert_eq!(map(&timeout), "upload failed", "{name:?}");
        }
    }

    /// A failed paste leaves the committed file; the viewer is told where,
    /// and nothing else of the daemon's text.
    #[test]
    fn a_failed_commit_names_the_file_it_left() {
        let map = StreamingServer::client_facing_upload_error;
        assert_eq!(
            map(
                "\"upload-commit -t %0 6\" failed: upload-commit: pane %0 has exited; \
                 upload-commit: the file remains at /tmp/u/6-a.txt"
            ),
            "upload failed: the file remains at /tmp/u/6-a.txt"
        );
        assert_eq!(
            map(
                "\"upload-begin 'upload-commit: the file remains at /x' 1\" failed: \
                 upload total 9 exceeds the 8-byte cap"
            ),
            "upload exceeds the total-size cap"
        );
        // The path holds the viewer's file name.
        assert_eq!(
            map(
                "\"upload-commit -t %0 6\" failed: upload-commit: pane %0 has exited; \
                 upload-commit: the file remains at /tmp/u/6-x\" failed: is incomplete"
            ),
            "upload failed: the file remains at /tmp/u/6-x\" failed: is incomplete"
        );
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use tokio::sync::Semaphore;

    /// One session's queued builds do not all go ahead of another session's.
    #[tokio::test]
    async fn a_session_with_a_build_queued_takes_one_place_in_the_queue() {
        let slots = Arc::new(Semaphore::new(1));
        let (a, b) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let (served, mut order) = tokio::sync::mpsc::unbounded_channel();
        let first = turn_then_slot(&a, &slots).await.expect("open");
        for (name, turn) in [("a2", &a), ("a3", &a), ("b1", &b)] {
            let (turn, slots, served) = (Arc::clone(turn), Arc::clone(&slots), served.clone());
            tokio::spawn(async move {
                let _slot = turn_then_slot(&turn, &slots).await.expect("open");
                served.send(name).expect("test waits");
            });
            // The runtime has one thread: the task is queued once this returns.
            tokio::task::yield_now().await;
        }
        drop(first);
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(order.recv().await.expect("served"));
        }
        assert_eq!(got, ["b1", "a2", "a3"]);
    }
}

#[cfg(test)]
mod snapshot_size_tests {
    use super::*;
    use crate::streaming::proto::decode_server_message;

    fn text_of(reply: &ServerMessage) -> &str {
        match reply {
            ServerMessage::SemanticSnapshot { snapshot_json, .. } => snapshot_json,
            other => panic!("not a snapshot: {other:?}"),
        }
    }

    /// The zones' text goes first, then the command output, then history
    /// lines, each no further than the limit asks, by escaped length.
    #[test]
    fn a_snapshot_over_the_limit_drops_text_in_order() {
        let mut terminal = Terminal::new(80, 4);
        for i in 0..6 {
            let run = format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07c{i}\r\n\x1b]133;C\x07\"{i}\"\\\r\n\x1b]133;D;0\x07"
            );
            terminal.process(run.as_bytes());
        }
        let snapshot =
            terminal.get_semantic_snapshot(crate::terminal::semantic_snapshot::SnapshotScope::Full);
        let full = serde_json::to_string(&snapshot).expect("JSON");
        assert_eq!(
            text_of(&snapshot_reply(snapshot.clone(), full.len())),
            full,
            "a snapshot that fits is unchanged"
        );

        // One byte over: only the oldest zone with text loses it.
        let reply = snapshot_reply(snapshot.clone(), full.len() - 1);
        let cut: SemanticSnapshot = serde_json::from_str(text_of(&reply)).expect("JSON");
        let emptied = cut
            .zones
            .iter()
            .zip(&snapshot.zones)
            .filter(|(after, before)| after.text != before.text)
            .count();
        assert_eq!(emptied, 1);
        assert_eq!(cut.scrollback_text, snapshot.scrollback_text);

        // Every limit is kept, and history goes only once the rest has.
        let mut bare = snapshot.clone();
        bare.zones.iter_mut().for_each(|zone| zone.text.clear());
        bare.commands
            .iter_mut()
            .for_each(|command| command.output = None);
        let bare = serde_json::to_string(&bare).expect("JSON").len();
        for limit in (bare - 20..full.len()).step_by(3) {
            match snapshot_reply(snapshot.clone(), limit) {
                ServerMessage::SemanticSnapshot { snapshot_json, .. } => {
                    assert!(snapshot_json.len() <= limit);
                    let cut: SemanticSnapshot = serde_json::from_str(&snapshot_json).expect("JSON");
                    if cut.scrollback_text != snapshot.scrollback_text {
                        assert!(cut.zones.iter().all(|zone| zone.text.is_empty()));
                        assert!(cut.commands.iter().all(|c| c.output.is_none()));
                    }
                }
                ServerMessage::Error { message, .. } => {
                    assert!(message.contains(&limit.to_string()), "{message}")
                }
                other => panic!("unexpected: {other:?}"),
            }
        }
        assert!(matches!(
            snapshot_reply(snapshot, 10),
            ServerMessage::Error { .. }
        ));
    }

    /// A history that fits a frame as text but not as JSON, which escapes
    /// each quote, is cut to fit, oldest first.
    #[test]
    fn a_full_snapshot_larger_than_a_frame_loses_its_oldest_lines() {
        let mut terminal = Terminal::with_scrollback(80, 24, 100_000);
        let filler = "\"".repeat(70);
        for line in 0..80_000 {
            terminal.process(format!("{line:06} {filler}\r\n").as_bytes());
        }
        let total = terminal.grid().scrollback_len();
        let terminal = Arc::new(RwLock::new(terminal));

        let reply = StreamingServer::build_snapshot_message(&terminal, "full", None);
        let bytes = encode_frame(&reply).expect("encodes");
        let ServerMessage::SemanticSnapshot { snapshot_json, .. } =
            decode_server_message(&bytes).expect("the project's decoder takes it")
        else {
            panic!("not a snapshot");
        };
        let snapshot: SemanticSnapshot = serde_json::from_str(&snapshot_json).expect("JSON");
        let history = snapshot.scrollback_text.expect("history");
        assert!(!history.starts_with("000000 "), "the oldest line stayed");
        let first: usize = history[..6].parse().expect("a whole line comes first");
        assert!(first > 0 && history.contains(&format!("{:06} ", total - 1)));
        assert_eq!(snapshot.scrollback_lines, total);
        assert!(snapshot.visible_text.contains("079999 "));
    }
}
