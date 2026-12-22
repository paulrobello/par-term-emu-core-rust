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
mod lifecycle;
mod navigate;
mod panels;
mod picker;
mod prefs;
mod pump;
mod settings_write;
mod sound;
mod status_row;
mod targets;
pub(crate) mod text_input;
use panels::*;
use targets::*;

use crate::mux::config::ChordKey;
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

    // Terminal setup/teardown guard: raw mode while attached, restored on
    // every exit path — including error/panic unwind. The chords were
    // resolved (and any malformed one reported) before this point.
    let guard = TerminalGuard::enter();

    let probe = if guard.entered() && chords.cell_borders != "off" {
        conn::probe_host_terminal(conn::ProbeQueries {
            cell_borders: true,
            ..Default::default()
        })
    } else {
        conn::HostProbe::default()
    };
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
        PumpOutcome::DaemonExited => {
            eprintln!("par-mux: daemon exited");
            Ok(())
        }
    }
}

/// How the pump ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PumpOutcome {
    /// The user pressed prefix d or stdin closed.
    Detached,
    /// No sessions remain on the daemon.
    SessionEnded,
    /// The daemon (or the socket) went away; the one reconnect failed.
    ConnectionClosed,
    /// The daemon said `%exit` (graceful shutdown).
    DaemonExited,
}

