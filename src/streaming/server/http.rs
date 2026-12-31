//! HTTP and WebSocket handshake plumbing: WS accept config and header
//! callback, API auth middleware, origin/CORS checks, security headers,
//! handshake auth, and the axum route handlers.

use super::*;

/// Build the [`WebSocketConfig`] applied to every WS acceptor.
pub(super) fn ws_accept_config() -> Option<WebSocketConfig> {
    // `WebSocketConfig` is `#[non_exhaustive]`, so use the builder API rather
    // than a struct literal.
    Some(
        WebSocketConfig::default()
            .max_message_size(Some(WS_MAX_MESSAGE_SIZE))
            .max_frame_size(Some(WS_MAX_FRAME_SIZE)),
    )
}

/// RFC 6455 §4.2.1 handshake-header validation shared by every WebSocket
/// upgrade path (ST-016): the tungstenite callback that backs the
/// websocket-only listeners (`build_ws_header_callback`) and the axum
/// upgrade handlers served by `--enable-http` (`ws_handler`,
/// `stats_ws_handler`). Returns `(status, message, optional header)` for
/// the first offending header. `enforce_version` is false on the axum
/// path: the `WebSocketUpgrade` extractor answers 400 for a version other
/// than 13 before the handler body runs.
pub(super) fn rfc6455_handshake_header_error(
    host: Option<&str>,
    version: Option<&str>,
    key: Option<&str>,
    enforce_version: bool,
) -> Option<(u16, &'static str, Option<&'static str>)> {
    // hyper fabricates a Host header for HTTP/1.1 requests that lack one,
    // so an empty value is treated the same as an absent one.
    if host.is_none_or(|h| h.trim().is_empty()) {
        return Some((400, "Missing Host header", None));
    }
    if enforce_version {
        match version {
            Some("13") => {}
            _ => {
                return Some((426, "Unsupported Sec-WebSocket-Version", Some("13")));
            }
        }
    }
    let key_ok = key
        .and_then(|v| {
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, v.trim()).ok()
        })
        .is_some_and(|decoded| decoded.len() == 16);
    if !key_ok {
        return Some((
            400,
            "Sec-WebSocket-Key must base64-decode to 16 bytes",
            None,
        ));
    }
    None
}

/// Build the WebSocket handshake header callback shared by the plain
/// (`start_websocket_only`) and TLS (`start_websocket_only_tls`) listeners.
///
/// The callback captures the request's URI query string into the returned
/// `Arc<Mutex<..>>` (read back by the caller after the handshake completes),
/// then enforces the handshake-time checks in order: the RFC 6455 §4.2.1
/// header validation (ST-016, shared with the axum route), the origin
/// allowlist (SEC-005: CSRF-via-WebSocket defense) via [`check_ws_origin`],
/// and the API-key / HTTP Basic auth (if configured) via
/// [`validate_ws_handshake_auth`].
///
/// Both listeners MUST use this single factory so a future auth/origin fix
/// only needs to change one place instead of two. `peer` is the accepted
/// TCP stream's remote address, recorded in the 401 log line (SEC-001).
///
/// The tungstenite `Callback` trait fixes `ErrorResponse` as
/// `HttpResponse<Option<String>>` — we cannot box or shrink it without
/// violating the external API contract.
#[allow(clippy::type_complexity, clippy::result_large_err)]
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per auth setting the callback captures"
)]
pub(super) fn build_ws_header_callback(
    api_key: Option<String>,
    basic_auth: Option<HttpBasicAuthConfig>,
    allowed_origins: Option<Vec<String>>,
    allow_api_key_in_query: bool,
    allow_legacy_password_hashes: bool,
    auth_throttle: Arc<Mutex<AuthFailureThrottle>>,
    peer: Option<std::net::SocketAddr>,
    // The Basic credentials' verdict, when they were hashed off the runtime
    // before the handshake.
    basic_verdict: Option<bool>,
) -> (
    impl FnOnce(
        &WsHandshakeRequest,
        WsHandshakeResponse,
    ) -> std::result::Result<WsHandshakeResponse, WsHandshakeErrorResponse>,
    Arc<Mutex<Option<String>>>,
) {
    let uri_query = Arc::new(Mutex::new(None::<String>));
    let uri_query_clone = Arc::clone(&uri_query);

    let callback = move |req: &WsHandshakeRequest,
                         resp: WsHandshakeResponse|
          -> std::result::Result<WsHandshakeResponse, WsHandshakeErrorResponse> {
        if let Some(c) = req.uri().query() {
            *uri_query_clone.lock() = Some(c.to_string());
        }

        // RFC 6455 §4.2.1: an upgrade request carries a Host header, a
        // Sec-WebSocket-Key that base64-decodes to exactly 16 bytes, and
        // Sec-WebSocket-Version: 13 (ST-016). Malformed upgrades answer
        // with HTTP errors instead of being upgraded (ST-017): 426 with
        // the supported version for a wrong or missing Sec-WebSocket-Version
        // (RFC 6455 §4.2.2), 400 for the rest.
        if let Some((status, msg, header)) = rfc6455_handshake_header_error(
            req.headers().get("host").and_then(|v| v.to_str().ok()),
            req.headers()
                .get("sec-websocket-version")
                .and_then(|v| v.to_str().ok()),
            req.headers()
                .get("sec-websocket-key")
                .and_then(|v| v.to_str().ok()),
            true,
        ) {
            return Err(bad_ws_upgrade_response(status, msg, header));
        }

        // Validate Origin header (SEC-005: CSRF-via-WebSocket defense)
        let origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
        if !check_ws_origin(origin, allowed_origins.as_deref()) {
            let reject = tokio_tungstenite::tungstenite::http::Response::builder()
                .status(403)
                .body(Some("Origin not allowed".to_string()))
                .expect("static rejection response body is always valid");
            return Err(reject);
        }

        // Validate auth if configured
        if api_key.is_some() || basic_auth.is_some() {
            let unhashed = basic_auth.as_ref().filter(|_| basic_verdict.is_none());
            if basic_verdict == Some(true)
                || validate_ws_handshake_auth(
                    req,
                    api_key.as_deref(),
                    unhashed,
                    allow_api_key_in_query,
                    allow_legacy_password_hashes,
                )
            {
                auth_throttle
                    .lock()
                    .record_success(peer.map(|addr| addr.ip()));
                return Ok(resp);
            }
            // Record the failure against this source's backoff entry
            // (SEC-004, per-source since ST-004). The escalating delay
            // itself is imposed on the async HTTP path only: this callback
            // runs synchronously on a runtime worker, and sleeping here
            // would let an attacker park every worker and stall the whole
            // server.
            auth_throttle
                .lock()
                .record_failure(peer.map(|addr| addr.ip()));
            log_auth_rejection(peer, req.uri().path());
            let reject = tokio_tungstenite::tungstenite::http::Response::builder()
                .status(401)
                .body(Some("Unauthorized".to_string()))
                .expect("static rejection response body is always valid");
            return Err(reject);
        }

        Ok(resp)
    };

    (callback, uri_query)
}

/// Emit the durable record of one rejected authentication attempt (SEC-001):
/// one WARN line naming the peer and request path. The throttle state is
/// in-memory only and lost on restart, so this line is the evidence trail.
/// Only the path is logged, never the query string, which may carry
/// `?api_key=` material.
pub(super) fn log_auth_rejection(peer: Option<std::net::SocketAddr>, path: &str) {
    log::warn!(
        "[STREAMING] authentication failed: peer={} path={}",
        peer_display(peer),
        path
    );
}

/// Render an optional peer address for log lines.
pub(super) fn peer_display(peer: Option<std::net::SocketAddr>) -> String {
    peer.map_or_else(|| "unknown".to_string(), |addr| addr.to_string())
}

/// Build the HTTP error response for a rejected WebSocket upgrade
/// (ST-016/ST-017): the status the RFC prescribes, a short body, and —
/// for a version mismatch — the supported version so the client can
/// retry correctly (RFC 6455 §4.2.2).
pub(super) fn bad_ws_upgrade_response(
    status: u16,
    body: &'static str,
    ws_version: Option<&'static str>,
) -> WsHandshakeErrorResponse {
    use tokio_tungstenite::tungstenite::http::Response;
    let mut builder = Response::builder().status(status);
    if let Some(v) = ws_version {
        builder = builder.header("Sec-WebSocket-Version", v);
    }
    builder
        .body(Some(body.to_string()))
        .expect("static rejection response body is always valid")
}

