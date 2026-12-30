//! Python bindings for terminal streaming

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

#[cfg(feature = "streaming")]
use crate::streaming::session::OutputProducer;
#[cfg(feature = "streaming")]
use crate::streaming::{StreamingConfig, StreamingServer, TlsConfig};
#[cfg(feature = "streaming")]
use std::sync::Arc;

#[cfg(feature = "streaming")]
type ResizeReceiver =
    std::sync::Arc<tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<(u16, u16)>>>;

/// Python wrapper for StreamingConfig
#[cfg(feature = "streaming")]
#[pyclass(
    module = "par_term_emu_core_rust._native",
    name = "StreamingConfig",
    from_py_object
)]
pub struct PyStreamingConfig {
    inner: StreamingConfig,
}

#[cfg(feature = "streaming")]
impl Clone for PyStreamingConfig {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

/// An empty key would accept an empty X-API-Key header.
#[cfg(feature = "streaming")]
fn check_api_key(api_key: Option<&str>) -> PyResult<()> {
    if api_key.is_some_and(|key| key.trim().is_empty()) {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "api_key must not be empty; pass None to disable API key auth",
        ));
    }
    Ok(())
}

#[cfg(feature = "streaming")]
#[pymethods]
impl PyStreamingConfig {
    #[new]
    #[pyo3(signature = (max_clients=1000, send_initial_screen=true, keepalive_interval=30, default_read_only=true, initial_cols=0, initial_rows=0, enable_http=false, web_root="./web_term", max_clients_per_session=0, input_rate_limit_bytes_per_sec=1048576, enable_system_stats=false, system_stats_interval_secs=5, api_key=None, allow_api_key_in_query=false, allowed_origins=None, kitty_file_media="temp_only", allow_pane_create=false, csp_connect_origins=None, allow_legacy_password_hashes=false))]
    #[allow(
        clippy::too_many_arguments,
        reason = "Python keyword arguments, one per StreamingConfig field; a struct would change the Python API"
    )]
    fn new(
        max_clients: usize,
        send_initial_screen: bool,
        keepalive_interval: u64,
        default_read_only: bool,
        initial_cols: u16,
        initial_rows: u16,
        enable_http: bool,
        web_root: &str,
        max_clients_per_session: usize,
        input_rate_limit_bytes_per_sec: usize,
        enable_system_stats: bool,
        system_stats_interval_secs: u64,
        api_key: Option<String>,
        allow_api_key_in_query: bool,
        allowed_origins: Option<Vec<String>>,
        kitty_file_media: &str,
        allow_pane_create: bool,
        csp_connect_origins: Option<Vec<String>>,
        allow_legacy_password_hashes: bool,
    ) -> PyResult<Self> {
        check_api_key(api_key.as_deref())?;
        let kitty_file_media = crate::graphics::kitty::FileMediaMode::from_name(kitty_file_media)
            .ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!(
                "Invalid kitty_file_media {:?}: expected \"off\", \"temp_only\", or \"all\"",
                kitty_file_media
            ))
        })?;
        if let Some(origins) = &csp_connect_origins {
            for origin in origins {
                if let Err(why) = crate::streaming::server::validate_csp_connect_origin(origin) {
                    return Err(pyo3::exceptions::PyValueError::new_err(why));
                }
            }
        }
        Ok(Self {
            inner: StreamingConfig {
                max_clients,
                send_initial_screen,
                keepalive_interval,
                default_read_only,
                enable_http,
                web_root: web_root.to_string(),
                initial_cols,
                initial_rows,
                tls: None, // TLS configuration via set_tls_from_files/set_tls_from_pem
                http_basic_auth: None, // HTTP Basic Auth not exposed to Python (use CLI flags instead)
                max_sessions: 10,
                session_idle_timeout: 900,
                presets: std::collections::HashMap::new(),
                max_clients_per_session,
                input_rate_limit_bytes_per_sec,
                enable_system_stats,
                system_stats_interval_secs,
                api_key,
                allow_api_key_in_query,
                allowed_origins,
                kitty_file_media,
                allow_pane_create,
                csp_connect_origins,
                allow_legacy_password_hashes,
            },
        })
    }

    /// An independent copy, credentials and TLS key included.
    fn __copy__(&self) -> Self {
        self.clone()
    }

    /// Same as `__copy__`: the config holds no Python objects.
    fn __deepcopy__(&self, _memo: &Bound<'_, PyAny>) -> Self {
        self.clone()
    }

    /// Pickle support. Refused while an API key or TLS key is set, so a
    /// pickle never carries a credential.
    #[allow(clippy::type_complexity)]
    fn __reduce__<'py>(
        slf: &Bound<'py, Self>,
    ) -> PyResult<(
        Bound<'py, pyo3::types::PyType>,
        Bound<'py, pyo3::types::PyTuple>,
        Bound<'py, pyo3::types::PyDict>,
    )> {
        {
            let this = slf.borrow();
            if this.inner.api_key.is_some()
                || this.inner.tls.is_some()
                || this.inner.http_basic_auth.is_some()
            {
                return Err(pyo3::exceptions::PyTypeError::new_err(
                    "cannot pickle a StreamingConfig that holds credentials; \
                     use copy.copy, or clear api_key and TLS first",
                ));
            }
        }
        // Constructor order.
        let args = [
            "max_clients",
            "send_initial_screen",
            "keepalive_interval",
            "default_read_only",
            "initial_cols",
            "initial_rows",
            "enable_http",
            "web_root",
            "max_clients_per_session",
            "input_rate_limit_bytes_per_sec",
            "enable_system_stats",
            "system_stats_interval_secs",
            "api_key",
            "allow_api_key_in_query",
            "allowed_origins",
            "kitty_file_media",
            "allow_pane_create",
            "csp_connect_origins",
            "allow_legacy_password_hashes",
        ]
        .iter()
        .map(|name| slf.getattr(*name))
        .collect::<PyResult<Vec<_>>>()?;
        let state = pyo3::types::PyDict::new(slf.py());
        for name in ["max_sessions", "session_idle_timeout"] {
            state.set_item(name, slf.getattr(name)?)?;
        }
        Ok((
            slf.get_type(),
            pyo3::types::PyTuple::new(slf.py(), args)?,
            state,
        ))
    }

    /// Restore the fields the constructor does not take.
    fn __setstate__(slf: &Bound<'_, Self>, state: &Bound<'_, pyo3::types::PyDict>) -> PyResult<()> {
        for (name, value) in state.iter() {
            slf.setattr(name.cast::<pyo3::types::PyString>()?, value)?;
        }
        Ok(())
    }

    /// Get the maximum number of clients
    ///
    /// Returns:
    ///     int: Maximum number of simultaneous clients allowed
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.max_clients
    ///     1000
    ///     >>> config.max_clients = 4
    ///     >>> config.max_clients
    ///     4
    #[getter]
    fn max_clients(&self) -> usize {
        self.inner.max_clients
    }

    /// Set the maximum number of clients
    ///
    /// Args:
    ///     max_clients: New maximum number of simultaneous clients
    #[setter]
    fn set_max_clients(&mut self, max_clients: usize) {
        self.inner.max_clients = max_clients;
    }

    /// Get whether to send initial screen
    ///
    /// Returns:
    ///     bool: True if new clients receive the current screen contents
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.send_initial_screen
    ///     True
    ///     >>> config.send_initial_screen = False
    ///     >>> config.send_initial_screen
    ///     False
    #[getter]
    fn send_initial_screen(&self) -> bool {
        self.inner.send_initial_screen
    }

    /// Set whether to send initial screen
    ///
    /// Args:
    ///     send_initial_screen: True to send new clients the current screen
    #[setter]
    fn set_send_initial_screen(&mut self, send_initial_screen: bool) {
        self.inner.send_initial_screen = send_initial_screen;
    }

    /// Get keepalive interval in seconds
    ///
    /// Returns:
    ///     int: Seconds between WebSocket keepalive pings
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.keepalive_interval
    ///     30
    ///     >>> config.keepalive_interval = 60
    ///     >>> config.keepalive_interval
    ///     60
    #[getter]
    fn keepalive_interval(&self) -> u64 {
        self.inner.keepalive_interval
    }

    /// Set keepalive interval in seconds
    ///
    /// Args:
    ///     keepalive_interval: Seconds between WebSocket keepalive pings
    #[setter]
    fn set_keepalive_interval(&mut self, keepalive_interval: u64) {
        self.inner.keepalive_interval = keepalive_interval;
    }

    /// Get whether clients may create panes on the backing mux daemon
    ///
    /// Returns:
    ///     bool: True if writable clients may create panes (default False)
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.allow_pane_create
    ///     False
    ///     >>> config.allow_pane_create = True
    ///     >>> config.allow_pane_create
    ///     True
    #[getter]
    fn allow_pane_create(&self) -> bool {
        self.inner.allow_pane_create
    }

    /// Set whether clients may create panes on the backing mux daemon
    ///
    /// Args:
    ///     allow_pane_create: True to let writable clients create panes
    #[setter]
    fn set_allow_pane_create(&mut self, allow_pane_create: bool) {
        self.inner.allow_pane_create = allow_pane_create;
    }

    /// Get whether legacy htpasswd password hashes are accepted for auth
    ///
    /// Only applies to Rust-configured HTTP Basic Auth (the Python binding
    /// does not expose Basic Auth credentials); bcrypt is always accepted.
    ///
    /// Returns:
    ///     bool: True if {SHA}/$1$/$apr1$ hashes may verify (default False)
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.allow_legacy_password_hashes
    ///     False
    ///     >>> config.allow_legacy_password_hashes = True
    ///     >>> config.allow_legacy_password_hashes
    ///     True
    #[getter]
    fn allow_legacy_password_hashes(&self) -> bool {
        self.inner.allow_legacy_password_hashes
    }

    /// Set whether legacy htpasswd password hashes are accepted for auth
    ///
    /// Args:
    ///     allow_legacy_password_hashes (bool): True to let HTTP Basic Auth
    ///         verify legacy htpasswd hashes ({SHA}, $1$, $apr1$); False
    ///         (the default) refuses them outright. Enabling logs a loud
    ///         deprecation warning on first use; support is scheduled for
    ///         removal two minor releases after the default refusal landed.
    #[setter]
    fn set_allow_legacy_password_hashes(&mut self, allow_legacy_password_hashes: bool) {
        self.inner.allow_legacy_password_hashes = allow_legacy_password_hashes;
    }

    /// Get the opt-in HTTPS origins appended to the CSP's connect-src
    ///
    /// For custom web roots that fetch public APIs directly. Values use the
    /// strict https://host[:port] form and are validated at config time.
    ///
    /// Returns:
    ///     list[str] | None: Origins appended to connect-src (default None)
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.csp_connect_origins is None
    ///     True
    ///     >>> config.csp_connect_origins = ["https://api.zippopotam.us", "https://api.weather.gov"]
    ///     >>> config.csp_connect_origins
    ///     ['https://api.zippopotam.us', 'https://api.weather.gov']
    #[getter]
    fn csp_connect_origins(&self) -> Option<Vec<String>> {
        self.inner.csp_connect_origins.clone()
    }

    /// Set the opt-in HTTPS origins appended to the CSP's connect-src
    ///
    /// Args:
    ///     csp_connect_origins (list[str] | None): HTTPS origins in the
    ///         strict https://host[:port] form; None clears the allowlist.
    ///         Raises ValueError naming any invalid origin.
    #[setter]
    fn set_csp_connect_origins(
        &mut self,
        csp_connect_origins: Option<Vec<String>>,
    ) -> PyResult<()> {
        if let Some(origins) = &csp_connect_origins {
            for origin in origins {
                if let Err(why) = crate::streaming::server::validate_csp_connect_origin(origin) {
                    return Err(pyo3::exceptions::PyValueError::new_err(why));
                }
            }
        }
        self.inner.csp_connect_origins = csp_connect_origins;
        Ok(())
    }

    /// Get default read-only mode
    ///
    /// Returns:
    ///     bool: True if clients start in read-only mode by default.
    ///     Defaults to True (SEC-001): new clients watch until input is
    ///     explicitly enabled with `default_read_only = False`.
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.default_read_only
    ///     True
    ///     >>> config.default_read_only = False
    ///     >>> config.default_read_only
    ///     False
    #[getter]
    fn default_read_only(&self) -> bool {
        self.inner.default_read_only
    }

    /// Set default read-only mode
    ///
    /// Args:
    ///     default_read_only: True for clients to start read-only by default
    #[setter]
    fn set_default_read_only(&mut self, default_read_only: bool) {
        self.inner.default_read_only = default_read_only;
    }

    /// Get initial terminal columns (0 = use terminal's current size)
    ///
    /// Applies only to sessions the server creates itself, so it has no
    /// effect on a `StreamingServer` built around a `PtyTerminal`.
    ///
    /// Returns:
    ///     int: Initial column count, or 0 to adopt the terminal's size
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.initial_cols
    ///     0
    ///     >>> config.initial_cols = 120
    ///     >>> config.initial_cols
    ///     120
    #[getter]
    fn initial_cols(&self) -> u16 {
        self.inner.initial_cols
    }

    /// Set initial terminal columns (0 = use terminal's current size)
    ///
    /// Args:
    ///     initial_cols: Initial column count, or 0 to adopt the terminal's size
    #[setter]
    fn set_initial_cols(&mut self, initial_cols: u16) {
        self.inner.initial_cols = initial_cols;
    }

    /// Get initial terminal rows (0 = use terminal's current size)
    ///
    /// Returns:
    ///     int: Initial row count, or 0 to adopt the terminal's size
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.initial_rows
    ///     0
    ///     >>> config.initial_rows = 40
    ///     >>> config.initial_rows
    ///     40
    #[getter]
    fn initial_rows(&self) -> u16 {
        self.inner.initial_rows
    }

    /// Set initial terminal rows (0 = use terminal's current size)
    ///
    /// Args:
    ///     initial_rows: Initial row count, or 0 to adopt the terminal's size
    #[setter]
    fn set_initial_rows(&mut self, initial_rows: u16) {
        self.inner.initial_rows = initial_rows;
    }

    /// Get whether HTTP static file serving is enabled
    ///
    /// Returns:
    ///     bool: True if the HTTP server serves the web frontend
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.enable_http
    ///     False
    ///     >>> config.enable_http = True
    ///     >>> config.enable_http
    ///     True
    #[getter]
    fn enable_http(&self) -> bool {
        self.inner.enable_http
    }

    /// Set whether HTTP static file serving is enabled
    ///
    /// Args:
    ///     enable_http: True to serve the web frontend over HTTP
    #[setter]
    fn set_enable_http(&mut self, enable_http: bool) {
        self.inner.enable_http = enable_http;
    }

    /// Get the web root directory for static files
    ///
    /// Returns:
    ///     str: Directory the HTTP server serves static files from
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.web_root
    ///     './web_term'
    ///     >>> config.web_root = "/srv/web_term"
    ///     >>> config.web_root
    ///     '/srv/web_term'
    #[getter]
    fn web_root(&self) -> String {
        self.inner.web_root.clone()
    }

    /// Set the web root directory for static files
    ///
    /// Args:
    ///     web_root: Directory the HTTP server serves static files from
    #[setter]
    fn set_web_root(&mut self, web_root: String) {
        self.inner.web_root = web_root;
    }

    /// Get the maximum number of concurrent sessions
    ///
    /// Returns:
    ///     int: Maximum number of concurrent terminal sessions
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.max_sessions
    ///     10
    ///     >>> config.max_sessions = 5
    ///     >>> config.max_sessions
    ///     5
    #[getter]
    fn max_sessions(&self) -> usize {
        self.inner.max_sessions
    }

    /// Set the maximum number of concurrent sessions
    ///
    /// Args:
    ///     max_sessions: Maximum number of concurrent terminal sessions
    #[setter]
    fn set_max_sessions(&mut self, max_sessions: usize) {
        self.inner.max_sessions = max_sessions;
    }

    /// Get the idle session timeout in seconds (0 = never timeout)
    ///
    /// Returns:
    ///     int: Seconds before an idle session is reaped, or 0 for never
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.session_idle_timeout
    ///     900
    ///     >>> config.session_idle_timeout = 60
    ///     >>> config.session_idle_timeout
    ///     60
    #[getter]
    fn session_idle_timeout(&self) -> u64 {
        self.inner.session_idle_timeout
    }

    /// Set the idle session timeout in seconds (0 = never timeout)
    ///
    /// Args:
    ///     session_idle_timeout: Seconds before an idle session is reaped, or 0 for never
    #[setter]
    fn set_session_idle_timeout(&mut self, session_idle_timeout: u64) {
        self.inner.session_idle_timeout = session_idle_timeout;
    }

    /// Get the maximum clients per session (0 = unlimited)
    ///
    /// Returns:
    ///     int: Maximum clients attached to one session, or 0 for unlimited
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.max_clients_per_session
    ///     0
    ///     >>> config.max_clients_per_session = 2
    ///     >>> config.max_clients_per_session
    ///     2
    #[getter]
    fn max_clients_per_session(&self) -> usize {
        self.inner.max_clients_per_session
    }

    /// Set the maximum clients per session (0 = unlimited)
    ///
    /// Args:
    ///     max_clients_per_session: Maximum clients attached to one session, or 0 for unlimited
    #[setter]
    fn set_max_clients_per_session(&mut self, max_clients_per_session: usize) {
        self.inner.max_clients_per_session = max_clients_per_session;
    }

    /// Get the input rate limit in bytes per second (0 = unlimited).
    /// Defaults to 1048576 (1 MiB/s; audit finding SEC-003).
    ///
    /// Returns:
    ///     int: Per-client input limit in bytes/second, or 0 for unlimited
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.input_rate_limit_bytes_per_sec
    ///     1048576
    ///     >>> config.input_rate_limit_bytes_per_sec = 65536
    ///     >>> config.input_rate_limit_bytes_per_sec
    ///     65536
    #[getter]
    fn input_rate_limit_bytes_per_sec(&self) -> usize {
        self.inner.input_rate_limit_bytes_per_sec
    }

    /// Set the input rate limit in bytes per second (0 = unlimited)
    ///
    /// Args:
    ///     input_rate_limit_bytes_per_sec: Per-client input limit in bytes/second, or 0 for unlimited
    #[setter]
    fn set_input_rate_limit_bytes_per_sec(&mut self, input_rate_limit_bytes_per_sec: usize) {
        self.inner.input_rate_limit_bytes_per_sec = input_rate_limit_bytes_per_sec;
    }

    /// Get whether system stats collection is enabled
    ///
    /// On a Python `StreamingServer` this only serves the `/stats` endpoint
    /// (with `enable_http`). The `system_stats` broadcast to terminal viewers
    /// is sent by the `par-term-streamer` binary.
    ///
    /// Returns:
    ///     bool: True if CPU/memory stats are streamed to clients
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.enable_system_stats
    ///     False
    ///     >>> config.enable_system_stats = True
    ///     >>> config.enable_system_stats
    ///     True
    #[getter]
    fn enable_system_stats(&self) -> bool {
        self.inner.enable_system_stats
    }

    /// Set whether system stats collection is enabled
    ///
    /// Args:
    ///     enable_system_stats: True to stream CPU/memory stats to clients
    #[setter]
    fn set_enable_system_stats(&mut self, enable_system_stats: bool) {
        self.inner.enable_system_stats = enable_system_stats;
    }

    /// Get the system stats collection interval in seconds
    ///
    /// Returns:
    ///     int: Seconds between system stats updates
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.system_stats_interval_secs
    ///     5
    ///     >>> config.system_stats_interval_secs = 10
    ///     >>> config.system_stats_interval_secs
    ///     10
    #[getter]
    fn system_stats_interval_secs(&self) -> u64 {
        self.inner.system_stats_interval_secs
    }

    /// Set the system stats collection interval in seconds
    ///
    /// Args:
    ///     system_stats_interval_secs: Seconds between system stats updates
    #[setter]
    fn set_system_stats_interval_secs(&mut self, system_stats_interval_secs: u64) {
        self.inner.system_stats_interval_secs = system_stats_interval_secs;
    }

    /// Get the API key for authentication (None if not set)
    ///
    /// Returns:
    ///     str | None: Current API key, or None if authentication is off
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.api_key is None
    ///     True
    ///     >>> config.api_key = "secret"
    ///     >>> config.api_key
    ///     'secret'
    #[getter]
    fn api_key(&self) -> Option<String> {
        self.inner.api_key.clone()
    }

    /// Set the API key for authentication (None to disable)
    ///
    /// Args:
    ///     api_key: New API key, or None to disable authentication
    #[setter]
    fn set_api_key(&mut self, api_key: Option<String>) -> PyResult<()> {
        check_api_key(api_key.as_deref())?;
        self.inner.api_key = api_key;
        Ok(())
    }

    /// Get whether API key authentication via query parameter is allowed
    ///
    /// Returns:
    ///     bool: True if the API key may be passed as a query parameter
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.allow_api_key_in_query
    ///     False
    ///     >>> config.allow_api_key_in_query = True
    ///     >>> config.allow_api_key_in_query
    ///     True
    #[getter]
    fn allow_api_key_in_query(&self) -> bool {
        self.inner.allow_api_key_in_query
    }

    /// Set whether to allow API key authentication via query parameter.
    /// Disabled by default because query params are logged by proxies and saved in browser history.
    ///
    /// Args:
    ///     allow: True to accept the API key as a query parameter
    #[setter]
    fn set_allow_api_key_in_query(&mut self, allow: bool) {
        self.inner.allow_api_key_in_query = allow;
    }

    /// Get the allowed browser origins allowlist (None = local/non-browser only).
    ///
    /// Returns:
    ///     list[str] | None: Allowed origins, or None for local/non-browser only
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.allowed_origins is None
    ///     True
    ///     >>> config.allowed_origins = ["https://app.example.com"]
    ///     >>> config.allowed_origins
    ///     ['https://app.example.com']
    #[getter]
    fn allowed_origins(&self) -> Option<Vec<String>> {
        self.inner.allowed_origins.clone()
    }

    /// Set the allowed browser origins for WebSocket and CORS (SEC-005).
    /// When None, only non-browser clients and local (loopback) browser origins
    /// are accepted. Set to a list of origin strings (e.g.
    /// ["https://app.example.com"]) to allow specific remote browser origins.
    ///
    /// Args:
    ///     origins: Allowed origin strings, or None for local/non-browser only
    #[setter]
    fn set_allowed_origins(&mut self, origins: Option<Vec<String>>) {
        self.inner.allowed_origins = origins;
    }

    /// Get the Kitty graphics file-media mode applied to session terminals.
    ///
    /// Returns:
    ///     str: "off", "temp_only", or "all"
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.kitty_file_media
    ///     'temp_only'
    ///     >>> config.kitty_file_media = "off"
    ///     >>> config.kitty_file_media
    ///     'off'
    #[getter]
    fn kitty_file_media(&self) -> String {
        self.inner.kitty_file_media.as_str().to_string()
    }

    /// Set the Kitty graphics file-media mode applied to every session
    /// terminal the server creates (SEC-101). PTY output is untrusted:
    /// the default "temp_only" allows only a spec-named temp file to be
    /// loaded (and deleted after it decodes); "all" also permits "t=f"
    /// reads of arbitrary paths; "off" refuses both.
    ///
    /// Args:
    ///     mode: One of "off", "temp_only", "all"
    ///
    /// Raises:
    ///     ValueError: If mode is not one of the accepted names
    #[setter]
    fn set_kitty_file_media(&mut self, mode: &str) -> PyResult<()> {
        self.inner.kitty_file_media = crate::graphics::kitty::FileMediaMode::from_name(mode)
            .ok_or_else(|| {
                pyo3::exceptions::PyValueError::new_err(format!(
                    "Invalid kitty_file_media {:?}: expected \"off\", \"temp_only\", or \"all\"",
                    mode
                ))
            })?;
        Ok(())
    }

    /// Configure TLS from separate certificate and key files
    ///
    /// Args:
    ///     cert_path: Path to PEM certificate file (may contain certificate chain)
    ///     key_path: Path to PEM private key file
    ///
    /// Raises:
    ///     RuntimeError: If files cannot be read or parsed
    ///
    /// Example:
    ///     ```python
    ///     config = StreamingConfig()
    ///     try:
    ///         config.set_tls_from_files("/nonexistent/cert.pem", "/nonexistent/key.pem")
    ///     except RuntimeError:
    ///         pass  # unreadable files raise; TLS stays off
    ///     assert not config.tls_enabled
    ///     ```
    fn set_tls_from_files(&mut self, cert_path: &str, key_path: &str) -> PyResult<()> {
        let tls_config = TlsConfig::from_files(cert_path, key_path)
            .map_err(|e| PyRuntimeError::new_err(format!("Failed to load TLS config: {}", e)))?;
        self.inner.tls = Some(tls_config);
        Ok(())
    }

    /// Configure TLS from a combined PEM file
    ///
    /// Args:
    ///     pem_path: Path to PEM file containing both certificate chain and private key
    ///
    /// Raises:
    ///     RuntimeError: If file cannot be read or parsed
    ///
    /// Example:
    ///     ```python
    ///     config = StreamingConfig()
    ///     try:
    ///         config.set_tls_from_pem("/nonexistent/server.pem")
    ///     except RuntimeError:
    ///         pass  # an unreadable file raises; TLS stays off
    ///     assert not config.tls_enabled
    ///     ```
    fn set_tls_from_pem(&mut self, pem_path: &str) -> PyResult<()> {
        let tls_config = TlsConfig::from_pem(pem_path)
            .map_err(|e| PyRuntimeError::new_err(format!("Failed to load TLS config: {}", e)))?;
        self.inner.tls = Some(tls_config);
        Ok(())
    }

    /// Check if TLS is configured
    ///
    /// Returns:
    ///     bool: True if TLS is configured, False otherwise
    ///
    /// Example:
    ///     >>> StreamingConfig().tls_enabled
    ///     False
    #[getter]
    fn tls_enabled(&self) -> bool {
        self.inner.tls.is_some()
    }

    /// Disable TLS (clear TLS configuration)
    ///
    /// Example:
    ///     >>> config = StreamingConfig()
    ///     >>> config.disable_tls()
    ///     >>> config.tls_enabled
    ///     False
    fn disable_tls(&mut self) {
        self.inner.tls = None;
    }
}

