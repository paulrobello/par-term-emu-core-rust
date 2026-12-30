//! The shared par-mux attach client connection layer.
//!
//! [`AttachConn`] is the seam both attach phases build on: it owns the
//! [`MuxClient`] (whose reader thread already splits command replies from
//! pushed notifications), runs the attach handshake in the documented
//! client-contract order, and exposes the push stream as events. Neither
//! phase re-opens the wire.

use crate::mux::build_stamp;
use crate::mux::client::{not_taken, MuxClient, Reply, REPLY_TIMEOUT};
#[cfg(test)]
pub(crate) use crate::mux::handshake::stamp_mismatch_is_quiet;
use crate::mux::handshake::{assess_linked, served_stamp, skew_note};
pub(crate) use crate::mux::handshake::{parse_command_features, parse_feature_tokens};
use crossbeam_channel::{Receiver, RecvTimeoutError, TryRecvError};
use par_term_emu_core::cell_borders::CellBorderFeatures;
use par_term_emu_core::tmux_control::TmuxNotification;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long a user-initiated render command waits before the view gives
/// up on it (ARC-137).
pub(crate) const INTERACTIVE_TIMEOUT: Duration = Duration::from_secs(1);

/// The one deadline startup's reads share: a daemon that answers nothing
/// fails the attach here instead of after one reply timeout per read.
pub(crate) const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a reconnect's wait looks for an interrupt.
const RECONNECT_SLICE: Duration = Duration::from_millis(100);

/// Everything one attach session knows about its daemon connection.
pub struct AttachConn {
    client: MuxClient,
    /// The daemon's `version` reply, when it answered one.
    daemon_stamp: Option<String>,
    /// Feature tokens from `list-commands`' `features …` line; empty when
    /// the daemon predates the command (assume no features).
    daemon_features: Vec<String>,
    /// Per-command feature tokens from `list-commands`' `name [feature …]`
    /// rows, as `(command, token)` pairs.
    command_features: Vec<(String, String)>,
    warnings: HandshakeWarnings,
    /// Commands written without waiting for their reply.
    unwaited: usize,
    /// When replies last arrived and how many of `unwaited` had then been
    /// answered; `None` while none are owed.
    owed_mark: Option<(Instant, usize)>,
    /// What the host terminal reported: its background and its cell size in
    /// pixels.
    host_background: Option<(u8, u8, u8)>,
    host_foreground: Option<(u8, u8, u8)>,
    host_cell_pixels: Option<(u16, u16)>,
}

/// Handshake findings for the caller to surface, per the client contract.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HandshakeWarnings {
    /// The daemon's stamp differs from this client's in a way the contract
    /// says to warn about (pre-formatted for eprintln!).
    pub stamp_mismatch: Option<String>,
    /// `list-commands` came back as an unknown-command error: a pre-feature
    /// daemon. Attach proceeds assuming no features.
    pub pre_feature_daemon: bool,
}

/// One event on the client side of a control connection. A channel error of
/// `Disconnected` (recv family) is the connection-ended signal — the daemon
/// closed the socket, whether by `%exit` shutdown, eviction, or process
/// death.
pub type AttachEvent = TmuxNotification;

