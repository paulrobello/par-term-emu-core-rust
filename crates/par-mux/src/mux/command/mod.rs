//! Control-mode command parsing (client → server).

use std::ops::Deref;

use crate::mux::ids::{AnyTarget, PaneId, SessionId, Target, WindowId, WorkspaceId};
use crate::mux::layout::{LayoutPreset, ResizeDirection, SplitDirection};
use par_term_emu_core::keyboard::{self, modifiers, TermKey, TermKeyEvent};
use par_term_emu_core::terminal::Terminal;

/// One piece of a `send-keys` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendKeysPart {
    /// Bytes written verbatim: literal text, `-l`/`-H` payloads, `0xNN`
    /// tokens, and the control-byte key names (`C-x`, `Escape`, `BSpace`,
    /// `Space`, `Enter`, `Tab`).
    Bytes(Vec<u8>),
    /// A navigation or function key, encoded by [`keyboard::encode_key`]
    /// against the target pane's negotiated modes (DECCKM, kitty flags).
    Key(TermKeyEvent),
}

/// A parsed `send-keys` payload: the parts in order, adjacent `Bytes`
/// merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendKeysPayload(pub Vec<SendKeysPart>);

impl SendKeysPayload {
    /// The bytes for the pane's PTY: `Bytes` parts verbatim, `Key` parts
    /// encoded against the terminal `terminal` returns. `terminal` is
    /// called only when a `Key` part needs it, so a payload of plain bytes
    /// (par-term's keystroke stream) never takes the terminal lock.
    pub fn encode<T: Deref<Target = Terminal>>(&self, terminal: impl FnOnce() -> T) -> Vec<u8> {
        let term = self
            .0
            .iter()
            .any(|part| matches!(part, SendKeysPart::Key(_)))
            .then(terminal);
        let mut out = Vec::new();
        for part in &self.0 {
            match part {
                SendKeysPart::Bytes(bytes) => out.extend_from_slice(bytes),
                SendKeysPart::Key(ev) => {
                    if let Some(term) = term.as_deref() {
                        out.extend(keyboard::encode_key(ev, term));
                    }
                }
            }
        }
        out
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if let Some(SendKeysPart::Bytes(last)) = self.0.last_mut() {
            last.extend_from_slice(bytes);
        } else {
            self.0.push(SendKeysPart::Bytes(bytes.to_vec()));
        }
    }

    fn push(&mut self, part: SendKeysPart) {
        match part {
            SendKeysPart::Bytes(bytes) => self.push_bytes(&bytes),
            key => self.0.push(key),
        }
    }
}

/// What `set-workspace-respawn` does to the flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RespawnChange {
    /// Turn it on.
    On,
    /// Turn it off.
    Off,
    /// Flip it.
    Toggle,
}

/// How a `resize-pane` moves a pane's borders (T4.C).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResizeAdjustment {
    /// `-L`/`-R`/`-U`/`-D` \[cells]: move the bordering divider relatively;
    /// 5 cells when the flag carries no number (tmux's default adjustment).
    Relative {
        /// Which way the border moves.
        direction: ResizeDirection,
        /// Cells to move it by.
        cells: u32,
    },
    /// `-x COLS` and/or `-y ROWS`: set absolute extents — the
    /// renderer-driven form par-term sends (gateway resize), where the
    /// client knows the exact size a pane should be. At least one bound is
    /// present.
    Absolute {
        /// `-x`: the pane's width in columns.
        cols: Option<u16>,
        /// `-y`: the pane's height in rows.
        rows: Option<u16>,
    },
    /// `-Z`: toggle the pane's zoom — the full window grid while zoomed,
    /// the exact prior layout back on unzoom (tmux's `resize-pane -Z`).
    /// Not combinable with the other adjustment forms.
    Zoom,
}

