//! `par-mux attach` — the attach client (feature `attach`).
//!
//! Phase A: one pane fullscreen; the HOST terminal is the VT emulator. The
//! client is a byte pump + key pump + minimal status line: pane replay and
//! `%output` bytes flow to stdout verbatim, stdin bytes flow to the pane as
//! chunked `send-keys -H`, and a bottom status row is reserved with DECSTBM.
//!
//! Phase B adds the layout parser and pane renderer (the crate-private
//! `layout` and `render` modules) and the [`AttachMode`] seam: [`run`] stays passthrough (the
//! Phase A contract), and [`run_with_mode`] selects the renderer, which
//! mirrors every visible pane in its own core emulator and paints the
//! window through ratatui.

// The intended public surface is `run`, `run_with_mode`, `AttachOptions`,
// `AttachMode`, and `AttachError` (ARC-134; see
// crates/par-term-emu-core/DESIGN.md). The implementation modules stay
// crate-private; `test_support` re-exports the few items the
// integration suite drives directly.
pub(crate) mod conn;
pub(crate) mod input;
pub(crate) mod layout;
pub(crate) mod render;
pub(crate) mod status;
pub(crate) mod tabs;

/// `s` as chrome may paint it: control characters and the spoofing
/// format characters removed. Borrowed when already clean.
pub(crate) fn chrome_safe(s: &str) -> std::borrow::Cow<'_, str> {
    let unsafe_char = |c: char| c.is_control() || crate::mux::is_spoofing_format_char(c);
    if s.chars().any(unsafe_char) {
        std::borrow::Cow::Owned(s.chars().filter(|c| !unsafe_char(*c)).collect())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Internals the `tests/mux_attach.rs` integration suite drives directly
/// (a render client over a live daemon). Not part of the supported API.
#[doc(hidden)]
pub mod test_support {
    pub use super::conn::AttachConn;
    pub use super::layout::parse_layout_triple;
    pub use super::render::{Glyphs, PaneRenderer};
}

// Fuzz-only re-export (ENH-046): `input` is pub(crate), the fuzz crate is an
// external path dependency, and cargo-fuzz is the only builder that sets the cfg.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzz_support {
    pub use super::input::{InputParser, Token};
}

// Non-render scaffolding (ARC-003): panel composition (help, prompts,
// picker, sidebar) and target/list-line parsing. The passthrough
// `Session` type, its constructor and its two dispatchers (`route_bytes`,
// `handle_event`), and the raw terminal I/O (`Stdin`, `TerminalGuard`,
// whose private methods `render` calls) stay here; the rest of the
// `Session` impl is split by concern into `pump`, `actions`, `navigate`,
// and `status_row`.
mod actions;
mod keys;
mod lifecycle;
mod navigate;
mod panels;
mod picker;
mod prefs;
mod pump;
pub(crate) mod reporting;
mod settings_write;
mod sound;
mod status_row;
mod targets;
pub(crate) mod text_input;
use panels::*;
use targets::*;

use crate::mux::config::ChordKey;
use crate::mux::host_stream::Step;
use crate::mux::layout::LayoutPreset;
use crate::mux::resolve_socket_path;
use par_term_emu_core::tmux_control::TmuxNotification;
use std::io::Write as _;
use std::process::ExitCode;
use std::time::Duration;

/// Which rendering pipeline the attach client drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttachMode {
    /// The Phase B renderer: per-pane core emulators fed by replay +
    /// `%output`, painted into layout rects through ratatui, dividers
    /// drawn between them. The host terminal only ever sees this client's
    /// own draws. THE DEFAULT — the owner's ruling (2026-10-04);
    /// passthrough is the opt-out byte pump.
    #[default]
    Render,
    /// The Phase A contract: pane bytes flow to the host terminal
    /// verbatim, which is the VT emulator.
    Passthrough,
}

/// Attach entry point. Returns the process exit code.
///
/// Standing client-mode contract: a failed connect is reported as
/// `"no daemon running on <path>"` and exits 1 — attach never starts a
/// daemon, matching `--cmd`/`--stop` (docs/MUX.md Client Mode).
pub fn run(options: &AttachOptions) -> ExitCode {
    run_with_mode(options, AttachMode::default())
}

/// Attach entry point with an explicit mode — the seam later Phase B
/// cards (and any embedder) select through. [`run`] is this with
/// [`AttachMode::Passthrough`].
pub fn run_with_mode(options: &AttachOptions, mode: AttachMode) -> ExitCode {
    // One resolution for both modes, before either touches the terminal:
    // a malformed chord fails here with the same message in each mode.
    let client = match resolve_client(options) {
        Ok(client) => client,
        Err(err) => return report_attach_error(err),
    };
    lifecycle::supervise(|| match mode {
        AttachMode::Passthrough => run_passthrough(options, &client),
        AttachMode::Render => render::run_render_session(options, &client),
    })
}

/// The attach client's resolved configuration: the parsed config file
/// (render mode reads its raw `[client]` keys where "absent" differs from
/// "default", e.g. `pane-borders`, and the border colors) and the chords
/// both modes run with — CLI over file over built-in defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedClient {
    /// The canonical config file as loaded (defaults when absent or
    /// unparseable — the lenient startup rule).
    pub file: crate::mux::config::ConfigFile,
    /// The resolved chords and display options.
    pub chords: crate::mux::config::Chords,
}

/// Resolve the attach client's configuration once for both modes: the
/// canonical config file's `[client]` chords over the built-in defaults,
/// then `--prefix` and the CLI-layer reload chord (`options.reload`) over
/// those. A malformed chord is an [`AttachError::Handshake`] carrying the
/// passthrough spelling (`invalid --prefix …`); a broken FILE stays the
/// lenient startup rule (warn-and-defaults — the strict error is the
/// reload's, per docs/MUX.md).
pub(crate) fn resolve_client(options: &AttachOptions) -> Result<ResolvedClient, AttachError> {
    resolve_client_with(options, crate::mux::config::load_canonical())
}

/// [`resolve_client`] over an already-loaded file (the pure seam the
/// unit tests drive).
pub(crate) fn resolve_client_with(
    options: &AttachOptions,
    file: crate::mux::config::ConfigFile,
) -> Result<ResolvedClient, AttachError> {
    let handshake = |message: String| AttachError::Handshake(std::io::Error::other(message));
    let mut chords = crate::mux::config::reload_client_chords(
        &file,
        &crate::mux::config::Chords::with_defaults(),
    )
    .map_err(handshake)?;
    if let Some(spec) = options.prefix.as_deref() {
        chords.prefix = parse_prefix(spec).ok_or_else(|| {
            handshake(format!(
                "invalid --prefix {spec:?} (expected the tmux spelling, e.g. C-b)"
            ))
        })?;
    }
    if let Some(chord) = options.reload.as_deref() {
        chords.reload = crate::mux::config::reload_chord_key(chord).map_err(handshake)?;
    }
    Ok(ResolvedClient { file, chords })
}

