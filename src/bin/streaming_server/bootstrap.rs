//! Server bootstrap for the standalone streaming server (ARC-005 split).
//!
//! Run-mode resolution, the macro-mode event loop state, the multi-session
//! PTY factory, and HTTP Basic Auth resolution. `main()` sequences these;
//! this module owns the wiring.

use anyhow::{Context, Result};
use par_term_emu_core_rust::pty_session::PtySession;
use par_term_emu_core_rust::streaming::auth_hash::legacy_hash_format;
use par_term_emu_core_rust::streaming::{
    inline_image, HttpBasicAuthConfig, PasswordConfig, ServerMessage, SessionFactory,
    SessionFactoryResult, StreamSessionState, StreamingServer,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::signal;
use tokio::sync::mpsc;
use tokio::time;
use tracing::{error, info, warn};

use crate::cli::Args;
use crate::theme::Theme;

/// How the server runs: macro playback against one dedicated PTY, or
/// interactive multi-session shells created on demand by the factory.
///
/// Resolved once from the CLI arguments so macro mode's precondition — a
/// live PTY session — holds by construction everywhere downstream, instead
/// of being re-asserted with `expect` at each use site.
pub enum RunMode {
    /// Play back a macro file against a dedicated single PTY session.
    Macro {
        /// Path of the YAML macro file to play.
        macro_file: String,
        /// The PTY session the macro plays into.
        pty_session: Arc<Mutex<PtySession>>,
    },
    /// Interactive shell mode; PTY sessions are created per-client by
    /// [`BinarySessionFactory`].
    Shell,
}

/// Longest an event forwarder sleeps without new PTY output. Events raised
/// outside PTY output (API calls on the terminal) wait at most this long.
const EVENT_IDLE_WAKE: Duration = Duration::from_secs(1);
/// Shortest gap between two event polls, so a PTY producing output
/// continuously costs at most the old 20 Hz of terminal-lock takes.
const EVENT_MIN_SPACING: Duration = Duration::from_millis(50);

/// The terminal size last announced to a session's clients. The resize
/// handler and the event forwarder both announce through it, so each resize
/// is broadcast once. A handler holds the lock across its resize.
type AnnouncedSize = Arc<Mutex<(usize, usize)>>;

fn announced_size(session: &PtySession) -> AnnouncedSize {
    Arc::new(Mutex::new(session.terminal().read().size()))
}

/// Broadcast the terminal's current size and record it.
fn announce_size(
    announced: &mut (usize, usize),
    terminal: &parking_lot::RwLock<par_term_emu_core_rust::terminal::Terminal>,
    deliver: impl FnOnce(ServerMessage),
) {
    let (cols, rows) = terminal.read().size();
    *announced = (cols, rows);
    deliver(ServerMessage::resize(cols as u16, rows as u16));
}

/// Announce the outcome of a client's resize request, if it is news. A client
/// answers each `Resize` with a `Refresh` that repaints the whole screen.
fn announce_resize(
    announced: &mut (usize, usize),
    terminal: &parking_lot::RwLock<par_term_emu_core_rust::terminal::Terminal>,
    requested: (u16, u16),
    deliver: impl FnOnce(ServerMessage),
) {
    let size = terminal.read().size();
    // An adjusted request is answered so that client learns the real size.
    if size != *announced || size != (usize::from(requested.0), usize::from(requested.1)) {
        announce_size(announced, terminal, deliver);
    }
}

/// Forward a PTY session's terminal events to clients on a named thread.
///
/// Woken by the PTY's applied-output signal instead of a timer: an idle
/// session costs one wake per [`EVENT_IDLE_WAKE`], not 20 per second, and a
/// poll takes only the terminal lock, never the `PtySession` mutex. Every
/// wake, the idle one included, drains `poll_events`, which also bounds
/// the terminal's event queue (`ZoneScrolledOut` itself now surfaces during
/// `process()`/`apply_action(s)`, so the drain here is the bound, not the
/// event source). `deliver` gets
/// each converted message; the thread exits once `keep_running` is false.
///
/// Resizes are announced from the terminal's size, not from its
/// `SizeChanged` events: an event can carry a size that is already stale.
/// A resize made outside the client resize handler is announced within one
/// wake.
fn spawn_event_forwarder(
    name: String,
    session: &PtySession,
    announced: AnnouncedSize,
    keep_running: impl Fn() -> bool + Send + 'static,
    deliver: impl Fn(ServerMessage) + Send + 'static,
) -> std::io::Result<()> {
    let waiter = session.update_waiter();
    let terminal = session.terminal();
    let mut seen = session.update_generation();
    std::thread::Builder::new().name(name).spawn(move || {
        let mut last_poll = Instant::now();
        while keep_running() {
            let started = Instant::now();
            match waiter.wait_for_update(seen, EVENT_IDLE_WAKE) {
                Some(generation) => {
                    seen = generation;
                    std::thread::sleep(EVENT_MIN_SPACING.saturating_sub(last_poll.elapsed()));
                }
                // With no live child (exited, restarting, or never
                // spawned) the wait returns at once: pace to the idle wake.
                None => std::thread::sleep(EVENT_IDLE_WAKE.saturating_sub(started.elapsed())),
            }
            let events = terminal.write().poll_events();
            last_poll = Instant::now();
            for event in events {
                for msg in inline_image::event_messages(&terminal, event, None) {
                    if !matches!(msg, ServerMessage::Resize { .. }) {
                        deliver(msg);
                    }
                }
            }
            let mut announced = announced.lock();
            if *announced != terminal.read().size() {
                announce_size(&mut announced, &terminal, &deliver);
            }
        }
    })?;
    Ok(())
}

/// Resolve the run mode from CLI arguments, creating the macro-mode PTY
/// session (with the theme applied) when `--macro-file` is given.
pub fn resolve_run_mode(args: &Args, cols: u16, rows: u16, theme: &Theme) -> RunMode {
    match &args.macro_file {
        Some(macro_file) => {
            info!("Creating PTY session for macro mode ({}x{})", cols, rows);
            let ps = PtySession::new(cols as usize, rows as usize, args.scrollback);
            let terminal = ps.terminal();
            {
                let mut term = terminal.write();
                theme.apply(&mut term);
            }
            RunMode::Macro {
                macro_file: macro_file.clone(),
                pty_session: Arc::new(Mutex::new(ps)),
            }
        }
        None => RunMode::Shell,
    }
}

/// Run the macro-mode event loop (resize handling, PTY monitoring, event
/// polling) until Ctrl+C or PTY exit.
pub async fn run_macro_mode(
    pty_session: Arc<Mutex<PtySession>>,
    streaming_server: Arc<StreamingServer>,
    shell_command: Option<String>,
) -> Result<()> {
    let resize_rx = streaming_server.get_resize_receiver();
    let state = ServerState::new(
        pty_session,
        streaming_server,
        resize_rx,
        shell_command,
        false, // no restart in macro mode
    );
    state.run().await
}

/// Main event loop state for macro mode
struct ServerState {
    pty_session: Arc<Mutex<PtySession>>,
    streaming_server: Arc<StreamingServer>,
    resize_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>>,
    shell_command: Option<String>,
    restart_shell: bool,
}

impl ServerState {
    /// Create new server state
    fn new(
        pty_session: Arc<Mutex<PtySession>>,
        streaming_server: Arc<StreamingServer>,
        resize_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>>,
        shell_command: Option<String>,
        restart_shell: bool,
    ) -> Self {
        Self {
            pty_session,
            streaming_server,
            resize_rx,
            shell_command,
            restart_shell,
        }
    }

    /// Handle resize requests from clients
    async fn handle_resize_requests(&self, announced: AnnouncedSize) {
        let terminal = self.pty_session.lock().terminal();
        let mut rx = self.resize_rx.lock().await;

        while let Some((cols, rows)) = rx.recv().await {
            info!("Resizing terminal to {}x{}", cols, rows);

            let mut announced = announced.lock();
            // Resize the PTY session (this also resizes the terminal)
            {
                let mut session = self.pty_session.lock();
                if let Err(e) = session.resize(cols, rows) {
                    error!("Failed to resize PTY: {}", e);
                    continue;
                }
            }

            // Broadcast resize to all clients
            announce_resize(&mut announced, &terminal, (cols, rows), |msg| {
                self.streaming_server.broadcast(msg)
            });
        }
    }

    /// Monitor PTY status and restart shell if configured
    async fn handle_pty_status(&self) {
        info!(
            "PTY status monitor started (restart_shell={})",
            self.restart_shell
        );

        loop {
            // Check if PTY is still running
            let should_restart = {
                let session = self.pty_session.lock();

                if !session.is_running() {
                    info!(
                        "PTY session has exited (restart_shell={})",
                        self.restart_shell
                    );
                    self.restart_shell
                } else {
                    false
                }
            };

            if should_restart {
                info!("Will restart shell in 500ms...");

                // Small delay before restart
                time::sleep(Duration::from_millis(500)).await;

                info!("Attempting to restart shell...");

                // Restart the shell
                let restart_result = {
                    let mut session = self.pty_session.lock();

                    if let Some(ref shell) = self.shell_command {
                        info!("Spawning custom shell: {}", shell);
                        session.spawn(shell, &[])
                    } else {
                        info!("Spawning default shell");
                        session.spawn_shell()
                    }
                };

                match restart_result {
                    Ok(_) => {
                        info!("Shell restarted successfully");

                        // Update the PTY writer in the streaming server
                        let pty_writer = {
                            let session = self.pty_session.lock();
                            session.get_writer()
                        };

                        if let Some(writer) = pty_writer {
                            info!("Updated PTY writer in streaming server");
                            self.streaming_server.set_pty_writer(writer);
                        } else {
                            error!("Failed to get PTY writer after restart");
                        }
                    }
                    Err(e) => {
                        error!("Failed to restart shell: {} - will retry in 5s", e);
                        // Wait a bit before trying again
                        time::sleep(Duration::from_secs(5)).await;
                    }
                }
            } else if !self.restart_shell {
                // If restart is disabled, check if shell exited and break
                let session = self.pty_session.lock();

                if !session.is_running() {
                    info!("Shell exited and restart is disabled, stopping monitor");
                    break;
                }
            }

            // Check PTY status every 500ms
            time::sleep(Duration::from_millis(500)).await;
        }

        info!("PTY status monitor exiting");
    }

    /// Run the main event loop
    async fn run(&self) -> Result<()> {
        let announced = announced_size(&self.pty_session.lock());
        let resize_handle = {
            let state = self.clone_state();
            let announced = Arc::clone(&announced);
            tokio::spawn(async move {
                state.handle_resize_requests(announced).await;
            })
        };

        let status_handle = {
            let state = self.clone_state();
            tokio::spawn(async move {
                state.handle_pty_status().await;
            })
        };

        let stop_events = Arc::new(AtomicBool::new(false));
        {
            let stop = Arc::clone(&stop_events);
            let server = Arc::clone(&self.streaming_server);
            spawn_event_forwarder(
                "term-events-macro".to_string(),
                &self.pty_session.lock(),
                announced,
                move || !stop.load(Ordering::Relaxed),
                move |msg| server.broadcast(msg),
            )
            .context("Failed to start the terminal event forwarder")?;
        }

        // Wait for either Ctrl+C or PTY exit (when restart is disabled)
        tokio::select! {
            _ = signal::ctrl_c() => {
                info!("Received shutdown signal");
            }
            _ = status_handle => {
                // PTY exited and restart is disabled
                info!("Shell exited, shutting down server");
            }
        }

        // Signal broadcaster to shut down (prevents hang on shell exit)
        self.streaming_server
            .shutdown("Server shutting down".to_string());

        // Cancel background tasks
        resize_handle.abort();
        stop_events.store(true, Ordering::Relaxed);

        Ok(())
    }

    /// Clone the shared handles into a new ServerState
    fn clone_state(&self) -> Self {
        Self {
            pty_session: Arc::clone(&self.pty_session),
            streaming_server: Arc::clone(&self.streaming_server),
            resize_rx: Arc::clone(&self.resize_rx),
            shell_command: self.shell_command.clone(),
            restart_shell: self.restart_shell,
        }
    }
}

// =============================================================================
// Binary Session Factory (Multi-Session Support)
// =============================================================================

/// Factory for creating PTY-backed terminal sessions in the binary server.
///
/// Each session gets its own PtySession with an independent shell process.
pub struct BinarySessionFactory {
    /// Default shell command (None = auto-detect)
    default_shell: Option<String>,
    /// Scrollback buffer size for new terminals
    scrollback: usize,
    /// Theme to apply to new terminals
    theme: Option<Theme>,
    /// Whether to restart shells on exit
    restart_shell: bool,
    /// Per-session PTY sessions (session_id → PtySession)
    pub pty_sessions: Arc<parking_lot::RwLock<HashMap<String, Arc<Mutex<PtySession>>>>>,
    /// Reference to the streaming server (set after creation)
    streaming_server: Arc<parking_lot::RwLock<Option<Arc<StreamingServer>>>>,
    /// Whether to collect system resource statistics
    enable_system_stats: bool,
    /// System stats collection interval in seconds
    system_stats_interval_secs: u64,
}

impl BinarySessionFactory {
    /// Create a session factory carrying the server's shell, scrollback,
    /// theme, restart, and system-stats defaults.
    pub fn new(
        default_shell: Option<String>,
        scrollback: usize,
        theme: Option<Theme>,
        restart_shell: bool,
        enable_system_stats: bool,
        system_stats_interval_secs: u64,
    ) -> Self {
        Self {
            default_shell,
            scrollback,
            theme,
            restart_shell,
            pty_sessions: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            streaming_server: Arc::new(parking_lot::RwLock::new(None)),
            enable_system_stats,
            system_stats_interval_secs,
        }
    }

    /// Set the streaming server reference (called after server creation)
    pub fn set_streaming_server(&self, server: Arc<StreamingServer>) {
        *self.streaming_server.write() = Some(server);
    }
}

impl SessionFactory for BinarySessionFactory {
    fn create_session(
        &self,
        session_id: &str,
        cols: u16,
        rows: u16,
        shell_command: Option<&str>,
    ) -> std::result::Result<
        SessionFactoryResult,
        par_term_emu_core_rust::streaming::error::StreamingError,
    > {
        use par_term_emu_core_rust::streaming::error::StreamingError;

        info!("Creating session '{}' ({}x{})", session_id, cols, rows);

        // Create a new PtySession
        let pty_session = PtySession::new(cols as usize, rows as usize, self.scrollback);

        // Get the terminal and apply theme
        let terminal = pty_session.terminal();
        if let Some(ref theme) = self.theme {
            let mut term = terminal.write();
            theme.apply(&mut term);
        }

        let pty_session = Arc::new(Mutex::new(pty_session));

        // Spawn the shell
        {
            let mut session = pty_session.lock();
            let shell_cmd = shell_command.or(self.default_shell.as_deref());
            if let Some(cmd) = shell_cmd {
                session.spawn(cmd, &[]).map_err(|e| {
                    StreamingError::ServerError(format!(
                        "Failed to spawn shell '{}' for session '{}': {}",
                        cmd, session_id, e
                    ))
                })?;
            } else {
                session.spawn_shell().map_err(|e| {
                    StreamingError::ServerError(format!(
                        "Failed to spawn default shell for session '{}': {}",
                        session_id, e
                    ))
                })?;
            }
        }

        // Get PTY writer
        let pty_writer = {
            let session = pty_session.lock();
            session.get_writer()
        };

        // Store PTY session
        self.pty_sessions
            .write()
            .insert(session_id.to_string(), Arc::clone(&pty_session));

        Ok(SessionFactoryResult {
            terminal,
            pty_writer,
        })
    }

    fn setup_session(
        &self,
        session_id: &str,
        session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), par_term_emu_core_rust::streaming::error::StreamingError> {
        let pty_session = {
            let sessions = self.pty_sessions.read();
            sessions.get(session_id).cloned()
        };

        let pty_session = match pty_session {
            Some(s) => s,
            None => return Ok(()), // Already torn down
        };

        // Set up output callback
        let output_sender = session.get_output_sender();
        {
            let mut ps = pty_session.lock();
            ps.set_output_callback(Arc::new(move |data| {
                let text = String::from_utf8_lossy(data).to_string();
                let _ = output_sender
                    .try_send(par_term_emu_core_rust::streaming::session::OutputChunk::plain(text));
            }));
        }

        // Spawn resize handler for this session
        let resize_rx = session.get_resize_receiver();
        let pty_clone = Arc::clone(&pty_session);
        let session_id_clone = session_id.to_string();
        let server_ref = self.streaming_server.read().clone();
        let announced = announced_size(&pty_session.lock());
        let announced_by_handler = Arc::clone(&announced);
        tokio::spawn(async move {
            let terminal = pty_clone.lock().terminal();
            let mut rx = resize_rx.lock().await;
            while let Some((cols, rows)) = rx.recv().await {
                info!(
                    "Resizing session '{}' to {}x{}",
                    session_id_clone, cols, rows
                );
                let mut announced = announced_by_handler.lock();
                let resized = pty_clone.lock().resize(cols, rows);
                if let Err(e) = resized {
                    error!(
                        "Failed to resize PTY for session '{}': {}",
                        session_id_clone, e
                    );
                    continue;
                }
                // Broadcast resize to clients in this session
                if let Some(ref server) = server_ref {
                    announce_resize(&mut announced, &terminal, (cols, rows), |msg| {
                        server.send_to_session(&session_id_clone, msg)
                    });
                }
            }
        });

        // Spawn PTY status monitor (restart logic)
        let pty_clone = Arc::clone(&pty_session);
        let session_id_clone = session_id.to_string();
        let restart_shell = self.restart_shell;
        let default_shell = self.default_shell.clone();
        let server_ref = self.streaming_server.read().clone();
        tokio::spawn(async move {
            loop {
                let should_restart = {
                    let ps = pty_clone.lock();
                    if !ps.is_running() {
                        info!(
                            "Session '{}' shell exited (restart={})",
                            session_id_clone, restart_shell
                        );
                        restart_shell
                    } else {
                        false
                    }
                };

                if should_restart {
                    time::sleep(Duration::from_millis(500)).await;
                    info!("Restarting shell for session '{}'", session_id_clone);

                    let restart_result = {
                        let mut ps = pty_clone.lock();
                        if let Some(ref shell) = default_shell {
                            ps.spawn(shell, &[])
                        } else {
                            ps.spawn_shell()
                        }
                    };

                    match restart_result {
                        Ok(_) => {
                            info!("Shell restarted for session '{}'", session_id_clone);
                            // Update PTY writer
                            let pty_writer = {
                                let ps = pty_clone.lock();
                                ps.get_writer()
                            };
                            if let Some(ref server) = server_ref {
                                if let Some(session) = server.get_session(&session_id_clone) {
                                    if let Some(writer) = pty_writer {
                                        session.set_pty_writer(writer);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            error!(
                                "Failed to restart shell for session '{}': {} - retrying in 5s",
                                session_id_clone, e
                            );
                            time::sleep(Duration::from_secs(5)).await;
                        }
                    }
                } else if !restart_shell {
                    let ps = pty_clone.lock();
                    if !ps.is_running() {
                        info!(
                            "Session '{}' shell exited and restart disabled",
                            session_id_clone
                        );
                        drop(ps); // Drop mutex guard before close_session to avoid deadlock
                        if let Some(ref server) = server_ref {
                            server.close_session(&session_id_clone, "Shell exited".to_string());
                        }
                        break;
                    }
                }

                time::sleep(Duration::from_millis(500)).await;
            }
        });

        // Forward this session's terminal events until teardown removes
        // this PTY session from the factory. The server is held weakly: the
        // server owns this factory.
        {
            let sessions = Arc::clone(&self.pty_sessions);
            let this_session = Arc::downgrade(&pty_session);
            let owner_id = session_id.to_string();
            let target_id = session_id.to_string();
            let server = self.streaming_server.read().as_ref().map(Arc::downgrade);
            spawn_event_forwarder(
                format!("term-events-{session_id}"),
                &pty_session.lock(),
                announced,
                move || {
                    sessions
                        .read()
                        .get(&owner_id)
                        .is_some_and(|s| std::ptr::eq(Arc::as_ptr(s), this_session.as_ptr()))
                },
                move |msg| {
                    if let Some(server) = server.as_ref().and_then(std::sync::Weak::upgrade) {
                        server.send_to_session(&target_id, msg);
                    }
                },
            )
            .map_err(|e| {
                par_term_emu_core_rust::streaming::error::StreamingError::ServerError(format!(
                    "Failed to start the event forwarder for session '{session_id}': {e}"
                ))
            })?;
        }

        // Spawn system stats collection task if enabled
        if self.enable_system_stats {
            let session_id_clone = session_id.to_string();
            let server_ref = self.streaming_server.read().clone();
            let interval_secs = self.system_stats_interval_secs;
            tokio::spawn(async move {
                use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, Networks, RefreshKind};

                let refresh_kind = RefreshKind::nothing()
                    .with_cpu(CpuRefreshKind::everything())
                    .with_memory(MemoryRefreshKind::everything());
                let (mut sys, mut disks, mut networks) = match (
                    sysinfo::System::new_with_specifics(refresh_kind),
                    Disks::new_with_refreshed_list(),
                    Networks::new_with_refreshed_list(),
                ) {
                    (Ok(sys), Ok(disks), Ok(networks)) => (sys, disks, networks),
                    errs => {
                        error!("system stats task disabled: sysinfo init failed: {errs:?}");
                        return;
                    }
                };

                // Collect static info once
                let hostname = sysinfo::System::host_name().ok();
                let os_name = sysinfo::System::name().ok();
                let os_version = sysinfo::System::os_version().ok();
                let kernel_version = sysinfo::System::kernel_version().ok();

                // Initial CPU refresh for baseline (first reading is always 0%)
                sys.refresh_specifics(refresh_kind);

                let mut interval = tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
                // Skip first tick (happens immediately, CPU would be 0%)
                interval.tick().await;

                loop {
                    interval.tick().await;

                    let server = match server_ref {
                        Some(ref s) => s,
                        None => continue,
                    };

                    // Refresh all metrics
                    sys.refresh_specifics(refresh_kind);
                    disks.refresh(true);
                    networks.refresh(true);

                    // Build CPU stats
                    let cpu = {
                        let global = sys.global_cpu_usage();
                        let cores = sysinfo::System::physical_core_count().unwrap_or(0) as u32;
                        let per_core: Vec<f64> =
                            sys.cpus().iter().map(|c| c.usage() as f64).collect();
                        let brand = sys.cpus().first().map(|c| c.brand().to_string());
                        let freq = sys.cpus().first().map(|c| c.frequency());
                        par_term_emu_core_rust::streaming::protocol::CpuStats {
                            overall_usage_percent: global as f64,
                            physical_core_count: cores,
                            per_core_usage_percent: per_core,
                            brand,
                            frequency_mhz: freq,
                        }
                    };

                    // Build memory stats
                    let memory = par_term_emu_core_rust::streaming::protocol::MemoryStats {
                        total_bytes: sys.total_memory(),
                        used_bytes: sys.used_memory(),
                        available_bytes: sys.available_memory(),
                        swap_total_bytes: sys.total_swap(),
                        swap_used_bytes: sys.used_swap(),
                    };

                    // Build disk stats
                    let disk_stats: Vec<par_term_emu_core_rust::streaming::protocol::DiskStats> =
                        disks
                            .iter()
                            .map(|d| par_term_emu_core_rust::streaming::protocol::DiskStats {
                                name: d.name().to_string_lossy().to_string(),
                                mount_point: d.mount_point().to_string_lossy().to_string(),
                                total_bytes: d.total_space(),
                                available_bytes: d.available_space(),
                                kind: format!("{:?}", d.kind()),
                                file_system: d.file_system().to_string_lossy().to_string(),
                                is_removable: d.is_removable(),
                            })
                            .collect();

                    // Build network stats
                    let network_stats: Vec<
                        par_term_emu_core_rust::streaming::protocol::NetworkInterfaceStats,
                    > = networks
                        .iter()
                        .map(|(name, data)| {
                            par_term_emu_core_rust::streaming::protocol::NetworkInterfaceStats {
                                name: name.to_string_lossy().to_string(),
                                received_bytes: data.received(),
                                transmitted_bytes: data.transmitted(),
                                total_received_bytes: data.total_received(),
                                total_transmitted_bytes: data.total_transmitted(),
                                packets_received: data.packets_received(),
                                packets_transmitted: data.packets_transmitted(),
                                errors_received: data.errors_on_received(),
                                errors_transmitted: data.errors_on_transmitted(),
                            }
                        })
                        .collect();

                    // Build load average
                    let load_avg = sysinfo::System::load_average().unwrap_or_default();
                    let load_average = par_term_emu_core_rust::streaming::protocol::LoadAverage {
                        one_minute: load_avg.one,
                        five_minutes: load_avg.five,
                        fifteen_minutes: load_avg.fifteen,
                    };

                    let uptime = sysinfo::System::uptime().unwrap_or(0);
                    let timestamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .ok();

                    let msg =
                        par_term_emu_core_rust::streaming::protocol::ServerMessage::system_stats(
                            Some(cpu),
                            Some(memory),
                            disk_stats,
                            network_stats,
                            Some(load_average),
                            hostname.clone(),
                            os_name.clone(),
                            os_version.clone(),
                            kernel_version.clone(),
                            Some(uptime),
                            timestamp,
                        );

                    server.send_to_session(&session_id_clone, msg);
                }
            });
        }

        Ok(())
    }

    fn is_session_alive(&self, session_id: &str) -> bool {
        self.pty_sessions
            .read()
            .get(session_id)
            .map(|ps| ps.lock().is_running())
            .unwrap_or(false)
    }

    fn teardown_session(&self, session_id: &str) {
        info!("Tearing down session '{}'", session_id);
        if let Some(pty_session) = self.pty_sessions.write().remove(session_id) {
            // Try to gracefully exit the shell
            let ps = pty_session.lock();
            if ps.is_running() {
                if let Some(writer) = ps.get_writer() {
                    let mut w = writer.lock();
                    let _ = w.write_all(b"exit\n");
                    let _ = w.flush();
                }
            }
        }
    }
}

/// Determine if a password string looks like an htpasswd hash
fn looks_like_hash(s: &str) -> bool {
    // bcrypt: $2a$, $2b$, $2y$
    // apr1: $apr1$
    // MD5 crypt: $1$
    // SHA1: {SHA}
    s.starts_with("$2a$")
        || s.starts_with("$2b$")
        || s.starts_with("$2y$")
        || s.starts_with("$apr1$")
        || s.starts_with("$1$")
        || s.starts_with("{SHA}")
}

/// True if `s` carries a bcrypt prefix (the set `verify_htpasswd_hash` accepts).
fn is_bcrypt(s: &str) -> bool {
    s.starts_with("$2a$") || s.starts_with("$2b$") || s.starts_with("$2y$") || s.starts_with("$2x$")
}

/// True if `host` binds only to the loopback interface (not reachable from the network).
///
/// Only the exact name `localhost` or an IP literal that parses as loopback
/// (`127.0.0.0/8`, `::1`, optionally bracketed) qualifies — a hostname such
/// as `127.example.com` resolves anywhere, so it never suppresses the
/// unauthenticated-bind warning (SEC-005).
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if h == "localhost" {
        return true;
    }
    let literal = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    // ST-028: every loopback spelling passes the gate — a `%zone` suffix
    // (`::1%lo`) is stripped before parsing, and an IPv4-mapped address
    // (`::ffff:127.0.0.1`) answers for its embedded IPv4.
    let literal = literal.split('%').next().unwrap_or(literal);
    literal
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| match ip {
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
        })
}

/// Render text safely for terminal/log output (ST-027): control characters
/// (C0/C1) print escaped (`\u{1b}`-style), so a hostile argument value
/// cannot emit OSC/CSI sequences into the operator's terminal or a log.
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

/// Resolve the WebSocket API key from CLI arguments
///
/// `--api-key-file` loads the secret from disk (first line, trimmed) so it
/// never appears in `ps` output or shell history. A loose file mode warns
/// (mirroring `--http-password-file`); error messages never echo the key
/// (SEC-009/SEC-201).
pub fn resolve_api_key(args: &Args) -> Result<Option<String>> {
    let Some(path) = &args.api_key_file else {
        if args.api_key.as_ref().is_some_and(|k| k.trim().is_empty()) {
            anyhow::bail!("API key is empty: check --api-key / PAR_TERM_API_KEY");
        }
        return Ok(args.api_key.clone());
    };

    // Validate file permissions (should not be world/group readable)
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mode = metadata.mode();
            if mode & 0o077 != 0 {
                warn!(
                    "API key file {} has insecure permissions {:o}. \
                     Consider restricting to owner-only (chmod 600).",
                    escape_ctl(path),
                    mode & 0o777
                );
            }
        }
    }

    // Read key from file (first line)
    let file = fs::File::open(path).context(format!("Failed to open API key file: {}", path))?;
    let first_line = BufReader::new(file)
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("API key file is empty: {}", path))?
        .context(format!("Failed to read API key file: {}", path))?;

    let key = first_line.trim();
    if key.is_empty() {
        anyhow::bail!("API key file contains an empty first line: {}", path);
    }
    Ok(Some(key.to_string()))
}