/// A command received from a control-mode client.
///
/// Phase 1 implements the four commands that prove the spine end to end.
/// Additional commands are new variants plus new dispatch arms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxCommand {
    /// Create a session, optionally named.
    NewSession {
        /// Session name; a default is chosen when absent.
        name: Option<String>,
        /// `-e NAME=VALUE` (repeatable): the session's initial environment,
        /// applied to every pane it spawns (tmux 3.x `new-session -e`).
        env: Vec<(String, String)>,
        /// `-t`: the workspace the session joins (id or name). Absent
        /// targets the daemon's active workspace, creating the default
        /// `main` workspace when none exists.
        workspace: Option<Target<WorkspaceId>>,
        /// `-n`: the first window's name (falls back to the session's own
        /// name), matching `new-window -n`.
        window_name: Option<String>,
        /// `-c`: the first pane's start directory, with the same
        /// degrade-to-home rule as `new-window -c`.
        start_dir: Option<String>,
        /// `-x`: the initial grid width. Absent keeps the construction
        /// default; the first client size report re-sizes the window
        /// anyway.
        cols: Option<u16>,
        /// `-y`: the initial grid height, same rule as `cols`.
        rows: Option<u16>,
        /// The trailing start command, tmux's positional form: the raw
        /// text after the flags runs in the first pane instead of the
        /// default shell (same shell handling as `respawn-pane`'s
        /// command).
        command: Option<String>,
        /// `--restore start-command`: a restart re-runs the start command
        /// — every flag — instead of an agent resume invocation, handing
        /// the hook-reported session id to it as
        /// `PAR_MUX_RESUME_SESSION_ID` so a wrapper passes `--resume`
        /// itself. Requires the start command.
        restore_start_command: bool,
        /// `-d`: leave the displayed session where it is. With nothing
        /// displayed yet, the new session is shown anyway.
        detached: bool,
    },
    /// List live panes: globally when `target` is `None`, or the panes of
    /// one window when a target rides `-t` — a window (`@N`/name)
    /// directly, a session (`$N`/name) through its active window, a pane
    /// (`%N`) through its owning window (the one-rule target grammar R7:
    /// every scope a client can name is accepted).
    ListPanes {
        /// `-t <window|session|pane>`: list that window's panes. `None`
        /// lists every pane across every session (the global wire shape
        /// clients already parse).
        target: Option<AnyTarget>,
        /// `-F <format>`: one formatted line per pane (`#{pane_id}`,
        /// `#{window_id}`, … — the dispatcher's format expansion); absent
        /// keeps the fixed positional shape.
        format: Option<String>,
    },
    /// List every pane a hook has claimed — the agent roster.
    ListAgents,
    /// An agent's own state report over the control socket (`report-state`):
    /// the pane parks itself on harness-tracked background work and the
    /// roster shows that instead of idle. The write rides the hook report
    /// path ([`crate::mux::hooks`]) — same state set, message, staleness,
    /// and broadcast — with provenance `self` in the roster's source
    /// column, so consumers tell a pane's own claim from a hook's.
    ReportState {
        /// Target pane.
        pane: Target<PaneId>,
        /// `-a <agent>`: the roster label. Absent resolves to the pane's
        /// existing claim's label; a pane neither carries errors.
        agent: Option<String>,
        /// `-s <state>`: the state to store (working/blocked/question/done/
        /// idle). Absent reports idle — the roster's resting state — the
        /// same derive-state path a hook's idle takes.
        state: Option<String>,
        /// `-m <message>`: the state's reason or context, whitespace-
        /// collapsed and base64-encoded on the wire like a hook's. Requires
        /// `-s`.
        message: Option<String>,
    },
    /// Replay the daemon's lifecycle event ring: every retained event after
    /// `since` plus the current head sequence number, so a (re)connecting
    /// consumer reads what its disconnected interval dropped. See
    /// [`crate::mux::events`].
    Events {
        /// `--since <seq>`: return only events with a sequence number
        /// strictly greater than this. Absent means 0 (the whole ring).
        since: Option<u64>,
    },
    /// List every dispatchable command with its feature tokens — capability
    /// discovery, so a client built against one daemon learns what another
    /// daemon supports without probing command by command (ENH-037).
    ListCommands {
        /// `-J`: reply with the versioned JSON command schema
        /// ([`COMMAND_SCHEMA_JSON`]) instead of the token lines.
        schema: bool,
    },
    /// One reply carrying the attach client's whole status read for a
    /// window: workspaces, sessions (owner marked), the owner's windows,
    /// every pane title of the window, and the agent roster (ENH-043).
    ClientSnapshot {
        /// `-t <window>`: the window the client shows.
        window: Target<WindowId>,
    },
    /// Send keys to a pane.
    SendKeys {
        /// Target pane.
        pane: Target<PaneId>,
        /// The payload — key names interpreted, quotes resolved, no
        /// terminator added. `Enter` is an expressible key, not an implicit
        /// one (tmux semantics; par-mux.md Phase 4 T4.B). Navigation and
        /// function keys are encoded against the pane's modes at dispatch
        /// ([`SendKeysPayload::encode`]).
        keys: SendKeysPayload,
    },
    /// Kill a pane.
    KillPane {
        /// Target pane.
        pane: Target<PaneId>,
    },
    /// Replay a pane's current screen to the requesting client, or report
    /// the client's renderer size (`-C`) and resize the pane's window.
    RefreshClient {
        /// Target pane; the window it belongs to is the one a `-C` resize
        /// applies to. `None` is the target-less size-report form the
        /// attach handshake sends before it has resolved a pane: with it,
        /// `-p` still applies daemon-wide and `-C` resizes the newest
        /// session's active window (the same newest-stand-in bare
        /// `new-window` uses), and there is never a screen-restore replay —
        /// replay is what the `-t` form is for.
        pane: Option<Target<PaneId>>,
        /// `-C WxH`: the client's renderer grid size — the connection's
        /// sizing contribution; the window takes the minimum over the
        /// clients displaying it. `None` keeps the replay-only behavior.
        size: Option<(u16, u16)>,
        /// `-p WxH`: the client's per-CELL pixel size (font metrics), the
        /// one renderer measurement every pane shares. Applied daemon-wide
        /// so `TIOCGWINSZ`, XTWINOPS pixel reports, and image cell-span
        /// math carry the size cells actually render at. Independently
        /// optional from `-C`: a resize without pixels keeps the last
        /// reported cells, a pixel report without `-C` re-fits at the
        /// current grid.
        cell_pixels: Option<(u16, u16)>,
        /// `-I border=B,gap=N,gutter=G[,divider=1]`: the per-pane chrome the
        /// client paints inside every pane rect (feature token `chrome`;
        /// `divider` has its own token `divider`). Rides
        /// with `-C`: the connection's sizing contribution records it,
        /// and the window's division sizes each pane's PTY to the rect
        /// minus the declared chrome ([`crate::mux::layout::PaneChrome`]).
        /// `None` (an older client) declares no chrome — PTYs keep the
        /// full rect, exactly the pre-declaration sizing.
        chrome: Option<crate::mux::layout::PaneChrome>,
        /// `-H <lines>` (feature token `history`): the replay carries at
        /// most this many of the newest history lines. `None` carries all.
        /// tmux's refresh-client has no `-H` for this.
        history: Option<usize>,
        /// `-G`: append the pane's graphics placements to the seed reply,
        /// after the screen bytes, as a `%graphics-begin`/`%graphics-end`
        /// section the streaming mirror parses into its own store (so
        /// `Connected.graphics` replays images placed before attach).
        /// Only the seed form carries it; a `-C` size report ignores it.
        graphics: bool,
        /// `-T`: the issuing connection is the attach TUI (feature token
        /// `tui`), so `pane-info` can name the pane it shows. The
        /// declaration holds until the connection disconnects.
        tui: bool,
    },
    /// Add a window to a session, optionally named.
    NewWindow {
        /// `--transient`: a scratch window, left out of saved state while
        /// its first pane is its only one.
        transient: bool,
        /// Target session (`$N` or name, appending), or window/pane (`@N`
        /// and `%N`, inserting right after that window) — see [`AnyTarget`].
        /// `None` means the most-recently-created one (the bare
        /// `new-window` tmux clients issue, which tmux resolves against
        /// the client's attached session — par-mux has no client-session
        /// attachment, so "newest" is the documented stand-in).
        target: Option<AnyTarget>,
        /// Window name; a default is chosen when absent.
        name: Option<String>,
        /// `-c`: the new pane's start directory. Absent keeps the
        /// factory-wide default; a directory that does not exist degrades
        /// to home at dispatch rather than failing the command.
        start_dir: Option<String>,
        /// The trailing start command, tmux's positional form: the raw
        /// text after the flags runs in the new pane instead of the
        /// default shell.
        command: Option<String>,
    },
    /// Set a session's active window.
    SelectWindow {
        /// Target window; its session is derived from it server-side.
        window: Target<WindowId>,
    },
    /// Kill a window and every pane it holds.
    KillWindow {
        /// Target window.
        window: Target<WindowId>,
    },
    /// Rename a window.
    RenameWindow {
        /// Target window.
        window: Target<WindowId>,
        /// New name.
        name: String,
    },
    /// List windows: across every session when `session` is `None`, or one
    /// session's windows in order when a session target rides `-t`. One
    /// enum variant for both forms, because tmux's wire grammar is one
    /// command name with an optional `-t` — the parser cannot tell the
    /// forms apart without carrying the distinction, and dispatch then
    /// picks the reply shape.
    ListWindows {
        /// `-t <session>`: list that session's windows. `None` lists every
        /// window across every session (the global wire shape clients
        /// already parse).
        session: Option<Target<SessionId>>,
        /// `-a`: every session's windows, each row prefixed with its
        /// session id (`$S @N <marker> <name>`), so a client finds a
        /// window's owner in one round trip. Not combinable with `-t`.
        all: bool,
        /// `-F <format>`: one formatted line per window; absent keeps the
        /// fixed positional shape.
        format: Option<String>,
    },
    /// List sessions — every workspace's when bare, one workspace's when
    /// `-t` names one. The reply line shape carries the workspace prefix;
    /// see `cmd_list_sessions` for the grammar.
    ListSessions {
        /// `-t`: restrict the listing to this workspace (id or name).
        workspace: Option<Target<WorkspaceId>>,
        /// `-F <format>`: one formatted line per session; absent keeps the
        /// fixed positional shape.
        format: Option<String>,
    },
    /// `has-session -t <session>`: an existence probe — ok when the
    /// session resolves, `%error` otherwise. The exit-code shape agents
    /// script against (no roster parsing to confirm one session).
    HasSession {
        /// `-t`: the session to probe (id or name).
        session: Target<SessionId>,
    },
    /// Shut the daemon down cleanly: the accept loop stops, the final state
    /// save runs, and clients receive `%exit` — the same path SIGTERM takes.
    KillServer,
    /// Split a pane's area in two, creating and focusing a new pane.
    SplitWindow {
        /// Target pane (`%N`), window (`@N` — its active pane), or session
        /// (`$N` — its active window's active pane) to split; a name is a
        /// pane-title target. See [`AnyTarget`].
        target: AnyTarget,
        /// Split orientation after tmux's flag mapping: `-h` puts the new
        /// pane beside the target (side by side), `-v`/default below it.
        direction: SplitDirection,
        /// `-p`: percent of the split area given to the NEW pane, 50 when
        /// absent (tmux semantics — the target keeps the remainder).
        percent: u32,
        /// `-b`: place the new pane BEFORE the target — left of it under
        /// `-h`, above it in the default direction (tmux semantics).
        before: bool,
        /// `-d`: keep the window's active pane instead of focusing the new
        /// one.
        detached: bool,
        /// `-c`: the new pane's start directory, with the same
        /// degrade-to-home rule as `new-window -c`.
        start_dir: Option<String>,
        /// The trailing start command, tmux's positional form: the raw
        /// text after the flags runs in the new pane instead of the
        /// default shell.
        command: Option<String>,
    },
    /// Make a pane its window's active pane.
    SelectPane {
        /// Target pane.
        pane: Target<PaneId>,
        /// `-T`: the user title to set on the pane. `None` = flag absent
        /// (a pure focus change); `Some("")` = clear; any other value is
        /// the sticky user title, which the pane program's OSC 0/2 title
        /// never overwrites (the documented divergence from tmux).
        title: Option<String>,
        /// `-b`: the pane's own border color, `#rrggbb`, that the
        /// render-mode client paints its border in whatever the client's
        /// border colors are. `None` = flag absent; `Some("")` = clear
        /// (the client's colors again); any other value is the validated,
        /// lower-case hex.
        border_color: Option<String>,
    },
    /// Read a pane's effective title: the user `-T` title when one is set,
    /// else the pane terminal's current OSC 0/2 title.
    PaneTitle {
        /// Target pane.
        pane: Target<PaneId>,
    },
    /// Read a pane's window and current grid size, one line:
    /// `%N @W COLSxROWS`. A mirroring client seeds at the pane's own size
    /// instead of resizing the pane to its viewport.
    PaneInfo {
        /// Target pane.
        pane: Target<PaneId>,
        /// Register this connection as a streaming mirror, not an attach viewer.
        mirror: bool,
    },
    /// Ask for the currently held panes' `%pane-exited` lines on demand
    /// (ENH-042). The lines go to the issuing client only; the reply body
    /// is empty. Read-only.
    PaneExitedReplay,
    /// Ask for the live windows of one session as `%window-add` lines on
    /// demand (card 01a1981a: first-attach event loss — a ring eviction
    /// can permanently lose a created session's `%window-add`, so a
    /// client must be able to rebuild adoption from the tree, not the
    /// ring). The lines go to the issuing client only; the reply body is
    /// empty. Read-only.
    WindowAddReplay {
        /// The session whose live windows to replay.
        session: Target<SessionId>,
    },
    /// Clear a pane's scrollback, keeping its visible screen (tmux's
    /// `clear-history`). Structural: the cleared scrollback is what a
    /// restart-restore replays, so a content classification would
    /// resurrect the history the command just erased.
    ClearHistory {
        /// Target pane.
        pane: Target<PaneId>,
    },
    /// Grow or shrink a pane by moving its bordering divider, or set its
    /// absolute extents.
    ResizePane {
        /// Target pane.
        pane: Target<PaneId>,
        /// Relative (`-L`/`-R`/`-U`/`-D` cells) or absolute (`-x`/`-y`).
        adjustment: ResizeAdjustment,
    },
    /// Exchange two panes' positions within their window.
    SwapPanes {
        /// Pane swapped into the source's position (`-t`).
        target: Target<PaneId>,
        /// Pane swapped into the target's position (`-s`).
        source: Target<PaneId>,
    },
    /// Rearrange a window's panes into a preset tiling (`select-layout`).
    SelectLayout {
        /// Window to rearrange (`-t`); a session names its active window,
        /// a pane its owning window.
        target: AnyTarget,
        /// The arrangement to apply.
        preset: LayoutPreset,
    },
    /// Move a pane out of its window into a new window of the same
    /// session (`break-pane`).
    BreakPane {
        /// The pane promoted to its own window (`-s`).
        source: Target<PaneId>,
        /// The new window's name (`-n`); the pane's process, terminal,
        /// and title all move with it — nothing is re-spawned.
        name: Option<String>,
    },
    /// Move a pane next to another pane (`join-pane`), possibly in a
    /// different window.
    JoinPane {
        /// The pane that moves (`-s`).
        source: Target<PaneId>,
        /// The pane it lands next to (`-t`).
        target: Target<PaneId>,
        /// `-h` beside the target, `-v`/default below it — the same
        /// arrangement rule `split-window` uses.
        direction: SplitDirection,
        /// The share of the target's extent the moved pane takes
        /// (`-p`), 1-99, default 50.
        percent: u32,
    },
    /// Move a window to a position in its session's window list
    /// (`move-window`).
    MoveWindow {
        /// The window that moves (`-s`).
        source: Target<WindowId>,
        /// The list position it lands at (`-t`); out-of-range positions
        /// clamp to the ends.
        index: usize,
    },
    /// Exchange two windows' positions in their session (`swap-window`).
    SwapWindows {
        /// First window (`-s`).
        source: Target<WindowId>,
        /// Second window (`-t`).
        target: Target<WindowId>,
    },
    /// Restart a pane's process in place (`respawn-pane`): same pane id,
    /// window, and layout; a fresh terminal.
    RespawnPane {
        /// The pane to restart (`-t`).
        pane: Target<PaneId>,
        /// `-k`: kill a still-running process first; without it a live
        /// pane is refused.
        kill: bool,
        /// `-c`: the restart's working directory, replacing the stored
        /// one.
        start_dir: Option<String>,
        /// The command to run, replacing the stored one — the trailing
        /// text after the flags.
        command: Option<String>,
    },
    /// Block until a line of the pane's captured text matches, or fail on
    /// timeout, pane exit, or pane close — scripts wait on output instead
    /// of polling `capture-pane` (herdr `pane wait-output` parity).
    WaitOutput {
        /// Target pane.
        pane: Target<PaneId>,
        /// `-m TEXT` (substring) or `-r REGEX`, matched per line.
        pattern: OutputPattern,
        /// `-T MS`: fail after this many milliseconds; `None` waits until a
        /// match, the pane's exit or close, or the daemon's shutdown.
        timeout_ms: Option<u64>,
        /// `-S`: first line searched, `capture-pane`'s offset convention.
        /// `None` searches [`WAIT_OUTPUT_DEFAULT_HISTORY`] history lines
        /// plus the screen.
        start_line: Option<i64>,
        /// `-E`: last line searched, inclusive; `None` = the screen bottom.
        end_line: Option<i64>,
    },
    /// Launch an agent CLI into a pane sitting at its shell prompt and
    /// reply once the agent is detected (herdr `agent start`).
    AgentStart {
        /// Target pane.
        pane: Target<PaneId>,
        /// The agent label (`claude`, `codex`, …): tagged as the pane's
        /// `agent` so the scrape tier watches it, and matched by detection.
        kind: String,
        /// `-x`: the program typed instead of `kind`.
        program: Option<String>,
        /// Arguments after the kind, shell-quoted when typed.
        args: Vec<String>,
        /// `-T MS`: the detection deadline; `None` =
        /// [`AGENT_START_DEFAULT_TIMEOUT_MS`].
        timeout_ms: Option<u64>,
    },
    /// Submit a prompt to a pane's agent, optionally blocking until it
    /// settles (herdr `agent prompt --wait`).
    AgentPrompt {
        /// Target pane.
        pane: Target<PaneId>,
        /// The prompt text, sent as a paste when the agent enabled
        /// bracketed paste, then Enter.
        text: String,
        /// `-w`: block until the agent reaches an `until` state.
        wait: bool,
        /// `-u`: the states that end the wait; empty = idle, done, blocked.
        until: Vec<String>,
        /// `-T MS`: the whole wait's deadline; `None` waits as long as the
        /// agent works.
        timeout_ms: Option<u64>,
        /// `--mesh`: deliver via a par-mesh message instead of the pane
        /// PTY — the prompt arrives as an agent turn and the input box is
        /// never touched (card 01a192b57).
        mesh: bool,
        /// `--to ADDR`: the explicit mesh address (`name@host:project`);
        /// without it the address resolves from the pane cwd's project.
        mesh_to: Option<String>,
    },
    /// Report how a pane's agent state is detected: hook claim or scrape
    /// rule, with the rule's pattern file (herdr `agent explain`).
    AgentExplain {
        /// Target pane.
        pane: Target<PaneId>,
    },
    /// Label a pane the user launched an agent in by hand (`adopt-pane`):
    /// the `agent` tag `agent-start` writes, minus the launch — the pane
    /// keeps its process, the scrape tier gains the pane, and the roster
    /// shows the row.
    AdoptPane {
        /// Target pane.
        pane: Target<PaneId>,
        /// The agent label (`claude`, `codex`, …) — the same tag
        /// `agent-start` writes; a kind without a scrape pattern set is
        /// refused, since the tier is what keeps the row populated.
        kind: String,
    },
    /// Turn this connection into a raw stream of one pane
    /// (`observe-pane` read-only, `control-pane` writable): the reply
    /// carries the pane's seed, and from then on the connection receives
    /// only that pane's output and lifecycle lines.
    PaneStream {
        /// Target pane.
        pane: Target<PaneId>,
        /// `control-pane`: the connection keeps its command grammar for
        /// input and resize; `observe-pane` refuses every later command.
        control: bool,
    },
    /// Print a pane's screen, optionally including scrollback.
    CapturePane {
        /// Target pane.
        pane: Target<PaneId>,
        /// `-S`: first line to capture, tmux offset convention — `0` is the
        /// first line of the visible screen, negative numbers are history
        /// lines counted back from there (`-1` is the line directly above
        /// the screen). `None` keeps tmux's default: the first visible line.
        start_line: Option<i64>,
        /// `-E`: last line to capture, inclusive, same offset convention.
        /// `None` keeps tmux's default: the bottom of the visible screen.
        end_line: Option<i64>,
        /// `-e`: include SGR escape sequences inline, one line per grid row
        /// (tmux's `-e` contract). `false` keeps the plain-text capture
        /// byte-identical to the pre-`-e` reply.
        escape: bool,
    },
    /// Store text in the paste buffer.
    SetBuffer {
        /// Buffer content.
        content: String,
    },
    /// Report the client's theme colors (`set-client-colors -f/-b rrggbb`)
    /// so OSC 10/11 queries in panes answer with what the client actually
    /// renders instead of the core's built-in theme. At least one of the
    /// two flags is required; each is independent.
    SetClientColors {
        /// `-f rrggbb`: the theme foreground (OSC 10's answer).
        fg: Option<(u8, u8, u8)>,
        /// `-b rrggbb`: the theme background (OSC 11's answer).
        bg: Option<(u8, u8, u8)>,
    },
    /// Report cell-border support for the issuing control connection.
    SetClientCellBorders {
        /// The host feature list, or `None` to withdraw it.
        report: Option<(PaneId, par_term_emu_core::cell_borders::CellBorderFeatures)>,
    },
    /// State the issuing control connection's inline-graphics preference
    /// for one session.
    SetClientGraphics {
        /// A pane of the session and whether graphics are on, or `None` to
        /// withdraw the report.
        report: Option<(PaneId, bool)>,
    },
    /// Retrieve the paste buffer's content.
    ShowBuffer,
    /// Write the paste buffer's content to a pane, as `send-keys` would.
    PasteBuffer {
        /// Target pane.
        pane: Target<PaneId>,
    },
    /// Set or unset one variable in a session's environment
    /// (`set-environment -t $N NAME VALUE` / `-u NAME`). Panes spawned
    /// afterwards see it; panes already running do not (tmux semantics).
    SetEnvironment {
        /// Target session. Required: env landing on the wrong session is
        /// worse than an error, so there is no newest-session default.
        session: Target<SessionId>,
        /// Variable name.
        name: String,
        /// `Some` sets the value; `None` (`-u`) removes the variable.
        value: Option<String>,
    },
    /// Rename a session (`rename-session -t $N <name>`). The tree's name is
    /// what future pane spawns export as `PAR_MUX_SESSION`; panes already
    /// running keep the spawn-time name (fixed-at-spawn contract, MUX.md).
    RenameSession {
        /// Target session.
        session: Target<SessionId>,
        /// New name.
        name: String,
    },
    /// Kill a session and every window and pane in it
    /// (`kill-session -t $N`).
    KillSession {
        /// Target session.
        session: Target<SessionId>,
    },
    /// Create a workspace — the level above sessions — and make it the
    /// daemon's active one. tmux has no workspace concept; this is
    /// par-mux's own command.
    NewWorkspace {
        /// `-n`: the workspace name; a default is chosen when absent.
        name: Option<String>,
        /// `--session-name`: the first session's exact name, decoupled
        /// from the workspace name; when absent the default (the
        /// workspace's name) auto-disambiguates against the session
        /// roster.
        session_name: Option<String>,
        /// `-d`: do not make the new workspace the active one.
        detached: bool,
    },
    /// List every workspace, one `+N: name` line per workspace, the
    /// daemon's active one suffixed ` active`.
    ListWorkspaces {
        /// `-F`: one expansion per workspace instead of the fixed row, whose
        /// ` active` suffix a workspace name can imitate.
        format: Option<String>,
    },
    /// Make a workspace the daemon's active one; its previously active
    /// session resumes as the active session.
    SelectWorkspace {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
    },
    /// Move the displayed session (`switch-client -t <target>`, tmux's
    /// client-session switch over par-mux's one shared display): the
    /// target's session becomes its workspace's active session and that
    /// workspace the daemon's active one; a window or pane target also
    /// selects its window. Bare `switch-client` is a read-only query
    /// replying the displayed session's `$N`.
    SwitchClient {
        /// `-t`: a session, window, or pane (the window's session is the
        /// one displayed); absent = query.
        target: Option<AnyTarget>,
    },
    /// Rename a workspace (`rename-workspace -t +N <name>`).
    RenameWorkspace {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
        /// New name.
        name: String,
    },
    /// Set, toggle, or read a workspace's keep-one-tab respawn flag
    /// (`set-workspace-respawn -t +N [on|off|toggle]`): when on, the
    /// workspace's last pane restarts in place when its process exits
    /// instead of being held dead. Replies the resulting state (`on` /
    /// `off`); the bare form is a read-only query.
    SetWorkspaceRespawn {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
        /// `None` = query.
        change: Option<RespawnChange>,
    },
    /// Set or read a workspace's exit action (`set-exit-action -t +N
    /// [remove|hold|shell]`): what happens when a pane in it loses its
    /// child — `remove` runs the kill-pane cascade, `hold` keeps the
    /// pane dead for `respawn-pane`, `shell` respawns the user's shell
    /// in place. Replies the resulting effective value; the bare form is
    /// a read-only query.
    SetExitAction {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
        /// `None` = query.
        action: Option<crate::mux::config::ExitAction>,
    },
    /// Set or read a workspace's restore policy (`set-workspace-restore-
    /// policy -t +N [start-command|agent-resume|none]`): what a restart
    /// does with the workspace's panes — re-run their start commands,
    /// rebuild them through agent resume invocations (the default), or
    /// restore nothing in the workspace at all. Replies the resulting
    /// effective value; the bare form is a read-only query.
    SetWorkspaceRestorePolicy {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
        /// `None` = query.
        policy: Option<crate::mux::config::RestorePolicy>,
    },
    /// Kill a workspace and every session, window, and pane in it
    /// (`kill-workspace -t +N [-g]`). A repo workspace with open linked
    /// worktree workspaces is refused unless `-g` closes the whole group.
    KillWorkspace {
        /// Target workspace.
        workspace: Target<WorkspaceId>,
        /// `-g`: also close the linked worktree workspaces grouped under
        /// a repo workspace.
        group: bool,
    },
    /// `worktree-create -c <dir> -b <branch> [--base base] [-p path] [-s name]`:
    /// `git worktree add` a checkout of the branch, then open a workspace
    /// on it grouped under the repo's workspace (opened too when absent).
    WorktreeCreate {
        /// `-c`: a directory inside the repo (or one of its worktrees).
        repo_dir: String,
        /// `-b`: the branch to check out — created from `base` when no
        /// local branch has that name.
        branch: String,
        /// `--base`: the new branch's start point (default `HEAD`).
        base: Option<String>,
        /// `-p`: the checkout path (default
        /// `<parent>/<repo>-worktrees/<branch-slug>`).
        path: Option<String>,
        /// `-s`: the workspace name (default `<repo>/<branch>`).
        name: Option<String>,
        /// `-d`: open the workspace without focusing it.
        detached: bool,
    },
    /// `worktree-open -c <checkout> [-s name]`: focus the workspace
    /// already open on that checkout, or open one grouped under its
    /// repo's workspace.
    WorktreeOpen {
        /// `-c`: the checkout (a directory inside it is accepted).
        checkout: String,
        /// `-s`: the workspace name for a newly opened workspace.
        name: Option<String>,
    },
    /// `worktree-remove -t <workspace> [-f]`: `git worktree remove` the
    /// workspace's linked checkout and close the workspace. Refused for a
    /// dirty checkout or a pane with a running agent unless `-f`.
    WorktreeRemove {
        /// The linked worktree workspace.
        workspace: Target<WorkspaceId>,
        /// `-f`: remove despite a dirty checkout or a running agent.
        force: bool,
    },
    /// `list-worktrees`: one row per worktree-backed workspace.
    ListWorktrees,
    /// `save-layout <name>`: write the live tree to the named layout store.
    SaveLayout {
        /// The layout name (`[A-Za-z0-9._-]+`, validated daemon-side).
        name: String,
    },
    /// `load-layout [-f] <name>`: replace the live tree with a stored layout.
    LoadLayout {
        /// The layout name.
        name: String,
        /// `-f`: replace the tree even though it holds live panes.
        force: bool,
    },
    /// `list-layouts`: the stored layout names, one per line.
    ListLayouts,
    /// `kill-layout <name>`: delete a stored layout.
    KillLayout {
        /// The layout name.
        name: String,
    },
    /// Report the daemon's build stamp — the `version` wire form of
    /// [`crate::mux::build_stamp`]. Read-only, tree-free: it exists so a
    /// client can compare the daemon's core build against its own linked
    /// one and surface a stale daemon instead of silently missing fixes.
    Version,
    /// `doctor`: run the macOS responsible-process probe on the daemon
    /// itself and report the verdict — healthy (pane children inherit the
    /// responsible app's Local Network and TCC attribution) or tainted
    /// (the daemon is its own responsible process; see
    /// [`crate::mux::doctor`]). Read-only, tree-free, like `version`.
    Doctor,
    /// `show-notification [-b body] [--] <title>`: broadcast an ad-hoc
    /// `%notification` every attached render client delivers through its
    /// own `notify-delivery` channel (herdr's `notification show`).
    ShowNotification {
        /// The title (non-empty, capped at [`NOTIFICATION_TITLE_MAX`]).
        title: String,
        /// The body (empty when none; capped at [`NOTIFICATION_BODY_MAX`]).
        body: String,
    },
    /// Re-read the config file and apply what can be applied live. One
    /// reply line per setting: `applied: <name>` or `restart-required:
    /// <name>` (see [`crate::mux::config`] for the per-setting semantics).
    /// Mutates daemon state (the applied copies) without touching the
    /// tree, so it never triggers a state save.
    ReloadConfig,
    /// `show-options`: dump the daemon's applied settings, one
    /// `key=value` line per field (booleans as `on`/`off`) — the
    /// runtime-inspection half of the options pair.
    ShowOptions,
    /// `daemon-environment`: the daemon process's environment as one JSON
    /// line ([`decode_environment`]), for a `--restart` run in one of its
    /// panes. The values can be secrets: never log the reply.
    DaemonEnvironment,
    /// `set-option <key> <value>`: change one LIVE daemon setting.
    /// Supported keys are the live-appliable daemon booleans
    /// (`exit-empty`, `remain-on-exit`); everything else is
    /// restart-required and refused with that reason. The change is not
    /// persisted — `reload-config` re-reads the file and overwrites it.
    SetOption {
        /// The setting name (dash spelling, as `show-options` prints it).
        key: String,
        /// The new value: `on`/`off` (also `true`/`false`) for booleans.
        value: String,
    },
    /// Stage one client upload (`upload-begin <filename> <total-bytes>`):
    /// open a bounded spool file under the staging directory and reply
    /// the upload id the chunk/commit/abort verbs key on. The bytes never
    /// touch pane input — commit bracket-pastes the materialized file's
    /// PATH (see [`crate::mux::uploads`]).
    UploadBegin {
        /// The file's bare name (a path prefix is stripped daemon-side).
        filename: String,
        /// The byte total the chunks must land exactly.
        total_bytes: u64,
    },
    /// Append one chunk to a staged upload (`upload-chunk <id> <base64>`).
    /// The payload rides as one standard-alphabet base64 token. Any
    /// rejection (per-chunk cap, total cap, chunk-count cap, undecodable
    /// base64) aborts the upload and invalidates the id.
    UploadChunk {
        /// The id `upload-begin` replied.
        upload: u64,
        /// The chunk bytes, or the decode error. The error rides to
        /// dispatch instead of failing the parse, because aborting the
        /// upload needs the id the parser already read.
        data: Result<Vec<u8>, String>,
    },
    /// Materialize a staged upload and bracket-paste the file's PATH into
    /// a pane (`upload-commit <id> -t <pane>`). Consumes the upload; the
    /// reply body is the pasted path. Content command: never saves state.
    UploadCommit {
        /// The id `upload-begin` replied.
        upload: u64,
        /// Target pane (the same addressing every content verb uses).
        pane: Target<PaneId>,
        /// The 1-based (column, row) the file was dropped on.
        drop_cell: Option<(u16, u16)>,
    },
    /// Drop a staged upload and delete its spool file
    /// (`upload-abort <id>`).
    UploadAbort {
        /// The id `upload-begin` replied.
        upload: u64,
    },
}

