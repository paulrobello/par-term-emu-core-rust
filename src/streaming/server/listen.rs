//! Listeners: the HTTP/HTTPS app and the WebSocket-only accept loops.

use super::*;

/// An accepted WebSocket with the request's query string, or why not.
type WsAccept<'s, S> = std::result::Result<
    (
        tokio_tungstenite::WebSocketStream<&'s mut verify::Prefixed<S>>,
        Arc<Mutex<Option<String>>>,
    ),
    Box<tokio_tungstenite::tungstenite::Error>,
>;

/// How long a shut down HTTP(S) listener waits for open requests to finish.
const HTTP_SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// Serve on the pre-bound bootstrap listener when given (ST-023), otherwise
/// bind `addr`. A std listener must be moved into non-blocking mode before
/// tokio adopts it; the mode bit sits on the shared open file description,
/// and the bootstrap caller drops its std handle once this conversion owns
/// the socket.
#[cfg(feature = "streaming")]
async fn tokio_listener(
    pre_bound: Option<std::net::TcpListener>,
    addr: &str,
) -> Result<TcpListener> {
    match pre_bound {
        Some(std_listener) => {
            std_listener.set_nonblocking(true).map_err(|e| {
                StreamingError::ServerError(format!(
                    "Failed to set the pre-bound listener handoff: {}",
                    e
                ))
            })?;
            TcpListener::from_std(std_listener).map_err(|e| {
                StreamingError::ServerError(format!(
                    "Failed to adopt the pre-bound listener: {}",
                    e
                ))
            })
        }
        None => TcpListener::bind(addr)
            .await
            .map_err(|e| StreamingError::ServerError(format!("Failed to bind: {}", e))),
    }
}

/// Write a minimal HTTP refusal to a raw connection that has not yet
/// negotiated anything (IMP-008): an over-cap client learns the server is
/// full with a 503 instead of a bare drop or a 101-then-reset. Best-effort
/// and bounded: the connection is about to close regardless.
#[cfg(feature = "streaming")]
async fn write_http_refusal<S>(stream: &mut S, status: u16, reason: &'static str, body: &str)
where
    S: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.flush().await;
    })
    .await;
}

/// Answer 503, then close. The request is drained first for a moment: a
/// close with unread input resets the connection and can lose the reply.
#[cfg(feature = "streaming")]
async fn refuse_full<S>(stream: &mut S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    write_http_refusal(stream, 503, "Service Unavailable", "server full").await;
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = stream.shutdown().await;
        let mut sink = [0u8; 1024];
        let mut left = 64 * 1024;
        while left > 0 {
            match stream.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => left -= n.min(left),
            }
        }
    })
    .await;
}

impl StreamingServer {
    /// Build the full HTTP application (API routes + static frontend)
    /// shared by the plain and TLS listeners.
    ///
    /// API routes get the auth middleware when any auth method is
    /// configured; static file serving stays unprotected so the browser can
    /// load the page before authenticating the WebSocket. Every response —
    /// API and static alike — carries the anti-framing headers (SEC-010)
    /// and the CORS layer.
    #[cfg(feature = "streaming")]
    pub(super) fn build_http_app(self: &Arc<Self>) -> axum::Router {
        use axum::{routing::get, Router};

        // Build API routes (protected by auth)
        let api_routes = Router::new()
            .route("/ws", get(ws_handler))
            .route("/sessions", get(sessions_handler))
            .route("/stats", get(stats_ws_handler));

        // Apply auth middleware to API routes if configured
        let auth_config = ApiAuthConfig {
            api_key: self.config.api_key.clone(),
            http_basic_auth: self.config.http_basic_auth.clone(),
            allow_api_key_in_query: self.config.allow_api_key_in_query,
            allow_legacy_password_hashes: self.config.allow_legacy_password_hashes,
        };
        let auth_throttle = Arc::clone(&self.auth_throttle);
        // A browser never prompts for a password on a WebSocket 401, so
        // with Basic Auth the page itself has to issue the challenge.
        let page_auth = auth_config
            .http_basic_auth
            .is_some()
            .then(|| (auth_config.clone(), Arc::clone(&auth_throttle)));
        let tls = self.config.tls.is_some();
        let api_routes = if auth_config.is_configured() {
            let cookie_server = Arc::clone(self);
            api_routes.layer(axum::middleware::from_fn(
                move |req: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
                    let auth_config = auth_config.clone();
                    let auth_throttle = Arc::clone(&auth_throttle);
                    let server = Arc::clone(&cookie_server);
                    async move {
                        // RC-031: the page's cookie opens the WebSocket
                        // upgrade and no other route.
                        if auth_config.http_basic_auth.is_some()
                            && req.uri().path() == "/ws"
                            && server.page_sessions.admits_upgrade(
                                req.headers(),
                                req.uri(),
                                tls,
                                server.config.allowed_origins.as_deref(),
                            )
                        {
                            let peer = req
                                .extensions()
                                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                                .map(|info| info.0.ip());
                            auth_throttle.lock().record_success(peer);
                            return next.run(req).await;
                        }
                        api_auth_middleware(req, next, auth_config, auth_throttle).await
                    }
                },
            ))
        } else {
            api_routes
        };