impl AttachConn {
    /// Connect to the daemon already listening at `path` and run the attach
    /// handshake. Never spawns a daemon: a connect error means no live
    /// server owns the path, and the caller reports it with the standard
    /// "no daemon running on <path>" message. `TimedOut` is not that: the
    /// daemon is there and did not take the connection, or did not answer,
    /// within [`STARTUP_TIMEOUT`].
    pub fn connect(path: &Path) -> io::Result<Self> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let client = MuxClient::connect_within(path, STARTUP_TIMEOUT)?;
        Self::handshake(client, deadline)
    }

    /// [`Self::connect`] for a client that lost its daemon: one that is busy
    /// is retried for [`REPLY_TIMEOUT`], and `interrupted`, asked once an
    /// attempt has waited its slice out, ends the wait with
    /// `ErrorKind::Interrupted`.
    pub(crate) fn reconnect(
        path: &Path,
        interrupted: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            let slice = deadline.min(Instant::now() + RECONNECT_SLICE);
            match MuxClient::connect_bounded(path, slice) {
                Ok(client) => return Self::handshake(client, Instant::now() + STARTUP_TIMEOUT),
                Err(err) if err.kind() != io::ErrorKind::TimedOut => return Err(err),
                Err(_) if interrupted() => return Err(io::ErrorKind::Interrupted.into()),
                Err(_) if Instant::now() < deadline => {}
                Err(_) => return Err(not_taken(path, REPLY_TIMEOUT)),
            }
        }
    }

    fn handshake(client: MuxClient, deadline: Instant) -> io::Result<Self> {
        let mut conn = Self {
            client,
            daemon_stamp: None,
            daemon_features: Vec::new(),
            command_features: Vec::new(),
            warnings: HandshakeWarnings::default(),
            unwaited: 0,
            owed_mark: None,
            host_background: None,
            host_foreground: None,
            host_cell_pixels: None,
        };
        conn.run_handshake(deadline)?;
        Ok(conn)
    }

    /// The attach handshake, in the documented client-contract order
    /// (docs/MUX.md, `version` / `list-commands` / `set-client-colors` /
    /// `refresh-client -p` bullets):
    ///
    /// 1. `version` — stamp comparison, warn-only on mismatch; quiet when
    ///    the stamps match or only `+unknown` identities are comparable.
    /// 2. `list-commands` — capability discovery; an unknown-command error
    ///    means a pre-feature daemon (assume no features).
    /// 3. `refresh-client -C WxH -p WxH` — renderer grid and cell pixels.
    ///    This target-less report declares no per-pane chrome: the
    ///    renderer's border/gap/gutter options resolve from the config
    ///    after connect, so the render session's `-t` reports (seed,
    ///    resize, reseed) carry the `-I` declaration instead
    ///    ([`Self::chrome_declaration`]; docs/MUX.md `refresh-client -I`).
    ///
    /// The first control command (step 1) also registers this connection,
    /// so the registration replay (`%pane-exited` per held pane,
    /// `%layout-change` per zoomed window) is queued on the push stream by
    /// the time this returns — or lands moments later; it is broadcast, not
    /// reply. The caller drains it through [`Self::drain_pending_events`].
    fn run_handshake(&mut self, deadline: Instant) -> io::Result<()> {
        // 1. Version stamp. Both sides read crate::mux::build_stamp() — the
        //    daemon serves its own compile's value.
        let served = match self.startup_read("version", deadline) {
            Ok(reply) => served_stamp(reply.ok, &reply.body),
            Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(err),
            // Any other failure surfaces again on the next read.
            Err(_) => None,
        };
        // An `%error` (or silent) `version` is a legacy daemon, version
        // unknown: degrade to compatibility mode with one note, never fail.
        // The caller prints the note on stderr (the attach client caps the
        // `log` facade at Error, so a log line would never show).
        let skew = assess_linked(served.as_deref());
        self.warnings.stamp_mismatch = skew_note(build_stamp(), &skew);
        self.daemon_stamp = served;

        // 2. Capability discovery.
        match self.startup_read("list-commands", deadline) {
            Err(err) if err.kind() == io::ErrorKind::TimedOut => return Err(err),
            Ok(reply) if reply.ok => {
                self.daemon_features = parse_feature_tokens(&reply.body);
                self.command_features = parse_command_features(&reply.body);
            }
            // Pre-feature daemon: the unknown-command %error.
            _ => self.warnings.pre_feature_daemon = true,
        }

        // 3. Renderer size + cell pixels. Sent without -t: the daemon
        //    accepts the target-less form and registers this connection as
        //    a viewer (the pane-info handshake report names the target when
        //    there is one), sizing the shown pane to the renderer's grid.
        let (cols, rows) = terminal_grid();
        let (cw, ch) = cell_pixels();
        match self.startup_read(
            &format!("refresh-client -C {cols}x{rows} -p {cw}x{ch}"),
            deadline,
        ) {
            Err(err) if err.kind() == io::ErrorKind::TimedOut => Err(err),
            _ => Ok(()),
        }
    }

    /// One handshake command within what is left of `deadline`.
    fn startup_read(&mut self, command: &str, deadline: Instant) -> io::Result<Reply> {
        let left = deadline.saturating_duration_since(Instant::now());
        self.client.send_checked_timeout(command, left)
    }

    /// Whether owed replies have made no progress for
    /// [`INTERACTIVE_TIMEOUT`]: a write to a stopped daemon still succeeds,
    /// so only the age of what it owes shows it.
    pub(crate) fn replies_stalled(&mut self, now: Instant) -> bool {
        let owed = self.client.outstanding();
        let answered = self.unwaited.saturating_sub(owed);
        let (since, before) = self.owed_mark.unwrap_or((now, answered));
        let since = if answered > before { now } else { since };
        self.owed_mark = (owed > 0).then_some((since, answered));
        owed > 0 && now.saturating_duration_since(since) >= INTERACTIVE_TIMEOUT
    }

    /// Tell the daemon what the host terminal reported, so that the answers
    /// it gives the panes are the host's. `None` leaves what was told before.
    /// The cell size goes with the host grid, so a report for a pane's own
    /// size follows this one.
    pub(crate) fn report_host(
        &mut self,
        background: Option<(u8, u8, u8)>,
        cell_pixels: Option<(u16, u16)>,
    ) {
        if let Some(background) = background {
            let report = self.background_report(background);
            let _ = self.send_checked(&report);
        }
        if let Some((width, height)) = cell_pixels {
            self.host_cell_pixels = cell_pixels;
            let (cols, rows) = terminal_grid();
            let _ = self.send_checked(&format!(
                "refresh-client -C {cols}x{rows} -p {width}x{height}"
            ));
        }
    }

    /// The command that tells the daemon the host's background, remembered
    /// for a later connection. No background the host has not reported is
    /// ever sent: the daemon gives it to every pane.
    pub(crate) fn background_report(&mut self, bg: (u8, u8, u8)) -> String {
        self.color_report(None, Some(bg), true).unwrap_or_default()
    }

    /// The report for the colours in force, or `None` when this connection
    /// already holds them (`again` sends them anyway).
    ///
    /// The daemon keeps one pair for every client and has no command that
    /// withdraws one. So a background goes with the daemon's own white when
    /// no text colour is in force, which replaces what another client's
    /// theme left, and a colour this connection told and no longer has goes
    /// back to the daemon's built-in.
    pub(crate) fn color_report(
        &mut self,
        fg: Option<(u8, u8, u8)>,
        bg: Option<(u8, u8, u8)>,
        again: bool,
    ) -> Option<String> {
        const BUILT_IN_FG: (u8, u8, u8) = (0xe5, 0xe5, 0xe5);
        const BUILT_IN_BG: (u8, u8, u8) = (0, 0, 0);
        let (told_fg, told_bg) = (self.host_foreground, self.host_background);
        let fg = fg
            .or_else(|| (bg.is_some() || told_fg.is_some()).then_some(BUILT_IN_FG))
            .filter(|fg| again || told_fg != Some(*fg));
        let bg = bg
            .or_else(|| told_bg.map(|_| BUILT_IN_BG))
            .filter(|bg| again || told_bg != Some(*bg));
        let mut report = String::from("set-client-colors");
        for (flag, color) in [("-f", fg), ("-b", bg)] {
            if let Some((r, g, b)) = color {
                report.push_str(&format!(" {flag} {r:02x}{g:02x}{b:02x}"));
            }
        }
        self.host_foreground = fg.or(told_fg);
        self.host_background = bg.or(told_bg);
        (fg.is_some() || bg.is_some()).then_some(report)
    }

    /// Report to this daemon what `old` was told.
    pub(crate) fn report_host_as(&mut self, old: &Self) {
        self.report_host(old.host_background, old.host_cell_pixels);
    }

    /// The handshake's findings, for the caller to surface.
    pub fn warnings(&self) -> &HandshakeWarnings {
        &self.warnings
    }

    /// The daemon's build stamp, when the handshake received one.
    pub fn daemon_stamp(&self) -> Option<&str> {
        self.daemon_stamp.as_deref()
    }

    /// Feature tokens the daemon announced (empty for a pre-feature daemon).
    pub fn daemon_features(&self) -> &[String] {
        &self.daemon_features
    }

    /// True when the daemon advertises `token` among its features.
    pub fn has_feature(&self, token: &str) -> bool {
        self.daemon_features.iter().any(|f| f == token)
    }

    /// True when the daemon's `list-commands` row for `command` carries
    /// `token` (e.g. `refresh-client chrome`).
    pub fn has_command_feature(&self, command: &str, token: &str) -> bool {
        self.command_features
            .iter()
            .any(|(c, t)| c == command && t == token)
    }

    /// The `refresh-client -C` size-report suffix declaring this client's
    /// per-pane chrome (` -I border=B,gap=N,gutter=G[,divider=1]`) — empty
    /// when the daemon predates the `chrome` feature or when no chrome is
    /// painted. A daemon without the `divider` feature is not told of
    /// dividers: it would refuse the whole report over the unknown key.
    /// The gate is the feature token, not the flag's reception: an older
    /// daemon ignores `-I` and keeps full-rect PTYs, so the renderer must
    /// know whether the daemon reserves before it sizes its emulators to
    /// the interior.
    pub fn chrome_declaration(&self, chrome: crate::mux::layout::PaneChrome) -> String {
        let mut chrome = chrome;
        chrome.divider &= self.has_command_feature("refresh-client", "divider");
        if chrome.is_none() || !self.has_command_feature("refresh-client", "chrome") {
            String::new()
        } else {
            format!(" -I {}", chrome.to_wire())
        }
    }

    /// The `refresh-client -C` size-report suffix declaring this
    /// connection the attach TUI (` -T`) — empty when the daemon predates
    /// the `tui` feature: an older daemon rejects the unknown flag, so the
    /// report would not land.
    pub fn tui_declaration(&self) -> &'static str {
        if self.has_command_feature("refresh-client", "tui") {
            " -T"
        } else {
            ""
        }
    }

    /// Send one control command and take its reply block — the query/mutate
    /// path both attach phases use beyond the handshake.
    pub fn send_checked(&mut self, command: &str) -> io::Result<Reply> {
        self.client.send_checked(command)
    }

    /// [`Self::send_checked`] bounded by `timeout`: the status refresh's
    /// path, so a wedged daemon delays the bar instead of freezing input.
    pub fn send_checked_timeout(&mut self, command: &str, timeout: Duration) -> io::Result<Reply> {
        self.client.send_checked_timeout(command, timeout)
    }

    /// [`Self::send_checked_timeout`] at [`INTERACTIVE_TIMEOUT`]: the
    /// user-initiated path. A timed-out command's reply is still owed and
    /// is discarded on arrival by the client's abandoned-reply count, so
    /// later commands stay aligned.
    pub fn send_interactive(&mut self, command: &str) -> io::Result<Reply> {
        self.client
            .send_checked_timeout(command, INTERACTIVE_TIMEOUT)
    }

    /// Write `command` without waiting; the reply comes back from
    /// [`Self::poll_replies`] under the returned token.
    pub fn send_nowait(&mut self, command: &str) -> io::Result<u64> {
        let token = self.client.send_nowait(command)?;
        self.unwaited += 1;
        Ok(token)
    }

    /// Write `command` without waiting and discard its reply.
    pub fn send_forget(&mut self, command: &str) -> io::Result<()> {
        self.client.send_forget(command)?;
        self.unwaited += 1;
        Ok(())
    }

    /// Async replies that have arrived, in order. Never blocks.
    pub fn poll_replies(&mut self) -> Vec<(u64, Reply)> {
        self.client.poll_replies()
    }

    /// Async and fire-and-forget commands still awaiting their reply.
    pub fn outstanding(&self) -> usize {
        self.client.outstanding()
    }

    /// The push stream: everything the daemon sends that is not a command
    /// reply, already parsed. `Err(Disconnected)` (recv family) is the
    /// connection-ended signal.
    pub fn notifications(&self) -> &Receiver<AttachEvent> {
        self.client.notifications()
    }

    /// Non-blocking snapshot: next pushed notification, or an error that is
    /// `Disconnected` once the daemon closed the connection.
    pub fn try_recv(&self) -> Result<AttachEvent, TryRecvError> {
        self.client.notifications().try_recv()
    }

    /// Drain everything currently queued — the registration replay arrives
    /// this way right after the handshake — newest last.
    pub fn drain_pending_events(&self) -> Vec<AttachEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.client.notifications().try_recv() {
            out.push(event);
        }
        out
    }

    /// Block for the next pushed notification up to `timeout`, so an idle
    /// loop can poll other sources (stdin, resize) between daemon pushes.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<AttachEvent, RecvTimeoutError> {
        self.client.notifications().recv_timeout(timeout)
    }

    /// Block for the next pushed notification. `None` once the daemon
    /// closed the connection.
    pub fn recv(&self) -> Option<AttachEvent> {
        self.client.notifications().recv().ok()
    }
}