impl MuxCommand {
    /// Whether dispatching this command mutates the tree or buffers — the
    /// persistence rule stated on the command type: a structural command
    /// saves the whole state after it lands (par-mux.md D3.3); a content or
    /// read-only command does not, its staleness window bounded by the next
    /// structural save and the clean-shutdown save.
    ///
    /// `refresh-client` is the one dual-mode command: with `-C WxH` it
    /// resizes a window (structural); without it, it only replays a screen.
    pub fn mutates(&self) -> bool {
        match self {
            MuxCommand::NewSession { .. }
            | MuxCommand::KillPane { .. }
            | MuxCommand::NewWindow { .. }
            | MuxCommand::SelectWindow { .. }
            | MuxCommand::KillWindow { .. }
            | MuxCommand::RenameWindow { .. }
            | MuxCommand::SplitWindow { .. }
            | MuxCommand::SelectPane { .. }
            | MuxCommand::ResizePane { .. }
            | MuxCommand::SwapPanes { .. }
            | MuxCommand::SelectLayout { .. }
            | MuxCommand::BreakPane { .. }
            | MuxCommand::JoinPane { .. }
            | MuxCommand::MoveWindow { .. }
            | MuxCommand::SwapWindows { .. }
            | MuxCommand::RespawnPane { .. }
            | MuxCommand::SetBuffer { .. }
            | MuxCommand::SetEnvironment { .. }
            | MuxCommand::RenameSession { .. }
            | MuxCommand::ClearHistory { .. }
            | MuxCommand::KillSession { .. }
            | MuxCommand::NewWorkspace { .. }
            | MuxCommand::SelectWorkspace { .. }
            | MuxCommand::RenameWorkspace { .. }
            | MuxCommand::KillWorkspace { .. }
            | MuxCommand::WorktreeCreate { .. }
            | MuxCommand::WorktreeOpen { .. }
            | MuxCommand::WorktreeRemove { .. }
            | MuxCommand::SaveLayout { .. }
            | MuxCommand::LoadLayout { .. }
            | MuxCommand::KillLayout { .. } => true,
            | MuxCommand::AgentStart { .. }
            | MuxCommand::AdoptPane { .. }
            | MuxCommand::ReportState { .. } => true,
            // The query form reads only.
            MuxCommand::SetWorkspaceRespawn { change, .. } => change.is_some(),
            MuxCommand::SetExitAction { action, .. } => action.is_some(),
            MuxCommand::SetWorkspaceRestorePolicy { policy, .. } => policy.is_some(),
            MuxCommand::RefreshClient { size, .. } => size.is_some(),
            // The query form reads only; a switch moves persisted pointers.
            MuxCommand::SwitchClient { target } => target.is_some(),
            MuxCommand::ListPanes { .. }
            | MuxCommand::ListAgents
            | MuxCommand::Events { .. }
            | MuxCommand::ListCommands { .. }
            | MuxCommand::ClientSnapshot { .. }
            | MuxCommand::ListWindows { .. }
            | MuxCommand::ListSessions { .. }
            | MuxCommand::ListWorkspaces { .. }
            | MuxCommand::ListWorktrees
            | MuxCommand::ListLayouts
            | MuxCommand::KillServer
            | MuxCommand::SendKeys { .. }
            | MuxCommand::CapturePane { .. }
            | MuxCommand::WaitOutput { .. }
            | MuxCommand::AgentPrompt { .. }
            | MuxCommand::AgentExplain { .. }
            | MuxCommand::PaneStream { .. }
            | MuxCommand::PaneTitle { .. }
            | MuxCommand::PaneInfo { .. }
            | MuxCommand::PaneExitedReplay
            | MuxCommand::WindowAddReplay { .. }
            | MuxCommand::ShowBuffer
            | MuxCommand::PasteBuffer { .. }
            | MuxCommand::SetClientColors { .. }
            | MuxCommand::SetClientCellBorders { .. }
            | MuxCommand::SetClientGraphics { .. }
            | MuxCommand::ShowNotification { .. }
            // Reload-config mutates the daemon's in-memory settings
            // copies, but nothing the persistence format carries — the
            // config file on disk is the durable record. Like
            // `set-client-colors` (which mutates pane terminals yet never
            // saves): no state save, ever.
            | MuxCommand::ReloadConfig
            // set-option is the same class: live settings only.
            | MuxCommand::SetOption { .. }
            | MuxCommand::UploadBegin { .. }
            | MuxCommand::UploadChunk { .. }
            | MuxCommand::UploadCommit { .. }
            | MuxCommand::UploadAbort { .. }
            | MuxCommand::ShowOptions
            | MuxCommand::DaemonEnvironment
            | MuxCommand::HasSession { .. }
            | MuxCommand::Version
            | MuxCommand::Doctor => false,
        }
    }
}

