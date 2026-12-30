//! Socket-level regressions for the second adversarial pass.

use super::*;
use crate::streaming::HttpBasicAuthConfig;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

const BASIC: &str = "Authorization: Basic dXNlcjpwYXNz\r\n"; // user:pass

struct Running {
    server: Arc<StreamingServer>,
    port: u16,
    _root: tempfile::TempDir,
}

fn start(change: impl FnOnce(&mut StreamingConfig)) -> Running {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    start_on(listener, change)
}

/// A response size that leaves its end held by HTTP/2 behind a full socket.
const HELD_END: usize = if cfg!(target_os = "linux") {
    350 * 1024
} else {
    600 * 1024
};

/// [`start`], except on Windows with a small send buffer on every accepted
/// socket: the default buffers can take a whole response of this size.
fn start_for_held_end(change: impl FnOnce(&mut StreamingConfig)) -> Running {
    if cfg!(windows) {
        return start(change);
    }
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.set_send_buffer_size(32 * 1024).expect("buffer");
    socket
        .bind(([127, 0, 0, 1], 0).into())
        .expect("bind to loopback");
    let listener = socket.listen(16).expect("listen").into_std();
    start_on(listener.expect("listener"), change)
}

fn start_on(listener: std::net::TcpListener, change: impl FnOnce(&mut StreamingConfig)) -> Running {
    let root = tempfile::tempdir().expect("web root");
    for (path, body) in [
        ("index.html", "<html>ROOT</html>"),
        ("sub/index.html", "<html>SUB</html>"),
        ("sub/deep/a.html", "<html>A</html>"),
        ("UP.HTML", "<html>UP</html>"),
        ("old.htm", "<html>OLD</html>"),
        ("x.xhtml", "<html>X</html>"),
        ("a.js", "1"),
        ("sub/a.css", "a{}"),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        std::fs::write(path, body).expect("file");
    }
    let mut config = StreamingConfig {
        enable_http: true,
        web_root: root.path().to_string_lossy().into_owned(),
        ..StreamingConfig::default()
    };
    change(&mut config);
    let port = listener.local_addr().expect("addr").port();
    let server = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        format!("127.0.0.1:{port}"),
        config,
    ));
    let serving = server.clone();
    tokio::spawn(async move { serving.start_with_listener(listener).await });
    Running {
        server,
        port,
        _root: root,
    }
}

fn basic(config: &mut StreamingConfig) {
    config.http_basic_auth = Some(HttpBasicAuthConfig::with_password(
        "user".into(),
        "pass".into(),
    ));
}

/// Send one request and keep the socket, returning the response head.
async fn open(running: &Running, request: String) -> (String, TcpStream) {
    let mut stream = TcpStream::connect(("127.0.0.1", running.port))
        .await
        .expect("connect");
    stream.write_all(request.as_bytes()).await.expect("send");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while !head.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).await.expect("read") == 0 {
                break;
            }
            head.push(byte[0]);
        }
    })
    .await
    .expect("response");
    (String::from_utf8_lossy(&head).into_owned(), stream)
}

fn status(head: &str) -> &str {
    head.split(' ').nth(1).unwrap_or("")
}

fn get(path: &str, port: u16, extra: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: close\r\n\r\n")
}

fn upgrade(path: &str, port: u16, extra: &str) -> String {
    let nonce = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7u8; 16]);
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: {nonce}\r\n\r\n"
    )
}

/// Wait until the global client count is `expected`.
async fn settles_at(server: &StreamingServer, expected: usize, within: Duration) {
    // A positive wait: `within` only catches a hang.
    let within = within.max(std::time::Duration::from_secs(90));
    let reached = tokio::time::timeout(within, async {
        while server.client_count() != expected {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "client count is {}, not {expected}",
        server.client_count()
    );
}

/// sa-01
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_huge_keepalive_does_not_end_the_connection() {
    for enable_http in [false, true] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.keepalive_interval = u64::MAX;
        });
        let path = if enable_http { "ws" } else { "" };
        let url = format!("ws://127.0.0.1:{}/{path}", running.port);
        let (mut socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect");
        // timing: observation window: the socket must stay open.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(700);
        while let Ok(frame) = tokio::time::timeout_at(deadline, socket.next()).await {
            let frame = frame.expect("open").expect("no error");
            assert!(!frame.is_close(), "closed: {frame:?}");
        }
        socket.close(None).await.expect("close");
    }
}

/// sa-02
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_network_names_are_strings() {
    let running = start(|c| {
        c.enable_system_stats = true;
        c.system_stats_interval_secs = 1;
    });
    let url = format!("ws://127.0.0.1:{}/stats", running.port);
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect");
    let text = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        loop {
            let frame = socket.next().await.expect("open").expect("frame");
            if frame.is_text() {
                break frame.into_text().expect("text");
            }
        }
    })
    .await
    .expect("a stats frame");
    let stats: serde_json::Value = serde_json::from_str(&text).expect("json");
    let networks = stats["networks"].as_array().expect("networks");
    assert!(!networks.is_empty(), "no interface to check");
    for network in networks {
        assert!(network["name"].is_string(), "{network}");
    }
}

/// sa-03
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_spelling_of_a_page_needs_the_login() {
    let running = start(basic);
    let port = running.port;
    let ip = std::net::IpAddr::from([127, 0, 0, 1]);
    let reset = || running.server.auth_throttle.lock().record_success(Some(ip));
    for path in [
        "/",
        "/index.html",
        "/index%2ehtml",
        "/index%2Ehtm%6c",
        "/sub",
        "/sub/",
        "/sub%2f",
        "/sub%2findex%2ehtml",
        "/sub/deep/a.htm%6c",
        "/UP.HTML",
        "/old.htm",
        "/x.xhtml",
        "/missing.html",
    ] {
        let (head, _) = open(&running, get(path, port, "")).await;
        assert_eq!(status(&head), "401", "{path}: {head}");
        assert!(
            head.to_ascii_lowercase().contains("www-authenticate"),
            "{path}"
        );
        reset();
        let (head, _) = open(&running, get(path, port, BASIC)).await;
        let served = path != "/missing.html";
        assert_eq!(status(&head), if served { "200" } else { "404" }, "{path}");
        assert_eq!(
            head.to_ascii_lowercase().contains("set-cookie"),
            served,
            "{path}: {head}"
        );
    }
    for path in [
        "/a.js",
        "/sub/a.css",
        "/sub%2fa.css",
        "/a%2ejs",
        "/missing.js",
    ] {
        let (head, _) = open(&running, get(path, port, "")).await;
        assert_ne!(status(&head), "401", "{path}");
        assert!(!head.to_ascii_lowercase().contains("set-cookie"), "{path}");
    }
}

/// sa-04: the cap covers /stats, and every way out returns the slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stats_viewers_count_toward_max_clients() {
    let running = start(|c| {
        c.enable_system_stats = true;
        c.max_clients = 2;
    });
    let port = running.port;
    let (head, first) = open(&running, upgrade("/stats", port, "")).await;
    assert_eq!(status(&head), "101", "{head}");
    let (head, second) = open(&running, upgrade("/stats", port, "")).await;
    assert_eq!(status(&head), "101", "{head}");
    settles_at(&running.server, 2, Duration::from_secs(5)).await;
    for path in ["/stats", "/stats", "/ws"] {
        let (head, _) = open(&running, upgrade(path, port, "")).await;
        assert_eq!(status(&head), "503", "{path}: {head}");
    }
    assert_eq!(running.server.client_count(), 2, "a refusal took no slot");
    drop(first);
    settles_at(&running.server, 1, Duration::from_secs(10)).await;
    drop(second);
    settles_at(&running.server, 0, Duration::from_secs(10)).await;
}

/// A viewer that reads, and so answers pings. Ends when the server closes it.
async fn answering(port: u16, path: &str) -> tokio::task::JoinHandle<()> {
    let url = format!("ws://127.0.0.1:{port}{path}");
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect");
    tokio::spawn(async move {
        while let Some(Ok(frame)) = socket.next().await {
            if frame.is_close() {
                return;
            }
        }
    })
}

fn quick_keepalive(config: &mut StreamingConfig) {
    config.enable_system_stats = true;
    config.system_stats_interval_secs = 1;
    config.keepalive_interval = 1;
}