/// What the host-terminal probe learned while raw mode was up and the
/// pump's stdin reader had not yet started. `background` is the OSC 11
/// reply; `cell_pixels` is the XTWINOPS reply as `(cell_width,
/// cell_height)`; `primer` is every stdin byte the probe consumed that
/// was not a probed reply, in stream order, for `Stdin::new_with_primer`.
/// A field stays `None` when the host never answered within the deadline;
/// callers keep their construction defaults then.
/// `kitty_graphics` is the kitty query's answer: `Some(true)` for an
/// `OK`, `Some(false)` for an error reply or a DA1 that arrived with no
/// kitty answer before it (the host does not speak the protocol), `None`
/// when the query was not sent or nothing answered in the window.
/// `cell_borders` is the cell border query's answer: the feature list of
/// a `cell-border;ok` reply that arrived before DA1, `None` for a DA1
/// with no such reply (no support), an empty list, or no query.
#[derive(Default)]
pub(crate) struct HostProbe {
    pub background: Option<(u8, u8, u8)>,
    pub cell_pixels: Option<(u16, u16)>,
    pub kitty_graphics: Option<bool>,
    pub cell_borders: Option<par_term_emu_core::cell_borders::CellBorderFeatures>,
    pub primer: Vec<u8>,
    pub awaiting_border_da1: bool,
}

