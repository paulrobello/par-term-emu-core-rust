//! WebSocket streaming server implementation

use crate::streaming::client::Client;
use crate::streaming::config::{ApiAuthConfig, HttpBasicAuthConfig, StreamingConfig};
use crate::streaming::error::{Result, StreamingError};
use crate::streaming::proto::{decode_client_message, encode_server_message};
use crate::streaming::protocol::{ClientMessage, EventType, ServerMessage, ThemeInfo};
use crate::streaming::rate_limit::InputRateLimiter;
use crate::streaming::session::{now_millis, OutputChunk, SessionRegistry, StreamSessionState};
use crate::terminal::{SelectionMode, Terminal};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// TLS/SSL configuration for secure connections
///
/// Supports loading certificates and keys from files (PEM or DER format).
/// For PEM files, you can provide a combined certificate chain or separate files.
///
/// # Examples
///
/// ```rust,no_run
/// use par_term_emu_core_rust::streaming::TlsConfig;
///
/// // Using separate certificate and key files
/// let tls = TlsConfig::from_files("cert.pem", "key.pem").unwrap();
///
/// // Using a combined PEM file (certificate + key in one file)
/// let tls = TlsConfig::from_pem("combined.pem").unwrap();
/// ```
///
/// # WebSocket size limits
///
/// Inbound WebSocket frames are capped at [`WS_MAX_MESSAGE_SIZE`] /
/// [`WS_MAX_FRAME_SIZE`] bytes (16 MiB each). This is well above any
/// legitimate terminal streaming frame but far below tungstenite's 64 MiB
/// default, limiting the blast radius of a malicious or buggy client.
/// cap: Bytes accepted in one inbound WebSocket message from a streaming client.
const WS_MAX_MESSAGE_SIZE: usize = 16 * 1024 * 1024;
/// cap: Bytes accepted in one inbound WebSocket frame from a streaming client.
const WS_MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// Maximum accepted `Input` message payload (SEC-005). Larger payloads are
/// dropped and reported — the WS frame cap (16 MiB) bounds transport memory,
/// this bounds how much a single message can push at the PTY.
/// cap: Bytes accepted in one Input message payload from a streaming client.
const MAX_INPUT_PAYLOAD_BYTES: usize = 64 * 1024;
/// Maximum accepted `Paste` message payload (SEC-005). Pastes are bulk
/// transfers, so the cap is higher than single keystroke Input.
/// cap: Bytes accepted in one Paste message payload from a streaming client.
const MAX_PASTE_PAYLOAD_BYTES: usize = 256 * 1024;
/// Maximum accepted clipboard "set" text or target: the default limit of an
/// OSC 52 write. Each accepted set is queued for every viewer.
/// cap: Bytes accepted in one clipboard "set" request from a streaming client.
const MAX_CLIPBOARD_SET_BYTES: usize = 1024 * 1024;
// The upload-chunk wire cap lives beside the other protocol caps in
// `protocol.rs`; re-exported here so the upload handlers (and the caps
// generator, via protocol.rs's `/// cap:` comment) see one definition.
pub(crate) use crate::streaming::protocol::MAX_UPLOAD_CHUNK_BYTES;
/// How long a raw connection may take to complete its WebSocket (and TLS)
/// handshake before the server drops it (SEC-004). Pre-upgrade connections
/// are unauthenticated, so they must not be held indefinitely.
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

// `StreamingServer` by concern (ARC-003): client/session bookkeeping,
// listeners, per-message handlers, the WebSocket session loop, and the
// `send_*` broadcast API. Construction and `start` stay here.
mod busy_ids;
#[cfg(feature = "streaming")]
mod http2_idle;
mod listen;
mod messages;
#[cfg(feature = "streaming")]
mod page_session;
mod send;
mod sessions;
mod stall;
mod verify;
mod ws_session;

use stall::{Bounded, Progress, ProgressIo};

mod http;
use http::*;
pub use http::{is_loopback_ip, normalize_origin, validate_csp_connect_origin};

/// Request/response types for the tungstenite WS handshake header callback,
/// aliased for readability (the `Callback` trait fixes these exactly).
type WsHandshakeRequest = tokio_tungstenite::tungstenite::http::Request<()>;
type WsHandshakeResponse = tokio_tungstenite::tungstenite::http::Response<()>;
type WsHandshakeErrorResponse = tokio_tungstenite::tungstenite::http::Response<Option<String>>;

// =============================================================================
// Terminal Size Validation
// =============================================================================

/// Minimum terminal columns
pub const MIN_COLS: u16 = 2;
/// Minimum terminal rows
pub const MIN_ROWS: u16 = 1;
/// Maximum terminal columns
/// cap: Columns a streaming client may request for its terminal.
pub const MAX_COLS: u16 = 1000;
/// Maximum terminal rows
/// cap: Rows a streaming client may request for its terminal.
pub const MAX_ROWS: u16 = 500;