/// sa-04: a client that never answers the keepalive ping is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_viewer_is_dropped() {
    let running = start(quick_keepalive);
    let mut silent = Vec::new();
    let mut reading = Vec::new();
    for path in ["/stats", "/ws"] {
        let (head, socket) = open(&running, upgrade(path, running.port, "")).await;
        assert_eq!(status(&head), "101", "{path}: {head}");
        silent.push(socket);
        reading.push(answering(running.port, path).await);
    }
    settles_at(&running.server, 4, Duration::from_secs(5)).await;
    settles_at(&running.server, 2, Duration::from_secs(20)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(running.server.client_count(), 2, "the readers stay");
    assert!(reading.iter().all(|task| !task.is_finished()));
}

/// A viewer that only watches answers pings and sends nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watching_viewer_stays_without_http() {
    let running = start(|c| {
        c.enable_http = false;
        c.keepalive_interval = 1;
    });
    let reading = answering(running.port, "/").await;
    settles_at(&running.server, 1, Duration::from_secs(5)).await;
    tokio::time::sleep(Duration::from_secs(13)).await;
    assert!(!reading.is_finished(), "the viewer was dropped");
    assert_eq!(running.server.client_count(), 1);
}

/// The server's own stall is not the viewer's silence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_stall_does_not_drop_an_answering_viewer() {
    // One thread, so blocking it stops every connection of the server.
    let serving = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let running = {
        let _on_it = serving.enter();
        start(quick_keepalive)
    };
    let mut reading = Vec::new();
    for path in ["/stats", "/ws"] {
        reading.push((path, answering(running.port, path).await));
    }
    settles_at(&running.server, 2, Duration::from_secs(5)).await;
    let stall = serving.spawn(async { std::thread::sleep(Duration::from_secs(11)) });
    stall.await.expect("stall");
    tokio::time::sleep(Duration::from_secs(2)).await;
    for (path, task) in &reading {
        assert!(!task.is_finished(), "{path} was dropped");
    }
    assert_eq!(running.server.client_count(), 2);
    serving.shutdown_background();
}

/// sa-07: the guard stays on for every spelling of a loopback bind.
#[test]
fn a_loopback_bind_keeps_the_host_guard() {
    for addr in [
        "127.0.0.1:80",
        "localhost:0",
        "[::1]:80",
        "::1:80",
        "[::ffff:127.0.0.1]:80",
    ] {
        let guard = http::StaticHostGuard::from_bind_addr(addr);
        assert!(guard.is_enabled(), "{addr}");
    }
}

/// s-01: an IPv4-mapped loopback bind skips auth, so both guarded routes must
/// refuse a foreign Host and admit every spelling of the bind's own.
#[tokio::test]
async fn a_mapped_loopback_bind_holds_both_routes_to_the_host_guard() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().expect("web root");
    std::fs::write(root.path().join("a.js"), "1").expect("file");
    let app = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "[::ffff:127.0.0.1]:8099".to_string(),
        StreamingConfig {
            enable_http: true,
            web_root: root.path().to_string_lossy().into_owned(),
            ..StreamingConfig::default()
        },
    ))
    .build_http_app();
    for path in ["/sessions", "/a.js"] {
        for (host, expected) in [
            ("evil.test:8099", 403),
            ("[::ffff:192.168.1.5]:8099", 403),
            ("127.0.0.1:8099", 200),
            ("localhost:8099", 200),
            ("[::ffff:127.0.0.1]:8099", 200),
            ("[::ffff:7f00:1]:8099", 200),
            ("[0:0:0:0:0:0:0:1]:8099", 200),
        ] {
            let request = axum::http::Request::builder()
                .uri(path)
                .header("host", host)
                .body(axum::body::Body::empty())
                .expect("request");
            let response = app.clone().oneshot(request).await.expect("infallible");
            assert_eq!(response.status().as_u16(), expected, "{host} {path}");
        }
    }
}

/// s-02: a client that opens no window holds its response bodies, so
/// concurrent responses for one file share one copy of it.
#[tokio::test]
async fn concurrent_responses_for_one_file_share_its_bytes() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().expect("web root");
    let file = root.path().join("a.js");
    std::fs::write(&file, vec![b'1'; 4096]).expect("file");
    let app = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:8099".to_string(),
        StreamingConfig {
            enable_http: true,
            web_root: root.path().to_string_lossy().into_owned(),
            ..StreamingConfig::default()
        },
    ))
    .build_http_app();
    let fetch = || async {
        let request = axum::http::Request::builder()
            .uri("/a.js")
            .body(axum::body::Body::empty())
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("infallible");
        assert_eq!(response.status().as_u16(), 200);
        let length = response.headers()["content-length"].clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(length.to_str().expect("text"), body.len().to_string());
        body
    };
    let first = fetch().await;
    let second = fetch().await;
    assert_eq!(first.as_ptr(), second.as_ptr(), "a copy per response");

    // Another length, so the change shows however coarse the mtime is.
    std::fs::write(&file, vec![b'2'; 5000]).expect("rewrite");
    let changed = fetch().await;
    assert_eq!(&changed[..], &vec![b'2'; 5000][..]);
    assert_eq!(&first[..], &vec![b'1'; 4096][..]);

    // The same length, told apart by the mtime alone.
    let later = std::time::SystemTime::now() + Duration::from_secs(60);
    std::fs::write(&file, vec![b'3'; 5000]).expect("rewrite");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|file| file.set_modified(later))
        .expect("mtime");
    assert_eq!(&fetch().await[..], &vec![b'3'; 5000][..]);
    assert_eq!(&changed[..], &vec![b'2'; 5000][..]);
}

/// sa-07
#[test]
fn a_malformed_authority_is_not_loopback() {
    for origin in [
        "http://[::1].evil.example",
        "http://[::1]evil.example",
        "http://[::1]:80.evil.example",
        "http://localhost:80@evil.example",
        "http://127.0.0.1:x",
        "http://[::1",
    ] {
        assert!(!check_ws_origin(Some(origin), None), "{origin}");
    }
    for origin in [
        "http://localhost",
        "http://localhost:",
        "http://localhost:8099",
        "https://LocalHost:8099/path",
        "http://127.0.0.1:1",
        "http://[::1]",
        "http://[::1]:8099",
    ] {
        assert!(check_ws_origin(Some(origin), None), "{origin}");
    }
}
/// sa-08
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_cookies_do_not_hide_the_live_one() {
    let running = start(basic);
    let port = running.port;
    let (head, _) = open(&running, get("/", port, BASIC)).await;
    let live = head
        .lines()
        .find_map(|l| l.strip_prefix("set-cookie: "))
        .expect("cookie")
        .split(';')
        .next()
        .expect("pair")
        .to_string();
    let stale = format!("par_term_ws_{port}={}; ", "A".repeat(43));
    let extra = format!(
        "Origin: http://127.0.0.1:{port}\r\nCookie: {}{live}\r\n",
        stale.repeat(12)
    );
    let (head, _) = open(&running, upgrade("/ws", port, &extra)).await;
    assert_eq!(status(&head), "101", "{head}");
}
type Created = Arc<Mutex<Vec<(String, Option<String>)>>>;
type TornDown = Arc<Mutex<Vec<String>>>;

/// Records the command each created session was asked to run.
struct PresetFactory(Created, TornDown);

impl SessionFactory for PresetFactory {
    fn create_session(
        &self,
        session_id: &str,
        _cols: u16,
        _rows: u16,
        shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        self.0
            .lock()
            .push((session_id.to_string(), shell_command.map(str::to_owned)));
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, session_id: &str) {
        self.1.lock().push(session_id.to_string());
    }
}

fn preset_server(max_sessions: usize) -> (Arc<StreamingServer>, Created, TornDown) {
    let created: Created = Arc::default();
    let torn: TornDown = Arc::default();
    let mut config = StreamingConfig {
        max_sessions,
        ..StreamingConfig::default()
    };
    config.presets.insert("cat".into(), "/bin/cat".into());
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        config,
        Arc::new(PresetFactory(created.clone(), torn.clone())),
    ));
    (server, created, torn)
}

