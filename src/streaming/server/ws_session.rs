//! One WebSocket client session: handshake follow-up, session binding,
//! and the bidirectional run loop (tungstenite and axum transports).

use super::messages::{encode_frames, off_runtime, snapshot_slot};
use super::*;

impl StreamingServer {
    #[cfg(test)]
    // Called by the mirror/mux-gated tests and the session-shutdown test
    // below; the sim build otherwise lints the helper as dead (same shape
    // as parse_titles_output).
    #[cfg_attr(not(feature = "mux"), allow(dead_code))]
    pub(crate) async fn handle_test_ws<S>(
        self: &Arc<Self>,
        stream: tokio_tungstenite::WebSocketStream<S>,
        params: &ConnectionParams,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        assert!(self.try_add_client());
        self.handle_ws_connection(
            stream,
            params,
            GlobalClientGuard { server: self },
            Progress::default(),
            "test",
            None,
        )
        .await
    }

    /// Run a session over an upgraded tungstenite WebSocket (plain or TLS).
    pub(super) async fn handle_ws_connection<S>(
        self: &Arc<Self>,
        mut ws_stream: tokio_tungstenite::WebSocketStream<S>,
        params: &ConnectionParams,
        global_guard: GlobalClientGuard<'_>,
        progress: Progress,
        label: &'static str,
        peer: Option<std::net::SocketAddr>,
    ) -> Result<()>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        // IMP-002: a post-upgrade refusal (unknown pane, unreachable or
        // unresponsive daemon, full session) tells the client why: one
        // short Error message, then a close frame, instead of a bare TCP
        // drop. The raw refusal stays in the server log at WARN (ST-020:
        // an expected refusal is not an operator-actionable ERROR).
        let prepared = self.prepare_ws_session(params, global_guard).await;
        let (session, _global_guard, _session_guard, read_only) = match prepared {
            Ok(prepared) => prepared,
            Err(prepare_err) => {
                use futures_util::SinkExt;
                use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
                use tokio_tungstenite::tungstenite::Message;
                let short = refusal_reason(&prepare_err);
                crate::debug_error!(
                    "STREAMING",
                    "{} session refused before the session loop: {}",
                    label,
                    prepare_err
                );
                let refusal = ServerMessage::Error {
                    message: short,
                    code: Some("session_refused".to_string()),
                };
                let linger = self
                    .send_bounded(&progress, async {
                        if let Ok(bytes) = encode_server_message(&refusal) {
                            let _ = ws_stream.send(Message::Binary(bytes.into())).await;
                        }
                        let _ = ws_stream
                            .send(Message::Close(Some(
                                tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                    code: CloseCode::Iana(1013),
                                    reason: "session refused".into(),
                                },
                            )))
                            .await;
                    })
                    .await;
                drop(ws_stream);
                Self::linger(linger).await;
                return Err(prepare_err);
            }
        };
        let client = Client::new(ws_stream, read_only);
        self.run_ws_session(client, progress, session, read_only, label, peer)
            .await
    }

    /// Common pre-loop setup shared by both tungstenite WebSocket handlers.
    ///
    /// The global client slot must already be reserved by the caller
    /// (`try_add_client` before the handshake, SEC-004) — the guard is
    /// passed in and held for the connection's lifetime. This resolves the
    /// session (off the runtime when it must be created), reserves the
    /// per-session slot (returning an RAII guard whose `Drop` releases it),
    /// and computes the read-only flag. The caller wraps the accepted stream
    /// in a `Client<S>` and hands it to `run_ws_session`.
    pub(super) async fn prepare_ws_session<'s>(
        self: &'s Arc<Self>,
        params: &ConnectionParams,
        global_guard: GlobalClientGuard<'s>,
    ) -> Result<(
        Arc<StreamSessionState>,
        GlobalClientGuard<'s>,
        SessionClientGuard,
        bool,
    )> {
        let read_only = params.readonly || params.metadata || self.config.default_read_only;
        let session = if params.metadata {
            self.metadata_session_off_runtime().await?
        } else {
            self.resolve_session_off_runtime(params).await?
        };
        let session_guard = SessionClientGuard {
            session: Arc::clone(&session),
            server: Arc::clone(self),
        };
        Ok((session, global_guard, session_guard, read_only))
    }

    /// The `?metadata=1` connection state: a factory-free session under
    /// the reserved registry id `metadata` — no pane mirror is created
    /// (and none of the daemon's sizing involves this connection). It
    /// exists only to route the metadata broadcasts (`mux_tree_snapshot`,
    /// the roster) to the client and to give the shared dispatch loop a
    /// write-refusing target; the write paths are refused by the forced
    /// read-only flag, and the tree reply reads the watcher cache
    /// directly. The state disappears with its last client
    /// (`close_on_last_disconnect`), so `/sessions` lists it only while a
    /// metadata listener is actually connected.
    async fn metadata_session_off_runtime(self: &Arc<Self>) -> Result<Arc<StreamSessionState>> {
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _lifecycle = this.session_lifecycle.lock();
            let session = match this.sessions.get(SessionRegistry::METADATA_SESSION_ID) {
                Some(session) => session,
                None => {
                    // A fresh in-memory terminal: nothing mirrors a pane,
                    // no PTY writer exists, and the idle/dead reapers
                    // treat the state like any other client-less session.
                    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
                    let session = Arc::new(StreamSessionState::new(
                        SessionRegistry::METADATA_SESSION_ID.to_string(),
                        terminal,
                        None,
                        false,
                    ));
                    let _ = this.sessions.insert(
                        SessionRegistry::METADATA_SESSION_ID.to_string(),
                        Arc::clone(&session),
                    );
                    session
                }
            };
            // Same admission accounting the factory path does: the
            // SessionClientGuard's drop pairs with it.
            if !session.try_add_client(this.config.max_clients_per_session) {
                return Err(StreamingError::MaxClientsReached);
            }
            Ok(session)
        })
        .await
        .map_err(|e| StreamingError::ServerError(format!("metadata session failed: {e}")))?
    }

    /// The one session loop for every WebSocket transport (tungstenite
    /// plain and TLS, and the axum HTTP-served route): connect and mode-sync
    /// messages, then client messages, session broadcasts and keepalive
    /// until the client leaves, then the closing handshake. Frame encoding
    /// and policy live in the [`WsTransport`]. `transport_label` is used
    /// only in debug logs so the transports remain distinguishable.
    ///
    /// Client messages are dispatched via [`Self::handle_client_message`].
    pub(super) async fn run_ws_session<T: WsTransport>(
        self: &Arc<Self>,
        transport: T,
        progress: Progress,
        session: Arc<StreamSessionState>,
        read_only: bool,
        transport_label: &'static str,
        peer: Option<std::net::SocketAddr>,
    ) -> Result<()> {
        let mut client = Bounded {
            inner: transport,
            progress,
            limit: stall::send_stall_limit(
                Keepalive::new(self.config.keepalive_interval).deadline(),
            ),
            shutdown: self.shutdown.subscribe(),
            stalled: false,
        };
        let client_id = client.id();
        struct ViewerGuard(Arc<StreamSessionState>, uuid::Uuid);
        impl Drop for ViewerGuard {
            fn drop(&mut self) {
                self.0
                    .metrics
                    .last_disconnect_time
                    .store(now_millis(), Ordering::Relaxed);
                self.0.viewer_leave(self.1);
                crate::streaming::metrics::Metrics::global().client_disconnected(&self.0.id);
            }
        }
        session.viewer_join(client_id, "web");
        let _viewer = ViewerGuard(Arc::clone(&session), client_id);

        // Reconnect heuristic: the session's previous client left within the
        // reconnect window (kanban 01a18331). The wire has no stable client
        // identity, so the session is the identity.
        let last_leave = session.metrics.last_disconnect_time.load(Ordering::Relaxed);
        let reconnect = last_leave > 0
            && now_millis().saturating_sub(last_leave)
                <= crate::streaming::metrics::RECONNECT_WINDOW_MS;
        crate::streaming::metrics::Metrics::global().client_connected(
            &session.id,
            transport_label,
            reconnect,
        );

        // Send initial connection message. The pane-create signal mirrors
        // the `handle_pane_create` refusal ladder's first two rungs: the
        // allow flag AND the writable requirement (read-only forces false).
        // It exports the whole history, so it is built and encoded off the
        // runtime. It subscribes there too, once the turn is held, so a
        // queued join collects no backlog.
        let slot = snapshot_slot(&session).await;
        let joining = Arc::clone(&session);
        let allow_pane_create = self.config.allow_pane_create;
        let built = off_runtime(slot, move || {
            let (connect, rx, cut) =
                joining.join_output(&client_id.to_string(), read_only, allow_pane_create);
            (encode_frames([connect]), rx, cut)
        });
        let Some((frames, mut output_rx, mut output_cut)) =
            built.await.filter(|(frames, ..)| !frames.is_empty())
        else {
            return Err(StreamingError::ServerError(
                "the connected message could not be built".to_string(),
            ));
        };
        for frame in frames {
            client.send_encoded(frame).await?;
        }

        // Sync terminal mode state for existing sessions
        for mode_msg in session.build_mode_sync_messages() {
            client.send(mode_msg).await?;
        }

        // The title is not part of `Connected` or of the screen restore. The
        // subscription precedes this read, so a later change is queued.
        let title = session.terminal.read().title().to_string();
        if !title.is_empty() {
            client.send(ServerMessage::title(title)).await?;
        }
        // Nor are the named progress bars.
        for bar in session.held_progress_bar_messages() {
            client.send(bar).await?;
        }

        // SEC-001: the durable per-connection record naming the peer.
        log::info!(
            "[STREAMING] WebSocket connection accepted: peer={} session={} readonly={}",
            super::http::peer_display(peer),
            session.id,
            read_only
        );
        crate::debug_info!(
            "STREAMING",
            "{} {} connected to session {} (total: {})",
            transport_label,
            client_id,
            session.id,
            self.client_count()
        );

        if let Some(status) = session.pane_size_status() {
            client.send(status).await?;
        }
        // The mirrored pane's process lifecycle, same stored-snapshot
        // ordering argument as the size status: the mirror updates its
        // state before it broadcasts a transition, so a transition this
        // send races is queued on the subscription above and corrects it.
        if let Some(process) = session.pane_process_status() {
            client.send(process).await?;
        }
        client.send(session.viewer_presence()).await?;

        // Roster snapshot. Ordering: the subscription above precedes the
        // snapshot read. The watcher updates its cache before it broadcasts
        // a delta, so any delta this snapshot misses is already queued on
        // `output_rx`, and any delta it includes is at worst replayed from
        // the queue. Deltas carry a whole entry, so apply-then-replace
        // converges on the same state.
        if let Some(roster) = self.roster_snapshot() {
            client.send(roster).await?;
        }

        // Tree snapshot, same ordering argument as the roster: the
        // subscription precedes the read, the watcher updates its cache
        // before it broadcasts, and every push is a whole replacement —
        // so a missed or replayed push converges on the same state.
        if let Some(tree) = self.tree_snapshot() {
            client.send(tree).await?;
        }

        // Setup keepalive timer
        let mut keepalive = Keepalive::new(self.config.keepalive_interval);
        // Bytes read by the last keepalive tick: a frame still arriving
        // shows only here, and no pong may go inside it.
        let mut received = client.received();
        // IMP-001: a read-only connection that sends a write-class frame is
        // told so once per connection, instead of every frame vanishing
        // silently. Input the queue refuses is reported the same way.
        let mut notices = ConnNotices::default();
        // ST-018: the RFC 6455 close status carried by the closing
        // handshake, set by the loop arm that ends the session.
        let mut close_code: Option<(u16, &'static str)> = None;
        let mut peer_closed = false;
        let mut subscriptions: Option<
            std::collections::HashSet<crate::streaming::protocol::EventType>,
        > = None;
        let mut rate_limiter = if self.config.input_rate_limit_bytes_per_sec > 0 {
            Some(InputRateLimiter::new(
                self.config.input_rate_limit_bytes_per_sec,
            ))
        } else {
            None
        };

        // Pinned outside the loop, so busy arms cannot restart its delay.
        let shutdown_backstop = async {
            self.shutdown_requested().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        tokio::pin!(shutdown_backstop);

        loop {
            tokio::select! {
                // Backstop for a connection whose session the shutdown sweep
                // missed (admitted while it ran). The delay lets the normal
                // broadcast arm deliver queued output and Shutdown first.
                _ = &mut shutdown_backstop => {
                    if let Some(reason) = self.shutdown_reason() {
                        let _ = client.send(ServerMessage::shutdown(reason)).await;
                    }
                    break;
                }

                msg = client.recv() => {
                    // Nothing a client sends is acted on after shutdown.
                    if let Some(reason) = self.shutdown_reason() {
                        let _ = client.send(ServerMessage::shutdown(reason)).await;
                        break;
                    }
                    match msg {
                        Err(e) => {
                            let text = e.to_string();
                            // ST-020: a peer that vanishes (tab killed,
                            // process died, network dropped) is routine,
                            // not an operator-actionable error. Reserve
                            // ERROR for failures of the server itself.
                            if text.contains("Connection reset by peer")
                                || text.contains("Broken pipe")
                            {
                                log::debug!(
                                    "[STREAMING] {} {} closed: {}",
                                    transport_label,
                                    client_id,
                                    text
                                );
                            } else {
                                crate::debug_error!("STREAMING", "{} {} error: {}", transport_label, client_id, e);
                            }
                            close_code = ws_close_code_for(&text);
                            break;
                        }
                        Ok(msg_opt) => match msg_opt {
                        Some(client_msg) => {
                            // Whole-history replies come back already
                            // encoded, built off the runtime.
                            let (encoded, replies) = match client_msg {
                                ClientMessage::RequestRefresh => {
                                    // The turn first, then the position: it
                                    // must be current when the screen is read.
                                    let slot = snapshot_slot(&session).await;
                                    let at = session.output_position(&output_rx);
                                    let borders = session.viewer_declares_cell_borders(client_id);
                                    let shown = Arc::clone(&session);
                                    let wanted = subscriptions.clone();
                                    let built = off_runtime(slot, move || {
                                        let (replies, cut) =
                                            Self::refresh_replies_at(&shown, borders, at);
                                        let replies = replies
                                            .into_iter()
                                            .filter(|reply| resync_frame_wanted(reply, &wanted));
                                        (encode_frames(replies), cut)
                                    });
                                    let Some((frames, cut)) = built.await else {
                                        break;
                                    };
                                    output_cut = cut;
                                    (frames, Vec::new())
                                }
                                ClientMessage::SnapshotRequest {
                                    scope,
                                    max_commands,
                                } => {
                                    let terminal = Arc::clone(&session.terminal);
                                    let built = off_runtime(snapshot_slot(&session).await, move || {
                                        encode_frames([Self::build_snapshot_message(
                                            &terminal,
                                            &scope,
                                            max_commands,
                                        )])
                                    });
                                    let Some(frames) = built.await else {
                                        break;
                                    };
                                    (frames, Vec::new())
                                }
                                client_msg => {
                                    let ctx = ConnCtx {
                                        transport_label,
                                        client_id,
                                        read_only,
                                    };
                                    let replies = self
                                        .handle_client_message(
                                            &session,
                                            ctx,
                                            &mut subscriptions,
                                            &mut rate_limiter,
                                            &mut notices,
                                            client_msg,
                                        )
                                        .await;
                                    (Vec::new(), replies)
                                }
                            };
                            for frame in encoded {
                                if let Err(e) = client.send_encoded(frame).await {
                                    crate::debug_error!(
                                        "STREAMING",
                                        "Failed to send reply to {} {}: {}",
                                        transport_label,
                                        client_id,
                                        e
                                    );
                                }
                            }
                            for reply in replies {
                                if let Err(e) = client.send(reply).await {
                                    crate::debug_error!(
                                        "STREAMING",
                                        "Failed to send reply to {} {}: {}",
                                        transport_label,
                                        client_id,
                                        e
                                    );
                                }
                            }
                            if client.stalled() {
                                break;
                            }
                        }
                        None => {
                            crate::debug_info!("STREAMING", "{} {} disconnected from session {}", transport_label, client_id, session.id);
                            peer_closed = true;
                            break;
                        }
                        }
                    }
                }

                output_msg = output_rx.recv() => {
                    let msg = match output_msg {
                        Ok(msg) => match output_cut.apply(msg) {
                            Some(msg) => msg,
                            None => continue,
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            // Dropped frames may include pane output, and a
                            // lost output frame is the bare-ESC corruption:
                            // an escape byte riding the dropped chunk never
                            // reaches the client's parser, so the sequence
                            // tail paints as literal text. Push the current
                            // screen as an in-band resync (the same
                            // screen-restore vehicle a workspace retarget
                            // uses). The new cut drops the output and
                            // resizes it already holds, still queued behind
                            // the lag or not yet broadcast.
                            // The lag resync (card 01a1ce56): screen, mux
                            // pane-size status, the pane's process
                            // lifecycle, viewer presence. Every frame is a
                            // whole replacement or a stored snapshot, so
                            // send-then-overwrite converges; dropped
                            // roster/tree deltas resync separately below.
                            // Previously the process snapshot was missed —
                            // a viewer that lagged across an exit
                            // transition showed `running` until the NEXT
                            // transition.
                            let draws_borders =
                                session.viewer_declares_cell_borders(client_id);
                            let slot = snapshot_slot(&session).await;
                            // Read before the snapshot: output ahead of a
                            // shutdown recorded by now is in the screen, and a
                            // later one is still to arrive on `output_rx`.
                            let ended = session.sent_shutdown();
                            let at = session.output_position(&output_rx);
                            let lagged = Arc::clone(&session);
                            let wanted = subscriptions.clone();
                            let built = off_runtime(slot, move || {
                                let (frames, cut) = lagged.lag_resync_at(at);
                                let frames = frames.into_iter().filter(|frame| {
                                    resync_frame_wanted(frame, &wanted)
                                        && (draws_borders || !is_border_frame(frame))
                                });
                                (encode_frames(frames), cut)
                            });
                            let Some((frames, cut)) = built.await else {
                                break;
                            };
                            output_cut = cut;
                            for frame in frames {
                                if client.send_encoded(frame).await.is_err() {
                                    break;
                                }
                            }
                            if client.stalled() {
                                break;
                            }
                            // The dropped messages may include the session's
                            // last one, which nothing repeats.
                            if let Some(shutdown) = ended {
                                let _ = client.send(shutdown).await;
                                break;
                            }
                            // Dropped messages may include roster deltas or
                            // tree pushes: resync both. Every snapshot is a
                            // whole replacement, so send-then-overwrite
                            // converges on the current state.
                            if let Some(roster) = self.roster_snapshot() {
                                if client.send(roster).await.is_err() {
                                    break;
                                }
                            }
                            match self.tree_snapshot() {
                                Some(tree) => tree,
                                None => continue,
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    // ST-008: the session-end broadcast is the last message
                    // a client receives from this session. Deliver it, then
                    // leave the loop so the cleanup below completes the
                    // WebSocket closing handshake and the client guards
                    // drop. Without this the loop kept running after the
                    // Shutdown frame and the socket stayed open
                    // indefinitely, pinning the session's client total and
                    // the global cap.
                    if matches!(msg, ServerMessage::Shutdown { .. }) {
                        if let Err(e) = client.send(msg).await {
                            crate::debug_error!(
                                "STREAMING",
                                "Failed to send shutdown to {} {}: {}",
                                transport_label,
                                client_id,
                                e
                            );
                        }
                        break;
                    }
                    if should_send(&msg, &subscriptions)
                        // Border frames go only to viewers that can draw
                        // them; a viewer that declared no support would
                        // only pay for the bytes.
                        && !(is_border_frame(&msg)
                            && !session.viewer_declares_cell_borders(client_id))
                    {
                        let send_started = std::time::Instant::now();
                        if client.send(msg).await.is_err() {
                            break;
                        }
                        crate::streaming::metrics::Metrics::global().record_send_latency_ms(
                            send_started.elapsed().as_secs_f64() * 1000.0,
                        );
                    }
                }

                _ = keepalive.tick() => {
                    if let Some(payload) = client.take_pong() {
                        keepalive.pong(&payload);
                    }
                    let read = std::mem::replace(&mut received, client.received());
                    if client.take_heard() || read != received {
                        keepalive.heard();
                    }
                    // IMP-003: keepalive doubles as a liveness probe — a
                    // client that has left a deadline's worth of pings
                    // unanswered is gone, so the slot is released now
                    // instead of at TCP's leisure.
                    if !keepalive.ping_due(client.accepted()) {
                        log::info!(
                            "[STREAMING] keepalive pings unanswered for {}s by {}; closing",
                            keepalive.deadline().map_or(0, |d| d.as_secs()),
                            client_id
                        );
                        close_code = Some((1000, "keepalive timeout"));
                        break;
                    }
                    if let Err(e) = client.ping(keepalive.ping_payload(client.accepted())).await {
                        crate::debug_error!("STREAMING", "Failed to ping {} {}: {}", transport_label, client_id, e);
                        break;
                    }
                }
            }
        }

        crate::debug_info!(
            "STREAMING",
            "{} {} cleanup (remaining: {})",
            transport_label,
            client_id,
            self.client_count() - 1
        );

        self.abort_leaving_upload(&session, client_id);

        // Complete the closing handshake: reply with a Close frame before the
        // stream drops. Without it the TCP connection just FINs, and clients
        // with a full receive queue (websockets stops reading once its queue
        // backs up) never see the close and run out their full close timeout.
        // Best-effort: the connection may already be dead on error break paths;
        // when it is (reset / broken pipe), the failure to write the reply is
        // routine too (ST-020) and logs at DEBUG.
        // RFC 6455 §7.4.1: a client can tell a shutdown from a lost network.
        if self.shutdown_reason().is_some() {
            close_code = Some((1001, "server shutting down"));
        }
        // A close the peer started has nothing left to wait for.
        let linger = client.linger().filter(|_| !peer_closed);
        let closed = client.close(close_code).await;
        // Nor after a close that failed, a stalled one included.
        if let Some(linger) = linger.filter(|_| closed.is_ok()) {
            linger.finish().await;
        }
        if let Err(e) = closed {
            let text = e.to_string();
            if text.contains("Connection reset by peer") || text.contains("Broken pipe") {
                log::debug!(
                    "[STREAMING] close reply to {} {} lost to a dead peer: {}",
                    transport_label,
                    client_id,
                    text
                );
            } else {
                crate::debug_error!(
                    "STREAMING",
                    "Failed to send close reply to {} {}: {}",
                    transport_label,
                    client_id,
                    e
                );
            }
        }

        Ok(())
    }

    /// Handle Axum WebSocket connection
    pub(super) async fn handle_axum_websocket(
        self: &Arc<Self>,
        mut socket: axum::extract::ws::WebSocket,
        params: ConnectionParams,
        progress: Progress,
        peer: Option<std::net::SocketAddr>,
    ) -> Result<()> {
        // Reserve the global client slot BEFORE resolving or creating a
        // session, so max_clients bounds session spawns too (SEC-011). The
        // guard releases on any early return below (guard → resolve →
        // per-session slot, dropped in reverse order).
        if !self.try_add_client() {
            // IMP-008: the upgrade already happened on this route, so the
            // over-cap refusal is a close frame with a status, not a TCP
            // reset.
            use axum::extract::ws::Message as AxumMessage;
            let linger = self
                .send_bounded(
                    &progress,
                    socket.send(AxumMessage::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1013,
                        reason: "server full".into(),
                    }))),
                )
                .await;
            drop(socket);
            Self::linger(linger).await;
            return Err(StreamingError::MaxClientsReached);
        }
        let prepared = self
            .prepare_ws_session(&params, GlobalClientGuard { server: self })
            .await;
        let (session, _global_guard, _session_guard, read_only) = match prepared {
            Ok(prepared) => prepared,
            Err(prepare_err) => {
                // IMP-002, as on the tungstenite path: say why, then close.
                use axum::extract::ws::Message as AxumMessage;
                let refusal = ServerMessage::Error {
                    message: refusal_reason(&prepare_err),
                    code: Some("session_refused".to_string()),
                };
                let linger = self
                    .send_bounded(&progress, async {
                        if let Ok(bytes) = encode_server_message(&refusal) {
                            let _ = socket.send(AxumMessage::Binary(bytes.into())).await;
                        }
                        let _ = socket
                            .send(AxumMessage::Close(Some(axum::extract::ws::CloseFrame {
                                code: 1013,
                                reason: "session refused".into(),
                            })))
                            .await;
                    })
                    .await;
                drop(socket);
                Self::linger(linger).await;
                return Err(prepare_err);
            }
        };
        let transport = AxumTransport {
            id: uuid::Uuid::new_v4(),
            socket,
            heard: false,
            pong: None,
        };
        self.run_ws_session(
            transport,
            progress,
            session,
            read_only,
            "Axum WebSocket",
            peer,
        )
        .await
    }

    /// The stall bound for the frames sent outside the session loop, which
    /// end in a Close frame. The connection must be held by the caller, which
    /// drops it and then awaits [`Self::linger`] on the result: `None` after
    /// a stall.
    pub(super) async fn send_bounded<F: std::future::Future>(
        &self,
        progress: &Progress,
        send: F,
    ) -> Option<stall::Linger> {
        let limit =
            stall::send_stall_limit(Keepalive::new(self.config.keepalive_interval).deadline());
        let linger = progress.linger();
        stall::while_progressing(send, progress, limit, &self.shutdown.subscribe())
            .await
            .map(|_| linger)
    }

    /// Wait out a refused connection's input, so the refusal reaches it.
    pub(super) async fn linger(linger: Option<stall::Linger>) {
        if let Some(linger) = linger {
            linger.finish().await;
        }
    }
}

/// Longest keepalive interval honoured; larger settings are cut to it.
const MAX_KEEPALIVE_SECS: u64 = 24 * 60 * 60;

/// The ping interval and the silence deadline for a `keepalive_interval`
/// setting, `None` when it is 0. A client that never answers the ping is
/// disconnected after `max(2× interval, 10 s)` of silence, so a dead viewer
/// cannot hold a client slot until TCP itself gives up (IMP-003; RFC 6455
/// §5.5.1 lets an endpoint fail the connection on a missing Pong).
fn keepalive_timing(secs: u64) -> Option<(Duration, Duration)> {
    let interval = Duration::from_secs(secs.min(MAX_KEEPALIVE_SECS));
    (secs > 0).then(|| (interval, (interval * 2).max(Duration::from_secs(10))))
}

/// The slowest read rate, in bytes a second, a viewer is given time for: a
/// ping sits behind everything the kernel already accepted.
const MIN_READ_RATE: u64 = 64 * 1024;

/// The most time unread output adds to the deadline, so that a dead viewer
/// gives up its slot however much is queued for it.
const MAX_BACKLOG_GRACE: Duration = Duration::from_secs(60);

/// Ping schedule and liveness of one viewer.
///
/// Silence is counted in unanswered pings, not elapsed time: a stall of the
/// server itself sends no pings, so it is not held against the viewer.
pub(super) struct Keepalive {
    /// Timer, ping interval and silence deadline; `None` when disabled.
    schedule: Option<(tokio::time::Interval, Duration, Duration)>,
    unanswered: u32,
    /// The accepted-byte count in the newest ping.
    sent: u64,
    /// The highest count a pong has echoed: the viewer has read that far.
    acked: u64,
}

impl Keepalive {
    pub(super) fn new(secs: u64) -> Self {
        let schedule = keepalive_timing(secs).map(|(interval, deadline)| {
            let mut timer = tokio::time::interval(interval);
            // Replayed ticks would count a stall as a run of missed pings.
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            (timer, interval, deadline)
        });
        Self {
            schedule,
            unanswered: 0,
            sent: 0,
            acked: 0,
        }
    }

    /// How long a viewer may stay silent; `None` when disabled.
    pub(super) fn deadline(&self) -> Option<Duration> {
        self.schedule.as_ref().map(|(_, _, deadline)| *deadline)
    }

    /// Record an inbound frame.
    pub(super) fn heard(&mut self) {
        self.unanswered = 0;
    }

    /// Wait for the next ping's turn; forever when disabled.
    pub(super) async fn tick(&mut self) {
        match self.schedule.as_mut() {
            Some((timer, ..)) => {
                timer.tick().await;
            }
            None => std::future::pending().await,
        }
    }

    /// The payload of the next ping, when the socket has accepted `accepted`
    /// bytes.
    pub(super) fn ping_payload(&mut self, accepted: u64) -> [u8; 8] {
        self.sent = accepted;
        accepted.to_be_bytes()
    }

    /// Record a pong. Only the echo of a count this side sent says anything
    /// about what the viewer has read.
    pub(super) fn pong(&mut self, payload: &[u8]) {
        let echoed = <[u8; 8]>::try_from(payload).map(u64::from_be_bytes);
        if let Ok(echoed) = echoed {
            if echoed <= self.sent {
                self.acked = self.acked.max(echoed);
            }
        }
    }

    /// After a [`Self::tick`]: `true` to send the ping, `false` when the
    /// viewer is gone: silent for the deadline plus the time it needs for the
    /// `accepted` bytes it has not acknowledged.
    pub(super) fn ping_due(&mut self, accepted: u64) -> bool {
        let unread = accepted.saturating_sub(self.acked);
        let grace = Duration::from_secs(unread / MIN_READ_RATE).min(MAX_BACKLOG_GRACE);
        let gone = self.schedule.as_ref().is_some_and(|(_, every, deadline)| {
            every.saturating_mul(self.unanswered) >= deadline.saturating_add(grace)
        });
        self.unanswered += 1;
        !gone
    }
}

/// Whether `msg` is a cell border frame: sent only to viewers that
/// declared they can draw borders.
fn is_border_frame(msg: &ServerMessage) -> bool {
    matches!(
        msg,
        ServerMessage::CellBorders { .. } | ServerMessage::CellBorderRows { .. }
    )
}

/// The RFC 6455 §7.4.1 close status for a failed inbound frame (ST-018):
/// size limits answer 1009, framing violations 1002, undecodable payloads
/// 1007. `None` keeps the old empty close for errors that are neither
/// (IO failures, graceful ends).
fn ws_close_code_for(err: &str) -> Option<(u16, &'static str)> {
    const PROTOCOL: (u16, &str) = (1002, "protocol error");
    const PAYLOAD: (u16, &str) = (1007, "invalid payload data");
    const TOO_BIG: (u16, &str) = (1009, "message too big");
    let _ = PROTOCOL;
    let _ = PAYLOAD;
    let _ = TOO_BIG;
    if err.contains("Message too long")
        || err.contains("Space limit exceeded")
        || err.contains("Decompressed payload exceeds")
    {
        Some(TOO_BIG)
    } else if err.contains("rotocol")
        || err.contains("unmasked")
        || err.contains("RSV")
        || err.contains("reserved")
        || err.contains("fragment")
    {
        Some(PROTOCOL)
    } else if err.contains("UTF-8") || err.contains("Invalid message") {
        Some(PAYLOAD)
    } else {
        None
    }
}

pub(super) fn refusal_reason(error: &StreamingError) -> String {
    match error {
        StreamingError::InvalidPreset(name) => format!("unknown preset '{name}'"),
        StreamingError::InvalidInput(message) if message == INVALID_SESSION_ID => message.clone(),
        StreamingError::MaxClientsReached => "session is full".to_string(),
        StreamingError::MaxSessionsReached => "session limit reached".to_string(),
        // The OS error inside must not read as a missing daemon socket.
        StreamingError::SpawnFailed(_) => "the session's command could not be started".to_string(),
        other => dial_failure_reason(&other.to_string()),
    }
}

/// The short client-facing reason for a session refused before the session
/// loop (IMP-002): a dial that can never answer mirrors the daemon's raw
/// refusal in the server log, but the client gets one short Error with a
/// machine-readable code instead of a bare TCP drop.
fn dial_failure_reason(raw: &str) -> String {
    if raw.contains("is still closing") {
        "session is closing, retry".to_string()
    } else if raw.contains("no such pane") {
        "mux pane does not exist".to_string()
    } else if raw.contains("pane number is out of range") {
        "session id is not valid or out of range".to_string()
    } else if raw.contains("Connection refused")
        || raw.contains("No such file or directory")
        || raw.contains("cannot connect")
    {
        "mux daemon unreachable".to_string()
    } else if raw.contains("no reply to") {
        "mux daemon unresponsive".to_string()
    } else {
        "session unavailable".to_string()
    }
}

#[cfg(test)]
mod close_and_refusal_tests {
    use super::*;

    /// ST-018: each failure class maps to its RFC 6455 close status.
    #[test]
    fn ws_close_codes_map_by_failure_class() {
        assert_eq!(
            ws_close_code_for(
                "WebSocket error: Space limit exceeded: Message too long: 25165824 > 16777216"
            ),
            Some((1009, "message too big"))
        );
        assert_eq!(
            ws_close_code_for("WebSocket error: Decompressed payload exceeds 9437184 byte limit"),
            Some((1009, "message too big"))
        );
        assert_eq!(
            ws_close_code_for(
                "WebSocket error: WebSocket protocol error: Sent message must be masked"
            ),
            Some((1002, "protocol error"))
        );
        assert_eq!(
            ws_close_code_for("WebSocket error: UTF-8 encoding error: invalid utf-8 sequence"),
            Some((1007, "invalid payload data"))
        );
        assert_eq!(
            ws_close_code_for("Invalid message: DecodeError ..."),
            Some((1007, "invalid payload data"))
        );
        assert_eq!(
            ws_close_code_for("WebSocket error: IO error: Connection reset by peer (os error 104)"),
            None,
            "a routine disconnect keeps the empty close"
        );
    }

    /// R3-060: each cap is named.
    #[test]
    fn each_cap_has_its_own_refusal_reason() {
        assert_eq!(
            refusal_reason(&StreamingError::MaxClientsReached),
            "session is full"
        );
        assert_eq!(
            refusal_reason(&StreamingError::MaxSessionsReached),
            "session limit reached"
        );
    }

    /// R3-111: a program that does not exist is not a daemon fault.
    #[test]
    fn a_failed_spawn_is_not_blamed_on_a_daemon() {
        let error = StreamingError::SpawnFailed(
            "Failed to spawn shell '/no/such/program': No such file or directory".to_string(),
        );
        assert_eq!(
            refusal_reason(&error),
            "the session's command could not be started"
        );
    }

    /// IMP-002: a refused dial carries a short client-facing reason.
    #[test]
    fn dial_refusals_map_to_short_reasons() {
        assert_eq!(
            dial_failure_reason(
                "Server error: mux session 'pane-0': pane-info ...: no such pane: %9"
            ),
            "mux pane does not exist"
        );
        assert_eq!(
            dial_failure_reason(
                "Server error: mux session 'pane-0': version on /tmp/x.sock: Connection refused"
            ),
            "mux daemon unreachable"
        );
        assert_eq!(
            dial_failure_reason("Server error: mux session 'pane-0': version on /tmp/x.sock: no reply to \"version\" within 4.99s"),
            "mux daemon unresponsive"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resync's progress bars go only to a viewer that takes them.
    #[test]
    fn a_resync_progress_bar_keeps_to_the_viewers_subscription() {
        use crate::streaming::protocol::EventType;
        let bar = ServerMessage::progress_bar_changed(
            crate::terminal::ProgressBarAction::RemoveAll,
            String::new(),
            None,
            None,
            None,
        );
        let only = |event| Some(std::collections::HashSet::from([event]));
        assert!(!resync_frame_wanted(&bar, &only(EventType::Output)));
        assert!(resync_frame_wanted(&bar, &only(EventType::ProgressBar)));
        assert!(resync_frame_wanted(&bar, &None));
    }

    /// The state frames of a lag resync follow the viewer's subscription.
    #[test]
    fn a_lag_resync_keeps_to_the_viewers_subscription() {
        use crate::streaming::protocol::EventType;

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let session = StreamSessionState::new("s".into(), Arc::clone(&terminal), None, true);
        terminal.write().process(b"\x1b]0;TITLE\x07");
        session
            .output_producer()
            .queue_events(&mut terminal.write());
        let only_output = Some([EventType::Output].into_iter().collect());
        let kept: Vec<_> = session
            .lag_resync_frames()
            .into_iter()
            .filter(|frame| resync_frame_wanted(frame, &only_output))
            .collect();
        assert!(kept
            .iter()
            .any(|f| matches!(f, ServerMessage::Output { .. })));
        assert!(!kept.iter().any(|f| matches!(
            f,
            ServerMessage::Title { .. }
                | ServerMessage::BadgeChanged { .. }
                | ServerMessage::PointerShapeChanged { .. }
        )));
    }

    /// A viewer that joins after the title was set is told it at connect.
    #[tokio::test]
    async fn a_late_viewer_is_told_the_current_title() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        use tokio_tungstenite::tungstenite::Message;

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        terminal.write().process(b"\x1b]0;hello\x07");
        let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));
        let params = ConnectionParams::from_uri_query(Some("session=default"));
        let (viewer_io, connection_io) = tokio::io::duplex(65536);
        let mut viewer =
            tokio_tungstenite::WebSocketStream::from_raw_socket(viewer_io, Role::Client, None)
                .await;
        let connection =
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection_io, Role::Server, None)
                .await;
        let serving = Arc::clone(&server);
        let task = tokio::spawn(async move { serving.handle_test_ws(connection, &params).await });

        let title = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while let Some(Ok(Message::Binary(bytes))) = viewer.next().await {
                if let Ok(ServerMessage::Title { title }) =
                    crate::streaming::proto::decode_server_message(&bytes)
                {
                    return Some(title);
                }
            }
            None
        })
        .await;
        task.abort();
        assert_eq!(title.ok().flatten().as_deref(), Some("hello"));
    }

    /// r7-new-code-11: a joining viewer is told the progress bars held.
    #[tokio::test]
    async fn a_late_viewer_is_told_the_held_progress_bars() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        use tokio_tungstenite::tungstenite::Message;

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let server = Arc::new(StreamingServer::new(
            Arc::clone(&terminal),
            "127.0.0.1:0".to_string(),
        ));
        let params = ConnectionParams::from_uri_query(Some("session=default"));
        let session = server.resolve_session(&params).expect("default session");
        let producer = session.output_producer();
        terminal
            .write()
            .process(b"\x1b]934;set;build;percent=40\x07");
        producer.queue_events(&mut terminal.write());

        let (viewer_io, connection_io) = tokio::io::duplex(65536);
        let mut viewer =
            tokio_tungstenite::WebSocketStream::from_raw_socket(viewer_io, Role::Client, None)
                .await;
        let connection =
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection_io, Role::Server, None)
                .await;
        let serving = Arc::clone(&server);
        let task = tokio::spawn(async move { serving.handle_test_ws(connection, &params).await });

        let bar = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while let Some(Ok(Message::Binary(bytes))) = viewer.next().await {
                if let Ok(ServerMessage::ProgressBarChanged { id, percent, .. }) =
                    crate::streaming::proto::decode_server_message(&bytes)
                {
                    return Some((id, percent));
                }
            }
            None
        })
        .await;
        task.abort();
        assert_eq!(bar.ok().flatten(), Some(("build".to_string(), Some(40))));
    }

    /// ST-008 (adversarial round 2): a session-end broadcast (mux pane
    /// closed) must deliver the shutdown message to each client and then
    /// close the client's WebSocket. Previously the session loop kept
    /// running after the Shutdown frame: the socket stayed open
    /// indefinitely, the stale client kept counting against the session's
    /// client total and the global client cap, and a re-created session
    /// with the same id inherited a viewer count it never earned.
    #[tokio::test]
    async fn a_viewer_that_joins_after_its_session_closed_is_told() {
        joining_viewer_is_told(0).await;
    }

    /// The same, with enough broadcasts behind the `Shutdown` to push it out
    /// of the ring of a viewer that has not read it.
    #[tokio::test]
    async fn a_viewer_that_lags_past_the_shutdown_is_told() {
        joining_viewer_is_told(200).await;
    }

    /// The next decoded message, or `None` once the server closes.
    async fn next_message(
        phone: &mut tokio_tungstenite::WebSocketStream<tokio::io::DuplexStream>,
    ) -> Option<ServerMessage> {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;

        match tokio::time::timeout(std::time::Duration::from_secs(90), phone.next())
            .await
            .expect("a frame")
        {
            Some(Ok(Message::Binary(bytes))) => {
                Some(crate::streaming::proto::decode_server_message(&bytes).expect("decodes"))
            }
            Some(Ok(Message::Close(_))) | None => None,
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    /// Output broadcast while a lagged viewer is still being resynced reaches
    /// it ahead of the `Shutdown` of a session that closes meanwhile.
    #[tokio::test]
    async fn output_during_a_lag_resync_goes_ahead_of_the_shutdown() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let server = Arc::new(StreamingServer::with_config(
            Arc::clone(&terminal),
            "127.0.0.1:0".to_string(),
            crate::streaming::StreamingConfig {
                keepalive_interval: 0,
                ..Default::default()
            },
        ));
        let session = server.sessions.get("default").expect("default session");

        // Every frame is larger than the pipe, so the server is held in the
        // send of whichever frame the phone has not read.
        let (phone_io, connection_io) = tokio::io::duplex(16);
        let mut phone =
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await;
        let connection =
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection_io, Role::Server, None)
                .await;
        let serving = Arc::clone(&server);
        let params = ConnectionParams::from_uri_query(Some("session=default"));
        let task = tokio::spawn(async move {
            serving
                .handle_test_ws(connection, &params)
                .await
                .expect("websocket session serves");
        });
        tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while session.broadcast_tx.receiver_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("viewer subscribes");
        for _ in 0..200 {
            session.broadcast(ServerMessage::bell());
        }

        // Nothing sends output before the lag, so the first is the resync's
        // screen. The viewer presence follows it.
        while !matches!(
            next_message(&mut phone).await.expect("open"),
            ServerMessage::Output { .. }
        ) {}
        // No await up to the close: the server is still inside the resync.
        terminal.write().process(b"MARKER");
        session.broadcast(ServerMessage::output("MARKER".to_string()));
        assert!(server.close_session("default", "mux pane closed".to_string()));

        let mut seen = Vec::new();
        while let Some(msg) = next_message(&mut phone).await {
            match msg {
                // Its own frame, or part of a second resync's screen if the
                // two broadcasts lag the viewer again.
                ServerMessage::Output { data, .. } if data.contains("MARKER") => {
                    seen.push("MARKER".to_string());
                }
                ServerMessage::Shutdown { reason } => seen.push(reason),
                _ => {}
            }
        }
        assert_eq!(seen, ["MARKER", "mux pane closed"]);
        drop(phone);
        tokio::time::timeout(std::time::Duration::from_secs(90), task)
            .await
            .expect("the connection ends")
            .expect("serving task");
    }

    /// `later == 0`: the session closes between the viewer's admission and
    /// its subscription. Otherwise it closes right after the subscription,
    /// with `later` broadcasts behind the `Shutdown`.
    async fn joining_viewer_is_told(later: usize) {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        use tokio_tungstenite::tungstenite::Message;

        let server = Arc::new(StreamingServer::with_config(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
            crate::streaming::StreamingConfig {
                keepalive_interval: 0,
                ..Default::default()
            },
        ));
        let session = server.sessions.get("default").expect("default session");

        // Too small for `Connected`, so the server stays in that send until
        // the phone reads.
        let (phone_io, connection_io) = tokio::io::duplex(16);
        let mut phone =
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await;
        let connection =
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection_io, Role::Server, None)
                .await;
        let serving = Arc::clone(&server);
        let params = ConnectionParams::from_uri_query(Some("session=default"));
        let (admitted_tx, admitted) = tokio::sync::oneshot::channel::<()>();
        let (go, go_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            assert!(serving.try_add_client());
            let guard = GlobalClientGuard { server: &serving };
            let (session, _global, _slot, read_only) = serving
                .prepare_ws_session(&params, guard)
                .await
                .expect("admitted");
            admitted_tx.send(()).expect("test waits");
            go_rx.await.expect("test releases");
            serving
                .run_ws_session(
                    Client::new(connection, read_only),
                    Progress::default(),
                    session,
                    read_only,
                    "test",
                    None,
                )
                .await
                .expect("websocket session serves");
        });
        admitted.await.expect("admitted");
        assert_eq!(session.client_count(), 1);

        let close = || assert!(server.close_session("default", "mux pane closed".to_string()));
        if later == 0 {
            close();
            go.send(()).expect("serving task waits");
        } else {
            go.send(()).expect("serving task waits");
            tokio::time::timeout(std::time::Duration::from_secs(90), async {
                while session.broadcast_tx.receiver_count() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("viewer subscribes");
            close();
            for _ in 0..later {
                session.broadcast(ServerMessage::bell());
            }
        }

        let mut reasons = Vec::new();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(90), phone.next())
                .await
                .expect("the viewer is told and closed");
            match frame {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Ok(ServerMessage::Shutdown { reason }) =
                        crate::streaming::proto::decode_server_message(&bytes)
                    {
                        reasons.push(reason);
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(e)) => panic!("unexpected frame error: {e}"),
            }
        }
        assert_eq!(reasons, ["mux pane closed"]);
        drop(phone);
        tokio::time::timeout(std::time::Duration::from_secs(90), task)
            .await
            .expect("the connection ends")
            .expect("serving task");
        assert_eq!(server.client_count(), 0, "global slot released once");
        assert_eq!(session.client_count(), 0, "session slot released once");
    }

    #[tokio::test]
    async fn session_shutdown_closes_socket_and_releases_counts() {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::protocol::Role;
        use tokio_tungstenite::tungstenite::Message;

        // No keepalive: a client that reads the first ping after the server
        // has closed fails to answer it, before it reads the shutdown.
        let server = Arc::new(StreamingServer::with_config(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
            crate::streaming::StreamingConfig {
                keepalive_interval: 0,
                ..Default::default()
            },
        ));
        let session = server.sessions.get("default").expect("default session");

        let params = ConnectionParams::from_uri_query(Some("session=default"));
        let (phone_io, connection_io) = tokio::io::duplex(65536);
        let mut phone =
            tokio_tungstenite::WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await;
        let connection =
            tokio_tungstenite::WebSocketStream::from_raw_socket(connection_io, Role::Server, None)
                .await;
        let serving = Arc::clone(&server);
        let task = tokio::spawn(async move {
            serving
                .handle_test_ws(connection, &params)
                .await
                .expect("websocket session serves");
        });

        // Wait for the connection to register on both counts.
        for _ in 0..200 {
            if server.client_count() == 1 && session.client_count() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(server.client_count(), 1, "client registered globally");
        assert_eq!(session.client_count(), 1, "client registered on session");

        // End the session the way the mux bridge does: pane closed.
        assert!(server.close_session("default", "mux pane closed".to_string()));

        // The client must receive the shutdown reason, then the connection
        // must close (Close frame then end of stream) well under a second.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        let mut shutdown_reason: Option<String> = None;
        while std::time::Instant::now() < deadline {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(90), phone.next())
                .await
                .expect("initial frames arrive");
            match frame {
                Some(Ok(Message::Binary(bytes))) => {
                    if let Ok(ServerMessage::Shutdown { reason }) =
                        crate::streaming::proto::decode_server_message(&bytes)
                    {
                        shutdown_reason = Some(reason);
                        break;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => panic!("unexpected frame error before shutdown: {e}"),
                None => panic!("socket closed before the shutdown message"),
            }
        }
        assert_eq!(
            shutdown_reason.as_deref(),
            Some("mux pane closed"),
            "the shutdown reason must reach the client"
        );

        // After the message, the socket closes: the server's Close frame
        // arrives, then the stream ends. A hung socket (the old behavior)
        // times out here.
        let close = tokio::time::timeout(std::time::Duration::from_secs(90), phone.next())
            .await
            .expect("socket must close promptly after the shutdown message");
        match close {
            None => {}
            Some(Ok(Message::Close(_))) => {
                // After the handshake the stream is over: a clean EOF, or a
                // broken-pipe error when the peer side is already dropped —
                // both terminal, unlike the old hung socket.
                let eof = tokio::time::timeout(std::time::Duration::from_secs(90), phone.next())
                    .await
                    .expect("stream must end after the close handshake");
                assert!(
                    matches!(eof, None | Some(Err(_))),
                    "expected end of stream after Close, got {eof:?}"
                );
            }
            Some(Ok(other)) => panic!("expected close after shutdown, got {other:?}"),
            Some(Err(e)) => panic!("socket errored instead of closing cleanly: {e}"),
        }

        // The served session task ran its cleanup: counts released.
        tokio::time::timeout(std::time::Duration::from_secs(90), task)
            .await
            .expect("session task must finish after the shutdown")
            .expect("session task result");

        assert_eq!(server.client_count(), 0, "global count released");
        assert_eq!(session.client_count(), 0, "session count released");
    }
}

#[cfg(test)]
mod keepalive_tests {
    use super::*;

    /// Seconds until a viewer that stops answering now is given up on.
    async fn until_gone(keepalive: &mut Keepalive) -> u64 {
        let from = tokio::time::Instant::now();
        loop {
            keepalive.tick().await;
            if !keepalive.ping_due(0) {
                return from.elapsed().as_secs();
            }
        }
    }

    /// [`until_gone`] with `accepted` bytes on the socket, `more` of them
    /// added between pings.
    async fn until_gone_behind(keepalive: &mut Keepalive, mut accepted: u64, more: u64) -> u64 {
        let from = tokio::time::Instant::now();
        loop {
            keepalive.tick().await;
            if !keepalive.ping_due(accepted) {
                return from.elapsed().as_secs();
            }
            accepted += more;
        }
    }

    const MIB: u64 = 1024 * 1024;

    #[tokio::test(start_paused = true)]
    async fn unread_output_adds_time_up_to_the_cap() {
        for (accepted, more, gone) in [
            (MIB, 0, 26),
            (100 * MIB, 0, 70),
            (100 * MIB, 10 * MIB, 70),
            (0, 10 * MIB, 70),
            (0, 1024, 10),
        ] {
            let mut keepalive = Keepalive::new(1);
            let took = until_gone_behind(&mut keepalive, accepted, more).await;
            assert_eq!(took, gone, "{accepted} bytes, {more} more each ping");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_echo_of_a_sent_count_acknowledges_it() {
        let sent = 100 * MIB;
        let forged: [&[u8]; 4] = [
            &u64::MAX.to_be_bytes(),
            &(sent + 1).to_be_bytes(),
            &sent.to_be_bytes()[1..],
            &[],
        ];
        for payload in forged {
            let mut keepalive = Keepalive::new(1);
            keepalive.ping_payload(sent);
            keepalive.pong(payload);
            keepalive.heard();
            let took = until_gone_behind(&mut keepalive, sent, 0).await;
            assert_eq!(took, 70, "{payload:?}");
        }
        let mut keepalive = Keepalive::new(1);
        let payload = keepalive.ping_payload(sent);
        keepalive.pong(&payload);
        keepalive.pong(&0u64.to_be_bytes());
        assert_eq!(until_gone_behind(&mut keepalive, sent, 0).await, 10);
    }

    #[tokio::test(start_paused = true)]
    async fn silence_ends_at_the_deadline() {
        for (every, gone) in [(1, 10), (3, 12), (30, 60)] {
            assert_eq!(until_gone(&mut Keepalive::new(every)).await, gone);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stall_counts_as_one_ping() {
        let mut keepalive = Keepalive::new(1);
        keepalive.tick().await;
        assert!(keepalive.ping_due(0));
        keepalive.heard();
        tokio::time::advance(Duration::from_secs(600)).await;
        assert_eq!(until_gone(&mut keepalive).await, 10, "a full deadline");
    }
}

/// Whether a refresh or resync frame goes to this viewer: an image or a
/// state frame only to one that takes its event, everything else always.
fn resync_frame_wanted(
    msg: &ServerMessage,
    subscriptions: &Option<std::collections::HashSet<crate::streaming::protocol::EventType>>,
) -> bool {
    !matches!(
        msg,
        ServerMessage::InlineImage { .. }
            | ServerMessage::Title { .. }
            | ServerMessage::BadgeChanged { .. }
            | ServerMessage::PointerShapeChanged { .. }
            | ServerMessage::ProgressBarChanged { .. }
            | ServerMessage::CwdChanged { .. }
    ) || should_send(msg, subscriptions)
}

impl StreamingServer {
    /// ST-002 (adversarial round 1): a viewer that leaves with its upload
    /// still in progress releases the daemon staging slot at once — the
    /// daemon's sweep only reclaims an abandoned spool after 30 s, and eight
    /// strands lock uploads out daemon-wide. The claim is released once the
    /// abort has run: until then the pipe holds the leaver's connection, and
    /// another begin is told an upload is in progress. Cleanup does not wait
    /// for the abort, which the pipe's reply deadline bounds.
    pub(super) fn abort_leaving_upload(
        &self,
        session: &Arc<StreamSessionState>,
        client_id: uuid::Uuid,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if session.upload_owner() != Some(client_id) {
            return None;
        }
        let Some(pipe) = self
            .session_factory
            .as_ref()
            .and_then(|factory| factory.upload_pipe(&session.id))
        else {
            session.release_upload(client_id);
            return None;
        };
        let session = Arc::clone(session);
        Some(tokio::spawn(async move {
            let abort = move || {
                let result = pipe.abort();
                session.release_upload(client_id);
                result
            };
            match tokio::task::spawn_blocking(abort).await {
                Ok(Ok(())) => {
                    crate::debug_info!("STREAMING", "aborted a leaving owner's upload daemon-side")
                }
                Ok(Err(err)) => {
                    crate::debug_error!("STREAMING", "disconnect upload-abort failed: {}", err)
                }
                Err(err) => {
                    crate::debug_error!("STREAMING", "disconnect upload-abort join failed: {}", err)
                }
            }
        }))
    }
}
