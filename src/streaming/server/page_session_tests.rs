use super::*;
use crate::streaming::server::{StreamingConfig, StreamingServer};
use crate::streaming::HttpBasicAuthConfig;
#[cfg(unix)]
use crate::streaming::TlsConfig;
use crate::terminal::Terminal;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const BASIC: &str = "Authorization: Basic dXNlcjpwYXNz\r\n"; // user:pass
const WRONG: &str = "Authorization: Basic dXNlcjpub3Bl\r\n"; // user:nope

struct Running {
    server: Arc<StreamingServer>,
    port: u16,
    _root: tempfile::TempDir,
}

fn start(change: impl FnOnce(&mut StreamingConfig)) -> Running {
    let root = tempfile::tempdir().expect("web root");
    std::fs::write(root.path().join("index.html"), "<html></html>").expect("page");
    std::fs::write(root.path().join("a.js"), "1").expect("asset");
    let mut config = StreamingConfig {
        enable_http: true,
        web_root: root.path().to_string_lossy().into_owned(),
        http_basic_auth: Some(HttpBasicAuthConfig::with_password(
            "user".into(),
            "pass".into(),
        )),
        ..StreamingConfig::default()
    };
    change(&mut config);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        format!("127.0.0.1:{port}"),
        config,
    ));
    let tls = server.config.tls.is_some();
    let serving = server.clone();
    tokio::spawn(async move {
        if tls {
            serving.start_with_https(Some(listener)).await
        } else {
            serving.start_with_http(Some(listener)).await
        }
    });
    Running {
        server,
        port,
        _root: root,
    }
}

/// Send one request and return the response head.
async fn exchange(mut stream: impl AsyncRead + AsyncWrite + Unpin, request: String) -> String {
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
    String::from_utf8_lossy(&head).into_owned()
}

fn get(path: &str, port: u16, extra: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: close\r\n\r\n")
}

fn upgrade(path: &str, port: u16, extra: &str) -> String {
    format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Connection: Upgrade\r\n\
         Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    )
}

async fn plain(running: &Running, request: String) -> String {
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", running.port))
        .await
        .expect("connect");
    exchange(stream, request).await
}

/// Each refusal lengthens the next one's delay (SEC-004).
fn reset_throttle(running: &Running) {
    let ip = std::net::IpAddr::from([127, 0, 0, 1]);
    running.server.auth_throttle.lock().record_success(Some(ip));
}

fn status(head: &str) -> &str {
    head.split(' ').nth(1).unwrap_or("")
}

fn set_cookie(head: &str) -> Option<&str> {
    head.lines().find_map(|line| {
        line.split_once(": ")
            .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, value)| value)
    })
}

/// The `name=value` a page load with Basic Auth hands out.
async fn log_in(running: &Running) -> String {
    let head = plain(running, get("/", running.port, BASIC)).await;
    let cookie = set_cookie(&head).expect("a cookie");
    cookie.split(';').next().expect("pair").to_string()
}