/// sb-05
#[tokio::test]
async fn a_preset_without_a_session_gets_its_own() {
    let (server, created, torn) = preset_server(3);
    // The startup default session.
    server
        .resolve_session(&ConnectionParams::from_uri_query(None))
        .expect("default");
    let first = ConnectionParams::from_uri_query(Some("preset=cat"));
    let second = ConnectionParams::from_uri_query(Some("preset=cat&session="));
    assert_ne!(first.session_id, "default");
    assert_ne!(first.session_id, second.session_id);
    assert!(is_valid_session_id(&first.session_id));
    let session = server
        .resolve_session_off_runtime(&first)
        .await
        .expect("preset session");
    assert_eq!(session.id, first.session_id);
    assert_eq!(
        created.lock().last().expect("created").1.as_deref(),
        Some("/bin/cat")
    );
    // --max-sessions bounds the minted sessions.
    server.resolve_session(&second).expect("third session");
    let third = ConnectionParams::from_uri_query(Some("preset=cat"));
    assert!(matches!(
        server.resolve_session(&third),
        Err(StreamingError::MaxSessionsReached)
    ));
    assert_eq!(
        *torn.lock(),
        std::slice::from_ref(&third.session_id),
        "not left behind"
    );
    // A named session and a plain connect are unchanged.
    assert_eq!(
        ConnectionParams::from_uri_query(Some("session=a&preset=cat")).session_id,
        "a"
    );
    assert_eq!(
        ConnectionParams::from_uri_query(Some("")).session_id,
        "default"
    );
}

/// sb-05: unknown names are refused even when the session exists.
#[tokio::test]
async fn an_unknown_preset_is_refused_by_name() {
    let (server, ..) = preset_server(3);
    server
        .resolve_session(&ConnectionParams::from_uri_query(None))
        .expect("default");
    for query in ["preset=nope", "preset=nope&session=default"] {
        let params = ConnectionParams::from_uri_query(Some(query));
        for result in [
            server.resolve_session(&params).map(drop),
            server.resolve_session_off_runtime(&params).await.map(drop),
        ] {
            assert!(
                matches!(&result, Err(StreamingError::InvalidPreset(n)) if n == "nope"),
                "{query}: {result:?}"
            );
        }
    }
}

/// sb-05: the client is told which preset, on both transports.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_refusal_names_the_preset() {
    for enable_http in [false, true] {
        let running = start(|c| c.enable_http = enable_http);
        let path = if enable_http { "ws" } else { "" };
        let url = format!("ws://127.0.0.1:{}/{path}?preset=nope", running.port);
        let (mut socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect");
        let mut told = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(deadline, socket.next()).await {
            if !frame.is_binary() {
                continue;
            }
            let data = frame.into_data();
            let needle = b"unknown preset 'nope'";
            told |= data.windows(needle.len()).any(|w| w == needle);
        }
        assert!(told, "enable_http={enable_http}");
        let _ = socket
            .send(tokio_tungstenite::tungstenite::Message::Close(None))
            .await;
    }
}

/// Upgrade a `/ws` connection and never read from it again.
async fn stalled_viewer(running: &Running, extra: &str) -> TcpStream {
    let (head, stream) = open(running, upgrade("/ws", running.port, extra)).await;
    assert_eq!(status(&head), "101", "{head}");
    stream
}

/// Output that compression cannot shrink, so it fills the socket buffers.
fn noise(len: usize) -> String {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(b'!' + (state % 90) as u8)
        })
        .collect()
}

/// Broadcast far more than loopback socket buffers hold.
async fn flood(server: &StreamingServer) {
    let data = noise(512 * 1024);
    for _ in 0..40 {
        server.broadcast(ServerMessage::output(data.clone()));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// STREAMCONN-03
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewer_that_stops_reading_is_dropped() {
    for enable_http in [false, true] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.keepalive_interval = 1;
        });
        let _stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        flood(&running.server).await;
        settles_at(&running.server, 0, Duration::from_secs(40)).await;
        let session = running.server.default_session().expect("default session");
        assert_eq!(session.client_count(), 0, "http={enable_http}");
    }
}

/// s3-01: a socket takes more only after much of its buffer has drained, so a
/// slow viewer can leave it accepting nothing for longer than the limit while
/// it reads all along.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_viewer_that_keeps_reading_stays() {
    // A limit of 10 s.
    let running = start(|c| c.keepalive_interval = 1);
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.set_recv_buffer_size(32 * 1024).expect("buffer");
    let stream = socket
        .connect(([127, 0, 0, 1], running.port).into())
        .await
        .expect("connect");
    let url = format!("ws://127.0.0.1:{}/ws", running.port);
    let (mut ws, _) = tokio_tungstenite::client_async(url, stream)
        .await
        .expect("upgrade");
    settles_at(&running.server, 1, Duration::from_secs(5)).await;

    let server = Arc::clone(&running.server);
    let output = tokio::spawn(async move {
        let data = noise(10_000);
        loop {
            server.broadcast(ServerMessage::output(data.clone()));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    // About 50 kB/s, past three limits.
    let until = tokio::time::Instant::now() + Duration::from_secs(32);
    while tokio::time::Instant::now() < until {
        let mut read = 0;
        while read < 10_000 {
            let message = ws.next().await.expect("open").expect("no reset");
            assert!(!message.is_close(), "closed: {message:?}");
            read += message.len();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    output.abort();
    assert_eq!(running.server.default_session().unwrap().client_count(), 1);
}

/// STREAMCONN-03: shutdown must not wait for the peer to read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_a_viewer_that_stopped_reading() {
    for enable_http in [false, true] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.keepalive_interval = 0;
        });
        let _stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        flood(&running.server).await;
        running.server.shutdown("bye".to_string());
        settles_at(&running.server, 0, Duration::from_secs(8)).await;
    }
}

/// Send one frame to a fresh viewer and return the server's close code. With
/// `survives`, follow it with a ping and return `None` when that is answered.
///
/// Nothing may follow a frame that closes the connection: the server drops
/// the socket with it unread, and the reset can destroy the close frame.
async fn close_code_for(running: &Running, frame: Message, survives: bool) -> Option<u16> {
    let url = format!("ws://127.0.0.1:{}/ws", running.port);
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.expect("dial");
    ws.send(frame).await.expect("frame");
    if survives {
        // An answered `ping` client message shows the connection survived.
        let ping =
            crate::streaming::proto::encode_client_message(&ClientMessage::Ping).expect("ping");
        ws.send(Message::Binary(ping.into())).await.expect("ping");
    }
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while let Some(Ok(message)) = ws.next().await {
            match message {
                Message::Close(frame) => return frame.map(|f| u16::from(f.code)),
                Message::Binary(data) => {
                    if matches!(
                        crate::streaming::proto::decode_server_message(&data),
                        Ok(ServerMessage::Pong)
                    ) {
                        return None;
                    }
                }
                _ => {}
            }
        }
        panic!("socket ended without a close frame or a pong");
    })
    .await
    .expect("answer")
}

/// STREAMCONN-20: both transports answer a bad frame the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undecodable_frames_close_with_the_documented_code() {
    let bomb = {
        use std::io::Write;
        let mut encoder =
            flate2::write::ZlibEncoder::new(vec![1u8], flate2::Compression::default());
        encoder
            .write_all(&vec![
                0u8;
                crate::streaming::proto::MAX_DECOMPRESSED_SIZE + 1
            ])
            .expect("compress");
        encoder.finish().expect("compress")
    };
    for enable_http in [false, true] {
        let running = start(|c| c.enable_http = enable_http);
        let cases = [
            (
                Message::Binary(vec![0, 0xff, 0xff, 0xff].into()),
                Some(1007),
            ),
            (Message::Binary(bomb.clone().into()), Some(1009)),
            // ST-019 and the pardeck text frame: both are skipped.
            (Message::Binary(vec![0].into()), None),
            (Message::Text("probe".into()), None),
        ];
        for (index, (frame, expected)) in cases.into_iter().enumerate() {
            assert_eq!(
                close_code_for(&running, frame, expected.is_none()).await,
                expected,
                "http={enable_http} case {index}"
            );
        }
    }
}

