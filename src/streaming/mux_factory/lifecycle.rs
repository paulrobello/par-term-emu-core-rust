//! Session lifecycle: [`MuxSessionFactory`] construction, pane selection
//! (including the active-workspace query), and the [`SessionFactory`]
//! create/setup/teardown of a mirror session.

use super::control::{
    command, negotiate_version, pane_title, parse_cell_token, parse_cwd_token, parse_cwdhost_token,
    parse_label_token, parse_pane_info, parse_reflow_token, DaemonId, MuxLines,
};
use super::mirror::{
    history_flag, ingest_graphics_seed, parse_pane_exited_token, parse_viewer_status, seed_reply,
    MirrorLink, MirrorTarget, Seed, Sink, UserTitle, RESOLVE_PAUSE, RESOLVE_WINDOW,
};
use super::stream::{drop_idle_inputs, spawn_drain, SendKeysWriter};
use super::upload::{quote_upload_word, MuxUploadPipe};
use super::{
    MuxPaneSelector, MuxSessionFactory, ACTIVE_WORKSPACE_SESSION_ID, MUX_CONNECT_DEADLINE,
    MUX_REPLY_TIMEOUT,
};
use crate::mux::ipc::connect_local_stream_bounded;
use crate::mux::LocalStream;
use crate::streaming::error::StreamingError;
use crate::streaming::protocol::ServerMessage;
use crate::streaming::server::{
    SessionFactory, SessionFactoryResult, StreamingServer, UploadForwarder,
};
use crate::streaming::session::{OutputChunk, StreamSessionState};
use crate::terminal::Terminal;
use interprocess::TryClone as _;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the handshake read of a pane: its number, `pane-info` reply, window,
/// terminal, title and replay.
type SeededPane = (u32, Vec<String>, String, Terminal, String, Seed);

impl MuxSessionFactory {
    /// A factory mirroring panes of the daemon on `socket`.
    pub fn new(socket: impl Into<PathBuf>, selector: MuxPaneSelector) -> Self {
        Self {
            socket: socket.into(),
            selector,
            scrollback: 10_000,
            reply_timeout: MUX_REPLY_TIMEOUT,
            connect_timeout: MUX_CONNECT_DEADLINE,
            sessions: RwLock::new(HashMap::new()),
            handshakes: Mutex::default(),
            pipes: RwLock::new(HashMap::new()),
            inputs: Default::default(),
            streaming_server: RwLock::new(None),
        }
    }

    /// Scrollback lines kept by each mirror terminal (default 10 000).
    pub fn with_scrollback(mut self, lines: usize) -> Self {
        self.scrollback = lines;
        self
    }

    /// A test's handshake reply deadline in place of [`MUX_REPLY_TIMEOUT`]:
    /// shorter so a timeout test runs in milliseconds, or the hang ceiling
    /// so a starved host cannot fail a healthy handshake.
    #[cfg(test)]
    pub(super) fn with_reply_timeout(mut self, timeout: Duration) -> Self {
        self.reply_timeout = timeout;
        self
    }

    /// A test's overall dial deadline in place of [`MUX_CONNECT_DEADLINE`],
    /// for a test whose scripted daemon itself spends part of it.
    #[cfg(test)]
    pub(super) fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// The server whose sessions this factory closes when a pane goes away
    /// and to which it announces mirror re-fits.
    pub fn set_streaming_server(&self, server: Arc<StreamingServer>) {
        *self.streaming_server.write() = Some(Arc::downgrade(&server));
    }

    /// Test-only observable: how many mirror links the factory holds.
    /// The dead-upstream close path's teardown leg removes the link; the
    /// pre-fix panic at the spawn left it parked forever (the production
    /// leak). `is_session_alive` cannot discriminate — it flips on the
    /// `alive` flag well before the close.
    #[cfg(test)]
    pub(super) fn mirror_link_count(&self) -> usize {
        self.sessions.read().len()
    }

