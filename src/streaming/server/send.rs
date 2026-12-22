//! The `send_*` broadcast API embedders call, and `shutdown`.

use super::*;

/// Refuse a chunk whose frame no client could decode. The margin covers the
/// frame's own fields and the text the broadcaster may batch ahead of it.
fn check_output_size(data: &str) -> Result<()> {
    let limit = crate::streaming::proto::MAX_DECOMPRESSED_SIZE - 64 * 1024;
    if data.len() > limit {
        return Err(StreamingError::InvalidMessage(format!(
            "output chunk of {} bytes exceeds the {limit} byte limit; send it in pieces",
            data.len()
        )));
    }
    Ok(())
}

impl StreamingServer {
    /// Send terminal output to all connected clients.
    ///
    /// A full output queue is an error, not a silent drop (QA-004): the
    /// chunk never reached any client, so the caller learns the loss and
    /// can apply backpressure — slow the producing PTY reader, or retry.
    /// The legacy drop-and-count behavior is [`Self::send_output_lossy`];
    /// to wait for capacity instead, [`Self::send_output_blocking`].
    pub fn send_output(&self, data: String) -> Result<()> {
        check_output_size(&data)?;
        let Some(session) = self.default_session() else {
            return Err(StreamingError::ServerError(
                "No default session".to_string(),
            ));
        };
        match session.output_tx.try_send(OutputChunk::plain(data)) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                session
                    .metrics
                    .dropped_messages
                    .fetch_add(1, Ordering::Relaxed);
                Err(StreamingError::ServerError(
                    "output queue full: terminal output chunk dropped before any client received it"
                        .to_string(),
                ))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(StreamingError::ServerError(
                "Output channel closed".to_string(),
            )),
        }
    }

    /// Send terminal output, waiting for queue capacity instead of
    /// failing on a full queue — the backpressure path for embedders
    /// whose producer thread can block. Panics when called from an async
    /// context (tokio's `blocking_send`); call it from a dedicated
    /// reader thread, the way the PTY producer runs.
    pub fn send_output_blocking(&self, data: String) -> Result<()> {
        check_output_size(&data)?;
        let Some(session) = self.default_session() else {
            return Err(StreamingError::ServerError(
                "No default session".to_string(),
            ));
        };
        session
            .output_tx
            .blocking_send(OutputChunk::plain(data))
            .map_err(|_| StreamingError::ServerError("Output channel closed".to_string()))
    }

    /// Send terminal output with the legacy drop-and-count behavior: a
    /// full queue drops the chunk, bumps the `dropped_messages` metric,
    /// and the call still reports success. Opt-in for embedders that
    /// accept output loss under backpressure; prefer [`Self::send_output`]
    /// so a drop is at least observable.
    pub fn send_output_lossy(&self, data: String) -> Result<()> {
        check_output_size(&data)?;
        let Some(session) = self.default_session() else {
            return Err(StreamingError::ServerError(
                "No default session".to_string(),
            ));
        };
        match session.output_tx.try_send(OutputChunk::plain(data)) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                session
                    .metrics
                    .dropped_messages
                    .fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(StreamingError::ServerError(
                "Output channel closed".to_string(),
            )),
        }
    }

    /// Send a resize event to all clients
    pub fn send_resize(&self, cols: u16, rows: u16) {
        let msg = ServerMessage::resize(cols, rows);
        self.broadcast(msg);
    }

    /// Send a title change event to all clients
    pub fn send_title(&self, title: String) {
        let msg = ServerMessage::title(title);
        self.broadcast(msg);
    }

    /// Send a bell event to all clients
    pub fn send_bell(&self) {
        let msg = ServerMessage::bell();
        self.broadcast(msg);
    }

    /// Send a CWD changed event to all clients
    pub fn send_cwd_changed(
        &self,
        old_cwd: Option<String>,
        new_cwd: String,
        hostname: Option<String>,
        username: Option<String>,
        timestamp: u64,
    ) {
        let is_local =
            par_term_emu_core::shell_integration::osc7_host_is_local(hostname.as_deref());
        let msg = ServerMessage::cwd_changed_full(
            old_cwd, new_cwd, hostname, username, timestamp, is_local,
        );
        self.broadcast(msg);
    }

    /// Send a trigger matched event to all clients
    #[allow(
        clippy::too_many_arguments,
        reason = "public API, one argument per `TriggerMatched` field mirroring `ServerMessage::trigger_matched`; a parameter struct would break embedders"
    )]
    pub fn send_trigger_matched(
        &self,
        trigger_id: u64,
        row: u16,
        col: u16,
        end_col: u16,
        text: String,
        captures: Vec<String>,
        timestamp: u64,
    ) {
        let msg = ServerMessage::trigger_matched(
            trigger_id, row, col, end_col, text, captures, timestamp,
        );
        self.broadcast(msg);
    }

    /// Send a trigger action notify event to all clients
    pub fn send_action_notify(&self, trigger_id: u64, title: String, message: String) {
        let msg = ServerMessage::action_notify(trigger_id, title, message);
        self.broadcast(msg);
    }

    /// Send a trigger action mark line event to all clients
    pub fn send_action_mark_line(
        &self,
        trigger_id: u64,
        row: u16,
        label: Option<String>,
        color: Option<(u8, u8, u8)>,
    ) {
        let msg = ServerMessage::action_mark_line(trigger_id, row, label, color);
        self.broadcast(msg);
    }

    /// Send a mode changed event to all clients
    pub fn send_mode_changed(&self, mode: String, enabled: bool) {
        let msg = ServerMessage::mode_changed(mode, enabled);
        self.broadcast(msg);
    }

    /// Send a graphics added event to all clients
    pub fn send_graphics_added(&self, row: u16) {
        let msg = ServerMessage::graphics_added(row);
        self.broadcast(msg);
    }

    /// Send a hyperlink added event to all clients
    pub fn send_hyperlink_added(&self, url: String, row: u16, col: u16, id: Option<String>) {
        let msg = match id {
            Some(id) => ServerMessage::hyperlink_added_with_id(url, row, col, id),
            None => ServerMessage::hyperlink_added(url, row, col),
        };
        self.broadcast(msg);
    }

    /// Send a user variable changed event to all clients
    pub fn send_user_var_changed(&self, name: String, value: String, old_value: Option<String>) {
        let msg = ServerMessage::user_var_changed_full(name, value, old_value);
        self.broadcast(msg);
    }

    /// Send a progress bar changed event to all clients
    pub fn send_progress_bar_changed(
        &self,
        action: crate::terminal::ProgressBarAction,
        id: String,
        state: Option<crate::terminal::ProgressState>,
        percent: Option<u8>,
        label: Option<String>,
    ) {
        let msg = ServerMessage::progress_bar_changed(action, id, state, percent, label);
        self.broadcast(msg);
    }

    /// Send a cursor position event to all clients
    pub fn send_cursor_position(&self, col: u16, row: u16, visible: bool) {
        let msg = ServerMessage::cursor(col, row, visible);
        self.broadcast(msg);
    }

    /// Send a badge changed event to all clients
    pub fn send_badge_changed(&self, badge: Option<String>) {
        let msg = ServerMessage::badge_changed(badge);
        self.broadcast(msg);
    }

    /// Send a pointer shape changed event to all clients
    pub fn send_pointer_shape_changed(&self, shape: Option<String>) {
        let msg = ServerMessage::pointer_shape_changed(shape);
        self.broadcast(msg);
    }

    /// Shutdown the server: stop listening, refuse new clients and end
    /// every session. A shut down server cannot be restarted.
    pub fn shutdown(&self, reason: String) {
        crate::debug_info!("STREAMING", "Shutting down server: {}", reason);
        // Set the flag before the sweep: a session loop that subscribes
        // after its session's Shutdown broadcast reads the flag instead.
        self.shutdown.send_replace(Some(reason.clone()));
        for info in self.sessions.list_sessions() {
            if let Some(session) = self.sessions.get(&info.id) {
                session.shutdown(reason.clone());
            }
        }
    }
}
