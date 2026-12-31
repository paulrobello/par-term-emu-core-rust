//! Server bootstrap for the standalone streaming server (ARC-005 split).
//!
//! Run-mode resolution, the macro-mode event loop state, the multi-session
//! PTY factory, and HTTP Basic Auth resolution. `main()` sequences these;
//! this module owns the wiring.

use anyhow::{Context, Result};
use par_term_emu_core_rust::macros::Macro;
use par_term_emu_core_rust::pty_session::PtySession;
use par_term_emu_core_rust::streaming::auth_hash::legacy_hash_format;
use par_term_emu_core_rust::streaming::{
    HttpBasicAuthConfig, OutputProducer, PasswordConfig, SessionFactory, SessionFactoryResult,
    StreamSessionState, StreamingServer,
};
use parking_lot::Mutex;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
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
        /// The loaded macro.
        macro_data: Macro,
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

/// Wire `session`'s output and size changes through `producer`, the only
/// path to the viewers, so they arrive in the order the terminal applied them.
pub fn forward_output(session: &mut PtySession, producer: &Arc<OutputProducer>) {
    let pump = Arc::clone(producer);
    session.set_output_callback(Arc::new(move |_| pump.pump()));
    let queue = Arc::clone(producer);
    session.set_applied_output_callback(Arc::new(move |data, size| match data {
        Some(data) => queue.applied(data, size),
        None => {
            queue.finish();
            queue.pump();
        }
    }));
}

/// Send what is queued from an async task, which must not block.
fn pump_detached(producer: &Arc<OutputProducer>) {
    let producer = Arc::clone(producer);
    tokio::task::spawn_blocking(move || producer.pump());
}

/// `size`, or the last one queued behind it: applying those a newer request
/// replaced would keep the pane changing size long after a burst.
fn newest_size(rx: &mut mpsc::UnboundedReceiver<(u16, u16)>, size: (u16, u16)) -> (u16, u16) {
    std::iter::from_fn(|| rx.try_recv().ok())
        .last()
        .unwrap_or(size)
}

/// Apply a client's resize request. The applied-output hook announces a
/// change; a request the terminal adjusted back to its old size is answered
/// here so that client learns the real size.
fn apply_resize(
    pty: &Mutex<PtySession>,
    producer: &OutputProducer,
    (cols, rows): (u16, u16),
) -> Result<(), par_term_emu_core_rust::pty_error::PtyError> {
    let terminal = pty.lock().terminal();
    let before = terminal.read().size();
    pty.lock().resize(cols, rows)?;
    let size = terminal.read().size();
    if size == before && size != (usize::from(cols), usize::from(rows)) {
        producer.resize(size);
    }
    Ok(())
}

/// Forward a PTY session's terminal events to clients on a named thread.
///
/// Woken by the PTY's applied-output signal instead of a timer: an idle
/// session costs one wake per [`EVENT_IDLE_WAKE`], not 20 per second, and a
/// poll takes only the terminal lock, never the `PtySession` mutex. Every
/// wake, the idle one included, drains `poll_events`, which also bounds
/// the terminal's event queue (`ZoneScrolledOut` itself now surfaces during
/// `process()`/`apply_action(s)`, so the drain here is the bound, not the
/// event source). Each message goes to the viewers through `producer`, behind
/// the output that raised it; the thread exits once `keep_running` is false.
///
/// A resize made outside the PTY session is announced within one wake.
fn spawn_event_forwarder(
    name: String,
    session: &PtySession,
    producer: Arc<OutputProducer>,
    keep_running: impl Fn() -> bool + Send + 'static,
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
            producer.queue_events(&mut terminal.write());
            last_poll = Instant::now();
            producer.pump();
        }
    })?;
    Ok(())
}

/// Resolve the run mode from CLI arguments, creating the macro-mode PTY
/// session (with the theme and the macro's variables applied) when
/// `--macro-file` is given.
pub fn resolve_run_mode(
    args: &Args,
    cols: u16,
    rows: u16,
    theme: &Theme,
    macro_data: Option<Macro>,
) -> RunMode {
    match macro_data {
        Some(macro_data) => {
            info!("Creating PTY session for macro mode ({}x{})", cols, rows);
            let mut ps = PtySession::new(cols as usize, rows as usize, args.scrollback);
            apply_macro_env(&mut ps, &macro_data.env);
            let terminal = ps.terminal();
            {
                let mut term = terminal.write();
                theme.apply(&mut term);
            }
            RunMode::Macro {
                macro_data,
                pty_session: Arc::new(Mutex::new(ps)),
            }
        }
        None => RunMode::Shell,
    }
}