/// Validate terminal size is within acceptable bounds
pub fn validate_terminal_size(cols: u16, rows: u16) -> Result<(u16, u16)> {
    if !(MIN_COLS..=MAX_COLS).contains(&cols) || !(MIN_ROWS..=MAX_ROWS).contains(&rows) {
        return Err(StreamingError::InvalidInput(format!(
            "Terminal size {}x{} out of range ({}-{}x{}-{})",
            cols, rows, MIN_COLS, MAX_COLS, MIN_ROWS, MAX_ROWS
        )));
    }
    Ok((cols, rows))
}

// =============================================================================
// Session Factory
// =============================================================================

/// Result returned by SessionFactory::create_session
pub struct SessionFactoryResult {
    /// The terminal instance for the new session
    pub terminal: Arc<RwLock<Terminal>>,
    /// Optional PTY writer for the new session
    pub pty_writer: Option<Arc<Mutex<Box<dyn std::io::Write + Send>>>>,
}

/// Trait for creating new sessions on demand
///
/// Implement this trait to customize how sessions are created (e.g., spawning
/// PTY processes, configuring terminals, etc.)
pub trait SessionFactory: Send + Sync {
    /// Create a new session with the given parameters
    ///
    /// # Arguments
    /// * `session_id` - Unique identifier for the session
    /// * `cols` - Terminal columns
    /// * `rows` - Terminal rows
    /// * `shell_command` - Optional shell command (from preset resolution)
    fn create_session(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
        shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError>;

    /// Setup a session after creation (e.g., spawn background tasks)
    fn setup_session(
        &self,
        session_id: &str,
        session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError>;

    /// Teardown a session (e.g., kill PTY process)
    fn teardown_session(&self, session_id: &str);

    /// Check if a session's backing process is still alive
    fn is_session_alive(&self, _session_id: &str) -> bool {
        true
    }

    /// Close viewer-only sessions as soon as their last client leaves.
    fn close_on_last_disconnect(&self) -> bool {
        false
    }

    /// The client-upload pipe for a session, when this factory backs
    /// sessions with a mux daemon — the only place an upload can
    /// materialize and paste (plain PTY sessions refuse uploads).
    /// Blocking methods; callers run them off the async runtime.
    fn upload_pipe(&self, _session_id: &str) -> Option<std::sync::Arc<dyn UploadForwarder>> {
        None
    }

    /// Create one new default-shell window (a single new pane) in the
    /// daemon session named `mux_session` (`$N` or name), answering
    /// `(window_id, pane_id)`. `name` is the streamer-validated window
    /// name (card 01a1d0d5); the default keeps the daemon's naming.
    /// Only a mux-backed factory can answer: the
    /// default error is the `pane_create_no_daemon` refusal's cause (plain
    /// PTY sessions have no daemon control path). Blocking on daemon I/O,
    /// bounded by the reply deadline; callers run it off the async runtime.
    fn pane_create(
        &self,
        _mux_session: &str,
        _name: Option<&str>,
    ) -> std::io::Result<(String, String)> {
        Err(std::io::Error::other(
            "pane creation requires a mux-backed session",
        ))
    }
}

/// One session's client-upload forwarder: the daemon-side half of the
/// chunked upload verbs (MUX.md "Client uploads") over the session's mux
/// control connection. One upload at a time per session.
pub trait UploadForwarder: Send + Sync {
    /// `upload-begin`: open bounded staging, reply the daemon upload id.
    fn begin(&self, filename: &str, total_bytes: u64) -> std::io::Result<u64>;
    /// `upload-chunk`: append one (capped) chunk; a rejection aborts the
    /// upload daemon-side and the id goes invalid.
    fn chunk(&self, data: &[u8]) -> std::io::Result<()>;
    /// `upload-commit`: seal the spool file and bracket-paste its path
    /// into the session's pane; replies the materialized path. `drop_cell` is
    /// the 1-based (column, row) of a drop, reported ahead of the path to a
    /// pane with DECSET 2032 on.
    fn commit(&self, drop_cell: Option<(u16, u16)>) -> std::io::Result<String>;
    /// `upload-abort`: drop the staging slot, delete the spool file.
    fn abort(&self) -> std::io::Result<()>;
    /// The daemon-side id of the session's in-progress (or last settled)
    /// upload, for the `upload_finished` reports.
    fn upload_id(&self) -> Option<u64>;
}

// =============================================================================
// Connection Parameters
// =============================================================================

/// Parsed connection parameters from URL query string
#[derive(Debug, Clone)]
pub struct ConnectionParams {
    /// Session ID (defaults to "default")
    pub session_id: String,
    /// Whether this connection is read-only
    pub readonly: bool,
    /// Preset name to use for session creation
    pub preset: Option<String>,
    /// Metadata-only connect (`?metadata=1`): browse the par-mux tree
    /// without creating a pane session — no mirror, no size contribution.
    /// The connection rides a factory-free `metadata` state and only the
    /// metadata messages flow (`mux_tree_snapshot` pushes and the
    /// `mux_tree_request` reply, plus the roster); every write path is
    /// refused via the forced read-only flag.
    pub metadata: bool,
}

/// Session ids must match `[A-Za-z0-9_-]{1,64}` (SEC-011): they are used as
/// registry keys and passed to the session factory, so both charset and
/// length are bounded to keep malformed ids out of the session machinery.
fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Refusal text for a pane or workspace id outside the id charset.
const INVALID_SESSION_ID: &str = "invalid session id";

fn names_mux_target(id: &str) -> bool {
    id.starts_with("pane-") || id.starts_with("workspace-")
}

impl ConnectionParams {
    /// Parse connection parameters from a query string map
    pub fn from_query(params: &HashMap<String, String>) -> Self {
        let preset = params.get("preset").cloned();
        // A preset runs in a session of its own unless one is named: joining
        // `default` would hand the client the shared shell instead.
        // With a preset an unusable id is treated as absent: the fallback
        // below would join the shared shell and ignore the preset.
        let session_id = params
            .get("session")
            .filter(|id| !id.is_empty() && (preset.is_none() || is_valid_session_id(id)))
            .cloned()
            .unwrap_or_else(|| match preset {
                Some(_) => format!("preset-{}", uuid::Uuid::new_v4().simple()),
                None => "default".to_string(),
            });
        // SEC-011: session ids are registry keys and factory arguments —
        // restrict them to a bounded `[A-Za-z0-9_-]` charset so malformed
        // ids (path-ish strings, oversized values) never reach the session
        // registry or the spawn factory. Invalid ids fall back to the
        // default session, except one that names a pane or workspace: it is
        // kept so that admission refuses it instead of showing another pane.
        let session_id = if is_valid_session_id(&session_id) || names_mux_target(&session_id) {
            session_id
        } else {
            crate::debug_error!(
                "STREAMING",
                "Rejecting invalid session id {:?} (must match [A-Za-z0-9_-]{{1,64}}); using default",
                session_id
            );
            "default".to_string()
        };
        let readonly = params
            .get("readonly")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        Self {
            session_id,
            readonly,
            preset,
            metadata: params
                .get("metadata")
                .map(|v| v == "true" || v == "1")
                .unwrap_or(false),
        }
    }

    /// Parse connection parameters from a URI query string
    ///
    /// Values are RFC 3986 percent-decoded (ST-015): a client library that
    /// URL-encodes the query (`?session=pane-%30`) must resolve to the same
    /// session as its plain spelling. Malformed escapes pass through and
    /// fail the session-id charset check instead.
    pub fn from_uri_query(query: Option<&str>) -> Self {
        let params: HashMap<String, String> = query
            .unwrap_or("")
            .split('&')
            .filter(|s| !s.is_empty())
            .filter_map(|pair| {
                let mut parts = pair.splitn(2, '=');
                let key = parts.next()?.to_string();
                let value = parts.next().unwrap_or("");
                Some((key, percent_decode_query_component(value)))
            })
            .collect();

        Self::from_query(&params)
    }
}

// =============================================================================
// Guards
// =============================================================================

/// Guard that decrements session client count when dropped
struct SessionClientGuard {
    session: Arc<StreamSessionState>,
    server: Arc<StreamingServer>,
}

impl Drop for SessionClientGuard {
    fn drop(&mut self) {
        let lifecycle = self.server.session_lifecycle.lock();
        self.session.remove_client();
        let mut closed = None;
        if self.session.client_count() == 0
            && self
                .server
                .get_session(&self.session.id)
                .is_some_and(|s| Arc::ptr_eq(&s, &self.session))
            && self
                .server
                .session_factory
                .as_ref()
                .is_some_and(|f| f.close_on_last_disconnect())
        {
            closed = self
                .server
                .remove_session(&self.session.id, "Last viewer disconnected".to_string());
        }
        // The factory call can take long; other ids must not wait for it.
        drop(lifecycle);
        if let Some(closed) = closed {
            self.server.tear_down(closed);
        }
    }
}

/// Guard that decrements global client count when dropped
struct GlobalClientGuard<'a> {
    server: &'a StreamingServer,
}

impl<'a> Drop for GlobalClientGuard<'a> {
    fn drop(&mut self) {
        self.server.remove_client();
    }
}

// =============================================================================
// Client-message dispatch inputs
// =============================================================================

/// The per-connection identity every client-message handler reads: the
/// transport name and client id for logs, and whether the client may
/// write.
#[derive(Debug, Clone, Copy)]
struct ConnCtx<'a> {
    transport_label: &'a str,
    client_id: uuid::Uuid,
    read_only: bool,
}