/// Which queries one probe batch carries. Every one is optional, and
/// whichever are requested share the batch's single DA1 sentinel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ProbeQueries {
    /// The render client's frame queries: the OSC 11 background and the
    /// XTWINOPS cell pixels.
    pub frame: bool,
    /// The kitty graphics support query.
    pub kitty: bool,
    /// The cell border capability query.
    pub cell_borders: bool,
}

/// The image id the kitty support query carries — the client's own; the
/// host never stores it (`a=q` only validates).
pub(crate) const KITTY_QUERY_ID: u32 = 31;

/// The kitty graphics support query (a 1x1 RGB direct-data image,
/// `a=q`).
#[cfg(unix)]
pub(crate) const KITTY_QUERY_BODY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

#[cfg(unix)]
pub(crate) use crate::mux::host_stream::CELL_BORDER_QUERY;

/// Primary Device Attributes: the batch's sentinel. Every terminal
/// answers it, and answers come in order, so a support query's reply
/// shows up before the DA1 reply or the host does not speak that
/// protocol (kitty's documented detection; the border spec's).
#[cfg(unix)]
pub(crate) const DA1_QUERY: &[u8] = b"\x1b[c";

/// The probe batch for `queries`: the frame queries, then the kitty and
/// cell border support queries, then the one DA1 sentinel. Its reply ends
/// the batch's, so no later reply is waited for.
#[cfg(unix)]
pub(crate) fn probe_query(queries: ProbeQueries) -> Vec<u8> {
    let mut query = Vec::new();
    if queries.frame {
        query.extend_from_slice(b"\x1b]11;?\x1b\\\x1b[16t");
    }
    if queries.kitty {
        query.extend_from_slice(KITTY_QUERY_BODY);
    }
    if queries.cell_borders {
        query.extend_from_slice(CELL_BORDER_QUERY);
    }
    if queries != ProbeQueries::default() {
        query.extend_from_slice(DA1_QUERY);
    }
    query
}

/// Whether a kitty graphics reply payload — the bytes between `ESC _ G`
/// and the ST — answers [`KITTY_QUERY_BODY`]: `Some(true)` for `OK`,
/// `Some(false)` for an error message, `None` for another id.
pub(crate) fn kitty_query_reply(payload: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(payload).ok()?;
    let (keys, message) = text.split_once(';')?;
    let id = format!("i={KITTY_QUERY_ID}");
    keys.split(',')
        .any(|kv| kv == id)
        .then(|| message.starts_with("OK"))
}

/// The queries the render client sends at launch. `tmux`, `sty` and `term`
/// are the values of `TMUX`, `STY` and `TERM`.
pub(crate) fn render_probe_queries(
    kitty_graphics: bool,
    tmux: Option<&str>,
    sty: Option<&str>,
    term: Option<&str>,
) -> ProbeQueries {
    let set = |value: Option<&str>| value.is_some_and(|value| !value.is_empty());
    // tmux and screen take an APC string as the pane or window title.
    let multiplexer = set(tmux)
        || set(sty)
        || term.is_some_and(|term| term.starts_with("tmux") || term.starts_with("screen"));
    ProbeQueries {
        frame: true,
        kitty: kitty_graphics && !multiplexer,
        cell_borders: true,
    }
}

/// Probe the host terminal's background color (OSC 11, `ESC ] 11 ; ? ST`)
/// and character-cell pixel size (XTWINOPS `CSI 16 t`): write both
/// queries and wait up to 150 ms for the replies on stdin, poll(2)-based
/// so a silent host costs only the deadline. Unix only. Must run while
/// raw mode is up and BEFORE the pump's stdin reader thread starts (the
/// probe is, briefly, the tty's only reader).
///
/// `primer` is every stdin byte the probe consumed that is not a probed
/// reply, in stream order — keystrokes that landed inside the probe's
/// window and the bytes before, between, and after the replies in the
/// same accumulated chunks. The caller MUST prime them back into the
/// pump's stdin stream (`Stdin::new_with_primer`); dropping them eats the
/// user's first keystrokes.
///
/// Race audit (round 3): the probe and the pump's stdin reader never run
/// concurrently — the reader thread is born in `Stdin::new_with_primer`,
/// after `probe_host_terminal` returned — so the replies cannot be stolen
/// mid-window. The shapes that miss a reply are timing, not racing: a
/// host answering after the 150 ms deadline (the reply bytes then reach
/// the Stdin reader, whose parser drops unknown OSC/CSI spellings — the
/// bytes are consumed and discarded, never forwarded to a pane), and a
/// reply the parser cannot read (non-UTF-8). Both degrade to `None`,
/// whose fallbacks are terminal-default cell fill — see
/// `PaneRenderer::set_background` — and the 10x20 construction cell
/// size, so a missed probe can never paint a wrong color or size a pane
/// grid wrong.
///
/// With `queries.kitty` the probe also writes [`KITTY_QUERY_BODY`] and
/// waits for its answer (the kitty reply or the DA1 sentinel) within the
/// same window; a missed answer stays `None` and a late one reaches the
/// stdin parser, which reports it. `queries.cell_borders` rides the same
/// way: a `cell-border;ok` reply before DA1 is support, a DA1 without
/// one is not.
#[cfg(unix)]
pub(crate) fn probe_host_terminal(queries: ProbeQueries) -> HostProbe {
    use nix::poll;
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    {
        let mut out = std::io::stdout().lock();
        let query = probe_query(queries);
        if out.write_all(&query).is_err() || out.flush().is_err() {
            return HostProbe::default();
        }
    }
    let mut kitty_pending = queries.kitty;
    let mut borders_pending = queries.cell_borders;
    let mut sentinel_pending = queries != ProbeQueries::default();
    let deadline = std::time::Instant::now() + Duration::from_millis(150);
    let mut probe = HostProbe::default();
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 32];
    let stdin = std::io::stdin();
    let handle = stdin.lock();
    let mut tty = crate::mux::attach::lifecycle::reopen_nonblocking(handle.as_fd()).ok();
    loop {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let remaining = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis()
            .min(150) as u16;
        let mut fds = [poll::PollFd::new(handle.as_fd(), poll::PollFlags::POLLIN)];
        let ready = match poll::poll(&mut fds, Some(remaining)) {
            Ok(ready) => ready,
            // SIGWINCH: `poll` is not restarted, and the replies still come.
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        };
        if ready == 0 {
            break; // deadline hit with nothing to read
        }
        // The descriptor itself: std's stdin buffers what a read this size
        // leaves behind, where `poll` cannot see it.
        let read = match &mut tty {
            Some(tty) => std::io::Read::read(tty, &mut buf),
            None => nix::unistd::read(handle.as_fd(), &mut buf).map_err(std::io::Error::from),
        };
        let n = match read {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => break,
        };
        if n == 0 {
            break; // EOF: not a tty / host answered nothing
        }
        acc.extend_from_slice(&buf[..n]);
        // Strip every complete reply already in the chunk, earliest
        // first, so a chunk holding both replies (or a reply sharing a
        // read with keystrokes) resolves in one pass.
        while let Some((reply, leftover)) = split_around_reply(&acc) {
            match reply {
                ProbeReply::Background(color) => probe.background = Some(color),
                ProbeReply::CellPixels(size) => probe.cell_pixels = Some(size),
                ProbeReply::Kitty(ok) => {
                    if kitty_pending {
                        probe.kitty_graphics = Some(ok);
                    }
                }
                ProbeReply::CellBorders(features) => {
                    // An `ok` with no feature draws nothing: no support.
                    if borders_pending && !features.is_empty() {
                        probe.cell_borders = Some(features);
                    }
                }
                ProbeReply::DeviceAttributes => {
                    if kitty_pending && probe.kitty_graphics.is_none() {
                        probe.kitty_graphics = Some(false);
                    }
                    kitty_pending = false;
                    borders_pending = false;
                    sentinel_pending = false;
                }
            }
            acc = leftover;
        }
        let frame_done =
            !queries.frame || (probe.background.is_some() && probe.cell_pixels.is_some());
        if frame_done && !sentinel_pending {
            break;
        }
        if acc.len() > 256 {
            break; // runaway traffic; hand back what arrived
        }
    }
    probe.primer = acc;
    probe.awaiting_border_da1 = sentinel_pending;
    probe
}