/// What a `wait-output` line must contain. Patterns are kept as text so
/// [`MuxCommand`] stays `Eq`; the parser has already proven a regex
/// compiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputPattern {
    /// `-m`: a literal substring.
    Substring(String),
    /// `-r`: a Rust `regex` pattern.
    Regex(String),
}

/// History lines `wait-output` searches above the screen when no `-S` is
/// given, so a marker printed and scrolled off within one PTY read still
/// matches (herdr searches its last 80 lines the same way).
pub const WAIT_OUTPUT_DEFAULT_HISTORY: i64 = 100;

/// The reply budget a client should give `line`'s command when it differs
/// from the client's default: `wait-output -T MS` replies after up to `MS`
/// (plus a grace for the reply to travel), and without `-T` it may block
/// for as long as the pane lives.
pub fn reply_timeout(line: &str) -> Option<std::time::Duration> {
    const GRACE: std::time::Duration = std::time::Duration::from_secs(5);
    const UNBOUNDED: std::time::Duration = std::time::Duration::from_secs(365 * 24 * 60 * 60);
    match parse_command(line) {
        Ok(MuxCommand::WaitOutput { timeout_ms, .. }) => Some(timeout_ms.map_or(UNBOUNDED, |ms| {
            std::time::Duration::from_millis(ms)
                .saturating_add(GRACE)
                .min(UNBOUNDED)
        })),
        // `git worktree add`/`remove` on a large repo (checkout, LFS
        // smudge) outlasts the default reply budget.
        Ok(MuxCommand::WorktreeCreate { .. } | MuxCommand::WorktreeRemove { .. }) => {
            Some(std::time::Duration::from_secs(600))
        }
        Ok(MuxCommand::AgentStart { timeout_ms, .. }) => Some(
            std::time::Duration::from_millis(timeout_ms.unwrap_or(AGENT_START_DEFAULT_TIMEOUT_MS))
                .saturating_add(GRACE),
        ),
        Ok(MuxCommand::AgentPrompt {
            wait: true,
            timeout_ms,
            ..
        }) => Some(timeout_ms.map_or(UNBOUNDED, |ms| {
            std::time::Duration::from_millis(ms)
                .saturating_add(GRACE)
                .min(UNBOUNDED)
        })),
        _ => None,
    }
}