fn with_cookie(port: u16, scheme: &str, cookie: &str) -> String {
    format!("Origin: {scheme}://127.0.0.1:{port}\r\nCookie: other=1; {cookie}\r\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_cookie_opens_the_websocket_without_authorization() {
    let running = start(|_| {});
    let cookie = log_in(&running).await;
    let headers = with_cookie(running.port, "http", &cookie);
    let head = plain(&running, upgrade("/ws", running.port, &headers)).await;
    assert_eq!(status(&head), "101", "{head}");
}

/// HEAD needs the same login as GET and gets no session cookie.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_of_a_page_needs_the_login_and_sets_no_cookie() {
    let running = start(|_| {});
    let head_of = |extra| get("/", running.port, extra).replacen("GET", "HEAD", 1);
    let refused = plain(&running, head_of("")).await;
    assert_eq!(status(&refused), "401", "{refused}");
    reset_throttle(&running);
    let head = plain(&running, head_of(BASIC)).await;
    assert_eq!(status(&head), "200", "{head}");
    assert!(set_cookie(&head).is_none(), "{head}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cookie_carries_its_attributes() {
    let running = start(|_| {});
    let head = plain(&running, get("/", running.port, BASIC)).await;
    let cookie = set_cookie(&head).expect("a cookie");
    let (pair, attributes) = cookie.split_once("; ").expect("attributes");
    let (name, token) = pair.split_once('=').expect("pair");
    assert_eq!(name, format!("par_term_ws_{}", running.port));
    assert_eq!(token.len(), 43, "256 bits");
    assert_eq!(
        attributes,
        "HttpOnly; SameSite=Strict; Path=/ws; Max-Age=43200"
    );
    assert_ne!(log_in(&running).await, pair, "a token per page load");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_cookie_without_a_basic_auth_login() {
    let running = start(|config| config.api_key = Some("key".into()));
    let port = running.port;
    for (path, headers, expected) in [
        ("/", "", "401"),
        ("/", WRONG, "401"),
        ("/", "Authorization: Bearer key\r\n", "200"),
        ("/", "X-API-Key: key\r\n", "200"),
        ("/a.js", BASIC, "200"),
    ] {
        let head = plain(&running, get(path, port, headers)).await;
        assert_eq!(status(&head), expected, "{path} {headers}");
        assert_eq!(set_cookie(&head), None, "{path} {headers}");
        reset_throttle(&running);
    }
    let off = start(|config| config.http_basic_auth = None);
    let head = plain(&off, get("/", off.port, BASIC)).await;
    assert_eq!(status(&head), "200");
    assert_eq!(set_cookie(&head), None, "Basic Auth is off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_cookie_or_origin_is_refused() {
    let running = start(|_| {});
    let port = running.port;
    let cookie = log_in(&running).await;
    let name = format!("par_term_ws_{port}");
    let expired = running
        .server
        .page_sessions
        .issue_at(SystemTime::now() - TTL - Duration::from_secs(1))
        .expect("token");
    let own = format!("Origin: http://127.0.0.1:{port}\r\n");
    let token = cookie.split_once('=').expect("pair").1;
    for (case, headers) in [
        ("no cookie", own.clone()),
        ("wrong", format!("{own}Cookie: {name}=nope\r\n")),
        ("expired", format!("{own}Cookie: {name}={expired}\r\n")),
        (
            "other port's name",
            format!("{own}Cookie: par_term_ws_1={token}\r\n"),
        ),
        ("no origin", format!("Cookie: {cookie}\r\n")),
        (
            "foreign origin",
            format!("Origin: http://evil.example\r\nCookie: {cookie}\r\n"),
        ),
        (
            "other local port",
            format!("Origin: http://127.0.0.1:1\r\nCookie: {cookie}\r\n"),
        ),
        (
            "other local name",
            format!("Origin: http://localhost:{port}\r\nCookie: {cookie}\r\n"),
        ),
        (
            "another localhost port",
            format!("Origin: http://localhost:1\r\nCookie: {cookie}\r\n"),
        ),
    ] {
        let head = plain(&running, upgrade("/ws", port, &headers)).await;
        assert_eq!(status(&head), "401", "{case}: {head}");
        reset_throttle(&running);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_allowlist_still_applies_to_a_cookie() {
    let listed = start(|config| config.allowed_origins = Some(vec!["http://other.example".into()]));
    let cookie = log_in(&listed).await;
    for headers in [
        // The page's own origin is not on the list.
        with_cookie(listed.port, "http", &cookie),
        // Listed, but not where the request was sent.
        format!("Origin: http://other.example\r\nCookie: {cookie}\r\n"),
    ] {
        let head = plain(&listed, upgrade("/ws", listed.port, &headers)).await;
        assert_eq!(status(&head), "401", "{headers}");
        reset_throttle(&listed);
    }
    let headers = format!("Origin: http://other.example\r\n{BASIC}");
    let head = plain(&listed, upgrade("/ws", listed.port, &headers)).await;
    assert_eq!(status(&head), "101", "the Basic header still works: {head}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cookie_opens_no_other_route() {
    let running = start(|_| {});
    let cookie = log_in(&running).await;
    let headers = with_cookie(running.port, "http", &cookie);
    for request in [
        upgrade("/stats", running.port, &headers),
        upgrade("/sessions", running.port, &headers),
        get("/sessions", running.port, &headers),
        get("/ws", running.port, &headers),
    ] {
        let head = plain(&running, request.clone()).await;
        assert_eq!(status(&head), "401", "{request}");
        reset_throttle(&running);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tls_listener_marks_the_cookie_secure_and_accepts_it() {
    use tokio_rustls::rustls;

    let dir = tempfile::tempdir().expect("cert dir");
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    let made = std::process::Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args([
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
        ])
        .args(["-addext", "basicConstraints=critical,CA:FALSE", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl");
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let config = TlsConfig::from_files(&cert, &key).expect("tls");
    let mut roots = rustls::RootCertStore::empty();
    for cert in &config.certs {
        roots.add(cert.clone()).expect("root");
    }
    let running = start(|c| c.tls = Some(config));
    let port = running.port;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let send = |request: String| {
        let connector = connector.clone();
        async move {
            let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect");
            let name = rustls::pki_types::ServerName::try_from("127.0.0.1").expect("name");
            let stream = connector.connect(name, tcp).await.expect("handshake");
            exchange(stream, request).await
        }
    };

    let head = send(get("/", port, BASIC)).await;
    let cookie = set_cookie(&head).expect("a cookie");
    assert!(cookie.ends_with("; Secure"), "{cookie}");
    let pair = cookie.split(';').next().expect("pair");
    let head = send(upgrade("/ws", port, &with_cookie(port, "https", pair))).await;
    assert_eq!(status(&head), "101", "{head}");
    // A plaintext page on the same host and port is another origin.
    let head = send(upgrade("/ws", port, &with_cookie(port, "http", pair))).await;
    assert_eq!(status(&head), "401", "{head}");
}

#[test]
fn the_oldest_session_is_dropped_at_the_limit() {
    let sessions = PageSessions::default();
    let first = sessions.issue_at(SystemTime::now()).expect("token");
    let second = sessions.issue_at(SystemTime::now()).expect("token");
    for _ in 0..MAX_SESSIONS - 1 {
        sessions.issue_at(SystemTime::now()).expect("token");
    }
    assert!(!sessions.is_live(&first));
    assert!(sessions.is_live(&second));
    assert_eq!(sessions.0.lock().len(), MAX_SESSIONS);
}

#[test]
fn http2_requests_name_the_cookie_from_the_uri_authority() {
    let uri: Uri = "https://localhost:9443/".parse().expect("uri");
    let headers = HeaderMap::new();
    let authority = request_authority(&headers, &uri).expect("authority");
    assert_eq!(cookie_name(authority, true), "par_term_ws_9443");
    assert_eq!(cookie_name("example.com", true), "par_term_ws_443");
    assert_eq!(cookie_name("[::1]", false), "par_term_ws_80");
    assert_eq!(cookie_name("[::1]:8099", false), "par_term_ws_8099");
}

#[test]
fn a_session_expires_on_either_clock() {
    let session = |issued: Instant, issued_wall: SystemTime| Session {
        token: String::new(),
        issued,
        issued_wall,
    };
    let (now, wall) = (Instant::now(), SystemTime::now());
    let old = TTL + Duration::from_secs(1);
    assert!(session(now, wall).live());
    assert!(!session(now, wall - old).live(), "wall clock");
    assert!(!session(now, wall + old).live(), "wall clock set back");
    // An `Instant` cannot precede the boot on every platform.
    if let Some(past) = now.checked_sub(old) {
        assert!(!session(past, wall).live(), "monotonic clock");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_listener_takes_an_https_origin_that_matches_host() {
    let running = start(|_| {});
    let cookie = log_in(&running).await;
    let headers = with_cookie(running.port, "https", &cookie);
    let head = plain(&running, upgrade("/ws", running.port, &headers)).await;
    assert_eq!(status(&head), "101", "{head}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_257th_login_drops_only_the_oldest() {
    let running = start(|_| {});
    let port = running.port;
    let open = |cookie: &str| upgrade("/ws", port, &with_cookie(port, "http", cookie));
    let first = log_in(&running).await;
    let second = log_in(&running).await;
    for _ in 0..MAX_SESSIONS - 2 {
        log_in(&running).await;
    }
    let head = plain(&running, get("/", port, WRONG)).await;
    assert_eq!(status(&head), "401");
    reset_throttle(&running);
    let head = plain(&running, open(&first)).await;
    assert_eq!(
        status(&head),
        "101",
        "a failed login evicts nothing: {head}"
    );

    let last = log_in(&running).await;
    for (cookie, expected) in [(&first, "401"), (&second, "101"), (&last, "101")] {
        let head = plain(&running, open(cookie)).await;
        assert_eq!(status(&head), expected, "{head}");
    }
}

#[test]
fn origin_and_host_compare_case_and_default_ports() {
    for (origin, authority, tls) in [
        ("https://Example.COM", "example.com:443", true),
        ("https://example.com:443", "EXAMPLE.com", true),
        ("http://example.com", "example.com:80", false),
        ("https://example.com", "example.com", false),
        ("https://[::1]", "[::1]:443", true),
        ("http://[::1]:80", "[::1]", false),
        ("http://[FE80::1]:8099", "[fe80::1]:8099", false),
    ] {
        assert!(same_origin(origin, authority, tls), "{origin} {authority}");
    }
    for (origin, authority, tls) in [
        ("http://example.com", "example.com", true),
        ("https://example.com", "example.com:80", false),
        ("http://example.com", "example.com:443", false),
        ("http://[::1]:8099", "[::1]:8100", false),
        ("http://[::1]", "[::2]", false),
        ("http://example.com:x", "example.com:x", false),
        ("http://[::1]x", "[::1]x", false),
        ("ws://example.com", "example.com", false),
        ("null", "example.com", false),
    ] {
        assert!(!same_origin(origin, authority, tls), "{origin} {authority}");
    }
}

/// STREAMCONN-03: the HTTPS listener hands its socket's progress to the
/// session too, or a slow viewer of a large frame would be dropped.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_tls_viewer_outlasting_the_bound_survives() {
    use std::os::unix::fs::PermissionsExt;
    use tokio_rustls::rustls;

    let dir = tempfile::tempdir().expect("cert dir");
    let (cert, key) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    let made = std::process::Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args([
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
        ])
        .args(["-addext", "basicConstraints=critical,CA:FALSE", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .expect("openssl");
    assert!(made.status.success(), "openssl failed");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("mode");
    let config = TlsConfig::from_files(&cert, &key).expect("tls");
    let mut roots = rustls::RootCertStore::empty();
    for cert in &config.certs {
        roots.add(cert.clone()).expect("root");
    }
    let running = start(|c| {
        c.tls = Some(config);
        c.http_basic_auth = None;
        c.keepalive_interval = 1; // a 10 s bound
    });
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", running.port))
        .await
        .expect("connect");
    let name = rustls::pki_types::ServerName::try_from("127.0.0.1").expect("name");
    let mut stream = connector.connect(name, tcp).await.expect("handshake");
    let head = exchange(&mut stream, upgrade("/ws", running.port, "")).await;
    assert_eq!(status(&head), "101", "{head}");

    // Output that compression cannot shrink.
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let noise: String = (0..8 * 1024 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(b'!' + (state % 90) as u8)
        })
        .collect();
    running
        .server
        .broadcast(crate::streaming::protocol::ServerMessage::output(noise));
    let started = std::time::Instant::now();
    let mut chunk = vec![0u8; 40 * 1024];
    let mut total = 0;
    while total < 6 * 1024 * 1024 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // One TLS read returns at most one record.
        // A drop ends the read at once; the timeout only stops a hang.
        let n = tokio::time::timeout(Duration::from_secs(60), stream.read_exact(&mut chunk))
            .await
            .expect("output")
            .unwrap_or_else(|e| panic!("dropped after {total} bytes: {e}"));
        total += n;
    }
    assert!(started.elapsed() > Duration::from_secs(12));
    assert_eq!(running.server.client_count(), 1);
}