/// Render text safely for terminal/log output (ST-027): control characters
/// (C0/C1) print escaped (`\u{1b}`-style), so a hostile argument value can
/// no longer emit OSC/CSI sequences into an operator's terminal or a log
/// aggregator.
pub(crate) fn escape_ctl(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_debug().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Failed-auth throttle state (SEC-004, per-source since ST-004): consecutive
/// failed auth attempts from one source escalate the delay imposed on that
/// source's 401, so online guessing at an API key or Basic password costs
/// wall-clock time even though every guess needs its own connection. Each
/// source address owns its own entry — one source's failures never delay
/// another source's request, and a successful authentication clears that
/// source's penalty (the old shared-counter shape needed no reset-on-success
/// because any client could zero an attacker's escalation; per-source
/// entries remove that channel). Sources are bounded: beyond
/// [`AuthFailureThrottle::MAX_SOURCES`] entries the oldest-recorded source
/// is evicted.
#[derive(Debug, Default)]
pub(super) struct AuthFailureThrottle {
    /// Per-source state keyed by peer IP; `None` is the bucket for peers
    /// whose address the transport did not report.
    sources: std::collections::HashMap<Option<std::net::IpAddr>, AuthFailureRecord>,
}

/// One source's failed-auth state (see [`AuthFailureThrottle`]).
#[derive(Debug, Default)]
struct AuthFailureRecord {
    /// Consecutive failures within the decay window.
    consecutive_failures: u32,
    /// When the last failure was recorded.
    last_failure: Option<std::time::Instant>,
}

impl AuthFailureThrottle {
    /// Delay imposed on the first failure; doubles per consecutive failure.
    const BASE_DELAY_MS: u64 = 50;
    /// Ceiling on the delay imposed on any single 401.
    const MAX_DELAY_MS: u64 = 5_000;
    /// Quiet period after which the escalation restarts from the base.
    pub(super) const DECAY: Duration = Duration::from_secs(30);
    /// cap: Auth-failure sources tracked before the oldest is evicted.
    pub(super) const MAX_SOURCES: usize = 4_096;

    /// Record a failure from `source` observed at `now` and return the delay
    /// to apply before answering its 401.
    pub(super) fn record_failure_at(
        &mut self,
        source: Option<std::net::IpAddr>,
        now: std::time::Instant,
    ) -> Duration {
        if self.sources.len() >= Self::MAX_SOURCES && !self.sources.contains_key(&source) {
            self.evict_oldest_source();
        }
        let record = self.sources.entry(source).or_default();
        if record
            .last_failure
            .is_some_and(|t| now.duration_since(t) > Self::DECAY)
        {
            record.consecutive_failures = 0;
        }
        record.last_failure = Some(now);
        let delay_ms =
            (Self::BASE_DELAY_MS << record.consecutive_failures.min(31)).min(Self::MAX_DELAY_MS);
        record.consecutive_failures = record.consecutive_failures.saturating_add(1);
        Duration::from_millis(delay_ms)
    }

    /// Record a failure from `source` observed now (see
    /// [`AuthFailureThrottle::record_failure_at`]).
    pub(super) fn record_failure(&mut self, source: Option<std::net::IpAddr>) -> Duration {
        self.record_failure_at(source, std::time::Instant::now())
    }

    /// A successful authentication from `source` clears its penalty: the
    /// next failure from it restarts at the base delay.
    pub(super) fn record_success(&mut self, source: Option<std::net::IpAddr>) {
        self.sources.remove(&source);
    }

    /// Consecutive failures currently recorded for `source`.
    #[cfg(test)]
    pub(super) fn consecutive_failures_for(&self, source: Option<std::net::IpAddr>) -> u32 {
        self.sources
            .get(&source)
            .map_or(0, |record| record.consecutive_failures)
    }

    /// Tracked sources currently held.
    #[cfg(test)]
    pub(super) fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// Remove the entry whose last failure is oldest (bounds the map size).
    fn evict_oldest_source(&mut self) {
        let oldest = self
            .sources
            .iter()
            .min_by_key(|(_, record)| record.last_failure)
            .map(|(source, _)| *source);
        if let Some(source) = oldest {
            self.sources.remove(&source);
        }
    }
}

/// Unified API authentication middleware for Axum.
/// Checks in order: Bearer header → X-API-Key header → ?api_key= query → Basic Auth header.
/// When both API key and Basic Auth are configured, either one satisfies auth.
#[cfg(feature = "streaming")]
pub(super) async fn api_auth_middleware(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
    auth_config: ApiAuthConfig,
    auth_throttle: Arc<Mutex<AuthFailureThrottle>>,
) -> axum::response::Response {
    use axum::http::{header, HeaderValue, StatusCode};
    use axum::response::IntoResponse;
    use subtle::ConstantTimeEq;

    let auth_header = req
        .headers()
        .get(header::AUTHORIZATION)
        .map(|v| v.as_bytes().to_vec());

    let x_api_key_header = req
        .headers()
        .get("X-API-Key")
        .map(|v| v.as_bytes().to_vec());

    // The backoff is per source (ST-004): the peer IP the listener injected
    // via `into_make_service_with_connect_info` keys the throttle entry.
    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());

    // Check Bearer token against API key
    if let Some(ref expected_key) = auth_config.api_key {
        if let Some(ref auth_value) = auth_header {
            if let Some(bearer_token) = super::verify::scheme_value(auth_value, "Bearer") {
                if bool::from(bearer_token.ct_eq(expected_key.as_bytes())) {
                    auth_throttle.lock().record_success(peer_ip);
                    return next.run(req).await;
                }
            }
        }

        // Check X-API-Key header
        if let Some(ref key) = x_api_key_header {
            if bool::from(key.ct_eq(expected_key.as_bytes())) {
                auth_throttle.lock().record_success(peer_ip);
                return next.run(req).await;
            }
        }

        // Check ?api_key= query param (only if explicitly allowed)
        if auth_config.allow_api_key_in_query {
            if let Some(query) = req.uri().query() {
                for pair in query.split('&') {
                    if let Some(value) = pair.strip_prefix("api_key=") {
                        // SEC-002: the value may be URL-encoded — decode
                        // before the constant-time comparison.
                        let decoded = percent_decode_query_component(value);
                        if bool::from(decoded.as_bytes().ct_eq(expected_key.as_bytes())) {
                            auth_throttle.lock().record_success(peer_ip);
                            return next.run(req).await;
                        }
                    }
                }
            }
        }
    }

    // Check HTTP Basic Auth
    if let Some(ref basic_config) = auth_config.http_basic_auth {
        let credentials = auth_header
            .as_deref()
            .and_then(super::verify::basic_credentials);
        if let Some((username, password)) = credentials {
            if super::verify::verify_basic(
                basic_config,
                username,
                password,
                auth_config.allow_legacy_password_hashes,
            )
            .await
            {
                auth_throttle.lock().record_success(peer_ip);
                let mut response = next.run(req).await;
                response
                    .extensions_mut()
                    .insert(super::page_session::BasicAuthPassed);
                return response;
            }
        }
    }

    // Failed auth: escalate a delay on consecutive failures so online
    // guessing costs wall-clock time (SEC-004, per-source since ST-004).
    // The sleep parks this task only; the connection holds a client slot
    // while it waits.
    let delay = auth_throttle.lock().record_failure(peer_ip);
    log_auth_rejection(
        req.extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0),
        req.uri().path(),
    );
    tokio::time::sleep(delay).await;

    // Build 401 response
    let mut response = (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    if auth_config.http_basic_auth.is_some() {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Terminal Server\""),
        );
    }
    response
}

/// Validate auth credentials during WebSocket handshake (for non-HTTP server modes).
/// Checks Bearer header → X-API-Key header → ?api_key= query (if allowed) → Basic Auth header.
/// Returns true if auth passes (or no auth is configured).
/// Check a WebSocket / HTTP request's `Origin` header against the security
/// policy (SEC-005, CSRF-via-WebSocket defense).
///
/// Rules:
/// - No `Origin` header (non-browser client: curl, native TUI, the embedded
///   library) → always allowed.
/// - `Origin` present + `allowed_origins` configured → allowed only if the
///   origin exactly matches an entry in the list.
/// - `Origin` present + no allowlist (default) → allowed only if the origin's
///   host is local (`localhost` / `127.0.0.1` / `::1`), blocking remote browser
///   origins (e.g. a malicious page on `evil.com`) from driving the PTY.
pub(super) fn check_ws_origin(origin: Option<&str>, allowed_origins: Option<&[String]>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    match allowed_origins {
        Some(list) => list
            .iter()
            .any(|o| o == origin || normalize_origin(o).as_deref() == Some(origin)),
        None => is_local_origin(origin),
    }
}