/// STREAMCONN-09: password hashing does not hold the runtime's workers.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn password_hashing_does_not_stall_the_runtime() {
    // "dXNlcjpwYXNz" is user:pass; the stored password differs.
    let hash = bcrypt::hash("something else", 9).expect("hash");
    let started = std::time::Instant::now();
    bcrypt::verify("pass", &hash).expect("verify");
    let one_hash = started.elapsed();
    let limit = (one_hash * 3).max(Duration::from_millis(150));

    for enable_http in [false, true] {
        let stored = hash.clone();
        let running = start(|c| {
            c.enable_http = enable_http;
            c.http_basic_auth = Some(HttpBasicAuthConfig::with_hash("user".into(), stored));
        });
        // The server is accepting once this answers.
        open(&running, upgrade("/ws", running.port, "")).await;

        let worst = Arc::new(Mutex::new(Duration::ZERO));
        let seen = Arc::clone(&worst);
        let ticker = tokio::spawn(async move {
            let mut last = std::time::Instant::now();
            loop {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let mut worst = seen.lock();
                *worst = (*worst).max(last.elapsed());
                last = std::time::Instant::now();
            }
        });
        let port = running.port;
        let logins: Vec<_> = (0..6)
            .map(|_| {
                tokio::spawn(async move {
                    let mut stream = TcpStream::connect(("127.0.0.1", port))
                        .await
                        .expect("connect");
                    stream
                        .write_all(upgrade("/ws", port, BASIC).as_bytes())
                        .await
                        .expect("send");
                    let mut head = [0u8; 12];
                    stream.read_exact(&mut head).await.expect("response");
                    String::from_utf8_lossy(&head).into_owned()
                })
            })
            .collect();
        for login in logins {
            let head = tokio::time::timeout(Duration::from_secs(60), login)
                .await
                .expect("answered")
                .expect("login task");
            assert_eq!(head, "HTTP/1.1 401", "http={enable_http}");
        }
        ticker.abort();
        let worst = *worst.lock();
        assert!(
            worst < limit,
            "http={enable_http}: a 5 ms timer waited {worst:?}, one hash takes {one_hash:?}"
        );
    }
}

/// STREAMCONN-10: without auth, a rebound name must not read `/sessions`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_refuses_a_foreign_host_only_without_auth() {
    let request = |port: u16, host: &str, extra: &str| {
        format!("GET /sessions HTTP/1.1\r\nHost: {host}:{port}\r\n{extra}Connection: close\r\n\r\n")
    };
    let open_server = start(|_| {});
    let port = open_server.port;
    for (host, expected) in [("attacker.example", "403"), ("127.0.0.1", "200")] {
        let (head, _) = open(&open_server, request(port, host, "")).await;
        assert_eq!(status(&head), expected, "{host}: {head}");
    }
    // A proxy that forwards its public Host keeps working behind auth.
    let guarded = start(basic);
    let (head, _) = open(&guarded, request(guarded.port, "term.example", BASIC)).await;
    assert_eq!(status(&head), "200", "{head}");
}

/// STREAMCONN-18: an embedder's unusable origin must not panic responses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unusable_configured_csp_origin_is_left_out() {
    let running = start(|c| {
        c.csp_connect_origins = Some(vec![
            "https://b\u{fc}cher.example".into(),
            "https://a.example; script-src *".into(),
            "https://ok.example".into(),
        ]);
    });
    let (head, _) = open(&running, get("/", running.port, "")).await;
    assert_eq!(status(&head), "200", "{head}");
    assert!(head.contains("https://ok.example"), "{head}");
    assert!(!head.contains("script-src *"), "{head}");
}

/// STREAMCONN-03: each listener reports its socket's progress to the
/// session, so one frame that takes longer than the stall bound to read does
/// not drop the viewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_viewer_outlasting_the_bound_survives_on_a_real_socket() {
    let viewer = |enable_http: bool| async move {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.keepalive_interval = 1; // a 10 s bound
        });
        let mut stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        running
            .server
            .broadcast(ServerMessage::output(noise(8 * 1024 * 1024)));
        let started = std::time::Instant::now();
        let mut chunk = vec![0u8; 40 * 1024];
        let mut total = 0;
        while total < 6 * 1024 * 1024 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let n = stream.read(&mut chunk).await.expect("read");
            assert!(n > 0, "http={enable_http}: dropped after {total} bytes");
            total += n;
        }
        assert!(started.elapsed() > Duration::from_secs(12));
        assert_eq!(running.server.client_count(), 1, "http={enable_http}");
    };
    tokio::join!(viewer(false), viewer(true));
}

/// STREAMCONN-09: the handshake limit bounds the peer, not the password
/// check, so a slow hash or a queue for one never fails a valid login.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_password_check_outlasting_the_handshake_limit_still_logs_in() {
    let hash = bcrypt::hash("pass", 11).expect("hash");
    let server = StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
        StreamingConfig {
            http_basic_auth: Some(HttpBasicAuthConfig::with_hash("user".into(), hash)),
            ..StreamingConfig::default()
        },
    );
    let (mut peer, ours) = tokio::io::duplex(8192);
    peer.write_all(upgrade("/ws", 80, BASIC).as_bytes())
        .await
        .expect("send");
    let mut stream = super::verify::Prefixed::new(ours);
    let addr = "127.0.0.1:9".parse().expect("addr");
    let handshake = server
        .ws_handshake(&mut stream, addr, Duration::from_millis(50))
        .await;
    assert!(matches!(handshake, Ok(Ok(_))), "the valid login timed out");
}

/// STREAMCONN-09: a request the API key admits, or a foreign Origin, is
/// decided without queueing for a hash.
#[tokio::test]
async fn a_login_settled_without_the_password_is_not_hashed() {
    let hash = bcrypt::hash("pass", 4).expect("hash");
    let config = HttpBasicAuthConfig::with_hash("user".into(), hash);
    for (settled, expected) in [(true, false), (false, true)] {
        let (mut peer, ours) = tokio::io::duplex(8192);
        peer.write_all(upgrade("/ws", 80, BASIC).as_bytes())
            .await
            .expect("send");
        let verdict = super::verify::Prefixed::new(ours)
            .preverify(Some(&config), false, Duration::from_secs(5), |_| settled)
            .await;
        assert_eq!(verdict, Ok(Some(expected)), "settled={settled}");
    }
}

/// STREAMCONN-20: past the message cap, both transports say 1009. Only the
/// frame header is sent: a refusal while the body is still going out would
/// reset the connection under the close frame.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_message_closes_with_1009() {
    for enable_http in [false, true] {
        let running = start(|c| c.enable_http = enable_http);
        let mut stream = stalled_viewer(&running, "").await;
        // Final binary frame, masked, with a 64-bit length of 16 MiB + 1.
        let mut header = vec![0x82, 0xff];
        header.extend((16 * 1024 * 1024 + 1u64).to_be_bytes());
        header.extend([0u8; 4]);
        stream.write_all(&header).await.expect("send");
        // The close frame: opcode 8, then the status in its payload.
        let close = [0x88, 2 + "message too big".len() as u8, 0x03, 0xf1];
        let mut seen = Vec::new();
        let mut chunk = [0u8; 4096];
        tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while !seen.windows(close.len()).any(|w| w == close) {
                let n = stream.read(&mut chunk).await.expect("read");
                assert!(n > 0, "http={enable_http}: closed without 1009");
                seen.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .expect("close frame");
    }
}

/// R3-033: a `pane-` or `workspace-` id outside the id charset is refused,
/// not replaced by the shared session. Other invalid ids still fall back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_pane_id_is_refused() {
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    for query in [
        "session=pane-+77",
        "session=pane-%2B77",
        "session=pane-%2077",
        "session=workspace-a/b",
        "session=a/b",
        "session=..",
    ] {
        let params = ConnectionParams::from_uri_query(Some(query));
        let refused = server
            .resolve_session_off_runtime(&params)
            .await
            .map(|s| s.id.clone())
            .expect_err(query);
        assert_eq!(
            super::ws_session::refusal_reason(&refused),
            "invalid session id",
            "{query}"
        );
    }
    let params = ConnectionParams::from_uri_query(Some("readonly=1"));
    assert_eq!(params.session_id, "default");
}

/// R3-IMP-10: a shutdown closes viewers and `/stats` viewers with 1001.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_closes_with_going_away() {
    for (enable_http, path) in [(false, ""), (true, "ws"), (true, "stats")] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.enable_system_stats = true;
        });
        let url = format!("ws://127.0.0.1:{}/{path}", running.port);
        let (mut socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect");
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        // The first frame shows the session loop is up.
        socket.next().await.expect("open").expect("frame");
        running.server.shutdown("done".to_string());
        let code = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            loop {
                match socket.next().await {
                    Some(Ok(Message::Close(frame))) => break frame.map(|f| u16::from(f.code)),
                    Some(Ok(_)) => {}
                    other => panic!("{path}: no close frame: {other:?}"),
                }
            }
        })
        .await
        .expect("close");
        assert_eq!(code, Some(1001), "http={enable_http} path={path:?}");
    }
}