    /// Pick the pane to mirror and read it into a new terminal. An error
    /// names the step that failed.
    fn seed_pane(
        &self,
        session_id: &str,
        writer: &mut LocalStream,
        reader: &MuxLines,
        advertises: &dyn Fn(&str, &str) -> bool,
        timeout: &dyn Fn() -> Duration,
    ) -> Result<SeededPane, (&'static str, io::Error)> {
        let pane = self
            .pane_for(session_id, writer, reader, timeout())
            .map_err(|e| ("cannot select a pane", e))?;
        let info = command(
            writer,
            reader,
            &format!("pane-info -t %{pane} -M"),
            timeout(),
        )
        .map_err(|e| ("pane-info", e))?;
        let (window, cols, rows) =
            info.first()
                .and_then(|l| parse_pane_info(l))
                .ok_or_else(|| {
                    let err = io::Error::other(format!("bad reply {info:?}"));
                    ("pane-info", err)
                })?;

        let mut terminal = Terminal::with_scrollback(cols, rows, self.scrollback);
        terminal.set_cell_borders(true);
        // Images in the output and the seed take the pane's rows.
        let (cell_w, cell_h) = parse_cell_token(info.first().map_or("", String::as_str));
        terminal.set_cell_dimensions(cell_w, cell_h);
        // ENH-045 lockstep: when the daemon's pane terminal reflows
        // resizes (pane-info's reflow=1), the mirror must run the same
        // mode — pane truth and the mirrored grid would otherwise diverge
        // on every resize. Absent token (older daemon, default mode)
        // keeps the default: no reflow.
        if info.first().is_some_and(|l| parse_reflow_token(l)) {
            terminal.set_xterm_resize(true);
        }
        // Asked before the seed: output that races a later query is lost.
        let title = pane_title(writer, reader, pane, timeout()).map_err(|e| ("pane-title", e))?;
        let history = history_flag(&terminal, advertises("refresh-client", "history"));
        let seed = seed_reply(writer, reader, pane, &history, timeout())
            .map_err(|e| ("refresh-client -t", e))?;
        Ok((pane, info, window, terminal, title, seed))
    }

    fn pane_for(
        &self,
        session_id: &str,
        writer: &mut LocalStream,
        reader: &MuxLines,
        timeout: Duration,
    ) -> io::Result<u32> {
        match self.selector {
            MuxPaneSelector::Pane(n) => Ok(n),
            MuxPaneSelector::FromSessionId => {
                // `pane-` and `workspace-` ids resolve strictly: falling
                // through would mirror, and type into, the daemon's first
                // pane under the requested label (ST-005).
                let invalid = || {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "session id '{session_id}' is not valid or its pane number \
                             is out of range: pane numbers are 0..=4294967295 and the \
                             only workspace- id is {ACTIVE_WORKSPACE_SESSION_ID}"
                        ),
                    )
                };
                match pane_number_from_session_id(session_id) {
                    Ok(Some(n)) => return Ok(n),
                    Err(()) => return Err(invalid()),
                    Ok(None) => {}
                }
                if session_id == ACTIVE_WORKSPACE_SESSION_ID {
                    let (session, pane) = query_active_workspace_pane(writer, reader, timeout)?;
                    debug_log_active_workspace(&session, pane);
                    return Ok(pane);
                }
                if session_id.starts_with("workspace-") {
                    return Err(invalid());
                }
                let body = command(writer, reader, "list-panes", timeout)?;
                body.iter()
                    .find_map(|l| l.trim().strip_prefix('%').and_then(|n| n.parse().ok()))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "the daemon has no panes")
                    })
            }
        }
    }
}

/// One dial's hold on its session id's handshake lock; the last holder
/// removes the entry.
struct HandshakeSlot<'a> {
    factory: &'a MuxSessionFactory,
    session_id: &'a str,
    lock: Arc<Mutex<()>>,
}

impl<'a> HandshakeSlot<'a> {
    fn claim(factory: &'a MuxSessionFactory, session_id: &'a str) -> Self {
        let mut slots = factory.handshakes.lock();
        let lock = Arc::clone(slots.entry(session_id.to_string()).or_default());
        Self {
            factory,
            session_id,
            lock,
        }
    }
}

impl Drop for HandshakeSlot<'_> {
    fn drop(&mut self) {
        let mut slots = self.factory.handshakes.lock();
        // The map's and this one.
        if Arc::strong_count(&self.lock) == 2 {
            slots.remove(self.session_id);
        }
    }
}

/// The pane number of a `pane-N` session id, `Ok(None)` when the id has no
/// `pane-` prefix, `Err(())` when what follows the prefix is not an unsigned
/// number that fits `u32`: a refused request, never a silent fall-through to
/// the daemon's first pane.
pub(super) fn pane_number_from_session_id(session_id: &str) -> Result<Option<u32>, ()> {
    let Some(rest) = session_id.strip_prefix("pane-") else {
        return Ok(None);
    };
    if !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    rest.parse::<u32>().map(Some).map_err(|_| ())
}