/// What a connection has already been told about its own refused frames,
/// so a client that keeps sending them is not answered every time.
#[derive(Debug, Default)]
struct ConnNotices {
    /// The `read_only` error was sent.
    read_only: bool,
    /// When the last `input_dropped` error was sent.
    input_dropped: Option<std::time::Instant>,
    /// When the last `payload_too_large` error was sent.
    payload_too_large: Option<std::time::Instant>,
}

/// The fields of a decoded `ClientMessage::Mouse` that
/// [`StreamingServer::handle_mouse`] turns into a mouse report.
///
/// `button` is the raw SGR code space: low bits 0=left, 1=middle,
/// 2=right, 3=none/release, plus the motion bit 32 and the wheel bit 64
/// ORed on top. A `move` event may carry the logical button instead
/// (0 left-held, 3 buttonless); the handler normalizes it with an
/// idempotent `| 32` before encoding. `press`/`release`/`scroll` pass
/// through verbatim.
#[derive(Debug, Clone, Copy)]
struct MouseInput {
    col: u16,
    row: u16,
    button: u8,
    shift: bool,
    ctrl: bool,
    alt: bool,
    event_type: crate::streaming::protocol::MouseEventType,
}

// =============================================================================
// WebSocket transports
// =============================================================================

/// One client connection as [`StreamingServer::run_ws_session`] sees it:
/// decoded client messages in, server messages out. Each transport keeps
/// its own frame handling inside `recv`; both skip text frames and messages
/// with no known member, and return an error for any other undecodable frame.
trait WsTransport: Send {
    /// This connection's client id.
    fn id(&self) -> uuid::Uuid;
    /// The next client message; `Ok(None)` once the peer has closed. An
    /// `Err` ends the session.
    fn recv(&mut self) -> impl std::future::Future<Output = Result<Option<ClientMessage>>> + Send;
    /// Send one server message.
    fn send(&mut self, msg: ServerMessage) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Send one server message already encoded.
    fn send_encoded(
        &mut self,
        bytes: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Whether any frame arrived since the last call. `recv` returns only
    /// client messages, so this is where the answer to a ping shows.
    fn take_heard(&mut self) -> bool;
    /// The payload of the newest pong since the last call.
    fn take_pong(&mut self) -> Option<Vec<u8>>;
    /// Send a keepalive ping carrying `payload`.
    fn ping(&mut self, payload: [u8; 8]) -> impl std::future::Future<Output = Result<()>> + Send;
    /// Complete the closing handshake (best effort). `code` names the
    /// RFC 6455 §7.4.1 status when the server initiates the close (ST-018:
    /// protocol failures carry 1002/1007/1009 instead of an empty close);
    /// `None` keeps the bare reply for a client-initiated close.
    fn close(
        self,
        code: Option<(u16, &'static str)>,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}

/// tungstenite transport (plain TCP or TLS): protobuf and ping/pong live in
/// [`Client`].
impl<S> WsTransport for Client<S>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    fn id(&self) -> uuid::Uuid {
        Client::id(self)
    }

    fn recv(&mut self) -> impl std::future::Future<Output = Result<Option<ClientMessage>>> + Send {
        Client::recv(self)
    }

    fn send(&mut self, msg: ServerMessage) -> impl std::future::Future<Output = Result<()>> + Send {
        Client::send(self, msg)
    }

    fn send_encoded(
        &mut self,
        bytes: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        Client::send_encoded(self, bytes)
    }

    fn take_heard(&mut self) -> bool {
        Client::take_heard(self)
    }

    fn take_pong(&mut self) -> Option<Vec<u8>> {
        Client::take_pong(self)
    }

    fn ping(&mut self, payload: [u8; 8]) -> impl std::future::Future<Output = Result<()>> + Send {
        Client::ping_with(self, payload.to_vec())
    }

    fn close(
        self,
        code: Option<(u16, &'static str)>,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        Client::close(self, code)
    }
}

/// axum transport (the HTTP-served `/ws` route).
struct AxumTransport {
    id: uuid::Uuid,
    socket: axum::extract::ws::WebSocket,
    /// A frame of any kind arrived since `take_heard` last asked.
    heard: bool,
    /// The newest pong's payload, until `take_pong` asks for it.
    pong: Option<Vec<u8>>,
}

impl WsTransport for AxumTransport {
    fn id(&self) -> uuid::Uuid {
        self.id
    }

    async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        use axum::extract::ws::Message as AxumMessage;
        loop {
            let frame = self.socket.recv().await;
            self.heard = true;
            match frame {
                Some(Ok(AxumMessage::Binary(data))) => match decode_client_message(&data) {
                    Ok(msg) => return Ok(Some(msg)),
                    // ST-019: a message naming no known member comes from a
                    // newer client and must not end the session.
                    Err(e) if e.to_string().contains("Empty client message") => {
                        crate::debug_log!(
                            "STREAMING",
                            "skipping a client message with no known member"
                        );
                    }
                    Err(e) => return Err(e),
                },
                Some(Ok(AxumMessage::Text(_))) => {
                    crate::debug_error!(
                        "STREAMING",
                        "Text messages not supported, use binary protocol"
                    );
                }
                Some(Ok(AxumMessage::Ping(_))) => {}
                Some(Ok(AxumMessage::Pong(data))) => self.pong = Some(data.to_vec()),
                Some(Ok(AxumMessage::Close(_))) | None => return Ok(None),
                Some(Err(e)) => return Err(StreamingError::WebSocketError(e.to_string())),
            }
        }
    }

    async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        let bytes = crate::streaming::client::encode_frame(&msg)?;
        self.send_encoded(bytes).await
    }

    async fn send_encoded(&mut self, bytes: Vec<u8>) -> Result<()> {
        self.socket
            .send(axum::extract::ws::Message::Binary(bytes.into()))
            .await
            .map_err(|e| StreamingError::WebSocketError(e.to_string()))
    }

    fn take_heard(&mut self) -> bool {
        std::mem::take(&mut self.heard)
    }

    fn take_pong(&mut self) -> Option<Vec<u8>> {
        self.pong.take()
    }

    async fn ping(&mut self, payload: [u8; 8]) -> Result<()> {
        self.socket
            .send(axum::extract::ws::Message::Ping(payload.to_vec().into()))
            .await
            .map_err(|e| StreamingError::WebSocketError(e.to_string()))
    }

    /// When the client initiated the close, tungstenite already queued our
    /// reply when it read their Close frame and a further send is
    /// rejected; `flush()` writes the queued reply instead.
    async fn close(mut self, code: Option<(u16, &'static str)>) -> Result<()> {
        use futures_util::SinkExt;
        let frame = code
            .map(|(c, r)| {
                axum::extract::ws::Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: c,
                    reason: r.into(),
                }))
            })
            .unwrap_or(axum::extract::ws::Message::Close(None));
        if self.socket.send(frame).await.is_err() {
            self.socket
                .flush()
                .await
                .map_err(|e| StreamingError::WebSocketError(e.to_string()))?;
        }
        Ok(())
    }
}