#[cfg(feature = "streaming")]
crate::python_bindings::common::impl_repr!(PyStreamingConfig, |s| {
    let tls_status = if s.inner.tls.is_some() {
        ", tls=enabled"
    } else {
        ""
    };
    let api_key_status = if s.inner.api_key.is_some() {
        ", api_key=***"
    } else {
        ""
    };
    format!(
            "StreamingConfig(max_clients={}, send_initial_screen={}, keepalive_interval={}, default_read_only={}, initial_cols={}, initial_rows={}, enable_http={}, web_root='{}'{}{}, enable_system_stats={}, system_stats_interval_secs={})",
            s.inner.max_clients,
            s.inner.send_initial_screen,
            s.inner.keepalive_interval,
            s.inner.default_read_only,
            s.inner.initial_cols,
            s.inner.initial_rows,
            s.inner.enable_http,
            s.inner.web_root,
            tls_status,
            api_key_status,
            s.inner.enable_system_stats,
            s.inner.system_stats_interval_secs,
        )
});

/// Python wrapper for StreamingServer
#[cfg(feature = "streaming")]
#[pyclass(name = "StreamingServer", frozen)]
pub struct PyStreamingServer {
    /// Never held across a GIL release or acquire.
    state: parking_lot::Mutex<ServerState>,
    /// Held for a whole `shutdown()`, so a second caller returns only once
    /// the first has finished. Taken only without the GIL.
    stopping: parking_lot::Mutex<()>,
    /// The process that owns the runtime. A forked child has none of its
    /// threads, so nothing there may wait on it.
    owner_pid: u32,
    resize_rx: Option<ResizeReceiver>,
    /// The only path of output to the viewers.
    producer: Arc<OutputProducer>,
    /// Set by `start`.
    started: Arc<std::sync::atomic::AtomicBool>,
}

