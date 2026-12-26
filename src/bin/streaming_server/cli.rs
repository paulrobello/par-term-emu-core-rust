//! CLI definition for the standalone streaming server (ARC-005 split).
//!
//! Clap argument surface, value parsers, and TTY size detection. All options
//! can also be set via environment variables with the `PAR_TERM_` prefix.

use anyhow::Result;
use clap::Parser;
use par_term_emu_core_rust::graphics::kitty::FileMediaMode;

use crate::theme::Theme;

/// Get the current terminal size from the TTY
#[cfg(unix)]
pub fn get_tty_size() -> Option<(u16, u16)> {
    use std::io::IsTerminal;
    use std::os::unix::io::AsRawFd;

    let stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return None;
    }

    // SAFETY: `winsize` is plain integers, so all-zero is a valid value;
    // TIOCGWINSZ writes exactly one `winsize` through the pointer, and `fd`
    // is stdout's descriptor, open for the whole call.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        let fd = stdout.as_raw_fd();
        if libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            Some((ws.ws_col, ws.ws_row))
        } else {
            None
        }
    }
}

/// Get the current terminal size from the TTY (Windows stub)
#[cfg(not(unix))]
pub fn get_tty_size() -> Option<(u16, u16)> {
    // On Windows, we could use GetConsoleScreenBufferInfo, but for simplicity
    // we return None and let the caller use defaults
    None
}

/// Parse terminal size from "COLSxROWS" format (e.g., "120x40")
fn parse_size(s: &str) -> Result<(u16, u16), String> {
    let parts: Vec<&str> = s.split('x').collect();
    if parts.len() != 2 {
        return Err(format!(
            "Invalid size format '{}'. Expected COLSxROWS (e.g., 120x40)",
            s
        ));
    }
    let cols = parts[0]
        .parse::<u16>()
        .map_err(|_| format!("Invalid columns value: {}", parts[0]))?;
    let rows = parts[1]
        .parse::<u16>()
        .map_err(|_| format!("Invalid rows value: {}", parts[1]))?;
    if cols == 0 || rows == 0 {
        return Err("Columns and rows must be greater than 0".to_string());
    }
    Ok((cols, rows))
}

/// Parse a preset in "name=command" format
fn parse_preset(s: &str) -> Result<(String, String), String> {
    let pos = s
        .find('=')
        .ok_or_else(|| format!("Invalid preset format '{}'. Expected name=command", s))?;
    let name = s[..pos].to_string();
    let command = s[pos + 1..].to_string();
    if name.is_empty() {
        return Err("Preset name cannot be empty".to_string());
    }
    if command.is_empty() {
        return Err(format!("Preset '{}' command cannot be empty", name));
    }
    Ok((name, command))
}

/// Parse a Kitty file-media mode name (same vocabulary as the Python binding's
/// `kitty_file_media` config: off | temp_only | all)
fn parse_file_media(s: &str) -> Result<FileMediaMode, String> {
    FileMediaMode::from_name(s).ok_or_else(|| {
        format!(
            "Invalid kitty file media '{}'. Expected off, temp_only, or all",
            s
        )
    })
}

/// Parse the macro playback multiplier (ST-029): a zero, negative, or
/// non-finite value is a divide-by-zero or a never-advancing playback, so
/// it is rejected at parse time with the accepted range in the message.
fn parse_macro_speed(s: &str) -> Result<f64, String> {
    let value: f64 = s
        .parse()
        .map_err(|_| format!("invalid value '{}': not a number", s))?;
    if !value.is_finite() || value <= 0.0 {
        return Err("expected a finite number greater than 0".to_string());
    }
    Ok(value)
}

