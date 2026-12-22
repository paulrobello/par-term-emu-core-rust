//! Client admission counting, broadcasts, roster snapshots, session
//! lookup/resolution, the idle reaper, and broadcaster health.

use super::*;
use std::time::{Duration, Instant};

/// How long a dial that the factory answered `SessionExists` waits for the
/// other dial's registration. That dial registers as soon as its handshake
/// returns, so the bound only matters when it fails in between.
const SESSION_JOIN_WAIT: Duration = Duration::from_secs(2);

/// How often that dial looks at the registry while it waits.
const SESSION_JOIN_POLL: Duration = Duration::from_millis(2);

impl StreamingServer {
    /// Check if the server can accept more clients
    pub(super) fn can_accept_client(&self) -> bool {
        self.shutdown.borrow().is_none()
            && self.client_count.load(Ordering::Relaxed) < self.config.max_clients
    }

    /// Increment the client count. Returns false if max_clients would be exceeded.
    pub(super) fn try_add_client(&self) -> bool {
        if self.shutdown.borrow().is_some() {
            return false;
        }
        loop {
            let current = self.client_count.load(Ordering::Relaxed);
            if current >= self.config.max_clients {
                return false;
            }
            match self.client_count.compare_exchange(
                current,
                current + 1,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(_) => continue,
            }
        }
    }

    /// Decrement the client count
    pub(super) fn remove_client(&self) {
        self.client_count.fetch_sub(1, Ordering::SeqCst);
    }

    /// Broadcast a message to all clients in the default session
    pub fn broadcast(&self, msg: ServerMessage) {
        if let Some(session) = self.default_session() {
            session.broadcast(msg);
        }
    }

    /// Broadcast a message to the clients of every session
    ///
    /// Iterates every session currently in the registry; sessions
    /// removed mid-iteration are simply skipped.
    pub fn broadcast_all(&self, msg: ServerMessage) {
        for session in self.sessions.all() {
            session.broadcast(msg.clone());
        }
    }

    /// Attach the par-mux roster watcher whose snapshot every connecting
    /// client receives. First call wins.
    #[cfg(feature = "mux")]
    pub fn set_roster_watcher(&self, watcher: Arc<crate::streaming::RosterWatcher>) {
        let _ = self.roster.set(watcher);
    }

    /// The roster snapshot to send a freshly connected client, if a watcher is attached.
    pub(super) fn roster_snapshot(&self) -> Option<ServerMessage> {
        #[cfg(feature = "mux")]
        {
            self.roster.get().map(|w| w.snapshot())
        }
        #[cfg(not(feature = "mux"))]
        {
            None
        }
    }

    /// Attach the par-mux tree watcher whose snapshot every connecting
    /// client receives (and whose fresh snapshots follow every structural
    /// change). First call wins.
    #[cfg(feature = "mux")]
    pub fn set_tree_watcher(&self, watcher: Arc<crate::streaming::TreeWatcher>) {
        let _ = self.tree.set(watcher);
    }

    /// The current tree snapshot, if a tree watcher is attached.
    pub(super) fn tree_snapshot(&self) -> Option<ServerMessage> {
        #[cfg(feature = "mux")]
        {
            self.tree.get().map(|w| w.snapshot())
        }
        #[cfg(not(feature = "mux"))]
        {
            None
        }
    }

    /// Send a message to a specific session
    ///
    /// An unknown `session_id` is a miss: the message is dropped
    /// silently, never rerouted to another session.
    pub fn send_to_session(&self, session_id: &str, msg: ServerMessage) {
        if let Some(session) = self.sessions.get(session_id) {
            session.broadcast(msg);
        }
    }

    /// Get a session by ID from the registry
    pub fn get_session(&self, session_id: &str) -> Option<Arc<StreamSessionState>> {
        self.sessions.get(session_id)
    }

    /// Close a session: remove from registry, shut it down, and tear down factory resources.
    /// PTY factory teardown is delayed 500ms so clients receive the shutdown message.
    /// Viewer-only mirrors detach immediately without terminating the upstream pane.
    /// Callable from OFF the Tokio runtime: the mux bridge's drain thread
    /// closes a dead upstream's session from a plain std thread, where a
    /// bare `tokio::spawn` panics ("no reactor running") and takes the
    /// streamer down instead of closing the session (server.rs:551 in
    /// 0.61.x).
    pub fn close_session(&self, session_id: &str, reason: String) -> bool {
        if let Some(session) = self.sessions.remove(session_id) {
            crate::streaming::metrics::Metrics::global().session_closed();
            session.shutdown(reason);
            if let Some(ref factory) = self.session_factory {
                if factory.close_on_last_disconnect() {
                    factory.teardown_session(session_id);
                    return true;
                }
                let factory = Arc::clone(factory);
                let id = session_id.to_string();
                // The 500ms delay before teardown is load-bearing in both
                // shapes: clients need it to receive the shutdown message
                // before the mirror's sink closes.
                let teardown = move || {
                    std::thread::sleep(Duration::from_millis(500));
                    factory.teardown_session(&id);
                };
                match tokio::runtime::Handle::try_current() {
                    Ok(handle) => {
                        handle.spawn_blocking(teardown);
                    }
                    Err(_) => {
                        std::thread::spawn(teardown);
                    }
                }
            }
            crate::debug_info!("STREAMING", "Closed session: {}", session_id);
            true
        } else {
            false
        }
    }