/// Parse an X11 color spec body after `rgb:` (`rr/gg/bb` with 1-4 hex
/// digits per component) into 8-bit channels.
pub(crate) fn parse_rgb_spec(body: &str) -> Option<(u8, u8, u8)> {
    let mut parts = body.split('/');
    let component = |raw: &str| -> Option<u8> {
        // Scale a 1-4 hex-digit component to 8 bits. The max must be
        // computed in u32: a 4-digit component's max is 0xFFFF, and
        // `1u16 << 16` would shift-overflow — the field defect that
        // turned Ghostty's 16-bit replies (`rgb:1e1e/…`) into garbage.
        let value = u32::from_str_radix(raw, 16).ok()?;
        let digits = raw.len().clamp(1, 4) as u32;
        let max = (1u32 << (4 * digits)) - 1;
        Some((value.min(max) * 255 / max) as u8)
    };
    let r = component(parts.next()?)?;
    let g = component(parts.next()?)?;
    let b = component(parts.next()?)?;
    Some((r, g, b))
}

/// Locate a complete OSC 11 color report in a raw byte stream and return
/// its color plus the byte span (start..end, end exclusive) covering the
/// whole reply — introducer through terminator — so the caller can split
/// around it and re-prime the surrounding bytes.
///
/// `None` while the reply is incomplete (split across reads): the probe
/// keeps the bytes and polls again.
#[cfg(unix)]
fn find_osc_color_reply(bytes: &[u8]) -> Option<((u8, u8, u8), core::ops::Range<usize>)> {
    let text = core::str::from_utf8(bytes).ok()?;
    let start = text.find("\x1b]11;")?;
    let value = text[start + "\x1b]11;".len()..].strip_prefix("rgb:")?;
    let end = value.find(['\x1b', '\x07'])?;
    let (r, g, b) = parse_rgb_spec(&value[..end])?;
    // ST is the two-byte ESC \ ; BEL is one byte. When the ESC here is a
    // bare introducer of the NEXT escape sequence rather than an ST, stop
    // the span at the ESC so that sequence stays intact for the primer.
    let tail = &value.as_bytes()[end..];
    let terminator_len = match tail {
        [b'\x07', ..] => 1,
        [b'\x1b', b'\\', ..] => 2,
        _ => 1,
    };
    let reply_end = start + "\x1b]11;".len() + "rgb:".len() + end + terminator_len;
    Some(((r, g, b), start..reply_end))
}

/// Locate a complete XTWINOPS cell-size report — xterm's
/// `CSI 6 ; height ; width t` answer to a `CSI 16 t` query — and return
/// `(cell_width, cell_height)` plus the byte span covering the whole
/// reply, introducer through terminator, so the caller can split around
/// it and re-prime the surrounding bytes.
///
/// Only a leading `6` parameter matches: the family's other replies
/// (`CSI 4 ; h ; w t` window pixels, `CSI 8 ; h ; w t` character grid)
/// are sequences a host may legitimately send near attach time, not cell
/// answers. `None` while the reply is incomplete (split across reads),
/// the parameters are not two positive numbers, or there are more than
/// two.
#[cfg(unix)]
fn find_xtwinops_cell_reply(bytes: &[u8]) -> Option<((u16, u16), core::ops::Range<usize>)> {
    let text = core::str::from_utf8(bytes).ok()?;
    let start = text.find("\x1b[6;")?;
    let rest = &text[start + "\x1b[6;".len()..];
    let end = rest.find('t')?;
    let mut parts = rest[..end].split(';');
    let height: u16 = parts.next()?.parse().ok()?;
    let width: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || height == 0 || width == 0 {
        return None;
    }
    Some(((width, height), start..start + "\x1b[6;".len() + end + 1))
}

/// Locate a complete kitty graphics reply to [`KITTY_QUERY_BODY`]
/// (`ESC _ G i=31 ; OK|<error> ST`) and return whether it is `OK`, plus
/// its byte span. `None` while absent or incomplete, or when the reply
/// carries another id.
#[cfg(unix)]
fn find_kitty_reply(bytes: &[u8]) -> Option<(bool, core::ops::Range<usize>)> {
    let start = bytes.windows(3).position(|w| w == b"\x1b_G")?;
    let body = &bytes[start + 3..];
    let end = body.windows(2).position(|w| w == b"\x1b\\")?;
    let ok = kitty_query_reply(&body[..end])?;
    Some((ok, start..start + 3 + end + 2))
}