/// One line from a client, classified by grammar: a line whose first
/// non-whitespace byte is `{` is a JSON hook report (see
/// [`crate::mux::hooks`]); anything else is a control command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A hook report, carried raw — the hook layer parses the JSON itself.
    Hook(String),
    /// A parsed control command.
    Control(MuxCommand),
}

/// Classify and parse one client line (see [`Line`]).
pub fn parse_line(line: &str) -> Result<Line, String> {
    if line.trim_start().starts_with('{') {
        Ok(Line::Hook(line.to_string()))
    } else {
        parse_command(line).map(Line::Control)
    }
}

/// cap: Columns a par-mux client may report or request for a window grid (`refresh-client -C`, `new-session -x`, `resize-pane -x`).
pub(crate) const MAX_CLIENT_COLS: u16 = 1000;
/// cap: Rows a par-mux client may report or request for a window grid (`refresh-client -C`, `new-session -y`, `resize-pane -y`).
pub(crate) const MAX_CLIENT_ROWS: u16 = 500;
/// cap: Pixels per cell axis a par-mux client may report (`refresh-client -p`).
pub(crate) const MAX_CELL_PIXELS: u16 = 512;

// Per-verb parsers (ARC-003): `COMMANDS` below names them; the shared
// `Args`/`LeadingFlags` grammar stays here.
mod agents;
mod buffers;
mod keys;
mod layouts;
mod panes;
mod sessions;
mod streams;
mod uploads;
mod windows;
mod worktrees;
pub(crate) use agents::valid_agent_kind;
use agents::*;
pub use agents::{AGENT_START_DEFAULT_TIMEOUT_MS, AGENT_START_MAX_TIMEOUT_MS};
use buffers::*;
pub use buffers::{NOTIFICATION_BODY_MAX, NOTIFICATION_TITLE_MAX};
use keys::*;
use layouts::*;
use panes::*;
use sessions::*;
pub(crate) use sessions::{validate_env_name, validate_env_size};
use streams::*;
use uploads::*;
use windows::*;
use worktrees::*;

/// One pre-split command line: the shared cursor every per-command parser
/// reads flags, targets, and payloads through.
///
/// Private by design — it is the grammar's internal shape, not part of the
/// [`MuxCommand`] contract callers consume.
#[derive(Clone, Copy)]
struct Args<'a> {
    /// The command name (the first whitespace-separated token).
    name: &'a str,
    /// The tokens after the name.
    args: &'a [&'a str],
    /// The raw, untrimmed line — `send-keys` re-slices its payload from it,
    /// because its quoting cannot survive the whitespace split.
    line: &'a str,
    /// The command's value-taking flags ([`Self::with_value_flags`]): the
    /// flag scans skip the word after each, so a value spelled like a flag
    /// (`worktree-remove -t -f`) is that value, not the flag. Empty for a
    /// command that has not declared its list.
    value_flags: &'static [&'static str],
}