/// Resolve HTTP Basic Auth configuration from CLI arguments
///
/// Priority: password_file > password_hash > password
pub fn resolve_http_basic_auth(args: &Args) -> Result<Option<HttpBasicAuthConfig>> {
    // If no username is provided, no auth is configured
    let username = match &args.http_user {
        Some(u) => u.clone(),
        None => {
            // Check if any password options are provided without a username
            if args.http_password.is_some()
                || args.http_password_hash.is_some()
                || args.http_password_file.is_some()
            {
                anyhow::bail!(
                    "HTTP Basic Auth password options require --http-user to be specified"
                );
            }
            return Ok(None);
        }
    };

    // Priority: file > hash > clear text
    let auth: HttpBasicAuthConfig = if let Some(ref file_path) = args.http_password_file {
        // Validate file permissions (should not be world/group readable)
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let Ok(metadata) = fs::metadata(file_path) {
                let mode = metadata.mode();
                if mode & 0o077 != 0 {
                    warn!(
                        "Password file {} has insecure permissions {:o}. \
                         Consider restricting to owner-only (chmod 600).",
                        file_path,
                        mode & 0o777
                    );
                }
            }
        }

        // Read password from file (first line)
        let file = fs::File::open(file_path)
            .context(format!("Failed to open password file: {}", file_path))?;
        let reader = BufReader::new(file);
        let first_line = reader
            .lines()
            .next()
            .ok_or_else(|| anyhow::anyhow!("Password file is empty: {}", file_path))?
            .context("Failed to read password file")?;

        let password_value = first_line.trim();
        if password_value.is_empty() {
            anyhow::bail!("Password file contains empty line: {}", file_path);
        }

        // Determine if it's a hash or clear text
        if looks_like_hash(password_value) {
            info!("Using password hash from file: {}", file_path);
            HttpBasicAuthConfig::with_hash(username, password_value.to_string())
        } else {
            info!("Using clear text password from file: {}", file_path);
            HttpBasicAuthConfig::with_password(username, password_value.to_string())
        }
    } else if let Some(ref hash) = args.http_password_hash {
        info!("Using password hash from argument/environment");
        HttpBasicAuthConfig::with_hash(username, hash.clone())
    } else if let Some(ref password) = args.http_password {
        info!("Using clear text password from argument/environment");
        HttpBasicAuthConfig::with_password(username, password.clone())
    } else {
        // Username provided but no password - this is an error
        anyhow::bail!(
            "--http-user requires one of: --http-password, --http-password-hash, or --http-password-file"
        );
    };

    // Error messages must never echo the password or hash (SEC-009/SEC-201).
    if args.require_bcrypt {
        match &auth.password {
            PasswordConfig::ClearText(_) => anyhow::bail!(
                "--require-bcrypt: HTTP Basic Auth for user '{}' is a cleartext password; \
                 supply a bcrypt hash (`htpasswd -nB {}`)",
                auth.username,
                auth.username
            ),
            PasswordConfig::Hash(h) => {
                if let Some(format) = legacy_hash_format(h) {
                    anyhow::bail!(
                        "--require-bcrypt: HTTP Basic Auth for user '{}' uses legacy hash format \
                         {format}; regenerate it with `htpasswd -nB {}`",
                        auth.username,
                        auth.username
                    );
                }
                if !is_bcrypt(h) {
                    anyhow::bail!(
                        "--require-bcrypt: HTTP Basic Auth for user '{}' is not a bcrypt hash",
                        auth.username
                    );
                }
            }
        }
    } else if !args.allow_legacy_hash {
        // SEC-003: legacy formats are refused by default; --allow-legacy-hash
        // is the explicit opt-out for deployments that cannot regenerate yet.
        if let PasswordConfig::Hash(h) = &auth.password {
            if let Some(format) = legacy_hash_format(h) {
                anyhow::bail!(
                    "HTTP Basic Auth for user '{}' uses legacy hash format {format}, which is \
                     refused by default; regenerate it with `htpasswd -nB {}` or pass \
                     --allow-legacy-hash (PAR_TERM_ALLOW_LEGACY_HASH) to accept it",
                    auth.username,
                    auth.username
                );
            }
        }
    }

    Ok(Some(auth))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A BEL printed by the child reaches `deliver` as a bell message, and
    /// clearing `keep_running` stops the forwarder thread.
    #[test]
    fn event_forwarder_delivers_a_bell_and_stops() {
        let mut session = PtySession::new(80, 24, 100);
        let running = Arc::new(AtomicBool::new(true));
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let running = Arc::clone(&running);
            spawn_event_forwarder(
                "term-events-test".to_string(),
                &session,
                announced_size(&session),
                move || running.load(Ordering::Relaxed),
                move |msg| {
                    let _ = tx.send(msg);
                },
            )
            .expect("forwarder thread");
        }
        session
            .spawn("/bin/sh", &["-c", "printf '\\007'; sleep 5"])
            .expect("spawn");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(ServerMessage::Bell) => break,
                Ok(_) => continue,
                Err(e) => panic!("no bell message within 10 s: {e}"),
            }
        }

        running.store(false, Ordering::Relaxed);
        // The thread exits within one idle wake and drops its sender.
        let deadline = Instant::now() + EVENT_IDLE_WAKE * 3;
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(_) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    panic!("forwarder still running after keep_running went false")
                }
            }
        }
    }

    /// RC-042: each resize is announced once, with the current size, whether
    /// or not a client asked for it.
    #[test]
    fn each_resize_is_announced_once() {
        let mut session = PtySession::new(80, 24, 100);
        let announced = announced_size(&session);
        let terminal = session.terminal();
        let running = Arc::new(AtomicBool::new(true));
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let running = Arc::clone(&running);
            let tx = tx.clone();
            spawn_event_forwarder(
                "term-events-resize".to_string(),
                &session,
                Arc::clone(&announced),
                move || running.load(Ordering::Relaxed),
                move |msg| {
                    let _ = tx.send(msg);
                },
            )
            .expect("forwarder thread");
        }
        let sizes = |wait: Duration| {
            let end = Instant::now() + wait;
            let mut seen = Vec::new();
            while let Ok(msg) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                if let ServerMessage::Resize { cols, rows } = msg {
                    seen.push((cols, rows));
                }
            }
            seen
        };

        // Not from a client: the forwarder announces it.
        terminal.write().resize(100, 30);
        assert_eq!(sizes(EVENT_IDLE_WAKE * 3), [(100, 30)]);

        // The handler's path: the forwarder must not repeat it.
        {
            let mut announced = announced.lock();
            terminal.write().resize(90, 20);
            announce_size(&mut announced, &terminal, |msg| {
                let _ = tx.send(msg);
            });
        }
        assert_eq!(sizes(EVENT_IDLE_WAKE * 3), [(90, 20)]);
        running.store(false, Ordering::Relaxed);
        session.kill().ok();
    }
}