/// Print an attach failure the way every attach entry reports it and
/// map it to the exit code.
fn report_attach_error(err: AttachError) -> ExitCode {
    // The terminal was given back for a stop: it gets nothing more.
    if lifecycle::suspended() {
        return ExitCode::FAILURE;
    }
    match err {
        AttachError::NoDaemon(path) => {
            eprintln!(
                "par-mux: no daemon running on {} — start one with `par-mux --socket {}`",
                path.display(),
                path.display()
            );
            ExitCode::FAILURE
        }
        AttachError::Handshake(err) => {
            eprintln!("par-mux: attach failed: {err}");
            ExitCode::FAILURE
        }
        AttachError::ConnectionLost(path) => {
            eprintln!(
                "par-mux: lost connection to the daemon on {}",
                path.display()
            );
            ExitCode::FAILURE
        }
    }
}

/// The Phase A passthrough entry.
fn run_passthrough(options: &AttachOptions, client: &ResolvedClient) -> ExitCode {
    match run_inner(options, &client.chords) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => report_attach_error(err),
    }
}

/// Everything `par-mux attach [-t TARGET] [--prefix KEY] [NAME | --socket PATH]`
/// parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachOptions {
    /// Target daemon: an explicit `--socket` path wins over a positional
    /// `NAME`, which falls back to `$PAR_MUX_SOCKET`/the default socket.
    pub socket: Option<std::path::PathBuf>,
    /// Positional daemon name (the default-path shorthand).
    pub name: Option<String>,
    /// `-t TARGET`: the initial pane/window/session target, tmux-style —
    /// resolved against the daemon's tree (id or name). `None` follows
    /// the target-less rule ([`initial_attach_session`]): a session-less
    /// daemon gets the default tree created and that session attaches,
    /// the only existing session attaches, several are a refusal listing
    /// them with the `-t` hint.
    pub target: Option<String>,
    /// `--prefix KEY`: the detach key chord, e.g. `C-b` (tmux spelling),
    /// parsed by the crate-private `parse_prefix`.
    pub prefix: Option<String>,
    /// The config-file reload chord (`[client] reload`, e.g. `C-b C-r`):
    /// the key pressed after the prefix that re-reads the config file and
    /// rebinds the chords live. Set by the CLI layer from the config
    /// resolution; `None` keeps the built-in default (`C-b C-r`).
    pub reload: Option<String>,
    /// Render pipeline selection (`--mode`): `None` (no flag) resolves
    /// from the config file's `[client] mode`, defaulting to
    /// [`AttachMode::Render`]; an explicit flag wins over the file.
    /// [`AttachMode::Passthrough`] is the Phase A byte-pump contract;
    /// [`AttachMode::Render`] is the pane renderer + input router.
    pub mode: Option<AttachMode>,
}

impl AttachOptions {
    /// Resolve the daemon socket path (same precedence as the daemon and
    /// `--cmd`: explicit `--socket`, then `NAME`, then `$PAR_MUX_SOCKET`,
    /// then the unnamed default).
    pub fn socket_path(&self) -> std::path::PathBuf {
        resolve_socket_path(
            self.socket.as_deref(),
            self.name.as_deref(),
            std::env::var_os("PAR_MUX_SOCKET").as_deref(),
        )
    }
}

/// Error paths the attach entry point maps to exit codes.
#[derive(Debug)]
pub enum AttachError {
    /// No live daemon owns the socket. Attach never auto-spawns one.
    NoDaemon(std::path::PathBuf),
    /// The socket is served but the handshake failed mid-way (or a
    /// client-side argument, e.g. `--prefix`, did not parse).
    Handshake(std::io::Error),
    /// The daemon closed or died under an attached client and the one
    /// reconnect failed.
    ConnectionLost(std::path::PathBuf),
}

/// How many bytes one chunked `send-keys -H` carries. The wire is
/// line-based, so a stdin burst is split into about-this-many-byte
/// commands; hex doubles the bytes on the wire, and 512 keeps each command
/// line comfortably inside a reader's line buffer.
const CHUNK: usize = 512;

/// Poll interval of the pump loop: how long the daemon-push wait runs
/// before the loop checks stdin again. Short enough that typing feels
/// instant; long enough that an idle session costs ~0 wakeups per second
/// of note.
const POLL: Duration = Duration::from_millis(16);

/// Cadence the render session re-asserts the host cursor placement at
/// while quiet: every guarded writer keeps the client's belief equal to
/// the host's state, but an intermittent loss outside those writers (the
/// joe invisible-cursor report) would otherwise never self-heal — the
/// heartbeat re-emits the same CUP + DECSCUSR + DECTCEM-show at least
/// once per interval. Idempotent on a healthy host (~16 bytes/s).
pub(crate) const CURSOR_HEARTBEAT: Duration = Duration::from_secs(1);

/// The attach session: connect, handshake, resolve the target pane, run
/// the byte/key pump, and restore the terminal on every exit path.
fn run_inner(
    options: &AttachOptions,
    chords: &crate::mux::config::Chords,
) -> Result<(), AttachError> {
    let path = options.socket_path();
    // The session picker runs before the attach connection and the
    // terminal guard exist.
    let target = picker::picked_target_on_host(
        &path,
        options.target.as_deref(),
        chords.session_picker,
        chords.prefer_default_workspace,
    )
    .map_err(|err| match err {
        Some(err) => AttachError::Handshake(std::io::Error::other(err)),
        None => AttachError::NoDaemon(path.clone()),
    })?;
    let conn = conn::AttachConn::connect(&path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::TimedOut {
            AttachError::Handshake(err)
        } else {
            AttachError::NoDaemon(path.clone())
        }
    })?;

    // Client-contract warnings: stamp mismatch (warn-only). Written BEFORE
    // raw mode so they render as ordinary terminal lines.
    if let Some(warning) = &conn.warnings().stamp_mismatch {
        eprintln!("{warning}");
    }

    for warning in crate::mux::config::chord_warnings(chords) {
        eprintln!("par-mux: {warning}");
    }

    // Terminal setup/teardown guard: raw mode while attached, restored on
    // every exit path — including error/panic unwind. The chords were
    // resolved (and any malformed one reported) before this point.
    let guard = TerminalGuard::enter();
    // Told to end before the terminal was ours: reading it from the
    // background would only stop the client again.
    if lifecycle::pending_signal().is_some() {
        return Ok(());
    }
    // Or it never will be; nothing is reported to a terminal that is not ours.
    if lifecycle::suspended() {
        return Err(AttachError::Handshake(std::io::ErrorKind::Other.into()));
    }
    // Pane bytes reach the host, titles included.
    if guard.entered() {
        write_host(TITLE_SAVE);
        TITLE_SAVED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    // The pane's queries never reach the host, so the daemon answers them
    // with what the host says here.
    let probe = if guard.entered() {
        conn::probe_host_terminal(conn::ProbeQueries {
            frame: true,
            cell_borders: chords.cell_borders != "off",
            ..Default::default()
        })
    } else {
        conn::HostProbe::default()
    };
    let mut conn = conn;
    // Ahead of the session, whose first size report is the pane's own.
    conn.report_host(probe.background, probe.cell_pixels);
    let session = match Session::new(
        conn,
        &path,
        target.as_deref(),
        chords.prefix,
        chords.reload,
        chords.management,
        chords.resize_step,
    ) {
        Ok(session) => session,
        Err(err) => {
            // The guard drop restores the terminal before the message
            // renders.
            drop(guard);
            return Err(AttachError::Handshake(std::io::Error::other(err)));
        }
    };
    let mut session = session;
    let outcome = session.pump(probe);
    drop(guard);
    outcome_result(outcome, &path)
}