/// Locate a complete primary device-attributes reply (`CSI ? Ps… c`, the
/// DA1 answer that follows it) and return its byte span.
#[cfg(unix)]
fn find_da1_reply(bytes: &[u8]) -> Option<core::ops::Range<usize>> {
    let mut from = 0;
    while let Some(offset) = bytes[from..].windows(3).position(|w| w == b"\x1b[?") {
        let start = from + offset;
        let params = &bytes[start + 3..];
        let len = params
            .iter()
            .position(|b| !(b.is_ascii_digit() || *b == b';'))?;
        if params[len] == b'c' {
            return Some(start..start + 3 + len + 1);
        }
        from = start + 3;
    }
    None
}

/// Locate a complete cell border capability reply (`DCS 1 + b
/// cell-border;ok;VERSION;FEATURES ST`, the answer to
/// the launch probe) and return its feature list plus its byte
/// span; unknown feature names are dropped. `None` while absent or
/// incomplete, or for any other DCS payload (the `q` echo, another
/// namespace, a non-`ok` answer). The stdin parser's late-reply arm
/// reads it on every platform.
pub(crate) fn find_border_reply(
    bytes: &[u8],
) -> Option<(CellBorderFeatures, core::ops::Range<usize>)> {
    let start = bytes.windows(5).position(|w| w == b"\x1bP1+b")?;
    let body = &bytes[start + 5..];
    let end = body.windows(2).position(|w| w == b"\x1b\\")?;
    let payload = std::str::from_utf8(&body[..end]).ok()?;
    let features = payload
        .strip_prefix("cell-border;ok;")?
        .split_once(';')?
        .1
        .parse()
        .ok()?;
    Some((features, start..start + 5 + end + 2))
}

/// One probed reply kind, for [`split_around_reply`].
#[cfg(unix)]
enum ProbeReply {
    Background((u8, u8, u8)),
    CellPixels((u16, u16)),
    Kitty(bool),
    CellBorders(CellBorderFeatures),
    DeviceAttributes,
}

/// The probe's seam: when `acc` holds a complete reply of any probed
/// kind, return it with every byte around it (keystrokes before plus bytes
/// trailing) in stream order — the caller re-primes this remainder
/// through `Stdin::new_with_primer` so keystrokes that landed inside the
/// probe window still reach their consumer. When several kinds are
/// complete, the reply that starts earliest comes back first. `None`
/// keeps the probe polling (reply absent, incomplete, or split across
/// reads).
#[cfg(unix)]
fn split_around_reply(acc: &[u8]) -> Option<(ProbeReply, Vec<u8>)> {
    let candidates = [
        find_osc_color_reply(acc).map(|(c, span)| (ProbeReply::Background(c), span)),
        find_xtwinops_cell_reply(acc).map(|(p, span)| (ProbeReply::CellPixels(p), span)),
        find_kitty_reply(acc).map(|(ok, span)| (ProbeReply::Kitty(ok), span)),
        find_border_reply(acc).map(|(features, span)| (ProbeReply::CellBorders(features), span)),
        find_da1_reply(acc).map(|span| (ProbeReply::DeviceAttributes, span)),
    ];
    let (reply, span) = candidates
        .into_iter()
        .flatten()
        .min_by_key(|(_, span)| span.start)?;
    let mut leftover = Vec::with_capacity(acc.len() - span.len());
    leftover.extend_from_slice(&acc[..span.start]);
    leftover.extend_from_slice(&acc[span.end..]);
    Some((reply, leftover))
}

#[cfg(not(unix))]
pub(crate) fn probe_host_terminal(_queries: ProbeQueries) -> HostProbe {
    HostProbe::default()
}

/// The construction-default per-cell pixel size the handshake reports
/// before the probe has answered (the XTWINOPS reply supersedes it with
/// a follow-up `refresh-client -C … -p …` once known — the daemon's
/// client cell-size record is latest-report-wins).
fn cell_pixels() -> (u16, u16) {
    (10, 20)
}

/// The host terminal's character-cell grid size, `(cols, rows)`, falling
/// back to 80x24 when stdin is not a tty (tests, pipes). A tty can still
/// report a zero axis before its first resize event (ConPTY does until the
/// init query is answered), which the daemon's size grammar rejects — the
/// fallback covers that too.
pub(crate) fn terminal_grid() -> (u16, u16) {
    match crossterm::terminal::size() {
        Ok((cols, rows)) if cols > 0 && rows > 0 => (cols, rows),
        _ => (80, 24),
    }
}

