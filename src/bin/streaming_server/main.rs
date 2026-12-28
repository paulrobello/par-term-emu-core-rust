//! Standalone Terminal Streaming Server
//!
//! A standalone executable for streaming terminal sessions over WebSocket.
//! This server creates a PTY terminal, starts a shell, and streams all terminal
//! output in real-time via WebSocket to connected clients.
//!
//! ## Features
//!
//! - Real-time terminal streaming via WebSocket
//! - Optional WebSocket authentication (API key in header or URL param)
//! - Optional HTTP Basic Authentication for web frontend
//! - Environment variable support for all CLI options
//! - Configurable color themes
//! - Graceful shutdown handling
//! - Automatic terminal resize support
//! - TLS/SSL support
//!
//! ## Usage
//!
//! ```bash
//! par-term-streamer --host 127.0.0.1 --port 8099 --theme iterm2-dark
//! ```
//!
//! ## Environment Variables
//!
//! All CLI options can be set via environment variables with `PAR_TERM_` prefix:
//!
//! ```bash
//! export PAR_TERM_HOST=0.0.0.0
//! export PAR_TERM_PORT=8099
//! export PAR_TERM_HTTP_USER=admin
//! export PAR_TERM_HTTP_PASSWORD=secret
//! par-term-streamer --enable-http
//! ```
//!
//! ## WebSocket Authentication
//!
//! To enable WebSocket authentication, set an API key. Prefer the
//! environment variable — a CLI argument is visible in `ps` output and
//! shell history for the server's lifetime:
//!
//! ```bash
//! export PAR_TERM_API_KEY=my-secret-key
//! par-term-streamer
//! ```
//!
//! Clients can then authenticate using either:
//! - Header: `Authorization: Bearer my-secret-key`
//! - URL param: `ws://localhost:8099?api_key=my-secret-key`
//!
//! ## HTTP Basic Authentication
//!
//! To enable HTTP Basic Auth for the web frontend, prefer the file or hash
//! forms — a clear-text `--http-password` argument is visible in `ps`
//! output and shell history:
//!
//! ```bash
//! # With password from file (auto-detects hash vs clear text)
//! par-term-streamer --enable-http --http-user admin --http-password-file /path/to/password
//!
//! # With htpasswd hash (bcrypt, apr1, sha1, md5crypt)
//! par-term-streamer --enable-http --http-user admin --http-password-hash '$apr1$...'
//!
//! # With clear text password (least safe: exposed on the command line)
//! par-term-streamer --enable-http --http-user admin --http-password secret
//! ```
//!
//! ## Non-loopback binds
//!
//! Binding a non-loopback host with no authentication, or with credentials
//! but no TLS, refuses to start; pass `--allow-unauthenticated` or
//! `--allow-cleartext-auth` (or configure auth/TLS) to proceed.
//!
//! ## Module layout (ARC-005 split)
//!
//! - [`cli`] — clap argument surface, value parsers, TTY size detection
//! - [`frontend_download`] — `--download-frontend` GitHub release fetcher
//! - [`bootstrap`] — run-mode resolution, session factory, event loop, auth
//! - [`theme`] — terminal color themes

// QA-201: every production `unsafe` block states its invariant.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

// Use jemalloc for better server performance (5-15% throughput improvement)
// Only available on non-Windows platforms
#[cfg(all(feature = "jemalloc", not(target_env = "msvc")))]
use tikv_jemallocator::Jemalloc;

#[cfg(all(feature = "jemalloc", not(target_env = "msvc")))]
#[global_allocator]
static GLOBAL: Jemalloc = Jemalloc;

use anyhow::{Context, Result};
use clap::Parser;
use par_term_emu_core_rust::{
    macros::{KeyParser, Macro, MacroEvent, MacroPlayback},
    pty_session::PtySession,
    streaming::{
        HttpBasicAuthConfig, OutputProducer, SessionFactory, StreamingConfig, StreamingServer,
        TlsConfig,
    },
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal;
use tokio::time;
use tracing::{error, info};

/// `--mux-socket`: serve sessions that mirror par-mux panes. The daemon
/// owns the panes, so there is no shell spawn, restart, or initial command.
#[cfg(feature = "mux")]
async fn run_mux_mode(
    socket: std::path::PathBuf,
    addr: String,
    config: StreamingConfig,
    theme: Theme,
    args: &Args,
    listener: std::net::TcpListener,
) -> anyhow::Result<()> {
    use par_term_emu_core_rust::streaming::{
        MuxPaneSelector, MuxSessionFactory, RosterWatcher, TreeWatcher,
    };
    validate_mux_socket(&socket)?;
    let factory = Arc::new(
        MuxSessionFactory::new(&socket, MuxPaneSelector::FromSessionId)
            .with_scrollback(args.scrollback),
    );
    let mut server = StreamingServer::with_factory(
        addr.clone(),
        config,
        Arc::clone(&factory) as Arc<dyn SessionFactory>,
    );
    server.set_theme(theme.to_protocol());
    let server = Arc::new(server);
    factory.set_streaming_server(Arc::clone(&server));
    {
        let weak = Arc::downgrade(&server);
        server.set_roster_watcher(Arc::new(RosterWatcher::spawn(
            socket.clone(),
            Arc::new(move |msg| {
                if let Some(server) = weak.upgrade() {
                    server.broadcast_all(msg);
                }
            }),
        )));
        let weak = Arc::downgrade(&server);
        server.set_tree_watcher(Arc::new(TreeWatcher::spawn(
            socket.clone(),
            Arc::new(move |msg| {
                if let Some(server) = weak.upgrade() {
                    server.broadcast_all(msg);
                }
            }),
        )));
    }

    let path = if args.enable_http { "/ws" } else { "" };
    println!(
        "\n  Mode: PAR-MUX MIRROR (daemon socket {})",
        bootstrap::escape_ctl(&socket.display().to_string())
    );
    println!(
        "  Sessions mirror panes: ?session=pane-N selects pane %N; any other id the first pane"
    );
    println!("  WebSocket: ws://{}{path}", bootstrap::escape_ctl(&addr));
    println!("\nPress Ctrl+C to stop the server\n");

    let mut handle = spawn_server_task(Arc::clone(&server), listener, stats_interval(args));
    let served = while_serving(&mut handle, wait_for_shutdown_signal()).await;
    stop_server(&server, handle, || {}).await;
    served
}

/// Startup triage of the `--mux-socket` path (ST-007), run before any
/// banner or listener: paths that can never become a live daemon socket
/// fail startup naming the path, while a socket file whose daemon is
/// absent only warns and keeps the lazy-reconnect lifecycle, because the
/// daemon may return.
#[cfg(all(unix, feature = "mux"))]
#[derive(Debug)]
enum MuxSocketCheck {
    /// A daemon answered on the socket.
    Live,
    /// A socket file exists but nothing listens on it (dead or restarting
    /// daemon). Startup continues; every viewer is refused until the
    /// daemon returns.
    NoListener,
    /// The path cannot be a daemon socket without the operator fixing the
    /// argument; the message names the path and the problem.
    Unusable(String),
}

/// Classify a `--mux-socket` path. Following the symlink (`metadata`, not
/// `symlink_metadata`) makes a dangling link read as missing, and a path
/// over the OS length limit fails the same stat, so both land in
/// `Unusable`.
#[cfg(all(unix, feature = "mux"))]
fn check_mux_socket(path: &std::path::Path) -> MuxSocketCheck {
    use std::os::unix::fs::FileTypeExt;
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => {
            return MuxSocketCheck::Unusable(format!(
                "mux socket path {} cannot be used: {}",
                path.display(),
                e
            ))
        }
    };
    if meta.file_type().is_socket() {
        use std::io::ErrorKind::{PermissionDenied, TimedOut};
        // A daemon that takes no connection, or another user's, still listens.
        let by = std::time::Instant::now() + std::time::Duration::from_secs(5);
        return match par_term_emu_core_rust::mux::ipc::connect_local_stream_bounded(path, by) {
            Ok(_) => MuxSocketCheck::Live,
            Err(err) if err.kind() == TimedOut => MuxSocketCheck::Live,
            // With no OS code, the refusal is of another user's server.
            Err(err) if err.kind() == PermissionDenied && err.raw_os_error().is_none() => {
                MuxSocketCheck::Live
            }
            Err(_) => MuxSocketCheck::NoListener,
        };
    }
    let what = if meta.is_dir() {
        "is a directory, not a socket"
    } else {
        "is not a socket file"
    };
    MuxSocketCheck::Unusable(format!("mux socket path {} {what}", path.display()))
}