/// The exit a pump outcome maps to: a lost connection is an error (a
/// crash must not look like a detach), a daemon `%exit` says so.
fn outcome_result(outcome: PumpOutcome, path: &std::path::Path) -> Result<(), AttachError> {
    match outcome {
        PumpOutcome::Detached => Ok(()),
        PumpOutcome::SessionEnded => {
            eprintln!("par-mux: [exited]");
            Ok(())
        }
        PumpOutcome::ConnectionClosed => Err(AttachError::ConnectionLost(path.to_path_buf())),
        PumpOutcome::DaemonBusy => Err(AttachError::Handshake(crate::mux::client::not_taken(
            path,
            crate::mux::client::REPLY_TIMEOUT,
        ))),
        PumpOutcome::DaemonExited => {
            eprintln!("par-mux: daemon exited");
            Ok(())
        }
    }
}

/// How long a query's replies are waited for before a split one is read as
/// typing.
pub(crate) const REPLY_WAIT: Duration = Duration::from_secs(2);

/// How the pump ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PumpOutcome {
    /// The user pressed prefix d or stdin closed.
    Detached,
    /// No sessions remain on the daemon.
    SessionEnded,
    /// The daemon (or the socket) went away; the one reconnect failed.
    ConnectionClosed,
    /// The connection was lost and the daemon, still there, did not take a
    /// new one.
    DaemonBusy,
    /// The daemon said `%exit` (graceful shutdown).
    DaemonExited,
}

/// tmux's default prefix, C-b: the tests' spelling of it (the canonical
/// default lives in `Chords::with_defaults`).
#[cfg(test)]
pub(crate) const C_B: u8 = 0x02;

/// The status line's transient cue. A new one starts its own count.
struct Flash {
    text: String,
    polls: u32,
}

impl Flash {
    /// Its lifetime in pump polls (~1 s at POLL = 16 ms).
    const POLLS: u32 = 60;

    fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            polls: 0,
        }
    }
}

/// The live attach session: owns the connection, the target pane, and the
/// status-line state, and runs the byte/key pump.
struct Session {
    conn: conn::AttachConn,
    /// The socket path, kept for the reconnect-on-eviction path.
    socket_path: std::path::PathBuf,
    /// The pane whose bytes we pump, `%N`.
    pane: String,
    /// The pane's local shadow emulator, fed the same byte stream
    /// passthrough forwards to the host terminal (the `refresh-client`
    /// replay in [`Session::resync`], and every `%output` chunk). Its
    /// tracked cursor is the pane's truth: after every status draw the
    /// cursor is placed ABSOLUTELY at the tracked cell, which kills the
    /// ESC7/ESC8 race where a pane scroll landing between save and
    /// restore makes the restored position one line off and every later
    /// output paints over the wrong row.
    emulator: render::PaneEmulator,
    /// The owning window, `@N` (pane-info's second field).
    window: String,
    /// The owning session's id, `$N` (resolved from the window scan).
    session_id: Option<String>,
    /// The owning session's name (status line).
    session_name: String,
    /// Every workspace as `(id, name)`, id order, plus the daemon's
    /// active one (status line's workspaces segment).
    workspaces: Vec<(String, String)>,
    active_workspace: Option<String>,
    /// The DISPLAYED session's own workspace (the owner session row's
    /// `ws`), the pass-through status line's bracket target: on an
    /// `attach -t` to a non-active-workspace session the bracket used to
    /// name the daemon's active workspace, not the session shown (the
    /// TUI audit's F1, render mode's mirror).
    session_workspace: Option<String>,
    /// The pane's effective title (status line).
    pane_title: String,
    /// Agents rostered on the target pane (status line).
    agents: usize,
    /// Held-dead cue: `Some(code)`/`Some(None)` once the pane is held
    /// (`(exited N)` on the status line), `None` while running.
    exited: Option<Option<i32>>,
    /// The host grid the status row was last drawn at. A resize (or a
    /// ConPTY geometry settling late) changes it, and the status row must
    /// follow.
    drawn_size: Option<(u16, u16)>,
    /// The shown pane's size as the daemon last gave it for a redraw:
    /// smaller than the host's while another viewer holds the window small.
    pane_size: Option<(u16, u16)>,
    /// The shown pane's window was laid out again since its size was read.
    layout_changed: bool,
    /// A startup repaint flood (the daemon's re-fit repaint after the
    /// handshake's size report lands, amplified by ConPTY) can wipe the
    /// one-shot startup status draw. Redraw once after the first `%output`
    /// burst since session start — output flowing again is what proved
    /// the flood passed.
    settling: bool,
    /// The replay fence (card 01a20644): the damage generation the last
    /// [`Session::resync`] replay covered (`gen=<N>` on the reply's
    /// closing flag). `%output` chunks stamped at or before it are
    /// dropped; cleared by an unfenced replay, `%pane-exited` and
    /// `%pane-respawned`.
    output_fence: Option<u64>,
    /// Panes whose history is already in the host's scrollback.
    history_shown: std::collections::HashSet<String>,
    /// The `%pane-exited` of the shown pane already reset the host.
    dead_reset: bool,
    border_queries: crate::mux::host_stream::HostFilter,
    /// The detach prefix byte.
    prefix: u8,
    /// The prefix byte arrived; the next stdin byte is the command key.
    prefix_pending: bool,
    /// A non-ASCII chord key (IME / CJK input) is mid-character: its
    /// remaining bytes are swallowed, never forwarded as a torn tail.
    prefix_utf8: Option<text_input::Utf8Assembler>,
    /// The reload chord: the key byte matched after the prefix, and the
    /// chord spelling for the status cue. Both are live-rebindable.
    reload_key: u8,
    /// The window/pane management chords (split % / split " / kill x /
    /// new-window c): the key bytes matched after the prefix, before the
    /// fixed command table. Live-rebindable by the reload.
    management: crate::mux::config::Management,
    /// Cells per resize step (config `resize-step`).
    resize_step: u32,
    /// Sticky resize mode: arrows adjust the focused pane's edges; any
    /// other key leaves the mode.
    resize_mode: bool,
    /// A transient confirmation cue drawn once on the status row and
    /// cleared on the next redraw cycle (`config reloaded`, or the
    /// reload's failure text).
    flash: Option<Flash>,
    /// Bracketed-paste tracking over the raw stdin stream: pasted bytes
    /// skip the prefix scan.
    paste: PasteTracker,
    /// A partial key sequence and the keys whose release is still due.
    keys: keys::KeyState,
    /// What the panes shown so far asked the host to report.
    reporting: reporting::Reporting,
}

/// The bracketed-paste opener a host in DECSET 2004 mode sends.
const PASTE_START: &[u8] = b"\x1b[200~";
/// The bracketed-paste terminator.
const PASTE_END: &[u8] = b"\x1b[201~";

/// Passthrough's paste state. Passthrough forwards raw stdin (markers
/// included, so the pane sees its own framing); it only needs to know
/// whether a byte is inside a paste body. `carry` holds the last five
/// bytes so a marker split across stdin bursts is still recognized.
#[derive(Debug, Default)]
struct PasteTracker {
    in_paste: bool,
    carry: Vec<u8>,
}