/// The ids of one server's two listeners on its terminal.
#[cfg(feature = "streaming")]
#[derive(Clone, Copy)]
struct Listeners {
    /// Counts the output, under the terminal lock.
    applied: u64,
    /// Sends what was counted, after it.
    pump: u64,
}

/// What `start()` and `shutdown()` change.
#[cfg(feature = "streaming")]
struct ServerState {
    server: Option<Arc<StreamingServer>>,
    /// Taken (and torn down) by `shutdown()`.
    runtime: Option<tokio::runtime::Runtime>,
    serve_task: Option<tokio::task::JoinHandle<()>>,
    /// TLS setup to validate at `start()` time.
    tls: Option<crate::streaming::TlsConfig>,
    addr: String,
    /// The terminal and this server's listeners on it, until stopped. No
    /// cycle: a `PtyTerminal` holds no Python object.
    listener: Option<(Py<crate::python_bindings::pty::PyPtyTerminal>, Listeners)>,
}

#[cfg(feature = "streaming")]
#[pymethods]
impl PyStreamingServer {
    /// Create a new streaming server
    ///
    /// Args:
    ///     pty_terminal: The PyPtyTerminal instance to stream
    ///     addr: The address to bind to (e.g., "127.0.0.1:8080")
    ///     config: Optional StreamingConfig for server configuration
    ///
    /// Returns:
    ///     StreamingServer: A new server (call start() to begin serving)
    ///
    /// Example:
    ///     ```python
    ///     pty = PtyTerminal(80, 24)
    ///     server = StreamingServer(pty, "127.0.0.1:0", StreamingConfig(max_clients=4))
    ///     assert server.max_clients() == 4
    ///     ```
    #[new]
    #[pyo3(signature = (pty_terminal, addr, config=None))]
    fn new(
        pty_terminal: &Bound<'_, crate::python_bindings::pty::PyPtyTerminal>,
        addr: String,
        config: Option<PyStreamingConfig>,
    ) -> PyResult<Self> {
        let pty = pty_terminal.get();
        let runtime = tokio::runtime::Runtime::new().map_err(|e| {
            PyRuntimeError::new_err(format!("Failed to create tokio runtime: {}", e))
        })?;

        // Get the terminal Arc from PyPtyTerminal
        let terminal_arc = pty.get_terminal_arc();

        let tls = config.as_ref().and_then(|cfg| cfg.inner.tls.clone());
        let server = if let Some(cfg) = config {
            StreamingServer::with_config(terminal_arc, addr.clone(), cfg.inner)
        } else {
            StreamingServer::new(terminal_arc, addr.clone())
        };

        // Input follows the terminal to whichever child it has.
        server.set_pty_writer(pty.input_writer());

        // Get channels before wrapping server in Arc
        let session = server
            .get_session("default")
            .ok_or_else(|| PyRuntimeError::new_err("No default session"))?;
        // Counts the output, so a joining viewer's stream resumes where its
        // snapshot ends.
        let producer = session.output_producer();
        // Resizes are the caller's to announce, with `send_resize`.
        let size = session.terminal.read().size();
        let resize_rx = server.get_resize_receiver();

        let server = Arc::new(server);

        // Nothing drains the queue until `start`, and queueing would then
        // park the PTY reader.
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let count = {
            let producer = Arc::clone(&producer);
            let started = Arc::clone(&started);
            Arc::new(move |data: Option<&[u8]>, _: (usize, usize)| {
                let serving = started.load(std::sync::atomic::Ordering::Acquire);
                match data {
                    Some(data) if serving => producer.applied(data, size),
                    Some(data) => producer.discard(data),
                    // The end of a child's output, with no lock held: drop
                    // what it left of a character.
                    None if serving => {
                        producer.finish();
                        producer.pump();
                    }
                    None => {}
                }
            })
        };
        let send = {
            let producer = Arc::clone(&producer);
            Arc::new(move |_: &[u8]| producer.pump())
        };

        // Listeners, not the callbacks: those are the user's, and another
        // server may be on the same terminal. Counting under the terminal
        // lock keeps a joiner's snapshot and the count in step.
        let listeners = Listeners {
            applied: pty.add_applied_listener(count),
            pump: pty.add_output_listener(send),
        };

        Ok(Self {
            state: parking_lot::Mutex::new(ServerState {
                server: Some(server),
                runtime: Some(runtime),
                serve_task: None,
                tls,
                addr,
                listener: Some((pty_terminal.clone().unbind(), listeners)),
            }),
            stopping: parking_lot::Mutex::new(()),
            owner_pid: std::process::id(),
            resize_rx: Some(resize_rx),
            producer,
            started,
        })
    }