impl<'a> Args<'a> {
    /// This line with `value_flags` declared as the command's value-taking
    /// flags (see [`Self::value_flags`]).
    fn with_value_flags(&self, value_flags: &'static [&'static str]) -> Args<'a> {
        Args {
            value_flags,
            ..*self
        }
    }

    /// The value following `flag`, when present — `None` both for an absent
    /// flag and for one with no following token. The value is its first
    /// whitespace-delimited token, verbatim.
    fn flag(&self, flag: &str) -> Option<String> {
        let (start, _, _) = self.flag_value_word(flag)?;
        self.line[start..]
            .split_whitespace()
            .next()
            .map(str::to_string)
    }

    /// [`Self::flag`] for a flag that takes a value: present with no
    /// following token is a usage error, never a silent default.
    fn valued_flag(&self, flag: &str) -> Result<Option<String>, String> {
        match self.flag(flag) {
            None if self.has_flag(flag) => Err(format!("{}: {flag} requires a value", self.name)),
            value => Ok(value),
        }
    }

    /// The shell word after the first word that IS `flag`, as
    /// `(start, end, unquoted)`. Words are read with [`next_shell_word`],
    /// so a `-t` inside another flag's quoted value (`-n 'a -t b'`) is
    /// part of that value, and the flag is compared against the word's
    /// raw bytes, so a quoted `'-t'` is a value rather than the flag.
    fn flag_value_word(&self, flag: &str) -> Option<(usize, usize, String)> {
        next_shell_word(self.line, self.flag_word_end(flag)?)
    }

    /// The end of the first shell word that IS `flag`, read as in
    /// [`Self::flag_value_word`]: a `flag` inside a quoted value, or
    /// quoted as a value, is not the flag. Each declared value flag
    /// ([`Self::value_flags`]) consumes the word after it, so `flag`
    /// spelled as another flag's value is not the flag either.
    fn flag_word_end(&self, flag: &str) -> Option<usize> {
        self.flag_word_ends(flag).next()
    }

    /// The end of every shell word that IS `flag`, in line order, under
    /// [`Self::flag_word_end`]'s rules — the repeatable-flag scan.
    fn flag_word_ends<'s>(&'s self, flag: &'s str) -> impl Iterator<Item = usize> + 's {
        let rest = self
            .line
            .trim_start()
            .strip_prefix(self.name)
            .unwrap_or_default();
        let mut pos = self.line.len() - rest.len();
        std::iter::from_fn(move || {
            while let Some((start, end, _)) = next_shell_word(self.line, pos) {
                pos = end;
                let raw = &self.line[start..end];
                if raw == flag {
                    return Some(end);
                }
                if self.value_flags.contains(&raw) {
                    if let Some((_, value_end, _)) = next_shell_word(self.line, pos) {
                        pos = value_end;
                    }
                }
            }
            None
        })
    }

    /// The value following `flag`, read as a shell word so a quoted value
    /// survives as one word.
    ///
    /// [`Self::flag`] takes only the first whitespace-delimited token of a
    /// value — for a target that is a typed `$N`/`@N`/`%N` id that is
    /// exactly right, but a NAME may legitimately contain spaces. A value
    /// that opens a quote is read as the whole shell word instead (the
    /// bounded quoting grammar `send-keys` payloads use), so
    /// `-s 'Par Mux Test'` yields `Par Mux Test` rather than `'Par`
    /// (par-term filed this against `new-session`: a spaced name silently
    /// created a session called `Par`).
    ///
    /// A value that does not open a quote keeps [`Self::flag`]'s verbatim
    /// result, so an unquoted name is byte-identical to what it parsed to
    /// before — a bare `a\b` stays `a\b` rather than becoming `ab`.
    ///
    /// An explicitly empty value (`-s ''`) is an error rather than a silent
    /// default: quoting is what makes it expressible at all, and tmux admits
    /// any session name except an empty one.
    fn quoted_flag(&self, flag: &str) -> Result<Option<String>, String> {
        match self.quoted_flag_allowing_empty(flag)? {
            // An empty name is reachable only through quoting, and `""` is
            // not a tmux name; a client that sent one has a bug worth
            // surfacing rather than defaulting away.
            Some(v) if v.is_empty() => {
                let what = if flag == "-c" { "directory" } else { "name" };
                Err(format!("{}: {flag} requires a non-empty {what}", self.name))
            }
            other => Ok(other),
        }
    }

    /// [`Self::quoted_flag`] without the non-empty guard: an explicitly
    /// quoted empty value survives as `Some("")`, the shape a CLEAR
    /// operation needs (`select-pane -T ''`, where empty is meaningful
    /// rather than a client bug).
    fn quoted_flag_allowing_empty(&self, flag: &str) -> Result<Option<String>, String> {
        let Some((start, end, word)) = self.flag_value_word(flag) else {
            // PT-022: a value flag with no following token is a usage
            // error, not a silent default — the PM-019 shape (`list-windows
            // -t` used to run untargeted, exit 0). An explicitly quoted
            // empty value still parses below.
            if self.has_flag(flag) {
                return Err(format!("{}: {flag} requires a value", self.name));
            }
            return Ok(None);
        };
        // Only a value that opens a quote is unquoted: a bare `a\b` is a
        // name containing a backslash, not an escape, and keeps the flat
        // token's bytes.
        let raw = &self.line[start..end];
        if raw.starts_with('\'') || raw.starts_with('"') {
            Ok(Some(word))
        } else {
            Ok(self.line[start..]
                .split_whitespace()
                .next()
                .map(str::to_string))
        }
    }

    /// Every value following `flag`, in order, unquoted as shell words so
    /// a quoted value survives as one word — the repeatable-flag form
    /// (`-e A=1 -e 'B=two words'`). The flag words are found as in
    /// [`Self::flag_word_end`], so a quoted `'-e'` value is not the flag.
    fn quoted_values(&self, flag: &str) -> Vec<String> {
        self.flag_word_ends(flag)
            .filter_map(|end| next_shell_word(self.line, end).map(|(_, _, word)| word))
            .collect()
    }

    /// Presence check for valueless flags (`-h`, `-R`, …) — [`Self::flag`]
    /// cannot distinguish "absent" from "present with no following token".
    /// Words are read as in [`Self::flag_value_word`], so a `-f` inside
    /// another flag's quoted value (`-t 'x -f y'`) or quoted as that value
    /// (`-t '-f'`) is not the flag.
    fn has_flag(&self, flag: &str) -> bool {
        self.flag_word_end(flag).is_some()
    }

    /// A target flag's value: a typed `%N`/`@N`/`$N` id or a name (see
    /// [`Target`]), read through [`Self::quoted_flag`] so a name may
    /// contain spaces. The value is classified, not resolved — the
    /// daemon-side tree does the name matching.
    fn pane(&self, flag_name: &str) -> Result<Target<PaneId>, String> {
        let raw = self
            .quoted_flag(flag_name)?
            .ok_or_else(|| format!("{} requires {flag_name}", self.name))?;
        Target::parse(&raw).map_err(|_| format!("invalid pane target: {raw}"))
    }

    /// [`Self::pane`] for window targets.
    fn window(&self, flag_name: &str) -> Result<Target<WindowId>, String> {
        let raw = self
            .quoted_flag(flag_name)?
            .ok_or_else(|| format!("{} requires {flag_name}", self.name))?;
        Target::parse(&raw).map_err(|_| format!("invalid window target: {raw}"))
    }

    /// [`Self::pane`] for session targets, flag-optional as before.
    fn session(&self, flag_name: &str) -> Result<Option<Target<SessionId>>, String> {
        match self.quoted_flag(flag_name)? {
            Some(raw) => Ok(Some(
                Target::parse(&raw).map_err(|_| format!("invalid session target: {raw}"))?,
            )),
            None => Ok(None),
        }
    }

    /// [`Self::pane`] for a target of any object kind — the
    /// `split-window`/`new-window` shape (tmux accepts `$`/`@`/`%` targets
    /// on both). The sigil picks the id kind; a bare value stays a name
    /// with the command's own kind. `label` names that kind for the
    /// malformed-id error, matching the single-kind helpers' wording.
    fn any_target_opt(&self, flag_name: &str, label: &str) -> Result<Option<AnyTarget>, String> {
        match self.quoted_flag(flag_name)? {
            Some(raw) => Ok(Some(
                AnyTarget::parse(&raw).map_err(|_| format!("invalid {label} target: {raw}"))?,
            )),
            None => Ok(None),
        }
    }

    /// The flag-required form of [`Self::any_target_opt`].
    fn any_target(&self, flag_name: &str, label: &str) -> Result<AnyTarget, String> {
        self.any_target_opt(flag_name, label)?
            .ok_or_else(|| format!("{} requires {flag_name}", self.name))
    }

    /// [`Self::pane`] for workspace targets: a `+N`-sigiled value parses
    /// as the typed id, anything else is a name.
    fn workspace(&self, flag_name: &str) -> Result<Target<WorkspaceId>, String> {
        self.workspace_opt(flag_name)?
            .ok_or_else(|| format!("{} requires {flag_name}", self.name))
    }

    /// The flag-optional form of [`Self::workspace`].
    fn workspace_opt(&self, flag_name: &str) -> Result<Option<Target<WorkspaceId>>, String> {
        match self.quoted_flag(flag_name)? {
            Some(raw) => Ok(Some(
                Target::parse(&raw).map_err(|_| format!("invalid workspace target: {raw}"))?,
            )),
            None => Ok(None),
        }
    }

    /// The trailing start command a create command carries (tmux's
    /// positional form): the RAW remainder of the line from the first
    /// word that is neither a flag nor a flag's value, quoting and
    /// whitespace intact — the same contract `respawn-pane`'s tail has.
    /// A tail that is exactly one quoted shell word carries that one
    /// level of quotes stripped ([`unquote_lone_quoted_word`]), so
    /// `'sleep 60'` runs `sleep 60` the way tmux's shell-split argv
    /// would; anything else rides raw.
    /// Words in `value_flags` consume their following word; words in
    /// `reject_flags` fail loudly (a flag this daemon ignores must not be
    /// silently dropped), each with its pointer text appended. Everything after a bare `--` is the command
    /// (the `--` itself is not part of it).
    ///
    /// Also returns this line cut where the flags end (at the `--` or the
    /// command's first word). The command's own flags must be read through
    /// that view: every other helper scans the whole line, and would take
    /// `sh -c 'echo hi'`'s `-c` as the start directory.
    fn start_command(
        &self,
        value_flags: &'static [&'static str],
        reject_flags: &[(&str, &str)],
    ) -> Result<(Option<String>, Args<'a>), String> {
        let rest = self
            .line
            .trim_start()
            .strip_prefix(self.name)
            .unwrap_or_default();
        let mut pos = self.line.len() - rest.len();
        let mut after_dashes = false;
        let mut flags_end = None;
        while let Some((start, end, word)) = next_shell_word(self.line, pos) {
            if !after_dashes && word == "--" {
                after_dashes = true;
                flags_end = Some(start);
                pos = end;
                continue;
            }
            if after_dashes || !(word.len() > 1 && word.starts_with('-')) {
                let tail = self.line[start..].trim_end();
                let flags = self
                    .bounded(flags_end.unwrap_or(start))
                    .with_value_flags(value_flags);
                return Ok((
                    (!tail.is_empty()).then(|| unquote_lone_quoted_word(tail)),
                    flags,
                ));
            }
            if let Some((rejected, pointer)) = reject_flags.iter().find(|(flag, _)| *flag == word) {
                return Err(format!(
                    "{}: the {rejected} flag is not supported here{pointer}",
                    self.name
                ));
            }
            pos = end;
            if value_flags.contains(&word.as_str()) {
                match next_shell_word(self.line, pos) {
                    Some((_, value_end, _)) => pos = value_end,
                    // PM-019: a value-taking flag at end of line is a
                    // usage error, not a silent default (an empty $VAR in
                    // `-s $NAME` used to create an auto-named session and
                    // the flag read as absent).
                    None => {
                        return Err(format!(
                            "{}: {flag} requires a value",
                            self.name,
                            flag = word
                        ));
                    }
                }
            }
        }
        Ok((
            None,
            self.bounded(flags_end.unwrap_or(self.line.len()))
                .with_value_flags(value_flags),
        ))
    }

    /// This line cut at byte `end`, which must be the start of a shell
    /// word, so the whitespace tokens before it are whole.
    fn bounded(&self, end: usize) -> Args<'a> {
        let line = &self.line[..end];
        let tokens = line.split_whitespace().count().saturating_sub(1);
        Args {
            name: self.name,
            args: &self.args[..tokens.min(self.args.len())],
            line,
            value_flags: self.value_flags,
        }
    }

    /// A positive single-dimension size flag (`-x 120`, `-y 40`) in
    /// `1..=max` — the same ceiling as [`Self::size_pair`], so neither
    /// path can ask for a grid big enough to abort the daemon on
    /// allocation.
    fn size(&self, flag_name: &str, max: u16) -> Result<Option<u16>, String> {
        parse_size_flag(&self.valued_flag(flag_name)?, flag_name, self.name, max)
    }

    /// A `WxH` size-pair flag (`-C 120x40`) — the renderer-report form —
    /// with each axis in `1..=max` (QA-182: an unbounded grid report can
    /// abort the daemon on allocation).
    fn size_pair(&self, flag_name: &str, max: (u16, u16)) -> Result<Option<(u16, u16)>, String> {
        let Some(raw) = self.valued_flag(flag_name)? else {
            return Ok(None);
        };
        let (width, height) = raw
            .split_once('x')
            .ok_or_else(|| format!("{}: {flag_name} expects WxH, got: {raw}", self.name))?;
        let dims @ (width, height) = (
            width
                .parse::<u16>()
                .map_err(|_| format!("{}: invalid {flag_name} size: {raw}", self.name))?,
            height
                .parse::<u16>()
                .map_err(|_| format!("{}: invalid {flag_name} size: {raw}", self.name))?,
        );
        if width == 0 || height == 0 {
            return Err(format!(
                "{}: {flag_name} size must be positive: {raw}",
                self.name
            ));
        }
        if width > max.0 || height > max.1 {
            return Err(format!(
                "{}: {flag_name} size exceeds {}x{}: {raw}",
                self.name, max.0, max.1
            ));
        }
        Ok(Some(dims))
    }
}

/// One flag a command accepts ahead of its free-text tail (SEC-126).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeadingFlag {
    /// Presence only (`-k`).
    Bare(&'static str),
    /// Exactly one value word (`-t v`); a second occurrence is an error.
    Valued(&'static str),
}

impl LeadingFlag {
    fn name(self) -> &'static str {
        match self {
            Self::Bare(n) | Self::Valued(n) => n,
        }
    }
}

/// The flags that lead a line, and the raw text after them.
#[derive(Debug, Default, PartialEq, Eq)]
struct LeadingFlags<'a> {
    /// Flags in line order; values unquoted by the [`shell_split`] grammar.
    flags: Vec<(&'static str, Option<String>)>,
    /// Raw slice after the last flag (or after `--`), leading whitespace
    /// dropped and trailing whitespace trimmed; empty when nothing follows.
    tail: &'a str,
}

impl LeadingFlags<'_> {
    /// The last value given for `flag`.
    fn value(&self, flag: &str) -> Option<&str> {
        self.flags
            .iter()
            .rev()
            .find(|(f, _)| *f == flag)
            .and_then(|(_, v)| v.as_deref())
    }

    /// Whether `flag` appeared.
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|(f, _)| *f == flag)
    }
}

/// The next shell word of `s` at or after byte `from`: its raw byte range
/// and its unquoted text, under exactly [`shell_split`]'s rules (`'…'` and
/// `"…"` literal, `\` escapes the next char, unquoted Unicode whitespace
/// separates). `None` when only whitespace remains. Every index comes from
/// `char_indices`, so the range always lies on char boundaries.
/// PM-034: whether the line's quotes balance under the shared grammar
/// (`'…'` / `"…"`, `\` escaping the next character outside quotes, the
/// `'\''` idiom). `Some(quote)` while inside that quote's region.
fn shell_quotes_balanced(line: &str) -> Result<(), String> {
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote.is_none() => {
                chars.next();
            }
            '\'' | '"' if quote.is_none() => quote = Some(c),
            c if quote == Some(c) => quote = None,
            _ => {}
        }
    }
    if quote.is_some() {
        Err("unterminated quote".to_string())
    } else {
        Ok(())
    }
}