impl PasteTracker {
    /// Account one forwarded byte, updating `in_paste` when it completes a
    /// marker.
    fn observe(&mut self, byte: u8) {
        self.carry.push(byte);
        if self.carry.ends_with(PASTE_START) {
            self.in_paste = true;
        } else if self.carry.ends_with(PASTE_END) {
            self.in_paste = false;
        }
        let keep = PASTE_START.len() - 1;
        if self.carry.len() > keep {
            self.carry.drain(..self.carry.len() - keep);
        }
    }
}

/// The passthrough pump's status-row freshness flag, typed (QA-003
/// remainder): set means the row's facts — pane title, exit state,
/// geometry, roster names — may be stale, so the next pass must redraw
/// the reserved bottom row before it is trusted again. Cleared only
/// immediately after that draw; the bare `&mut bool` this replaces let a
/// stray write happen without the redraw that justifies it.
struct StatusDirty(bool);

impl StatusDirty {
    /// The loop opens flagged: pass one paints the row once.
    fn dirty() -> Self {
        Self(true)
    }

    /// The status facts may have changed: a push that moves the title,
    /// exit state, geometry, or roster names, or the prefix cue flipping.
    fn mark(&mut self) {
        self.0 = true;
    }

    /// Whether this pass owes the row a redraw.
    fn needs_redraw(&self) -> bool {
        self.0
    }

    /// Clear right after the draw that refreshed the row's facts.
    fn clear(&mut self) {
        self.0 = false;
    }
}

impl Session {
    /// Resolve the target, resync its screen to stdout, and seed the
    /// status state.
    fn new(
        mut conn: conn::AttachConn,
        socket_path: &std::path::Path,
        target: Option<&str>,
        prefix: u8,
        reload_key: u8,
        management: crate::mux::config::Management,
        resize_step: u32,
    ) -> Result<Self, String> {
        // Registration replay (held panes' %pane-exited, zoomed windows'
        // %layout-change) is state about OTHER panes mostly; the resync
        // below is the target's whole picture in Phase A. Drained here.
        let _replay = conn.drain_pending_events();

        let pane = resolve_target(&mut conn, target)?;
        let (cols, rows) = conn::terminal_grid();
        let (pane_cols, pane_rows) = status_row::pane_grid(cols, rows);
        let mut session = Self {
            conn,
            socket_path: socket_path.to_path_buf(),
            pane,
            emulator: render::PaneEmulator::shadow(pane_cols, pane_rows),
            window: String::new(),
            session_id: None,
            session_name: String::new(),
            workspaces: Vec::new(),
            active_workspace: None,
            session_workspace: None,
            pane_title: String::new(),
            agents: 0,
            exited: None,
            drawn_size: None,
            pane_size: None,
            layout_changed: false,
            settling: true,
            prefix,
            prefix_pending: false,
            prefix_utf8: None,
            reload_key,
            management,
            resize_step,
            resize_mode: false,
            flash: None,
            paste: PasteTracker::default(),
            keys: Default::default(),
            reporting: Default::default(),
            output_fence: None,
            history_shown: Default::default(),
            dead_reset: false,
            border_queries: Default::default(),
        };
        session.resync();
        session.refresh_status();
        session.draw_status();
        Ok(session)
    }

    /// One daemon push. Returns false only on `%exit`.
    fn handle_event(&mut self, event: &TmuxNotification, status_dirty: &mut StatusDirty) -> bool {
        match event {
            TmuxNotification::LayoutChange { window_id, .. } if *window_id == self.window => {
                self.layout_changed = true;
                status_dirty.mark();
            }
            TmuxNotification::Output {
                pane_id,
                data,
                generation,
            } if *pane_id == self.pane => {
                // A replay carries none of these, so covered output counts.
                if self.replay_covers(*generation) {
                    self.reporting.shown.feed(data);
                    return true;
                }
                self.pass_output(data);
                self.reporting.row.saw_output();
                self.draw_owed_status();
                // The startup repaint flood (the daemon's re-fit repaint
                // after the handshake's size report lands, amplified by
                // ConPTY) can wipe the one-shot startup status draw. Output
                // flowing again after the session started means the flood
                // has passed — mark the settle redraw.
                if self.settling {
                    self.settling = false;
                    status_dirty.mark();
                }
            }
            TmuxNotification::Exit { .. } => return false,
            TmuxNotification::PaneExited { pane_id, exit_code } if *pane_id == self.pane => {
                self.exited = Some(*exit_code);
                // Whatever arrives next is a replacement's, with its own
                // generation chain: under the old fence it would be
                // dropped, keyboard requests and all, which no replay
                // carries.
                self.output_fence = None;
                self.end_shown_program();
                status_dirty.mark();
            }
            // Another client closed the window shown here, and no
            // `%pane-exited` says so. A pane that moved elsewhere first
            // still answers, under its new window.
            TmuxNotification::WindowClose { window_id } if *window_id == self.window => {
                if !self.read_pane_info() {
                    self.exited.get_or_insert(None);
                    self.output_fence = None;
                    if !self.dead_reset {
                        self.end_shown_program();
                    }
                }
                status_dirty.mark();
            }
            TmuxNotification::PaneRespawned { pane_id } if *pane_id == self.pane => {
                // A respawn of a running pane (`-k`) has no `%pane-exited`.
                if !std::mem::take(&mut self.dead_reset) {
                    self.reset_dead_process();
                }
                self.emulator.feed(PANE_LOOKS_OFF);
                self.reporting.shown = Default::default();
                self.exited = None;
                self.output_fence = None;
                self.border_queries = Default::default();
                // The replacement may have printed before this line, under
                // the old fence; the replay puts that on the screen.
                self.history_shown.remove(pane_id);
                self.resync();
                status_dirty.mark();
            }
            // Its history starts over, whenever it is next shown.
            TmuxNotification::PaneRespawned { pane_id } => {
                self.history_shown.remove(pane_id);
                self.reporting.restart(pane_id);
            }
            TmuxNotification::PaneExited { pane_id, .. } => self.reporting.restart(pane_id),
            TmuxNotification::Output { pane_id, data, .. } => {
                self.reporting.feed_hidden(pane_id, data);
            }
            TmuxNotification::PaneTitleChanged { pane_id, title } if *pane_id == self.pane => {
                self.pane_title = title.clone();
                status_dirty.mark();
            }
            TmuxNotification::LayoutChange { .. }
            | TmuxNotification::WindowAdd { .. }
            | TmuxNotification::WindowClose { .. }
            | TmuxNotification::WindowRenamed { .. }
            | TmuxNotification::SessionRenamed { .. }
            | TmuxNotification::SessionsChanged
            | TmuxNotification::WorkspacesChanged
            | TmuxNotification::SessionWindowChanged { .. }
            | TmuxNotification::ClientSessionChanged { .. }
            | TmuxNotification::AgentStateChanged { .. }
            | TmuxNotification::AgentReleased { .. }
            | TmuxNotification::ClientAttached { .. }
            | TmuxNotification::ClientLeft { .. } => {
                // Geometry/roster/name changes can move the status facts;
                // re-query before the next redraw.
                status_dirty.mark();
            }
            // Everything else (output for other panes, lifecycle elsewhere)
            // is not this single-pane view's concern in Phase A.
            _ => {}
        }
        true
    }