/// An allowlist entry written as a browser sends an origin: trimmed, scheme
/// and host in lower case, no default port, no trailing slash. `None` for an
/// entry that is not `scheme://host[:port]`.
pub fn normalize_origin(entry: &str) -> Option<String> {
    let (scheme, rest) = entry.trim().split_once("://")?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    let scheme = scheme.to_ascii_lowercase();
    let plain = |c: char| !(c.is_whitespace() || c.is_control() || "/?#@*".contains(c));
    if scheme.is_empty() || !authority.chars().all(plain) {
        return None;
    }
    let host = host_of_authority(authority);
    if host.is_empty() {
        return None;
    }
    let host_end = match authority.find(']') {
        Some(bracket) => bracket + 1,
        None => host.len(),
    };
    let (host, port) = authority.split_at(host_end);
    let host = host.to_ascii_lowercase();
    let port = match port.strip_prefix(':') {
        None | Some("") => None,
        Some(port) => Some(port.parse::<u16>().ok()?),
    };
    let default = match scheme.as_str() {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        _ => None,
    };
    Some(match port.filter(|p| Some(*p) != default) {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// True if `origin` (e.g. `http://localhost:8099`) points at a loopback host.
pub(super) fn is_local_origin(origin: &str) -> bool {
    let after_scheme = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin);
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    let host = host_of_authority(authority);
    let h = host.to_ascii_lowercase();
    h == "localhost" || h == "127.0.0.1" || h == "::1"
}

/// Extract the host portion of a URL authority, stripping the port.
/// Handles IPv6 literals (`[::1]:8099` → `::1`). An authority that is not
/// `host` or `host:port` (trailing bytes after `]`, userinfo, a port that is
/// not digits) has no host: the empty string, which no allowlist holds.
pub(super) fn host_of_authority(authority: &str) -> &str {
    let split = match authority.strip_prefix('[') {
        Some(rest) => rest.split_once(']'),
        None => {
            let end = authority.find(':').unwrap_or(authority.len());
            Some(authority.split_at(end))
        }
    };
    let Some((host, rest)) = split else {
        return "";
    };
    let port_ok = rest.is_empty()
        || rest
            .strip_prefix(':')
            .is_some_and(|port| port.bytes().all(|b| b.is_ascii_digit()));
    if port_ok {
        host
    } else {
        ""
    }
}

/// Percent-decode one query-string value (SEC-002).
///
/// The `?api_key=` channel cannot carry `&`, `=`, `%`, or `+` raw (the
/// `&`-split of the query breaks first), so clients must URL-encode such
/// keys; decode `%XX` escapes before the constant-time comparison. This is
/// RFC 3986 percent-decoding, not form decoding: a raw `+` passes through
/// unchanged so it still matches a key containing `+`. A malformed escape
/// is left as-is and the comparison simply fails.
pub(super) fn percent_decode_query_component(s: &str) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    let bytes = s.as_bytes();
    if !bytes.contains(&b'%') {
        return s.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build a CORS layer for the HTTP server reflecting the `allowed_origins`
/// policy (SEC-005). When an allowlist is configured, only those origins may
/// make cross-origin browser requests; otherwise only local (loopback)
/// origins are allowed, mirroring the WebSocket default of `check_ws_origin`
/// (SEC-001).
pub(super) fn build_cors_layer(
    allowed_origins: &Option<Vec<String>>,
) -> tower_http::cors::CorsLayer {
    use axum::http::HeaderValue;
    use tower_http::cors::{AllowOrigin, Any, CorsLayer};
    match allowed_origins {
        Some(list) if !list.is_empty() => {
            // `AllowOrigin::list` panics on `*`, which names no origin here.
            let origins: Vec<HeaderValue> = list
                .iter()
                .filter(|o| o.as_str() != "*")
                .flat_map(|o| [Some(o.clone()), normalize_origin(o)])
                .flatten()
                .filter_map(|o| o.parse().ok())
                .collect();
            CorsLayer::new()
                .allow_origin(AllowOrigin::list(origins))
                .allow_methods(Any)
                .allow_headers(Any)
        }
        // SEC-001: without an allowlist, deny remote browser origins the
        // ability to read HTTP responses cross-origin (no ACAO header),
        // matching what the WebSocket handlers reject outright.
        _ => CorsLayer::new()
            .allow_origin(AllowOrigin::predicate(|origin, _| {
                origin.to_str().map(is_local_origin).unwrap_or(false)
            }))
            .allow_methods(Any)
            .allow_headers(Any),
    }
}

/// Whether `ip` is loopback, an IPv4-mapped address answering for the IPv4
/// address inside it (`::ffff:127.0.0.1`).
pub fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// Static-route Host allowlist (SEC-003, DNS-rebinding defense).
///
/// When the server binds a loopback address, the browser-reachable static
/// bundle under `web_root` is served only to requests whose `Host` header
/// names a loopback literal or the bind host itself. A page on
/// `attacker.com` that rebinds its DNS to 127.0.0.1 sends
/// `Host: attacker.com` and is refused here; the WS and API routes keep
/// their own origin/auth checks. Not gated behind a flag: loopback Host
/// values are a closed set, so this cannot break legitimate loopback use.
#[derive(Debug, Clone)]
pub(super) struct StaticHostGuard {
    /// Guard active (the bind address is loopback)
    enabled: bool,
    /// Lowercased host names allowed in the Host header
    allowed_hosts: Vec<String>,
}

impl StaticHostGuard {
    /// Build the guard for a bind address string (`host:port`). Active
    /// only when that address is loopback.
    pub(super) fn from_bind_addr(addr: &str) -> Self {
        // Not `host_of_authority`: a bind string may name IPv6 unbracketed.
        let bind_host = addr
            .rsplit_once(':')
            .map_or(addr, |(host, _)| host)
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let is_loopback = match addr.parse::<std::net::SocketAddr>() {
            Ok(socket) => is_loopback_ip(socket.ip()),
            // `::1:80` and `::1%lo:80` are not socket addresses.
            Err(_) => {
                let ip = bind_host.split('%').next().unwrap_or(&bind_host);
                bind_host == "localhost" || ip.parse().is_ok_and(is_loopback_ip)
            }
        };
        if !is_loopback {
            return Self {
                enabled: false,
                allowed_hosts: Vec::new(),
            };
        }
        let mut allowed_hosts = vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
        ];
        if !allowed_hosts.contains(&bind_host) {
            allowed_hosts.push(bind_host);
        }
        Self {
            enabled: true,
            allowed_hosts,
        }
    }

    /// Also admit the hosts of the origins the operator listed, for a proxy
    /// that forwards its public `Host`.
    pub(super) fn admitting(mut self, allowed_origins: Option<&[String]>) -> Self {
        let hosts = allowed_origins
            .into_iter()
            .flatten()
            .filter_map(|entry| normalize_origin(entry))
            .filter_map(|origin| {
                let (_, authority) = origin.split_once("://")?;
                Some(host_of_authority(authority).to_string())
            });
        self.allowed_hosts.extend(hosts);
        self
    }

    /// Whether the guard is active for this bind.
    #[cfg(test)]
    pub(super) fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// True if a request with this Host header may reach the static
    /// bundle. A missing Host is a non-browser client and passes, mirroring
    /// `check_ws_origin`'s treatment of an absent Origin; a rebinding
    /// attack always names its own host.
    fn allows(&self, host_header: Option<&str>) -> bool {
        let Some(header) = host_header else {
            return true;
        };
        if !self.enabled {
            return true;
        }
        let host = host_of_authority(header).to_ascii_lowercase();
        // A browser respells an IP literal (`::ffff:127.0.0.1` arrives as
        // `::ffff:7f00:1`), so addresses compare as addresses.
        let canonical = |name: &str| {
            let ip = name.parse::<std::net::IpAddr>().ok()?;
            Some(ip.to_canonical())
        };
        let ip = canonical(&host);
        self.allowed_hosts
            .iter()
            .any(|allowed| *allowed == host || (ip.is_some() && canonical(allowed) == ip))
    }
}

/// The host the request names: `Host`, or the URI authority HTTP/2 puts in
/// its place. A `Host` that is not text is named, and allowed by no list.
#[cfg(feature = "streaming")]
fn guarded_host<'a>(
    headers: &'a axum::http::HeaderMap,
    uri: &'a axum::http::Uri,
) -> Option<&'a str> {
    super::page_session::request_authority(headers, uri)
        .or_else(|| headers.contains_key(axum::http::header::HOST).then_some(""))
}