/// A throwaway certificate for 127.0.0.1 and a client that trusts it.
#[cfg(unix)]
fn tls_pair() -> (crate::streaming::TlsConfig, tokio_rustls::TlsConnector) {
    use std::os::unix::fs::PermissionsExt;
    use tokio_rustls::rustls;

    let dir = tempfile::tempdir().expect("cert dir");
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    let made = std::process::Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args(["-subj", "/CN=localhost"])
        .args(["-addext", "subjectAltName=IP:127.0.0.1"])
        .args(["-addext", "basicConstraints=critical,CA:FALSE", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl");
    assert!(made.status.success(), "openssl failed");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let config = crate::streaming::TlsConfig::from_files(&cert, &key).expect("tls");
    let mut roots = rustls::RootCertStore::empty();
    for cert in &config.certs {
        roots.add(cert.clone()).expect("root");
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    (config, tokio_rustls::TlsConnector::from(Arc::new(client)))
}

#[cfg(unix)]
async fn tls_dial(
    connector: &tokio_rustls::TlsConnector,
    port: u16,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let name =
        tokio_rustls::rustls::pki_types::ServerName::try_from("127.0.0.1").expect("server name");
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        connector.connect(name, tcp),
    )
    .await
    .expect("handshake in time")
    .expect("handshake")
}

/// R3-019: a full WSS listener says so inside TLS.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_wss_listener_answers_503_inside_tls() {
    let (config, connector) = tls_pair();
    let running = start(|c| {
        c.enable_http = false;
        c.max_clients = 1;
        c.tls = Some(config);
    });
    assert!(running.server.try_add_client());
    let mut stream = tls_dial(&connector, running.port).await;
    stream
        .write_all(upgrade("/", running.port, "").as_bytes())
        .await
        .expect("send");
    let mut reply = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        stream.read_to_string(&mut reply),
    )
    .await
    .expect("closed in time")
    .expect("a clean TLS close");
    assert!(reply.starts_with("HTTP/1.1 503 "), "{reply:?}");
    running.server.remove_client();
}

/// Whether the server closes `stream` within 12 s of the last byte sent.
async fn closes<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> bool {
    let mut sink = Vec::new();
    // timing: hang guard.
    tokio::time::timeout(Duration::from_secs(90), stream.read_to_end(&mut sink))
        .await
        .is_ok()
}

/// What a silent client may have sent: an unfinished head, or one whole
/// request on a connection it then keeps open.
fn stalled_heads(port: u16) -> [String; 5] {
    [
        String::new(),
        "G".to_string(),
        "P".to_string(),
        format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"),
        format!("GET /a.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    ]
}

/// R3-053: an unfinished request head is closed, an open viewer is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_request_head_is_closed() {
    let running = start(|_| {});
    let port = running.port;
    let url = format!("ws://127.0.0.1:{port}/ws");
    let (mut viewer, _) = tokio_tungstenite::connect_async(url).await.expect("viewer");
    let mut waits = Vec::new();
    for head in stalled_heads(port) {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("connect");
        stream.write_all(head.as_bytes()).await.expect("send");
        waits.push(tokio::spawn(async move {
            assert!(
                closes(&mut stream).await,
                "plain: still open after {head:?}"
            );
        }));
    }
    // The viewer answers pings while the others wait.
    let (all_closed, mut done) = tokio::sync::oneshot::channel::<()>();
    let viewing = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                frame = viewer.next() => {
                    let frame = frame.expect("open").expect("no error");
                    assert!(!frame.is_close(), "viewer closed: {frame:?}");
                }
                _ = &mut done => break,
            }
        }
    });
    for wait in waits {
        wait.await.expect("closed");
    }
    let _ = all_closed.send(());
    viewing.await.expect("viewer");
}

/// R3-053, on the TLS listener.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfinished_request_head_is_closed_inside_tls() {
    let (config, connector) = tls_pair();
    let running = start(|c| c.tls = Some(config));
    let mut waits = Vec::new();
    for head in stalled_heads(running.port) {
        let mut stream = tls_dial(&connector, running.port).await;
        stream.write_all(head.as_bytes()).await.expect("send");
        stream.flush().await.expect("flush");
        waits.push(tokio::spawn(async move {
            assert!(closes(&mut stream).await, "tls: still open after {head:?}");
        }));
    }
    for wait in waits {
        wait.await.expect("closed");
    }
}

/// Status of `GET /sessions` (HTTP) or of an upgrade (WebSocket only) that
/// sends `header`.
async fn auth_status(enable_http: bool, key: &str, header: &str) -> String {
    let running = start(|c| {
        c.enable_http = enable_http;
        c.api_key = Some(key.to_string());
        basic(c);
    });
    let port = running.port;
    let request = if enable_http {
        get("/sessions", port, header)
    } else {
        upgrade("/", port, header)
    };
    let (head, _) = open(&running, request).await;
    status(&head).to_string()
}

/// R3-074: RFC 9110 §11.1 matches the scheme name without case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_authorization_scheme_has_no_case() {
    for (enable_http, admitted) in [(true, "200"), (false, "101")] {
        for header in [
            "Authorization: bearer made-up-key\r\n",
            "Authorization: BEARER made-up-key\r\n",
            "Authorization: basic dXNlcjpwYXNz\r\n",
        ] {
            let got = auth_status(enable_http, "made-up-key", header).await;
            assert_eq!(got, admitted, "http={enable_http} {header:?}");
        }
        let got = auth_status(
            enable_http,
            "made-up-key",
            "Authorization: bearer wrong\r\n",
        )
        .await;
        assert_eq!(got, "401", "http={enable_http}");
    }
}

/// R3-095: a key outside ASCII is compared byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_ascii_key_works_in_both_headers() {
    let key = "made-up-cl\u{e9}";
    for (enable_http, admitted) in [(true, "200"), (false, "101")] {
        for header in [
            format!("Authorization: Bearer {key}\r\n"),
            format!("X-API-Key: {key}\r\n"),
        ] {
            let got = auth_status(enable_http, key, &header).await;
            assert_eq!(got, admitted, "http={enable_http} {header:?}");
        }
        let got = auth_status(enable_http, key, "X-API-Key: made-up-cle\r\n").await;
        assert_eq!(got, "401", "http={enable_http}");
    }
}

/// R3-062: `*` names no origin and must not end the HTTP server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wildcard_origin_does_not_panic_the_http_server() {
    let server = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
        StreamingConfig {
            allowed_origins: Some(vec!["*".to_string()]),
            ..StreamingConfig::default()
        },
    ));
    let _app = server.build_http_app();
    assert!(!http::check_ws_origin(
        Some("https://app.example.com"),
        server.config.allowed_origins.as_deref()
    ));
}
/// R3-IMP-04: an entry written another way admits the origin it names.
#[test]
fn an_allowed_origin_is_normalised() {
    let admits =
        |entry: &str, origin: &str| http::check_ws_origin(Some(origin), Some(&[entry.to_string()]));
    for entry in [
        "https://app.example.com/",
        "HTTPS://App.Example.com",
        "https://app.example.com:443",
        " https://app.example.com ",
    ] {
        assert!(admits(entry, "https://app.example.com"), "{entry:?}");
        for other in [
            "http://app.example.com",
            "https://app.example.com:8443",
            "https://example.com",
        ] {
            assert!(!admits(entry, other), "{entry:?} admits {other}");
        }
    }
    assert!(admits("http://[::1]:80", "http://[::1]"));
    // What matched exactly before still does.
    for entry in ["null", "tauri://localhost", "https://a.example:443"] {
        assert!(admits(entry, entry), "{entry:?}");
    }
    for entry in ["", "app.example.com", "https://app.example.com/path"] {
        assert!(!admits(entry, "https://app.example.com"), "{entry:?}");
        assert!(!admits(entry, "http://localhost:3000"), "{entry:?}");
    }
}

/// R3-059: a host the operator listed as an origin may load the page; no
/// other foreign Host may.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_listed_origin_host_loads_the_page() {
    let running = start(|c| {
        c.allowed_origins = Some(vec![
            "HTTPS://Term.Example:8443/".to_string(),
            "not an origin".to_string(),
        ]);
    });
    for (host, expected) in [
        ("term.example:8443", "200"),
        ("term.example", "200"),
        ("127.0.0.1", "200"),
        ("attacker.example", "403"),
        ("term.example.attacker.example", "403"),
        ("[::1", "403"),
        ("", "403"),
    ] {
        let request = format!("GET /a.js HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        let (head, _) = open(&running, request).await;
        assert_eq!(status(&head), expected, "{host:?}: {head}");
    }
}