    /// The shown pane's output: followed here, and written to the host as
    /// the filter leaves it.
    fn pass_output(&mut self, data: &[u8]) {
        let target = self.filter_target();
        let filtered = self.border_queries.feed(data, target);
        let mut out = Vec::new();
        let (mut followed, mut copied) = (0, 0);
        for edit in &filtered.edits {
            self.follow_output(&data[followed..edit.input]);
            out.extend_from_slice(&filtered.bytes[copied..edit.output]);
            (followed, copied) = (edit.input, edit.output);
            match edit.step {
                Step::SoftReset => self.region_after_soft_reset(&mut out),
                Step::TitlePop => out.extend_from_slice(&self.reporting.shown.title_after_pop()),
            }
        }
        self.follow_output(&data[followed..]);
        self.note_host_tabs();
        if filtered.edits.is_empty() {
            write_host(&filtered.bytes);
        } else {
            out.extend_from_slice(&filtered.bytes[copied..]);
            write_host(&out);
        }
    }

    fn follow_output(&mut self, data: &[u8]) {
        self.reporting.shown.feed(data);
        self.emulator.feed(data);
    }

    /// A soft reset gives the whole host to the region and leaves the cursor,
    /// which setting the region again moves: put it where the shadow has it.
    fn region_after_soft_reset(&mut self, out: &mut Vec<u8>) {
        // Inside an update the shadow only buffers, and its cursor is stale.
        let synchronized = self.emulator.terminal().synchronized_updates();
        if synchronized {
            self.emulator.feed(b"\x1b[?2026l");
        }
        let pane = self.emulator.terminal();
        let (rows, cursor) = (pane.size().1, pane.cursor());
        out.extend_from_slice(
            format!("\x1b[1;{rows}r\x1b[{};{}H", cursor.row + 1, cursor.col + 1).as_bytes(),
        );
        if synchronized {
            self.emulator.feed(b"\x1b[?2026h");
        }
    }

    /// What the pane's output is filtered for.
    fn filter_target(&self) -> crate::mux::host_stream::Target {
        crate::mux::host_stream::Target {
            rows: Some(self.emulator.terminal().size().1),
            cell_borders: self
                .conn
                .has_command_feature("set-client-cell-borders", "features"),
        }
    }

    /// Take back what the shown pane's program, now gone, held on the host.
    fn end_shown_program(&mut self) {
        self.reset_dead_process();
        self.emulator.feed(PANE_LOOKS_OFF);
        self.reporting.shown = Default::default();
        self.border_queries = Default::default();
        self.dead_reset = true;
    }

    /// Turn off on the host what the shown pane's finished process turned on.
    fn reset_dead_process(&self) {
        let reset = dead_process_reset(self.emulator.terminal().is_alt_screen_active());
        write_host(&reset);
    }

    /// A non-ASCII chord key (IME / CJK input): the same rule as render
    /// mode's scanner — swallow the whole character, fold a fullwidth
    /// form to its ASCII chord byte, flash a hint otherwise. `None` means
    /// the byte was consumed; `Some` is the (possibly folded) byte the
    /// router continues with.
    fn prefix_chord_byte(&mut self, byte: u8) -> Option<u8> {
        if let Some(mut utf8) = self.prefix_utf8.take() {
            match utf8.push(byte) {
                text_input::Utf8Step::Pending => {
                    self.prefix_utf8 = Some(utf8);
                    None
                }
                text_input::Utf8Step::Char(ch) => match text_input::fold_fullwidth_ascii(ch) {
                    Some(folded) => Some(folded),
                    None => {
                        self.prefix_pending = false;
                        self.flash = Some(Flash::new(format!(
                            "prefix {ch}: chords are ASCII keys (switch the input method to ASCII)"
                        )));
                        self.draw_status();
                        None
                    }
                },
                text_input::Utf8Step::Invalid => {
                    self.prefix_pending = false;
                    (byte < 0x80).then_some(byte)
                }
            }
        } else if self.prefix_pending && byte >= 0x80 {
            let mut utf8 = text_input::Utf8Assembler::default();
            if utf8.push(byte) == text_input::Utf8Step::Pending {
                self.prefix_utf8 = Some(utf8);
            } else {
                self.prefix_pending = false;
            }
            None
        } else {
            Some(byte)
        }
    }

    /// One management chord in passthrough mode. Exhaustive on purpose:
    /// a new [`ManagementKey`] variant fails to compile until this side
    /// decides what it does.
    fn passthrough_management(&mut self, key: ManagementKey) {
        match key {
            ManagementKey::SplitRight => self.split_pane(true),
            ManagementKey::SplitDown => self.split_pane(false),
            ManagementKey::KillPane => self.kill_focused_pane(),
            ManagementKey::BreakPane => self.break_focused_pane(),
            // Join needs the window picker's overlay surface:
            // passthrough consumes the chord and says so.
            ManagementKey::JoinPane => self.render_mode_only("join-pane"),
            // The palette needs the picker's overlay surface too.
            ManagementKey::Palette => self.render_mode_only("palette"),
            // Moving a tab needs the render session's tab strip.
            ManagementKey::MoveWindowLeft | ManagementKey::MoveWindowRight => {
                self.render_mode_only("move tab");
            }
            // Scrolling the strip needs the render session's
            // strip too.
            ManagementKey::TabStripLeft | ManagementKey::TabStripRight => {
                self.render_mode_only("tab strip");
            }
            ManagementKey::NewWindow => self.new_window_in_session(),
            ManagementKey::SwapPrev => self.swap_pane(-1),
            ManagementKey::SwapNext => self.swap_pane(1),
            ManagementKey::WorkspaceNext => self.switch_workspace(1),
            ManagementKey::WorkspacePrev => self.switch_workspace(-1),
            ManagementKey::Respawn => self.respawn_if_dead(),
            // Render-mode-only chords: passthrough has no zoom,
            // no overlay surface for the rename prompt, no
            // divider glyphs to cycle, and no status bar or
            // side panel. Consumed, not forwarded.
            ManagementKey::Zoom
            | ManagementKey::RenameWindow
            | ManagementKey::RenamePane
            | ManagementKey::BorderCycle
            | ManagementKey::BorderColorCycle
            | ManagementKey::PaneColor
            | ManagementKey::Labels
            | ManagementKey::WorkspacePicker
            | ManagementKey::Sidebar
            | ManagementKey::StatusBar
            | ManagementKey::NotifyJump => {}
            key @ (ManagementKey::LayoutEvenHorizontal
            | ManagementKey::LayoutEvenVertical
            | ManagementKey::LayoutMainHorizontal
            | ManagementKey::LayoutMainVertical
            | ManagementKey::LayoutTiled) => {
                self.select_layout(key.layout_preset().expect("layout key"))
            }
        }
    }

    /// One pump poll of the flash's lifetime.
    fn age_flash(&mut self) {
        if let Some(flash) = self.flash.as_mut() {
            flash.polls += 1;
            if flash.polls > Flash::POLLS {
                self.flash = None;
            }
        }
    }

    /// Flash that a chord needs render mode's surfaces.
    fn render_mode_only(&mut self, what: &str) {
        self.flash = Some(Flash::new(format!("{what}: render mode only")));
        self.draw_status();
    }
}

/// Forward bytes to `pane` in ~512-byte `send-keys -H` chunks — the
/// shared spelling of `Session::send_chunked`, for the render session's
/// stdin path.
pub(crate) fn forward_chunked(conn: &mut conn::AttachConn, pane: String, bytes: &[u8]) {
    for chunk in bytes.chunks(CHUNK) {
        if conn
            .send_checked(&format!(
                "send-keys -t {} -H {}",
                pane,
                hex_byte_list(chunk)
            ))
            .is_err()
        {
            return;
        }
    }
}