        // Merge API routes with static file serving; on a loopback bind the
        // static fallback carries a Host allowlist (SEC-003, DNS-rebinding
        // defense) — the API routes keep their own auth/origin checks.
        let csp = csp_header_value(self.config.csp_connect_origins.as_deref());
        // ST-009: the confined static service replaces ServeDir — every
        // resolved path must stay under the canonical web root, so a link
        // planted in the root can no longer publish files outside it.
        let static_server = Arc::clone(self);
        let static_routes = Router::new()
            .fallback_service(tower::service_fn(
                move |req: axum::http::Request<axum::body::Body>| {
                    let static_server = Arc::clone(&static_server);
                    async move {
                        Ok::<_, std::convert::Infallible>(
                            serve_web_root_file(static_server, req).await,
                        )
                    }
                },
            ))
            .layer(axum::middleware::from_fn_with_state(
                StaticHostGuard::from_bind_addr(&self.addr)
                    .admitting(self.config.allowed_origins.as_deref()),
                static_host_guard_middleware,
            ));
        let cookie_server = Arc::clone(self);
        let static_routes = match page_auth {
            Some((auth_config, auth_throttle)) => {
                static_routes.layer(axum::middleware::from_fn(
                    move |mut req: axum::http::Request<axum::body::Body>,
                          next: axum::middleware::Next| {
                        let auth_config = auth_config.clone();
                        let auth_throttle = Arc::clone(&auth_throttle);
                        let server = Arc::clone(&cookie_server);
                        async move {
                            // Documents only: assets need no prompt, and
                            // browsers fetch some of them without credentials.
                            let path = req.uri().path();
                            let resolved = resolve_web_file(&server.config.web_root, path);
                            let document = is_document(path, &resolved);
                            req.extensions_mut().insert(resolved);
                            if document {
                                // Only a page load starts a session.
                                let loads = req.method() == axum::http::Method::GET;
                                let authority = super::page_session::request_authority(
                                    req.headers(),
                                    req.uri(),
                                )
                                .map(str::to_owned);
                                let mut response =
                                    api_auth_middleware(req, next, auth_config, auth_throttle)
                                        .await;
                                let served = response.status().is_success()
                                    || response.status() == axum::http::StatusCode::NOT_MODIFIED;
                                let passed = response
                                    .extensions()
                                    .get::<super::page_session::BasicAuthPassed>()
                                    .is_some();
                                if let Some(cookie) = authority
                                    .filter(|_| loads && served && passed)
                                    .and_then(|a| server.page_sessions.set_cookie(&a, tls))
                                    .and_then(|c| axum::http::HeaderValue::from_str(&c).ok())
                                {
                                    response
                                        .headers_mut()
                                        .append(axum::http::header::SET_COOKIE, cookie);
                                }
                                response
                            } else {
                                next.run(req).await
                            }
                        }
                    },
                ))
            }
            None => static_routes,
        };
        let stall_limit = self.send_stall_limit();
        api_routes
            .merge(static_routes)
            .with_state(self.clone())
            .layer(build_cors_layer(&self.config.allowed_origins))
            .layer(axum::middleware::from_fn(move |req, next| {
                let csp = csp.clone();
                async move { add_security_headers(req, next, &csp).await }
            }))
            // Outermost, so that a refused request counts too.
            .layer(axum::middleware::from_fn(move |req, next| {
                super::http2_idle::track(stall_limit, req, next)
            }))
    }

    /// Start server with HTTP static file serving using Axum
    #[cfg(feature = "streaming")]
    pub(super) async fn start_with_http(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
        crate::debug_info!("STREAMING", "Server with HTTP listening on {}", self.addr);

        self.spawn_default_broadcaster();
        self.spawn_idle_reaper();

        let handle = axum_server::Handle::new();
        let service = self
            .build_http_app()
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = self.http_server(pre_bound, handle.clone()).await?;
        let serve = server
            .acceptor(stall::ProgressAcceptor(self.send_stall_limit()))
            .serve(service);
        self.serve_until_shutdown(handle, serve).await
    }

    /// Start server with HTTPS/TLS static file serving using Axum
    #[cfg(feature = "streaming")]
    pub(super) async fn start_with_https(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
        use axum_server::tls_rustls::RustlsConfig;

        let tls_config = self
            .config
            .tls
            .as_ref()
            .ok_or_else(|| StreamingError::ServerError("TLS config required".to_string()))?;

        crate::debug_info!(
            "STREAMING",
            "Server with HTTPS/TLS listening on {}",
            self.addr
        );

        self.spawn_default_broadcaster();
        self.spawn_idle_reaper();

        // Build TLS config for axum-server
        let rustls_config = RustlsConfig::from_der(
            tls_config.certs.iter().map(|c| c.to_vec()).collect(),
            tls_config.key.secret_der().to_vec(),
        )
        .await
        .map_err(|e| StreamingError::ServerError(format!("Failed to create TLS config: {}", e)))?;

        let handle = axum_server::Handle::new();
        let service = self
            .build_http_app()
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = self.http_server(pre_bound, handle.clone()).await?;
        let acceptor = axum_server::tls_rustls::RustlsAcceptor::new(rustls_config)
            .acceptor(stall::ProgressAcceptor(self.send_stall_limit()));
        let serve = server.acceptor(acceptor).serve(service);
        self.serve_until_shutdown(handle, serve).await
    }

    #[cfg(feature = "streaming")]
    fn send_stall_limit(&self) -> Duration {
        super::stall::send_stall_limit(
            super::ws_session::Keepalive::new(self.config.keepalive_interval).deadline(),
        )
    }

    /// The HTTP(S) server on the bootstrap-bound listener (ST-023) when
    /// handed one, otherwise bound to `addr`, which resolves a host name.
    ///
    /// A client gets `WS_HANDSHAKE_TIMEOUT` to finish a request head: the
    /// first one with the protocol detection before it, then each later one
    /// on a kept-alive connection. Neither limit touches a request body or
    /// an upgraded WebSocket. [`super::http2_idle`] bounds an idle HTTP/2
    /// connection the same way.
    #[cfg(feature = "streaming")]
    async fn http_server(
        &self,
        pre_bound: Option<std::net::TcpListener>,
        handle: axum_server::Handle<std::net::SocketAddr>,
    ) -> Result<axum_server::Server<std::net::SocketAddr>> {
        let listener = tokio_listener(pre_bound, &self.addr)
            .await?
            .into_std()
            .map_err(|e| {
                StreamingError::ServerError(format!("Failed to hand over the listener: {}", e))
            })?;
        let mut server = axum_server::from_tcp(listener)
            .map_err(|e| StreamingError::ServerError(format!("Failed to bind: {}", e)))?
            .first_request_timeout(WS_HANDSHAKE_TIMEOUT)
            .accept_error_handler(|_peer, e| {
                log::debug!("[STREAMING] HTTP accept failed: {}", e);
            })
            .handle(handle);
        server
            .http_builder()
            .http1()
            .header_read_timeout(WS_HANDSHAKE_TIMEOUT);
        Ok(server)
    }

    /// Serve until shutdown. The listener closes at once; the grace bounds a
    /// connection that never finishes its request.
    #[cfg(feature = "streaming")]
    async fn serve_until_shutdown(
        &self,
        handle: axum_server::Handle<std::net::SocketAddr>,
        serve: impl std::future::Future<Output = std::io::Result<()>>,
    ) -> Result<()> {
        let stopper = async {
            self.shutdown_requested().await;
            handle.graceful_shutdown(Some(HTTP_SHUTDOWN_GRACE));
            std::future::pending::<()>().await
        };
        tokio::select! {
            result = serve => result
                .map_err(|e| StreamingError::ServerError(format!("Server error: {}", e))),
            _ = stopper => Ok(()),
        }
    }

    /// Start WebSocket-only server (original implementation)
    pub(super) async fn start_websocket_only(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
        // Before anything that can fail: the output queue needs its reader.
        self.spawn_default_broadcaster();
        let listener = tokio_listener(pre_bound, &self.addr).await?;
        crate::debug_info!(
            "STREAMING",
            "WebSocket-only server listening on {}",
            self.addr
        );

        self.spawn_idle_reaper();

        self.accept_loop(listener, |stream| async move { Ok(stream) }, "Client")
            .await
    }

    /// Start WebSocket-only server with TLS (WSS)
    pub(super) async fn start_websocket_only_tls(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
        self.spawn_default_broadcaster();
        let tls_config = self
            .config
            .tls
            .as_ref()
            .ok_or_else(|| StreamingError::ServerError("TLS config required".to_string()))?;

        let rustls_config = tls_config.build_rustls_config()?;
        let acceptor = TlsAcceptor::from(Arc::new(rustls_config));

        let listener = tokio_listener(pre_bound, &self.addr).await?;
        crate::debug_info!(
            "STREAMING",
            "WebSocket-only server with TLS (WSS) listening on {}",
            self.addr
        );

        self.spawn_idle_reaper();

        self.accept_loop(
            listener,
            move |stream| {
                let acceptor = acceptor.clone();
                async move { acceptor.accept(stream).await }
            },
            "TLS Client",
        )
        .await
    }

    /// The accept loop shared by the plain and TLS WebSocket-only
    /// listeners. `upgrade` is the transport handshake: identity for plain
    /// TCP, the TLS accept for WSS. `label` names the transport in logs.
    pub(super) async fn accept_loop<U, Fut, S>(
        self: Arc<Self>,
        listener: TcpListener,
        upgrade: U,
        label: &'static str,
    ) -> Result<()>
    where
        U: Fn(ProgressIo<TcpStream>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::io::Result<S>> + Send + 'static,
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let upgrade = Arc::new(upgrade);
        loop {
            let (stream, addr) = next_accepted(|| listener.accept()).await;
            stall::set_nodelay(&stream);
            crate::debug_info!("STREAMING", "New {} connection from {}", label, addr);
            let server = Arc::clone(&self);
            let upgrade = Arc::clone(&upgrade);
            tokio::spawn(async move {
                server
                    .serve_connection(stream, addr, upgrade.as_ref(), label)
                    .await;
            });
        }
    }

    /// Register a pending handshake, dropping the oldest one at the bound.
    /// The receiver resolves when this handshake is the one dropped.
    pub(super) fn admit_handshake(&self) -> tokio::sync::oneshot::Receiver<()> {
        let bound = self.config.max_clients.max(1);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut pending = self.pending_handshakes.lock();
        // A finished handshake dropped its receiver.
        pending.retain(|waiting| !waiting.is_closed());
        while pending.len() >= bound {
            pending.pop_front();
        }
        pending.push_back(tx);
        rx
    }

    /// The WebSocket handshake of the WebSocket-only listeners, header
    /// auth included.
    pub(super) async fn ws_handshake<'s, S>(
        &self,
        stream: &'s mut verify::Prefixed<S>,
        addr: std::net::SocketAddr,
        limit: Duration,
    ) -> std::result::Result<WsAccept<'s, S>, tokio::time::error::Elapsed>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        // The callback refuses a foreign Origin and admits an API key before
        // it looks at the password; hashing for those would only queue them.
        let settled = |req: &WsHandshakeRequest| {
            let origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
            !check_ws_origin(origin, self.config.allowed_origins.as_deref())
                || validate_ws_handshake_auth(
                    req,
                    self.config.api_key.as_deref(),
                    None,
                    self.config.allow_api_key_in_query,
                    self.config.allow_legacy_password_hashes,
                )
        };
        let basic_verdict = stream
            .preverify(
                self.config.http_basic_auth.as_ref(),
                self.config.allow_legacy_password_hashes,
                limit,
                settled,
            )
            .await?;
        // Accept WebSocket with header callback to capture URI query and
        // validate auth.
        let (header_callback, uri_query) = build_ws_header_callback(
            self.config.api_key.clone(),
            self.config.http_basic_auth.clone(),
            self.config.allowed_origins.clone(),
            self.config.allow_api_key_in_query,
            self.config.allow_legacy_password_hashes,
            Arc::clone(&self.auth_throttle),
            Some(addr),
            basic_verdict,
        );
        // Borrowed, so a refusal can still be written afterwards.
        // The tungstenite `Callback` trait fixes `ErrorResponse` as
        // `HttpResponse<Option<String>>` — we cannot box or shrink it
        // without violating the external API contract.
        tokio::time::timeout(
            limit,
            accept_hdr_async_with_config(stream, header_callback, ws_accept_config()),
        )
        .await
        .map(|accepted| accepted.map(|ws| (ws, uri_query)).map_err(Box::new))
    }

    /// One accepted TCP connection, from handshake to session end:
    /// the transport handshake and the WebSocket handshake (with
    /// header-callback auth), each under `WS_HANDSHAKE_TIMEOUT`, then the
    /// session.
    pub(super) async fn serve_connection<U, Fut, S>(
        self: &Arc<Self>,
        stream: TcpStream,
        addr: std::net::SocketAddr,
        upgrade: &U,
        label: &'static str,
    ) where
        U: Fn(ProgressIo<TcpStream>) -> Fut,
        Fut: std::future::Future<Output = std::io::Result<S>>,
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        // Unauthenticated connections are bounded separately from viewer
        // slots (SEC-004): they must not lock viewers out, so at the bound
        // the oldest handshake is dropped, and the viewer slot is reserved
        // only once the handshake (and its auth) succeeded.
        let evicted = self.admit_handshake();
        let socket = stream;
        let progress = Progress::default();
        progress.set_socket(&socket);
        let stream = ProgressIo::with_progress(socket, progress.clone());
        let stream = tokio::select! {
            _ = evicted => {
                log::warn!(
                    "[STREAMING] too many pending {} handshakes, dropped the oldest from {}",
                    label,
                    addr
                );
                return;
            }
            upgraded = tokio::time::timeout(WS_HANDSHAKE_TIMEOUT, upgrade(stream)) => match upgraded {
                Ok(Ok(stream)) => stream,
                Ok(Err(e)) => {
                    // IMP-004: a transport handshake that fails (a port probe
                    // that never speaks TLS, a scan) is routine, not an
                    // operator-actionable error.
                    log::debug!(
                        "[STREAMING] {} transport handshake failed from {}: {}",
                        label,
                        addr,
                        e
                    );
                    return;
                }
                Err(_) => {
                    log::warn!(
                        "[STREAMING] {} transport handshake timed out from {} after {}s",
                        label,
                        addr,
                        WS_HANDSHAKE_TIMEOUT.as_secs()
                    );
                    return;
                }
            },
        };

        // Over the cap: refused after the transport handshake, so a TLS
        // client can read it, and before any password is hashed.
        if !self.can_accept_client() {
            log::warn!(
                "[STREAMING] Max clients reached ({}), rejecting {} connection from {}",
                self.config.max_clients,
                label,
                addr
            );
            let mut stream = stream;
            let evicted = self.admit_handshake();
            tokio::select! {
                _ = evicted => {}
                _ = refuse_full(&mut stream) => {}
            }
            return;
        }

        // A password hash is computed before the handshake, whose header
        // callback runs synchronously on a runtime worker.
        let mut stream = verify::Prefixed::new(stream);
        let evicted = self.admit_handshake();
        let handshake = tokio::select! {
            _ = evicted => return,
            handshake = self.ws_handshake(&mut stream, addr, WS_HANDSHAKE_TIMEOUT) => handshake,
        };
        let (ws_stream, uri_query) = match handshake {
            Ok(Ok(accepted)) => accepted,
            Ok(Err(e)) => {
                // tungstenite refuses these before the header callback runs
                // and sends nothing (ST-016).
                use tokio_tungstenite::tungstenite::error::{Error, ProtocolError};
                match *e {
                    Error::Protocol(ProtocolError::MissingSecWebSocketVersionHeader) => {
                        write_http_refusal(
                            &mut stream,
                            426,
                            "Upgrade Required\r\nSec-WebSocket-Version: 13",
                            "Unsupported Sec-WebSocket-Version",
                        )
                        .await;
                    }
                    Error::Protocol(
                        ProtocolError::MissingSecWebSocketKey
                        | ProtocolError::InvalidSecWebSocketKey,
                    ) => {
                        write_http_refusal(
                            &mut stream,
                            400,
                            "Bad Request",
                            "Sec-WebSocket-Key must base64-decode to 16 bytes",
                        )
                        .await;
                    }
                    _ => {}
                }
                // IMP-004: a handshake that never started (a bare TCP
                // readiness probe or port scan) is routine traffic, not an
                // operator-actionable error; anything else is a client
                // misconfiguration and warns.
                let text = e.to_string();
                if text.contains("Handshake not finished") {
                    log::debug!("[STREAMING] {} probe handshake from {}: {}", label, addr, e);
                } else {
                    log::warn!(
                        "[STREAMING] {} WebSocket handshake failed from {}: {}",
                        label,
                        addr,
                        e
                    );
                }
                return;
            }
            Err(_) => {
                log::warn!(
                    "[STREAMING] {} WebSocket handshake timed out from {} after {}s",
                    label,
                    addr,
                    WS_HANDSHAKE_TIMEOUT.as_secs()
                );
                return;
            }
        };

        if !self.try_add_client() {
            log::warn!(
                "[STREAMING] Max clients reached ({}), rejecting {} connection from {}",
                self.config.max_clients,
                label,
                addr
            );
            let mut ws_stream = ws_stream;
            let linger = self
                .send_bounded(
                    &progress,
                    ws_stream.close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                        code: 1013.into(),
                        reason: "server full".into(),
                    })),
                )
                .await;
            drop(ws_stream);
            Self::linger(linger).await;
            return;
        }
        let global_guard = GlobalClientGuard { server: self };

        let query_str = uri_query.lock().take();
        let params = ConnectionParams::from_uri_query(query_str.as_deref());
        if let Err(e) = self
            .handle_ws_connection(
                ws_stream,
                &params,
                global_guard,
                progress,
                label,
                Some(addr),
            )
            .await
        {
            // IMP-002/ST-020: a refused session (unknown pane, unreachable
            // daemon, full session) is an expected condition — the client
            // was told why with an Error message and a close frame, so the
            // log stays at WARN; real session-loop failures still log at
            // ERROR from inside the loop.
            log::warn!(
                "[STREAMING] {} connection refused for {}: {}",
                label,
                addr,
                e
            );
        }
    }
}