/// Issue `switch-client` bare (the daemon answers the active workspace's
/// active session) and `list-panes -t $N` (its active window's panes, the
/// active one marked `*`), and pair the two into the pane to mirror. Both
/// commands are read-only daemon queries.
pub(super) fn query_active_workspace_pane(
    writer: &mut LocalStream,
    reader: &MuxLines,
    timeout: Duration,
) -> io::Result<(String, u32)> {
    let session = command(writer, reader, "switch-client", timeout)?;
    let session = active_session_from_reply(&session).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the daemon has no active workspace session",
        )
    })?;
    let panes = command(writer, reader, &format!("list-panes -t {session}"), timeout)?;
    let pane = active_pane_from_listing(&panes).ok_or_else(|| {
        io::Error::other(format!("the active session {session} has no active pane"))
    })?;
    Ok((session, pane))
}

/// The `$N` of a bare `switch-client` reply, `None` when the daemon has no
/// active session (an empty reply body).
fn active_session_from_reply(reply: &[String]) -> Option<String> {
    reply
        .first()
        .map(|l| l.trim())
        .filter(|l| l.starts_with('$'))
        .map(str::to_string)
}

/// The `*`-marked pane of a `list-panes -t <session>` reply (`%N leaf
/// marker` rows).
fn active_pane_from_listing(reply: &[String]) -> Option<u32> {
    reply.iter().find_map(
        |line| match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [pane, _leaf, "*"] => pane.strip_prefix('%').and_then(|n| n.parse().ok()),
            _ => None,
        },
    )
}

/// Why a workspace-active mirror resolved where it did: one log line per
/// resolution, so a phone showing the "wrong" pane is diagnosable from the
/// streamer log alone.
pub(super) fn debug_log_active_workspace(session: &str, pane: u32) {
    crate::debug_error!(
        "STREAMING",
        "workspace-active mirror resolves to session {session} pane %{pane}"
    )
}

/// Record the daemon's version for this session and warn once when it skews
/// from this build (or predates the `version` verb entirely).
fn log_daemon_skew(session_id: &str, served: Option<&str>) {
    use crate::mux::build_stamp;
    use crate::mux::handshake::{assess_linked, skew_note, stamp_field};
    crate::debug_info!(
        "STREAMING",
        "session {session_id} daemon {} streamer {}",
        stamp_field(served),
        build_stamp()
    );
    if let Some(note) = skew_note(build_stamp(), &assess_linked(served)) {
        log::warn!("{note} (streaming session {session_id})");
    }
}

/// Whether `err` carries the daemon's unknown-command `%error` for `verb`
/// (`unknown command: {verb} — ...`, crates/par-mux `command/mod.rs`): the
/// pre-feature-daemon verdict for capability discovery. `command()` embeds
/// the parsed reply body in its error text; matching the body — not the
/// error KIND, which every `%error` reply shares — keeps a real failure of
/// a verb the daemon does know, a timeout, or a closed connection a real
/// failure (ARC-002).
fn is_unknown_command_reply(err: &io::Error, verb: &str) -> bool {
    err.to_string()
        .contains(&format!("unknown command: {verb}"))
}