/// Unacknowledged commands past which key forwarding stops writing: a
/// wedged daemon then costs a bounded backlog instead of unbounded socket
/// buffering.
const MAX_OUTSTANDING_KEYS: usize = 64;

/// [`forward_chunked`] without waiting for replies: each chunk is written
/// with `send_forget`. Stops once the connection owes more than
/// [`MAX_OUTSTANDING_KEYS`] replies and returns the unsent tail for the
/// caller to retry (empty when everything went out or the write failed).
pub(crate) fn forward_keys<'a>(
    conn: &mut conn::AttachConn,
    pane: &str,
    bytes: &'a [u8],
) -> &'a [u8] {
    let mut sent = 0;
    for chunk in bytes.chunks(CHUNK) {
        if conn.outstanding() > MAX_OUTSTANDING_KEYS {
            return &bytes[sent..];
        }
        if conn
            .send_forget(&format!(
                "send-keys -t {} -H {}",
                pane,
                hex_byte_list(chunk)
            ))
            .is_err()
        {
            return &[];
        }
        sent += chunk.len();
    }
    &[]
}

/// The `send-keys -H` wire spelling: one space-separated hex byte pair
/// per byte (`1b 5b 41`), as the daemon's bounded grammar parses — a
/// single concatenated run (`1b5b41`) is rejected as an invalid byte.
fn hex_byte_list(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 3);
    for byte in bytes {
        let _ = write!(out, "{byte:02x} ");
    }
    out.pop(); // the trailing space
    out
}

/// What a non-prefix command byte maps to.
enum PrefixKey {
    /// `d` — detach.
    Detach,
    /// `o` and the arrow chords — cycle panes.
    CyclePane,
    /// `n` / `p` — next / previous window.
    NextWindow,
    PrevWindow,
    /// `)` / `(` — next / previous session.
    NextSession,
    PrevSession,
    /// Consume the byte, do nothing (unbound keys).
    None,
}

/// Which management chord `key` is (the enum `Session::management_command`
/// and the render router match on; the four actions live on `Session` as
/// `split_pane`, `kill_focused_pane`, and `new_window_in_session`, and on
/// `WindowSession` as `management_chord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManagementKey {
    /// Split the focused pane right (`split-window -h`).
    SplitRight,
    /// Split the focused pane down (`split-window`, default direction).
    SplitDown,
    /// Kill the focused pane (`kill-pane`).
    KillPane,
    /// Promote the focused pane into a new tab of its session
    /// (`break-pane`), landing on it.
    BreakPane,
    /// Open the window picker in join mode: the picked window receives
    /// the focused pane (`join-pane`).
    JoinPane,
    /// Open the command palette: every management action (and
    /// settings/keybinds/reload/detach) as one filterable list.
    Palette,
    /// New window in the focused pane's session (`new-window`).
    NewWindow,
    /// Swap the focused pane with the previous pane in layout order
    /// (`swap-pane`).
    SwapPrev,
    /// Swap the focused pane with the next pane in layout order
    /// (`swap-pane`).
    SwapNext,
    /// Move the shown window one tab left in its session's order
    /// (`swap-window` with the previous tab).
    MoveWindowLeft,
    /// Move the shown window one tab right in its session's order
    /// (`swap-window` with the next tab).
    MoveWindowRight,
    /// Scroll the overflowing tab strip's visible run left — toward
    /// the earlier windows — without switching (render mode).
    TabStripLeft,
    /// Scroll the overflowing tab strip's visible run right — toward
    /// the later windows — without switching (render mode).
    TabStripRight,
    /// Select the next workspace in id order (`select-workspace -t +N`)
    /// and land the view on the workspace's session.
    WorkspaceNext,
    /// Select the previous workspace in id order (`select-workspace
    /// -t +N`) and land the view on the workspace's session.
    WorkspacePrev,
    /// Toggle the focused pane between its layout rect and the full
    /// window (tmux's zoom).
    Zoom,
    /// Open the rename prompt for the shown window.
    RenameWindow,
    /// Open the rename prompt for the focused pane's user title.
    RenamePane,
    /// Cycle the divider/border glyph set.
    BorderCycle,
    /// Cycle the border colors through the named presets (render mode).
    BorderColorCycle,
    /// Pick the focused pane's own border color (render mode).
    PaneColor,
    /// Toggle pane titles embedded in the pane borders (render mode).
    Labels,
    /// Open the workspace picker modal (the window picker's
    /// workspace sibling).
    WorkspacePicker,
    /// Toggle the workspace side panel (render mode).
    Sidebar,
    /// Toggle the status bar (render mode).
    StatusBar,
    /// Respawn the focused pane when it is held dead (`respawn-pane`).
    Respawn,
    /// Focus the pane behind the most recent agent notification this
    /// client delivered (render mode).
    NotifyJump,
    /// Apply the even-horizontal layout preset to the window.
    LayoutEvenHorizontal,
    /// Apply the even-vertical layout preset to the window.
    LayoutEvenVertical,
    /// Apply the main-horizontal layout preset to the window.
    LayoutMainHorizontal,
    /// Apply the main-vertical layout preset to the window.
    LayoutMainVertical,
    /// Apply the tiled layout preset to the window.
    LayoutTiled,
}

impl ManagementKey {
    /// The window preset selected by a layout action.
    pub(crate) fn layout_preset(self) -> Option<LayoutPreset> {
        match self {
            Self::LayoutEvenHorizontal => Some(LayoutPreset::EvenHorizontal),
            Self::LayoutEvenVertical => Some(LayoutPreset::EvenVertical),
            Self::LayoutMainHorizontal => Some(LayoutPreset::MainHorizontal),
            Self::LayoutMainVertical => Some(LayoutPreset::MainVertical),
            Self::LayoutTiled => Some(LayoutPreset::Tiled),
            Self::SplitRight
            | Self::SplitDown
            | Self::KillPane
            | Self::BreakPane
            | Self::JoinPane
            | Self::Palette
            | Self::NewWindow
            | Self::SwapPrev
            | Self::SwapNext
            | Self::MoveWindowLeft
            | Self::MoveWindowRight
            | Self::TabStripLeft
            | Self::TabStripRight
            | Self::WorkspaceNext
            | Self::WorkspacePrev
            | Self::Zoom
            | Self::RenameWindow
            | Self::RenamePane
            | Self::BorderCycle
            | Self::BorderColorCycle
            | Self::PaneColor
            | Self::Labels
            | Self::WorkspacePicker
            | Self::Sidebar
            | Self::StatusBar
            | Self::Respawn
            | Self::NotifyJump => None,
        }
    }
}

/// The prefix command table: d detach; o / arrows cycle panes; n/p
/// next/prev window; ( ) prev/next session (the respawn chord is a
/// configurable management chord). An unbound key is consumed silently
/// (tmux drops it too).
fn prefix_command(key: u8) -> PrefixKey {
    match key {
        b'd' => PrefixKey::Detach,
        b'o' => PrefixKey::CyclePane,
        b'n' => PrefixKey::NextWindow,
        b'p' => PrefixKey::PrevWindow,
        b'(' => PrefixKey::PrevSession,
        b')' => PrefixKey::NextSession,
        other if other == b' ' || other.is_ascii_alphabetic() || other.is_ascii_digit() => {
            // A printable key that means nothing in Phase A: consumed.
            PrefixKey::None
        }
        _ => PrefixKey::None,
    }
}