/// The byte offset where a command's raw rest-of-line tail begins, or
/// None when the command has no raw tail (the whole line is grammar).
/// Raw tails are data, not grammar — their quotes are literal (a window
/// name `it's docs`, a respawn shell line, a notification title) — so the
/// PM-034 balance gate judges only the head. The walks mirror the three
/// raw-tail parsers exactly: rename-window's all-words `-t`-value scan
/// and `split_leading_flags`'s `--`/flag walk for the other two. A tail
/// the parser would not find (no `-t`, flags running to end of line)
/// leaves the whole line gated, same as before.
fn raw_tail_start(name: &str, line: &str) -> Option<usize> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix(name)?;
    let mut pos = line.len() - rest.len();
    match name {
        "rename-window" => {
            while let Some((_, end, word)) = next_shell_word(line, pos) {
                pos = end;
                if word == "-t" {
                    return next_shell_word(line, pos).map(|(_, value_end, _)| value_end);
                }
            }
            None
        }
        "respawn-pane" | "show-notification" => {
            let (valued, bare): (&[&str], &[&str]) = if name == "respawn-pane" {
                (&["-t", "-c"], &["-k"])
            } else {
                (&["-b"], &[])
            };
            while let Some((start, end, word)) = next_shell_word(line, pos) {
                if word == "--" {
                    return Some(end);
                }
                if valued.contains(&word.as_str()) {
                    pos = next_shell_word(line, end).map_or(end, |(_, value_end, _)| value_end);
                } else if bare.contains(&word.as_str()) {
                    pos = end;
                } else {
                    return Some(start);
                }
            }
            None
        }
        _ => None,
    }
}

fn next_shell_word(s: &str, from: usize) -> Option<(usize, usize, String)> {
    let mut chars = s[from..]
        .char_indices()
        .map(|(i, c)| (from + i, c))
        .peekable();
    while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
    let (start, _) = *chars.peek()?;
    let mut end = s.len();
    let mut word = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '\'' | '"' => {
                for (_, inner) in chars.by_ref() {
                    if inner == c {
                        break;
                    }
                    word.push(inner);
                }
            }
            '\\' => {
                if let Some((_, escaped)) = chars.next() {
                    word.push(escaped);
                }
            }
            c if c.is_whitespace() => {
                end = i;
                break;
            }
            c => word.push(c),
        }
    }
    Some((start, end, word))
}

/// A raw tail that is exactly one quoted shell word, with that one level
/// of quotes stripped (`'sleep 60'` → `sleep 60`); any other tail keeps
/// its raw bytes. This is the grouping rule `agent-prompt`'s text and
/// `show-notification`'s title already apply, shared with the create
/// commands' start tails and `respawn-pane`'s command so quoting a tail
/// groups it like tmux's argv instead of riding the quotes into `sh -c`
/// as one unrunnable word.
fn unquote_lone_quoted_word(tail: &str) -> String {
    match next_shell_word(tail, 0) {
        Some((0, end, word)) if end == tail.len() && tail.starts_with(['\'', '"']) => word,
        _ => tail.to_string(),
    }
}

/// Split `line` into the flags that lead it and the raw text after them
/// (SEC-126), with getopt semantics: flags are read only until the first
/// non-flag word or `--`, so a `-k`/`-c` inside a command belongs to the
/// command. The tail is a raw slice, not a rejoined token list, so its
/// quoting and whitespace reach the pane's shell unchanged.
///
/// An unknown `-x` word before the tail is an error (a command starting
/// with `-` must follow `--`), as is a missing value or a repeated
/// [`LeadingFlag::Valued`] flag. Combined flags (`-kt`) are not supported.
fn split_leading_flags<'a>(
    line: &'a str,
    name: &str,
    spec: &[LeadingFlag],
) -> Result<LeadingFlags<'a>, String> {
    // trim_start first: the name may sit behind leading whitespace (the
    // fuzz-found `parse_send_keys` panic).
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix(name)
        .ok_or_else(|| format!("{name}: malformed command line"))?;
    let base = line.len() - rest.len();
    let mut lead = LeadingFlags::default();
    let mut pos = base;
    while let Some((start, end, _)) = next_shell_word(line, pos) {
        // Raw bytes, as in `Args::flag_word_end`: a quoted `'-u'` or `'--'`
        // is a word of the tail, not a flag.
        let word = &line[start..end];
        if word == "--" {
            lead.tail = line[end..].trim();
            return Ok(lead);
        }
        match spec.iter().copied().find(|f| f.name() == word) {
            Some(LeadingFlag::Bare(flag)) => {
                lead.flags.push((flag, None));
                pos = end;
            }
            Some(LeadingFlag::Valued(flag)) => {
                if lead.has(flag) {
                    return Err(format!("{name}: duplicate {flag}"));
                }
                let (value_start, value_end, unquoted) = next_shell_word(line, end)
                    .ok_or_else(|| format!("{name}: {flag} requires a value"))?;
                // Same rule as `Args::quoted_flag`: only a value that opens
                // a quote is unquoted, so a bare `C:\Users\me` or `a\b`
                // stays byte-for-byte.
                let raw = &line[value_start..value_end];
                let value = if raw.starts_with(['\'', '"']) {
                    unquoted
                } else {
                    raw.to_string()
                };
                lead.flags.push((flag, Some(value)));
                pos = value_end;
            }
            None if word.len() > 1 && word.starts_with('-') => {
                return Err(format!("{name}: unknown flag {word}"));
            }
            None => {
                lead.tail = line[start..].trim_end();
                return Ok(lead);
            }
        }
    }
    Ok(lead)
}

/// Split a payload into shell-style words: single- or double-quoted regions
/// contribute their literal content, a backslash outside quotes escapes the
/// next character, and unquoted whitespace separates words.
///
/// This is the bounded grammar par-term's senders actually emit (the `'\''`
/// idiom for embedded quotes); it is not a full shell parser and does not
/// interpolate anything.
pub(crate) fn shell_split(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut have_token = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                have_token = true;
                let quote = c;
                for inner in chars.by_ref() {
                    if inner == quote {
                        break;
                    }
                    current.push(inner);
                }
            }
            '\\' => {
                have_token = true;
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            c if c.is_whitespace() => {
                if have_token {
                    tokens.push(std::mem::take(&mut current));
                    have_token = false;
                }
            }
            c => {
                have_token = true;
                current.push(c);
            }
        }
    }
    if have_token {
        tokens.push(current);
    }
    tokens
}

/// Parse a positive-size flag value (`-x 120`, `-y 40`, `-C 120x40`) into
/// one dimension or a WxH pair.
///
/// `None` flag means `None` value (the flag is absent); a present flag with
/// a missing or malformed value is an error, as is zero — tmux panes are
/// always at least one cell — and so is a value over `max`.
fn parse_size_flag(
    raw: &Option<String>,
    flag_name: &str,
    command: &str,
    max: u16,
) -> Result<Option<u16>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let parsed: u16 = raw
        .parse()
        .map_err(|_| format!("{command}: invalid {flag_name} size: {raw}"))?;
    if parsed == 0 {
        return Err(format!(
            "{command}: {flag_name} size must be positive: {raw}"
        ));
    }
    if parsed > max {
        return Err(format!("{command}: {flag_name} size exceeds {max}: {raw}"));
    }
    Ok(Some(parsed))
}

/// One per-command parser, dispatched by name from the [`COMMANDS`] table.
type CommandParser = fn(&Args<'_>) -> Result<MuxCommand, String>;

/// The command table (ARC-094b): every command's wire name, parser, and —
/// third column — the feature tokens `list-commands` (ENH-037) reports for
/// it, so a command's parser and its advertised metadata live on one
/// declarative row instead of parallel lists. Feature grammar: tokens are
/// `[a-z0-9-]+`; a client must ignore unknown tokens and lines, and a daemon
/// never removes a token without a CHANGELOG "Removed" entry. Adding a tmux
/// command is one `parse_<cmd>` function plus one row here.
const COMMANDS: &[(&str, CommandParser, &[&str])] = &[
    ("new-session", parse_new_session, &["workspace", "detached"]),
    ("new-workspace", parse_new_workspace, &["detached"]),
    ("list-workspaces", parse_list_workspaces, &["format"]),
    ("select-workspace", parse_select_workspace, &[]),
    ("switch-client", parse_switch_client, &[]),
    ("rename-workspace", parse_rename_workspace, &[]),
    ("kill-workspace", parse_kill_workspace, &["group"]),
    ("set-workspace-respawn", parse_set_workspace_respawn, &[]),
    ("set-exit-action", parse_set_exit_action, &[]),
    (
        "set-workspace-restore-policy",
        parse_set_workspace_restore_policy,
        &[],
    ),
    ("list-panes", parse_list_panes, &["targeted", "format"]),
    ("list-agents", parse_list_agents, &[]),
    ("report-state", parse_report_state, &[]),
    ("events", parse_events, &["since"]),
    ("list-commands", parse_list_commands, &["schema"]),
    ("client-snapshot", parse_client_snapshot, &["v1"]),
    ("kill-pane", parse_kill_pane, &[]),
    (
        "refresh-client",
        parse_refresh_client,
        &["cell-pixels", "chrome", "divider", "history", "tui"],
    ),
    ("send-keys", parse_send_keys, &[]),
    ("new-window", parse_new_window, &["detached", "transient"]),
    ("select-window", parse_select_window, &[]),
    ("kill-window", parse_kill_window, &[]),
    ("rename-window", parse_rename_window, &[]),
    (
        "list-windows",
        parse_list_windows,
        &["targeted", "all", "format"],
    ),
    (
        "list-sessions",
        parse_list_sessions,
        &["workspace", "format"],
    ),
    ("has-session", parse_has_session, &[]),
    ("show-options", parse_show_options, &[]),
    ("daemon-environment", parse_daemon_environment, &[]),
    ("set-option", parse_set_option, &[]),
    ("kill-server", parse_kill_server, &[]),
    ("rename-session", parse_rename_session, &[]),
    ("kill-session", parse_kill_session, &[]),
    (
        "split-window",
        parse_split_window,
        &["before", "start-dir", "detached"],
    ),
    ("select-pane", parse_select_pane, &[]),
    ("pane-title", parse_pane_title, &[]),
    ("pane-info", parse_pane_info, &["cmd", "viewer-status"]),
    ("pane-exited-replay", parse_pane_exited_replay, &[]),
    ("window-add-replay", parse_window_add_replay, &[]),
    ("clear-history", parse_clear_history, &[]),
    ("resize-pane", parse_resize_pane, &["zoom", "absolute"]),
    ("swap-pane", parse_swap_pane, &[]),
    ("select-layout", parse_select_layout, &[]),
    ("break-pane", parse_break_pane, &[]),
    ("join-pane", parse_join_pane, &[]),
    ("move-window", parse_move_window, &[]),
    ("swap-window", parse_swap_windows, &[]),
    ("respawn-pane", parse_respawn_pane, &["kill", "start-dir"]),
    ("capture-pane", parse_capture_pane, &["escape"]),
    ("wait-output", parse_wait_output, &["match", "regex"]),
    ("agent-start", parse_agent_start, &[]),
    ("agent-prompt", parse_agent_prompt, &["wait", "until"]),
    ("agent-explain", parse_agent_explain, &[]),
    ("adopt-pane", parse_adopt_pane, &[]),
    ("set-buffer", parse_set_buffer, &[]),
    (
        "set-client-cell-borders",
        parse_set_client_cell_borders,
        &["features"],
    ),
    ("set-client-colors", parse_set_client_colors, &[]),
    ("set-client-graphics", parse_set_client_graphics, &[]),
    ("set-environment", parse_set_environment, &[]),
    ("show-buffer", parse_show_buffer, &[]),
    ("paste-buffer", parse_paste_buffer, &[]),
    ("upload-begin", parse_upload_begin, &[]),
    ("upload-chunk", parse_upload_chunk, &["base64"]),
    (
        "upload-commit",
        parse_upload_commit,
        &["targeted", "drop-cell"],
    ),
    ("upload-abort", parse_upload_abort, &[]),
    ("version", parse_version, &[]),
    ("doctor", parse_doctor, &[]),
    ("reload-config", parse_reload_config, &[]),
    ("show-notification", parse_show_notification, &[]),
    ("worktree-create", parse_worktree_create, &["detached"]),
    ("worktree-open", parse_worktree_open, &[]),
    ("worktree-remove", parse_worktree_remove, &["force"]),
    ("list-worktrees", parse_list_worktrees, &[]),
    ("save-layout", parse_save_layout, &[]),
    ("load-layout", parse_load_layout, &["force"]),
    ("list-layouts", parse_list_layouts, &[]),
    ("kill-layout", parse_kill_layout, &[]),
    ("observe-pane", parse_observe_pane, &[]),
    ("control-pane", parse_control_pane, &[]),
];

fn parse_daemon_environment(a: &Args<'_>) -> Result<MuxCommand, String> {
    match a.line.split_whitespace().count() {
        1 => Ok(MuxCommand::DaemonEnvironment),
        _ => Err(format!("{} takes no arguments", a.name)),
    }
}

/// The `daemon-environment` reply: a JSON array of `[name, value]` pairs, both
/// base64 because neither has to be text.
pub(crate) fn encode_environment(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> String {
    use base64::Engine as _;
    let encode = |text: std::ffi::OsString| {
        base64::engine::general_purpose::STANDARD.encode(text.as_encoded_bytes())
    };
    let pairs: Vec<[String; 2]> = vars
        .map(|(name, value)| [encode(name), encode(value)])
        .collect();
    serde_json::to_string(&pairs).unwrap_or_default()
}

/// The reverse of the `daemon-environment` reply, `None` when `text` is not one.
#[cfg(unix)]
pub fn decode_environment(text: &str) -> Option<Vec<(std::ffi::OsString, std::ffi::OsString)>> {
    use base64::Engine as _;
    use std::os::unix::ffi::OsStringExt as _;
    let decode = |text: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .ok()
            .map(std::ffi::OsString::from_vec)
    };
    let pairs: Vec<[String; 2]> = serde_json::from_str(text).ok()?;
    pairs
        .iter()
        .map(|[name, value]| Some((decode(name)?, decode(value)?)))
        .collect()
}

/// Whether `name` spells a control command this daemon parses — the
/// wire half of the CLI's bare-NAME collision guard (a daemon literally
/// named `list-sessions` is almost certainly a typo'd invocation).
pub fn is_command_name(name: &str) -> bool {
    COMMANDS.iter().any(|(known, _, _)| *known == name)
}

/// Sorted control verb names from the parser's registry, for CLI help.
pub fn command_names() -> Vec<&'static str> {
    let mut names: Vec<_> = COMMANDS.iter().map(|(name, _, _)| *name).collect();
    names.sort_unstable();
    names
}