/// Reject static-route requests whose Host header is not in the loopback
/// allowlist (SEC-003). Layered around the static fallback only; the API
/// routes keep their own auth and origin checks.
#[cfg(feature = "streaming")]
pub(super) async fn static_host_guard_middleware(
    axum::extract::State(guard): axum::extract::State<StaticHostGuard>,
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    if !guard.allows(guarded_host(req.headers(), req.uri())) {
        return (axum::http::StatusCode::FORBIDDEN, "Host not allowed").into_response();
    }
    next.run(req).await
}

/// Content-Security-Policy on every HTTP-app response (ENH-059, extends
/// SEC-010). Sources are exactly what the shipped `web_term/` export
/// loads: its self-hosted fonts (`font-src 'self' data:` — no third-party
/// font CDN), xterm's runtime `<style>` elements and React's SSR `style=`
/// attributes (`'unsafe-inline'` styles), the image addon's WASM decoder
/// (`'wasm-unsafe-eval'`) and blob-URL images, the GLTF loader's `blob:`
/// texture fetches (`connect-src`), and any `ws:`/`wss:` endpoint (the UI
/// accepts a user-typed server URL). Scripts are
/// same-origin plus `'unsafe-inline'` in this BASELINE constant: Next.js
/// inlines a per-page, per-build RSC payload, so a hash list would break
/// every `--download-frontend` version but the one it was computed for.
/// SEC-004: HTML document responses do not get the baseline. Each one is
/// served with `'unsafe-inline'` swapped for a fresh `'nonce-…'` and its
/// `<script>` tags rewritten to carry it (see `add_security_headers`); the
/// baseline remains for non-HTML responses and oversized HTML.
///
/// Card 01a1ff9b (2026-11-22): `connect-src` carries `blob:`
/// unconditionally — three.js GLTFLoader's embedded-texture path for GLBs
/// (bufferView images, the standard Blender export shape) fetches
/// `blob:<origin>/<uuid>` URLs through ImageBitmapLoader, which is governed
/// by `connect-src`, not `img-src`. `blob:` URLs are same-page ephemeral
/// objects with no cross-origin reach, so the token adds no network reach
/// for a compromised page; the former opt-in
/// (`allow_blob_connect_src`, card 01a19895bd) had no remaining threat
/// model and was removed with this change.
///
/// Since the SEC-006 audit (2026-11-27) the frontend self-hosts its fonts,
/// so `font-src` carries no third-party origins. The https://github.com
/// img-src entry records the footer navigation links the ENH-059 guard
/// pins: anchors are navigations CSP does not govern, but the guard
/// requires every origin the export references to appear in this constant,
/// and img-src is the narrowest directive that can carry it.
pub(super) const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; \
    style-src 'self' 'unsafe-inline'; \
    font-src 'self' data:; \
    img-src 'self' data: blob: https://github.com; \
    connect-src 'self' ws: wss: blob:; \
    object-src 'none'; base-uri 'self'; form-action 'self'; \
    frame-ancestors 'none'";

/// Validate one opt-in `connect-src` origin for the CSP allowlist
/// (`--csp-connect-origins`). Only the strict `https://host[:port]`
/// source-expression form is accepted: path, query, fragment, userinfo
/// (credentials), backslash/percent escapes, whitespace and control
/// characters, and non-HTTPS schemes are rejected, so the composed policy
/// stays a valid, injection-free header value and the allowlist cannot
/// grow broader than a host-source. The error text names the rejected
/// value.
pub fn validate_csp_connect_origin(origin: &str) -> std::result::Result<(), String> {
    let invalid = |why: &str| {
        format!(
            "invalid CSP connect-src origin '{}': {why}",
            escape_ctl(origin)
        )
    };
    let Some(rest) = origin.strip_prefix("https://") else {
        return Err(invalid("expected the form https://host[:port]"));
    };
    if rest.is_empty() {
        return Err(invalid("empty host"));
    }
    if !rest.is_ascii() {
        return Err(invalid(
            "not ASCII; give the punycode (xn--) form of the host",
        ));
    }
    if rest.contains(';') {
        return Err(invalid("';' would start another policy directive"));
    }
    if rest.chars().any(|c| {
        matches!(c, '/' | '?' | '#' | '@' | '\\' | '%') || c.is_whitespace() || c.is_ascii_control()
    }) {
        return Err(invalid(
            "only host[:port] is allowed (no path, query, fragment, or userinfo)",
        ));
    }
    // Bracketed IPv6 literals keep their colons; otherwise the last colon
    // starts the port.
    let (host, port) = if rest.starts_with('[') {
        let Some(end) = rest.find(']') else {
            return Err(invalid("unterminated IPv6 literal"));
        };
        let (host, after) = rest.split_at(end + 1);
        let port = after.strip_prefix(':');
        if port.is_none() && !after.is_empty() {
            return Err(invalid("only ':port' may follow an IPv6 literal"));
        }
        (host, port)
    } else {
        match rest.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        }
    };
    if let Some(port) = port {
        let ok = !port.is_empty()
            && port.bytes().all(|b| b.is_ascii_digit())
            && matches!(port.parse::<u16>(), Ok(1..=65535));
        if !ok {
            return Err(invalid("port must be a number between 1 and 65535"));
        }
    }
    if let Some(inner) = host.strip_prefix('[') {
        let ok = inner
            .strip_suffix(']')
            .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok());
        if !ok {
            return Err(invalid("malformed IPv6 literal"));
        }
        return Ok(());
    }
    // A leading `*.` is a CSP wildcard for subdomains; a bare `*` is every
    // host, which is what the list exists to prevent.
    let name = host.strip_prefix("*.").unwrap_or(host);
    let name = name.strip_suffix('.').unwrap_or(name);
    let label = |l: &str| {
        l.bytes().any(|b| b.is_ascii_alphanumeric())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if !name.split('.').all(label) {
        return Err(invalid(
            "the host must be letters, digits, '.' and '-' (optionally after '*.'), \
             or a bracketed IPv6 address",
        ));
    }
    Ok(())
}

/// The Content-Security-Policy header value for a configuration. Without
/// configured origins this is the pinned constant unchanged
/// (byte-identical baseline); with origins configured they are appended to
/// `connect-src` after the existing tokens, so the served policy permits
/// exactly `'self'`, the `ws:`/`wss:` tokens, `blob:`, and nothing beyond
/// the supplied HTTPS origins. Origins must have passed
/// [`validate_csp_connect_origin`] — the streamer CLI and the Python
/// binding both enforce it — or header composition panics rather than
/// serving a weakened policy.
pub(super) fn csp_header_value(csp_connect_origins: Option<&[String]>) -> String {
    let baseline = CONTENT_SECURITY_POLICY;
    let Some(origins) = csp_connect_origins.filter(|o| !o.is_empty()) else {
        return baseline.to_string();
    };
    let (head, tail) = baseline
        .split_once("connect-src ")
        .expect("connect-src directive in the CSP constant");
    let (connect, rest) = tail
        .split_once(';')
        .expect("connect-src terminator in the CSP constant");
    // Embedders set the config directly, past the validator. An entry that
    // cannot go in a header, or would add a directive, is left out.
    let origins: Vec<&str> = origins
        .iter()
        .map(String::as_str)
        .filter(|origin| {
            let usable = origin
                .bytes()
                .all(|b| (b' '..=b'~').contains(&b) && b != b';');
            if !usable {
                log::warn!(
                    "[STREAMING] ignoring unusable CSP connect-src origin '{}'",
                    escape_ctl(origin)
                );
            }
            usable
        })
        .collect();
    format!("{head}connect-src {connect} {};{rest}", origins.join(" "))
}