/// Apply the ST-007 triage: `Unusable` exits non-zero before the banner,
/// `NoListener` logs a loud startup error and keeps running.
#[cfg(all(unix, feature = "mux"))]
fn validate_mux_socket(socket: &std::path::Path) -> anyhow::Result<()> {
    match check_mux_socket(socket) {
        MuxSocketCheck::Live => Ok(()),
        MuxSocketCheck::NoListener => {
            error!(
                "mux socket {} is a socket file with NO daemon listening on it: \
                 every viewer will be refused until the par-mux daemon returns; \
                 the streamer keeps running and reconnects lazily",
                bootstrap::escape_ctl(&socket.display().to_string())
            );
            Ok(())
        }
        MuxSocketCheck::Unusable(why) => {
            eprintln!("par-term-streamer: {}", bootstrap::escape_ctl(&why));
            std::process::exit(2);
        }
    }
}

/// On non-unix targets there is no socket file type to check; the
/// factory's lazy connect keeps its old behavior there.
#[cfg(all(not(unix), feature = "mux"))]
fn validate_mux_socket(_socket: &std::path::Path) -> anyhow::Result<()> {
    Ok(())
}

/// The serve loop's end signal: SIGINT (Ctrl+C) or SIGTERM — the signal
/// every service manager sends on stop — both taking the same graceful
/// shutdown path (ST-025, adversarial round 1). While serving, SIGHUP,
/// SIGUSR1 and SIGUSR2 are captured and ignored, the par-mux daemon's
/// documented posture, so an ops habit like `kill -HUP` no longer kills
/// the streamer by default disposition; each capture stream is drained by
/// a detached task for the process's lifetime.
async fn wait_for_shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        for kind in [
            SignalKind::hangup(),
            SignalKind::user_defined1(),
            SignalKind::user_defined2(),
        ] {
            let mut stream = signal(kind).context("Failed to install a signal handler")?;
            tokio::spawn(async move { while stream.recv().await.is_some() {} });
        }
        let mut term = signal(SignalKind::terminate()).context("Failed to listen for SIGTERM")?;
        tokio::select! {
            _ = signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        signal::ctrl_c()
            .await
            .context("Failed to listen for Ctrl+C")?;
    }
    info!("Received shutdown signal");
    Ok(())
}

fn run_self_update(check: bool, label: &str) -> Result<(), String> {
    use par_term_emu_core::self_update;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let outcome = self_update::update(
        streamer_update_binary(),
        env!("CARGO_PKG_VERSION"),
        &exe,
        check,
        false,
    )?;
    println!("{}", outcome.report);
    if outcome.installed {
        self_update::restart_streamer(&exe, label)?;
    }
    Ok(())
}

/// The update track this build follows, fixed at compile time from the `mux`
/// feature: a mux-enabled streamer pulls the `par-term-streamer-mux-` assets
/// and a plain build the plain ones, so neither can update into the other's
/// release artifact.
fn streamer_update_binary() -> par_term_emu_core::self_update::Binary {
    if cfg!(feature = "mux") {
        par_term_emu_core::self_update::Binary::StreamerMux
    } else {
        par_term_emu_core::self_update::Binary::Streamer
    }
}

#[cfg(test)]
mod update_target_tests {
    use par_term_emu_core::self_update::Binary;

    /// RC-109: a non-UTF-8 variable must not panic startup.
    #[cfg(unix)]
    #[test]
    fn non_utf8_environment_is_tolerated() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![0xff]);
        let mut bad_name = b"PAR_TERM_".to_vec();
        bad_name.push(0xff);
        let vars = vec![(bad(), bad()), (OsString::from_vec(bad_name), bad())];
        let unknown = super::unknown_par_term_env(vars.into_iter(), &Default::default());
        assert_eq!(unknown, ["PAR_TERM_\u{fffd}"]);
    }

    /// Only the active feature side compiles, so each gate run pins exactly
    /// the selection its build makes.
    #[cfg(feature = "mux")]
    #[test]
    fn mux_build_tracks_mux_assets() {
        assert_eq!(super::streamer_update_binary(), Binary::StreamerMux);
    }

    #[cfg(not(feature = "mux"))]
    #[test]
    fn plain_build_tracks_plain_assets() {
        assert_eq!(super::streamer_update_binary(), Binary::Streamer);
    }
}

/// SEC-001 / SEC-002: non-loopback binds refuse without an explicit
/// `--allow-*` acknowledgment; loopback and TLS-protected starts are clean.
#[cfg(test)]
mod bind_security_tests {
    use super::*;
    use clap::Parser;

    fn non_loopback(extra: &[&str]) -> Args {
        Args::try_parse_from(
            ["par-term-streamer", "--host", "0.0.0.0"]
                .into_iter()
                .chain(extra.iter().copied()),
        )
        .expect("args parse")
    }

    fn refusal_msg(extra: &[&str], http_basic_auth: bool, use_tls: bool) -> String {
        match enforce_bind_security(
            &non_loopback(extra),
            "0.0.0.0:8099",
            http_basic_auth,
            use_tls,
        ) {
            Ok(()) => panic!("expected a non-loopback bind to be refused: {extra:?}"),
            Err(e) => format!("{e:#}"),
        }
    }

    #[test]
    fn preflight_bind_refuses_a_busy_port_and_names_it() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").expect("hold a port");
        let addr = held.local_addr().expect("local addr").to_string();
        let err = preflight_bind(&addr).expect_err("busy port must fail");
        let msg = format!("{err:#}").to_lowercase();
        assert!(msg.contains(&addr), "names host:port: {msg}");
        // Windows words the same error its own way.
        let windows = cfg!(windows) && msg.contains("only one usage of each socket address");
        assert!(msg.contains("in use") || windows, "names the cause: {msg}");
        drop(held);
        drop(preflight_bind(&addr).expect("a freed port binds"));
    }

    #[test]
    fn preflight_bind_refuses_an_unresolvable_host() {
        assert!(preflight_bind("localhost :18112").is_err());
    }

    #[test]
    fn loopback_default_needs_no_acknowledgment() {
        let args = Args::try_parse_from(["par-term-streamer"]).expect("args parse");
        enforce_bind_security(&args, "127.0.0.1:8099", false, false)
            .expect("loopback bind must start");
        // Loopback also exempts the cleartext-credentials gate.
        let args =
            Args::try_parse_from(["par-term-streamer", "--host", "127.0.0.1", "--api-key", "k"])
                .expect("args parse");
        enforce_bind_security(&args, "127.0.0.1:8099", false, false)
            .expect("loopback bind with credentials must start");
    }

    /// SEC-002: unauthenticated non-loopback refuses and names the override.
    #[test]
    fn unauthenticated_non_loopback_is_refused() {
        let msg = refusal_msg(&[], false, false);
        assert!(msg.contains("--allow-unauthenticated"), "{msg}");
        assert!(msg.contains("0.0.0.0:8099"), "{msg}");
    }

    #[test]
    fn unauthenticated_non_loopback_flag_allows_startup() {
        enforce_bind_security(
            &non_loopback(&["--allow-unauthenticated"]),
            "0.0.0.0:8099",
            false,
            false,
        )
        .expect("--allow-unauthenticated must allow the bind");
    }

    /// SEC-001: credentials without TLS on a non-loopback bind refuse and
    /// name the override, without echoing the credential.
    #[test]
    fn cleartext_credentials_on_non_loopback_are_refused() {
        let fake_key = "testkey9";
        for (label, extra, basic) in [
            ("api-key", vec!["--api-key", fake_key], false),
            ("http-basic", vec![] as Vec<&str>, true),
        ] {
            let msg = refusal_msg(&extra, basic, false);
            assert!(msg.contains("--allow-cleartext-auth"), "{label}: {msg}");
            assert!(!msg.contains(fake_key), "{label} leaked the key: {msg}");
        }
    }

    #[test]
    fn cleartext_credentials_flag_allows_startup() {
        enforce_bind_security(
            &non_loopback(&["--api-key", "k", "--allow-cleartext-auth"]),
            "0.0.0.0:8099",
            false,
            false,
        )
        .expect("--allow-cleartext-auth must allow the bind");
    }

    #[test]
    fn tls_protected_non_loopback_credentials_start_cleanly() {
        enforce_bind_security(
            &non_loopback(&["--api-key", "k"]),
            "0.0.0.0:8099",
            false,
            true,
        )
        .expect("TLS-protected bind must start");
    }

    /// ST-023: the bootstrap probe returns the bound listener itself, so an
    /// ephemeral port carries its real port the moment it is bound.
    #[test]
    fn preflight_bind_returns_a_listener_with_its_real_port() {
        let listener = preflight_bind("127.0.0.1:0").expect("an ephemeral port binds");
        let port = listener
            .local_addr()
            .expect("the bound listener has a local address")
            .port();
        assert_ne!(port, 0, "the bootstrap listener must carry its real port");
        drop(listener);
    }
}

