//! Client admission counting, broadcasts, roster snapshots, session
//! lookup/resolution, the idle reaper, and broadcaster health.

use super::*;
use std::time::{Duration, Instant};

/// How long a dial that the factory answered `SessionExists` waits for the
/// other dial's registration. That dial registers as soon as its handshake
/// returns, so the bound only matters when it fails in between.
const SESSION_JOIN_WAIT: Duration = Duration::from_secs(2);

/// The same wait for a viewer-only factory, which is asked again after it:
/// the session may have come and gone, and would never be seen.
const SESSION_JOIN_SLICE: Duration = Duration::from_millis(50);

/// How often that dial looks at the registry while it waits.
const SESSION_JOIN_POLL: Duration = Duration::from_millis(2);

/// A session gone from the registry whose factory teardown is still due.
pub(super) struct ClosedSession(super::busy_ids::Hold, String);

impl StreamingServer {
    #[cfg(test)]
    pub(super) fn set_teardown_wait(&self, wait: Duration) {
        let ms = wait.as_millis() as u64;
        self.busy_ids.wait_ms.store(ms, Ordering::SeqCst);
    }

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
        match self.remove_session(session_id, reason) {
            Some(closed) => {
                self.tear_down(closed);
                true
            }
            None => false,
        }
    }

    /// The first half of [`close_session`](Self::close_session): unregister
    /// the session, tell its clients, and hold its id until
    /// [`tear_down`](Self::tear_down) has run.
    pub(super) fn remove_session(&self, session_id: &str, reason: String) -> Option<ClosedSession> {
        let (session, hold) = self
            .busy_ids
            .hold_after(session_id, || self.sessions.remove(session_id))?;
        crate::streaming::metrics::Metrics::global().session_closed();
        session.shutdown(reason);
        crate::debug_info!("STREAMING", "Closed session: {}", session_id);
        Some(ClosedSession(hold, session_id.to_string()))
    }

    /// Release the factory's resources for a removed session.
    pub(super) fn tear_down(&self, ClosedSession(hold, id): ClosedSession) {
        let Some(factory) = self.session_factory.clone() else {
            return;
        };
        if factory.close_on_last_disconnect() {
            factory.teardown_session(&id);
            drop(hold);
            return;
        }
        // The 500ms delay before teardown is load-bearing: clients need it
        // to receive the shutdown message before the session's sink closes.
        let teardown = move || {
            std::thread::sleep(Duration::from_millis(500));
            factory.teardown_session(&id);
            drop(hold);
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
        self.resolve_unless_missed(params, SESSION_JOIN_WAIT)?
            .ok_or_else(|| StreamingError::SessionNotFound(params.session_id.clone()))
    }

    /// [`resolve_session`](Self::resolve_session), with `None` for a session
    /// another dial was to register and that was not seen within `join_wait`
    /// of the factory's answer.
    fn resolve_unless_missed(
        self: &Arc<Self>,
        params: &ConnectionParams,
        join_wait: Duration,
    ) -> Result<Option<Arc<StreamSessionState>>> {
        let session_id = &params.session_id;
        self.check_preset(params)?;
        Self::check_reserved_id(params)?;

        // Check if session already exists
        if let Some(session) = self.sessions.get(session_id) {
            return Ok(Some(session));
        }

        // Try to create via factory
        if let Some(ref factory) = self.session_factory {
            // Held until this dial has registered the session. Another may
            // have done so while this one waited.
            let _turn = self.busy_ids.wait_to_create(session_id)?;
            if let Some(session) = self.sessions.get(session_id) {
                return Ok(Some(session));
            }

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
                    return Ok(self.join_registered(session_id, Instant::now() + join_wait));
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

            return Ok(Some(session));
        }

        Err(StreamingError::SessionNotFound(session_id.clone()))
    }

    /// Refuse the metadata listener's id to any other connection, both for
    /// joining its state and for creating a pane session under it.
    fn check_reserved_id(params: &ConnectionParams) -> Result<()> {
        // SEC-011: nothing outside the charset reaches the registry or factory.
        if names_mux_target(&params.session_id) && !is_valid_session_id(&params.session_id) {
            return Err(StreamingError::InvalidInput(INVALID_SESSION_ID.to_string()));
        }
        if params.session_id == SessionRegistry::METADATA_SESSION_ID && !params.metadata {
            return Err(StreamingError::InvalidInput(format!(
                "session id '{}' is reserved for ?metadata=1",
                SessionRegistry::METADATA_SESSION_ID
            )));
        }
        Ok(())
    }

    /// Refuse a preset the server does not have, whether or not the session
    /// exists. The name is client input, echoed to logs and the client, so it
    /// is cut and escaped.
    fn check_preset(&self, params: &ConnectionParams) -> Result<()> {
        match &params.preset {
            Some(name) if !self.config.presets.contains_key(name) => {
                let shown: String = name.chars().take(64).collect();
                Err(StreamingError::InvalidPreset(
                    shown.escape_default().to_string(),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Wait for the session a concurrent dial is registering and return it.
    ///
    /// A factory answers `SessionExists` once the other dial's handshake is
    /// done, but that dial registers the session only afterwards, and it
    /// needs the admission lock for that: so each look takes the lock only
    /// for the registry read. `None` when the session is not registered by
    /// `deadline`: the other dial failed in between, or its session has
    /// already closed again.
    fn join_registered(
        self: &Arc<Self>,
        session_id: &str,
        deadline: Instant,
    ) -> Option<Arc<StreamSessionState>> {
        loop {
            {
                let _lifecycle = self.session_lifecycle.lock();
                if let Some(session) = self.sessions.get(session_id) {
                    return Some(session);
                }
            }
            if Instant::now() >= deadline {
                return None;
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
            this.check_preset(&params)?;
            Self::check_reserved_id(&params)?;
            // A viewer-only session closes with its last viewer, which can
            // happen between resolving it and claiming a slot. Only such a
            // factory is asked again: another one would restart a shell
            // that exited.
            let reopens = this
                .session_factory
                .as_ref()
                .is_some_and(|f| f.close_on_last_disconnect());
            let join_wait = if reopens {
                SESSION_JOIN_SLICE
            } else {
                SESSION_JOIN_WAIT
            };
            let mut retry_until = None;
            loop {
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
                if let Some(session) = this.resolve_unless_missed(&params, join_wait)? {
                    // Narrow section: the viewer-slot claim, plus a re-check
                    // — the session may have been closed while the handshake
                    // ran.
                    let _lifecycle = this.session_lifecycle.lock();
                    let registered = this.sessions.get(&params.session_id);
                    if registered.is_some_and(|s| Arc::ptr_eq(&s, &session)) {
                        if !session.try_add_client(this.config.max_clients_per_session) {
                            return Err(StreamingError::MaxClientsReached);
                        }
                        return Ok(session);
                    }
                }
                let deadline =
                    *retry_until.get_or_insert_with(|| Instant::now() + SESSION_JOIN_WAIT);
                if !reopens || Instant::now() >= deadline {
                    return Err(StreamingError::SessionNotFound(params.session_id.clone()));
                }
            }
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