/// Whether a macro may set `name` for the shell it plays into. A macro file
/// types into that shell; it does not choose what the loader or the shell
/// runs before it.
fn macro_may_set(name: &str) -> bool {
    const REFUSED: [&str; 10] = [
        "BASH_ENV",
        "BASHOPTS",
        "ENV",
        "IFS",
        "PATH",
        "PROMPT_COMMAND",
        "PS4",
        "SHELLOPTS",
        "ZDOTDIR",
        "HOME",
    ];
    !name.is_empty()
        && !name.contains(['=', '\0'])
        && !["LD_", "DYLD_", "BASH_FUNC_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        && !REFUSED.contains(&name)
}

/// Give the macro's shell the variables it was recorded with. Names are
/// logged, values never.
fn apply_macro_env(pty: &mut PtySession, env: &HashMap<String, String>) {
    let mut skipped = Vec::new();
    for (name, value) in env {
        if macro_may_set(name) && !value.contains('\0') {
            pty.set_env(name, value);
        } else {
            skipped.push(escape_ctl(name));
        }
    }
    if !skipped.is_empty() {
        skipped.sort();
        warn!("Macro variables not applied: {}", skipped.join(", "));
    }
}

/// The stats interval in seconds, from 1 to 24 hours as `/stats` holds it. A
/// longer period overflows the timer's deadline.
pub fn clamp_stats_interval(secs: u64) -> u64 {
    secs.clamp(1, 24 * 60 * 60)
}

/// Send the host's resource statistics to the viewers of every session each
/// `interval_secs`, until aborted.
pub async fn collect_system_stats(server: Arc<StreamingServer>, interval_secs: u64) {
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

    let mut interval = time::interval(Duration::from_secs(interval_secs));
    // Skip first tick (happens immediately, CPU would be 0%)
    interval.tick().await;

    loop {
        interval.tick().await;

        // Refresh all metrics
        sys.refresh_specifics(refresh_kind);
        disks.refresh(true);
        networks.refresh(true);

        // Build CPU stats
        let cpu = {
            let global = sys.global_cpu_usage();
            let cores = sysinfo::System::physical_core_count().unwrap_or(0) as u32;
            let per_core: Vec<f64> = sys.cpus().iter().map(|c| c.usage() as f64).collect();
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
        let disk_stats: Vec<par_term_emu_core_rust::streaming::protocol::DiskStats> = disks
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
        let network_stats: Vec<par_term_emu_core_rust::streaming::protocol::NetworkInterfaceStats> =
            networks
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

        let msg = par_term_emu_core_rust::streaming::protocol::ServerMessage::system_stats(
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

        server.broadcast_all(msg);
    }
}

/// Run the macro-mode event loop (resize handling, PTY monitoring, event
/// polling) until Ctrl+C or PTY exit.
pub async fn run_macro_mode(
    pty_session: Arc<Mutex<PtySession>>,
    streaming_server: Arc<StreamingServer>,
    producer: Arc<OutputProducer>,
    shell_command: Option<String>,
) -> Result<()> {
    let resize_rx = streaming_server.get_resize_receiver();
    let state = ServerState::new(
        pty_session,
        streaming_server,
        producer,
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
    producer: Arc<OutputProducer>,
    resize_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>>,
    shell_command: Option<String>,
    restart_shell: bool,
}

impl ServerState {
    /// Create new server state
    fn new(
        pty_session: Arc<Mutex<PtySession>>,
        streaming_server: Arc<StreamingServer>,
        producer: Arc<OutputProducer>,
        resize_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<(u16, u16)>>>,
        shell_command: Option<String>,
        restart_shell: bool,
    ) -> Self {
        Self {
            pty_session,
            streaming_server,
            producer,
            resize_rx,
            shell_command,
            restart_shell,
        }
    }

    /// Handle resize requests from clients
    async fn handle_resize_requests(&self) {
        let mut rx = self.resize_rx.lock().await;

        while let Some(size) = rx.recv().await {
            let (cols, rows) = newest_size(&mut rx, size);
            info!("Resizing terminal to {}x{}", cols, rows);

            if let Err(e) = apply_resize(&self.pty_session, &self.producer, (cols, rows)) {
                error!("Failed to resize PTY: {}", e);
                continue;
            }
            pump_detached(&self.producer);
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
                        info!("Spawning custom shell: {}", escape_ctl(shell));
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
        let resize_handle = {
            let state = self.clone_state();
            tokio::spawn(async move {
                state.handle_resize_requests().await;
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
            spawn_event_forwarder(
                "term-events-macro".to_string(),
                &self.pty_session.lock(),
                Arc::clone(&self.producer),
                move || !stop.load(Ordering::Relaxed),
            )
            .context("Failed to start the terminal event forwarder")?;
        }

        // Wait for either a shutdown signal or PTY exit (when restart is disabled)
        tokio::select! {
            result = crate::wait_for_shutdown_signal() => result?,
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
            producer: Arc::clone(&self.producer),
            resize_rx: Arc::clone(&self.resize_rx),
            shell_command: self.shell_command.clone(),
            restart_shell: self.restart_shell,
        }
    }
}

// =============================================================================
// Binary Session Factory (Multi-Session Support)
// =============================================================================

fn spawn_command(
    pty: &mut PtySession,
    program: &str,
    args: &[String],
) -> std::result::Result<(), par_term_emu_core_rust::pty_error::PtyError> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    pty.spawn(program, &args)
}

/// What a preset's value runs.
#[derive(Debug, PartialEq)]
pub struct PresetCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Whether `program` names an executable file, on `PATH` or as given.
    pub found: bool,
}

/// A value that names a program runs as that program, spaces included.
/// Otherwise it is split with shell quoting, and the split is used when its
/// first word names a program. Anything else is left whole, for the spawn to
/// report.
pub fn preset_command(value: &str) -> PresetCommand {
    let whole = |found| PresetCommand {
        program: value.to_string(),
        args: Vec::new(),
        found,
    };
    if names_a_program(value) {
        return whole(true);
    }
    let mut words = shell_words::split(value).unwrap_or_default().into_iter();
    match words.next() {
        Some(program) if names_a_program(&program) => PresetCommand {
            program,
            args: words.collect(),
            found: true,
        },
        _ => whole(false),
    }
}

fn names_a_program(name: &str) -> bool {
    let executable = |path: &std::path::Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            path.is_file() || path.with_extension("exe").is_file()
        }
    };
    if name.is_empty() {
        return false;
    }
    if std::path::Path::new(name).components().count() > 1 {
        return executable(std::path::Path::new(name));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| executable(&dir.join(name))))
}

/// One factory session's process.
#[derive(Clone)]
pub struct PtyEntry {
    pty: Arc<Mutex<PtySession>>,
    /// Set by teardown. Checked under the `pty` lock before a restart.
    closed: Arc<AtomicBool>,
    /// The program the session was created with, restarted when it exits;
    /// `None` is the default shell.
    command: Option<(String, Vec<String>)>,
}

/// Holds an id while its shell spawns, and gives it up unless [`Self::fill`]
/// ran, a panic included.
struct Reservation<'a> {
    sessions: &'a parking_lot::RwLock<HashMap<String, Option<PtyEntry>>>,
    id: &'a str,
    filled: bool,
}

impl Reservation<'_> {
    /// Store the process. `false` when server shutdown dropped the
    /// reservation meanwhile; the caller then ends the process.
    fn fill(mut self, entry: PtyEntry) -> bool {
        self.filled = true;
        match self.sessions.write().get_mut(self.id) {
            Some(slot) => {
                *slot = Some(entry);
                true
            }
            None => false,
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.filled {
            self.sessions.write().remove(self.id);
        }
    }
}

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
    /// Per-session PTY sessions; `None` reserves an id whose shell is still
    /// being spawned.
    pub pty_sessions: Arc<parking_lot::RwLock<HashMap<String, Option<PtyEntry>>>>,
    /// Reference to the streaming server (set after creation)
    streaming_server: Arc<parking_lot::RwLock<Option<Arc<StreamingServer>>>>,
}