/// Hand every attach-buffered chunk to the session's output channel.
///
/// `try_send` alone dropped the overflow past the channel's capacity
/// (silently — a dropped attach-buffered chunk is the bare-ESC corruption
/// par-term recorded), so a Full retry parks briefly and retries: the
/// broadcaster loop is already running (sessions.rs spawns it before this
/// call) and frees capacity as it drains. `Closed` means the session died
/// mid-flush; the remaining chunks have no audience, so the flush stops.
fn flush_buffered(sender: &tokio::sync::mpsc::Sender<OutputChunk>, chunks: Vec<OutputChunk>) {
    for chunk in chunks {
        let mut pending = Some(chunk);
        while let Some(chunk) = pending.take() {
            match sender.try_send(chunk) {
                Ok(()) => break,
                Err(tokio::sync::mpsc::error::TrySendError::Full(back)) => {
                    pending = Some(back);
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
    }
}

impl SessionFactory for MuxSessionFactory {
    fn create_session(
        &self,
        session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> Result<SessionFactoryResult, StreamingError> {
        let fail = |what: &str, err: io::Error| {
            crate::streaming::metrics::Metrics::global().mux_socket_error(what);
            StreamingError::ServerError(format!(
                "mux session '{session_id}': {what} on {}: {err}",
                self.socket.display()
            ))
        };
        // One overall deadline (ARC-003) for the connect, the wait for
        // another dial of this id and every daemon round trip below: each
        // waits at most the remaining time.
        let deadline = Instant::now() + self.connect_timeout;
        let stream = connect_local_stream_bounded(&self.socket, deadline)
            .map_err(|e| fail("cannot connect", e))?;
        // A simultaneous connect to the same new id re-checks below and
        // joins via the fast path instead of building a second mirror.
        let slot = HandshakeSlot::claim(self, session_id);
        let _handshake = slot.lock.try_lock_until(deadline).ok_or_else(|| {
            // Worded as a missed reply: the client is told the daemon is
            // unresponsive.
            let err = io::Error::new(
                io::ErrorKind::TimedOut,
                "no reply to the dial that holds this session id",
            );
            fail("handshake", err)
        })?;
        if self.sessions.read().contains_key(session_id) {
            return Err(StreamingError::SessionExists(session_id.to_string()));
        }
        let timeout = || {
            self.reply_timeout
                .min(deadline.saturating_duration_since(Instant::now()))
        };
        let daemon = DaemonId::of(&stream, &self.socket);
        let mut writer = stream
            .try_clone()
            .map_err(|e| fail("cannot clone stream", e))?;
        let reader = MuxLines::spawn(stream).map_err(|e| fail("cannot start reader", e))?;

        // Version exchange first: skew with an older daemon is a supported
        // state, so it degrades to a logged note, never a refusal.
        let daemon_stamp =
            negotiate_version(&mut writer, &reader, timeout()).map_err(|e| fail("version", e))?;
        log_daemon_skew(session_id, daemon_stamp.as_deref());
        // Capability discovery: an unknown-command `%error` is a pre-feature
        // daemon (the reply body names the verb), not a failure — degrade to
        // no optional features. Any other error (timeout, closed
        // connection, a real failure of a verb the daemon does know) still
        // fails the connect (ARC-002).
        let commands = match command(&mut writer, &reader, "list-commands", timeout()) {
            Ok(lines) => lines,
            Err(err) if is_unknown_command_reply(&err, "list-commands") => Vec::new(),
            Err(err) => return Err(fail("list-commands", err)),
        };
        let advertises = |verb: &str, feature: &str| {
            commands.iter().any(|line| {
                let mut words = line.split_whitespace();
                words.next() == Some(verb) && words.any(|w| w == feature)
            })
        };

        // A `workspace-active` dial, or one that takes the first pane, shows
        // another pane when the one picked closes under it. A dial that names
        // its pane does not.
        let picks_pane = matches!(self.selector, MuxPaneSelector::FromSessionId)
            && matches!(pane_number_from_session_id(session_id), Ok(None));
        // Opened by the first refusal: a slow first attempt is still retried.
        let mut retry_until = None;
        let (pane, info, window, mut terminal, title, seed) = loop {
            // What an abandoned attempt was told is about its pane.
            reader.pushed.replace(Some(Vec::new()));
            match self.seed_pane(session_id, &mut writer, &reader, &advertises, &timeout) {
                Ok(seeded) => break seeded,
                Err((what, err)) => {
                    // `Other` is the daemon's `%error` or a listing with no
                    // active pane.
                    if !picks_pane || err.kind() != io::ErrorKind::Other {
                        return Err(fail(what, err));
                    }
                    let until = *retry_until
                        .get_or_insert_with(|| (Instant::now() + RESOLVE_WINDOW).min(deadline));
                    if Instant::now() + RESOLVE_PAUSE >= until {
                        return Err(fail(what, err));
                    }
                    std::thread::sleep(RESOLVE_PAUSE);
                }
            }
        };
        let history = history_flag(&terminal, advertises("refresh-client", "history"));
        terminal.process(seed.screen.as_bytes());
        terminal.process(seed.pushed_state().as_bytes());
        if let Some((stack, flags)) = &seed.hidden {
            terminal.set_hidden_keyboard_state(stack, *flags);
        }
        let label = (info.first().is_some_and(|l| parse_label_token(l)) && !title.is_empty())
            .then(|| title.clone());
        terminal.set_title(title);
        // The daemon's pane answers terminal queries itself; the mirror's
        // copies would double every reply.
        terminal.drain_responses();
        let seed_ids = ingest_graphics_seed(&mut terminal, &seed.graphics);
        // What the replay raised is not news to anyone.
        terminal.poll_events();
        let seeded_on_alt = terminal.is_alt_screen_active();
        let terminal = Arc::new(RwLock::new(terminal));

        let writer = Arc::new(Mutex::new(Some(writer)));
        let graphics_panes = Arc::new(Mutex::new(HashMap::new()));
        let seed_pane = format!("pane-{pane}");
        {
            let mut map = graphics_panes.lock();
            for id in seed_ids {
                map.insert(id, seed_pane.clone());
            }
        }
        let link = Arc::new(MirrorLink {
            follows_active: session_id == ACTIVE_WORKSPACE_SESSION_ID,
            daemon_stamp: crate::mux::handshake::stamp_field(daemon_stamp.as_deref()).to_owned(),
            cwd_polls: Default::default(),
            drop_commits: advertises("upload-commit", "drop-cell"),
            history,
            pane: Arc::new(Mutex::new(pane)),
            target: Mutex::new(MirrorTarget {
                pane,
                window,
                status: info.first().and_then(|line| parse_viewer_status(line)),
                // The pane-info row just fetched is the lifecycle evidence:
                // the attached viewer reads the pane's current process state,
                // including a state the pane reached before this attach.
                process: {
                    let (exited, code) =
                        parse_pane_exited_token(info.first().map(String::as_str).unwrap_or(""))
                            .unwrap_or((false, None));
                    let state = ServerMessage::PaneProcessState {
                        pane_id: format!("%{pane}"),
                        state: if exited { "exited" } else { "running" }.to_string(),
                        exit_code: exited.then_some(code).flatten(),
                    };
                    if exited {
                        Some(state)
                    } else {
                        None
                    }
                },
                cwd: info.first().and_then(|line| {
                    let cwd = parse_cwd_token(line)?;
                    let host = parse_cwdhost_token(line);
                    Some((cwd, host))
                }),
            }),
            terminal: Arc::clone(&terminal),
            writer: Arc::clone(&writer),
            commands: Default::default(),
            daemon,
            viewer_size: Mutex::new(None),
            alive: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            closed_at: Default::default(),
            sink: Mutex::new(Sink::Buffering(Vec::new())),
            decoder: Default::default(),
            sent_images: Mutex::new(HashSet::new()),
            graphics_panes: Arc::clone(&graphics_panes),
            session: RwLock::new(None),
            output_fence: Mutex::new(seed.generation),
            output_applied: Arc::new(AtomicU64::new(0)),
            label: Mutex::new(label.map(|label| UserTitle {
                label,
                program: String::new(),
            })),
            reflowed_images: AtomicBool::new(false),
            seeded_on_alt: AtomicBool::new(seeded_on_alt),
        });
        spawn_drain(
            Arc::clone(&link),
            reader,
            session_id.to_string(),
            self.socket.clone(),
            self.streaming_server.read().clone(),
            advertises("set-client-cell-borders", "features"),
        );
        self.sessions
            .write()
            .insert(session_id.to_string(), Arc::clone(&link));
        self.pipes.write().insert(
            session_id.to_string(),
            Arc::new(MuxUploadPipe::new(
                Arc::clone(&link),
                self.socket.clone(),
                self.reply_timeout,
            )),
        );

        let input: Box<dyn Write + Send> = Box::new(SendKeysWriter {
            link: Arc::clone(&link),
            socket: self.socket.clone(),
            conns: Arc::clone(&self.inputs),
            held: None,
        });
        drop_idle_inputs(&self.inputs);
        Ok(SessionFactoryResult {
            terminal,
            pty_writer: Some(Arc::new(Mutex::new(input))),
        })
    }

    fn setup_session(
        &self,
        session_id: &str,
        session: &Arc<StreamSessionState>,
    ) -> Result<(), StreamingError> {
        let Some(link) = self.sessions.read().get(session_id).cloned() else {
            return Ok(());
        };
        {
            // One descriptor guard covers pane-shared state and the three
            // connect snapshots (ARC-002): the session reads one consistent
            // pane descriptor instead of four cells that could straddle a
            // retarget.
            let target = link.target.lock();
            *link.session.write() = Some(Arc::downgrade(session));
            *session.output_applied.write() = Some(Arc::clone(&link.output_applied));
            *session.graphics_panes.write() = Some(Arc::clone(&link.graphics_panes));
            session
                .drop_cells
                .store(link.drop_commits, Ordering::Relaxed);
            if link.follows_active {
                *session.connected_pane.write() = Some(link.shared_pane());
            }
            if let Some((size, viewers)) = &target.status {
                session.update_mux_status(size.clone(), viewers.clone());
            }
            if let Some(process) = &target.process {
                session.update_pane_process(process.clone());
            }
            // The pane's cwd as the daemon knows it: the `Connected.cwd`
            // fallback for a pane whose mirror has not seen an OSC 7 (card
            // 01a1ce6a criterion 1). Later cwd changes reach the session
            // through `record_cwd`.
            if let Some((cwd, host)) = &target.cwd {
                session.update_mux_cwd(cwd.clone(), host.clone());
            }
        }
        let sender = session.get_output_sender();
        {
            let mut sink = link.sink.lock();
            if let Sink::Buffering(chunks) = &mut *sink {
                // Drain in order, each chunk with its own damage — the
                // broadcaster merges per batch window. `try_send` alone
                // dropped the overflow past the channel's capacity — a
                // dropped attach-buffered chunk is the bare-ESC corruption
                // par-term recorded — so retry on Full; the broadcaster
                // loop is already running (spawned before this call) and
                // frees capacity as it drains.
                flush_buffered(&sender, std::mem::take(chunks));
            }
            *sink = Sink::Live(sender);
        }

        // A viewer's resize is a deliberate request for the pane's size
        // (the daemon re-fits to the smallest-viewer minimum); the mirror
        // follows via %layout-change. The pane is read per request so a
        // workspace-active mirror's size contributions follow its
        // retarget.
        let resize_rx = session.get_resize_receiver();
        let link_for_resize = Arc::clone(&link);
        tokio::spawn(async move {
            let mut rx = resize_rx.lock().await;
            // Sizes a newer request replaced are skipped.
            let newest = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<(u16, u16)>| {
                std::iter::from_fn(|| rx.try_recv().ok()).last()
            };
            while let Some(size) = rx.recv().await {
                if link_for_resize.closed.load(Ordering::Relaxed) {
                    break;
                }
                // Stored before the write: with no connection to write on,
                // the reconnect sends it.
                *link_for_resize.viewer_size.lock() = Some(newest(&mut rx).unwrap_or(size));
                // The wait, the writer mutex and the socket write can block:
                // all stay off the runtime worker.
                let link = Arc::clone(&link_for_resize);
                let _ = tokio::task::spawn_blocking(move || link.await_size_claim()).await;
                if let Some(size) = newest(&mut rx) {
                    *link_for_resize.viewer_size.lock() = Some(size);
                }
                if link_for_resize.closed.load(Ordering::Relaxed) {
                    break;
                }
                let link = Arc::clone(&link_for_resize);
                let _ = tokio::task::spawn_blocking(move || link.claim_viewer_size()).await;
            }
        });
        Ok(())
    }

    fn teardown_session(&self, session_id: &str) {
        // The daemon owns the pane: teardown only detaches this mirror.
        self.pipes.write().remove(session_id);
        if let Some(link) = self.sessions.write().remove(session_id) {
            if link.alive.load(Ordering::Relaxed) {
                let _ = link.closed_at.set(Instant::now());
            }
            link.closed.store(true, Ordering::SeqCst);
            *link.sink.lock() = Sink::Closed;
            // The drain drops the connection (and the mirror's whole
            // terminal) as soon as the daemon answers this query.
            // Last-viewer teardown can run on a WebSocket runtime worker,
            // so the wake never blocks.
            link.wake_drain();
        }
        drop_idle_inputs(&self.inputs);
    }

    fn close_on_last_disconnect(&self) -> bool {
        true
    }

    fn upload_pipe(&self, session_id: &str) -> Option<std::sync::Arc<dyn UploadForwarder>> {
        self.pipes
            .read()
            .get(session_id)
            .cloned()
            .map(|pipe| pipe as std::sync::Arc<dyn UploadForwarder>)
    }

    fn pane_create(&self, mux_session: &str, name: Option<&str>) -> io::Result<(String, String)> {
        // One verb on its own short-lived daemon control connection (the
        // upload verbs' shape): a mirror link's connection is read solely
        // by its drain thread, so a request/reply verb cannot share one.
        // The window's single pane is resolved with `list-panes -t` right
        // after the create, on the same connection.
        let deadline = Instant::now() + self.reply_timeout;
        let stream = connect_local_stream_bounded(&self.socket, deadline).inspect_err(|_| {
            crate::streaming::metrics::Metrics::global().mux_socket_error("pane-create-connect");
        })?;
        let mut writer = stream.try_clone()?;
        let reader = MuxLines::spawn(stream)?;
        let name_part = name
            .map(|n| format!(" -n {}", quote_upload_word(n)))
            .unwrap_or_default();
        let window = command(
            &mut writer,
            &reader,
            &format!(
                "new-window -t {}{}",
                quote_upload_word(mux_session),
                name_part
            ),
            self.reply_timeout,
        )?;
        let window_id = window
            .first()
            .map(|line| line.trim().to_string())
            .filter(|id| id.starts_with('@'))
            .ok_or_else(|| {
                io::Error::other(format!("new-window reply carried no window id: {window:?}"))
            })?;
        let panes = command(
            &mut writer,
            &reader,
            &format!("list-panes -t {window_id}"),
            self.reply_timeout,
        )?;
        let pane_id = panes
            .first()
            .and_then(|line| line.split_whitespace().next())
            .filter(|id| id.starts_with('%'))
            .map(str::to_string)
            .ok_or_else(|| io::Error::other(format!("the new window {window_id} has no panes")))?;
        Ok((window_id, pane_id))
    }

    fn is_session_alive(&self, session_id: &str) -> bool {
        self.sessions
            .read()
            .get(session_id)
            .is_some_and(|link| link.alive.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_workspace_resolution_parses_the_daemon_replies() {
        // Bare `switch-client` answers the active workspace's active
        // session, or an empty body when there is none.
        assert_eq!(
            active_session_from_reply(&["$5".to_string()]),
            Some("$5".to_string())
        );
        assert_eq!(active_session_from_reply(&[]), None);
        assert_eq!(active_session_from_reply(&["".to_string()]), None);
        assert_eq!(
            active_session_from_reply(&["%0 @1 80x24".to_string()]),
            None
        );
        // `list-panes -t $N` rows are `%N leaf marker`; only `*` counts.
        assert_eq!(
            active_pane_from_listing(&["%7 0 *".to_string(), "%8 1 -".to_string()]),
            Some(7)
        );
        assert_eq!(
            active_pane_from_listing(&["%8 1 -".to_string(), "%7 0 *".to_string()]),
            Some(7)
        );
        assert_eq!(active_pane_from_listing(&["%8 1 -".to_string()]), None);
        assert_eq!(active_pane_from_listing(&[]), None);
    }
}

/// Regression for the dropped-ESC corruption at attach: the old
/// `let _ = sender.try_send(chunk.clone())` in `setup_session` silently
/// dropped buffered chunks past the channel's capacity, so a pane that
/// produced more than the capacity while unattached delivered a hole to
/// the first viewer. `flush_buffered` parks and retries on Full; with a
/// capacity-2 channel, five chunks and a consumer that starts draining
/// only after the flush has finished, every chunk must land, in order.
#[cfg(test)]
mod flush_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flush_buffered_drops_nothing_when_the_output_channel_is_full() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        const N: usize = 5;
        let chunks: Vec<OutputChunk> = (0..N)
            .map(|i| OutputChunk::plain(format!("chunk{i} ")))
            .collect();

        // Capacity 2, five chunks, the consumer starts draining only after
        // a delay: the flusher must park on Full, not drop. Every receive
        // is bounded, so the pre-fix behavior (overflow dropped) fails the
        // test on a timeout instead of hanging it.
        let flusher = tokio::task::spawn_blocking(move || flush_buffered(&tx, chunks));
        let mut got = Vec::new();
        for _ in 0..N {
            let chunk = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .expect("every buffered chunk arrives within 5s (none dropped)")
                .expect("channel stays open");
            got.push(chunk);
        }
        flusher.await.expect("flusher thread");
        let joined: String = got.iter().map(|c| c.data.as_str()).collect();
        assert_eq!(joined, "chunk0 chunk1 chunk2 chunk3 chunk4 ");
    }
}