/// One stdin reader-thread → pump message: a chunk of host-tty bytes, or
/// the error that ends the stream (EOF arrives as an empty `Ok`).
type StdinMsg = std::io::Result<Vec<u8>>;

/// Raw stdin byte source. Raw mode (the guard) makes reads byte-wise and
/// non-echoing. A dedicated thread owns the blocking read and feeds a
/// channel, so `read_available` never blocks the pump: on Windows a
/// ConPTY-hosted stdin read parks until a key arrives (there is no poll
/// for console input), and a pump parked in that read would never reach
/// the daemon-push wait where a daemon death surfaces — the client would
/// hang forever after the daemon exited. With the channel, the pump's
/// non-blocking drain and its bounded notification wait are what observe
/// the disconnect. Byte order is preserved (one reader, FIFO channel);
/// Unix behavior is unchanged beyond who performs the same read.
///
/// The channel is crossbeam (card 01a19d78) so the render pump's wait can
/// select over it and the daemon-push channel together: a host click
/// wakes the tick immediately instead of riding out the poll remainder.
pub(crate) struct Stdin {
    rx: crossbeam_channel::Receiver<StdinMsg>,
    /// The chunk the wait's select consumed on the stdin arm, parked so
    /// the next tick's `read_available` returns it first — the select
    /// cannot peek, and re-queueing behind unread chunks would reorder.
    front: Option<StdinMsg>,
}

impl Stdin {
    /// For a wait with no daemon to route keys to: whether what was typed
    /// ends the client (the detach chord, or end of input). Everything read
    /// stays for the pump, in order.
    fn ends_while_waiting(&mut self, prefix: u8, prefix_pending: bool) -> bool {
        let mut typed = Vec::new();
        let mut ended = false;
        while let Some(read) = self.read_available() {
            match read {
                Ok(bytes) if !bytes.is_empty() => typed.extend_from_slice(&bytes),
                // No data now, not the end of input (as in the pumps).
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                _ => {
                    ended = true;
                    break;
                }
            }
        }
        let detached = keys::types_detach(&typed, prefix, prefix_pending);
        if !typed.is_empty() {
            self.front = Some(Ok(typed));
        }
        ended || detached
    }

    /// Like [`Self::new`], but `primer` bytes are delivered to the pump
    /// BEFORE anything the tty delivers afterward. The OSC 11 background
    /// probe consumes stdin bytes during its window (keystrokes that land
    /// between the query and the deadline); this is how they get back
    /// into the stream instead of being eaten.
    fn new_with_primer(primer: Vec<u8>) -> Self {
        let (tx, rx) = crossbeam_channel::bounded::<std::io::Result<Vec<u8>>>(64);
        if !primer.is_empty() {
            let _ = tx.send(Ok(primer));
        }
        #[cfg(unix)]
        Self::spawn_reader(HostStdin::open(), tx);
        #[cfg(not(unix))]
        Self::spawn_reader(std::io::stdin(), tx);
        Self { rx, front: None }
    }

    /// The receiver the render pump's wait selects over. Returning the
    /// live receiver (not a clone) keeps the EOF/disconnect semantics:
    /// the channel closes when the reader thread ends.
    fn wake_rx(&self) -> &crossbeam_channel::Receiver<StdinMsg> {
        &self.rx
    }

    /// Park a chunk the wait's stdin arm consumed, so the next tick's
    /// step 3 (`pump_stdin` → `read_available`) sees it before anything
    /// still queued in the channel.
    fn stash_wake(&mut self, msg: Result<StdinMsg, crossbeam_channel::RecvError>) {
        if let Ok(chunk) = msg {
            self.front = Some(chunk);
        }
    }

    /// The stdin reader thread's body: feed every read result into `tx`.
    /// Split out so tests can drive a real nonblocking fd through the
    /// same classification.
    fn spawn_reader<R: std::io::Read + Send + 'static>(
        mut handle: R,
        tx: crossbeam_channel::Sender<StdinMsg>,
    ) {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                let resumes = lifecycle::resumes();
                match handle.read(&mut buf) {
                    Ok(0) => {
                        // EOF: the host terminal closed. Tell the pump and
                        // stop reading.
                        let _ = tx.send(Ok(Vec::new()));
                        break;
                    }
                    Ok(n) => {
                        if tx.send(Ok(buf[..n].to_vec())).is_err() {
                            break; // pump is gone
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                        continue;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        // A nonblocking host terminal: WouldBlock is the
                        // no-data-now signal, not stream end. Park briefly
                        // and retry — reporting it downward ended the
                        // reader and detached the client at the first idle
                        // poll (card 01a11d9687d4).
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    // A read from the background while stopped or just
                    // continued: the stream has not ended.
                    Err(_) if lifecycle::stopping() || resumes != lifecycle::resumes() => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        break;
                    }
                }
            }
        });
    }

    /// Read whatever is available, or `Some(Ok(vec![]))` on EOF. `None`
    /// when nothing is pending (would block). The wait's stash comes
    /// first so a select-consumed chunk keeps its place at the head of
    /// the stream.
    fn read_available(&mut self) -> Option<std::io::Result<Vec<u8>>> {
        if let Some(chunk) = self.front.take() {
            return Some(chunk);
        }
        match self.rx.try_recv() {
            Ok(read) => Some(read),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                // The reader thread ended (EOF or error already
                // delivered). Report idle; the pump treats a delivered
                // empty read as EOF and detaches.
                None
            }
        }
    }
}

/// The pump's host input: a wait in `poll`, then a read that cannot block. A
/// read parked on the terminal is admitted while the client has it and takes
/// what is typed after a stop gave it to the shell, the `fg` included.
#[cfg(unix)]
struct HostStdin {
    /// Stdin's terminal, non-blocking; `None` reads stdin itself.
    tty: Option<std::fs::File>,
}

#[cfg(unix)]
impl HostStdin {
    fn open() -> Self {
        use std::os::fd::AsFd as _;
        Self {
            tty: lifecycle::reopen_nonblocking(std::io::stdin().as_fd()).ok(),
        }
    }
}

#[cfg(unix)]
impl std::io::Read for HostStdin {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use nix::poll::{poll, PollFd, PollFlags};
        use std::os::fd::AsFd as _;
        let stdin = std::io::stdin();
        let mut fds = [PollFd::new(stdin.as_fd(), PollFlags::POLLIN)];
        let ready = poll(&mut fds, 100u16)?;
        match &mut self.tty {
            // Also with nothing to read: from the background the read is what
            // raises SIGTTIN, and it cannot take the shell's input.
            Some(tty) => tty.read(buf),
            None if ready == 0 => Err(std::io::ErrorKind::WouldBlock.into()),
            None => nix::unistd::read(stdin.as_fd(), buf).map_err(std::io::Error::from),
        }
    }
}