/// R3-059: the login of a page behind a TLS proxy that keeps `Host`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxied_page_login_opens_the_websocket() {
    let running = start(|c| {
        basic(c);
        c.allowed_origins = Some(vec!["https://term.example:8443".to_string()]);
    });
    let host = "Host: term.example:8443\r\n";
    let page = format!("GET / HTTP/1.1\r\n{host}{BASIC}Connection: close\r\n\r\n");
    let (head, _) = open(&running, page).await;
    assert_eq!(status(&head), "200", "{head}");
    let cookie = head
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .and_then(|value| value.split(';').next())
        .expect("a cookie");
    let ws = upgrade("/ws", running.port, "").replace(
        &format!("Host: 127.0.0.1:{}\r\n", running.port),
        &format!("{host}Origin: https://term.example:8443\r\nCookie: {cookie}\r\n"),
    );
    let (head, _) = open(&running, ws).await;
    assert_eq!(status(&head), "101", "{head}");
}

/// R3-073: HTTP/2 names the host in `:authority`, which the guard must read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http2_requests_are_held_to_the_host_guard() {
    use tower::ServiceExt;
    let running = start(|_| {});
    let app = running.server.build_http_app();
    for path in ["/sessions", "/a.js"] {
        for (host, expected) in [
            ("attacker.example", 403),
            ("127.0.0.1", 200),
            ("localhost", 200),
        ] {
            let request = axum::http::Request::builder()
                .version(axum::http::Version::HTTP_2)
                .uri(format!("http://{host}:{}{path}", running.port))
                .body(axum::body::Body::empty())
                .expect("request");
            let response = app.clone().oneshot(request).await.expect("infallible");
            assert_eq!(response.status().as_u16(), expected, "{host} {path}");
        }
        // A Host that is there but unreadable is not a missing one.
        let request = axum::http::Request::builder()
            .uri(path)
            .header(
                "host",
                axum::http::HeaderValue::from_bytes(b"\xe9.example").expect("header"),
            )
            .body(axum::body::Body::empty())
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("infallible");
        assert_eq!(response.status().as_u16(), 403, "non-ASCII {path}");
    }
}

/// One HTTP/2 frame on the wire.
fn h2_frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    out.extend_from_slice(&[kind, flags]);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// The opening of an HTTP/2 connection that asks for `path`, offering
/// `window` bytes on each stream, and then never acks anything.
fn h2_request(port: u16, path: &str, window: u32) -> Vec<u8> {
    let authority = format!("127.0.0.1:{port}");
    // GET, http, then :path and :authority as literals.
    let mut block = vec![0x82, 0x86, 0x04, path.len() as u8];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, authority.len() as u8]);
    block.extend_from_slice(authority.as_bytes());
    let mut settings = vec![0, 4];
    settings.extend_from_slice(&window.to_be_bytes());
    let mut request = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    request.extend_from_slice(&h2_frame(4, 0, 0, &settings));
    request.extend_from_slice(&h2_frame(1, 0x5, 1, &block));
    request
}

async fn h2_open(port: u16, request: Vec<u8>) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    stream.write_all(&request).await.expect("send");
    stream
}

async fn h2_get(port: u16, path: &str) -> TcpStream {
    h2_open(port, h2_request(port, path, 65_535)).await
}

/// The DATA bytes of stream 1 up to its end, or `None` at end of file.
async fn h2_body<S: tokio::io::AsyncRead + Unpin>(
    stream: &mut S,
    got: &mut usize,
) -> Option<usize> {
    loop {
        let mut head = [0u8; 9];
        stream.read_exact(&mut head).await.ok()?;
        let length = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
        let mut payload = vec![0; length];
        stream.read_exact(&mut payload).await.ok()?;
        if head[3] == 0 {
            *got += length;
        }
        if head[3] <= 1 && head[4] & 1 != 0 {
            return Some(*got);
        }
    }
}

/// HEAD is answered as GET is, without content, which HTTP/2 forbids.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_request_over_http2_gets_no_content() {
    use futures_util::StreamExt;
    use tower::ServiceExt;
    let running = start(|_| {});
    let app = running.server.build_http_app();
    for (host, path, expected) in [
        ("127.0.0.1", "/a.js", 200),
        ("127.0.0.1", "/", 200),
        ("127.0.0.1", "/none", 404),
        ("attacker.example", "/a.js", 403),
    ] {
        let request = axum::http::Request::builder()
            .method("HEAD")
            .version(axum::http::Version::HTTP_2)
            .uri(format!("http://{host}:{}{path}", running.port))
            .body(axum::body::Body::empty())
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("infallible");
        assert_eq!(response.status().as_u16(), expected, "{host} {path}");
        let mut body = response.into_body().into_data_stream();
        assert!(body.next().await.is_none(), "content for {host} {path}");
    }

    // The same on the wire.
    for path in ["/a.js", "/none"] {
        let authority = format!("127.0.0.1:{}", running.port);
        // HEAD as a literal value of `:method`, then http, path, authority.
        let mut block = vec![0x02, 4];
        block.extend_from_slice(b"HEAD");
        block.extend_from_slice(&[0x86, 0x04, path.len() as u8]);
        block.extend_from_slice(path.as_bytes());
        block.extend_from_slice(&[0x01, authority.len() as u8]);
        block.extend_from_slice(authority.as_bytes());
        let mut request = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        request.extend_from_slice(&h2_frame(4, 0, 0, &[]));
        request.extend_from_slice(&h2_frame(1, 0x5, 1, &block));
        let mut stream = h2_open(running.port, request).await;
        let got = tokio::time::timeout(Duration::from_secs(90), h2_body(&mut stream, &mut 0))
            .await
            .expect("the response ends");
        assert_eq!(got, Some(0), "DATA for HEAD {path}");
    }
}

/// RFC 9110 8.6: a `Content-Length` in an answer to HEAD is the one of GET.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_answer_names_the_length_of_the_get_answer() {
    use tower::ServiceExt;
    let running = start(|_| {});
    let app = running.server.build_http_app();
    for version in [axum::http::Version::HTTP_11, axum::http::Version::HTTP_2] {
        for path in ["/sessions", "/a.js", "/", "/none"] {
            let ask = |method: &str| {
                let request = axum::http::Request::builder()
                    .method(method)
                    .version(version)
                    .uri(format!("http://127.0.0.1:{}{path}", running.port))
                    .header("host", format!("127.0.0.1:{}", running.port))
                    .body(axum::body::Body::empty())
                    .expect("request");
                let app = app.clone();
                async move {
                    let response = app.oneshot(request).await.expect("infallible");
                    let named = response.headers().get("content-length").map(|value| {
                        let text = value.to_str().expect("text");
                        text.parse::<usize>().expect("a length")
                    });
                    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                        .await
                        .expect("body");
                    (named, body.len())
                }
            };
            let (_, sent) = ask("GET").await;
            let (named, content) = ask("HEAD").await;
            assert_eq!(content, 0, "{version:?} {path}");
            if let Some(named) = named {
                assert_eq!(named, sent, "{version:?} {path}");
            }
            if path == "/sessions" {
                assert!(named.is_some_and(|n| n > 0), "{version:?}: {named:?}");
            }
        }
    }
}

/// An HTTP/2 connection with nothing in flight is closed; a WebSocket that is
/// as quiet is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_http2_connection_is_closed() {
    let running = start(|_| {});
    let (head, mut viewer) = open(&running, upgrade("/ws", running.port, "")).await;
    assert_eq!(status(&head), "101", "{head}");

    let mut idle = h2_get(running.port, "/a.js").await;
    let started = std::time::Instant::now();
    let mut buf = [0u8; 4096];
    let closed = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while idle.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    })
    .await;
    assert!(closed.is_ok(), "still open after {:?}", started.elapsed());
    assert!(started.elapsed() >= Duration::from_secs(9), "closed early");

    // Drain what the viewer was sent: it must not end in end of file.
    let read = tokio::time::timeout(Duration::from_secs(1), async {
        while viewer.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    })
    .await;
    assert!(read.is_err(), "the WebSocket was closed");
    settles_at(&running.server, 1, Duration::from_secs(1)).await;
}