    /// Start the streaming server (non-blocking)
    ///
    /// The listener is bound before this returns, so `addr` then reports the
    /// actual port (useful with port 0). Calling it again while running does
    /// nothing.
    ///
    /// Returns:
    ///     None on success
    /// Raises:
    ///     OSError: If the address cannot be parsed or bound
    ///     RuntimeError: If the server has been stopped, the TLS
    ///         certificate and key cannot be used, or this process was forked
    ///         from the one that created the server
    fn start(&self) -> PyResult<()> {
        // Before the lock, which a thread of the parent may have held at the
        // fork: the runtime's threads exist only in the creating process.
        if std::process::id() != self.owner_pid {
            return Err(PyRuntimeError::new_err(
                "Server must be created in the process that starts it, not before a fork",
            ));
        }
        // Held throughout: nothing here releases the GIL.
        let mut state = self.state.lock();
        let (Some(server), Some(runtime)) = (
            state.server.clone(),
            state.runtime.as_ref().map(|r| r.handle().clone()),
        ) else {
            return Err(PyRuntimeError::new_err("Server has been stopped"));
        };
        if state
            .serve_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return Ok(());
        }
        if let Some(tls) = &state.tls {
            tls.build_rustls_config()
                .map_err(|e| PyRuntimeError::new_err(format!("Invalid TLS setup: {}", e)))?;
        }
        let listener = std::net::TcpListener::bind(&state.addr).map_err(|e| {
            pyo3::exceptions::PyOSError::new_err(format!("Failed to bind '{}': {}", state.addr, e))
        })?;
        if let Ok(local) = listener.local_addr() {
            // Keep the caller's spelling unless the port was left open.
            if state.addr.ends_with(":0") {
                state.addr = local.to_string();
            }
        }
        self.started
            .store(true, std::sync::atomic::Ordering::Release);
        let task = runtime.spawn(async move {
            if let Err(e) = server.start_with_listener(listener).await {
                crate::debug_error!("STREAMING", "Streaming server error: {}", e);
            }
        });
        state.serve_task = Some(task);
        Ok(())
    }

    /// Get the number of connected clients
    ///
    /// Returns:
    ///     int: Number of currently connected clients (0 when stopped)
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     assert server.client_count() == 0
    ///     ```
    fn client_count(&self) -> PyResult<usize> {
        if let Some(server) = self.server() {
            Ok(server.client_count())
        } else {
            Ok(0)
        }
    }

    /// Get the maximum number of clients allowed
    ///
    /// Returns:
    ///     int: Configured client limit (0 when stopped)
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     assert server.max_clients() == 1000
    ///     server.shutdown("done")
    ///     assert server.max_clients() == 0
    ///     ```
    fn max_clients(&self) -> PyResult<usize> {
        if let Some(server) = self.server() {
            Ok(server.max_clients())
        } else {
            Ok(0)
        }
    }

    /// Set the theme to be sent to clients on connection
    ///
    /// Note: This method is not available after the server is wrapped in Arc.
    /// Set the theme before starting the server by creating a new server instance
    /// or use the CLI --theme flag instead.
    ///
    /// Args:
    ///     name: Theme name (e.g., "iterm2-dark")
    ///     background: RGB tuple for background color (r, g, b)
    ///     foreground: RGB tuple for foreground color (r, g, b)
    ///     normal: List of 8 RGB tuples for normal ANSI colors 0-7
    ///     bright: List of 8 RGB tuples for bright ANSI colors 8-15
    ///
    /// Returns:
    ///     dict: Theme info dict with the keys name, background, foreground,
    ///         normal and bright
    ///
    /// Raises:
    ///     RuntimeError: If normal or bright does not contain exactly 8 tuples
    ///
    /// Example:
    ///     ```python
    ///     theme = StreamingServer.create_theme_info(
    ///         "mono", (0, 0, 0), (255, 255, 255), [(0, 0, 0)] * 8, [(128, 128, 128)] * 8
    ///     )
    ///     assert theme["name"] == "mono"
    ///     ```
    #[staticmethod]
    fn create_theme_info(
        name: String,
        background: (u8, u8, u8),
        foreground: (u8, u8, u8),
        normal: Vec<(u8, u8, u8)>,
        bright: Vec<(u8, u8, u8)>,
    ) -> PyResult<pyo3::Py<pyo3::types::PyDict>> {
        use pyo3::types::PyDict;

        if normal.len() != 8 {
            return Err(PyRuntimeError::new_err(
                "normal must contain exactly 8 RGB tuples",
            ));
        }
        if bright.len() != 8 {
            return Err(PyRuntimeError::new_err(
                "bright must contain exactly 8 RGB tuples",
            ));
        }

        Python::attach(|py| {
            let dict = PyDict::new(py);
            dict.set_item("name", name)?;
            dict.set_item("background", background)?;
            dict.set_item("foreground", foreground)?;
            dict.set_item("normal", normal)?;
            dict.set_item("bright", bright)?;
            Ok(dict.into())
        })
    }

    /// Send output data to all connected clients
    ///
    /// Args:
    ///     data: The output data to send (ANSI escape sequences)
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped, the output queue is
    ///         full, or data is too large for one frame (about 9 MiB; send it
    ///         in pieces)
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_output("\x1b[1mhello\x1b[0m\r\n")
    ///     ```
    fn send_output(&self, data: String) -> PyResult<()> {
        if self.server().is_none() {
            return Err(PyRuntimeError::new_err("Server has been stopped"));
        }
        let limit = crate::streaming::proto::MAX_DECOMPRESSED_SIZE - 64 * 1024;
        if data.len() > limit {
            return Err(PyRuntimeError::new_err(format!(
                "Failed to send output: {} bytes exceed the {limit} byte limit; send it in pieces",
                data.len()
            )));
        }
        use tokio::sync::mpsc::error::TrySendError;
        self.producer.try_inject(data).map_err(|error| {
            PyRuntimeError::new_err(match error {
                TrySendError::Full(()) => {
                    if let Some(session) = self.server().and_then(|s| s.get_session("default")) {
                        session
                            .metrics
                            .dropped_messages
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    "Failed to send output: output queue full: terminal output chunk \
                     dropped before any client received it"
                }
                TrySendError::Closed(()) => "Failed to send output: Output channel closed",
            })
        })
    }

    /// Queue bytes for the PTY on the same input path client input takes
    ///
    /// The bytes join the session's serialized input queue, so they reach
    /// the PTY in order with keystrokes from connected clients and under
    /// the same queue bounds (input past them is dropped and counted). The
    /// call never blocks on the PTY. `PtyTerminal.write()` bypasses this
    /// queue: mixing it with client input has no cross-producer ordering.
    ///
    /// Args:
    ///     data: Raw bytes to send to the PTY
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_input(b"ls -la\n")
    ///     ```
    fn send_input(&self, data: &[u8]) -> PyResult<()> {
        let Some(server) = self.server() else {
            return Err(PyRuntimeError::new_err("Server has been stopped"));
        };
        match server.get_session("default") {
            Some(session) => {
                session.send_input(data.to_vec());
                Ok(())
            }
            None => Err(PyRuntimeError::new_err("No default session")),
        }
    }

    /// Send a resize event to all clients
    ///
    /// Args:
    ///     cols: Number of columns
    ///     rows: Number of rows
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_resize(120, 40)
    ///     ```
    fn send_resize(&self, cols: u16, rows: u16) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_resize(cols, rows);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Poll for resize requests from clients (non-blocking)
    ///
    /// Returns:
    ///     Optional tuple of (cols, rows) if a resize request is pending, None otherwise
    ///
    /// This should be called periodically from the main event loop.
    /// When a resize is received, call pty_terminal.resize(cols, rows) to apply it.
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     assert server.poll_resize() is None  # no client asked to resize
    ///     ```
    fn poll_resize(&self) -> PyResult<Option<(u16, u16)>> {
        if let Some(ref resize_rx) = self.resize_rx {
            Ok(resize_rx
                .try_lock()
                .ok()
                .and_then(|mut rx| rx.try_recv().ok()))
        } else {
            Ok(None)
        }
    }

    /// Send a title change event to all clients
    ///
    /// Args:
    ///     title: The new terminal title
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_title("build: running")
    ///     ```
    fn send_title(&self, title: String) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_title(title);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a bell event to all clients
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_bell()
    ///     ```
    fn send_bell(&self) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_bell();
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a mode changed event to all clients
    ///
    /// Args:
    ///     mode: Mode name (e.g. "alt_screen", "cursor_visible")
    ///     enabled: Whether the mode is now enabled
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_mode_changed("alt_screen", True)
    ///     ```
    fn send_mode_changed(&self, mode: String, enabled: bool) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_mode_changed(mode, enabled);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a graphics added event to all clients
    ///
    /// Args:
    ///     row: Grid row the new graphic was placed on
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_graphics_added(0)
    ///     ```
    fn send_graphics_added(&self, row: u16) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_graphics_added(row);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a hyperlink added event to all clients
    ///
    /// Args:
    ///     url: Hyperlink target URL
    ///     row: Grid row the link starts on (0-indexed)
    ///     col: Grid column the link starts at (0-indexed)
    ///     id: Optional link id for grouping multi-cell links
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_hyperlink_added("https://example.com", 0, 0)
    ///     ```
    #[pyo3(signature = (url, row, col, id=None))]
    fn send_hyperlink_added(
        &self,
        url: String,
        row: u16,
        col: u16,
        id: Option<String>,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_hyperlink_added(url, row, col, id);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a user variable changed event to all clients
    ///
    /// Args:
    ///     name: Variable name
    ///     value: New variable value
    ///     old_value: Previous value, if known
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_user_var_changed("host", "dev", old_value="prod")
    ///     ```
    #[pyo3(signature = (name, value, old_value=None))]
    fn send_user_var_changed(
        &self,
        name: String,
        value: String,
        old_value: Option<String>,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_user_var_changed(name, value, old_value);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a cursor position event to all clients
    ///
    /// Args:
    ///     col: Cursor column (0-indexed)
    ///     row: Cursor row (0-indexed)
    ///     visible: Whether the cursor is visible
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_cursor_position(0, 0, True)
    ///     ```
    fn send_cursor_position(&self, col: u16, row: u16, visible: bool) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_cursor_position(col, row, visible);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a badge changed event to all clients
    ///
    /// Args:
    ///     badge: New badge text, or None to clear the badge
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_badge_changed("build")
    ///     server.send_badge_changed(None)  # clear
    ///     ```
    #[pyo3(signature = (badge=None))]
    fn send_badge_changed(&self, badge: Option<String>) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_badge_changed(badge);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a pointer shape changed event to all clients
    ///
    /// Args:
    ///     shape: OSC 22 shape name (``ew-resize``, ``text``, ...), or None to
    ///         restore the client's own pointer
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_pointer_shape_changed("ew-resize")
    ///     server.send_pointer_shape_changed(None)  # restore default
    ///     ```
    #[pyo3(signature = (shape=None))]
    fn send_pointer_shape_changed(&self, shape: Option<String>) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_pointer_shape_changed(shape);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a trigger action notify event to all clients
    ///
    /// Args:
    ///     trigger_id: ID of the trigger that produced this action
    ///     title: Notification title
    ///     message: Notification message
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_action_notify(1, "Build", "finished")
    ///     ```
    fn send_action_notify(&self, trigger_id: u64, title: String, message: String) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_action_notify(trigger_id, title, message);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a trigger action mark line event to all clients
    ///
    /// Args:
    ///     trigger_id: ID of the trigger that produced this action
    ///     row: Row to mark
    ///     label: Optional label for the mark
    ///     color: Optional RGB color tuple (r, g, b)
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_action_mark_line(1, 3, label="error", color=(255, 0, 0))
    ///     ```
    #[pyo3(signature = (trigger_id, row, label=None, color=None))]
    fn send_action_mark_line(
        &self,
        trigger_id: u64,
        row: u16,
        label: Option<String>,
        color: Option<(u8, u8, u8)>,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_action_mark_line(trigger_id, row, label, color);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a CWD changed event to all clients
    ///
    /// Args:
    ///     new_cwd: The new working directory path
    ///     old_cwd: The previous working directory path (optional)
    ///     hostname: Hostname associated with the CWD (optional)
    ///     username: Username associated with the CWD (optional)
    ///     timestamp: Unix timestamp of the change
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_cwd_changed("/tmp", old_cwd="/")
    ///     ```
    #[pyo3(signature = (new_cwd, old_cwd=None, hostname=None, username=None, timestamp=0))]
    fn send_cwd_changed(
        &self,
        new_cwd: String,
        old_cwd: Option<String>,
        hostname: Option<String>,
        username: Option<String>,
        timestamp: u64,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_cwd_changed(old_cwd, new_cwd, hostname, username, timestamp);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a trigger matched event to all clients
    ///
    /// Args:
    ///     trigger_id: ID of the trigger that matched
    ///     row: Row where the match occurred
    ///     col: Starting column of the match
    ///     end_col: Ending column of the match
    ///     text: The matched text
    ///     captures: List of capture group strings
    ///     timestamp: Unix timestamp of the match
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_trigger_matched(1, 0, 0, 5, "ERROR", captures=["ERROR"])
    ///     ```
    #[pyo3(signature = (trigger_id, row, col, end_col, text, captures=vec![], timestamp=0))]
    #[allow(
        clippy::too_many_arguments,
        reason = "Python keyword arguments, one per TriggerMatched message field; a struct would change the Python API"
    )]
    fn send_trigger_matched(
        &self,
        trigger_id: u64,
        row: u16,
        col: u16,
        end_col: u16,
        text: String,
        captures: Vec<String>,
        timestamp: u64,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            server.send_trigger_matched(trigger_id, row, col, end_col, text, captures, timestamp);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Send a progress bar changed event to all clients
    ///
    /// Args:
    ///     action: Action string ("set", "remove", or "remove_all")
    ///     id: Progress bar identifier
    ///     state: Optional ProgressState enum value
    ///     percent: Optional progress percentage (0-100)
    ///     label: Optional label text
    ///
    ///
    /// Returns:
    ///     None on success
    ///
    /// Raises:
    ///     RuntimeError: If the server has been stopped
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.send_progress_bar_changed(
    ///         "set", "build", state=ProgressState.Normal, percent=50, label="compile"
    ///     )
    ///     server.send_progress_bar_changed("remove", "build")
    ///     ```
    #[pyo3(signature = (action, id, state=None, percent=None, label=None))]
    fn send_progress_bar_changed(
        &self,
        action: String,
        id: String,
        state: Option<super::enums::PyProgressState>,
        percent: Option<u8>,
        label: Option<String>,
    ) -> PyResult<()> {
        if let Some(server) = self.server() {
            let action = match action.as_str() {
                "set" => crate::terminal::ProgressBarAction::Set,
                "remove" => crate::terminal::ProgressBarAction::Remove,
                "remove_all" => crate::terminal::ProgressBarAction::RemoveAll,
                _ => {
                    return Err(PyRuntimeError::new_err(format!(
                        "Invalid action '{}': must be 'set', 'remove', or 'remove_all'",
                        action
                    )));
                }
            };
            let state = state.map(|s| s.into());
            server.send_progress_bar_changed(action, id, state, percent, label);
            Ok(())
        } else {
            Err(PyRuntimeError::new_err("Server has been stopped"))
        }
    }

    /// Shutdown the server and disconnect all clients
    ///
    /// The listener is closed and every session ended before this returns.
    /// The server cannot be started again.
    ///
    /// Args:
    ///     reason: Reason for shutdown
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     server.shutdown("maintenance")
    ///     assert server.client_count() == 0
    ///     ```
    fn shutdown(&self, py: Python<'_>, reason: String) -> PyResult<()> {
        // The server is the parent's, and so may be the locks.
        if std::process::id() != self.owner_pid {
            return Ok(());
        }
        py.detach(|| {
            let _turn = self.stopping.lock();
            if let Some(stop) = self.take_running(reason) {
                stop();
            }
        });
        Ok(())
    }

    /// Get the server address
    ///
    /// Returns:
    ///     str: The address the server is bound to
    ///
    /// Example:
    ///     ```python
    ///     server = StreamingServer(PtyTerminal(80, 24), "127.0.0.1:0")
    ///     assert server.addr == "127.0.0.1:0"
    ///     ```
    #[getter]
    fn addr(&self) -> String {
        self.state.lock().addr.clone()
    }

    fn __repr__(&self) -> String {
        format!(
            "StreamingServer(addr='{}', clients={})",
            self.addr(),
            if self.server().is_some() {
                "active"
            } else {
                "stopped"
            }
        )
    }
}

#[cfg(feature = "streaming")]
impl PyStreamingServer {
    fn server(&self) -> Option<Arc<StreamingServer>> {
        self.state.lock().server.clone()
    }

    /// Signal shutdown and hand back the blocking teardown: wait for the
    /// listener to close and clients to get the Shutdown message, then drop
    /// the runtime with every task still on it. `None` once stopped.
    fn take_running(&self, reason: String) -> Option<impl FnOnce() + Send> {
        let (server, runtime, serve_task, listener) = {
            let mut state = self.state.lock();
            (
                state.server.take()?,
                state.runtime.take()?,
                state.serve_task.take(),
                state.listener.take(),
            )
        };
        if let Some((terminal, ids)) = listener {
            terminal.get().remove_applied_listener(ids.applied);
            terminal.get().remove_output_listener(ids.pump);
        }
        server.shutdown(reason);
        Some(move || {
            runtime.block_on(async {
                let drained = async {
                    if let Some(task) = serve_task {
                        let _ = task.await;
                    }
                    while server.client_count() > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                };
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), drained).await;
            });
            runtime.shutdown_timeout(std::time::Duration::from_secs(1));
        })
    }
}

/// Dropping the last Python reference stops the server.
#[cfg(feature = "streaming")]
impl Drop for PyStreamingServer {
    fn drop(&mut self) {
        if std::process::id() != self.owner_pid {
            // Leak it all, as `PtySession` does: dropping would wait for
            // threads that exist only in the parent.
            let state = self.state.get_mut();
            std::mem::forget((
                state.server.take(),
                state.runtime.take(),
                state.serve_task.take(),
                state.listener.take(),
            ));
            return;
        }
        if let Some(stop) = self.take_running("Server dropped".to_string()) {
            Python::attach(|py| py.detach(stop));
        }
    }
}

// For non-streaming builds, provide stub classes
/// Placeholder `StreamingServer` for builds without the `streaming` feature;
/// its constructor always raises `RuntimeError`.
#[cfg(not(feature = "streaming"))]
#[pyclass(name = "StreamingServer")]
pub struct PyStreamingServer;

#[cfg(not(feature = "streaming"))]
#[pymethods]
impl PyStreamingServer {
    #[new]
    fn new(
        _pty_terminal: &crate::python_bindings::pty::PyPtyTerminal,
        _addr: String,
    ) -> PyResult<Self> {
        Err(PyRuntimeError::new_err(
            "Streaming feature not enabled. Rebuild with --features streaming",
        ))
    }
}

/// Placeholder `StreamingConfig` for builds without the `streaming` feature;
/// its constructor always raises `RuntimeError`.
#[cfg(not(feature = "streaming"))]
#[pyclass(module = "par_term_emu_core_rust._native", name = "StreamingConfig")]
pub struct PyStreamingConfig;

#[cfg(not(feature = "streaming"))]
#[pymethods]
impl PyStreamingConfig {
    #[new]
    fn new() -> PyResult<Self> {
        Err(PyRuntimeError::new_err(
            "Streaming feature not enabled. Rebuild with --features streaming",
        ))
    }
}

// =============================================================================
// Binary Protocol Functions
// =============================================================================

/// Encode a server message to binary protobuf format
///
/// Args:
///     message_type: Type of message (the `type` tag of the decoded dict,
///         e.g. "output", "connected", "cursor")
///     **kwargs: Message-specific fields (one per decoded dict key; missing
///         or wrong-typed values fall back to per-field defaults)
///
/// Returns:
///     bytes: Binary protobuf encoded message
///
/// Raises:
///     RuntimeError: If the type is unknown, encoding fails, or the
///         streaming feature is not enabled
///     ValueError: If an integer is out of range for its field, a keyword is
///         not one of the type's fields, or the message is too large to
///         decode
///
/// Example:
///     ```python
///     data = encode_server_message("output", data="hello", row=0, col=0)
///     ```
#[cfg(feature = "streaming")]
#[pyfunction]
#[pyo3(signature = (message_type, **kwargs))]
pub fn encode_server_message<'py>(
    py: Python<'py>,
    message_type: &str,
    kwargs: Option<&Bound<'py, pyo3::types::PyDict>>,
) -> PyResult<Bound<'py, PyBytes>> {
    encode_message::<crate::streaming::protocol::ServerMessage>(py, message_type, kwargs)
}