/// ST-024: a key rustls cannot pair with the certificate must fail
/// `load_tls` — before any banner or listener — instead of stranding a
/// live process with no TLS listener.
#[cfg(test)]
mod tls_eager_validation_tests {
    use super::*;
    use clap::Parser;

    /// Structurally valid, cryptographically meaningless key material, in
    /// the same shape `TlsConfig`'s own tests use: a PKCS#8 block rustls
    /// parses, paired with a certificate block that is not a certificate.
    fn mismatched_pair_files() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        use base64::Engine;
        let cert_der: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x2a];
        let pkcs8_der: &[u8] = &[
            0x30, 0x51, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22,
            0x04, 0x20, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42,
            0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42,
            0x42, 0x42, 0x42, 0x42, 0x42, 0x42,
        ];
        let block = |kind: &str, der: &[u8]| {
            format!(
                "-----BEGIN {kind}-----\n{}\n-----END {kind}-----\n",
                base64::engine::general_purpose::STANDARD.encode(der)
            )
        };
        let dir = tempfile::Builder::new()
            .prefix("par-term-streamer-tls-")
            .tempdir()
            .expect("temp dir for TLS fixtures");
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&cert_path, block("CERTIFICATE", cert_der)).expect("write cert fixture");
        std::fs::write(&key_path, block("PRIVATE KEY", pkcs8_der)).expect("write key fixture");
        (dir, cert_path, key_path)
    }

    #[test]
    fn load_tls_rejects_a_pair_rustls_cannot_build() {
        let (_dir, cert_path, key_path) = mismatched_pair_files();
        let args = Args::try_parse_from([
            "par-term-streamer",
            "--tls-cert",
            cert_path.to_str().expect("utf8 cert path"),
            "--tls-key",
            key_path.to_str().expect("utf8 key path"),
        ])
        .expect("args parse");
        let err = load_tls(&args).expect_err("a pair rustls cannot build must fail load_tls");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Failed to load TLS certificate/key"),
            "carries the operator-facing context: {msg}"
        );
        assert!(
            !msg.contains(env!("CARGO_MANIFEST_DIR")),
            "leaks no build-machine path: {msg}"
        );
    }
}

#[cfg(test)]
mod panic_hook_tests {
    const CHILD: &str = "STREAMER_PANIC_HOOK_CHILD";

    /// The panic message can quote terminal output; only its location is
    /// reported. Runs in a child process because the hook is process-wide.
    #[test]
    fn panic_report_omits_the_message() {
        if std::env::var_os(CHILD).is_some() {
            super::install_panic_hook();
            let worker = std::thread::Builder::new()
                .name("pty-reader".to_string())
                .spawn(|| panic!("{}", "secret-marker"));
            assert!(worker.expect("spawn").join().is_err());
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args([
                "--exact",
                "panic_hook_tests::panic_report_omits_the_message",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .expect("child");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{text}");
        assert!(text.contains("thread 'pty-reader' panicked at "), "{text}");
        assert!(text.contains("main.rs:"), "{text}");
        assert!(!text.contains("secret-marker"), "{text}");
    }
}

/// ST-026: bootstrap thread-creation failure must produce a clean,
/// path-free diagnostic and a non-zero exit instead of the tokio panic's
/// registry-path location line.
#[cfg(test)]
mod bootstrap_runtime_tests {
    use super::*;

    #[test]
    fn a_worker_spawn_panic_maps_to_the_rlimit_hint_without_paths() {
        let panic = Box::new("OS can't spawn worker thread: Os { code: 35 }")
            as Box<dyn std::any::Any + Send>;
        let err = bootstrap_panic_error(panic.as_ref());
        let msg = format!("{err:#}");
        assert!(
            msg.contains("thread limit reached"),
            "names the cause: {msg}"
        );
        assert!(msg.contains("RLIMIT_NPROC"), "names the check: {msg}");
        assert!(!msg.contains(".cargo"), "no cargo paths: {msg}");
        assert!(!msg.contains("registry"), "no registry paths: {msg}");
        assert!(!msg.contains('/'), "no filesystem paths at all: {msg}");
    }

    #[test]
    fn an_other_panic_maps_to_a_clean_path_free_line() {
        let panic = Box::new("boom") as Box<dyn std::any::Any + Send>;
        let err = bootstrap_panic_error(panic.as_ref());
        let msg = format!("{err:#}");
        assert!(msg.contains("streamer: cannot start: boom"), "{msg}");
        assert!(!msg.contains('/'), "no filesystem paths: {msg}");
    }

    #[test]
    fn a_panicking_builder_becomes_an_error_and_the_hook_is_restored() {
        let err = bootstrap_runtime_with(|| -> Result<tokio::runtime::Runtime> {
            panic!("OS can't spawn worker thread: Os {{ code: 35 }}");
        })
        .expect_err("a panicking builder must surface as an error");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("thread limit reached (check RLIMIT_NPROC)"),
            "{msg}"
        );
        assert!(!msg.contains(".cargo"), "no cargo paths: {msg}");
    }

    #[test]
    fn a_succeeding_builder_passes_through_with_the_hook_restored() {
        let runtime = bootstrap_runtime_with(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .build()
                .context("Failed to build the async runtime")
        })
        .expect("a healthy builder builds");
        runtime.shutdown_background();
    }
}

/// ST-007: the `--mux-socket` startup triage. These run in the standard
/// streaming gate (no mux feature needed — the check is plain std).
#[cfg(all(test, unix, feature = "mux"))]
mod mux_socket_triage_tests {
    use super::*;

    fn unusable_why(path: &std::path::Path) -> String {
        match check_mux_socket(path) {
            MuxSocketCheck::Unusable(why) => why,
            other => panic!("expected Unusable for {}, got {other:?}", path.display()),
        }
    }

    #[test]
    fn a_missing_path_is_unusable_and_names_it() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let path = dir.path().join("never-created.sock");
        let why = unusable_why(&path);
        assert!(why.contains(&path.display().to_string()), "{why}");
    }

    #[test]
    fn a_directory_is_unusable_and_names_it() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let why = unusable_why(dir.path());
        assert!(why.contains("directory"), "{why}");
        assert!(
            why.contains(dir.path().display().to_string().as_str()),
            "{why}"
        );
    }

    #[test]
    fn a_dangling_symlink_is_unusable() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let link = dir.path().join("dangling.sock");
        std::os::unix::fs::symlink(dir.path().join("gone.sock"), &link)
            .expect("create dangling symlink");
        let why = unusable_why(&link);
        assert!(why.contains(&link.display().to_string()), "{why}");
    }

    #[test]
    fn a_regular_file_is_unusable() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let path = dir.path().join("stale-file.sock");
        std::fs::write(&path, b"not a socket").expect("write stale file");
        let why = unusable_why(&path);
        assert!(why.contains("not a socket file"), "{why}");
        assert!(why.contains(&path.display().to_string()), "{why}");
    }

    #[test]
    fn an_over_long_path_is_unusable() {
        let long_name = "x".repeat(300);
        let path = std::path::Path::new(&long_name);
        let why = unusable_why(path);
        assert!(why.contains("mux socket path"), "{why}");
    }

    #[test]
    fn a_live_daemon_socket_is_live() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let path = dir.path().join("live.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("bind unix socket");
        assert!(matches!(check_mux_socket(&path), MuxSocketCheck::Live));
        drop(listener);
    }

    /// A socket file nobody listens on: startup keeps running (the daemon
    /// may return), which is the `NoListener` verdict.
    #[test]
    fn a_socket_file_with_no_listener_is_no_listener() {
        let dir = tempfile::Builder::new()
            .prefix("par-term-mux-sock-")
            .tempdir()
            .expect("temp dir");
        let path = dir.path().join("stale.sock");
        // Never a listener: a test spawning a process in parallel can hold
        // a dropped listener open in the child until it execs.
        drop(std::os::unix::net::UnixDatagram::bind(&path).expect("bind unix socket"));
        assert!(matches!(
            check_mux_socket(&path),
            MuxSocketCheck::NoListener
        ));
    }
}