/// tmux's default prefix, C-b: the tests' spelling of it (the canonical
/// default lives in `Chords::with_defaults`).
#[cfg(test)]
pub(crate) const C_B: u8 = 0x02;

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
    /// A startup repaint flood (the daemon's re-fit repaint after the
    /// handshake's size report lands, amplified by ConPTY) can wipe the
    /// one-shot startup status draw. Redraw once after the first `%output`
    /// burst since session start — output flowing again is what proved
    /// the flood passed.
    settling: bool,
    /// The replay fence (card 01a20644): the damage generation the last
    /// [`Session::resync`] replay covered (`gen=<N>` on the reply's
    /// closing flag). `%output` chunks stamped at or before it are
    /// dropped; cleared by an unfenced replay and by `%pane-respawned`.
    output_fence: Option<u64>,
    border_queries: pump::BorderQueryFilter,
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
    flash: Option<String>,
    /// Bracketed-paste tracking over the raw stdin stream: pasted bytes
    /// skip the prefix scan.
    paste: PasteTracker,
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
            emulator: render::PaneEmulator::new(pane_cols, pane_rows),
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
            output_fence: None,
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
            TmuxNotification::Output {
                pane_id,
                data,
                generation,
            } if *pane_id == self.pane => {
                if self.replay_covers(*generation) {
                    return true;
                }
                self.emulator.feed(data);
                self.note_host_tabs();
                let mut stdout = std::io::stdout().lock();
                let filtered;
                let data = if self
                    .conn
                    .has_command_feature("set-client-cell-borders", "features")
                {
                    filtered = self.border_queries.feed(data);
                    filtered.as_ref()
                } else {
                    data
                };
                let _ = write_all_blocking(&mut stdout, data);
                let _ = stdout.flush();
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
            TmuxNotification::Exit => return false,
            TmuxNotification::PaneExited { pane_id, exit_code } if *pane_id == self.pane => {
                self.exited = Some(*exit_code);
                status_dirty.mark();
            }
            TmuxNotification::PaneRespawned { pane_id } if *pane_id == self.pane => {
                self.exited = None;
                self.output_fence = None;
                self.border_queries = Default::default();
                status_dirty.mark();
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

    /// Route one stdin burst through the prefix scanner and the chunked
    /// forwarder. Returns true if the burst detached.
    fn route_bytes(&mut self, bytes: &[u8]) -> bool {
        if self.resize_mode {
            // Resize mode owns the burst: arrows resize, exits hand the
            // remainder back to the normal router (the key that cancelled
            // still does its job).
            return self.route_resize_bytes(bytes);
        }
        let mut to_send: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut detached = false;
        let mut index = 0;
        while index < bytes.len() {
            let mut byte = bytes[index];
            index += 1;
            let in_paste = self.paste.in_paste;
            self.paste.observe(byte);
            if in_paste {
                // A paste body is text, never a chord.
                to_send.push(byte);
                continue;
            }
            match self.prefix_chord_byte(byte) {
                Some(folded) => byte = folded,
                None => continue,
            }
            if self.prefix_pending {
                self.prefix_pending = false;
                detached |= self.prefix_chord(byte, bytes, &mut index, &mut to_send);
            } else if byte == self.prefix {
                self.prefix_pending = true;
            } else {
                to_send.push(byte);
            }
        }
        // A held-dead focused pane takes no bytes: the daemon answers every
        // send-keys to it with the NotStartedError %error, and the pane's
        // own PTY write would echo the bytes into its frozen screen either
        // way. Drop the run (the user sees the (exited N) status cue and a
        // respawn hint instead of their typing polluting the frozen view);
        // prefix chords already routed above, so detach/respawn still work.
        if self.exited.is_some() && !to_send.is_empty() {
            return detached;
        }
        self.send_chunked(&to_send);
        detached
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
                        self.flash = Some(format!(
                            "prefix {ch}: chords are ASCII keys (switch the input method to ASCII)"
                        ));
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

    /// The key after a pending prefix. `rest` is the burst and `index`
    /// the position after `byte` (an arrow chord consumes up to two more
    /// bytes). Bytes that forward go to `to_send`. Returns true when the
    /// chord detaches.
    fn prefix_chord(
        &mut self,
        byte: u8,
        rest: &[u8],
        index: &mut usize,
        to_send: &mut Vec<u8>,
    ) -> bool {
        if byte == 0x1b && rest[*index..].starts_with(&PASTE_START[1..]) {
            // A paste opener cancels the pending prefix (tmux's
            // rule); the marker forwards as the pane's framing.
            to_send.push(byte);
            return false;
        }
        if byte == self.prefix {
            // prefix prefix: forward the prefix byte itself
            // (tmux's rule for typing a literal C-b).
            to_send.push(self.prefix);
            return false;
        }
        if byte == 0x1b {
            // ESC + a printable that is not a CSI/SS3 opener (or `<`) is an
            // Alt chord: bound runs, unbound is consumed.
            if let Some(&alt) = rest.get(*index) {
                if alt.is_ascii_graphic() && !matches!(alt, b'[' | b'O' | b'<') {
                    *index += 1;
                    if let Some(key) = self.management_command(ChordKey {
                        key: alt,
                        alt: true,
                    }) {
                        self.passthrough_management(key);
                    }
                    return false;
                }
            }
            // An arrow chord: collect the rest of the CSI sequence.
            let taken = rest[*index..].iter().take(2).copied().collect::<Vec<u8>>();
            *index += taken.len();
            self.prefix_arrow(&taken);
            return false;
        }
        // The reload chord matches by byte BEFORE the fixed
        // command table: it is configurable, so it cannot be a
        // static table arm, and the default (C-r, 0x12) does not
        // collide with respawn (`r`, 0x72).
        if byte == self.reload_key {
            self.reload_config();
            return false;
        }
        // The management chords match by byte BEFORE the fixed
        // command table: they are configurable, so they cannot be
        // static arms, and the defaults (`%`, `"`, `x`, `c`) are
        // consumed unbound by the table today.
        if let Some(key) = self.management_command(ChordKey::plain(byte)) {
            self.passthrough_management(key);
            return false;
        }
        // The resize chord: a sticky mode — arrows adjust
        // the focused pane's edges until Enter/Escape/q.
        if ChordKey::plain(byte) == self.management.resize {
            self.enter_resize_mode();
            return false;
        }
        // The help chord: the bindings panel, printed as
        // plain text (passthrough has no overlay surface;
        // the pane's next output redraws over it).
        if ChordKey::plain(byte) == self.management.help {
            self.show_help();
            return false;
        }
        match prefix_command(byte) {
            PrefixKey::Detach => return true,
            PrefixKey::CyclePane => self.cycle_pane(),
            PrefixKey::NextWindow => self.switch_window(1),
            PrefixKey::PrevWindow => self.switch_window(-1),
            PrefixKey::NextSession => self.switch_session(1),
            PrefixKey::PrevSession => self.switch_session(-1),
            PrefixKey::None => {}
        }
        false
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

    /// Flash that a chord needs render mode's surfaces.
    fn render_mode_only(&mut self, what: &str) {
        self.flash = Some(format!("{what}: render mode only"));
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

/// Host terminal state a pane app (or a killed session) may have left
/// borrowed: scroll region, origin mode, SGR attributes, cursor visibility,
/// autowrap, margins, insert and newline modes, protection and character
/// sets. A DECSTBM sized for a pre-restart screen survives `ESC[2J` and
/// displaces everything later drawn, scrolled, or wrapped inside it, so
/// every clear this client writes is prefixed with the reset.
/// Never `CSI s`: a host without left/right margins reads it as save-cursor.
pub(crate) const HOST_TERMINAL_RESET: &[u8] =
    b"\x1b[?69l\x1b[r\x1b[?6l\x1b[0m\x1b[?25h\x1b[?7h\x1b[4l\x1b[20l\x1b[0\"q\x1b(B\x1b)B\x0f";

/// Raised once a pane shown in passthrough has moved the host's tab stops;
/// [`TerminalGuard`] reads it, since a panic skips the session's own restore.
pub(crate) static HOST_TABS_CHANGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether `term` holds tab stops other than one every eight columns.
pub(crate) fn has_custom_tab_stops(term: &par_term_emu_core::terminal::Terminal) -> bool {
    term.get_tab_stops() != (0..term.size().0).step_by(8).collect::<Vec<_>>()
}

/// What passthrough mode writes to the host before a replay and on exit,
/// where the pane's own bytes reach the host: [`HOST_TERMINAL_RESET`] plus
/// the screen and input modes the render client owns and so must keep.
/// `reset_tabs` puts a tab stop every eight of the host's `cols`.
pub(crate) fn passthrough_host_reset(cols: u16, reset_tabs: bool) -> Vec<u8> {
    // Leaving the alternate screen restores a saved cursor, pen, character
    // set and origin mode, so it goes before their resets.
    let mut out = b"\x1b[?1049l".to_vec();
    out.extend_from_slice(HOST_TERMINAL_RESET);
    out.extend_from_slice(
        b"\x1b[?1l\x1b>\x1b[?2004l\x1b[?1004l\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\
          \x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[0 q",
    );
    if reset_tabs {
        out.extend_from_slice(b"\x1b[3g");
        for col in (0..cols).step_by(8) {
            out.extend_from_slice(format!("\x1b[{}G\x1bH", col + 1).as_bytes());
        }
        out.push(b'\r');
    }
    out
}

/// Raised once passthrough mode has let a pane's bytes reach the host.
pub(crate) static HOST_SHARED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// What passthrough mode writes to the host when it leaves:
/// [`passthrough_host_reset`] plus the modes a replay does not carry, which
/// stay on across one because the pane showing still wants them. Alternate
/// scroll (1007) is left alone: its default is the host's own setting and
/// cannot be read back.
pub(crate) fn passthrough_exit_reset(cols: u16, reset_tabs: bool) -> Vec<u8> {
    // Kitty keyboard flags: pop everything, then clear what was set without
    // a push. Never a bare `CSI u`, which restores the cursor. Each screen
    // has its own stack, so this runs on both sides of leaving the alternate.
    const KEYBOARD: &[u8] = b"\x1b[<99u\x1b[=0u";
    // `CSI > 4 m` puts modifyOtherKeys at the host's initial value. The reset
    // after it ends in `CSI 0 m`, for a host that reads it as underline.
    let mut out = b"\x1b[?2026l".to_vec();
    out.extend_from_slice(KEYBOARD);
    out.extend_from_slice(b"\x1b[>4m\x1b[?1016l\x1b[?2048l\x1b[?2031l");
    out.extend_from_slice(&passthrough_host_reset(cols, reset_tabs));
    out.extend_from_slice(KEYBOARD);
    out
}

/// The bytes a passthrough replay writes to a host `cols` wide, whose rows
/// past `pane_rows` are not the pane's.
pub(crate) fn passthrough_replay(
    body: &[String],
    cols: u16,
    pane_rows: u16,
    reset_tabs: bool,
) -> Vec<u8> {
    let mut out = passthrough_host_reset(cols, reset_tabs);
    // The replay scrolls its history away from the pane's last row, so that
    // row has to be the bottom of the scroll region. No final newline: on
    // that row it would scroll the screen by a line.
    out.extend_from_slice(format!("\x1b[2J\x1b[1;{pane_rows}r\x1b[H").as_bytes());
    out.extend_from_slice(body.join("\n").as_bytes());
    out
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
        let entered =
            std::io::stdin().is_terminal() && crossterm::terminal::enable_raw_mode().is_ok();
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
            let mut stdout = std::io::stdout().lock();
            let _ = write_all_blocking(&mut stdout, HOST_TERMINAL_RESET);
            let _ = write_all_blocking(&mut stdout, b"\x1b[2J\x1b[H");
            let _ = stdout.flush();
        }
        Self { entered }
    }

    /// Whether raw mode actually came up (false without a tty).
    pub(crate) fn entered(&self) -> bool {
        self.entered
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.entered {
            let mut stdout = std::io::stdout().lock();
            use std::sync::atomic::Ordering::Relaxed;
            // The render client never lets a pane's bytes through, so it
            // leaves the host's keyboard state as it found it.
            let reset = if HOST_SHARED.load(Relaxed) {
                passthrough_exit_reset(conn::terminal_grid().0, HOST_TABS_CHANGED.load(Relaxed))
            } else {
                HOST_TERMINAL_RESET.to_vec()
            };
            let _ = write_all_blocking(&mut stdout, &reset);
            let _ = write_all_blocking(&mut stdout, b"\x1b[2J\x1b[H");
            let _ = stdout.flush();
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

#[cfg(test)]
mod tests;