// =============================================================================
// Streaming Server
// =============================================================================

/// WebSocket streaming server for terminal sessions
pub struct StreamingServer {
    /// Atomic counter for tracking total connected clients across all sessions
    client_count: AtomicUsize,
    /// Server bind address
    addr: String,
    /// Server configuration
    config: StreamingConfig,
    /// Registry of active sessions
    sessions: SessionRegistry,
    /// Serializes viewer admission with last-viewer teardown.
    session_lifecycle: Mutex<()>,
    /// Ids whose factory teardown is pending
    busy_ids: Arc<busy_ids::BusyIds>,
    /// Factory for creating new sessions on demand
    session_factory: Option<Arc<dyn SessionFactory>>,
    /// Optional theme information to send to clients
    theme: Option<ThemeInfo>,
    /// Handshakes in progress on the WebSocket-only listeners, oldest first
    pending_handshakes: Mutex<std::collections::VecDeque<tokio::sync::oneshot::Sender<()>>>,
    /// Global shutdown signal: `Some(reason)` once [`StreamingServer::shutdown`]
    /// ran. Terminal: a shut down server never serves again.
    shutdown: tokio::sync::watch::Sender<Option<String>>,
    /// Failed-auth throttle shared by the HTTP middleware and the WS
    /// handshake callback (SEC-004)
    auth_throttle: Arc<Mutex<http::AuthFailureThrottle>>,
    /// Cookie sessions for the web page's WebSocket (RC-031)
    #[cfg(feature = "streaming")]
    page_sessions: page_session::PageSessions,
    /// Web-root file bytes shared between the responses now sending them
    #[cfg(feature = "streaming")]
    web_files: http::WebFileCache,
    /// par-mux roster watcher; when set, every client receives the roster on connect
    #[cfg(feature = "mux")]
    roster: std::sync::OnceLock<Arc<crate::streaming::RosterWatcher>>,
    /// par-mux tree watcher; when set, every client receives the workspace
    /// tree on connect and on every structural change
    #[cfg(feature = "mux")]
    tree: std::sync::OnceLock<Arc<crate::streaming::TreeWatcher>>,
}