/// Run the streaming server on a background task until it is aborted, on the
/// listener the bootstrap bound, so what the startup check accepted is what
/// gets served. With `stats_interval` the task also sends system statistics
/// to every viewer, in any run mode, for as long as the server runs.
fn spawn_server_task(
    server: Arc<StreamingServer>,
    listener: std::net::TcpListener,
    stats_interval: Option<u64>,
) -> tokio::task::JoinHandle<Result<()>> {
    tokio::spawn(async move {
        // Its own task, so a slow refresh does not hold up accepting. Dropping
        // the set, when this task ends or is aborted, ends the collector.
        let mut stats = tokio::task::JoinSet::new();
        if let Some(secs) = stats_interval {
            stats.spawn(bootstrap::collect_system_stats(Arc::clone(&server), secs));
        }
        server
            .start_with_listener(listener)
            .await
            .context("Streaming server error")
    })
}

fn stats_interval(args: &Args) -> Option<u64> {
    args.enable_system_stats
        .then_some(args.system_stats_interval)
}

/// Drive `until` while the server task runs. A server that ends first is an
/// error: the process would otherwise stay up with no listener.
async fn while_serving(
    server: &mut tokio::task::JoinHandle<Result<()>>,
    until: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    tokio::select! {
        result = until => result,
        served = server => {
            served.context("the streaming server task failed")??;
            anyhow::bail!("the streaming server stopped")
        }
    }
}

/// Announce the shutdown to every client, run `teardown`, give clients a
/// moment to receive the shutdown message, then cancel the server task.
async fn stop_server(
    server: &StreamingServer,
    handle: tokio::task::JoinHandle<Result<()>>,
    teardown: impl FnOnce(),
) {
    info!("Shutting down...");
    server.shutdown("Server shutting down".to_string());
    teardown();
    time::sleep(Duration::from_millis(500)).await;
    handle.abort();
}

/// Without the `mux` feature there is no pane source to mirror.
#[cfg(not(feature = "mux"))]
async fn run_mux_mode(
    _socket: std::path::PathBuf,
    _addr: String,
    _config: StreamingConfig,
    _theme: Theme,
    _args: &Args,
    _listener: std::net::TcpListener,
) -> anyhow::Result<()> {
    anyhow::bail!("--mux-socket needs a par-term-streamer built with the `mux` feature")
}

mod bootstrap;
mod cli;
mod frontend_download;
mod theme;

use bootstrap::{run_macro_mode, BinarySessionFactory, RunMode};
use cli::Args;
use theme::Theme;

/// Report a panic by thread and source location only. A panic message can
/// quote terminal output (a string-slicing panic prints the string), which
/// must not reach the server log.
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info: &std::panic::PanicHookInfo<'_>| {
        let thread = std::thread::current();
        let location = info
            .location()
            .map_or_else(|| "an unknown location".to_string(), ToString::to_string);
        // A failed write must not panic inside the hook.
        let _ = writeln!(
            std::io::stderr(),
            "thread '{}' panicked at {location} (message withheld)",
            thread.name().unwrap_or("<unnamed>")
        );
    }));
}

fn main() -> std::process::ExitCode {
    install_panic_hook();
    tune_glibc_allocator();
    match bootstrap_runtime().and_then(|runtime| runtime.block_on(run())) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {}", escape_lines(&format!("{err:?}")));
            std::process::ExitCode::FAILURE
        }
    }
}

/// [`bootstrap::escape_ctl`] on each line: an error chain names option values
/// and paths, and keeps its line breaks.
fn escape_lines(text: &str) -> String {
    let lines: Vec<String> = text.split('\n').map(bootstrap::escape_ctl).collect();
    lines.join("\n")
}

/// Cap glibc arenas and fix the mmap/trim thresholds before any thread
/// exists (ST-001): with the default 8-per-core arenas, viewer
/// connect/close churn fragments across them and the final `malloc_trim`
/// returns only part of it — the 5 MB settle bar failed in 3 of 12 runs;
/// a single-arena process held it 12 of 12. Reuses the par-mux daemon
/// policy (arena cap 2, 256 KiB thresholds, operator env honored); the
/// shipped streamer is mux-enabled, so the no-mux build keeps stock
/// glibc.
#[cfg(all(target_os = "linux", target_env = "gnu", feature = "mux"))]
fn tune_glibc_allocator() {
    for (warning, line) in par_term_emu_core_rust::mux::allocator::tune_at_startup().log_lines() {
        if warning {
            log::warn!("{line}");
        } else {
            info!("{line}");
        }
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu", feature = "mux")))]
fn tune_glibc_allocator() {}

/// Build the async runtime the server serves on, with thread-creation
/// failure mapped to a clean operator diagnostic (ST-026): under a tight
/// RLIMIT_NPROC the tokio worker spawn panics out of the runtime build,
/// and the default panic hook prints the location line with the build
/// machine's cargo-registry path. A scoped quiet panic hook plus
/// `catch_unwind` turn that into exit code 1 with one message and no
/// filesystem paths.
fn bootstrap_runtime() -> Result<tokio::runtime::Runtime> {
    bootstrap_runtime_with(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("Failed to build the async runtime")
    })
}

fn bootstrap_runtime_with(
    build: impl FnOnce() -> Result<tokio::runtime::Runtime>,
) -> Result<tokio::runtime::Runtime> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info: &std::panic::PanicHookInfo<'_>| {
        eprintln!(
            "streamer: cannot start: {}",
            panic_payload_text(info.payload())
        );
    }));
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build));
    std::panic::set_hook(default_hook);
    match outcome {
        Ok(runtime) => runtime,
        Err(panic) => Err(bootstrap_panic_error(panic.as_ref())),
    }
}

/// The text a bootstrap panic carries, so the hook and the error mapping
/// share one payload decoder.
fn panic_payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected failure".to_string()
    }
}

/// Map a caught bootstrap panic to the operator error. The tokio worker
/// spawn failure ("OS can't spawn worker thread") gets the RLIMIT_NPROC
/// hint; the panic payload never carries a filesystem path (the location
/// line that does is suppressed by the hook) and is never printed.
fn bootstrap_panic_error(panic: &(dyn std::any::Any + Send)) -> anyhow::Error {
    let text = panic_payload_text(panic);
    let lowered = text.to_lowercase();
    if lowered.contains("spawn") && lowered.contains("thread") {
        anyhow::anyhow!("streamer: cannot start: thread limit reached (check RLIMIT_NPROC)")
    } else {
        anyhow::anyhow!("streamer: cannot start: {text}")
    }
}

/// IMP-010: when a clap value error names an argument whose environment
/// twin is set and whose flag is absent from argv, print a note naming the
/// variable, so a value the operator never typed on the command line is
/// attributed to its source.
fn note_env_value_source(err: &clap::Error) {
    use clap::error::{ContextKind, ContextValue};
    use clap::CommandFactory as _;
    let Some(ContextValue::String(arg)) = err.get(ContextKind::InvalidArg) else {
        return;
    };
    // Normalize the rendered form (`--port <PORT>`) to the argument id.
    let arg_id = arg
        .split(' ')
        .next()
        .unwrap_or(arg)
        .trim_start_matches('-')
        .replace('-', "_");
    let command = crate::cli::Args::command();
    let Some(env_name) = command
        .get_arguments()
        .find(|a| a.get_id().as_str() == arg_id)
        .and_then(|a| a.get_env())
        .map(|env| env.to_string_lossy().to_string())
    else {
        return;
    };
    if std::env::var_os(&env_name).is_none() {
        return;
    }
    let flag_in_argv = std::env::args().any(|a| a == *arg);
    if flag_in_argv {
        return; // the flag won; the environment was ignored anyway
    }
    eprintln!(
        "note: the invalid value came from the environment variable {env_name} (the --{} flag was not given)",
        arg_id.replace('_', "-")
    );
}