/// Longest wait between accept attempts while the listener keeps failing.
const MAX_ACCEPT_BACKOFF: Duration = Duration::from_secs(1);

/// The next connection. An error about one peer is retried at once; any
/// other (no free descriptor or memory) lasts, so it waits longer each time,
/// which also bounds the log.
async fn next_accepted<T, Fut>(mut accept: impl FnMut() -> Fut) -> T
where
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    use std::io::ErrorKind;
    let mut backoff = Duration::from_millis(100);
    loop {
        match accept().await {
            Ok(accepted) => return accepted,
            Err(e) => {
                crate::debug_error!("STREAMING", "Failed to accept connection: {}", e);
                if !matches!(
                    e.kind(),
                    ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                        | ErrorKind::ConnectionRefused
                        | ErrorKind::Interrupted
                ) {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_ACCEPT_BACKOFF);
                }
            }
        }
    }
}

#[cfg(test)]
mod accept_tests {
    use super::next_accepted;
    use std::io::{Error, ErrorKind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Calls made in `within` when every accept fails with `error`.
    async fn calls(error: fn() -> Error, within: Duration) -> usize {
        let calls = AtomicUsize::new(0);
        let accept = || {
            let n = calls.fetch_add(1, Ordering::Relaxed);
            assert!(n < 1000, "spinning");
            async {
                // Lets the deadline run even if the loop never waits.
                tokio::task::yield_now().await;
                Err::<(), _>(error())
            }
        };
        // The deadline drops the loop mid-wait, as shutdown does.
        assert!(tokio::time::timeout(within, next_accepted(accept))
            .await
            .is_err());
        calls.load(Ordering::Relaxed)
    }

    /// sa-05: EMFILE stays until a descriptor closes, so retrying at once
    /// spins a core and floods the log.
    #[tokio::test(start_paused = true)]
    async fn a_lasting_accept_error_backs_off() {
        let out_of_files = || Error::from_raw_os_error(24);
        let started = std::time::Instant::now();
        let made = calls(out_of_files, Duration::from_secs(10)).await;
        assert!((10..=20).contains(&made), "{made} accept calls in 10 s");
        // timing: virtual time.
        assert!(started.elapsed() < Duration::from_secs(5), "virtual time");
    }

    #[tokio::test]
    async fn a_dropped_peer_is_retried_at_once() {
        let calls = AtomicUsize::new(0);
        let accepted = next_accepted(|| {
            let n = calls.fetch_add(1, Ordering::Relaxed);
            async move {
                if n < 3 {
                    Err(Error::from(ErrorKind::ConnectionAborted))
                } else {
                    Ok(n)
                }
            }
        });
        let accepted = tokio::time::timeout(Duration::from_millis(40), accepted).await;
        assert_eq!(accepted.ok(), Some(3));
    }
}