/// One message direction's Python-dict and protobuf codec: the seam that lets
/// `encode_message`/`decode_message` serve both `ServerMessage` and
/// `ClientMessage` (ARC-006).
#[cfg(feature = "streaming")]
trait MessageCodec: Sized {
    fn from_py_kwargs(
        tag: &str,
        kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
    ) -> PyResult<Option<Self>>;
    fn py_type_tags() -> &'static [&'static str];
    fn to_py_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyDict>>;
    fn encode(&self) -> crate::streaming::Result<Vec<u8>>;
    fn decode(data: &[u8]) -> crate::streaming::Result<Self>;
    /// Size of the uncompressed protobuf payload.
    fn wire_len(&self) -> usize;
}

#[cfg(feature = "streaming")]
macro_rules! impl_message_codec {
    ($msg:ty, $wire:ty, $encode:path, $decode:path) => {
        impl MessageCodec for $msg {
            fn from_py_kwargs(
                tag: &str,
                kwargs: Option<&Bound<'_, pyo3::types::PyDict>>,
            ) -> PyResult<Option<Self>> {
                <$msg>::from_py_kwargs(tag, kwargs)
            }
            fn py_type_tags() -> &'static [&'static str] {
                <$msg>::py_type_tags()
            }
            fn to_py_dict<'py>(
                &self,
                py: Python<'py>,
            ) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
                <$msg>::to_py_dict(self, py)
            }
            fn encode(&self) -> crate::streaming::Result<Vec<u8>> {
                $encode(self)
            }
            fn decode(data: &[u8]) -> crate::streaming::Result<Self> {
                $decode(data)
            }
            fn wire_len(&self) -> usize {
                prost::Message::encoded_len(&<$wire>::from(self))
            }
        }
    };
}

#[cfg(feature = "streaming")]
impl_message_codec!(
    crate::streaming::protocol::ServerMessage,
    crate::streaming::proto::pb::ServerMessage,
    crate::streaming::encode_server_message,
    crate::streaming::decode_server_message
);
#[cfg(feature = "streaming")]
impl_message_codec!(
    crate::streaming::protocol::ClientMessage,
    crate::streaming::proto::pb::ClientMessage,
    crate::streaming::encode_client_message,
    crate::streaming::decode_client_message
);

/// Reject a keyword the message has no field for, and an integer its field
/// cannot hold. `applied` is the built message. A wrong-typed value still
/// falls back to the field's default, as documented.
#[cfg(feature = "streaming")]
fn check_kwargs(
    message_type: &str,
    kwargs: &Bound<'_, pyo3::types::PyDict>,
    applied: &Bound<'_, pyo3::types::PyDict>,
) -> PyResult<()> {
    for (key, value) in kwargs.iter() {
        // An empty value may be left out of the dict.
        let Some(kept) = applied.get_item(&key)? else {
            if value.is_truthy()? {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "{message_type}: unknown argument {key}"
                )));
            }
            continue;
        };
        let is_int = |v: &Bound<'_, PyAny>| {
            v.is_instance_of::<pyo3::types::PyInt>() && !v.is_instance_of::<pyo3::types::PyBool>()
        };
        if is_int(&value) && is_int(&kept) && !kept.eq(&value)? {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "{message_type}: argument {key} is out of range: {value}"
            )));
        }
    }
    Ok(())
}