/// A response the client takes longer than the idle limit to read is not cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_http2_download_outlasts_the_idle_limit() {
    const SIZE: usize = 300 * 1024;
    let running = start(|_| {});
    std::fs::write(running._root.path().join("big.js"), vec![b'1'; SIZE]).expect("file");
    let mut client = h2_get(running.port, "/big.js").await;
    // The initial window holds 65535 bytes; the rest waits for an update.
    // Past the idle limit and the grace of the close that would follow it.
    tokio::time::sleep(Duration::from_secs(18)).await;
    let update = (SIZE as u32).to_be_bytes();
    let mut more = h2_frame(8, 0, 0, &update);
    more.extend_from_slice(&h2_frame(8, 0, 1, &update));
    client.write_all(&more).await.expect("window");
    let mut got = 0;
    let done = tokio::time::timeout(Duration::from_secs(30), h2_body(&mut client, &mut got)).await;
    assert_eq!(done.ok().flatten(), Some(SIZE), "received {got}");
}

/// A response the client gives no window ends with the connection after the
/// send-stall limit, however often the client pings.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_http2_response_is_closed_despite_pings() {
    // A keepalive of 8 s gives a 16 s stall limit, past the 10 s idle one.
    let running = start(|c| c.keepalive_interval = 8);
    std::fs::write(running._root.path().join("big.js"), vec![b'1'; 300 * 1024]).expect("file");
    // One response the window never opens for, and one it stops part way.
    let stream = h2_open(running.port, h2_request(running.port, "/a.js", 0)).await;
    let mut part = h2_get(running.port, "/big.js").await;
    let (mut read, mut write) = stream.into_split();
    let started = std::time::Instant::now();
    let pings = tokio::spawn(async move {
        while write.write_all(&h2_frame(6, 0, 0, &[1; 8])).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let mut buf = [0u8; 4096];
    let closed = tokio::time::timeout(Duration::from_secs(30), async {
        while read.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    })
    .await;
    pings.abort();
    assert!(closed.is_ok(), "still open after {:?}", started.elapsed());
    assert!(started.elapsed() >= Duration::from_secs(15), "closed early");
    let closed = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while part.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    })
    .await;
    assert!(closed.is_ok(), "the part-read response stayed open");
}

/// A download that moves slowly, for longer than the stall limit, is not cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slowly_moving_http2_download_survives_the_stall_limit() {
    const SIZE: usize = 96 * 1024;
    const STEP: u32 = 8 * 1024;
    let running = start(|c| c.keepalive_interval = 8);
    std::fs::write(running._root.path().join("big.js"), vec![b'1'; SIZE]).expect("file");
    let stream = h2_open(running.port, h2_request(running.port, "/big.js", 0)).await;
    let (mut read, mut write) = stream.into_split();
    let updates = tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let mut more = h2_frame(8, 0, 0, &STEP.to_be_bytes());
            more.extend_from_slice(&h2_frame(8, 0, 1, &STEP.to_be_bytes()));
            if write.write_all(&more).await.is_err() {
                return;
            }
        }
    });
    let mut got = 0;
    let done = tokio::time::timeout(Duration::from_secs(40), h2_body(&mut read, &mut got)).await;
    updates.abort();
    assert_eq!(done.ok().flatten(), Some(SIZE), "received {got}");
}

/// The idle limit holds over TLS too.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_http2_connection_over_tls_is_closed() {
    let (tls, connector) = tls_pair();
    let running = start(|c| c.tls = Some(tls));
    let mut client = tls_dial(&connector, running.port).await;
    client
        .write_all(&h2_request(running.port, "/a.js", 65_535))
        .await
        .expect("send");
    let started = std::time::Instant::now();
    let mut buf = [0u8; 4096];
    let closed = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while client.read(&mut buf).await.is_ok_and(|n| n > 0) {}
    })
    .await;
    assert!(closed.is_ok(), "still open after {:?}", started.elapsed());
    assert!(started.elapsed() >= Duration::from_secs(9), "closed early");
}

/// The end of a response that is waiting for window is not an idle
/// connection, though the handler and its body are done with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_http2_client_gets_the_tail_of_a_response() {
    const SIZE: usize = 8 * 1024;
    let running = start(|_| {});
    std::fs::write(running._root.path().join("tail.js"), vec![b'1'; SIZE]).expect("file");
    let mut client = h2_open(running.port, h2_request(running.port, "/tail.js", 1)).await;
    tokio::time::sleep(Duration::from_secs(18)).await;
    let update = (SIZE as u32).to_be_bytes();
    let mut more = h2_frame(8, 0, 0, &update);
    more.extend_from_slice(&h2_frame(8, 0, 1, &update));
    client.write_all(&more).await.expect("window");
    let mut got = 0;
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        h2_body(&mut client, &mut got),
    )
    .await;
    assert_eq!(done.ok().flatten(), Some(SIZE), "received {got}");
}

/// An HTTP/2 client with a window for everything and a small socket buffer,
/// so that what it does not read waits in the server.
async fn h2_wide_window(port: u16, path: &str) -> TcpStream {
    let mut request = h2_request(port, path, 1 << 30);
    request.extend_from_slice(&h2_frame(8, 0, 0, &(1u32 << 30).to_be_bytes()));
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    socket.set_recv_buffer_size(32 * 1024).expect("buffer");
    let mut stream = socket
        .connect(([127, 0, 0, 1], port).into())
        .await
        .expect("connect");
    stream.write_all(&request).await.expect("send");
    stream
}

/// HTTP/2 holds the end of a response after its body is dropped. A client
/// that pauses longer than the idle limit still gets it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_http2_reader_gets_the_end_of_a_response() {
    let mut set = tokio::task::JoinSet::new();
    // Sizes about what HTTP/2 and the socket hold between them.
    for size in [HELD_END * 3 / 4, HELD_END, HELD_END * 5 / 4] {
        set.spawn(async move {
            let running = start_for_held_end(|_| {});
            std::fs::write(running._root.path().join("big.js"), vec![b'1'; size]).expect("file");
            let mut client = h2_wide_window(running.port, "/big.js").await;
            tokio::time::sleep(Duration::from_secs(18)).await;
            let mut got = 0;
            let done =
                tokio::time::timeout(Duration::from_secs(30), h2_body(&mut client, &mut got)).await;
            assert_eq!(done.ok().flatten(), Some(size), "received {got} of {size}");
        });
    }
    while let Some(joined) = set.join_next().await {
        joined.expect("download");
    }
}

/// The same held end does not keep a connection whose client never reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_http2_reader_that_never_returns_is_closed() {
    let running = start_for_held_end(|c| c.keepalive_interval = 8);
    std::fs::write(running._root.path().join("big.js"), vec![b'1'; HELD_END]).expect("file");
    let mut client = h2_wide_window(running.port, "/big.js").await;
    tokio::time::sleep(Duration::from_secs(36)).await;
    let mut got = 0;
    let done = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        h2_body(&mut client, &mut got),
    )
    .await;
    assert!(matches!(done, Ok(None)), "{done:?} after {got}");
}

/// An HTTP/1.1 download of `SIZE` bytes, more than the socket buffers hold.
/// A keepalive of 1 s gives the shortest send-stall limit, 10 s.
async fn h1_download() -> (Running, TcpStream) {
    let running = start(|c| c.keepalive_interval = 1);
    std::fs::write(running._root.path().join("big.js"), vec![b'1'; H1_SIZE]).expect("file");
    let mut stream = TcpStream::connect(("127.0.0.1", running.port))
        .await
        .expect("connect");
    let request = get("/big.js", running.port, "");
    stream.write_all(request.as_bytes()).await.expect("send");
    (running, stream)
}

const H1_SIZE: usize = 16 * 1024 * 1024;