impl StreamingServer {
    /// Create a new streaming server (backward-compatible single-session mode)
    pub fn new(terminal: Arc<RwLock<Terminal>>, addr: String) -> Self {
        Self::with_config(terminal, addr, StreamingConfig::default())
    }

    /// Create a new streaming server with custom configuration (backward-compatible)
    pub fn with_config(
        terminal: Arc<RwLock<Terminal>>,
        addr: String,
        config: StreamingConfig,
    ) -> Self {
        let sessions = SessionRegistry::new(config.max_sessions);

        // Apply the configured Kitty file-media gate to the caller-supplied
        // terminal too (SEC-114, matching the session-factory path below):
        // PTY output is untrusted input, so `t=t`/`t=f` APCs must not
        // read/delete arbitrary files just because this constructor bypassed
        // the factory.
        terminal
            .write()
            .set_allow_file_media(config.kitty_file_media);

        // Create default session
        let default_session = Arc::new(StreamSessionState::new(
            "default".to_string(),
            terminal,
            None,
            config.send_initial_screen,
        ));

        // Insert into registry
        let _ = sessions.insert("default".to_string(), Arc::clone(&default_session));
        crate::streaming::metrics::Metrics::global().session_opened();

        Self {
            client_count: AtomicUsize::new(0),
            #[cfg(feature = "mux")]
            roster: std::sync::OnceLock::new(),
            #[cfg(feature = "mux")]
            tree: std::sync::OnceLock::new(),
            addr,
            config,
            sessions,
            session_lifecycle: Mutex::new(()),
            busy_ids: Arc::default(),
            #[cfg(feature = "streaming")]
            web_files: Default::default(),
            session_factory: None,
            theme: None,
            pending_handshakes: Mutex::default(),
            shutdown: tokio::sync::watch::Sender::new(None),
            auth_throttle: Arc::new(Mutex::new(http::AuthFailureThrottle::default())),
            #[cfg(feature = "streaming")]
            page_sessions: page_session::PageSessions::default(),
        }
    }