/// Shared body of `encode_server_message`/`encode_client_message`: build the
/// message from its `"type"` tag and kwargs, reject an unknown tag (listing
/// every valid one), then protobuf-encode it.
#[cfg(feature = "streaming")]
fn encode_message<'py, M: MessageCodec>(
    py: Python<'py>,
    message_type: &str,
    kwargs: Option<&Bound<'py, pyo3::types::PyDict>>,
) -> PyResult<Bound<'py, PyBytes>> {
    let msg = M::from_py_kwargs(message_type, kwargs)?.ok_or_else(|| {
        PyRuntimeError::new_err(format!(
            "Unknown message type: {}. Valid types: {}",
            message_type,
            M::py_type_tags().join(", ")
        ))
    })?;

    if let Some(kwargs) = kwargs {
        check_kwargs(message_type, kwargs, &msg.to_py_dict(py)?)?;
    }
    if msg.wire_len() > crate::streaming::proto::MAX_DECOMPRESSED_SIZE {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "{message_type} message exceeds the {} byte decode limit",
            crate::streaming::proto::MAX_DECOMPRESSED_SIZE
        )));
    }

    let encoded = msg
        .encode()
        .map_err(|e| PyRuntimeError::new_err(format!("Encoding error: {}", e)))?;

    Ok(PyBytes::new(py, &encoded))
}

/// Shared body of `decode_server_message`/`decode_client_message`.
#[cfg(feature = "streaming")]
fn decode_message<'py, M: MessageCodec>(
    py: Python<'py>,
    data: &[u8],
) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
    let msg =
        M::decode(data).map_err(|e| PyRuntimeError::new_err(format!("Decoding error: {}", e)))?;

    msg.to_py_dict(py)
}

/// Decode a binary protobuf server message
///
/// Args:
///     data: Binary protobuf encoded message
///
/// Returns:
///     dict: Decoded message with 'type' key and message-specific fields
///
/// Raises:
///     RuntimeError: If decoding fails or streaming feature not enabled
///
/// Example:
///     ```python
///     msg = decode_server_message(encode_server_message("output", data="hi"))
///     assert msg["type"] == "output" and msg["data"] == "hi"
///     ```
#[cfg(feature = "streaming")]
#[pyfunction]
pub fn decode_server_message<'py>(
    py: Python<'py>,
    data: &[u8],
) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
    decode_message::<crate::streaming::protocol::ServerMessage>(py, data)
}

/// Encode a client message to binary protobuf format
///
/// Args:
///     message_type: Type of message (the `type` tag of the decoded dict,
///         e.g. "input", "resize", "subscribe")
///     **kwargs: Message-specific fields (one per decoded dict key; missing
///         or wrong-typed values fall back to per-field defaults). The `data`
///         of "input" takes `bytes` or `bytearray`, sent unchanged, or `str`,
///         sent as UTF-8
///
/// Returns:
///     bytes: Binary protobuf encoded message
///
/// Raises:
///     RuntimeError: If the type is unknown, encoding fails, or the
///         streaming feature is not enabled
///     ValueError: If an integer is out of range for its field, a keyword is
///         not one of the type's fields, or the message is too large to
///         decode
///
/// Example:
///     ```python
///     data = encode_client_message("input", data="ls\r")
///     assert isinstance(data, bytes)  # send it over the WebSocket
///     ```
#[cfg(feature = "streaming")]
#[pyfunction]
#[pyo3(signature = (message_type, **kwargs))]
pub fn encode_client_message<'py>(
    py: Python<'py>,
    message_type: &str,
    kwargs: Option<&Bound<'py, pyo3::types::PyDict>>,
) -> PyResult<Bound<'py, PyBytes>> {
    encode_message::<crate::streaming::protocol::ClientMessage>(py, message_type, kwargs)
}

/// Decode a binary protobuf client message
///
/// Args:
///     data: Binary protobuf encoded message
///
/// Returns:
///     dict: Decoded message with 'type' key and message-specific fields
///
/// Raises:
///     RuntimeError: If decoding fails or streaming feature not enabled
///
/// Example:
///     ```python
///     msg = decode_client_message(encode_client_message("input", data="ls\r"))
///     assert msg == {"type": "input", "data": "ls\r"}
///     ```
#[cfg(feature = "streaming")]
#[pyfunction]
pub fn decode_client_message<'py>(
    py: Python<'py>,
    data: &[u8],
) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
    decode_message::<crate::streaming::protocol::ClientMessage>(py, data)
}

// Stub functions for non-streaming builds
/// The error every non-streaming codec stub raises.
#[cfg(not(feature = "streaming"))]
fn streaming_disabled() -> PyErr {
    PyRuntimeError::new_err("Streaming feature not enabled. Rebuild with --features streaming")
}

#[cfg(not(feature = "streaming"))]
/// Stub for non-streaming builds; always raises `RuntimeError`.
#[pyfunction]
#[pyo3(signature = (_message_type, **_kwargs))]
pub fn encode_server_message<'py>(
    _py: Python<'py>,
    _message_type: &str,
    _kwargs: Option<&Bound<'py, pyo3::types::PyDict>>,
) -> PyResult<Bound<'py, PyBytes>> {
    Err(streaming_disabled())
}

#[cfg(not(feature = "streaming"))]
/// Stub for non-streaming builds; always raises `RuntimeError`.
#[pyfunction]
pub fn decode_server_message<'py>(
    _py: Python<'py>,
    _data: &[u8],
) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
    Err(streaming_disabled())
}

#[cfg(not(feature = "streaming"))]
/// Stub for non-streaming builds; always raises `RuntimeError`.
#[pyfunction]
#[pyo3(signature = (_message_type, **_kwargs))]
pub fn encode_client_message<'py>(
    _py: Python<'py>,
    _message_type: &str,
    _kwargs: Option<&Bound<'py, pyo3::types::PyDict>>,
) -> PyResult<Bound<'py, PyBytes>> {
    Err(streaming_disabled())
}

#[cfg(not(feature = "streaming"))]
/// Stub for non-streaming builds; always raises `RuntimeError`.
#[pyfunction]
pub fn decode_client_message<'py>(
    _py: Python<'py>,
    _data: &[u8],
) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
    Err(streaming_disabled())
}

/// Registers this module's pyclasses on the `_native` module (ENH-054).
pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyStreamingServer>()?;
    m.add_class::<PyStreamingConfig>()?;
    Ok(())
}

#[cfg(all(test, unix, feature = "streaming"))]
mod listener_tests {
    use super::*;
    use crate::python_bindings::pty::PyPtyTerminal;
    use futures_util::StreamExt;
    use parking_lot::Mutex;
    use std::time::Duration;

    type Client = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    /// A child that answers each input line `x` with `mark-x`.
    fn echo_terminal(py: Python<'_>) -> Bound<'_, PyPtyTerminal> {
        let term = py
            .get_type::<PyPtyTerminal>()
            .call1((80, 24))
            .expect("terminal")
            .cast_into::<PyPtyTerminal>()
            .expect("type");
        let globals = pyo3::types::PyDict::new(py);
        globals.set_item("term", &term).expect("bind");
        py.run(
            c"
term.spawn('/bin/sh', args=['-c', 'stty -echo; printf ready; while read x; do echo mark-$x; done'])
assert term.wait_for_text('ready', timeout=5.0)
",
            Some(&globals),
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        term
    }

    fn server<'py>(
        py: Python<'py>,
        term: &Bound<'py, PyPtyTerminal>,
    ) -> Bound<'py, PyStreamingServer> {
        let server = py
            .get_type::<PyStreamingServer>()
            .call1((term, "127.0.0.1:0"))
            .expect("server")
            .cast_into::<PyStreamingServer>()
            .expect("type");
        server.call_method0("start").expect("start");
        server
    }

    fn user_callback(term: &Bound<'_, PyPtyTerminal>) -> Arc<Mutex<Vec<u8>>> {
        let seen: Arc<Mutex<Vec<u8>>> = Arc::default();
        let sink = seen.clone();
        term.get().session_for_test(|session| {
            session.set_output_callback(Arc::new(move |data: &[u8]| {
                sink.lock().extend_from_slice(data)
            }))
        });
        seen
    }

    fn contains(haystack: &[u8], needle: &str) -> bool {
        haystack
            .windows(needle.len())
            .any(|w| w == needle.as_bytes())
    }

    async fn connect(server: &str) -> Client {
        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{server}"))
            .await
            .expect("connect");
        // The greeting: the client is subscribed once it arrives.
        tokio::time::timeout(Duration::from_secs(90), client.next())
            .await
            .expect("greeting")
            .expect("open")
            .expect("frame");
        client
    }