/// Write `bytes` to `out`, parking on WouldBlock (a nonblocking host
/// terminal whose buffer is full) and retrying Interrupted instead of
/// dropping the remainder of the chunk — the `let _ = write_all` shape
/// silently lost everything after the first blocked write (card
/// 01a11d96654c). Other errors return to the caller's existing
/// best-effort handling.
pub(crate) fn write_all_blocking<W: std::io::Write>(
    out: &mut W,
    mut bytes: &[u8],
) -> std::io::Result<()> {
    while !bytes.is_empty() {
        match out.write(bytes) {
            Ok(0) => {
                return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
            }
            Ok(n) => bytes = &bytes[n..],
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Write what passthrough shows to the host terminal.
fn write_host(bytes: &[u8]) {
    #[cfg(test)]
    HOST_BYTES.with_borrow_mut(|host| host.extend_from_slice(bytes));
    // The loop can come here after a continue, before it has asked.
    if lifecycle::suspended() {
        return;
    }
    let mut stdout = std::io::stdout().lock();
    let _ = write_all_blocking(&mut stdout, bytes);
    let _ = stdout.flush();
}

#[cfg(test)]
thread_local! {
    /// What this test's thread wrote to the host.
    static HOST_BYTES: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Raised while the host holds the title passthrough saved.
static TITLE_SAVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What [`TerminalGuard`] writes as it leaves. `shared`: pane bytes reached
/// the host. The render client never lets them through, so it leaves the
/// host's keyboard state as it found it.
fn host_exit_bytes(cols: u16, shared: bool, reset_tabs: bool, title_saved: bool) -> Vec<u8> {
    let mut out = if shared {
        passthrough_exit_reset(cols, reset_tabs)
    } else {
        HOST_TERMINAL_RESET.to_vec()
    };
    out.extend_from_slice(b"\x1b[2J\x1b[H");
    if title_saved {
        out.extend_from_slice(TITLE_RESTORE);
    }
    out
}

pub(crate) use crate::mux::host_reset::{
    dead_process_reset, passthrough_exit_reset, passthrough_host_reset, without_history,
    HOST_TERMINAL_RESET, PANE_LOOKS_OFF, TITLE_RESTORE, TITLE_SAVE,
};

/// Raised once a pane shown in passthrough has moved the host's tab stops;
/// [`TerminalGuard`] reads it, since a panic skips the session's own restore.
pub(crate) static HOST_TABS_CHANGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether `term` holds tab stops other than one every eight columns.
pub(crate) fn has_custom_tab_stops(term: &par_term_emu_core::terminal::Terminal) -> bool {
    term.get_tab_stops() != (0..term.size().0).step_by(8).collect::<Vec<_>>()
}

/// Raised once passthrough mode has let a pane's bytes reach the host.
pub(crate) static HOST_SHARED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// The bytes a passthrough replay writes to a host `cols` wide, whose rows
/// past `pane_rows` are not the pane's.
pub(crate) fn passthrough_replay(
    body: &[String],
    cols: u16,
    pane_rows: u16,
    reset_tabs: bool,
) -> Vec<u8> {
    let mut out = passthrough_host_reset(cols, reset_tabs);
    // A cursor save left by another pane, on either screen, reads as none:
    // the replay plants the ones this pane holds.
    out.extend_from_slice(b"\x1b[?47h\x1b[H\x1b7\x1b[?47l\x1b[H\x1b7");
    // The replay scrolls its history away from the pane's last row, so that
    // row has to be the bottom of the scroll region. No final newline: on
    // that row it would scroll the screen by a line.
    out.extend_from_slice(format!("\x1b[2J\x1b[1;{pane_rows}r\x1b[H").as_bytes());
    out.extend_from_slice(body.join("\n").as_bytes());
    out
}

/// The keyboard reporting `old` had, to set again after a redraw: leaving
/// the alternate screen can drop it, and a replay does not carry it.
pub(crate) fn keyboard_restore(
    old: &par_term_emu_core::terminal::Terminal,
    new: &par_term_emu_core::terminal::Terminal,
) -> Vec<u8> {
    let mut out = String::new();
    if old.is_alt_screen_active() == new.is_alt_screen_active() {
        if old.keyboard_flags() != 0 {
            out.push_str(&format!("\x1b[={};1u", old.keyboard_flags()));
        }
        if old.modify_other_keys_mode() != 0 {
            out.push_str(&format!("\x1b[>4;{}m", old.modify_other_keys_mode()));
        }
    }
    out.into_bytes()
}

/// RAII raw-mode guard: enters raw mode on construction, restores on drop —
/// including on error/panic unwind, so a failed attach never leaves the
/// host terminal in raw mode.
pub(crate) struct TerminalGuard {
    entered: bool,
}

impl TerminalGuard {
    fn enter() -> Self {
        use std::io::IsTerminal as _;
        // Attach needs a terminal on stdin. crossterm's raw mode falls back
        // to opening /dev/tty when stdin is not one and would put the
        // CONTROLLING terminal — a harness's, not the client's — into raw
        // mode; from a background process group of that terminal the
        // tcsetattr stops the client with SIGTTOU instead of returning.
        // Without a terminal on stdin this is a no-op so the scaffolding
        // stays exercisable headless.
        let entered = std::io::stdin().is_terminal() && lifecycle::enable_raw_mode().is_ok();
        // NO alternate screen here: a pane app's own 1049h/1049l pair (htop,
        // vim, …) would be the SECOND entry, and its leave pops the host
        // back to its main screen — the app-exit screen replaces the pane,
        // every later client draw (status bar) paints the host main, and
        // detach leaves it all behind (the manual-pass htop report). tmux
        // control mode does not enter the host alt either. The replay
        // instead clears the screen first (the prior content stays in the
        // host's scrollback), and detach clears again so nothing we or the
        // pane apps painted outlives the session.
        if entered {
            lifecycle::own_terminal();
            Self::set_up_host();
        }
        Self { entered }
    }

    /// What the client writes to the host once raw mode is up.
    fn set_up_host() {
        let mut stdout = std::io::stdout().lock();
        let _ = write_all_blocking(&mut stdout, HOST_TERMINAL_RESET);
        let _ = write_all_blocking(&mut stdout, b"\x1b[2J\x1b[H");
        let _ = stdout.flush();
    }

    /// Put the host back and leave raw mode.
    fn give_back_host() {
        let mut stdout = std::io::stdout().lock();
        use std::sync::atomic::Ordering::Relaxed;
        let reset = host_exit_bytes(
            conn::terminal_grid().0,
            HOST_SHARED.load(Relaxed),
            HOST_TABS_CHANGED.load(Relaxed),
            TITLE_SAVED.swap(false, Relaxed),
        );
        let _ = write_all_blocking(&mut stdout, &reset);
        let _ = stdout.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }

    /// Take the terminal again after a stop. False when the client must end
    /// without it.
    fn resume() -> bool {
        match lifecycle::enable_raw_mode() {
            Ok(()) => lifecycle::own_terminal(),
            Err(_) if lifecycle::pending_signal().is_some() || lifecycle::suspended() => {
                lifecycle::abandon_terminal();
                return false;
            }
            Err(_) => {}
        }
        Self::set_up_host();
        true
    }

    /// Whether raw mode actually came up (false without a tty).
    pub(crate) fn entered(&self) -> bool {
        self.entered
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.entered {
            if !lifecycle::suspended() {
                Self::give_back_host();
            }
            lifecycle::disown_terminal();
        }
    }
}

#[cfg(test)]
mod tests;