    /// Create a streaming server with a session factory for multi-session support
    pub fn with_factory(
        addr: String,
        config: StreamingConfig,
        factory: Arc<dyn SessionFactory>,
    ) -> Self {
        let sessions = SessionRegistry::new(config.max_sessions);

        Self {
            client_count: AtomicUsize::new(0),
            #[cfg(feature = "mux")]
            roster: std::sync::OnceLock::new(),
            #[cfg(feature = "mux")]
            tree: std::sync::OnceLock::new(),
            addr,
            config,
            sessions,
            session_lifecycle: Mutex::new(()),
            busy_ids: Arc::default(),
            #[cfg(feature = "streaming")]
            web_files: Default::default(),
            session_factory: Some(factory),
            theme: None,
            pending_handshakes: Mutex::default(),
            shutdown: tokio::sync::watch::Sender::new(None),
            auth_throttle: Arc::new(Mutex::new(http::AuthFailureThrottle::default())),
            #[cfg(feature = "streaming")]
            page_sessions: page_session::PageSessions::default(),
        }
    }

    /// Set the theme to be sent to clients on connection
    pub fn set_theme(&mut self, theme: ThemeInfo) {
        // Each connect message reads its session's copy. A session created
        // later takes the server's.
        for session in self.sessions.all() {
            *session.theme.write() = Some(theme.clone());
        }
        self.theme = Some(theme);
    }

    // -- Backward-compatible single-session accessors --

    /// The default session, when present. Single-session mode creates it in
    /// [`StreamingServer::with_config`]; the session registry is its only
    /// owner, so `close_session("default")` leaves no stale handle behind.
    fn default_session(&self) -> Option<Arc<StreamSessionState>> {
        self.sessions.get("default")
    }

    /// Set the PTY writer for handling client input (routes to default session)
    pub fn set_pty_writer(&self, writer: Arc<Mutex<Box<dyn std::io::Write + Send>>>) {
        if let Some(session) = self.default_session() {
            session.set_pty_writer(writer);
        }
    }

    /// Get a clone of the output sender channel (routes to default session)
    pub fn get_output_sender(&self) -> mpsc::Sender<OutputChunk> {
        if let Some(session) = self.default_session() {
            session.get_output_sender()
        } else {
            // Create a dummy channel that will never be read
            let (tx, _rx) = mpsc::channel::<OutputChunk>(1);
            tx
        }
    }

    /// Get a clone of the resize receiver (routes to default session)
    pub fn get_resize_receiver(
        &self,
    ) -> Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>> {
        if let Some(session) = self.default_session() {
            session.get_resize_receiver()
        } else {
            let (_tx, rx) = mpsc::unbounded_channel();
            Arc::new(tokio::sync::Mutex::new(rx))
        }
    }

    /// Get the current number of connected clients
    pub fn client_count(&self) -> usize {
        self.client_count.load(Ordering::Relaxed)
    }

    /// Get the maximum number of clients allowed
    pub fn max_clients(&self) -> usize {
        self.config.max_clients
    }

    /// Start the streaming server
    pub async fn start(self: Arc<Self>) -> Result<()> {
        self.serve_on(None).await
    }

    /// Start serving on an already-bound listener instead of binding
    /// [`StreamingServer::addr`](StreamingServer) (ST-023): the streamer
    /// binds during bootstrap, so an ephemeral `--port 0` can print the
    /// actually-served port in its banner and hand that exact listener here.
    /// The listener must still be in blocking mode; the conversion happens
    /// in the serve path.
    pub async fn start_with_listener(
        self: Arc<Self>,
        listener: std::net::TcpListener,
    ) -> Result<()> {
        self.serve_on(Some(listener)).await
    }

