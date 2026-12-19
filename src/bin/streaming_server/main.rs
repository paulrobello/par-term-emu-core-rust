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
    streaming::{HttpBasicAuthConfig, SessionFactory, StreamingConfig, StreamingServer, TlsConfig},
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
) -> anyhow::Result<()> {
    use par_term_emu_core_rust::streaming::{
        MuxPaneSelector, MuxSessionFactory, RosterWatcher, TreeWatcher,
    };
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
        socket.display()
    );
    println!(
        "  Sessions mirror panes: ?session=pane-N selects pane %N; any other id the first pane"
    );
    println!("  WebSocket: ws://{addr}{path}");
    println!("\nPress Ctrl+C to stop the server\n");

    let handle = spawn_server_task(Arc::clone(&server));
    wait_for_shutdown_signal().await?;
    info!("Received shutdown signal");
    stop_server(&server, handle, || {}).await;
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
        assert!(msg.contains("in use"), "names the cause: {msg}");
        drop(held);
        preflight_bind(&addr).expect("a freed port binds");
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
}

/// Run the streaming server on a background task until it is aborted.
fn spawn_server_task(server: Arc<StreamingServer>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(e) = server.start().await {
            error!("Streaming server error: {}", e);
        }
    })
}

/// Announce the shutdown to every client, run `teardown`, give clients a
/// moment to receive the shutdown message, then cancel the server task.
async fn stop_server(
    server: &StreamingServer,
    handle: tokio::task::JoinHandle<()>,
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

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = Args::parse();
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

    validate_csp_connect_origins(&args);
    let _otel_guard = init_otel(&args);

    info!("Starting terminal streaming server");
    info!("Version: {}", env!("CARGO_PKG_VERSION"));

    let (cols, rows) = resolve_size(&args);

    // Resolve theme
    let theme = Theme::by_name(&args.theme)
        .ok_or_else(|| anyhow::anyhow!("Unknown theme: {}", args.theme))?;
    info!("Using theme: {}", theme.name);

    // Resolve run mode; macro mode creates its dedicated PTY session here,
    // before any server wiring starts (replaces downstream `expect` panics)
    let run_mode = bootstrap::resolve_run_mode(&args, cols, rows, &theme);

    let tls_config = load_tls(&args)?;
    let use_tls = tls_config.is_some();

    // Resolve HTTP Basic Auth configuration
    let http_basic_auth = bootstrap::resolve_http_basic_auth(&args)?;

    // Build presets map from CLI args
    let presets: HashMap<String, String> = args.preset.iter().cloned().collect();
    if !presets.is_empty() {
        info!("Registered presets:");
        for (name, cmd) in &presets {
            info!("  {} → {}", name, cmd);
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
    let addr = format!("{}:{}", args.host, args.port);
    info!("Creating streaming server on {}", addr);

    enforce_bind_security(&args, &addr, http_basic_auth.is_some(), use_tls)?;
    preflight_bind(&addr)?;
    if args.enable_system_stats {
        info!(
            "System stats enabled (interval: {}s)",
            args.system_stats_interval
        );
    }

    let restart_shell = args.macro_file.is_none() && !args.no_restart_shell;

    if let Some(socket) = args.mux_socket.clone() {
        return run_mux_mode(socket, addr, config, theme, &args).await;
    }

    let (factory, streaming_server) =
        assemble_server(&args, &run_mode, &theme, &addr, config, restart_shell);

    // Check if we should play back a macro or run a shell
    if let RunMode::Macro {
        macro_file,
        pty_session: macro_pty,
    } = &run_mode
    {
        start_macro_playback(&args, macro_file, macro_pty, &streaming_server)?;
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

    let served = serve_until_ctrl_c(streaming_server, &run_mode, factory.as_ref(), &args).await;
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
        args.web_root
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
                    args.otel_protocol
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
                args.enable_system_stats,
                args.system_stats_interval,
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

/// Terminal size. Priority: `--use-tty-size` > `--size` > `--cols`/`--rows`.
fn resolve_size(args: &Args) -> (u16, u16) {
    if !args.use_tty_size {
        return args.size.unwrap_or((args.cols, args.rows));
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
fn load_tls(args: &Args) -> Result<Option<TlsConfig>> {
    if let Some(pem_path) = &args.tls_pem {
        info!("Loading TLS from PEM file: {}", pem_path);
        return Ok(Some(
            TlsConfig::from_pem(pem_path).context("Failed to load TLS PEM file")?,
        ));
    }
    if let (Some(cert_path), Some(key_path)) = (&args.tls_cert, &args.tls_key) {
        info!("Loading TLS from cert: {}, key: {}", cert_path, key_path);
        return Ok(Some(
            TlsConfig::from_files(cert_path, key_path)
                .context("Failed to load TLS certificate/key")?,
        ));
    }
    Ok(None)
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
        // operator passes --read-write. Macro playback stays structurally
        // read-only: it has no PTY writer, so --read-write is a no-op there.
        default_read_only: !args.read_write,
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

/// Fail startup when the listen address cannot be bound. The server task binds
/// after the session and the ready banner exist, so without this check a busy
/// port, a privileged port or an unresolvable host leaves a running process
/// with a shell and no listener (ST-021).
fn preflight_bind(addr: &str) -> Result<()> {
    std::net::TcpListener::bind(addr)
        .map(drop)
        .with_context(|| format!("failed to bind {addr}"))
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

/// Load the macro file, start its playback task against the macro PTY, and
/// forward the PTY's output to the streaming server's default session.
fn start_macro_playback(
    args: &Args,
    macro_file: &str,
    macro_pty: &Arc<Mutex<PtySession>>,
    streaming_server: &StreamingServer,
) -> Result<()> {
    // Get output sender for the callback
    let output_sender = streaming_server.get_output_sender();

    info!("Loading macro file: {}", macro_file);
    let macro_data = Macro::load_yaml(macro_file)
        .context(format!("Failed to load macro file: {}", macro_file))?;

    info!("Macro loaded: {}", macro_data.name);
    if let Some(desc) = &macro_data.description {
        info!("Description: {}", desc);
    }
    info!("Events: {}", macro_data.events.len());
    info!("Speed: {}x", args.macro_speed);
    if args.macro_loop {
        info!("Loop: enabled");
    }

    // Spawn macro playback task
    let pty_session_clone = Arc::clone(macro_pty);
    let output_sender_clone = output_sender.clone();
    let macro_speed = args.macro_speed;
    let macro_loop = args.macro_loop;
    tokio::spawn(async move {
        loop {
            let mut playback = MacroPlayback::with_speed(macro_data.clone(), macro_speed);
            info!("Starting macro playback: {}", playback.name());

            while !playback.is_finished() {
                if let Some(event) = playback.next_event() {
                    match event {
                        MacroEvent::KeyPress { key, .. } => {
                            // Encode against the pane's live modes (DECCKM,
                            // kitty flags) and write to the PTY.
                            let mut session = pty_session_clone.lock();
                            let bytes = {
                                let terminal = session.terminal();
                                let term = terminal.read();
                                KeyParser::encode_key(&key, &term)
                            };
                            session.write(&bytes).ok();
                        }
                        MacroEvent::Delay { duration, .. } => {
                            tokio::time::sleep(Duration::from_millis(
                                (duration as f64 / macro_speed) as u64,
                            ))
                            .await;
                        }
                        MacroEvent::Screenshot { label, .. } => {
                            if let Some(label) = label {
                                info!("Screenshot trigger: {}", label);
                            } else {
                                info!("Screenshot trigger");
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }

            info!("Macro playback finished");
            if !macro_loop {
                break;
            }
            info!("Restarting macro playback (loop enabled)");
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
    });

    // Set up output callback to send PTY output to streaming server
    {
        let mut session = macro_pty.lock();
        session.set_output_callback(Arc::new(move |data| {
            let text = String::from_utf8_lossy(data).to_string();
            let _ = output_sender_clone
                .try_send(par_term_emu_core_rust::streaming::session::OutputChunk::plain(text));
        }));
    }

    Ok(())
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

    println!("\n{}", "=".repeat(60));
    println!("  Terminal Streaming Server");
    if use_tls {
        println!("  (TLS/SSL ENABLED)");
    }
    println!("{}", "=".repeat(60));

    if args.enable_http {
        println!("\n  HTTP Server: {}://{}", http_scheme, addr);
        println!("  WebSocket URL: {}://{}/ws", ws_scheme, addr);
        println!("  Web Root: {}", args.web_root);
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
            println!("    {} → {}", name, cmd);
        }
    }

    if let Some(macro_file) = &args.macro_file {
        println!("\n  Mode: MACRO PLAYBACK");
        println!("  Macro file: {}", macro_file);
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
            println!("  Initial command: {}", command);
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

/// Start the streaming server, serve until CTRL+C (shell mode) or end of
/// macro playback (macro mode), then tear everything down: server shutdown,
/// factory session teardown, macro PTY exit, and server-task cancellation.
async fn serve_until_ctrl_c(
    streaming_server: Arc<StreamingServer>,
    run_mode: &RunMode,
    factory: Option<&Arc<BinarySessionFactory>>,
    args: &Args,
) -> Result<()> {
    let server_handle = spawn_server_task(Arc::clone(&streaming_server));

    if let RunMode::Macro {
        pty_session: macro_pty,
        ..
    } = run_mode
    {
        // Macro mode: run the event loop (resize handling, PTY monitoring)
        run_macro_mode(
            Arc::clone(macro_pty),
            Arc::clone(&streaming_server),
            args.shell.clone(),
        )
        .await?;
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
                info!("Sending initial command: {}", command);
                match server.get_session("default") {
                    Some(session) => session.send_input(format!("{command}\n").into_bytes()),
                    None => error!("Failed to send initial command: no default session"),
                }
            });
        }

        // Wait for SIGINT or SIGTERM (service-manager stop), ignoring
        // SIGHUP/SIGUSR1/SIGUSR2 while serving (ST-025).
        wait_for_shutdown_signal().await?;
        info!("Received shutdown signal");
    }

    stop_server(&streaming_server, server_handle, || {
        // Teardown all factory sessions
        if let Some(factory) = factory {
            let session_ids: Vec<String> = factory.pty_sessions.read().keys().cloned().collect();
            for id in session_ids {
                factory.teardown_session(&id);
            }
        }

        // Stop macro mode PTY
        if let RunMode::Macro { pty_session, .. } = run_mode {
            let session = pty_session.lock();
            if session.is_running() {
                if let Some(writer) = session.get_writer() {
                    let mut w = writer.lock();
                    let _ = w.write_all(b"exit\n");
                    let _ = w.flush();
                }
            }
        }
    })
    .await;

    info!("Goodbye!");

    Ok(())
}