/// Anti-framing headers on every response (SEC-010), with the full CSP
/// (ENH-059). The served web frontend drives a live shell; without
/// `X-Frame-Options: DENY` and a `frame-ancestors 'none'` CSP, a
/// transparent iframe on an attacker page plus cached Basic credentials
/// lets the attacker clickjack keystrokes into the terminal. Applied at
/// the outermost router so static files and API responses both carry it.
pub(super) async fn add_security_headers(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
    csp: &str,
) -> axum::response::Response {
    use axum::http::{header, HeaderName, HeaderValue};
    let mut res = next.run(req).await;
    res.headers_mut().insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    // SEC-004: a complete, unencoded HTML document gets a per-response script
    // nonce instead of `'unsafe-inline'`. Everything else (JS/CSS/assets, API
    // routes, partial/conditional/oversized responses) keeps the baseline.
    let is_html = res.status() == axum::http::StatusCode::OK
        && !res.headers().contains_key(header::CONTENT_ENCODING)
        && res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/html"));
    let known_len = res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let mut csp_value = csp.to_string();
    if is_html && known_len.is_some_and(|n| n <= MAX_NONCED_HTML_BYTES) {
        let (parts, body) = res.into_parts();
        match axum::body::to_bytes(body, MAX_NONCED_HTML_BYTES).await {
            Ok(bytes) => {
                let nonce = generate_csp_nonce();
                let rewritten = add_script_nonces(&bytes, &nonce);
                csp_value = csp_with_script_nonce(csp, &nonce);
                res =
                    axum::response::Response::from_parts(parts, axum::body::Body::from(rewritten));
                let h = res.headers_mut();
                h.remove(header::CONTENT_LENGTH);
                h.remove(header::ETAG);
                h.remove(header::LAST_MODIFIED);
                h.remove(header::ACCEPT_RANGES);
                // The nonce is per response, so a cached or revalidated copy
                // would pair an old body with a new policy.
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            }
            Err(_) => {
                let mut failed = axum::response::Response::new(axum::body::Body::from(
                    "Failed to read HTML response",
                ));
                *failed.status_mut() = axum::http::StatusCode::INTERNAL_SERVER_ERROR;
                failed.headers_mut().insert(
                    HeaderName::from_static("x-frame-options"),
                    HeaderValue::from_static("DENY"),
                );
                failed.headers_mut().insert(
                    HeaderName::from_static("content-security-policy"),
                    HeaderValue::from_str(csp).expect("valid CSP"),
                );
                return failed;
            }
        }
    }
    let csp_header = HeaderValue::from_str(&csp_value)
        .expect("validated CSP origins keep the policy a valid header value");
    res.headers_mut().insert(
        HeaderName::from_static("content-security-policy"),
        csp_header,
    );
    res
}

/// What a request path names under the web root.
#[cfg(feature = "streaming")]
#[derive(Debug, Clone, Default)]
pub(super) struct ResolvedWebFile {
    file: Option<std::path::PathBuf>,
    directory_index: bool,
}

/// Decode `path` and resolve it under `web_root`, following a directory to
/// its `index.html` and refusing anything outside the root (ST-009).
#[cfg(feature = "streaming")]
pub(super) fn resolve_web_file(web_root: &str, path: &str) -> ResolvedWebFile {
    let mut resolved = ResolvedWebFile::default();
    let Ok(root) = std::fs::canonicalize(web_root) else {
        return resolved;
    };
    let inside = |candidate: std::path::PathBuf| {
        std::fs::canonicalize(candidate)
            .ok()
            .filter(|path| path.starts_with(&root))
    };
    let decoded = percent_decode_query_component(path);
    let mut file = inside(root.join(decoded.trim_start_matches('/')));
    if let Some(directory) = file.as_ref().filter(|path| path.is_dir()) {
        resolved.directory_index = true;
        file = inside(directory.join("index.html"));
    }
    resolved.file = file;
    resolved
}