/// The `PAR_TERM_*` names in `vars` that are not in `known`, sorted.
fn unknown_par_term_env(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
    known: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut unknown: Vec<String> = vars
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("PAR_TERM_") && !known.contains(k))
        .collect();
    unknown.sort();
    unknown
}

/// IMP-009: warn about PAR_TERM_* variables this binary does not
/// understand, instead of ignoring them silently. `PAR_TERM_READ_WRITE`
/// lands here on purpose: the env twin is deliberately not honored (a
/// variable must never escalate a server to writable, SEC-001).
fn warn_unknown_par_term_env() {
    use clap::CommandFactory as _;
    let known: std::collections::HashSet<String> = crate::cli::Args::command()
        .get_arguments()
        .filter_map(|a| a.get_env().map(|e| e.to_string_lossy().to_string()))
        .chain([
            // Non-config environment names the streamer (or its pane
            // children) legitimately read: the debug gate and the pane
            // env contract.
            "PAR_TERM_REPLY_XTWINOPS".to_string(),
            "PAR_TERM_DEBUG".to_string(),
            "PAR_TERM_DEBUG_FILE".to_string(),
            "PAR_TERM_MUX_ENV".to_string(),
            "PAR_TERM_MUX_CONTROL".to_string(),
        ])
        .collect();
    // `vars_os`: `vars` panics on any non-UTF-8 variable.
    let unknown = unknown_par_term_env(std::env::vars_os(), &known);
    if !unknown.is_empty() {
        log::warn!(
            "ignoring unknown PAR_TERM_* environment variables: {}",
            unknown.join(", ")
        );
    }
}

async fn run() -> Result<()> {
    let mut args = match Args::try_parse() {
        Ok(args) => args,
        Err(err) => {
            // IMP-010: when a value-parser failure came from an environment
            // twin (the flag absent from argv), name that source — an
            // operator who only set the variable should not have to guess
            // that PAR_TERM_PORT caused the failure.
            note_env_value_source(&err);
            err.exit();
        }
    };
    // IMP-009 (decision): PAR_TERM_READ_WRITE is deliberately NOT honored —
    // an environment variable must never escalate a server to writable
    // (fail-closed, SEC-001). The visible half of the improvement is the
    // warning below: unknown PAR_TERM_* variables are reported instead of
    // being ignored silently.
    warn_unknown_par_term_env();
    if args.check_update || args.self_update {
        run_self_update(args.check_update, &args.launchd_label).map_err(anyhow::Error::msg)?;
        return Ok(());
    }
    if args.auto_update {
        spawn_auto_updater(&args)?;
    }

    // Handle --download-frontend command
    if args.download_frontend {
        return download_frontend_and_report(&args).await;
    }

    init_logging(args.verbose);

    // Resolve the API key before any consumer of args.api_key (the
    // bind-security gate, config, and banner read it downstream) so the
    // --api-key-file form behaves identically to an inline --api-key.
    args.api_key = bootstrap::resolve_api_key(&args)?;

    args.system_stats_interval = bootstrap::clamp_stats_interval(args.system_stats_interval);

    validate_csp_connect_origins(&args);
    validate_allowed_origins(&args);
    let _otel_guard = init_otel(&args);

    info!("Starting terminal streaming server");
    info!("Version: {}", env!("CARGO_PKG_VERSION"));

    // Loaded before the size and the PTY: it may name both.
    let macro_data = args
        .macro_file
        .as_deref()
        .map(|file| {
            info!("Loading macro file: {}", bootstrap::escape_ctl(file));
            Macro::load_yaml(file).with_context(|| {
                format!("Failed to load macro file: {}", bootstrap::escape_ctl(file))
            })
        })
        .transpose()?;

    let (cols, rows) = resolve_size(&args, macro_data.as_ref().and_then(|m| m.terminal_size));

    // Resolve theme
    let theme = Theme::by_name(&args.theme)
        .ok_or_else(|| anyhow::anyhow!("Unknown theme: {}", args.theme))?;
    info!("Using theme: {}", theme.name);

    // Resolve run mode; macro mode creates its dedicated PTY session here,
    // before any server wiring starts (replaces downstream `expect` panics)
    let run_mode = bootstrap::resolve_run_mode(&args, cols, rows, &theme, macro_data);

    let tls_config = load_tls(&args)?;
    let use_tls = tls_config.is_some();

    // Resolve HTTP Basic Auth configuration
    let http_basic_auth = bootstrap::resolve_http_basic_auth(&args)?;

    // Build presets map from CLI args
    let presets: HashMap<String, String> = args.preset.iter().cloned().collect();
    if !presets.is_empty() {
        info!("Registered presets:");
        for (name, cmd) in &presets {
            info!(
                "  {} → {}",
                bootstrap::escape_ctl(name),
                bootstrap::escape_ctl(cmd)
            );
            if !bootstrap::preset_command(cmd).found {
                log::warn!(
                    "preset '{}': no program found for '{}', so its sessions will not start",
                    bootstrap::escape_ctl(name),
                    bootstrap::escape_ctl(cmd)
                );
            }
        }
    }

    let config = build_config(
        &args,
        (cols, rows),
        tls_config,
        http_basic_auth.clone(),
        presets,
    );

    // Create streaming server
    let mut addr = format!("{}:{}", args.host, args.port);
    // ST-028: normalize the address once — an IP-literal host (including
    // the unbracketed IPv6 spellings `ToSocketAddrs` accepts) prints as a
    // `SocketAddr`, whose Display brackets IPv6 (`ws://[::1]:18112`), so
    // every banner and log line prints a URL a parser can actually use.
    // A host that is not an IP literal (localhost) stays as written.
    if let Some((host, port)) = addr.rsplit_once(':') {
        if let (Ok(ip), Ok(port)) = (
            host.trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>(),
            port.parse::<u16>(),
        ) {
            addr = std::net::SocketAddr::new(ip, port).to_string();
        }
    }
    info!(
        "Creating streaming server on {}",
        bootstrap::escape_ctl(&addr)
    );

    enforce_bind_security(&args, &addr, http_basic_auth.is_some(), use_tls)?;
    // ST-023: bind once during bootstrap and serve that listener. For an
    // ephemeral port the banner then names the port the server listens on.
    let listener = preflight_bind(&addr)?;
    if args.port == 0 {
        let bound = listener
            .local_addr()
            .context("the bootstrap listener has no local address")?;
        anyhow::ensure!(
            bound.port() != 0,
            "the OS assigned no port when binding {addr}"
        );
        info!("Ephemeral port bound at {}", bound);
        addr = bound.to_string();
    }
    if args.enable_system_stats {
        info!(
            "System stats enabled (interval: {}s)",
            args.system_stats_interval
        );
    }

    let restart_shell = args.macro_file.is_none() && !args.no_restart_shell;

    if let Some(socket) = args.mux_socket.clone() {
        return run_mux_mode(socket, addr, config, theme, &args, listener).await;
    }

    let (factory, streaming_server) =
        assemble_server(&args, &run_mode, &theme, &addr, config, restart_shell);

    // Check if we should play back a macro or run a shell
    let mut playback = None;
    if let RunMode::Macro {
        macro_data,
        pty_session: macro_pty,
    } = &run_mode
    {
        playback = Some(start_macro_playback(
            &args,
            macro_data,
            macro_pty,
            &streaming_server,
        )?);
    } else {
        // Shell mode: create the "default" session via factory
        info!("Creating default session via factory");
        let default_params =
            par_term_emu_core_rust::streaming::ConnectionParams::from_query(&HashMap::new());
        streaming_server
            .resolve_session(&default_params)
            .context("Failed to create default session")?;
        info!("Default session created successfully");
    }

    // Print startup information
    print_startup_banner(
        &args,
        &theme,
        &addr,
        cols,
        rows,
        use_tls,
        http_basic_auth.is_some(),
    );

    let served = serve_until_ctrl_c(
        streaming_server,
        &run_mode,
        playback,
        factory.as_ref(),
        &args,
        listener,
    )
    .await;
    // Flush the final metrics window while the process's async runtime is
    // still alive: the guard's drop-flush can lose the race with runtime
    // teardown and silently drop it (the short-lived-smoke report).
    if let Some(guard) = &_otel_guard {
        guard.shutdown();
    }
    served
}