/// Command line arguments
#[derive(Parser, Debug)]
#[command(name = "par-term-streamer")]
#[command(version, about = "Terminal streaming server with WebSocket support")]
pub struct Args {
    /// Report the latest release without changing the installation.
    #[arg(long, conflicts_with = "self_update")]
    pub check_update: bool,
    /// Install the latest release and restart this server.
    #[arg(long)]
    pub self_update: bool,
    /// Automatically install updates at startup and on the configured interval.
    #[arg(long, env = "PAR_TERM_AUTO_UPDATE")]
    pub auto_update: bool,
    /// Automatic update cadence: hourly, daily, or weekly.
    #[arg(long, default_value = "daily", env = "PAR_TERM_UPDATE_INTERVAL")]
    pub update_interval: par_term_emu_core::self_update::Interval,
    /// launchd job label used when restarting a managed streamer.
    #[arg(
        long,
        default_value = "net.pardev.pardeck.streamer",
        env = "PAR_TERM_LAUNCHD_LABEL"
    )]
    pub launchd_label: String,
    /// Host address to bind to
    #[arg(long, default_value = "127.0.0.1", env = "PAR_TERM_HOST")]
    pub host: String,

    /// Port to bind to
    #[arg(long, short = 'p', default_value = "8099", env = "PAR_TERM_PORT")]
    pub port: u16,

    /// Terminal size in COLSxROWS format (e.g., 120x40)
    /// Overrides --cols and --rows if specified
    #[arg(long, short = 's', value_parser = parse_size, env = "PAR_TERM_SIZE")]
    pub size: Option<(u16, u16)>,

    /// Terminal columns (width)
    #[arg(
        long,
        env = "PAR_TERM_COLS",
        help = "Terminal columns (width) [default: 80]"
    )]
    pub cols: Option<u16>,

    /// Terminal rows (height)
    #[arg(
        long,
        env = "PAR_TERM_ROWS",
        help = "Terminal rows (height) [default: 24]"
    )]
    pub rows: Option<u16>,

    /// Use current terminal size (from TTY)
    /// Overrides --size, --cols, and --rows if specified
    #[arg(long, env = "PAR_TERM_USE_TTY_SIZE")]
    pub use_tty_size: bool,

    /// Scrollback buffer size (lines)
    #[arg(long, default_value = "10000", env = "PAR_TERM_SCROLLBACK")]
    pub scrollback: usize,

    /// Shell command to run (auto-detect if not specified)
    #[arg(long, env = "PAR_TERM_SHELL")]
    pub shell: Option<String>,

    /// Command to execute after shell starts (sent as input after 1 second delay)
    #[arg(long, short = 'c', env = "PAR_TERM_COMMAND")]
    pub command: Option<String>,

    /// Color theme
    #[arg(
        long,
        default_value = "iterm2-dark",
        value_parser = clap::builder::PossibleValuesParser::new(Theme::available()),
        env = "PAR_TERM_THEME"
    )]
    pub theme: String,

    /// API key for WebSocket authentication (optional)
    /// Clients must provide this via Authorization header or X-API-Key header
    /// Prefer the PAR_TERM_API_KEY environment variable: a CLI argument is
    /// visible in `ps` output and shell history for the server's lifetime.
    #[arg(long, env = "PAR_TERM_API_KEY", hide_env_values = true)]
    pub api_key: Option<String>,

    /// Load the API key from a file so the secret stays out of `ps` output
    /// and shell history for the server's lifetime (the --api-key docstring's
    /// warning). The file's first line is used, trimmed. Mutually exclusive
    /// with --api-key.
    #[arg(
        long,
        conflicts_with = "api_key",
        env = "PAR_TERM_API_KEY_FILE",
        value_name = "PATH"
    )]
    pub api_key_file: Option<String>,

    /// Allow API key authentication via query parameter (?api_key=...).
    /// Disabled by default because query params are logged by proxies and saved in browser history.
    /// Exists for browser WebSocket clients, which cannot set auth headers; the
    /// server logs a warning at startup when it is enabled with an API key.
    #[arg(long, env = "PAR_TERM_ALLOW_API_KEY_IN_QUERY")]
    pub allow_api_key_in_query: bool,

    /// Allow writable clients to create real panes on the backing mux
    /// daemon (pane_create_request → new-window, default shell only).
    /// Fail-closed: refused with pane_create_disabled when off (default);
    /// read-only connections are always refused.
    #[arg(long, env = "PAR_TERM_ALLOW_PANE_CREATE")]
    pub allow_pane_create: bool,

    /// Opt-in HTTPS origins appended to the Content-Security-Policy's
    /// connect-src so a custom web root can fetch public APIs directly.
    /// Comma-separated (or repeat the flag); each value must be the strict
    /// `https://host[:port]` form — anything else is rejected at startup
    /// naming the value. Default off: the ENH-059 policy stays
    /// byte-identical.
    #[arg(
        long,
        value_name = "ORIGIN",
        env = "PAR_TERM_CSP_CONNECT_ORIGINS",
        value_delimiter = ','
    )]
    pub csp_connect_origins: Option<Vec<String>>,

    /// Allow connected clients to send input (keystrokes) to the PTY.
    /// Fail-closed (audit SEC-001): clients connect read-only unless this
    /// flag is passed, so a no-auth loopback server cannot be typed into by
    /// every local user. On shared hosts combine --read-write with
    /// --api-key or HTTP Basic Auth so input stays authenticated. Ignored
    /// with --macro-file: macro viewers are always read-only.
    #[arg(long)]
    pub read_write: bool,

    /// Acknowledge binding a non-loopback host with no authentication
    /// (SEC-002). Without this flag the server refuses to start in that
    /// configuration: anyone who can reach the port gets an interactive
    /// shell with your privileges. Prefer --host 127.0.0.1 (the default),
    /// --api-key, or HTTP Basic Auth over this flag.
    #[arg(long, env = "PAR_TERM_ALLOW_UNAUTHENTICATED")]
    pub allow_unauthenticated: bool,

    /// Acknowledge sending authentication credentials over a non-loopback
    /// cleartext bind (no TLS, SEC-001): the API key and HTTP Basic Auth
    /// password cross the network unencrypted on every request, where any
    /// listener on the path can read them. Without this flag the server
    /// refuses to start in that configuration. Prefer --tls-pem or
    /// --tls-cert/--tls-key over this flag.
    #[arg(long, env = "PAR_TERM_ALLOW_CLEARTEXT_AUTH")]
    pub allow_cleartext_auth: bool,

    /// Allowed browser origins for WebSocket and CORS (SEC-005).
    /// Repeatable, e.g. --allowed-origins https://app.example.com.
    /// When omitted, only non-browser clients and local (loopback) browser
    /// origins are accepted; set this to allow specific remote browser origins.
    #[arg(
        long,
        value_name = "ORIGIN",
        env = "PAR_TERM_ALLOWED_ORIGINS",
        value_delimiter = ','
    )]
    pub allowed_origins: Option<Vec<String>>,

    /// Maximum number of concurrent clients
    #[arg(long, default_value = "100", env = "PAR_TERM_MAX_CLIENTS")]
    pub max_clients: usize,

    /// Keepalive ping interval in seconds (0 to disable)
    #[arg(long, default_value = "30", env = "PAR_TERM_KEEPALIVE")]
    pub keepalive: u64,

    /// Enable verbose logging
    #[arg(long, short = 'v', env = "PAR_TERM_VERBOSE")]
    pub verbose: bool,

    /// Enable HTTP static file serving
    #[arg(long, env = "PAR_TERM_ENABLE_HTTP")]
    pub enable_http: bool,

    /// Web root directory for static files
    #[arg(long, default_value = "./web_term", env = "PAR_TERM_WEB_ROOT")]
    pub web_root: String,

    /// Macro file to play back instead of running a shell
    #[arg(long, env = "PAR_TERM_MACRO_FILE")]
    pub macro_file: Option<String>,

    /// Mirror par-mux panes instead of spawning shells: every session
    /// streams a pane of the daemon on this socket (session id `pane-N`
    /// selects pane N; any other id the daemon's first pane). The daemon
    /// owns the panes, so --shell, --command, --macro-file, --preset and
    /// the pane-geometry flags (--cols/--rows/--size/--scrollback) do not
    /// apply: passing any of them with --mux-socket is a conflict error.
    /// Requires a build with the `mux` feature.
    #[arg(long, value_name = "PATH", env = "PAR_TERM_MUX_SOCKET", conflicts_with_all = ["macro_file", "shell", "command", "preset", "size", "cols", "rows", "scrollback"])]
    pub mux_socket: Option<std::path::PathBuf>,

    /// Macro playback speed multiplier (1.0 = normal, 2.0 = 2x speed)
    #[arg(long, default_value = "1.0", env = "PAR_TERM_MACRO_SPEED", value_parser = parse_macro_speed)]
    pub macro_speed: f64,

    /// Loop macro playback continuously
    #[arg(long, env = "PAR_TERM_MACRO_LOOP")]
    pub macro_loop: bool,

    /// Disable automatic shell restart when it exits
    /// By default, the shell is automatically restarted when it exits
    #[arg(long, env = "PAR_TERM_NO_RESTART_SHELL")]
    pub no_restart_shell: bool,

    /// Download prebuilt web frontend from GitHub releases
    /// When specified, downloads and extracts frontend to web-root, then exits
    #[arg(long, env = "PAR_TERM_DOWNLOAD_FRONTEND")]
    pub download_frontend: bool,

    /// Version of web frontend to download (e.g., "0.14.0")
    /// Defaults to "latest" which fetches the most recent release
    #[arg(long, default_value = "latest", env = "PAR_TERM_FRONTEND_VERSION")]
    pub frontend_version: String,

    /// Allow --download-frontend to replace a web root that has no
    /// index.html (i.e. does not look like a previously extracted frontend
    /// bundle). Without this flag such directories are left alone (SEC-007).
    #[arg(long, env = "PAR_TERM_FORCE_WEB_DOWNLOAD")]
    pub force_web_download: bool,

    /// TLS certificate file (PEM format)
    /// Use with --tls-key for separate cert/key files
    #[arg(long, requires = "tls_key", env = "PAR_TERM_TLS_CERT")]
    pub tls_cert: Option<String>,

    /// TLS private key file (PEM format)
    /// Use with --tls-cert for separate cert/key files
    #[arg(long, requires = "tls_cert", env = "PAR_TERM_TLS_KEY")]
    pub tls_key: Option<String>,

    /// Combined TLS PEM file containing both certificate and private key
    /// Alternative to using --tls-cert and --tls-key
    #[arg(long, conflicts_with_all = ["tls_cert", "tls_key"], env = "PAR_TERM_TLS_PEM")]
    pub tls_pem: Option<String>,

    // HTTP Basic Auth options
    /// Username for HTTP Basic Authentication
    #[arg(long, env = "PAR_TERM_HTTP_USER")]
    pub http_user: Option<String>,

    /// File containing password (reads first line)
    /// A line starting with $2a$, $2b$, $2y$, $apr1$, $1$ or {SHA} is treated
    /// as a hash; any other line is a clear text password
    /// Overrides --http-password and --http-password-hash
    /// Preferred over the inline forms: the value stays out of `ps` output
    /// and shell history
    #[arg(long, env = "PAR_TERM_HTTP_PASSWORD_FILE")]
    pub http_password_file: Option<String>,

    /// Password hash for HTTP Basic Authentication (htpasswd format)
    /// Supports: bcrypt ($2y$), apr1 ($apr1$), SHA1 ({SHA}), MD5 crypt ($1$)
    /// bcrypt is recommended: the others are fast hashes, brute-forceable if
    /// the config leaks, and refused at startup unless --allow-legacy-hash
    /// Mutually exclusive with --http-password
    #[arg(
        long,
        env = "PAR_TERM_HTTP_PASSWORD_HASH",
        conflicts_with = "http_password",
        hide_env_values = true
    )]
    pub http_password_hash: Option<String>,

    /// Password for HTTP Basic Authentication (clear text)
    /// Mutually exclusive with --http-password-hash
    /// The value is visible in `ps` output and shell history for the
    /// server's lifetime; prefer --http-password-file or --http-password-hash
    #[arg(
        long,
        env = "PAR_TERM_HTTP_PASSWORD",
        conflicts_with = "http_password_hash",
        hide_env_values = true
    )]
    pub http_password: Option<String>,

    /// Refuse to start unless HTTP Basic Auth uses a bcrypt hash.
    /// Rejects cleartext passwords and legacy {SHA} / $1$ / $apr1$ hashes.
    /// Off by default (cleartext is accepted with a warning).
    #[arg(long, env = "PAR_TERM_REQUIRE_BCRYPT", requires = "http_user")]
    pub require_bcrypt: bool,

    /// Accept a legacy {SHA} (unsalted SHA-1) / $1$ / $apr1$ (MD5-crypt)
    /// HTTP Basic Auth hash. These are refused at startup by default since
    /// they are cheap to brute-force; regenerate with `htpasswd -nB <user>`.
    #[arg(
        long,
        env = "PAR_TERM_ALLOW_LEGACY_HASH",
        requires = "http_user",
        conflicts_with = "require_bcrypt"
    )]
    pub allow_legacy_hash: bool,

    // Multi-session options
    /// Maximum number of concurrent terminal sessions
    #[arg(long, default_value = "10", env = "PAR_TERM_MAX_SESSIONS")]
    pub max_sessions: usize,

    /// Idle session timeout in seconds (0 = never timeout)
    /// Sessions with no connected clients will be reaped after this
    /// duration. Mirror sessions (par-mux) are not governed by this flag:
    /// each ends when its last viewer leaves, or when the mirrored pane's
    /// process dies.
    #[arg(long, default_value = "900", env = "PAR_TERM_SESSION_IDLE_TIMEOUT")]
    pub session_idle_timeout: u64,

    /// Shell presets (can specify multiple: --preset python=python3 --preset node=node)
    /// Clients connect with ?preset=name to use a specific preset
    #[arg(long, value_parser = parse_preset)]
    pub preset: Vec<(String, String)>,

    /// Maximum clients per session (0 = unlimited)
    #[arg(long, default_value = "0", env = "PAR_TERM_MAX_CLIENTS_PER_SESSION")]
    pub max_clients_per_session: usize,

    /// Input rate limit in bytes per second, per client connection (0 = unlimited)
    ///
    /// Default 1 MiB/s: well above human typing and normal pastes (the 256 KiB
    /// paste cap clears in under a second) while bounding runaway clients
    #[arg(long, default_value = "1048576", env = "PAR_TERM_INPUT_RATE_LIMIT")]
    pub input_rate_limit: usize,

    /// Kitty graphics file media (t=f / t=t): off | temp_only | all
    ///
    /// Same vocabulary as StreamingConfig.kitty_file_media; the default
    /// temp_only only loads kitty file transfers from temp directories
    #[arg(
        long,
        default_value = "temp_only",
        env = "PAR_TERM_KITTY_FILE_MEDIA",
        value_parser = parse_file_media
    )]
    pub kitty_file_media: FileMediaMode,

    /// Export OpenTelemetry metrics over OTLP (default off; zero OTLP calls
    /// when off — kanban 01a18331)
    #[arg(long, default_value = "false", env = "PAR_TERM_STREAMER_OTEL_ENABLED")]
    pub otel_enabled: bool,

    /// OTLP gRPC collector endpoint for the metrics exporter
    #[arg(
        long,
        default_value = "http://127.0.0.1:4317",
        env = "PAR_TERM_STREAMER_OTEL_ENDPOINT"
    )]
    pub otel_endpoint: String,

    /// OTLP exporter transport: `grpc` (default) or `http` (protobuf POSTed
    /// to the full endpoint URL — the transport CF-Access-fronted collectors
    /// like par-obs's obs-ingest expose)
    #[arg(long, default_value = "grpc", env = "PAR_TERM_STREAMER_OTEL_PROTOCOL")]
    pub otel_protocol: String,

    /// Newline-separated `Key: Value` headers attached to HTTP OTLP exports
    /// (e.g. CF-Access service-token pairs). Parsed values are never logged.
    #[arg(long, default_value = "", env = "PAR_TERM_STREAMER_OTEL_HEADERS")]
    pub otel_headers: String,

    /// OTel service.name resource attribute for exported metrics
    #[arg(
        long,
        default_value = "par-term-streamer",
        env = "PAR_TERM_STREAMER_OTEL_SERVICE_NAME"
    )]
    pub otel_service_name: String,

    /// Enable system resource statistics collection (CPU, memory, disk, network)
    #[arg(long, env = "PAR_TERM_ENABLE_SYSTEM_STATS")]
    pub enable_system_stats: bool,

    /// System stats collection interval in seconds
    #[arg(long, default_value = "5", env = "PAR_TERM_SYSTEM_STATS_INTERVAL")]
    pub system_stats_interval: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("par-term-streamer").chain(args.iter().copied()))
    }

    #[test]
    fn update_flags_and_daily_default() {
        assert!(parse(&["--check-update"]).unwrap().check_update);
        assert!(parse(&["--self-update"]).unwrap().self_update);
        assert!(parse(&["--check-update", "--self-update"]).is_err());
        let defaults = parse(&[]).unwrap();
        assert!(!defaults.auto_update);
        assert_eq!(defaults.update_interval.seconds(), 86400);
        assert_eq!(defaults.launchd_label, "net.pardev.pardeck.streamer");
        for (text, seconds) in [("hourly", 3600), ("daily", 86400), ("weekly", 604800)] {
            let args = parse(&["--auto-update", "--update-interval", text]).unwrap();
            assert!(args.auto_update);
            assert_eq!(args.update_interval.seconds(), seconds);
        }
        assert!(parse(&["--update-interval", "bad"]).is_err());
    }

    #[test]
    fn kitty_file_media_flag_parses_all_modes() {
        assert!(matches!(
            parse(&["--kitty-file-media", "off"])
                .unwrap()
                .kitty_file_media,
            FileMediaMode::Off
        ));
        assert!(matches!(
            parse(&["--kitty-file-media", "temp_only"])
                .unwrap()
                .kitty_file_media,
            FileMediaMode::TempOnly
        ));
        assert!(matches!(
            parse(&["--kitty-file-media", "all"])
                .unwrap()
                .kitty_file_media,
            FileMediaMode::All
        ));
    }

    #[test]
    fn kitty_file_media_rejects_unknown_mode() {
        assert!(parse(&["--kitty-file-media", "everything"]).is_err());
    }

    #[test]
    fn kitty_file_media_defaults_to_temp_only() {
        assert!(matches!(
            parse(&[]).unwrap().kitty_file_media,
            FileMediaMode::TempOnly
        ));
    }

    #[test]
    fn input_rate_limit_defaults_to_one_mib_per_sec() {
        assert_eq!(parse(&[]).unwrap().input_rate_limit, 1_048_576);
    }

    #[test]
    fn input_rate_limit_zero_still_selects_unlimited() {
        assert_eq!(
            parse(&["--input-rate-limit", "0"])
                .unwrap()
                .input_rate_limit,
            0
        );
    }

    #[test]
    fn read_write_defaults_off_clients_connect_read_only() {
        // Audit SEC-001: fail closed — input requires --read-write.
        assert!(!parse(&[]).unwrap().read_write);
        assert!(parse(&["--read-write"]).unwrap().read_write);
    }

    #[test]
    fn macro_speed_rejects_non_finite_and_nonpositive() {
        for bad in ["inf", "nan", "0", "-0", "-1", "1e999"] {
            assert!(
                parse(&["--macro-speed", bad]).is_err(),
                "{bad} must be refused"
            );
        }
        assert_eq!(parse(&["--macro-speed", "2.5"]).unwrap().macro_speed, 2.5);
    }

    #[test]
    fn mux_socket_conflicts_cover_process_and_geometry_flags() {
        let cases: &[&[&str]] = &[
            &["--mux-socket", "/tmp/x.sock", "--shell", "/bin/sh"],
            &["--mux-socket", "/tmp/x.sock", "--command", "ls"],
            &["--mux-socket", "/tmp/x.sock", "--macro-file", "m.yaml"],
            &["--mux-socket", "/tmp/x.sock", "--preset", "py=python3"],
            &["--mux-socket", "/tmp/x.sock", "--cols", "200"],
            &["--mux-socket", "/tmp/x.sock", "--rows", "50"],
            &["--mux-socket", "/tmp/x.sock", "--size", "200x50"],
            &["--mux-socket", "/tmp/x.sock", "--scrollback", "5"],
        ];
        for case in cases {
            assert!(
                parse(case).is_err(),
                "{case:?} must conflict with --mux-socket"
            );
        }
        assert!(
            parse(&["--mux-socket", "/tmp/x.sock"]).is_ok(),
            "--mux-socket alone parses"
        );
    }

    #[test]
    fn require_bcrypt_requires_http_user() {
        assert!(parse(&["--require-bcrypt"]).is_err());
        assert!(
            parse(&["--http-user", "admin", "--require-bcrypt"])
                .unwrap()
                .require_bcrypt
        );
    }

    #[test]
    fn allow_legacy_hash_requires_http_user_and_excludes_require_bcrypt() {
        assert!(parse(&["--allow-legacy-hash"]).is_err());
        assert!(
            parse(&["--http-user", "admin", "--allow-legacy-hash"])
                .unwrap()
                .allow_legacy_hash
        );
        assert!(parse(&[
            "--http-user",
            "admin",
            "--allow-legacy-hash",
            "--require-bcrypt"
        ])
        .is_err());
    }
}