/// The bytes received up to end of file, pausing for `pause` after every
/// `step` of them.
async fn read_in_steps(stream: &mut TcpStream, step: usize, pause: Duration) -> usize {
    let mut buf = vec![0u8; 64 * 1024];
    let (mut got, mut next) = (0, step);
    while let Ok(Ok(n @ 1..)) =
        tokio::time::timeout(std::time::Duration::from_secs(90), stream.read(&mut buf)).await
    {
        got += n;
        if got >= next {
            next += step;
            tokio::time::sleep(pause).await;
        }
    }
    got
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_http1_download_is_closed() {
    let (_running, mut client) = h1_download().await;
    // A socket can take a little more some seconds into a stall, which starts
    // the limit again.
    tokio::time::sleep(Duration::from_secs(25)).await;
    let got = read_in_steps(&mut client, usize::MAX, Duration::ZERO).await;
    assert!(got < H1_SIZE, "all {got} bytes were still sent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_http1_download_is_complete() {
    let (_running, mut client) = h1_download().await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    let got = read_in_steps(&mut client, usize::MAX, Duration::ZERO).await;
    assert!(got > H1_SIZE, "cut at {got}");
}

/// Slow for longer than the limit, but never still for as long.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_http1_download_is_complete() {
    let (_running, mut client) = h1_download().await;
    let started = std::time::Instant::now();
    let got = read_in_steps(&mut client, 1024 * 1024, Duration::from_secs(1)).await;
    assert!(started.elapsed() > Duration::from_secs(12), "not slow");
    assert!(got > H1_SIZE, "cut at {got}");
}

/// Read `stream` at about 100 KB/s until `until`, answering every ping.
async fn read_slowly_and_pong(stream: &mut TcpStream, until: Duration) -> usize {
    let started = std::time::Instant::now();
    let (mut pending, mut chunk, mut total) = (Vec::new(), vec![0u8; 10 * 1024], 0);
    while started.elapsed() < until {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let read = tokio::time::timeout(Duration::from_millis(100), stream.read(&mut chunk));
        let Ok(read) = read.await else { continue };
        let n = read.expect("read");
        assert!(
            n > 0,
            "closed after {total} bytes and {:?}",
            started.elapsed()
        );
        total += n;
        pending.extend_from_slice(&chunk[..n]);
        // Server frames are unmasked: opcode, length, payload.
        while pending.len() >= 2 {
            let (header, len) = match pending[1] {
                126 if pending.len() >= 4 => {
                    (4, u16::from_be_bytes([pending[2], pending[3]]) as usize)
                }
                127 if pending.len() >= 10 => {
                    let len = pending[2..10].try_into().expect("8 bytes");
                    (10, u64::from_be_bytes(len) as usize)
                }
                len @ 0..=125 => (2, usize::from(len)),
                _ => break,
            };
            if pending.len() < header + len {
                break;
            }
            if pending[0] & 0x0f == 9 {
                // A masked pong; an all-zero mask leaves the payload as it is.
                let mut pong = vec![0x8a, 0x80 | len as u8, 0, 0, 0, 0];
                pong.extend_from_slice(&pending[header..header + len]);
                stream.write_all(&pong).await.expect("pong");
            }
            pending.drain(..header + len);
        }
    }
    total
}

/// A viewer still reading what the kernel holds for it has its ping behind
/// all of that, and is not dropped at the plain keepalive deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_viewer_behind_a_large_backlog_is_kept() {
    for enable_http in [false, true] {
        // The whole frame goes into the kernel at once. Linux grows its
        // buffer that far by itself and caps an explicit one much lower.
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        if !cfg!(target_os = "linux") {
            socket
                .set_send_buffer_size(4 * 1024 * 1024)
                .expect("buffer");
        }
        socket
            .bind(([127, 0, 0, 1], 0).into())
            .expect("bind to loopback");
        let listener = socket.listen(16).expect("listen").into_std();
        let running = start_on(listener.expect("listener"), |c| {
            c.enable_http = enable_http;
            c.keepalive_interval = 1; // a 10 s deadline
        });
        let mut stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        running
            .server
            .broadcast(ServerMessage::output(noise(2 * 1024 * 1024)));
        let total = read_slowly_and_pong(&mut stream, Duration::from_secs(22)).await;
        assert!(total > 1024 * 1024, "http={enable_http}: read {total}");
        assert_eq!(running.server.client_count(), 1, "http={enable_http}");
    }
}

/// The server's close code, read to a clean end of stream. A socket dropped
/// with input unread ends in a reset instead, and a Windows client then
/// loses the Close frame.
async fn close_code_then_end(stream: &mut TcpStream) -> u16 {
    let mut all = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        stream.read_to_end(&mut all),
    )
    .await
    .expect("the end of the stream")
    .expect("a clean end of stream");
    let mut at = 0;
    loop {
        let (header, len) = match all[at + 1] {
            126 => (4, u16::from_be_bytes([all[at + 2], all[at + 3]]) as usize),
            127 => {
                let len = all[at + 2..at + 10].try_into().expect("8 bytes");
                (10, u64::from_be_bytes(len) as usize)
            }
            len => (2, usize::from(len)),
        };
        if all[at] & 0x0f == 8 {
            return u16::from_be_bytes([all[at + header], all[at + header + 1]]);
        }
        at += header + len;
    }
}

/// `first` and then far more pongs than the server reads at once, so that
/// input is unread when the server closes.
fn followed_by_input(first: &[u8]) -> Vec<u8> {
    let mut bytes = first.to_vec();
    for _ in 0..40_000 {
        bytes.extend_from_slice(&[0x8a, 0x80, 0, 0, 0, 0]);
    }
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_input_does_not_cost_the_client_the_close_code() {
    for (enable_http, path) in [(false, "/ws"), (true, "/ws")] {
        // An unmasked frame: a protocol violation.
        let running = start(|c| c.enable_http = enable_http);
        let mut stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        let input = followed_by_input(&[0x82, 0x01, 0x00]);
        stream.write_all(&input).await.expect("send");
        let code = close_code_then_end(&mut stream).await;
        assert_eq!(code, 1002, "http={enable_http} {path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_input_does_not_cost_the_client_the_shutdown_code() {
    for (enable_http, path) in [(false, "/ws"), (true, "/ws"), (true, "/stats")] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.enable_system_stats = true;
        });
        let (head, mut stream) = open(&running, upgrade(path, running.port, "")).await;
        assert_eq!(status(&head), "101", "{head}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        running.server.shutdown("bye".to_string());
        stream
            .write_all(&followed_by_input(&[]))
            .await
            .expect("send");
        let code = close_code_then_end(&mut stream).await;
        assert_eq!(code, 1001, "http={enable_http} {path}");
    }
}

/// Over the client cap, both listeners answer 503 instead of upgrading. The
/// request goes alone: input behind it may meet a server that has already
/// closed, which fails the send and can lose the reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_over_the_cap_is_refused_before_the_upgrade() {
    for enable_http in [false, true] {
        let running = start(|c| {
            c.enable_http = enable_http;
            c.max_clients = 1;
        });
        let _first = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        let (head, _stream) = open(&running, upgrade("/ws", running.port, "")).await;
        assert_eq!(status(&head), "503", "http={enable_http}: {head}");
    }
}

/// A full session refuses after the upgrade, with input unread. HTTP listener
/// only: the websocket-only one fails a handshake with bytes behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_input_does_not_cost_a_refused_client_the_close_code() {
    let running = start(|c| {
        c.enable_http = true;
        c.max_clients_per_session = 1;
    });
    let mut first = stalled_viewer(&running, "").await;
    // The server sends nothing before the viewer holds its session seat.
    first.read_u8().await.expect("first frame");
    let request = followed_by_input(upgrade("/ws", running.port, "").as_bytes());
    let mut stream = TcpStream::connect(("127.0.0.1", running.port))
        .await
        .expect("connect");
    stream.write_all(&request).await.expect("send");
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.expect("head"));
    }
    let head = String::from_utf8_lossy(&head);
    assert_eq!(status(&head), "101", "{head}");
    assert_eq!(close_code_then_end(&mut stream).await, 1013);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_keeps_sending_after_the_close_loses_the_connection() {
    for enable_http in [false, true] {
        let running = start(|c| c.enable_http = enable_http);
        let mut stream = stalled_viewer(&running, "").await;
        settles_at(&running.server, 1, Duration::from_secs(5)).await;
        // An unmasked frame: a protocol violation.
        stream.write_all(&[0x82, 0x01, 0x00]).await.expect("send");
        let code = close_code_then_end(&mut stream).await;
        assert_eq!(code, 1002, "http={enable_http}");
        // Never close this side. A send fails once the server drops it.
        let lost = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while stream
                .write_all(&followed_by_input(&[])[..600])
                .await
                .is_ok()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(lost.is_ok(), "http={enable_http}: still open");
        settles_at(&running.server, 0, Duration::from_secs(5)).await;
    }
}