/// Run the self-update check on a background thread every
/// `--update-interval`.
fn spawn_auto_updater(args: &Args) -> Result<()> {
    let interval = args.update_interval;
    let label = args.launchd_label.clone();
    std::thread::Builder::new()
        .name("streamer-updater".into())
        .spawn(move || loop {
            if let Err(err) = run_self_update(false, &label) {
                eprintln!("streamer auto-update: {err}");
            }
            std::thread::sleep(Duration::from_secs(interval.seconds()));
        })?;
    Ok(())
}

/// `--download-frontend`: fetch the web frontend and print how to serve it.
async fn download_frontend_and_report(args: &Args) -> Result<()> {
    println!("par-term-streamer v{}", env!("CARGO_PKG_VERSION"));
    println!("Downloading web frontend...\n");

    frontend_download::download_frontend(
        &args.frontend_version,
        &args.web_root,
        args.force_web_download,
    )
    .await?;

    println!("\nTo run the server with the downloaded frontend:");
    println!(
        "  par-term-streamer --enable-http --web-root {}",
        bootstrap::escape_ctl(&args.web_root)
    );
    Ok(())
}

fn init_logging(verbose: bool) {
    let log_level = if verbose {
        tracing::Level::DEBUG
    } else {
        tracing::Level::INFO
    };

    tracing_subscriber::fmt()
        .with_max_level(log_level)
        .with_target(false)
        .with_thread_ids(false)
        .init();
}

/// CSP allowlist origins (card 01a1d798): each must be the strict
/// https://host[:port] form; anything else refuses to start naming the
/// value, before any listener exists.
fn validate_csp_connect_origins(args: &Args) {
    if let Some(origins) = &args.csp_connect_origins {
        for origin in origins {
            if let Err(why) =
                par_term_emu_core_rust::streaming::server::validate_csp_connect_origin(origin)
            {
                eprintln!("par-term-streamer: {why}");
                std::process::exit(2);
            }
        }
    }
}

/// Refuse `*` where it would end the HTTP server; elsewhere it only matches
/// nothing, and the server has always started.
fn validate_allowed_origins(args: &Args) {
    use par_term_emu_core_rust::streaming::server::normalize_origin;
    let entries = || args.allowed_origins.iter().flatten();
    for entry in entries().filter(|e| *e != "*" && *e != "null") {
        if normalize_origin(entry).is_none() {
            log::warn!(
                "--allowed-origins '{}' is not a scheme://host[:port] origin; \
                 no browser origin matches it",
                bootstrap::escape_ctl(entry)
            );
        }
    }
    if !entries().any(|o| o == "*") {
        return;
    }
    if args.enable_http {
        eprintln!(
            "par-term-streamer: invalid value '*' for --allowed-origins \
             (PAR_TERM_ALLOWED_ORIGINS): name each origin, e.g. https://app.example.com"
        );
        std::process::exit(2);
    }
    log::warn!("--allowed-origins '*' matches no origin; name each one");
}

/// OpenTelemetry metrics (kanban 01a18331): installs the global meter
/// provider when --otel-enabled / PAR_TERM_STREAMER_OTEL_ENABLED is set;
/// otherwise zero OTLP exports. The returned guard must live for the whole
/// process — it holds the provider and flushes on drop.
fn init_otel(args: &Args) -> Option<par_term_emu_core_rust::streaming::metrics::OtelGuard> {
    let otel_protocol =
        par_term_emu_core_rust::streaming::metrics::OtelProtocol::parse(&args.otel_protocol)
            .unwrap_or_else(|| {
                eprintln!(
                    "par-term-streamer: invalid --otel-protocol '{}' (expected grpc|http)",
                    bootstrap::escape_ctl(&args.otel_protocol)
                );
                std::process::exit(2);
            });
    let otel_headers =
        par_term_emu_core_rust::streaming::metrics::parse_otlp_headers(&args.otel_headers);
    let guard = par_term_emu_core_rust::streaming::metrics::init(
        args.otel_enabled,
        otel_protocol,
        &args.otel_endpoint,
        otel_headers,
        &args.otel_service_name,
    );
    if guard.is_some() {
        info!(
            "OpenTelemetry OTLP metrics enabled ({})",
            args.otel_endpoint
        );
    }
    guard
}

/// Build the streaming server for the run mode — shell mode gets a session
/// factory wired back to the server, macro mode a single session over the
/// macro PTY's terminal.
fn assemble_server(
    args: &Args,
    run_mode: &RunMode,
    theme: &Theme,
    addr: &str,
    config: StreamingConfig,
    restart_shell: bool,
) -> (Option<Arc<BinarySessionFactory>>, Arc<StreamingServer>) {
    let (factory, mut streaming_server) = match run_mode {
        RunMode::Shell => {
            // Multi-session mode with factory
            let factory = Arc::new(BinarySessionFactory::new(
                args.shell.clone(),
                args.scrollback,
                Some(theme.clone()),
                restart_shell,
            ));
            let server = StreamingServer::with_factory(
                addr.to_string(),
                config,
                Arc::clone(&factory) as Arc<dyn SessionFactory>,
            );
            (Some(factory), server)
        }
        RunMode::Macro { pty_session, .. } => {
            // Macro mode - single-session backward compatible
            let terminal = {
                let ps = pty_session.lock();
                ps.terminal()
            };
            (
                None,
                StreamingServer::with_config(terminal, addr.to_string(), config),
            )
        }
    };

    // Set theme on streaming server
    streaming_server.set_theme(theme.to_protocol());

    let streaming_server = Arc::new(streaming_server);

    // Wire factory's server reference (needed for per-session event broadcasting)
    if let Some(ref factory) = factory {
        factory.set_streaming_server(Arc::clone(&streaming_server));
    }
    (factory, streaming_server)
}

/// Terminal size, held to the client limits: a terminal with no columns or
/// rows cannot run, and viewers refuse an oversized one.
fn resolve_size(args: &Args, recorded: Option<(usize, usize)>) -> (u16, u16) {
    use par_term_emu_core_rust::streaming::server::{MAX_COLS, MAX_ROWS, MIN_COLS, MIN_ROWS};
    let (cols, rows) = requested_size(args, recorded);
    let held = (
        cols.clamp(MIN_COLS, MAX_COLS),
        rows.clamp(MIN_ROWS, MAX_ROWS),
    );
    if held != (cols, rows) {
        log::warn!(
            "Terminal size {cols}x{rows} is outside {MIN_COLS}x{MIN_ROWS} to \
             {MAX_COLS}x{MAX_ROWS}; using {}x{}",
            held.0,
            held.1
        );
    }
    held
}

/// Priority: `--use-tty-size` > `--size` > `--cols`/`--rows` > the size a
/// macro was recorded at.
fn requested_size(args: &Args, recorded: Option<(usize, usize)>) -> (u16, u16) {
    if !args.use_tty_size {
        if let Some(size) = args.size {
            return size;
        }
        if args.cols.is_none() && args.rows.is_none() {
            if let Some((cols, rows)) = recorded {
                let held = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
                return (held(cols), held(rows));
            }
        }
        return (args.cols.unwrap_or(80), args.rows.unwrap_or(24));
    }
    match cli::get_tty_size() {
        Some(size) => {
            info!("Using TTY size: {}x{}", size.0, size.1);
            size
        }
        None => {
            eprintln!("Warning: Could not get TTY size, using defaults (80x24)");
            (80, 24)
        }
    }
}

/// TLS configuration from `--tls-pem` or `--tls-cert`/`--tls-key`, if given.
/// The loaded pair is validated eagerly (ST-024): a key rustls cannot pair
/// with the certificate must fail here, before any banner or listener,
/// instead of stranding a live process with no TLS listener.
fn load_tls(args: &Args) -> Result<Option<TlsConfig>> {
    let tls = if let Some(pem_path) = &args.tls_pem {
        info!(
            "Loading TLS from PEM file: {}",
            bootstrap::escape_ctl(pem_path)
        );
        Some(TlsConfig::from_pem(pem_path).context("Failed to load TLS PEM file")?)
    } else if let (Some(cert_path), Some(key_path)) = (&args.tls_cert, &args.tls_key) {
        info!(
            "Loading TLS from cert: {}, key: {}",
            bootstrap::escape_ctl(cert_path),
            bootstrap::escape_ctl(key_path)
        );
        Some(
            TlsConfig::from_files(cert_path, key_path)
                .context("Failed to load TLS certificate/key")?,
        )
    } else {
        None
    };
    if let Some(tls) = &tls {
        tls.validate()
            .context("Failed to load TLS certificate/key")?;
    }
    Ok(tls)
}