    async fn receives(client: &mut Client, marker: &str) -> bool {
        tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(Ok(message)) = client.next().await {
                if contains(&message.into_data(), marker) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }

    /// Send `line` to the child and report which clients saw the answer.
    fn answers(
        py: Python<'_>,
        term: &Bound<'_, PyPtyTerminal>,
        servers: &[&Bound<'_, PyStreamingServer>],
        line: &str,
    ) -> Vec<bool> {
        let addrs: Vec<String> = servers
            .iter()
            .map(|s| s.getattr("addr").and_then(|a| a.extract()).expect("addr"))
            .collect();
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let mut clients = py.detach(|| {
            runtime.block_on(async {
                let mut clients = Vec::new();
                for addr in &addrs {
                    clients.push(connect(addr).await);
                }
                clients
            })
        });
        term.call_method1("write_str", (format!("{line}\n"),))
            .expect("write");
        let marker = format!("mark-{line}");
        py.detach(|| {
            runtime.block_on(async {
                let mut seen = Vec::new();
                for client in &mut clients {
                    seen.push(receives(client, &marker).await);
                }
                seen
            })
        })
    }

    fn assert_callback_saw(py: Python<'_>, seen: &Mutex<Vec<u8>>, marker: &str) {
        for _ in 0..200 {
            if contains(&seen.lock(), marker) {
                return;
            }
            py.detach(|| std::thread::sleep(Duration::from_millis(10)));
        }
        panic!("the user callback never saw {marker}");
    }

    fn apply(screen: &mut crate::terminal::Terminal, frame: &[u8]) {
        use crate::streaming::protocol::ServerMessage;
        match crate::streaming::decode_server_message(frame).expect("frame") {
            ServerMessage::Connected {
                initial_screen: Some(text),
                ..
            }
            | ServerMessage::Output { data: text, .. } => screen.process(text.as_bytes()),
            _ => {}
        }
    }

    /// R3-017: a viewer that joins while output is on its way, or inside an
    /// escape sequence, shows what the server's terminal shows.
    #[test]
    fn a_joining_viewer_resumes_where_its_snapshot_ends() {
        Python::attach(|py| {
            let term = py
                .get_type::<PyPtyTerminal>()
                .call1((40, 4))
                .expect("terminal")
                .cast_into::<PyPtyTerminal>()
                .expect("type");
            let server = server(py, &term);
            let addr: String = server
                .getattr("addr")
                .and_then(|a| a.extract())
                .expect("addr");
            // Registered after the server's listener, so what it has seen the
            // server has been given.
            let seen: Arc<Mutex<Vec<u8>>> = Arc::default();
            let sink = Arc::clone(&seen);
            term.get().session_for_test(|session| {
                session.add_output_listener(Arc::new(move |data: &[u8]| {
                    sink.lock().extend_from_slice(data)
                }))
            });
            // Short steps: the batch window being tested is 16 ms.
            let wait = |text: &str| {
                let deadline = std::time::Instant::now() + Duration::from_secs(90);
                while !contains(&seen.lock(), text) {
                    assert!(std::time::Instant::now() < deadline, "never saw {text:?}");
                    py.detach(|| std::thread::sleep(Duration::from_micros(200)));
                }
            };
            let write = |text: &str| {
                term.call_method1("write_str", (text,)).expect("write");
            };
            term.call_method1(
                "spawn",
                ("/bin/sh", ["-c", "stty raw -echo; printf ready; exec cat"]),
            )
            .expect("spawn");
            wait("ready");
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            let read_until =
                |client: &mut Client, screen: &mut crate::terminal::Terminal, marker: &str| {
                    py.detach(|| {
                        runtime.block_on(async {
                            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                                while !screen.content().contains(marker) {
                                    let Some(Ok(message)) = client.next().await else {
                                        break;
                                    };
                                    if message.is_binary() {
                                        apply(screen, &message.into_data());
                                    }
                                }
                            })
                            .await;
                        })
                    })
                };
            // A viewer whose snapshot has been taken.
            let join = || {
                let mut screen = crate::terminal::Terminal::new(40, 4);
                let client = py.detach(|| {
                    runtime.block_on(async {
                        let (mut client, _) =
                            tokio_tungstenite::connect_async(format!("ws://{addr}"))
                                .await
                                .expect("connect");
                        let greeting = tokio::time::timeout(Duration::from_secs(90), client.next())
                            .await
                            .expect("greeting")
                            .expect("open")
                            .expect("frame");
                        apply(&mut screen, &greeting.into_data());
                        client
                    })
                });
                (client, screen)
            };
            // Bytes the terminal never sees must not unbalance the counts.
            server
                .call_method1("send_output", ("\x1b[0m",))
                .expect("send_output");
            let mut wrong = Vec::new();
            // The first half of a sequence, already broadcast to a viewer
            // when the next one joins, then 20 joins right behind output.
            for i in 0..21 {
                let (before, after) = if i == 0 {
                    ("ab\x1b[3", "1mRED!")
                } else {
                    ("line:", "end")
                };
                let mut watcher = (i == 0).then(join);
                // Two writes in a row, so the second is still in the
                // broadcaster's batch when the viewer joins.
                write(&format!("\r\n#{i} "));
                wait(&format!("#{i} "));
                write(before);
                wait(&format!("#{i} {before}"));
                if let Some((client, screen)) = &mut watcher {
                    read_until(client, screen, "#0 ab");
                }
                let (mut client, mut viewer) = join();
                let marker = format!("|{i}|");
                write(&format!("{after}{marker}"));
                wait(&marker);
                read_until(&mut client, &mut viewer, &marker);
                let expected: String = term
                    .call_method0("content")
                    .and_then(|c| c.extract())
                    .expect("content");
                let got = viewer.content().trim_end().to_string();
                if got != expected.trim_end() {
                    wrong.push((i, got, expected.trim_end().to_string()));
                }
            }
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            assert!(
                wrong.is_empty(),
                "{} viewers differ: {:?}",
                wrong.len(),
                &wrong[..wrong.len().min(2)]
            );
        });
    }

    /// R3-017: the user's output callback runs between the count and the
    /// send; a viewer that joins while it blocks gets the output once.
    #[test]
    fn a_viewer_joining_during_a_slow_user_callback_gets_the_output_once() {
        Python::attach(|py| {
            let term = py
                .get_type::<PyPtyTerminal>()
                .call1((40, 4))
                .expect("terminal")
                .cast_into::<PyPtyTerminal>()
                .expect("type");
            let server = server(py, &term);
            let addr: String = server
                .getattr("addr")
                .and_then(|a| a.extract())
                .expect("addr");
            let (entered, inside) = std::sync::mpsc::channel();
            let (release, blocked) = std::sync::mpsc::channel::<()>();
            let blocked = Mutex::new((Vec::<u8>::new(), blocked));
            term.get().session_for_test(|session| {
                session.set_output_callback(Arc::new(move |data: &[u8]| {
                    let mut blocked = blocked.lock();
                    blocked.0.extend_from_slice(data);
                    if contains(data, "HELD") {
                        let _ = entered.send(());
                        let _ = blocked.1.recv_timeout(Duration::from_secs(20));
                    }
                }))
            });
            term.call_method1(
                "spawn",
                ("/bin/sh", ["-c", "stty raw -echo; printf ready; exec cat"]),
            )
            .expect("spawn");
            assert!(term
                .call_method1("wait_for_text", ("ready", 5.0))
                .and_then(|r| r.extract::<bool>())
                .expect("wait"));
            let write = |text: &str| {
                term.call_method1("write_str", (text,)).expect("write");
            };
            write("HELD");
            py.detach(move || inside.recv_timeout(Duration::from_secs(90)))
                .expect("the user callback runs");
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            let mut screen = crate::terminal::Terminal::new(40, 4);
            let mut client = py.detach(|| {
                runtime.block_on(async {
                    let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
                        .await
                        .expect("connect");
                    let greeting = tokio::time::timeout(Duration::from_secs(90), client.next())
                        .await
                        .expect("greeting")
                        .expect("open")
                        .expect("frame");
                    apply(&mut screen, &greeting.into_data());
                    client
                })
            });
            drop(release);
            write("|end|");
            py.detach(|| {
                runtime.block_on(async {
                    let _ = tokio::time::timeout(Duration::from_secs(5), async {
                        while !screen.content().contains("|end|") {
                            let Some(Ok(message)) = client.next().await else {
                                break;
                            };
                            if message.is_binary() {
                                apply(&mut screen, &message.into_data());
                            }
                        }
                    })
                    .await;
                })
            });
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            assert_eq!(screen.content().trim_end(), "readyHELD|end|");
        });
    }

    /// What a child left of a character when it exited is dropped, as the
    /// terminal drops it, and does not join the next child's output.
    #[test]
    fn a_character_cut_by_the_childs_exit_is_dropped() {
        Python::attach(|py| {
            let term = py
                .get_type::<PyPtyTerminal>()
                .call1((40, 4))
                .expect("terminal")
                .cast_into::<PyPtyTerminal>()
                .expect("type");
            let server = server(py, &term);
            let addr: String = server
                .getattr("addr")
                .and_then(|a| a.extract())
                .expect("addr");
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            let mut client = py.detach(|| runtime.block_on(connect(&addr)));
            term.call_method1("spawn", ("/bin/sh", ["-c", r"printf 'A\342\224'"]))
                .expect("spawn");
            term.call_method0("wait").expect("exit");
            term.call_method1("spawn", ("/bin/sh", ["-c", "printf Z"]))
                .expect("spawn");
            // Everything up to the Z: held bytes would reach the viewer as
            // U+FFFD ahead of it, in the same message as the A or their own.
            let seen = py.detach(|| {
                runtime.block_on(async {
                    let mut seen = Vec::new();
                    let _ = tokio::time::timeout(Duration::from_secs(3), async {
                        while let Some(Ok(message)) = client.next().await {
                            let data = message.into_data();
                            let last = contains(&data, "Z");
                            seen.push(data);
                            if last {
                                break;
                            }
                        }
                    })
                    .await;
                    seen
                })
            });
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            assert!(seen.iter().any(|data| contains(data, "A")), "no output");
            assert!(seen.last().is_some_and(|data| contains(data, "Z")));
            assert!(
                !seen.iter().any(|data| contains(data, "\u{fffd}")),
                "the tail was sent"
            );
        });
    }