    /// The shared serve dispatch behind `start` and `start_with_listener`:
    /// the SEC-202 query-key warning, then the listener/TLS mode selection.
    async fn serve_on(self: Arc<Self>, pre_bound: Option<std::net::TcpListener>) -> Result<()> {
        // SEC-202: the query-string key exists only because browser WebSocket
        // clients cannot set auth headers; it leaks into proxy logs and history.
        if self.config.allow_api_key_in_query && self.config.api_key.is_some() {
            log::warn!(
                "API key authentication via ?api_key= query parameter is enabled; \
                 query strings are recorded in proxy/access logs and browser history. \
                 Prefer the Authorization or X-API-Key header where the client allows it."
            );
        }
        // An empty key would accept an empty X-API-Key header.
        if self
            .config
            .api_key
            .as_ref()
            .is_some_and(|key| key.trim().is_empty())
        {
            return Err(StreamingError::ServerError(
                "API key is empty: set a non-empty key or remove it".to_string(),
            ));
        }
        let use_tls = self.config.tls.is_some();

        // Returning from the serve future drops its listener, which is what
        // closes the port on shutdown.
        if self.config.enable_http {
            if use_tls {
                self.start_with_https(pre_bound).await
            } else {
                self.start_with_http(pre_bound).await
            }
        } else {
            let server = Arc::clone(&self);
            let serve = async move {
                if use_tls {
                    server.start_websocket_only_tls(pre_bound).await
                } else {
                    server.start_websocket_only(pre_bound).await
                }
            };
            tokio::select! {
                biased;
                _ = self.shutdown_requested() => Ok(()),
                result = serve => result,
            }
        }
    }

    /// Resolves once [`StreamingServer::shutdown`] has been called.
    async fn shutdown_requested(&self) {
        // The sender lives in `self`, so the channel cannot close under us.
        let _ = self.shutdown.subscribe().wait_for(Option::is_some).await;
    }

    /// The reason given to [`StreamingServer::shutdown`], once it has run.
    fn shutdown_reason(&self) -> Option<String> {
        self.shutdown.borrow().clone()
    }

    // -- Backward-compatible send helpers (route to default session) --
}

/// One row of the [`should_send`] routing table: which message variants
/// the row covers, and the event subscription they consult.
struct SendRule {
    /// Names of the covered `ServerMessage` variants (the Rust variant
    /// identifiers).
    variants: &'static [&'static str],
    /// The event type these variants subscribe to; `None` for messages
    /// that pass any filter unfiltered.
    event: Option<EventType>,
}

/// The message → event routing table [`should_send`], in enum declaration
/// order. Exhaustiveness is enforced two ways: the `should_send` match over
/// [`ServerMessage::VARIANT_NAMES`] below is wildcard-free (a new variant
/// fails to compile until it lands in a rule here), and the
/// `send_rules_cover_every_variant` test pins the rule set to the same
/// registry.
const SEND_RULES: &[SendRule] = &[
    SendRule {
        variants: &["Output"],
        event: Some(EventType::Output),
    },
    // Borders ride with the output they describe.
    SendRule {
        variants: &["CellBorders", "CellBorderRows"],
        event: Some(EventType::Output),
    },
    SendRule {
        variants: &["CursorPosition"],
        event: Some(EventType::Cursor),
    },
    SendRule {
        variants: &["Bell"],
        event: Some(EventType::Bell),
    },
    SendRule {
        variants: &["Title"],
        event: Some(EventType::Title),
    },
    SendRule {
        variants: &["Resize"],
        event: Some(EventType::Resize),
    },
    SendRule {
        variants: &["CwdChanged"],
        event: Some(EventType::Cwd),
    },
    SendRule {
        variants: &["TriggerMatched"],
        event: Some(EventType::Trigger),
    },
    SendRule {
        variants: &["ActionNotify", "ActionMarkLine"],
        event: Some(EventType::Action),
    },
    SendRule {
        variants: &["ModeChanged"],
        event: Some(EventType::Mode),
    },
    SendRule {
        variants: &["GraphicsAdded", "InlineImage"],
        event: Some(EventType::Graphics),
    },
    SendRule {
        variants: &["HyperlinkAdded"],
        event: Some(EventType::Hyperlink),
    },
    SendRule {
        variants: &["UserVarChanged"],
        event: Some(EventType::UserVar),
    },
    SendRule {
        variants: &["ProgressBarChanged"],
        event: Some(EventType::ProgressBar),
    },
    SendRule {
        variants: &["BadgeChanged"],
        event: Some(EventType::Badge),
    },
    SendRule {
        variants: &["SelectionChanged"],
        event: Some(EventType::Selection),
    },
    SendRule {
        variants: &["ClipboardSync"],
        event: Some(EventType::Clipboard),
    },
    SendRule {
        variants: &["ShellIntegrationEvent"],
        event: Some(EventType::Shell),
    },
    SendRule {
        variants: &["SystemStats"],
        event: Some(EventType::SystemStats),
    },
    SendRule {
        variants: &["ZoneOpened", "ZoneClosed", "ZoneScrolledOut"],
        event: Some(EventType::Zone),
    },
    SendRule {
        variants: &["EnvironmentChanged"],
        event: Some(EventType::Environment),
    },
    SendRule {
        variants: &["RemoteHostTransition"],
        event: Some(EventType::RemoteHost),
    },
    SendRule {
        variants: &["SubShellDetected"],
        event: Some(EventType::SubShell),
    },
    SendRule {
        variants: &["SemanticSnapshot"],
        event: Some(EventType::Snapshot),
    },
    SendRule {
        variants: &[
            "FileTransferStarted",
            "FileTransferProgress",
            "FileTransferCompleted",
            "FileTransferFailed",
        ],
        event: Some(EventType::FileTransfer),
    },
    SendRule {
        variants: &["UploadRequested"],
        event: Some(EventType::UploadRequest),
    },
    SendRule {
        variants: &["ScreenCleared"],
        event: Some(EventType::ScreenCleared),
    },
    SendRule {
        variants: &["PointerShapeChanged"],
        event: Some(EventType::PointerShape),
    },
    // Always send system messages.
    SendRule {
        variants: &[
            "Connected",
            "Refresh",
            "Error",
            "Shutdown",
            "PaneSizeStatus",
            "ViewerPresence",
            "AgentRoster",
            "AgentStateChanged",
            "UploadStarted",
            "UploadFinished",
            "MuxTreeSnapshot",
            "PaneProcessState",
            "PaneCreated",
            "Pong",
        ],
        event: None,
    },
];