/// The streaming server configuration for these CLI arguments.
fn build_config(
    args: &Args,
    (cols, rows): (u16, u16),
    tls: Option<TlsConfig>,
    http_basic_auth: Option<HttpBasicAuthConfig>,
    presets: HashMap<String, String>,
) -> StreamingConfig {
    StreamingConfig {
        max_clients: args.max_clients,
        send_initial_screen: true,
        keepalive_interval: args.keepalive,
        // Audit SEC-001: fail closed — clients connect read-only unless the
        // operator passes --read-write. Macro playback is always read-only,
        // so a viewer cannot resize or select in the demo every viewer sees.
        default_read_only: !args.read_write || args.macro_file.is_some(),
        enable_http: args.enable_http,
        web_root: args.web_root.clone(),
        initial_cols: cols,
        initial_rows: rows,
        tls,
        http_basic_auth,
        max_sessions: args.max_sessions,
        session_idle_timeout: args.session_idle_timeout,
        presets,
        max_clients_per_session: args.max_clients_per_session,
        input_rate_limit_bytes_per_sec: args.input_rate_limit,
        enable_system_stats: args.enable_system_stats,
        system_stats_interval_secs: args.system_stats_interval,
        api_key: args.api_key.clone(),
        allow_api_key_in_query: args.allow_api_key_in_query,
        allowed_origins: args.allowed_origins.clone(),
        kitty_file_media: args.kitty_file_media,
        allow_pane_create: args.allow_pane_create,
        csp_connect_origins: args.csp_connect_origins.clone(),
        // SEC-002: --allow-legacy-hash must keep working once the library
        // gate defaults to closed, so the CLI opt-in drives the config flag.
        allow_legacy_password_hashes: args.allow_legacy_hash,
    }
}

/// Fail startup when the listen address cannot be bound, before the session
/// and the ready banner exist: a busy port, a privileged port or an
/// unresolvable host must not leave a running process with a shell and no
/// listener (ST-021). The server serves the returned listener.
fn preflight_bind(addr: &str) -> Result<std::net::TcpListener> {
    std::net::TcpListener::bind(addr).with_context(|| format!("failed to bind {addr}"))
}

/// Startup gate for the two ways a non-loopback bind goes wrong:
///
/// - SEC-002: no authentication at all — anyone who can reach the port gets
///   an interactive shell. Refused unless `--allow-unauthenticated` is
///   passed; the banner stays for the explicit-opt-in case.
/// - SEC-001: authentication configured but TLS off — the API key and/or
///   Basic Auth password cross the network in cleartext on every request.
///   Refused unless `--allow-cleartext-auth` is passed.
///
/// The loopback default (and any loopback host) never trips either gate.
/// Error messages name the fix and never echo credentials.
fn enforce_bind_security(
    args: &Args,
    addr: &str,
    http_basic_auth: bool,
    use_tls: bool,
) -> Result<()> {
    if bootstrap::is_loopback_host(&args.host) {
        return Ok(());
    }
    let addr = &bootstrap::escape_ctl(addr);
    let authenticated = args.api_key.is_some() || http_basic_auth;
    if !authenticated {
        eprintln!();
        eprintln!("!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!");
        eprintln!(
            "!!  SECURITY WARNING: binding {} WITHOUT AUTHENTICATION       !!",
            addr
        );
        eprintln!("!!  The standalone streamer exposes an interactive shell over !!");
        eprintln!("!!  WebSocket. Anyone who can reach this port gets full shell !!");
        eprintln!("!!  access with your privileges.                              !!");
        eprintln!("!!  Fix one of:                                               !!");
        eprintln!("!!    - bind loopback:  --host 127.0.0.1  (the default)       !!");
        eprintln!("!!    - add an API key: --api-key <secret>                    !!");
        eprintln!("!!    - add HTTP Basic: --http-user <user> --http-password ... !!");
        eprintln!("!!    - accept the risk: --allow-unauthenticated              !!");
        eprintln!("!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!");
        eprintln!();
        if args.allow_unauthenticated {
            return Ok(());
        }
        anyhow::bail!(
            "refusing to start: {addr} is not loopback and no authentication is configured, \
             which would expose an interactive shell to anyone who can reach the port. Bind \
             loopback (--host 127.0.0.1), configure --api-key or HTTP Basic Auth, or pass \
             --allow-unauthenticated (PAR_TERM_ALLOW_UNAUTHENTICATED) to accept the risk"
        );
    }
    if !use_tls {
        eprintln!();
        eprintln!("!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!");
        eprintln!(
            "!!  SECURITY WARNING: credentials on {} in CLEARTEXT       !!",
            addr
        );
        eprintln!("!!  Auth is configured but TLS is off, so the API key and/or  !!");
        eprintln!("!!  Basic Auth password cross the network unencrypted on      !!");
        eprintln!("!!  every request, readable by anyone on the network path.    !!");
        eprintln!("!!  Fix one of:                                               !!");
        eprintln!("!!    - enable TLS: --tls-pem <combined.pem>                  !!");
        eprintln!("!!    - enable TLS: --tls-cert <cert> --tls-key <key>         !!");
        eprintln!("!!    - accept the risk: --allow-cleartext-auth                !!");
        eprintln!("!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!");
        eprintln!();
        if !args.allow_cleartext_auth {
            anyhow::bail!(
                "refusing to start: authentication is configured but TLS is off and {addr} is \
                 not loopback, so the credentials would cross the network in cleartext. Enable \
                 TLS (--tls-pem, or --tls-cert/--tls-key) or pass --allow-cleartext-auth \
                 (PAR_TERM_ALLOW_CLEARTEXT_AUTH) to accept the risk"
            );
        }
    }
    Ok(())
}