    /// Resolve a session from connection parameters
    ///
    /// 1. If session already exists in registry, return it
    /// 2. If factory is available, create a new session
    /// 3. Otherwise, error (a closed session is a clean miss, never handed
    ///    back dead)
    pub fn resolve_session(
        self: &Arc<Self>,
        params: &ConnectionParams,
    ) -> Result<Arc<StreamSessionState>> {
        let session_id = &params.session_id;

        // Check if session already exists
        if let Some(session) = self.sessions.get(session_id) {
            return Ok(session);
        }

        // Try to create via factory
        if let Some(ref factory) = self.session_factory {
            // Resolve shell command from preset if specified
            let shell_command = if let Some(ref preset_name) = params.preset {
                let cmd = self
                    .config
                    .presets
                    .get(preset_name)
                    .ok_or_else(|| StreamingError::InvalidPreset(preset_name.clone()))?;
                Some(cmd.as_str())
            } else {
                None
            };

            // Get terminal size from config or defaults
            let cols = if self.config.initial_cols > 0 {
                self.config.initial_cols
            } else {
                80
            };
            let rows = if self.config.initial_rows > 0 {
                self.config.initial_rows
            } else {
                24
            };

            let (cols, rows) = validate_terminal_size(cols, rows)?;

            let result = match factory.create_session(session_id, cols, rows, shell_command) {
                Err(StreamingError::SessionExists(_)) => {
                    // A concurrent admission created this session while
                    // this handshake waited on the factory's handshake
                    // lock (ARC-003): join the session it registers, which
                    // happens right after that handshake.
                    return self.join_registered(session_id, Instant::now() + SESSION_JOIN_WAIT);
                }
                other => other?,
            };

            // Apply the configured Kitty file-media gate to every session
            // terminal the server creates (SEC-101): PTY output is untrusted
            // input, so `t=t`/`t=f` APCs must not read/delete arbitrary files.
            result
                .terminal
                .write()
                .set_allow_file_media(self.config.kitty_file_media);

            let session = Arc::new(StreamSessionState::new(
                session_id.clone(),
                result.terminal,
                self.theme.clone(),
                self.config.send_initial_screen,
            ));

            if let Some(writer) = result.pty_writer {
                session.set_pty_writer(writer);
            }

            // Narrow admission section (ARC-003): the lifecycle lock covers
            // the registry insert and the factory bookkeeping below — the
            // daemon handshake above ran without it.
            let _lifecycle = self.session_lifecycle.lock();
            if let Err(error) = self
                .sessions
                .insert(session_id.clone(), Arc::clone(&session))
            {
                drop(_lifecycle);
                // The factory already holds this session (the par-mux
                // factory registers its mirror during its handshake). Left
                // there, it answers `SessionExists` for an id that is
                // registered nowhere, and every later dial to it fails.
                factory.teardown_session(session_id);
                return Err(error);
            }
            crate::streaming::metrics::Metrics::global().session_opened();

            // Spawn broadcaster loop BEFORE setup_session: the factory's
            // Buffering→Live flush fills the output channel and only makes
            // progress while a consumer drains it, so the consumer must
            // already run. The loop's first chunks broadcast with no
            // subscriber yet (this client subscribes later, in run_ws_session)
            // and are covered by `Connected.initial_screen`, which is read
            // after the flush has been applied — the same coverage the old
            // spawn-after ordering relied on.
            let session_clone = Arc::clone(&session);
            tokio::spawn(async move {
                session_clone.output_broadcaster_loop().await;
            });

            // Setup session (spawn background tasks, etc.)
            factory.setup_session(session_id, &session)?;

            return Ok(session);
        }

        Err(StreamingError::SessionNotFound(session_id.clone()))
    }

    /// Wait for the session a concurrent dial is registering and return it.
    ///
    /// A factory answers `SessionExists` once the other dial's handshake is
    /// done, but that dial registers the session only afterwards, and it
    /// needs the admission lock for that: so each look takes the lock only
    /// for the registry read. It answers `SessionNotFound` when the session
    /// is still not registered at `deadline`, which means the other dial
    /// failed in between.
    fn join_registered(
        self: &Arc<Self>,
        session_id: &str,
        deadline: Instant,
    ) -> Result<Arc<StreamSessionState>> {
        loop {
            {
                let _lifecycle = self.session_lifecycle.lock();
                if let Some(session) = self.sessions.get(session_id) {
                    return Ok(session);
                }
            }
            if Instant::now() >= deadline {
                return Err(StreamingError::SessionNotFound(session_id.to_string()));
            }
            std::thread::sleep(SESSION_JOIN_POLL);
        }
    }