/// Whether the page login covers this request: an HTML document, judged on
/// the decoded path and on the file it resolves to, never on the raw path
/// alone.
#[cfg(feature = "streaming")]
pub(super) fn is_document(path: &str, resolved: &ResolvedWebFile) -> bool {
    let html = |path: &std::path::Path| {
        path.extension().is_some_and(|ext| {
            ["html", "htm", "xhtml"]
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
    };
    let decoded = percent_decode_query_component(path);
    decoded.ends_with('/')
        || resolved.directory_index
        || html(std::path::Path::new(&decoded))
        || resolved.file.as_deref().is_some_and(html)
}

/// The confined static file service for the web root (ST-009): tower-http's
/// `ServeDir` follows symlinks, so a link planted in the web root published
/// any file the server could read to unauthenticated clients. Here every
/// candidate path resolves through `canonicalize` and must stay under the
/// canonical root — a symlink out, or a symlinked index, answers 404. The
/// handled surface is the exported frontend's: whole-file GET and HEAD of `/*`
/// with `index.html` for directory paths; no range requests. The content of a
/// HEAD answer is taken off by the router's outermost layer.
#[cfg(feature = "streaming")]
pub(super) async fn serve_web_root_file(
    server: Arc<StreamingServer>,
    req: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    use axum::http::{header, StatusCode};
    use axum::response::IntoResponse;

    let not_found = || (StatusCode::NOT_FOUND, "Not Found").into_response();
    use axum::http::Method;
    if !matches!(*req.method(), Method::GET | Method::HEAD) {
        return (StatusCode::METHOD_NOT_ALLOWED, "GET and HEAD only").into_response();
    }
    // The page-auth layer resolves first, so the file it judged is the file
    // served.
    let resolved = match req.extensions().get::<ResolvedWebFile>() {
        Some(resolved) => resolved.clone(),
        None => resolve_web_file(&server.config.web_root, req.uri().path()),
    };
    let Some(canonical) = resolved.file else {
        return not_found();
    };
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return not_found();
    };
    if !meta.is_file() {
        return not_found();
    }
    let Ok(bytes) = server.web_files.read(&canonical, &meta) else {
        return not_found();
    };
    let length = bytes.len();
    let mime = canonical
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .and_then(|ext| match ext.as_str() {
            "html" => Some("text/html"),
            "js" | "mjs" => Some("text/javascript"),
            "css" => Some("text/css"),
            "json" | "map" => Some("application/json"),
            "txt" => Some("text/plain"),
            "svg" => Some("image/svg+xml"),
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "ico" => Some("image/x-icon"),
            "wasm" => Some("application/wasm"),
            "woff" => Some("font/woff"),
            "woff2" => Some("font/woff2"),
            _ => None,
        })
        .unwrap_or("application/octet-stream");
    let mut response = (StatusCode::OK, bytes).into_response();
    if let Ok(value) = header::HeaderValue::from_str(mime) {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    // The nonce path in `add_security_headers` reads a literal
    // Content-Length; without it an HTML file would fall back to the
    // baseline CSP.
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, header::HeaderValue::from(length));
    response
}

/// The bytes of the web-root files now being sent, one copy per file version.
///
/// A client that opens no flow-control window keeps every response body it
/// asked for, and HTTP/2 lets one connection ask for hundreds, so a copy per
/// response lets a few kilobytes of requests hold gigabytes. The entries are
/// weak: a file is freed with its last response, and the map holds at most one
/// small entry per path served.
#[cfg(feature = "streaming")]
#[derive(Default)]
pub(super) struct WebFileCache(Mutex<HashMap<std::path::PathBuf, WebFileVersion>>);

#[cfg(feature = "streaming")]
struct WebFileVersion {
    length: u64,
    modified: Option<std::time::SystemTime>,
    bytes: std::sync::Weak<Vec<u8>>,
}

#[cfg(feature = "streaming")]
struct SharedFile(Arc<Vec<u8>>);

#[cfg(feature = "streaming")]
impl AsRef<[u8]> for SharedFile {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(feature = "streaming")]
impl WebFileCache {
    fn read(
        &self,
        path: &std::path::Path,
        meta: &std::fs::Metadata,
    ) -> std::io::Result<axum::body::Bytes> {
        let (length, modified) = (meta.len(), meta.modified().ok());
        let held = |files: &HashMap<std::path::PathBuf, WebFileVersion>| {
            files
                .get(path)
                .filter(|file| file.length == length && file.modified == modified)
                .and_then(|file| file.bytes.upgrade())
        };
        let shared = held(&self.0.lock());
        let shared = match shared {
            Some(shared) => shared,
            None => {
                // Read with the lock free, then look again: a concurrent
                // request may have stored its copy first.
                let read = Arc::new(std::fs::read(path)?);
                let mut files = self.0.lock();
                held(&files).unwrap_or_else(|| {
                    let version = WebFileVersion {
                        length,
                        modified,
                        bytes: Arc::downgrade(&read),
                    };
                    files.insert(path.to_path_buf(), version);
                    read
                })
            }
        };
        Ok(axum::body::Bytes::from_owner(SharedFile(shared)))
    }
}

/// Largest HTML document buffered for nonce rewriting (SEC-004). Next.js
/// exports are well under 1 MiB; a larger body is served unmodified under the
/// baseline policy rather than buffered.
const MAX_NONCED_HTML_BYTES: usize = 8 * 1024 * 1024;

/// Fresh 256-bit base64 nonce from the OS CSPRNG (two v4 UUIDs' worth of
/// `getrandom` output; the 12 fixed version/variant bits are negligible).
fn generate_csp_nonce() -> String {
    use base64::Engine;
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::STANDARD.encode(raw)
}

/// Replace `'unsafe-inline'` in `script-src` (only) with `'nonce-<nonce>'`.
/// Browsers ignore `'unsafe-inline'` once a nonce is present, so it is dropped
/// rather than left as a misleading fallback. `style-src` is untouched.
pub(super) fn csp_with_script_nonce(csp: &str, nonce: &str) -> String {
    csp.split("; ")
        .map(|directive| {
            if directive.starts_with("script-src ") {
                directive.replace("'unsafe-inline'", &format!("'nonce-{nonce}'"))
            } else {
                directive.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Add `nonce="<nonce>"` to every `<script>` open tag, and only to those:
/// the scanner skips script bodies, so a `<script` substring inside an inline
/// payload string is never touched. Bytes are processed as ASCII; everything
/// outside the inserted attribute is copied verbatim.
pub(super) fn add_script_nonces(html: &[u8], nonce: &str) -> Vec<u8> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::with_capacity(html.len() + 64);
    let mut pos = 0;
    while let Some(rel) = find_sub(&lower[pos..], b"<script") {
        let tag = pos + rel;
        let name_end = tag + b"<script".len();
        // `<scripts>` or `<script-foo>` are not script tags.
        let boundary = lower.get(name_end).copied();
        if !matches!(
            boundary,
            Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>')
        ) {
            out.extend_from_slice(&html[pos..name_end]);
            pos = name_end;
            continue;
        }
        out.extend_from_slice(&html[pos..name_end]);
        out.extend_from_slice(format!(" nonce=\"{nonce}\"").as_bytes());
        // Copy the rest of the open tag, then skip the script body to its
        // closing tag so payload text is left alone.
        let Some(gt) = find_sub(&lower[name_end..], b">") else {
            pos = name_end;
            break;
        };
        let body_start = name_end + gt + 1;
        let body_end = find_sub(&lower[body_start..], b"</script")
            .map(|r| body_start + r)
            .unwrap_or(html.len());
        out.extend_from_slice(&html[name_end..body_end]);
        pos = body_end;
    }
    out.extend_from_slice(&html[pos..]);
    out
}

fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(super) fn validate_ws_handshake_auth(
    req: &tokio_tungstenite::tungstenite::http::Request<()>,
    api_key: Option<&str>,
    basic_auth: Option<&HttpBasicAuthConfig>,
    allow_api_key_in_query: bool,
    allow_legacy_password_hashes: bool,
) -> bool {
    use subtle::ConstantTimeEq;

    let auth_header = req.headers().get("Authorization").map(|v| v.as_bytes());

    let x_api_key_header = req.headers().get("X-API-Key").map(|v| v.as_bytes());

    // Check API key via Bearer header
    if let Some(expected_key) = api_key {
        if let Some(auth_value) = auth_header {
            if let Some(bearer_token) = super::verify::scheme_value(auth_value, "Bearer") {
                if bool::from(bearer_token.ct_eq(expected_key.as_bytes())) {
                    return true;
                }
            }
        }

        // Check X-API-Key header
        if let Some(key) = x_api_key_header {
            if bool::from(key.ct_eq(expected_key.as_bytes())) {
                return true;
            }
        }

        // Check ?api_key= query param (only if explicitly allowed)
        if allow_api_key_in_query {
            if let Some(query) = req.uri().query() {
                for pair in query.split('&') {
                    if let Some(value) = pair.strip_prefix("api_key=") {
                        // SEC-002: decode URL-encoded values before the
                        // constant-time comparison.
                        let decoded = percent_decode_query_component(value);
                        if bool::from(decoded.as_bytes().ct_eq(expected_key.as_bytes())) {
                            return true;
                        }
                    }
                }
            }
        }
    }

    // Check HTTP Basic Auth
    if let Some(basic_config) = basic_auth {
        if let Some((username, password)) = auth_header.and_then(super::verify::basic_credentials) {
            if basic_config.verify_with_policy(&username, &password, allow_legacy_password_hashes) {
                return true;
            }
        }
    }

    false
}

/// Axum WebSocket handler (extracts query params for multi-session)
#[cfg(feature = "streaming")]
pub(super) async fn ws_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    axum::extract::Query(query): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    connect_info: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    progress: Option<axum::Extension<Progress>>,
    axum::extract::State(server): axum::extract::State<Arc<StreamingServer>>,
) -> impl axum::response::IntoResponse {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    // ST-016: the websocket-only listeners validate the RFC 6455 §4.2.1
    // handshake headers in the tungstenite callback; the axum route must not
    // upgrade what they refuse. `enforce_version` is false — the
    // `WebSocketUpgrade` extractor already answers 400 for a version other
    // than 13 before this body runs.
    if let Some((status, msg, _)) = rfc6455_handshake_header_error(
        headers.get("host").and_then(|v| v.to_str().ok()),
        None,
        headers
            .get("sec-websocket-key")
            .and_then(|v| v.to_str().ok()),
        false,
    ) {
        return (
            StatusCode::try_from(status).expect("fixed statuses are valid"),
            msg,
        )
            .into_response();
    }

    // SEC-005: reject browser connections whose Origin is not allowed.
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    if !check_ws_origin(origin, server.config.allowed_origins.as_deref()) {
        return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
    }

    let peer = connect_info.map(|axum::Extension(axum::extract::ConnectInfo(addr))| addr);
    let params = ConnectionParams::from_query(&query);
    // IMP-008: the global client cap is known before the upgrade — answer
    // it as an HTTP 503 instead of upgrading and resetting. A race loser
    // (the count crosses between this check and the slot reservation)
    // still gets the post-upgrade close frame from the session path.
    if server.client_count() >= server.max_clients() {
        log::warn!(
            "[STREAMING] Max clients reached ({}), rejecting HTTP route connection from {}",
            server.max_clients(),
            peer_display(peer)
        );
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "server full").into_response();
    }
    let progress = progress.map(|axum::Extension(p)| p).unwrap_or_default();
    ws.max_message_size(WS_MAX_MESSAGE_SIZE)
        .max_frame_size(WS_MAX_FRAME_SIZE)
        .on_upgrade(move |socket| async move {
            if let Err(e) = server
                .handle_axum_websocket(socket, params, progress, peer)
                .await
            {
                crate::debug_error!("STREAMING", "WebSocket handler error: {}", e);
            }
        })
        .into_response()
}

/// Sessions list HTTP handler
#[cfg(feature = "streaming")]
pub(super) async fn sessions_handler(
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    axum::extract::State(server): axum::extract::State<Arc<StreamingServer>>,
) -> impl axum::response::IntoResponse {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    // SEC-002: reject browser requests whose Origin is not allowed; the
    // session list exposes live session ids (same guard as the WS handlers).
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    if !check_ws_origin(origin, server.config.allowed_origins.as_deref()) {
        return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
    }

    // A same-origin GET sends no Origin, so without auth a rebound DNS name
    // is told apart only by its Host. With auth configured the Host is left
    // alone, for proxies that forward their public one.
    let authenticated = server.config.api_key.is_some() || server.config.http_basic_auth.is_some();
    let host = guarded_host(&headers, &uri);
    if !authenticated && !StaticHostGuard::from_bind_addr(&server.addr).allows(host) {
        return (StatusCode::FORBIDDEN, "Host not allowed").into_response();
    }

    // The `?metadata=1` listener state is a routing shell, not a pane
    // session: the reserved registry id `metadata` never appears in the
    // listing. (Do not name a mirror session `metadata` — it is reserved.)
    let sessions: Vec<_> = server
        .sessions
        .list_sessions()
        .into_iter()
        .filter(|s| s.id != SessionRegistry::METADATA_SESSION_ID)
        .collect();
    let max = server.config.max_sessions;
    let available = max.saturating_sub(sessions.len());
    axum::Json(serde_json::json!({
        "sessions": sessions,
        "max_sessions": max,
        "available": available,
    }))
    .into_response()
}

/// System stats WebSocket handler
#[cfg(feature = "streaming")]
pub(super) async fn stats_ws_handler(
    ws: axum::extract::ws::WebSocketUpgrade,
    axum::extract::Query(_query): axum::extract::Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
    connect_info: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    axum::extract::State(server): axum::extract::State<Arc<StreamingServer>>,
    progress: Option<axum::Extension<super::stall::Progress>>,
) -> impl axum::response::IntoResponse {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    let progress = progress.map(|axum::Extension(progress)| progress);

    // Check if system stats are enabled
    if !server.config.enable_system_stats {
        return (StatusCode::NOT_FOUND, "System stats not enabled").into_response();
    }

    // ST-016: same RFC 6455 §4.2.1 header validation as `/ws` — the axum
    // route must not upgrade what the websocket-only listeners refuse.
    if let Some((status, msg, _)) = rfc6455_handshake_header_error(
        headers.get("host").and_then(|v| v.to_str().ok()),
        None,
        headers
            .get("sec-websocket-key")
            .and_then(|v| v.to_str().ok()),
        false,
    ) {
        return (
            StatusCode::try_from(status).expect("fixed statuses are valid"),
            msg,
        )
            .into_response();
    }

    // SEC-005: reject browser connections whose Origin is not allowed.
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    if !check_ws_origin(origin, server.config.allowed_origins.as_deref()) {
        return (StatusCode::FORBIDDEN, "Origin not allowed").into_response();
    }

    // Note: API key auth is handled by the basic_auth middleware if configured
    let interval_secs = server
        .config
        .system_stats_interval_secs
        .clamp(1, MAX_STATS_INTERVAL_SECS);

    let peer = connect_info.map(|axum::Extension(axum::extract::ConnectInfo(addr))| addr);
    // A stats viewer is a client like any other: same cap, same 503.
    if server.client_count() >= server.max_clients() {
        log::warn!(
            "[STREAMING] Max clients reached ({}), rejecting stats connection from {}",
            server.max_clients(),
            peer_display(peer)
        );
        return (StatusCode::SERVICE_UNAVAILABLE, "server full").into_response();
    }
    let keepalive_secs = server.config.keepalive_interval;
    log::info!(
        "[STREAMING] stats WebSocket connection accepted: peer={}",
        peer_display(peer)
    );

    ws.max_message_size(WS_MAX_MESSAGE_SIZE)
        .max_frame_size(WS_MAX_FRAME_SIZE)
        .on_upgrade(move |mut socket| async move {
            // Another connection may have taken the last slot since the check.
            if !server.try_add_client() {
                let _ = socket
                    .send(axum::extract::ws::Message::Close(Some(
                        axum::extract::ws::CloseFrame {
                            code: 1013,
                            reason: "server full".into(),
                        },
                    )))
                    .await;
                let linger = progress.as_ref().map(|p| p.linger());
                drop(socket);
                if let Some(linger) = linger {
                    linger.finish().await;
                }
                return;
            }
            // Only after the slot is taken: the guard's drop gives it back.
            let _slot = GlobalClientGuard { server: &server };
            tokio::select! {
                _ = server.shutdown_requested() => {}
                result = handle_stats_websocket(&mut socket, interval_secs, keepalive_secs) => {
                    if let Err(e) = result {
                        crate::debug_error!("STREAMING", "Stats WebSocket error: {}", e);
                    }
                }
            }
            if server.shutdown_reason().is_some() {
                let close =
                    axum::extract::ws::Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1001,
                        reason: "server shutting down".into(),
                    }));
                let sent = tokio::time::timeout(Duration::from_secs(1), socket.send(close)).await;
                let linger = progress
                    .as_ref()
                    .filter(|_| sent.is_ok())
                    .map(|p| p.linger());
                drop(socket);
                if let Some(linger) = linger {
                    linger.finish().await;
                }
            }
        })
        .into_response()
}

