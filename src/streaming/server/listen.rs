//! Listeners: the HTTP/HTTPS app and the WebSocket-only accept loops.

use super::*;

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

        // Apply auth middleware to API routes only if configured
        let auth_config = ApiAuthConfig {
            api_key: self.config.api_key.clone(),
            http_basic_auth: self.config.http_basic_auth.clone(),
            allow_api_key_in_query: self.config.allow_api_key_in_query,
            allow_legacy_password_hashes: self.config.allow_legacy_password_hashes,
        };
        let auth_throttle = Arc::clone(&self.auth_throttle);
        let api_routes = if auth_config.is_configured() {
            api_routes.layer(axum::middleware::from_fn(move |req, next| {
                let auth_config = auth_config.clone();
                let auth_throttle = Arc::clone(&auth_throttle);
                api_auth_middleware(req, next, auth_config, auth_throttle)
            }))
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
                StaticHostGuard::from_bind_addr(&self.addr),
                static_host_guard_middleware,
            ));
        api_routes
            .merge(static_routes)
            .with_state(self.clone())
            .layer(build_cors_layer(&self.config.allowed_origins))
            .layer(axum::middleware::from_fn(move |req, next| {
                let csp = csp.clone();
                async move { add_security_headers(req, next, &csp).await }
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

        let app = self.build_http_app();

        let listener = tokio_listener(pre_bound, &self.addr).await?;

        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .map_err(|e| StreamingError::ServerError(format!("Server error: {}", e)))?;

        Ok(())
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

        let app = self.build_http_app();

        // Build TLS config for axum-server
        let rustls_config = RustlsConfig::from_der(
            tls_config.certs.iter().map(|c| c.to_vec()).collect(),
            tls_config.key.secret_der().to_vec(),
        )
        .await
        .map_err(|e| StreamingError::ServerError(format!("Failed to create TLS config: {}", e)))?;

        // Start HTTPS server: on the bootstrap-bound listener (ST-023) when
        // handed one, otherwise bind `addr` as before.
        match pre_bound {
            Some(std_listener) => {
                let server =
                    axum_server::from_tcp_rustls(std_listener, rustls_config).map_err(|e| {
                        StreamingError::ServerError(format!("Failed to bind TLS listener: {}", e))
                    })?;
                server
                    .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                    .await
                    .map_err(|e| StreamingError::ServerError(format!("Server error: {}", e)))?;
            }
            None => {
                let addr: std::net::SocketAddr = self.addr.parse().map_err(|e| {
                    StreamingError::ServerError(format!("Invalid address '{}': {}", self.addr, e))
                })?;
                axum_server::bind_rustls(addr, rustls_config)
                    .serve(app.into_make_service_with_connect_info::<std::net::SocketAddr>())
                    .await
                    .map_err(|e| StreamingError::ServerError(format!("Server error: {}", e)))?;
            }
        }

        Ok(())
    }

    /// Start WebSocket-only server (original implementation)
    pub(super) async fn start_websocket_only(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
        let listener = tokio_listener(pre_bound, &self.addr).await?;
        crate::debug_info!(
            "STREAMING",
            "WebSocket-only server listening on {}",
            self.addr
        );

        self.spawn_default_broadcaster();
        self.spawn_idle_reaper();

        self.accept_loop(listener, |stream| async move { Ok(stream) }, "Client")
            .await
    }

    /// Start WebSocket-only server with TLS (WSS)
    pub(super) async fn start_websocket_only_tls(
        self: Arc<Self>,
        pre_bound: Option<std::net::TcpListener>,
    ) -> Result<()> {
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

        self.spawn_default_broadcaster();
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
        U: Fn(TcpStream) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = std::io::Result<S>> + Send + 'static,
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let upgrade = Arc::new(upgrade);
        loop {
            let (stream, addr) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    crate::debug_error!("STREAMING", "Failed to accept connection: {}", e);
                    continue;
                }
            };
            if !self.can_accept_client() {
                log::warn!(
                    "[STREAMING] Max clients reached ({}), rejecting {} connection from {}",
                    self.config.max_clients,
                    label,
                    addr
                );
                let mut stream = stream;
                write_http_refusal(&mut stream, 503, "Service Unavailable", "server full").await;
                continue;
            }
            if let Err(e) = stream.set_nodelay(true) {
                crate::debug_error!("STREAMING", "Failed to set TCP_NODELAY: {}", e);
            }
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

    /// One accepted TCP connection, from slot reservation to session end:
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
        U: Fn(TcpStream) -> Fut,
        Fut: std::future::Future<Output = std::io::Result<S>>,
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        // Reserve a global client slot for the whole handshake so
        // unauthenticated pre-upgrade connections cannot occupy tasks
        // indefinitely, uncapped by max_clients (SEC-004). The guard
        // releases on drop: handshake failure, timeout, or session end.
        if !self.try_add_client() {
            log::warn!(
                "[STREAMING] Max clients reached ({}), rejecting {} connection from {}",
                self.config.max_clients,
                label,
                addr
            );
            let mut stream = stream;
            write_http_refusal(&mut stream, 503, "Service Unavailable", "server full").await;
            return;
        }
        let global_guard = GlobalClientGuard { server: self };

        let stream = match tokio::time::timeout(WS_HANDSHAKE_TIMEOUT, upgrade(stream)).await {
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
        };

        // Accept WebSocket with header callback to capture URI query and validate auth
        let (header_callback, uri_query) = build_ws_header_callback(
            self.config.api_key.clone(),
            self.config.http_basic_auth.clone(),
            self.config.allowed_origins.clone(),
            self.config.allow_api_key_in_query,
            self.config.allow_legacy_password_hashes,
            Arc::clone(&self.auth_throttle),
            Some(addr),
        );
        // The tungstenite `Callback` trait fixes `ErrorResponse` as
        // `HttpResponse<Option<String>>` — we cannot box or shrink it
        // without violating the external API contract.
        let ws_stream = match tokio::time::timeout(
            WS_HANDSHAKE_TIMEOUT,
            accept_hdr_async_with_config(stream, header_callback, ws_accept_config()),
        )
        .await
        {
            Ok(Ok(ws_stream)) => ws_stream,
            Ok(Err(e)) => {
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

        let query_str = uri_query.lock().take();
        let params = ConnectionParams::from_uri_query(query_str.as_deref());
        if let Err(e) = self
            .handle_ws_connection(ws_stream, &params, global_guard, label, Some(addr))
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