/// The `list-commands` reply body (ENH-037): one `name [feature …]` line
/// per [`COMMANDS`] row, sorted by name, plus one daemon-level trailing
/// line announcing that registration replays held state. The `features`
/// line has no `%` prefix and `features` is not a command name, so neither
/// line can be mistaken for a command row by a reader classifying by grammar.
pub(crate) fn list_commands_body() -> String {
    let mut lines: Vec<String> = COMMANDS
        .iter()
        .map(|(name, _, features)| {
            if features.is_empty() {
                (*name).to_string()
            } else {
                format!("{name} {}", features.join(" "))
            }
        })
        .collect();
    lines.sort();
    lines.push("features replay-held-state window-add-replay".to_string());
    lines.join("\n")
}

/// The versioned JSON command schema (`{"version": 1, …}`): every
/// `COMMANDS` row's name and feature tokens plus its documented flags and
/// synopsis. GENERATED by `make mux-schema` from this table and the MUX.md
/// Command Reference; `make mux-schema-check` fails when it drifts. Served
/// by `list-commands -J` and `par-mux --print-schema`.
pub const COMMAND_SCHEMA_JSON: &str = include_str!("../../../schema/par-mux-commands.json");

/// Parse one command line from a client.
///
/// Deliberately minimal: whitespace-split with a per-command flag scan —
/// each verb declares the flags that take a value, and everything after a
/// bare `--` (or the first non-flag word) is that command's own tail.
/// tmux's real argument grammar (full option tables, command sequences) is
/// not a goal here, and pretending to implement it would hide that.
///
/// Quoting is honored in a fixed set of places, all of them values that may
/// legitimately contain a space, and all sharing the one bounded grammar in
/// `shell_split` (single or double quotes, backslash escapes outside
/// quotes, the `'\''` close-escape-reopen idiom; no interpolation):
/// - the `send-keys` payload (see `parse_send_keys_payload`), because key
///   names, `-l` and `-H` cannot survive a whitespace split;
/// - `new-session -s NAME` and `new-window -n NAME` (see
///   `Args::quoted_flag`) — tmux admits any non-empty session or window
///   name, spaces included;
/// - environment values: `new-session -e NAME=VALUE` (see
///   `Args::quoted_values`) and the `set-environment` words;
/// - the `set-buffer` payload (see `parse_set_buffer`), because a
///   clipboard copy may contain spaces, quotes and newlines — with `-H`
///   as the hex escape hatch for anything the line-delimited wire cannot
///   carry.
///
/// Every other flag stays whitespace-split where values cannot contain
/// whitespace. `-t`/`-s` targets are the exception that now joins the
/// quoted set (see `Args::pane`): a target is a typed `$N`/`@N`/`%N`
/// id OR a name — pane user title, window name, session name — resolved
/// daemon-side against the tree, and a name may contain spaces, so it is
/// read through `Args::quoted_flag`. `send-keys` alone keeps a
/// single-token target (see `parse_send_keys`), quoted alongside the
/// payload it would collide with.
///
/// Two commands take trailing free text. `respawn-pane` reads its flags
/// only up to the first command word or `--` and passes the raw rest of
/// the line to the pane's shell, quoting and whitespace intact (see
/// `split_leading_flags`). `rename-window` joins the words after `-t`'s
/// value (and an optional `--`) with single spaces.
pub fn parse_command(line: &str) -> Result<MuxCommand, String> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    let Some((name, args)) = parts.split_first() else {
        return Err("empty command".to_string());
    };
    // PM-034: a quoting slip must not silently close at end of line — an
    // open quote used to swallow the following flags into the name (a
    // name 'proj -c /tmp' at rc 0 instead of a cwd). The grammar closes
    // every quote it opens — but only where quotes ARE grammar. The raw
    // rest-of-line tails (rename-window's name, respawn-pane's shell
    // line, show-notification's title) are data: their clients send raw
    // text and their quotes are literal, so a name like `it's docs` is
    // ordinary (the 0.100.0 gap par-term's pin bump found; PM-034's gate
    // refused every one of them as "unterminated quote"). The gate
    // judges the grammar head only, where the raw-tail parsers stop
    // reading flags — an unclosed quote there still refuses, and the
    // exotic `-t`-after-name shape stays gated exactly as before.
    let gate = raw_tail_start(name, line).map_or(line, |end| &line[..end]);
    shell_quotes_balanced(gate)?;
    let a = Args {
        name,
        args,
        line,
        value_flags: &[],
    };
    let (_, parse, _) = COMMANDS
        .iter()
        .find(|(known, _, _)| known == name)
        .ok_or_else(|| {
            format!(
                "unknown command: {} — see `par-mux --cmd help` for valid verbs",
                bounded_echo(name)
            )
        })?;
    parse(&a)
}

/// The unknown verb echoed for the error body, bounded (PM-038): a misfed
/// line used to be echoed whole, so a 1 MiB request cost a 1 MiB reply in
/// whatever agent context captured it. The first 120 bytes (char-aligned)
/// plus the full byte length name the bad value without a megabyte dump.
fn bounded_echo(name: &str) -> String {
    const LIMIT: usize = 120;
    if name.len() <= LIMIT {
        return name.to_string();
    }
    let mut end = LIMIT;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes total)", &name[..end], name.len())
}

// Unit tests live outside the src tree (QA-003); `#[path]` keeps them in
// this crate's `cfg(test)` build with the module path and test names
// unchanged. The `tests/unit/` subdirectory is not auto-discovered by
// cargo, so the file is not an integration target.
#[cfg(test)]
#[path = "../../../tests/unit/command_tests.rs"]
mod tests;

#[cfg(test)]
mod value_flag_tests {
    use super::parse_command;

    /// An unset shell variable at the end of a line must not read as an
    /// omitted flag: `report-state -s $STATE` would report idle.
    #[test]
    fn a_value_flag_with_no_value_is_a_usage_error() {
        for (line, flag) in [
            ("capture-pane -t %0 -S", "-S"),
            ("capture-pane -t %0 -E", "-E"),
            ("report-state -t %0 -s", "-s"),
            ("events --since", "--since"),
            ("refresh-client -C", "-C"),
            ("refresh-client -p", "-p"),
            ("refresh-client -I", "-I"),
            ("set-client-colors -b", "-b"),
            ("set-client-colors -f", "-f"),
        ] {
            let err = parse_command(line).expect_err(line);
            assert!(
                err.to_string()
                    .contains(&format!("{flag} requires a value")),
                "{line}: {err}"
            );
        }
    }
}

#[cfg(test)]
mod stored_name_tests {
    use super::parse_command;

    /// The name guard sees what gets stored: stripped of controls, a name may
    /// be empty or spelled like an id, and neither can be addressed.
    #[test]
    fn a_name_that_would_be_stored_empty_or_as_an_id_is_refused() {
        for line in [
            "rename-session -t $0 \"\"",
            "rename-workspace -t +0 \"\"",
            "rename-session -t $0 '\u{1}'",
            "new-session -s '$\u{1}5'",
            "new-session -s '\u{1}'",
            "new-workspace -n '+\u{1}0'",
            "rename-workspace -t +0 '$\u{1}5'",
        ] {
            assert!(parse_command(line).is_err(), "{line:?}");
        }
    }
}