/// Load the macro file, start the shell it plays into with its output going
/// to the default session, and start the playback task. After the last event
/// without `--macro-loop` the shell and the server stay up. The caller aborts
/// the returned task at shutdown.
fn start_macro_playback(
    args: &Args,
    macro_data: &Macro,
    macro_pty: &Arc<Mutex<PtySession>>,
    streaming_server: &StreamingServer,
) -> Result<(Arc<OutputProducer>, tokio::task::JoinHandle<()>)> {
    let session = streaming_server
        .get_session("default")
        .context("the streaming server has no default session")?;
    let producer = session.output_producer();

    let macro_data = macro_data.clone();
    info!("Macro loaded: {}", bootstrap::escape_ctl(&macro_data.name));
    if let Some(desc) = &macro_data.description {
        info!("Description: {}", bootstrap::escape_ctl(desc));
    }
    info!("Events: {}", macro_data.events.len());
    info!("Speed: {}x", args.macro_speed);
    if args.macro_loop {
        info!("Loop: enabled");
    }

    // The keys need a process to go to.
    // Playback writes through these handles, so it never holds the session
    // lock that resizing, monitoring and shutdown need.
    let (input, terminal) = {
        let mut pty = macro_pty.lock();
        bootstrap::forward_output(&mut pty, &producer);
        match &args.shell {
            Some(shell) => pty.spawn(shell, &[]),
            None => pty.spawn_shell(),
        }
        .context("Failed to start the shell for macro playback")?;
        let input = pty
            .input_handle()
            .context("the macro shell takes no input")?;
        (input, pty.terminal())
    };

    // Spawn macro playback task
    let macro_speed = args.macro_speed;
    let macro_loop = args.macro_loop;
    let playback = tokio::spawn(async move {
        loop {
            let mut playback = MacroPlayback::with_speed(macro_data.clone(), macro_speed);
            info!(
                "Starting macro playback: {}",
                bootstrap::escape_ctl(playback.name())
            );

            // A delay runs from here: the previous event, or the start.
            let mut previous = time::Instant::now();
            while !playback.is_finished() {
                if let Some(event) = playback.next_event() {
                    match event {
                        MacroEvent::KeyPress { key, .. } => {
                            // Encode against the pane's live modes (DECCKM,
                            // kitty flags) and write to the PTY.
                            let bytes = KeyParser::encode_key(&key, &terminal.read());
                            // The write waits for as long as the program does
                            // not read, so it runs off the runtime.
                            let input = input.clone();
                            let written =
                                tokio::task::spawn_blocking(move || input.write(&bytes)).await;
                            if !matches!(written, Ok(Ok(()))) {
                                info!("Macro playback stopped: the shell takes no more input");
                                return;
                            }
                        }
                        MacroEvent::Delay { duration, .. } => {
                            // `next_event` has already held the event back
                            // until its timestamp: wait only what remains.
                            let delay =
                                Duration::from_millis((duration as f64 / macro_speed) as u64);
                            time::sleep(delay.saturating_sub(previous.elapsed())).await;
                        }
                        MacroEvent::Screenshot { label, .. } => {
                            if let Some(label) = label {
                                info!("Screenshot trigger: {}", bootstrap::escape_ctl(&label));
                            } else {
                                info!("Screenshot trigger");
                            }
                        }
                    }
                    previous = time::Instant::now();
                } else {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }

            info!("Macro playback finished");
            if !macro_loop {
                break;
            }
            info!("Restarting macro playback (loop enabled)");
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    });

    Ok((producer, playback))
}

/// Print the startup banner: endpoints, auth state, terminal and theme
/// settings, presets, and the active run mode.
fn print_startup_banner(
    args: &Args,
    theme: &Theme,
    addr: &str,
    cols: u16,
    rows: u16,
    use_tls: bool,
    http_basic_auth_enabled: bool,
) {
    let http_scheme = if use_tls { "https" } else { "http" };
    let ws_scheme = if use_tls { "wss" } else { "ws" };
    let esc = bootstrap::escape_ctl;
    let addr = &esc(addr);

    println!("\n{}", "=".repeat(60));
    println!("  Terminal Streaming Server");
    if use_tls {
        println!("  (TLS/SSL ENABLED)");
    }
    println!("{}", "=".repeat(60));

    if args.enable_http {
        println!("\n  HTTP Server: {}://{}", http_scheme, addr);
        println!("  WebSocket URL: {}://{}/ws", ws_scheme, addr);
        println!("  Web Root: {}", esc(&args.web_root));
    } else {
        println!("\n  WebSocket URL: {}://{}", ws_scheme, addr);
    }

    // WebSocket API key authentication
    if let Some(api_key) = &args.api_key {
        println!("\n  WebSocket Auth: ENABLED (API Key)");
        println!("  API Key: {}", "*".repeat(api_key.len().min(8)));
        println!("\n  Connect with:");
        println!("    - Header: Authorization: Bearer <api-key>");
        println!("    - Header: X-API-Key: <api-key>");
        if args.allow_api_key_in_query {
            if args.enable_http {
                println!("    - URL: {}://{}/ws?api_key=<api-key>", ws_scheme, addr);
            } else {
                println!("    - URL: {}://{}?api_key=<api-key>", ws_scheme, addr);
            }
        }
    } else {
        println!("\n  WebSocket Auth: DISABLED");
        if args.enable_http {
            println!("  WebSocket: {}://{}/ws", ws_scheme, addr);
        } else {
            println!("  Connect to: {}://{}", ws_scheme, addr);
        }
    }

    // HTTP Basic Authentication
    if http_basic_auth_enabled {
        println!("\n  HTTP Basic Auth: ENABLED");
    } else if args.enable_http {
        println!("\n  HTTP Basic Auth: DISABLED (no password protection)");
    }

    println!("\n  Theme: {}", theme.name);
    println!("  Terminal: {}x{}", cols, rows);
    println!("  Max clients: {}", args.max_clients);
    println!("  Max sessions: {}", args.max_sessions);
    if args.session_idle_timeout > 0 {
        println!("  Session idle timeout: {}s", args.session_idle_timeout);
    } else {
        println!("  Session idle timeout: disabled");
    }

    if !args.preset.is_empty() {
        println!("\n  Presets:");
        for (name, cmd) in &args.preset {
            println!("    {} → {}", esc(name), esc(cmd));
        }
    }

    if let Some(macro_file) = &args.macro_file {
        println!("\n  Mode: MACRO PLAYBACK");
        println!("  Macro file: {}", esc(macro_file));
        println!("  Speed: {}x", args.macro_speed);
        println!(
            "  Loop: {}",
            if args.macro_loop {
                "enabled"
            } else {
                "disabled"
            }
        );
    } else {
        println!("\n  Mode: INTERACTIVE SHELL (multi-session)");
        if let Some(command) = &args.command {
            println!("  Initial command: {}", esc(command));
        }
        println!(
            "  Shell restart: {}",
            if args.no_restart_shell {
                "disabled"
            } else {
                "enabled (default)"
            }
        );
        if args.enable_http {
            println!("  Sessions endpoint: {}://{}/sessions", http_scheme, addr);
        }
    }

    println!("\n{}", "=".repeat(60));
    println!("\nPress Ctrl+C to stop the server\n");
}

/// Start the streaming server, serve until CTRL+C (in macro mode, also until
/// the macro's shell exits), then tear everything down: server shutdown,
/// factory session teardown, macro PTY exit, and server-task cancellation.
async fn serve_until_ctrl_c(
    streaming_server: Arc<StreamingServer>,
    run_mode: &RunMode,
    playback: Option<(Arc<OutputProducer>, tokio::task::JoinHandle<()>)>,
    factory: Option<&Arc<BinarySessionFactory>>,
    args: &Args,
    listener: std::net::TcpListener,
) -> Result<()> {
    let mut server_handle = spawn_server_task(
        Arc::clone(&streaming_server),
        listener,
        stats_interval(args),
    );

    let (producer, playback) = playback.unzip();
    let served = if let RunMode::Macro {
        pty_session: macro_pty,
        ..
    } = run_mode
    {
        // Macro mode: run the event loop (resize handling, PTY monitoring)
        match producer {
            Some(producer) => {
                let macro_mode = run_macro_mode(
                    Arc::clone(macro_pty),
                    Arc::clone(&streaming_server),
                    producer,
                    args.shell.clone(),
                );
                while_serving(&mut server_handle, macro_mode).await
            }
            None => Err(anyhow::anyhow!("macro mode has no output producer")),
        }
    } else {
        // Shell mode: factory handles per-session resize, PTY monitoring, and event polling.
        // Send initial command to default session if specified. It takes the
        // session's input queue, so it is ordered with client input and never
        // blocks a runtime worker on the PTY writer.
        if let Some(command) = &args.command {
            let server = Arc::clone(&streaming_server);
            let command = command.clone();
            tokio::spawn(async move {
                // Wait 1 second for shell prompt to settle
                time::sleep(Duration::from_secs(1)).await;
                info!(
                    "Sending initial command: {}",
                    bootstrap::escape_ctl(&command)
                );
                match server.get_session("default") {
                    Some(session) => session.send_input(format!("{command}\n").into_bytes()),
                    None => error!("Failed to send initial command: no default session"),
                }
            });
        }

        // Wait for SIGINT or SIGTERM (service-manager stop), ignoring
        // SIGHUP/SIGUSR1/SIGUSR2 while serving (ST-025).
        while_serving(&mut server_handle, wait_for_shutdown_signal()).await
    };

    stop_server(&streaming_server, server_handle, || {
        if let Some(playback) = playback {
            playback.abort();
        }

        // Teardown all factory sessions
        if let Some(factory) = factory {
            factory.teardown_all();
        }

        // Stop macro mode PTY. The kill also releases a playback write that
        // is still waiting, which dropping the runtime would wait for.
        if let RunMode::Macro { pty_session, .. } = run_mode {
            bootstrap::end_processes(std::slice::from_ref(pty_session));
        }
    })
    .await;

    info!("Goodbye!");

    served
}

#[cfg(test)]
mod serving_tests {
    use super::*;

    #[tokio::test]
    async fn a_failed_server_task_ends_the_wait_with_its_error() {
        let mut server = tokio::spawn(async { anyhow::bail!("no listener") });
        let error = while_serving(&mut server, std::future::pending())
            .await
            .expect_err("the server failed");
        assert_eq!(error.to_string(), "no listener");
    }
}

#[cfg(test)]
mod size_tests {
    use super::*;

    /// Viewers refuse a size above the client limit, so the server must not
    /// start a terminal that large.
    #[test]
    fn a_startup_size_is_held_to_the_client_limit() {
        let size = |args: &[&str]| resolve_size(&Args::parse_from(args), None);
        assert_eq!(size(&["s", "--size", "65535x65535"]), (1000, 500));
        assert_eq!(size(&["s", "--cols", "1001", "--rows", "501"]), (1000, 500));
        assert_eq!(size(&["s", "--size", "1000x500"]), (1000, 500));
    }
}