    /// Resolve a session and reserve its viewer slot off the async runtime.
    ///
    /// Admission is serialized with last-viewer teardown so a reconnect
    /// cannot acquire a mirror that is about to close. Factory creation and
    /// waiting for that lifecycle lock must not park runtime workers.
    pub(super) async fn resolve_session_off_runtime(
        self: &Arc<Self>,
        params: &ConnectionParams,
    ) -> Result<Arc<StreamSessionState>> {
        let this = Arc::clone(self);
        let params = params.clone();
        tokio::task::spawn_blocking(move || {
            // Fast path under the narrow lock (ARC-003): an existing
            // session admits with just the viewer-slot claim — no daemon
            // contact, so a stalled daemon's handshake can no longer
            // queue these behind it.
            {
                let _lifecycle = this.session_lifecycle.lock();
                if let Some(session) = this.sessions.get(&params.session_id) {
                    if !session.try_add_client(this.config.max_clients_per_session) {
                        return Err(StreamingError::MaxClientsReached);
                    }
                    return Ok(session);
                }
            }
            // The daemon handshake runs WITHOUT the admission lock
            // (ARC-003): resolve_session's own narrow section takes the
            // lock only for the registry insert and the factory
            // bookkeeping.
            let session = this.resolve_session(&params)?;
            // Narrow section: the viewer-slot claim, plus a re-check — the
            // session may have been closed while the handshake ran.
            let _lifecycle = this.session_lifecycle.lock();
            let registered = this.sessions.get(&params.session_id);
            match registered {
                Some(s) if Arc::ptr_eq(&s, &session) => {}
                _ => return Err(StreamingError::SessionNotFound(params.session_id.clone())),
            }
            if !session.try_add_client(this.config.max_clients_per_session) {
                return Err(StreamingError::MaxClientsReached);
            }
            Ok(session)
        })
        .await
        .map_err(|e| StreamingError::ServerError(format!("session admission failed: {e}")))?
    }

    /// Spawn the session reaper task (always runs for dead session cleanup)
    pub(super) fn spawn_idle_reaper(self: &Arc<Self>) {
        let server = Arc::clone(self);
        tokio::spawn(async move {
            let reaper = Arc::clone(&server).session_reaper();
            tokio::select! {
                _ = server.shutdown_requested() => {}
                _ = reaper => {}
            }
        });
    }

    /// Session reaper - periodically checks for idle and dead sessions
    pub(super) async fn session_reaper(self: Arc<Self>) {
        let idle_timeout = if self.config.session_idle_timeout > 0 {
            Some(Duration::from_secs(self.config.session_idle_timeout))
        } else {
            None
        };
        let mut interval = tokio::time::interval(Duration::from_secs(30));

        loop {
            interval.tick().await;

            // Idle timeout reaping (if configured)
            if let Some(timeout) = idle_timeout {
                let idle_ids = self.sessions.idle_sessions(timeout);
                for id in idle_ids {
                    // Allow reaping default in factory mode only
                    if id == "default" && self.session_factory.is_none() {
                        continue;
                    }
                    if self.close_session(&id, "Session idle timeout".to_string()) {
                        crate::debug_info!("STREAMING", "Reaped idle session: {}", id);
                    }
                }
            }

            // Dead session reaping (always)
            self.reap_dead_sessions();

            // Broadcaster health check
            self.check_broadcaster_health();
        }
    }

    /// Reap sessions whose PTY process has exited and have no clients
    pub(super) fn reap_dead_sessions(&self) {
        if let Some(ref factory) = self.session_factory {
            let session_ids: Vec<String> = self
                .sessions
                .list_sessions()
                .iter()
                .filter(|s| s.clients == 0)
                .map(|s| s.id.clone())
                .collect();
            for id in session_ids {
                if !factory.is_session_alive(&id)
                    && self.close_session(&id, "Dead session (PTY exited)".to_string())
                {
                    crate::debug_info!("STREAMING", "Reaped dead session: {}", id);
                }
            }
        }
    }

    /// Check broadcaster health — warn if no broadcasts for 30s with active clients
    pub(super) fn check_broadcaster_health(&self) {
        let now = now_millis();
        for info in self.sessions.list_sessions() {
            if info.clients > 0 {
                if let Some(session) = self.sessions.get(&info.id) {
                    let last = session.metrics.last_broadcast_time.load(Ordering::Relaxed);
                    if last > 0 && now.saturating_sub(last) > 30_000 {
                        crate::debug_error!(
                            "STREAMING",
                            "Session {} broadcaster may be stalled ({}s since last broadcast, {} clients)",
                            info.id,
                            (now - last) / 1000,
                            info.clients
                        );
                    }
                }
            }
        }
    }

    /// Spawn broadcaster loop for the default session
    pub(super) fn spawn_default_broadcaster(self: &Arc<Self>) {
        if let Some(session) = self.default_session() {
            tokio::spawn(async move {
                session.output_broadcaster_loop().await;
            });
        }
    }
}