/// The event type a variant routes to, from [`SEND_RULES`]. A variant name
/// missing from the table is a table/enum drift: return `None` (unrouted),
/// and `send_rules_cover_every_variant` fails in tests.
fn rule_event_for(variant: &str) -> Option<EventType> {
    SEND_RULES
        .iter()
        .find(|rule| rule.variants.contains(&variant))
        .and_then(|rule| rule.event.clone())
}

/// Check if a message should be sent based on client's subscription filter
fn should_send(
    msg: &ServerMessage,
    subscriptions: &Option<std::collections::HashSet<crate::streaming::protocol::EventType>>,
) -> bool {
    let Some(subs) = subscriptions else {
        return true; // No filter = send everything
    };
    match rule_event_for(msg.variant_name()) {
        // Always-send rows and unrouted variants pass any filter.
        None => true,
        Some(event) => subs.contains(&event),
    }
}

#[cfg(test)]
mod send_rule_tests {
    use super::*;

    /// The routing table and the enum's variant registry must agree
    /// exactly: every variant routed once, nothing unrouted, no stale
    /// names. The registry is compile-tied to the enum by the
    /// `VariantNames` derive's no-wildcard match (QA-005).
    #[test]
    fn send_rules_cover_every_variant() {
        use std::collections::BTreeSet;
        let mut routed = BTreeSet::new();
        for rule in SEND_RULES {
            for variant in rule.variants {
                assert!(
                    routed.insert(*variant),
                    "variant {variant} appears in more than one SendRule"
                );
            }
        }
        assert_eq!(
            routed,
            ServerMessage::VARIANT_NAMES.iter().copied().collect(),
            "SEND_RULES and the ServerMessage variant registry disagree"
        );
    }

    /// ST-015: a percent-encoded query value resolves to the same session
    /// as its plain spelling (RFC 3986 §2.3), and an invalid id still
    /// falls back to the default session.
    #[test]
    fn uri_query_percent_decodes_session_values() {
        let params = ConnectionParams::from_uri_query(Some("session=pane-%30"));
        assert_eq!(params.session_id, "pane-0");
        let params = ConnectionParams::from_uri_query(Some("session=pane-%31&readonly=1"));
        assert_eq!(params.session_id, "pane-1");
        assert!(params.readonly);
        let params = ConnectionParams::from_uri_query(Some("session=pane-0"));
        assert_eq!(params.session_id, "pane-0", "plain spelling unchanged");
        let params = ConnectionParams::from_uri_query(Some("session=a%2E%2E"));
        assert_eq!(
            params.session_id, "default",
            "an id that decodes to an invalid charset falls back to default"
        );
    }
}

#[cfg(test)]
mod origin_tests;

impl std::fmt::Debug for StreamingServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingServer")
            .field("addr", &self.addr)
            .field("config", &self.config)
            .finish()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pass2_tests;

#[cfg(test)]
pub(crate) mod refresh_tests;

#[cfg(test)]
mod keepalive_tests;
#[cfg(test)]
mod offload_tests;
#[cfg(test)]
mod teardown_tests;