#[cfg(test)]
mod resize_announcement_tests {
    use super::*;

    /// RC-042: a client answers each Resize with a Refresh, which repaints
    /// every viewer, so only news is broadcast.
    #[test]
    fn only_a_changed_or_adjusted_size_is_announced() {
        let session = PtySession::new(80, 24, 100);
        let announced = announced_size(&session);
        let terminal = session.terminal();
        let request = |cols: u16, rows: u16, result: (usize, usize)| {
            terminal.write().resize(result.0, result.1);
            let mut sent = None;
            announce_resize(&mut announced.lock(), &terminal, (cols, rows), |msg| {
                if let ServerMessage::Resize { cols, rows } = msg {
                    sent = Some((cols, rows));
                }
            });
            sent
        };
        assert_eq!(request(80, 24, (80, 24)), None, "the current size");
        assert_eq!(request(100, 30, (100, 30)), Some((100, 30)), "a change");
        assert_eq!(request(100, 30, (100, 30)), None, "the same again");
        assert_eq!(request(900, 30, (100, 30)), Some((100, 30)), "adjusted");
    }
}

#[cfg(test)]
mod loopback_host_tests {
    use super::is_loopback_host;

    #[test]
    fn loopback_literals_are_loopback() {
        for host in [
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "[::1]",
            "localhost",
            " LOCALHOST ",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
    }

    /// SEC-005: a hostname that merely starts with `127.` is not loopback.
    #[test]
    fn prefixed_hostnames_and_routable_addresses_are_not_loopback() {
        for host in [
            "127.example.com",
            "127.0.0.1.nip.io",
            "0.0.0.0",
            "::",
            "192.168.1.5",
            "localhost.example.com",
            "",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}

#[cfg(test)]
mod require_bcrypt_tests {
    use super::*;
    use clap::Parser;

    const LEGACY: [&str; 3] = [
        "{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g=",
        "$apr1$salt$Xxd1irWT9ycqoYxGFn4cb.",
        "$1$salt$qJH7.N4xYta3aEG/dfqo/0",
    ];

    fn args(extra: &[&str]) -> Args {
        Args::try_parse_from(
            ["par-term-streamer", "--http-user", "admin"]
                .into_iter()
                .chain(extra.iter().copied()),
        )
        .expect("args parse")
    }

    #[test]
    fn require_bcrypt_rejects_legacy_hashes_without_echoing_them() {
        for hash in LEGACY {
            let err =
                resolve_http_basic_auth(&args(&["--http-password-hash", hash, "--require-bcrypt"]))
                    .expect_err("legacy hash must be refused");
            let msg = format!("{err:#}");
            assert!(msg.contains("--require-bcrypt"), "{msg}");
            assert!(!msg.contains(hash), "error leaked the hash: {msg}");
        }
    }

    #[test]
    fn require_bcrypt_rejects_cleartext_without_echoing_it() {
        let err =
            resolve_http_basic_auth(&args(&["--http-password", "secret", "--require-bcrypt"]))
                .expect_err("cleartext must be refused");
        let msg = format!("{err:#}");
        assert!(msg.contains("--require-bcrypt"), "{msg}");
        assert!(!msg.contains("secret"), "error leaked the password: {msg}");
    }

    #[test]
    fn require_bcrypt_rejects_unrecognized_hash() {
        let err = resolve_http_basic_auth(&args(&[
            "--http-password-hash",
            "not-a-hash",
            "--require-bcrypt",
        ]))
        .expect_err("non-bcrypt hash must be refused");
        assert!(!format!("{err:#}").contains("not-a-hash"));
    }

    #[test]
    fn require_bcrypt_accepts_bcrypt() {
        let hash = bcrypt::hash("pw", 4).expect("bcrypt hash");
        let auth =
            resolve_http_basic_auth(&args(&["--http-password-hash", &hash, "--require-bcrypt"]))
                .expect("bcrypt accepted");
        assert!(auth.is_some());
    }

    /// SEC-003: legacy hashes are refused by default, without echoing them.
    #[test]
    fn legacy_hashes_are_refused_by_default() {
        for hash in LEGACY {
            let err = resolve_http_basic_auth(&args(&["--http-password-hash", hash]))
                .expect_err("legacy hash refused by default");
            let msg = format!("{err:#}");
            assert!(msg.contains("--allow-legacy-hash"), "{msg}");
            assert!(!msg.contains(hash), "error leaked the hash: {msg}");
        }
    }

    #[test]
    fn allow_legacy_hash_keeps_legacy_hashes_accepted() {
        for hash in LEGACY {
            let auth = resolve_http_basic_auth(&args(&[
                "--http-password-hash",
                hash,
                "--allow-legacy-hash",
            ]))
            .expect("legacy hash accepted with the opt-out");
            assert!(auth.is_some());
        }
    }

    #[test]
    fn default_still_accepts_cleartext_and_bcrypt() {
        assert!(resolve_http_basic_auth(&args(&["--http-password", "pw"]))
            .expect("cleartext accepted by default")
            .is_some());
        let hash = bcrypt::hash("pw", 4).expect("bcrypt hash");
        assert!(
            resolve_http_basic_auth(&args(&["--http-password-hash", &hash]))
                .expect("bcrypt accepted by default")
                .is_some()
        );
    }

    #[test]
    fn require_bcrypt_rejects_legacy_hash_from_password_file() {
        let mut file = tempfile::NamedTempFile::new().expect("tempfile");
        writeln!(file, "$apr1$salt$Xxd1irWT9ycqoYxGFn4cb.").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(file.path(), fs::Permissions::from_mode(0o600)).expect("chmod");
        }
        let path = file.path().to_str().expect("utf-8 path");
        let err =
            resolve_http_basic_auth(&args(&["--http-password-file", path, "--require-bcrypt"]))
                .expect_err("legacy hash in file must be refused");
        assert!(format!("{err:#}").contains("--require-bcrypt"));
    }

    #[test]
    fn api_key_file_loads_first_line_trimmed() {
        let mut file = tempfile::NamedTempFile::new().expect("tempfile");
        writeln!(file, "streamer-secret\n").expect("write");
        let path = file.path().to_str().expect("utf-8 path");
        let key = resolve_api_key(&args(&["--api-key-file", path]))
            .expect("file key resolves")
            .expect("key present");
        assert_eq!(key, "streamer-secret");
    }

    #[test]
    fn api_key_without_file_form_passes_through() {
        assert_eq!(
            resolve_api_key(&args(&["--api-key", "inline"])).expect("inline key resolves"),
            Some("inline".to_string())
        );
        assert_eq!(resolve_api_key(&args(&[])).expect("no key resolves"), None);
    }

    #[test]
    fn empty_api_key_is_refused() {
        for key in ["--api-key=", "--api-key=  "] {
            let err = resolve_api_key(&args(&[key])).expect_err("empty key refused");
            assert!(err.to_string().contains("PAR_TERM_API_KEY"), "{err}");
        }
    }

    #[test]
    fn api_key_file_missing_and_empty_are_refused() {
        let err = format!(
            "{:#}",
            resolve_api_key(&args(&["--api-key-file", "/nonexistent/ptecr-key"]))
                .expect_err("missing file refused")
        );
        assert!(err.contains("Failed to open API key file"), "{err}");

        let mut file = tempfile::NamedTempFile::new().expect("tempfile");
        writeln!(file).expect("write empty line");
        let path = file.path().to_str().expect("utf-8 path");
        let err = format!(
            "{:#}",
            resolve_api_key(&args(&["--api-key-file", path]))
                .expect_err("empty first line refused")
        );
        assert!(err.contains("empty first line"), "{err}");
    }

    #[test]
    fn api_key_file_conflicts_with_api_key() {
        assert!(
            Args::try_parse_from([
                "par-term-streamer",
                "--api-key",
                "a",
                "--api-key-file",
                "/tmp/x"
            ])
            .is_err(),
            "both forms must refuse at parse time"
        );
    }
}

#[cfg(test)]
mod cli_hardening_tests {
    use super::*;

    /// ST-028: every loopback spelling passes the gate; a mapped or
    /// zone-suffixed non-loopback address still fails it.
    #[test]
    fn loopback_gate_recognises_every_ipv6_spelling() {
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("0:0:0:0:0:0:0:1"));
        assert!(is_loopback_host("::ffff:127.0.0.1"));
        assert!(is_loopback_host("::1%lo"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(!is_loopback_host("192.168.1.10"));
        assert!(!is_loopback_host("::ffff:192.168.1.10"));
        assert!(!is_loopback_host("example.com"));
    }

    /// ST-027: escaped text carries no control bytes.
    #[test]
    fn escape_ctl_never_emits_control_bytes() {
        let escaped = escape_ctl("\u{1b}]0;x\u{7}");
        assert!(!escaped.chars().any(char::is_control), "{escaped:?}");
        assert_eq!(escape_ctl("plain/path.txt"), "plain/path.txt");
    }
}