impl BinarySessionFactory {
    /// Create a session factory carrying the server's shell, scrollback,
    /// theme, and restart defaults.
    pub fn new(
        default_shell: Option<String>,
        scrollback: usize,
        theme: Option<Theme>,
        restart_shell: bool,
    ) -> Self {
        Self {
            default_shell,
            scrollback,
            theme,
            restart_shell,
            pty_sessions: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            streaming_server: Arc::new(parking_lot::RwLock::new(None)),
        }
    }

    /// Tear down every session at once, at server shutdown.
    pub fn teardown_all(&self) {
        // Collected first so the map lock is not held while processes end.
        let entries: Vec<PtyEntry> = self
            .pty_sessions
            .write()
            .drain()
            .filter_map(|e| e.1)
            .collect();
        let ptys: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                entry.closed.store(true, Ordering::SeqCst);
                entry.pty
            })
            .collect();
        end_processes(&ptys);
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

        // Claim the id before spawning, so two dials cannot each start a
        // shell for it. The map lock is not held during the spawn.
        match self.pty_sessions.write().entry(session_id.to_string()) {
            Entry::Occupied(_) => {
                return Err(StreamingError::SessionExists(session_id.to_string()))
            }
            Entry::Vacant(slot) => slot.insert(None),
        };
        let reservation = Reservation {
            sessions: &self.pty_sessions,
            id: session_id,
            filled: false,
        };

        // Create a new PtySession
        let pty_session = PtySession::new(cols as usize, rows as usize, self.scrollback);

        // Get the terminal and apply theme
        let terminal = pty_session.terminal();
        if let Some(ref theme) = self.theme {
            let mut term = terminal.write();
            theme.apply(&mut term);
        }

        let pty_session = Arc::new(Mutex::new(pty_session));

        // A preset may carry arguments; `--shell` is a program name.
        let command = shell_command
            .map(|value| {
                let preset = preset_command(value);
                (preset.program, preset.args)
            })
            .or_else(|| self.default_shell.clone().map(|shell| (shell, Vec::new())));

        // Spawn the shell
        {
            let mut session = pty_session.lock();
            if let Some((cmd, args)) = &command {
                spawn_command(&mut session, cmd, args).map_err(|e| {
                    StreamingError::SpawnFailed(format!(
                        "Failed to spawn shell '{}' for session '{}': {}",
                        cmd, session_id, e
                    ))
                })?;
            } else {
                session.spawn_shell().map_err(|e| {
                    StreamingError::SpawnFailed(format!(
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
        let entry = PtyEntry {
            pty: Arc::clone(&pty_session),
            closed: Arc::default(),
            command,
        };
        if !reservation.fill(entry) {
            end_processes(&[pty_session]);
            return Err(StreamingError::ServerError(format!(
                "Session '{session_id}' was torn down while it started"
            )));
        }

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
        let entry = self.pty_sessions.read().get(session_id).cloned().flatten();
        let Some(PtyEntry {
            pty: pty_session,
            closed,
            command,
        }) = entry
        else {
            return Ok(()); // Already torn down
        };

        let producer = session.output_producer();
        forward_output(&mut pty_session.lock(), &producer);

        // Spawn resize handler for this session
        let resize_rx = session.get_resize_receiver();
        let pty_weak = Arc::downgrade(&pty_session);
        let producer_clone = Arc::clone(&producer);
        let session_id_clone = session_id.to_string();
        tokio::spawn(async move {
            let mut rx = resize_rx.lock().await;
            while let Some(size) = rx.recv().await {
                let (cols, rows) = newest_size(&mut rx, size);
                let Some(pty) = pty_weak.upgrade() else { break };
                info!(
                    "Resizing session '{}' to {}x{}",
                    session_id_clone, cols, rows
                );
                if let Err(e) = apply_resize(&pty, &producer_clone, (cols, rows)) {
                    error!(
                        "Failed to resize PTY for session '{}': {}",
                        session_id_clone, e
                    );
                    continue;
                }
                pump_detached(&producer_clone);
            }
        });

        // Spawn PTY status monitor (restart logic). It holds the session
        // weakly and stops at teardown.
        let pty_weak = Arc::downgrade(&pty_session);
        let producer_clone = Arc::clone(&producer);
        let closed_flag = Arc::clone(&closed);
        let session_id_clone = session_id.to_string();
        let restart_shell = self.restart_shell;
        let server_ref = self.streaming_server.read().as_ref().map(Arc::downgrade);
        tokio::spawn(async move {
            loop {
                time::sleep(Duration::from_millis(500)).await;
                let Some(pty) = pty_weak.upgrade() else { break };
                if closed_flag.load(Ordering::SeqCst) {
                    break;
                }
                if pty.lock().is_running() {
                    continue;
                }
                let server = server_ref.as_ref().and_then(std::sync::Weak::upgrade);
                info!(
                    "Session '{}' shell exited (restart={})",
                    session_id_clone, restart_shell
                );
                if !restart_shell {
                    if let Some(server) = server {
                        server.close_session(&session_id_clone, "Shell exited".to_string());
                    }
                    break;
                }

                time::sleep(Duration::from_millis(500)).await;
                // The old child's cut-off character does not join the new output.
                producer_clone.finish();
                pump_detached(&producer_clone);
                let restarted = {
                    let mut ps = pty.lock();
                    if closed_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    info!("Restarting shell for session '{}'", session_id_clone);
                    let spawned = match command {
                        Some((ref program, ref args)) => spawn_command(&mut ps, program, args),
                        None => ps.spawn_shell(),
                    };
                    spawned.map(|()| ps.get_writer())
                };
                match restarted {
                    Ok(writer) => {
                        info!("Shell restarted for session '{}'", session_id_clone);
                        let session = server.and_then(|s| s.get_session(&session_id_clone));
                        if let (Some(session), Some(writer)) = (session, writer) {
                            session.set_pty_writer(writer);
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
            }
        });

        // Forward this session's terminal events until teardown removes
        // this PTY session from the factory.
        {
            let sessions = Arc::clone(&self.pty_sessions);
            let this_session = Arc::downgrade(&pty_session);
            let owner_id = session_id.to_string();
            spawn_event_forwarder(
                format!("term-events-{session_id}"),
                &pty_session.lock(),
                producer,
                move || {
                    sessions
                        .read()
                        .get(&owner_id)
                        .and_then(Option::as_ref)
                        .is_some_and(|s| std::ptr::eq(Arc::as_ptr(&s.pty), this_session.as_ptr()))
                },
            )
            .map_err(|e| {
                par_term_emu_core_rust::streaming::error::StreamingError::ServerError(format!(
                    "Failed to start the event forwarder for session '{session_id}': {e}"
                ))
            })?;
        }

        Ok(())
    }

    fn is_session_alive(&self, session_id: &str) -> bool {
        self.pty_sessions
            .read()
            .get(session_id)
            // Still spawning is not dead.
            .map(|slot| slot.as_ref().is_none_or(|e| e.pty.lock().is_running()))
            .unwrap_or(false)
    }

    fn teardown_session(&self, session_id: &str) {
        info!("Tearing down session '{}'", session_id);
        // Bound first so the map lock is not held while the process ends.
        // A reserved id belongs to the dial still creating it: leave it.
        let entry = {
            let mut sessions = self.pty_sessions.write();
            match sessions.get(session_id) {
                Some(Some(_)) => sessions.remove(session_id).flatten(),
                _ => None,
            }
        };
        if let Some(entry) = entry {
            entry.closed.store(true, Ordering::SeqCst);
            end_processes(&[entry.pty]);
        }
    }
}

/// How long a hung-up session gets to clean up before it is killed.
#[cfg(unix)]
const HANGUP_GRACE: Duration = Duration::from_secs(2);

/// End each session's shell and everything still in its terminal session,
/// then reap the shells. All are hung up first and share one grace period. A
/// process that started its own session (a daemon) stays.
pub fn end_processes(sessions: &[Arc<Mutex<PtySession>>]) {
    let end = || {
        #[cfg(unix)]
        hang_up(sessions);
        for pty in sessions {
            let _ = pty.lock().kill();
        }
    };
    // The wait must not stall the other tasks of a runtime worker.
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(end)
        }
        _ => end(),
    }
}

/// SIGHUP every session, then SIGKILL what is left after [`HANGUP_GRACE`].
#[cfg(unix)]
fn hang_up(sessions: &[Arc<Mutex<PtySession>>]) {
    // A shell leads its own session, so membership names exactly its
    // descendants. A reaped shell's pid may belong to someone else.
    let running: Vec<(u32, &Arc<Mutex<PtySession>>)> = sessions
        .iter()
        .filter_map(|pty| {
            let ps = pty.lock();
            let leader = ps.child_pid().filter(|_| ps.is_running());
            leader.map(|leader| (leader, pty))
        })
        .collect();
    if running.is_empty() {
        return;
    }
    let leaders: Vec<u32> = running.iter().map(|(leader, _)| *leader).collect();
    signal_all(&session_members(&leaders), libc::SIGHUP);
    let deadline = Instant::now() + HANGUP_GRACE;
    loop {
        // Reap exited shells, so they do not count as members.
        for (_, pty) in &running {
            let _ = pty.lock().try_wait();
        }
        let left = session_members(&leaders);
        if left.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            signal_all(&left, libc::SIGKILL);
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn session_members(leaders: &[u32]) -> Vec<libc::pid_t> {
    let mut system = match sysinfo::System::new() {
        Ok(system) => system,
        Err(e) => {
            warn!("Cannot list processes: {e}");
            return Vec::new();
        }
    };
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    system
        .processes()
        .keys()
        .map(|pid| pid.as_u32() as libc::pid_t)
        .filter(|&pid| {
            // SAFETY: getsid only reads the process table.
            let session = unsafe { libc::getsid(pid) };
            pid > 1 && leaders.iter().any(|&l| session == l as libc::pid_t)
        })
        .collect()
}

#[cfg(unix)]
fn signal_all(pids: &[libc::pid_t], signal: libc::c_int) {
    for &pid in pids {
        // SAFETY: kill takes no pointers; `pid` was just read as a member.
        unsafe { libc::kill(pid, signal) };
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

/// True if `s` reads as a `crypt`-style hash (`$id$...`), an LDAP-style
/// `{SCHEME}...` value or a `user:hash` line. Only decides whether to warn:
/// such a value may be a real password.
fn resembles_hash(s: &str) -> bool {
    let crypt = |s: &str| {
        s.strip_prefix('$')
            .and_then(|rest| rest.split_once('$'))
            .is_some_and(|(id, _)| {
                !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    let braced = |s: &str| {
        s.strip_prefix('{')
            .and_then(|rest| rest.split_once('}'))
            .is_some_and(|(scheme, _)| {
                !scheme.is_empty()
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
    };
    crypt(s)
        || braced(s)
        || s.split_once(':')
            .is_some_and(|(_, hash)| crypt(hash) || braced(hash) || looks_like_hash(hash))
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
        .is_ok_and(par_term_emu_core_rust::streaming::server::is_loopback_ip)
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
    if username.trim().is_empty() {
        anyhow::bail!("HTTP Basic Auth user name is empty: check --http-user / PAR_TERM_HTTP_USER");
    }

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
                        escape_ctl(file_path),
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
            info!("Using password hash from file: {}", escape_ctl(file_path));
            HttpBasicAuthConfig::with_hash(username, password_value.to_string())
        } else {
            info!(
                "Using clear text password from file: {}",
                escape_ctl(file_path)
            );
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

    if let PasswordConfig::ClearText(p) = &auth.password {
        if resembles_hash(p) {
            warn!(
                "HTTP Basic Auth password for user '{}' looks like a password hash in a format \
                 that is not recognized, so it is used as clear text: the hash text itself logs \
                 in. Regenerate it with `htpasswd -nB <user>` and supply only the part after \
                 the colon",
                auth.username
            );
        }
    }

    // Last, so the legacy-format and --require-bcrypt refusals keep their
    // messages. Only the selected credential is checked, and never echoed.
    match &auth.password {
        PasswordConfig::ClearText(p) if p.trim().is_empty() => anyhow::bail!(
            "HTTP Basic Auth password is empty: check --http-password / PAR_TERM_HTTP_PASSWORD"
        ),
        PasswordConfig::Hash(h) if !is_well_formed_hash(h) => anyhow::bail!(
            "HTTP Basic Auth password hash is empty or malformed, so no login could pass: check \
             --http-password-hash / PAR_TERM_HTTP_PASSWORD_HASH or the password file"
        ),
        _ => {}
    }

    Ok(Some(auth))
}

/// Whether `hash` has the full shape of a format `auth_hash` can verify.
fn is_well_formed_hash(hash: &str) -> bool {
    let crypt64 = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'/')
    };
    if is_bcrypt(hash) {
        // `$2y$` + two-digit cost + `$` + 22 salt and 31 digest characters.
        return hash.len() == 60
            && hash.is_ascii()
            && hash[4..6]
                .parse::<u32>()
                .is_ok_and(|cost| (4..=31).contains(&cost))
            && &hash[6..7] == "$"
            && crypt64(&hash[7..]);
    }
    if let Some(rest) = hash
        .strip_prefix("$apr1$")
        .or_else(|| hash.strip_prefix("$1$"))
    {
        return rest
            .split_once('$')
            .is_some_and(|(_, digest)| digest.len() == 22 && crypt64(digest));
    }
    // Base64 of a 20-byte SHA-1 digest.
    hash.strip_prefix("{SHA}").is_some_and(|d| {
        d.len() == 28
            && d.ends_with('=')
            && d[..27]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use par_term_emu_core_rust::streaming::ServerMessage;

    #[test]
    fn a_stats_interval_is_held_to_one_day() {
        assert_eq!(clamp_stats_interval(u64::MAX), 86_400);
        assert_eq!(clamp_stats_interval(0), 1);
        assert_eq!(clamp_stats_interval(5), 5);
    }

    #[test]
    fn only_hash_shapes_are_warned_about() {
        for shaped in [
            "$6$salt$digest",
            "$2x$05$x",
            "admin:$2y$05$x",
            "a:{SHA}x",
            "{SSHA}bm90IGEgaGFzaA==",
            "{CRYPT}x",
            "{SHA-512}x",
            "admin:{SSHA}x",
        ] {
            assert!(resembles_hash(shaped), "{shaped}");
        }
        for plain in [
            "secret", "$ecret", "pa$$word", "a:b", "$$x", "$a b$c", "{}x", "{a b}x", "{open",
            "a{SSHA}x",
        ] {
            assert!(!resembles_hash(plain), "{plain}");
        }
    }

    /// A BEL printed by the child reaches viewers as a bell message, and
    /// clearing `keep_running` stops the forwarder thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn event_forwarder_delivers_a_bell_and_stops() {
        let mut session = PtySession::new(80, 24, 100);
        let (producer, state) = test_producer(&session);
        let mut rx = state.subscribe();
        let broadcaster = {
            let state = Arc::clone(&state);
            tokio::spawn(async move { state.output_broadcaster_loop().await })
        };
        let running = Arc::new(AtomicBool::new(true));
        let held = Arc::downgrade(&producer);
        {
            let running = Arc::clone(&running);
            spawn_event_forwarder(
                "term-events-test".to_string(),
                &session,
                producer,
                move || running.load(Ordering::Relaxed),
            )
            .expect("forwarder thread");
        }
        session
            .spawn("/bin/sh", &["-c", "printf '\\007'; sleep 5"])
            .expect("spawn");

        time::timeout(Duration::from_secs(10), async {
            while !matches!(rx.recv().await.expect("open"), ServerMessage::Bell) {}
        })
        .await
        .expect("a bell message");

        running.store(false, Ordering::Relaxed);
        // The thread exits within one idle wake and drops its producer.
        let deadline = Instant::now() + EVENT_IDLE_WAKE * 3;
        while held.strong_count() > 0 {
            assert!(
                Instant::now() < deadline,
                "forwarder still running after keep_running went false"
            );
            time::sleep(Duration::from_millis(20)).await;
        }
        state.shutdown("done".into());
        broadcaster.await.expect("broadcaster");
    }

    /// s3-06: an image frame follows the output that placed it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_image_frame_never_overtakes_its_output() {
        let mut session = PtySession::new(80, 24, 100);
        let (producer, state) = test_producer(&session);
        forward_output(&mut session, &producer);
        let mut rx = state.subscribe();
        let broadcaster = {
            let state = Arc::clone(&state);
            tokio::spawn(async move { state.output_broadcaster_loop().await })
        };
        let running = Arc::new(AtomicBool::new(true));
        {
            let running = Arc::clone(&running);
            spawn_event_forwarder(
                "term-events-test".to_string(),
                &session,
                producer,
                move || running.load(Ordering::Relaxed),
            )
            .expect("forwarder thread");
        }
        let script = "i=10; while [ $i -lt 30 ]; do \
            printf '\\033[2J\\033[H@%s\\033_Ga=T,f=24,q=2,s=2,v=2;AAAAAAAAAAAAAAAA\\033\\\\' $i; \
            i=$((i+1)); sleep 0.1; done; sleep 5";
        session.spawn("/bin/sh", &["-c", script]).expect("spawn");

        let mut text = String::new();
        let mut frames = 0;
        loop {
            let msg = time::timeout(Duration::from_secs(90), rx.recv())
                .await
                .expect("the last frame")
                .expect("broadcast open");
            match msg {
                ServerMessage::Output { data, .. } => text.push_str(&data),
                ServerMessage::InlineImage { .. } => {
                    let before = std::mem::take(&mut text);
                    assert!(
                        (10..30).any(|n| before.contains(&format!("@{n}"))),
                        "frame {frames} overtook its output: {before:?}"
                    );
                    frames += 1;
                    if before.contains("@29") {
                        break;
                    }
                }
                _ => {}
            }
        }
        running.store(false, Ordering::Relaxed);
        state.shutdown("done".into());
        broadcaster.await.expect("broadcaster");
    }

    /// A producer over `session`'s terminal, and the session that owns it.
    fn test_producer(session: &PtySession) -> (Arc<OutputProducer>, Arc<StreamSessionState>) {
        let state = Arc::new(StreamSessionState::new(
            "t".into(),
            session.terminal(),
            None,
            true,
        ));
        (state.output_producer(), state)
    }

    async fn started(dir: &std::path::Path, script: &str) -> (BinarySessionFactory, u32) {
        let factory = BinarySessionFactory::new(Some("/bin/sh".into()), 100, None, false);
        factory.create_session("a", 80, 24, None).expect("create");
        let pty = pty_of(&factory, "a");
        let leader = pty.lock().child_pid().expect("child");
        std::fs::write(dir.join("job.sh"), script).expect("script");
        let line = format!("cd {} && sh job.sh &\n", dir.display());
        pty.lock().write(line.as_bytes()).expect("write");
        let deadline = Instant::now() + Duration::from_secs(90);
        while !dir.join("ready").exists() {
            assert!(Instant::now() < deadline, "the job did not start");
            time::sleep(Duration::from_millis(20)).await;
        }
        (factory, leader)
    }

    /// A job that needs a moment to save its work after the hangup gets it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn teardown_lets_a_job_finish_cleaning_up() {
        let dir = tempfile::tempdir().expect("dir");
        let (factory, leader) = started(
            dir.path(),
            "trap 'sleep 0.5; : > saved; exit' HUP\n: > ready\nwhile :; do sleep 0.05; done\n",
        )
        .await;
        let begun = Instant::now();
        factory.teardown_all();
        assert!(dir.path().join("saved").exists(), "killed mid-cleanup");
        // The job needs 0.5 s; the grace is not waited out once it has exited.
        // timing: the grace is the contract.
        assert!(begun.elapsed() < HANGUP_GRACE, "waited past the last exit");
        assert!(session_members(&[leader]).is_empty());
    }

    fn pty_of(factory: &BinarySessionFactory, id: &str) -> Arc<Mutex<PtySession>> {
        let sessions = factory.pty_sessions.read();
        Arc::clone(&sessions[id].as_ref().expect("a process").pty)
    }

    /// Two dials for one new id start one shell; the other is told the
    /// session exists and does not disturb it.
    #[test]
    fn concurrent_creates_of_one_id_start_one_shell() {
        use par_term_emu_core_rust::streaming::error::StreamingError;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let count = dir.path().join("count");
        let shell = dir.path().join("shell.sh");
        let script = format!("#!/bin/sh\necho x >> {}\nexec sleep 30\n", count.display());
        fs::write(&shell, script).expect("script");
        fs::set_permissions(&shell, fs::Permissions::from_mode(0o700)).expect("chmod");
        let shell = shell.to_str().expect("path");
        let factory = BinarySessionFactory::new(None, 100, None, false);

        let barrier = std::sync::Barrier::new(2);
        let results: Vec<_> = std::thread::scope(|scope| {
            let dial = || {
                barrier.wait();
                factory.create_session("a", 80, 24, Some(shell))
            };
            let both = [scope.spawn(dial), scope.spawn(dial)];
            both.into_iter().map(|t| t.join().expect("dial")).collect()
        });

        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results
            .iter()
            .any(|r| matches!(r, Err(StreamingError::SessionExists(_)))));
        let deadline = Instant::now() + Duration::from_secs(90);
        while fs::read_to_string(&count).map_or(0, |c| c.lines().count()) == 0 {
            assert!(Instant::now() < deadline, "the shell did not run");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            fs::read_to_string(&count).expect("count").lines().count(),
            1
        );
        assert!(factory.is_session_alive("a"));
        factory.teardown_session("a");
    }

    /// A failed spawn releases the id; a reserved id has no process to end.
    #[test]
    fn a_failed_spawn_releases_the_id() {
        let factory = BinarySessionFactory::new(Some("/bin/sh".into()), 100, None, false);
        assert!(factory
            .create_session("a", 80, 24, Some("/nonexistent/shell"))
            .is_err_and(|e| matches!(
                e,
                par_term_emu_core_rust::streaming::error::StreamingError::SpawnFailed(_)
            )));
        assert!(!factory.pty_sessions.read().contains_key("a"));
        factory.pty_sessions.write().insert("b".into(), None);
        factory.teardown_session("b");
        assert!(factory.pty_sessions.read().contains_key("b"));
        assert!(factory.is_session_alive("b"));
        factory.create_session("a", 80, 24, None).expect("create");
        factory.teardown_all();
    }

    /// R3-IMP-05: a preset may carry arguments, quoted as in a shell.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_preset_with_arguments_starts_and_restarts_with_them() {
        let dir = tempfile::tempdir().expect("dir");
        let runs = dir.path().join("runs");
        let preset = format!(
            "sh -c 'echo \"$0\" >> {}; exit 0' 'two words'",
            runs.display()
        );
        let factory = BinarySessionFactory::new(Some("/bin/sh".into()), 100, None, true);
        let made = factory
            .create_session("a", 80, 24, Some(&preset))
            .expect("create");
        let session = Arc::new(StreamSessionState::new(
            "a".to_string(),
            made.terminal,
            None,
            true,
        ));
        factory.setup_session("a", &session).expect("setup");
        let deadline = Instant::now() + Duration::from_secs(90);
        let text = loop {
            let text = std::fs::read_to_string(&runs).unwrap_or_default();
            if text.lines().count() >= 2 {
                break text;
            }
            assert!(Instant::now() < deadline, "no restart: {text:?}");
            time::sleep(Duration::from_millis(20)).await;
        };
        assert!(text.lines().all(|line| line == "two words"), "{text:?}");
        factory.teardown_all();
    }

    /// R3-IMP-05: a value that names a program is not split.
    #[cfg(unix)]
    #[test]
    fn a_program_path_with_a_space_stays_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("dir");
        let program = dir.path().join("my shell");
        std::fs::write(&program, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let whole = program.display().to_string();
        let resolved = preset_command(&whole);
        assert_eq!(
            (resolved.program, resolved.args, resolved.found),
            (whole, vec![], true)
        );
        let missing = preset_command("/no/such/program --flag");
        assert_eq!(missing.program, "/no/such/program --flag");
        assert!(!missing.found);
    }

    /// Teardown ends a session's whole process tree, a job that ignores
    /// hangup included, and no restart follows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn teardown_ends_the_process_tree_and_nothing_restarts() {
        let factory = BinarySessionFactory::new(Some("/bin/sh".into()), 100, None, true);
        let made = factory.create_session("a", 80, 24, None).expect("create");
        let state = Arc::new(StreamSessionState::new(
            "a".into(),
            made.terminal,
            None,
            true,
        ));
        factory.setup_session("a", &state).expect("setup");
        let pty = pty_of(&factory, "a");
        let leader = pty.lock().child_pid().expect("child");
        pty.lock()
            .write(b"sh -c \"trap '' HUP; sleep 300; :\" & sleep 300\n")
            .expect("write");
        let deadline = Instant::now() + Duration::from_secs(90);
        while session_members(&[leader]).len() < 4 {
            assert!(Instant::now() < deadline, "jobs did not start");
            time::sleep(Duration::from_millis(50)).await;
        }

        factory.teardown_session("a");
        state.shutdown("test".into());
        // Past the monitor's poll and restart delay.
        time::sleep(Duration::from_millis(1500)).await;

        assert!(!pty.lock().is_running(), "a shell was restarted");
        // SAFETY: signal 0 only asks whether the pid still exists.
        let shell_left = unsafe { libc::kill(leader as libc::pid_t, 0) } == 0;
        assert!(!shell_left, "the shell was not reaped");
        let deadline = Instant::now() + Duration::from_secs(90);
        while !session_members(&[leader]).is_empty() {
            assert!(Instant::now() < deadline, "a job survived teardown");
            time::sleep(Duration::from_millis(50)).await;
        }
        drop(pty);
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
    use std::io::Write;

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
    fn empty_credentials_and_malformed_hashes_are_refused() {
        for password in ["", "   "] {
            let err = resolve_http_basic_auth(&args(&["--http-password", password]))
                .expect_err("blank password refused");
            assert!(err.to_string().contains("password is empty"), "{err}");
        }
        for user in ["", " "] {
            let args = Args::try_parse_from([
                "par-term-streamer",
                "--http-user",
                user,
                "--http-password",
                "pw",
            ])
            .expect("args parse");
            let err = resolve_http_basic_auth(&args).expect_err("blank user refused");
            assert!(err.to_string().contains("user name is empty"), "{err}");
        }
        for hash in [
            "",
            "  ",
            "junk-value",
            "$2y$05$truncated",
            "$apr1$salt$short",
            "{SHA}abc",
        ] {
            let err = resolve_http_basic_auth(&args(&[
                "--http-password-hash",
                hash,
                "--allow-legacy-hash",
            ]))
            .expect_err("unusable hash refused");
            let msg = err.to_string();
            assert!(msg.contains("empty or malformed"), "{msg}");
            assert!(hash.trim().is_empty() || !msg.contains(hash), "{msg}");
        }
        // The file path selects by prefix, so a truncated hash reaches the check.
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "$2y$05$truncated\n").unwrap();
        let path = file.path().to_str().unwrap();
        let err = resolve_http_basic_auth(&args(&["--http-password-file", path]))
            .expect_err("truncated hash in a file refused");
        assert!(!err.to_string().contains("truncated"), "{err}");
    }

    #[test]
    fn every_verifiable_hash_format_still_starts() {
        let bcrypt_hash = bcrypt::hash("pw", 4).unwrap();
        for hash in LEGACY.into_iter().chain([bcrypt_hash.as_str()]) {
            assert!(
                resolve_http_basic_auth(&args(&[
                    "--http-password-hash",
                    hash,
                    "--allow-legacy-hash"
                ]))
                .is_ok(),
                "{hash}"
            );
        }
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