// The parse/probe-seam tests exercise the unix-only OSC 11 machinery; on
// Windows the module would be empty and its imports unused.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The OSC 11 reply parse: xterm's 16-bit and Ghostty's wide
    /// spellings, the BEL terminator, and graceful None on garbage and
    /// on a partial stream (the probe keeps polling until the deadline
    /// when the reply splits across reads).
    #[cfg(unix)] // the locator backs the unix-only probe
    #[test]
    fn osc_color_report_parses_and_yields_gracefully() {
        // xterm: rgb:ffff/ffff/ffff -> white.
        assert_eq!(
            find_osc_color_reply(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
            Some(((255, 255, 255), 0..25))
        );
        // Ghostty's 16-bit-per-component reply for #1e1e1e.
        assert_eq!(
            find_osc_color_reply(b"\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\"),
            Some(((0x1e, 0x1e, 0x1e), 0..25))
        );
        // BEL-terminated short form.
        assert_eq!(
            find_osc_color_reply(b"\x1b]11;rgb:1e/1e/1e\x07"),
            Some(((0x1e, 0x1e, 0x1e), 0..18))
        );
        // A partial reply (split read) parses to None - the probe's loop
        // keeps the bytes and polls again.
        assert_eq!(find_osc_color_reply(b"\x1b]11;rgb:1e"), None);
        // Non-reply bytes: graceful None, never a color.
        assert_eq!(find_osc_color_reply(b"hello"), None);
    }

    /// Card: the probe's success path must not eat keystrokes that share
    /// a read chunk with a reply. `split_around_reply` is the pure seam
    /// the probe loop uses — same extraction the probe's strip loop
    /// performs.
    #[test]
    fn same_chunk_keystrokes_are_re_primed_around_the_reply() {
        // [keystrokes][OSC 11 reply, ST-terminated][more keystrokes]:
        // the bg is configured AND both keystroke runs come back in
        // stream order for the Stdin primer.
        let acc = b"ls\x1b]11;rgb:1e/1e/1e\x1b\\ -la\r";
        let (ProbeReply::Background(color), leftover) =
            split_around_reply(acc).expect("reply in the chunk")
        else {
            panic!("expected the color reply");
        };
        assert_eq!(color, (0x1e, 0x1e, 0x1e));
        // Stream order: pre-reply keystrokes, then the trailing ones.
        assert_eq!(leftover, b"ls -la\r");
        // BEL-terminated reply: terminator stays inside the span.
        let (ProbeReply::Background(color), leftover) =
            split_around_reply(b"\x07\x1b]11;rgb:ff/ff/ff\x07j").expect("bel reply")
        else {
            panic!("expected the color reply");
        };
        assert_eq!(color, (255, 255, 255));
        assert_eq!(leftover, b"\x07j");
        // A trailing ESC that opens the NEXT sequence is not consumed:
        // the span ends at the reply's terminator ESC.
        let (_, leftover) =
            split_around_reply(b"\x1b]11;rgb:00/00/00\x1b\\\x1b[A").expect("st reply");
        assert_eq!(leftover, b"\x1b[A");
    }

    /// The XTWINOPS cell reply parse: xterm's `CSI 6 ; height ; width t`
    /// shape, graceful None on partial streams and on the family's other
    /// reports (window pixels `CSI 4 ; h ; w t`, character grid
    /// `CSI 8 ; h ; w t`), and the positive-two-parameter guard.
    #[test]
    fn xtwinops_cell_report_parses_and_yields_gracefully() {
        // xterm's reply shape: height first, then width.
        assert_eq!(
            find_xtwinops_cell_reply(b"\x1b[6;20;10t"),
            Some(((10, 20), 0..10))
        );
        // A partial reply (split read) parses to None - the probe's loop
        // keeps the bytes and polls again.
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[6;20"), None);
        // The family's other reports never match: window pixels (the CSI
        // 14 t answer) and the character grid (the CSI 18 t answer).
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[4;600;400t"), None);
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[8;24;80t"), None);
        // A "\x1b[6;" whose body is a DIFFERENT sequence's bytes is not a
        // cell answer (the body must parse as two integers).
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[6;\x1b[8;24;80t"), None);
        // Zero and extra parameters are rejected.
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[6;0;0t"), None);
        assert_eq!(find_xtwinops_cell_reply(b"\x1b[6;20;10;5t"), None);
    }

    /// The probe's strip loop resolves BOTH replies when they share a
    /// read chunk, earliest-starting reply first, and hands every
    /// non-reply byte back as the primer.
    #[test]
    fn both_replies_in_one_chunk_strip_earliest_first() {
        // Color first, cell reply second, one stray keystroke behind.
        let mut acc: Vec<u8> = b"q\x1b]11;rgb:ab/cd/ef\x07\x1b[6;20;10t".to_vec();
        let mut background = None;
        let mut cell_pixels = None;
        while let Some((reply, leftover)) = split_around_reply(&acc) {
            match reply {
                ProbeReply::Background(c) => background = Some(c),
                ProbeReply::CellPixels(p) => cell_pixels = Some(p),
                ProbeReply::Kitty(_)
                | ProbeReply::CellBorders(_)
                | ProbeReply::DeviceAttributes => {}
            }
            acc = leftover;
        }
        assert_eq!(background, Some((0xab, 0xcd, 0xef)));
        assert_eq!(cell_pixels, Some((10, 20)));
        // The stray keystroke is all that remains, for the primer.
        assert_eq!(acc, b"q");

        // Cell reply first: the strip order follows the byte stream, not
        // the probe's query order.
        let mut acc: Vec<u8> = b"\x1b[6;20;10t\x1b]11;rgb:ff/ff/ff\x07".to_vec();
        let mut background = None;
        let mut cell_pixels = None;
        while let Some((reply, leftover)) = split_around_reply(&acc) {
            match reply {
                ProbeReply::Background(c) => background = Some(c),
                ProbeReply::CellPixels(p) => cell_pixels = Some(p),
                ProbeReply::Kitty(_)
                | ProbeReply::CellBorders(_)
                | ProbeReply::DeviceAttributes => {}
            }
            acc = leftover;
        }
        assert_eq!(cell_pixels, Some((10, 20)));
        assert_eq!(background, Some((255, 255, 255)));
        assert!(acc.is_empty());
    }

    /// The reply split across reads still resolves: the probe's
    /// accumulate-then-check loop keeps polling until the locator sees a
    /// complete reply, exactly as before.
    #[test]
    fn reply_split_across_reads_still_resolves() {
        let mut acc: Vec<u8> = Vec::new();
        // Read 1: keystroke + partial reply — the probe keeps polling.
        acc.extend_from_slice(b"k\x1b]11;rgb:ab");
        assert!(split_around_reply(&acc).is_none());
        // Read 2 completes the reply.
        acc.extend_from_slice(b"/cd/ef\x07");
        let (ProbeReply::Background(color), leftover) =
            split_around_reply(&acc).expect("complete after split")
        else {
            panic!("expected the color reply");
        };
        assert_eq!(color, (0xab, 0xcd, 0xef));
        assert_eq!(leftover, b"k");

        // Same contract for the cell reply.
        let mut acc: Vec<u8> = b"\x1b[6;2".to_vec();
        assert!(split_around_reply(&acc).is_none());
        acc.extend_from_slice(b"0;10t");
        let (ProbeReply::CellPixels(size), leftover) =
            split_around_reply(&acc).expect("complete cell reply after split")
        else {
            panic!("expected the cell reply");
        };
        assert_eq!(size, (10, 20));
        assert!(leftover.is_empty());
    }

    /// tmux takes any APC string as a pane title, and screen does much the
    /// same: neither gets the kitty query.
    #[test]
    fn a_tmux_or_screen_host_is_not_asked_about_kitty_graphics() {
        let asks = |tmux, sty, term| render_probe_queries(true, tmux, sty, term).kitty;
        assert!(!asks(Some("/tmp/tmux-1/default,1,0"), None, None));
        assert!(!asks(None, Some("1234.pts-0.host"), None));
        assert!(!asks(None, None, Some("tmux-256color")));
        assert!(!asks(None, None, Some("screen")));
        assert!(asks(None, None, Some("xterm-256color")));
        assert!(asks(Some(""), None, None));
        assert!(!render_probe_queries(false, None, None, None).kitty);
    }

    /// The kitty support query's two answer shapes: a kitty host replies
    /// to the query before DA1; a host without the protocol answers only
    /// DA1. Both strip in stream order with keystrokes kept for the
    /// primer, and a reply for another image id is not the query's.
    #[test]
    fn kitty_query_reply_and_da1_sentinel_strip_in_order() {
        let mut acc: Vec<u8> = b"x\x1b_Gi=31;OK\x1b\\\x1b[?62;4;22cy".to_vec();
        let mut seen = Vec::new();
        while let Some((reply, leftover)) = split_around_reply(&acc) {
            seen.push(match reply {
                ProbeReply::Kitty(ok) => format!("kitty {ok}"),
                ProbeReply::DeviceAttributes => "da1".to_string(),
                _ => "other".to_string(),
            });
            acc = leftover;
        }
        assert_eq!(seen, ["kitty true", "da1"]);
        assert_eq!(acc, b"xy");

        let (reply, leftover) = split_around_reply(b"\x1b[?1;2c").expect("da1 alone");
        assert!(matches!(reply, ProbeReply::DeviceAttributes));
        assert!(leftover.is_empty());

        let (reply, _) = split_around_reply(b"\x1b_Gi=31;ENOENT:bad\x1b\\").expect("error reply");
        assert!(matches!(reply, ProbeReply::Kitty(false)));
        assert!(split_around_reply(b"\x1b_Gi=9;OK\x1b\\").is_none());
        assert!(split_around_reply(b"\x1b_Gi=31;OK").is_none(), "incomplete");
    }

    /// The cell border capability query's two answer shapes: a host that
    /// speaks the protocol answers `cell-border;ok;VERSION;FEATURES`
    /// before DA1 and the reply yields the feature list (unknown names
    /// dropped); a DA1 with no border reply before it means no support.
    /// Both strip in stream order with keystrokes kept for the primer, a
    /// reply for another DCS namespace is not the query's, and a split
    /// reply stays pending.
    #[test]
    fn cell_border_reply_before_da1_yields_support_and_da1_alone_yields_none() {
        use par_term_emu_core::cell_borders::CellBorderFeatures;
        let mut acc: Vec<u8> =
            b"x\x1bP1+bcell-border;ok;1;pen,rect,half,center,palette,style\x1b\\\x1b[?62;4;22cy"
                .to_vec();
        let mut seen = Vec::new();
        while let Some((reply, leftover)) = split_around_reply(&acc) {
            seen.push(match reply {
                ProbeReply::CellBorders(list) => format!("borders {list}"),
                ProbeReply::DeviceAttributes => "da1".to_string(),
                _ => "other".to_string(),
            });
            acc = leftover;
        }
        assert_eq!(
            seen,
            [
                "borders pen,rect,half,center,palette,style".to_string(),
                "da1".to_string()
            ]
        );
        assert_eq!(acc, b"xy");

        let (reply, leftover) = split_around_reply(b"\x1b[?1;2c").expect("da1 alone");
        assert!(matches!(reply, ProbeReply::DeviceAttributes));
        assert!(leftover.is_empty());

        let (reply, _) = split_around_reply(b"\x1bP1+bcell-border;ok;1;pen,rect,fork\x1b\\")
            .expect("reply with an unknown feature");
        let ProbeReply::CellBorders(list) = reply else {
            panic!("expected the border reply");
        };
        assert_eq!(list, CellBorderFeatures::PEN | CellBorderFeatures::RECT);

        assert!(split_around_reply(b"\x1bP1+bother;ok\x1b\\").is_none());
        assert!(
            split_around_reply(b"\x1bP1+bcell-border;ok;1;pen").is_none(),
            "incomplete"
        );
        assert!(split_around_reply(b"\x1bP1+bcell-border;q\x1b\\").is_none());
    }

    /// The batch's composition: the kitty query and the border query share
    /// the one DA1 sentinel, which comes last; neither requested sends
    /// neither.
    #[test]
    fn probe_batch_orders_the_queries_before_the_single_da1_sentinel() {
        assert_eq!(
            probe_query(ProbeQueries {
                frame: true,
                ..ProbeQueries::default()
            }),
            b"\x1b]11;?\x1b\\\x1b[16t\x1b[c"
        );
        assert_eq!(
            probe_query(ProbeQueries {
                frame: true,
                kitty: true,
                ..ProbeQueries::default()
            }),
            b"\x1b]11;?\x1b\\\x1b[16t\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c"
        );
        assert_eq!(
            probe_query(ProbeQueries {
                frame: true,
                cell_borders: true,
                ..ProbeQueries::default()
            }),
            b"\x1b]11;?\x1b\\\x1b[16t\x1bP1+bcell-border;q\x1b\\\x1b[c"
        );
        assert_eq!(
            probe_query(ProbeQueries {
                frame: false,
                kitty: true,
                cell_borders: true
            }),
            b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1bP1+bcell-border;q\x1b\\\x1b[c"
        );
    }

    /// No reply in the window: the probe's fallback shapes — the locator
    /// stays None so the loop rides to the deadline (or the 256-byte
    /// runaway cap, sized for two replies plus keystrokes) and hands
    /// every consumed byte back as the primer.
    #[test]
    fn reply_absent_keeps_polling_and_hands_back_every_byte() {
        // Keystroke-only traffic never resolves — graceful fallback.
        assert!(split_around_reply(b"normal typing \x1b[A\x1b[B").is_none());
        // A keystroke stream longer than the runaway cap likewise: the
        // probe gives up with the probe's fields unset and the caller
        // primes it all.
        let long = vec![b'x'; 257];
        assert!(split_around_reply(&long).is_none());
    }
}