    /// Two servers on one terminal each count and send on their own, and
    /// removing one leaves the other working.
    #[test]
    fn removing_one_of_two_servers_leaves_the_other_fed() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let first = server(py, &term);
            let second = server(py, &term);
            assert_eq!(answers(py, &term, &[&first, &second], "a"), [true, true]);
            first.call_method1("shutdown", ("done",)).expect("shutdown");
            assert_eq!(answers(py, &term, &[&second], "b"), [true]);
            drop(first);
            assert_eq!(answers(py, &term, &[&second], "c"), [true]);
            second
                .call_method1("shutdown", ("done",))
                .expect("shutdown");
            term.call_method0("kill").ok();
        });
    }

    /// `shutdown`, dropping the server and `kill` each return while the PTY
    /// reader is parked on a full queue with a viewer that does not read.
    #[test]
    fn stopping_returns_while_the_pty_reader_waits_on_a_full_queue() {
        for stop in ["shutdown", "drop", "kill"] {
            Python::attach(|py| {
                let term = py
                    .get_type::<PyPtyTerminal>()
                    .call1((80, 24))
                    .expect("terminal")
                    .cast_into::<PyPtyTerminal>()
                    .expect("type");
                let server = py
                    .get_type::<PyStreamingServer>()
                    .call1((&term, "127.0.0.1:0"))
                    .expect("server")
                    .cast_into::<PyStreamingServer>()
                    .expect("type");
                let session = server
                    .get()
                    .server()
                    .and_then(|s| s.get_session("default"))
                    .expect("session");
                // A broadcaster that has stopped draining.
                let stalled = Arc::clone(&session.output_rx)
                    .try_lock_owned()
                    .expect("idle");
                server.call_method0("start").expect("start");
                let addr: String = server
                    .getattr("addr")
                    .and_then(|a| a.extract())
                    .expect("addr");
                let runtime = tokio::runtime::Runtime::new().expect("runtime");
                let viewer = py.detach(|| {
                    runtime.block_on(tokio_tungstenite::connect_async(format!("ws://{addr}")))
                });
                let viewer = viewer.expect("connect");
                term.call_method1("spawn", ("/bin/sh", ["-c", "exec yes"]))
                    .expect("spawn");
                let deadline = std::time::Instant::now() + Duration::from_secs(90);
                while stalled.len() < stalled.max_capacity() {
                    assert!(std::time::Instant::now() < deadline, "never filled");
                    py.detach(|| std::thread::sleep(Duration::from_millis(1)));
                }
                drop(session);
                let (done, finished) = std::sync::mpsc::channel();
                let terminal = term.clone().unbind();
                let server = server.unbind();
                let worker = std::thread::spawn(move || {
                    Python::attach(|py| {
                        match stop {
                            "shutdown" => {
                                server
                                    .call_method1(py, "shutdown", ("done",))
                                    .expect("shutdown");
                            }
                            "drop" => drop(server),
                            _ => {
                                terminal.call_method0(py, "kill").expect("kill");
                            }
                        }
                        done.send(()).ok();
                    });
                });
                let finished = py.detach(move || finished.recv_timeout(Duration::from_secs(90)));
                assert!(finished.is_ok(), "{stop} did not return");
                let generation = || {
                    term.call_method0("update_generation")
                        .and_then(|g| g.extract::<u64>())
                        .expect("generation")
                };
                let parked = generation();
                // With the receiver gone the reader goes on.
                drop(stalled);
                py.detach(|| worker.join()).expect("worker");
                let deadline = std::time::Instant::now() + Duration::from_secs(90);
                while stop != "kill" && generation() <= parked + 2 {
                    assert!(std::time::Instant::now() < deadline, "{stop}: still parked");
                    py.detach(|| std::thread::sleep(Duration::from_millis(1)));
                }
                term.call_method0("kill").ok();
                drop(viewer);
            });
        }
    }

    /// A viewer that reads nothing does not stop the terminal's output.
    #[test]
    fn a_viewer_that_does_not_read_does_not_stop_the_terminal() {
        Python::attach(|py| {
            let term = py
                .get_type::<PyPtyTerminal>()
                .call1((80, 24))
                .expect("terminal")
                .cast_into::<PyPtyTerminal>()
                .expect("type");
            let server = server(py, &term);
            let addr: String = server
                .getattr("addr")
                .and_then(|a| a.extract())
                .expect("addr");
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            let viewer = py.detach(|| runtime.block_on(connect(&addr)));
            term.call_method1(
                "spawn",
                (
                    "/bin/sh",
                    ["-c", "yes | head -c 4000000; echo DONE; sleep 30"],
                ),
            )
            .expect("spawn");
            let reached = term
                .call_method1("wait_for_text", ("DONE", 120.0))
                .and_then(|r| r.extract::<bool>())
                .expect("wait");
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            drop(viewer);
            assert!(reached, "the output stopped");
        });
    }

    /// A full queue fails `send_output` and counts the dropped chunk.
    #[test]
    fn send_output_to_a_full_queue_is_counted_as_dropped() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            // Never started, so nothing drains the queue.
            let server = py
                .get_type::<PyStreamingServer>()
                .call1((&term, "127.0.0.1:0"))
                .expect("server");
            let error = (0..2000)
                .find_map(|_| server.call_method1("send_output", ("x",)).err())
                .expect("the queue fills");
            assert!(error.to_string().contains("output queue full"), "{error}");
            let inner = server.cast::<PyStreamingServer>().expect("type").borrow();
            let session = inner
                .server()
                .and_then(|s| s.get_session("default"))
                .expect("session");
            let dropped = &session.metrics.dropped_messages;
            assert_eq!(dropped.load(std::sync::atomic::Ordering::Relaxed), 1);
            term.call_method0("kill").ok();
        });
    }

    /// A server that was never started has nothing draining its queue; the
    /// PTY reader must not park on it.
    #[test]
    fn a_server_never_started_does_not_block_the_output() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let server = py
                .get_type::<PyStreamingServer>()
                .call1((&term, "127.0.0.1:0"))
                .expect("server");
            let (done, finished) = std::sync::mpsc::channel();
            let terminal = term.clone().unbind();
            let reader = std::thread::spawn(move || {
                for _ in 0..3000 {
                    terminal
                        .get()
                        .session_for_test(|session| session.fire_output_callback(b"x"));
                }
                done.send(()).ok();
            });
            let finished = py.detach(move || finished.recv_timeout(Duration::from_secs(10)));
            assert!(finished.is_ok(), "the output blocked");
            py.detach(|| reader.join()).expect("reader");
            drop(server);
            term.call_method0("kill").ok();
        });
    }

    /// BINDINGS-05: a byte that can never be UTF-8 is replaced at once, not
    /// held back with everything after it.
    #[test]
    fn invalid_utf8_does_not_hold_back_later_output() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let server = server(py, &term);
            let addr: String = server
                .getattr("addr")
                .and_then(|a| a.extract())
                .expect("addr");
            let runtime = tokio::runtime::Runtime::new().expect("runtime");
            let mut client = py.detach(|| runtime.block_on(connect(&addr)));
            term.get()
                .session_for_test(|session| session.fire_output_callback(b"A\xffB"));
            let seen = py.detach(|| runtime.block_on(receives(&mut client, "A\u{fffd}B")));
            server.call_method1("shutdown", ("done",)).ok();
            assert!(seen, "the viewer did not get the output");
        });
    }

    /// Spawn a child that reports the line it reads, send it one through
    /// the server, and report whether it arrived.
    fn input_reaches_a_child_spawned_now(
        py: Python<'_>,
        term: &Bound<'_, PyPtyTerminal>,
        server: &Bound<'_, PyStreamingServer>,
    ) -> bool {
        term.call_method1(
            "spawn",
            (
                "/bin/sh",
                [
                    "-c",
                    "stty -echo; printf ready; read x; echo got-$x; sleep 20",
                ],
            ),
        )
        .expect("spawn");
        let wait = |text: &str| -> bool {
            term.call_method1("wait_for_text", (text, 5.0))
                .and_then(|found| found.extract())
                .expect("wait_for_text")
        };
        assert!(wait("ready"), "the child did not start");
        server
            .call_method1("send_input", (pyo3::types::PyBytes::new(py, b"hi\n"),))
            .expect("send_input");
        wait("got-hi")
    }

    /// BINDINGS-06: a server created before the first spawn delivers input.
    #[test]
    fn a_server_created_before_the_spawn_delivers_input() {
        Python::attach(|py| {
            let term = py
                .get_type::<PyPtyTerminal>()
                .call1((80, 24))
                .expect("terminal")
                .cast_into::<PyPtyTerminal>()
                .expect("type");
            let server = server(py, &term);
            let arrived = input_reaches_a_child_spawned_now(py, &term, &server);
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            assert!(arrived, "the input was lost");
        });
    }

    /// BINDINGS-06: input follows a respawn under a running server.
    #[test]
    fn a_server_delivers_input_to_a_respawned_child() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let server = server(py, &term);
            term.call_method0("kill").expect("kill");
            let arrived = input_reaches_a_child_spawned_now(py, &term, &server);
            server.call_method1("shutdown", ("done",)).ok();
            term.call_method0("kill").ok();
            assert!(arrived, "the input was lost");
        });
    }

    /// BINDINGS-07: a forked child that drops the server it inherited, or
    /// shuts it down, returns instead of waiting on threads it does not have.
    #[test]
    fn a_forked_child_can_exit_holding_a_server() {
        Python::attach(|py| {
            for leave in ["server.shutdown('x')", "del server"] {
                let term = py
                    .get_type::<PyPtyTerminal>()
                    .call1((80, 24))
                    .expect("terminal")
                    .cast_into::<PyPtyTerminal>()
                    .expect("type");
                let globals = pyo3::types::PyDict::new(py);
                globals.set_item("server", server(py, &term)).expect("bind");
                globals.set_item("leave", leave).expect("bind");
                py.run(
                    c"
import os, signal, time, warnings
warnings.simplefilter('ignore', DeprecationWarning)
pid = os.fork()
if pid == 0:
    exec(leave)
    os._exit(0)
deadline = time.monotonic() + 10
done = 0
while not done and time.monotonic() < deadline:
    done, status = os.waitpid(pid, os.WNOHANG)
    time.sleep(0.01)
if not done:
    os.kill(pid, signal.SIGKILL)
    os.waitpid(pid, 0)
server.shutdown('x')
assert done, 'the forked child hung'
assert status == 0, status
",
                    Some(&globals),
                    None,
                )
                .unwrap_or_else(|e| panic!("{leave}: {e}"));
            }
        });
    }

    #[test]
    fn a_callback_set_before_the_server_still_receives_output() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let seen = user_callback(&term);
            let server = server(py, &term);
            assert_eq!(answers(py, &term, &[&server], "one"), [true]);
            assert_callback_saw(py, &seen, "mark-one");
        });
    }

    #[test]
    fn a_callback_set_after_the_server_does_not_silence_it() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let server = server(py, &term);
            let seen = user_callback(&term);
            assert_eq!(answers(py, &term, &[&server], "two"), [true]);
            assert_callback_saw(py, &seen, "mark-two");
        });
    }

    fn refcnt(object: &Bound<'_, PyPtyTerminal>) -> isize {
        // SAFETY: `object` is a live object and this thread is attached.
        unsafe { pyo3::ffi::Py_REFCNT(object.as_ptr()) }
    }

    #[test]
    fn shutdown_and_drop_remove_the_listener_and_release_the_terminal() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let seen = user_callback(&term);
            let references = refcnt(&term);
            for stop_with_shutdown in [true, false] {
                let server = server(py, &term);
                let ids = server
                    .get()
                    .state
                    .lock()
                    .listener
                    .as_ref()
                    .expect("listener")
                    .1;
                assert_eq!(refcnt(&term), references + 1);
                if stop_with_shutdown {
                    server
                        .call_method1("shutdown", ("done",))
                        .expect("shutdown");
                } else {
                    drop(server);
                }
                assert!(
                    !term.get().remove_output_listener(ids.pump),
                    "still listening"
                );
                assert!(
                    !term.get().remove_applied_listener(ids.applied),
                    "still counting"
                );
                assert_eq!(refcnt(&term), references);
            }
            term.call_method1("write_str", ("four\n",)).expect("write");
            assert_callback_saw(py, &seen, "mark-four");
        });
    }

    #[test]
    fn two_servers_on_one_terminal_both_receive_output() {
        Python::attach(|py| {
            let term = echo_terminal(py);
            let first = server(py, &term);
            let second = server(py, &term);
            assert_eq!(
                answers(py, &term, &[&first, &second], "three"),
                [true, true]
            );
        });
    }
}

#[cfg(all(test, feature = "streaming"))]
mod overlap_tests {
    use super::*;
    use crate::python_bindings::pty::PyPtyTerminal;

    fn started(py: Python<'_>) -> Py<PyStreamingServer> {
        let term = py
            .get_type::<PyPtyTerminal>()
            .call1((80, 24))
            .expect("terminal");
        let server = py
            .get_type::<PyStreamingServer>()
            .call1((term, "127.0.0.1:0"))
            .expect("server")
            .cast_into::<PyStreamingServer>()
            .expect("type");
        server.call_method0("start").expect("start");
        server.unbind()
    }

    /// sb-08: calls that overlap `shutdown()` succeed or say the server has
    /// stopped, and every `shutdown()` returns only once serving has ended.
    #[test]
    fn calls_overlapping_shutdown_report_nothing_borrowed() {
        Python::initialize();
        for _ in 0..8 {
            let server = Python::attach(started);
            // Finished means the listener is closed. A port probe would not
            // do: on macOS a child another test is spawning holds it briefly.
            let serving = server
                .get()
                .state
                .lock()
                .serve_task
                .as_ref()
                .expect("serving")
                .abort_handle();
            let barrier = std::sync::Barrier::new(9);
            let errors = parking_lot::Mutex::new(Vec::<String>::new());
            std::thread::scope(|scope| {
                for worker in 0..9 {
                    let (server, serving, barrier, errors) = (&server, &serving, &barrier, &errors);
                    scope.spawn(move || {
                        barrier.wait();
                        let record = |result: PyResult<()>| {
                            if let Err(e) = result {
                                // Formatted first: `str()` can hand the GIL to
                                // a thread that then blocks on this mutex.
                                let message = e.to_string();
                                errors.lock().push(message);
                            }
                        };
                        if worker < 4 {
                            for _ in 0..50 {
                                Python::attach(|py| {
                                    let server = server.bind(py);
                                    record(server.call_method0("client_count").map(drop));
                                    record(server.call_method0("send_bell").map(drop));
                                });
                            }
                        } else if worker < 8 {
                            Python::attach(|py| {
                                record(
                                    server
                                        .bind(py)
                                        .call_method1("shutdown", ("done",))
                                        .map(drop),
                                );
                            });
                            if !serving.is_finished() {
                                errors
                                    .lock()
                                    .push("returned while still serving".to_string());
                            }
                        } else {
                            Python::attach(|py| {
                                record(server.bind(py).call_method0("start").map(drop));
                            });
                        }
                    });
                }
            });
            let unexpected: Vec<_> = errors
                .into_inner()
                .into_iter()
                .filter(|e| !e.contains("Server has been stopped"))
                .collect();
            assert!(unexpected.is_empty(), "{unexpected:?}");
            Python::attach(|py| drop(server.into_bound(py)));
        }
    }
}