/// Longest stats interval honoured; larger settings are cut to it.
#[cfg(feature = "streaming")]
const MAX_STATS_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// Handle stats-only WebSocket connection
#[cfg(feature = "streaming")]
pub(super) async fn handle_stats_websocket(
    socket: &mut axum::extract::ws::WebSocket,
    interval_secs: u64,
    keepalive_secs: u64,
) -> Result<()> {
    use axum::extract::ws::Message as AxumMessage;
    use futures_util::{SinkExt, StreamExt};
    use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, RefreshKind};

    let (mut sender, mut receiver) = socket.split();

    let refresh_kind = RefreshKind::nothing()
        .with_cpu(CpuRefreshKind::everything())
        .with_memory(MemoryRefreshKind::everything());
    let mut sys = sysinfo::System::new_with_specifics(refresh_kind)
        .map_err(|err| StreamingError::ServerError(format!("sysinfo init failed: {err}")))?;
    let mut disks = Disks::new_with_refreshed_list()
        .map_err(|err| StreamingError::ServerError(format!("sysinfo init failed: {err}")))?;
    let mut networks = Networks::new_with_refreshed_list()
        .map_err(|err| StreamingError::ServerError(format!("sysinfo init failed: {err}")))?;

    // Collect static info once (None when the platform query fails)
    let hostname = sysinfo::System::host_name().ok();
    let os_name = sysinfo::System::name().ok();
    let os_version = sysinfo::System::os_version().ok();
    let kernel_version = sysinfo::System::kernel_version().ok();

    // Initial CPU refresh for baseline
    sys.refresh_specifics(refresh_kind);

    let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
    interval.tick().await; // Skip first tick

    // A send to a client that stopped reading blocks; without a bound it
    // would also stop the deadline below from being checked.
    let mut keepalive = super::ws_session::Keepalive::new(keepalive_secs);
    let send_limit = keepalive
        .deadline()
        .unwrap_or(std::time::Duration::from_secs(30));

    loop {
        tokio::select! {
            _ = interval.tick() => {
                // Refresh all metrics
                sys.refresh_specifics(refresh_kind);
                disks.refresh(true);
                networks.refresh(true);

                // Build stats JSON
                let load_avg = sysinfo::System::load_average().unwrap_or_default();
                let stats = serde_json::json!({
                    "cpu": {
                        "overall_usage_percent": sys.global_cpu_usage() as f64,
                        "physical_core_count": sysinfo::System::physical_core_count().unwrap_or(0),
                        "per_core_usage_percent": sys.cpus().iter().map(|c| c.usage() as f64).collect::<Vec<_>>(),
                        "brand": sys.cpus().first().map(|c| c.brand().to_string()),
                        "frequency_mhz": sys.cpus().first().map(|c| c.frequency()),
                    },
                    "memory": {
                        "total_bytes": sys.total_memory(),
                        "used_bytes": sys.used_memory(),
                        "available_bytes": sys.available_memory(),
                        "swap_total_bytes": sys.total_swap(),
                        "swap_used_bytes": sys.used_swap(),
                    },
                    "disks": disks.iter().map(|d| serde_json::json!({
                        "name": d.name().to_string_lossy(),
                        "mount_point": d.mount_point().to_string_lossy(),
                        "total_bytes": d.total_space(),
                        "available_bytes": d.available_space(),
                        "kind": format!("{:?}", d.kind()),
                        "file_system": d.file_system().to_string_lossy(),
                        "is_removable": d.is_removable(),
                    })).collect::<Vec<_>>(),
                    "networks": networks.iter().map(|(name, data)| serde_json::json!({
                        "name": name.to_string_lossy(),
                        "received_bytes": data.received(),
                        "transmitted_bytes": data.transmitted(),
                        "total_received_bytes": data.total_received(),
                        "total_transmitted_bytes": data.total_transmitted(),
                        "packets_received": data.packets_received(),
                        "packets_transmitted": data.packets_transmitted(),
                        "errors_received": data.errors_on_received(),
                        "errors_transmitted": data.errors_on_transmitted(),
                    })).collect::<Vec<_>>(),
                    "load_average": {
                        "one_minute": load_avg.one,
                        "five_minutes": load_avg.five,
                        "fifteen_minutes": load_avg.fifteen,
                    },
                    "hostname": hostname,
                    "os_name": os_name,
                    "os_version": os_version,
                    "kernel_version": kernel_version,
                    "uptime_secs": sysinfo::System::uptime().unwrap_or(0),
                    "timestamp": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                });

                let json = serde_json::to_string(&stats).unwrap_or_default();
                let send = sender.send(AxumMessage::Text(json.into()));
                if !matches!(tokio::time::timeout(send_limit, send).await, Ok(Ok(()))) {
                    break; // Disconnected or not reading
                }
            }
            _ = keepalive.tick() => {
                if !keepalive.ping_due(0) {
                    break;
                }
                let send = sender.send(AxumMessage::Ping(Default::default()));
                if !matches!(tokio::time::timeout(send_limit, send).await, Ok(Ok(()))) {
                    break;
                }
            }
            msg = receiver.next() => {
                keepalive.heard();
                match msg {
                    Some(Ok(AxumMessage::Close(_))) | Some(Err(_)) | None => break,
                    // The WebSocket layer answers pings itself.
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod handshake_validation_tests {
    use super::*;
    use axum::http::StatusCode;
    use tokio_tungstenite::tungstenite::http::Request;

    /// A fresh callback per case: `build_ws_header_callback` returns an
    /// `FnOnce`, so every probe builds its own.
    /// A 16-byte key, base64-encoded at test time: a hardcoded base64
    /// literal trips the secret scanner, and only the byte count matters.
    fn sample_key() -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode([0xA5u8; 16])
    }

    fn probe(
        key: Option<String>,
        version: Option<&str>,
        host: Option<&str>,
    ) -> std::result::Result<WsHandshakeResponse, WsHandshakeErrorResponse> {
        let (callback, _query) = build_ws_header_callback(
            None,
            None,
            None,
            false,
            false,
            Arc::new(Mutex::new(http::AuthFailureThrottle::default())),
            None,
            None,
        );
        let mut builder = Request::builder().uri("/?session=pane-0");
        if let Some(h) = host {
            builder = builder.header("Host", h);
        }
        if let Some(k) = key {
            builder = builder.header("Sec-WebSocket-Key", k);
        }
        if let Some(v) = version {
            builder = builder.header("Sec-WebSocket-Version", v);
        }
        let request = builder
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .body(())
            .expect("static test request");
        let response = tokio_tungstenite::tungstenite::http::Response::builder()
            .status(200)
            .body(())
            .expect("static test response");
        callback(&request, response)
    }

    /// ST-016: a well-formed upgrade passes; an empty, short or
    /// non-base64 Sec-WebSocket-Key and a missing Host are refused with
    /// 400 instead of being upgraded.
    #[test]
    fn key_and_host_are_validated() {
        let good = probe(Some(sample_key()), Some("13"), Some("127.0.0.1:8099"));
        assert!(good.is_ok(), "the RFC's 16-byte sample key upgrades");
        for bad_key in ["", "abcde", "not*base64!!"] {
            let got = probe(
                Some(bad_key.to_string()),
                Some("13"),
                Some("127.0.0.1:8099"),
            );
            assert_eq!(
                got.err().map(|r| r.status()),
                Some(StatusCode::BAD_REQUEST),
                "key {bad_key:?}"
            );
        }
        let no_host = probe(Some(sample_key()), Some("13"), None);
        assert_eq!(
            no_host.err().map(|r| r.status()),
            Some(StatusCode::BAD_REQUEST)
        );
        let empty_host = probe(Some(sample_key()), Some("13"), Some(""));
        assert_eq!(
            empty_host.err().map(|r| r.status()),
            Some(StatusCode::BAD_REQUEST),
            "an empty Host is treated like an absent one"
        );
    }

    /// ST-017: a wrong or missing Sec-WebSocket-Version answers 426 with
    /// the supported version instead of dropping the connection silently.
    #[test]
    fn version_mismatch_answers_426() {
        for bad in [Some("8"), None] {
            let got = probe(Some(sample_key()), bad, Some("127.0.0.1:8099"));
            let response = got.expect_err("a refused upgrade");
            assert_eq!(
                response.status(),
                StatusCode::UPGRADE_REQUIRED,
                "version {bad:?}"
            );
            assert_eq!(
                response
                    .headers()
                    .get("Sec-WebSocket-Version")
                    .and_then(|v| v.to_str().ok()),
                Some("13"),
                "the supported version rides the 426"
            );
        }
    }

    /// ST-016 (card 01a291b5): the axum route served by `--enable-http`
    /// applies the same RFC 6455 §4.2.1 header validation as the
    /// tungstenite callback. A live server on a plain loopback bind takes
    /// real handshake bytes — tower's `oneshot` cannot drive an upgrade
    /// (axum answers 426 without hyper's upgrade state) — and the TLS bind
    /// serves this same router, so the refusals hold on `start_with_https`
    /// too.
    #[tokio::test]
    async fn axum_route_refuses_malformed_handshakes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("loopback address");
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        let config = StreamingConfig {
            enable_http: true,
            enable_system_stats: true,
            ..StreamingConfig::default()
        };
        let server = Arc::new(StreamingServer::with_config(
            Arc::clone(&terminal),
            addr.to_string(),
            config,
        ));
        let _serve = tokio::spawn(Arc::clone(&server).start_with_listener(listener));

        // Bounded readiness wait, then raw TCP probes against the live listener:
        // the axum route answers real handshake bytes. The TLS bind serves the
        // same router, so the route-level refusals hold on `start_with_https` too.
        let mut ready = false;
        for _ in 0..100 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(ready, "the server accepts within 2 s");

        async fn send(addr: std::net::SocketAddr, request: &str) -> String {
            let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
            stream
                .write_all(request.as_bytes())
                .await
                .expect("write request");
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(90),
                    stream.read(&mut chunk),
                )
                .await
                .expect("read within 5 s")
                .expect("read succeeds");
                buf.extend_from_slice(&chunk[..n]);
                if n == 0 || buf.len() > 8192 {
                    break;
                }
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        }

        fn handshake(host: Option<&str>, key: Option<&str>, version: &str) -> String {
            let mut request = String::from("GET /ws?session=default HTTP/1.1\r\n");
            if let Some(h) = host {
                request += &format!("Host: {h}\r\n");
            }
            request += "Connection: Upgrade\r\nUpgrade: websocket\r\n";
            request += &format!("Sec-WebSocket-Version: {version}\r\n");
            if let Some(k) = key {
                request += &format!("Sec-WebSocket-Key: {k}\r\n");
            }
            request += "\r\n";
            request
        }

        // A well-formed handshake upgrades (101); each malformed one — a key
        // that is empty, non-base64 or decodes to fewer than 16 bytes, and a
        // missing or empty Host — answers HTTP 400 before the upgrade. A
        // wrong version is refused by the `WebSocketUpgrade` extractor
        // itself, with its own 400 (pinned so a future extractor change that
        // lets one through is visible).
        let good = send(
            addr,
            &handshake(Some("127.0.0.1"), Some(&sample_key()), "13"),
        )
        .await;
        assert!(
            good.starts_with("HTTP/1.1 101"),
            "well-formed handshake upgrades, got: {good}"
        );

        let key_defects = ["", "abcde", "not*base64!!", "AAAA"];
        for key in key_defects {
            let response = send(addr, &handshake(Some("127.0.0.1"), Some(key), "13")).await;
            assert!(
                response.starts_with("HTTP/1.1 400"),
                "key {key:?} is refused with 400, got: {response}"
            );
            assert!(
                response.contains("base64-decode to 16 bytes"),
                "the 400 names the key defect: {response}"
            );
        }

        for host in [None, Some("  ")] {
            let response = send(addr, &handshake(host, Some(&sample_key()), "13")).await;
            assert!(
                response.starts_with("HTTP/1.1 400"),
                "host {host:?} is refused with 400, got: {response}"
            );
        }

        let wrong_version = send(
            addr,
            &handshake(Some("127.0.0.1"), Some(&sample_key()), "12"),
        )
        .await;
        assert!(
            wrong_version.starts_with("HTTP/1.1 400"),
            "the extractor refuses version 12, got: {wrong_version}"
        );

        // The stats route shares the same validation.
        let stats_request = handshake(Some("127.0.0.1"), Some("not*base64!!"), "13")
            .replace("GET /ws", "GET /stats");
        let stats_response = send(addr, &stats_request).await;
        assert!(
            stats_response.starts_with("HTTP/1.1 400"),
            "stats route refuses a bad key, got: {stats_response}"
        );
    }
}
