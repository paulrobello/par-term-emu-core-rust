//! The Phase B attach pane renderer: per-pane core emulators mapped onto a
//! ratatui [`Buffer`], damage-diffed at frame cadence.
//!
//! One [`par_term_emu_core::terminal::Terminal`] instance per visible pane is fed the
//! pane's `refresh-client` replay and `%output` bytes — the same bytes a
//! passthrough client forwards to the host terminal — so each pane's grid
//! is exactly what the daemon's pane emulator holds (capture-pane ground
//! truth). [`PaneRenderer::render_frame`] paints every pane's grid into
//! its layout rect of a full-window ratatui `Buffer`, draws the dividers
//! on top, and returns the cell diff against the previous frame — the
//! caller flushes only those cells, and a whole output flood between two
//! frames collapses into one diff.

use crate::mux::attach::input::Token;
use crate::mux::attach::layout::PaneRect;
use crate::mux::attach::status;
use crate::mux::attach::targets::{cascade_landing, session_active_window};
use crate::mux::attach::{layout, HelpRow};
use crate::mux::client::Reply;
use crate::mux::layout::PaneChrome;
use par_term_emu_core::cursor::CursorStyle;
use par_term_emu_core::tmux_control::TmuxNotification;
use ratatui::buffer::Cell as RtCell;
use ratatui::style::Color as RtColor;
use std::collections::{HashMap, VecDeque};
pub(super) mod cell_borders;
mod chord_router;
mod chrome;
mod colors;
mod copy_mode;
mod cursor;
mod drag;
mod emulator;
mod entry;
mod frame;
mod geometry;
mod glyphs;
mod hyperlinks;
mod input_route;
mod kitty;
mod modal;
mod modal_help;
mod modal_layouts;
mod modal_menu;
mod modal_palette;
mod modal_picker;
mod modal_prompt;
mod modal_settings;
mod modal_stack;
mod modal_theme;
mod navigate;
mod notify;
mod overlay;
mod paint;
mod pane_chrome;
mod pending_cmd;
mod pointer;
mod popup;
mod reconnect;
mod renderer;
mod row_text;
mod scrollback_edit;
mod selection;
mod session;
use session::Backgrounds;
mod sidebar;
mod sidebar_state;
mod sink;
mod status_inflight;
mod status_patch;
mod toast;
mod tooltip;
mod trace;
mod underline;

use cell_borders::CellBorder;
use chord_router::ChordRouter;
use chrome::ChromeRows;
use cursor::CursorState;
pub use emulator::PaneEmulator;
pub(crate) use entry::run_render_session;
#[cfg(test)]
use entry::{screen_guard_drops, RenderScreenGuard};
pub use glyphs::Glyphs;
use hyperlinks::CellLink;
use selection::{DragState, Selection, TextDrag};
use sidebar_state::SidebarState;
use status_inflight::{SnapshotFlight, StatusInflight};
pub(crate) use trace::{trace_cursor, trace_input, trace_none};

use modal_stack::ModalStack;
use renderer::{RenderOptions, StdoutSink};

/// How long a status-row flash stays up.
const FLASH_LIFETIME: std::time::Duration = std::time::Duration::from_secs(1);

/// How long after a boot restore the "server was restarted" toast still
/// counts as news: an attach landing within this window of the daemon's
/// restart shows it once; a later re-attach does not.
const RESTART_TOAST_WINDOW_SECS: u64 = 120;

/// One divider boundary between two adjacent layout rects: the
/// orientation and the pane ids on the left/above (`a`) and
/// right/below (`b`). The drag hit-test returns it; the drag state and
/// the renderer's highlight carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DividerHit {
    /// A vertical boundary (a left of b)?
    pub vertical: bool,
    /// The pane left of (or above) the boundary.
    pub a: u32,
    /// The pane right of (or below) the boundary.
    pub b: u32,
}

/// A modal overlay's scroll state: `(scrolled-past, visible, total)`
/// rows — the painter draws a border thumb from it when the content
/// overflows.
pub(crate) type OverlayScroll = (usize, usize, usize);

/// The modal overlay the renderer paints over the frame: its title, its
/// composed rows, and its optional scroll state.
pub(crate) type Overlay = (&'static str, Vec<HelpRow>, Option<OverlayScroll>);

/// Where an anchored overlay pins itself instead of centering: the
/// anchor is a frame cell `(x, y)` — the box's left ring at `x`, pulled
/// back left when the box would overflow the frame's right edge.
/// [`OverlayAnchor::Above`] puts the box's bottom ring on `y` (the
/// command menu beside its chip, opening upward); [`OverlayAnchor::Below`]
/// puts its top ring on `y` (the tab menu under its tab, opening
/// downward), pulled back up when the rows below cannot hold it.
/// The session strip's visibility mode (config `session-strip`): `auto`
/// shows the row while the workspace holds two or more sessions, `always`
/// and `off` pin it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SessionStripMode {
    /// Visible while the current workspace lists two or more sessions.
    #[default]
    Auto,
    Always,
    Off,
}

impl SessionStripMode {
    /// The config spelling for `word`; an unknown word keeps `auto`
    /// (the resolve path warns about it).
    pub(crate) fn from_config(word: &str) -> Self {
        match word {
            "always" => Self::Always,
            "off" => Self::Off,
            _ => Self::Auto,
        }
    }

    /// The config word the settings dialog shows.
    pub(crate) fn config_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayAnchor {
    Above(u16, u16),
    Below(u16, u16),
}

/// The frame renderer: pane emulators + layout rects + the double buffers
/// the damage diff reads.
pub struct PaneRenderer {
    emulators: HashMap<u32, PaneEmulator>,
    /// Current layout rects, window-relative.
    layout: Vec<PaneRect>,
    /// The focused pane id — its adjacent dividers highlight.
    focused: Option<u32>,
    glyphs: Glyphs,
    /// The background every frame cell is filled with before painting —
    /// the host terminal's resolved background (the OSC 10/11 probe). When
    /// the probe FAILED, `None` leaves bg-fill cells at the terminal
    /// default (no color painted), so a failed probe can never mismatch
    /// the theme; black only ever appears when the probe SUCCEEDED with
    /// black.
    bg: Option<RtColor>,
    /// The colour default text is painted with ([`Self::set_text`]).
    text: Option<RtColor>,
    /// The divider currently dragged (orientation + pane ids), drawn
    /// reversed so the edge being moved stands out.
    drag_divider: Option<(bool, u32, u32)>,
    /// The help/picker overlay's title, rows, and optional scroll state
    /// `(scrolled-past, visible, total)` — painted as the themed modal
    /// over the frame while `Some` (the help or picker chord). Rows carry
    /// their accent flag so the painter styles headers/border ring in the
    /// accent color; the scroll state draws a border thumb when the
    /// content overflows.
    overlay: Option<Overlay>,
    /// Reversed spans `(row, from, to)` over the overlay's inner columns.
    overlay_highlights: Vec<(usize, usize, usize)>,
    /// Where the overlay anchors instead of centering: the command menu
    /// beside its chip (opening upward), the tab menu under its tab
    /// (opening downward); cleared with the overlay.
    overlay_anchor: Option<OverlayAnchor>,
    /// The in-app notification card (notify-delivery `inside`).
    toast: Option<toast::Toast>,
    /// The truncated-tab hover tooltip while it shows (the pointer
    /// resting on a tab whose label the strip truncated).
    tab_tooltip: Option<tooltip::TabTooltip>,
    /// The popup command window painted over the panes (above the
    /// side panel, under the toast and modal overlays).
    pub(super) popup: Option<popup::PopupView>,
    /// The on-screen selection — scroll mode's whole lines, the mouse
    /// drag's characters, or copy mode's block; see [`Selection`].
    /// `None` when nothing is selected.
    pub(crate) selection: Option<Selection>,
    /// Copy mode's cursor: the `(pane, absolute line, column)` whose
    /// cell paints reversed (the mode's own cursor — the host cursor is
    /// hidden while the mode is up). `None` outside copy mode.
    copy_cursor: Option<(u32, usize, usize)>,
    /// Per-pane border boxes instead of shared dividers (config
    /// `pane-borders`); `show_label_in_border` embeds the pane's title in
    /// the top edge. Both default off.
    pane_borders: bool,
    show_label_in_border: bool,
    /// Visible gap bands between panes (config `pane-gaps`): every
    /// pane's chrome and content paint into the rect inset by this many
    /// cells per side; the band cells stay at the frame's theme-bg fill.
    /// Default 0 — today's edge-to-edge tiling.
    pane_gaps: u16,
    /// The session's frame geometry (ARC-128): the content rect every
    /// layout rect maps through. Its `sidebar_w` is the side panel's
    /// width (0 = hidden) — the daemon's layout is the REDUCED grid, so
    /// every layout x paints offset right by it and the strip columns
    /// hold the panel.
    geometry: geometry::FrameGeometry,
    /// The panel's sections (queried workspace roster, more to come) —
    /// `None` while hidden or before the first refresh.
    sidebar_sections: Option<Vec<super::SidebarSection>>,
    /// The area split: the workspace area's share of the panel's rows
    /// (default [`super::SIDEBAR_SPLIT_DEFAULT`]). Set by the split drag
    /// and the persisted client state.
    sidebar_split: f32,
    /// The agents area's ordering (config `agents-sort`): what the
    /// header's right-edge toggle flips and the roster composes with.
    agents_sort: super::AgentSortMode,
    /// The panel is collapsed to the status rail (its strip is
    /// [`super::SIDEBAR_RAIL_WIDTH`] columns).
    sidebar_collapsed: bool,
    /// Each panel area's scroll offset ([`super::SidebarScroll`]): what
    /// the wheel over the panel and a thumb drag move, clamped by the
    /// compose.
    sidebar_scroll: super::SidebarScroll,
    /// Each panel area's active entry ([`super::SidebarActiveRow`]): the
    /// one the offsets last brought into view. A different active entry
    /// scrolls its area's list to it; the same one leaves the offset.
    sidebar_active: super::SidebarActiveRow,
    /// Per-pane effective titles (`pane-title`: the user `-T` label when
    /// set, else the pane's OSC title) — what border labels paint. The
    /// daemon is authoritative; the client re-queries on the throttled
    /// status refresh only for panes whose title went stale. Each entry
    /// pairs the title with the emulator's OSC title as of the query, so
    /// a later OSC change marks the entry stale.
    user_titles: HashMap<u32, (String, String)>,
    /// Each pane's own border color (`select-pane -b`): a pane with an
    /// entry paints its border and its divider halves in that color,
    /// whatever the client's border colors are. The daemon is
    /// authoritative: seeded from the client snapshot's `panecolor` rows
    /// and patched by `%pane-border-color`.
    pane_colors: HashMap<u32, RtColor>,
    /// Reserve a right-edge gutter column in each pane rect (config
    /// `scrollbar-gutter`): content narrows by one; the gutter renders a
    /// minimal position indicator while the pane's client scroll offset
    /// is > 0. Default off.
    scrollbar_gutter: bool,
    /// The daemon reserves the declared per-pane chrome (`refresh-client`
    /// feature `chrome`): emulators mirror the PTY grid, the rect less the
    /// chrome, rather than the full rect.
    reserved_chrome: bool,
    /// The frame model (ARC-004): the double buffers, the staleness flag,
    /// and the resize/invalidate/diff cycle — what owns "the current
    /// composite is stale", separate from the glyph painting.
    frames: frame::FrameBuffers,
    /// Border colors (config `border-active-color` / `border-color`,
    /// `#rrggbb` hex; `None` = the built-ins — bright-cyan accent for the
    /// focused boundary half, DIM for unfocused dividers).
    border_active: Option<RtColor>,
    border_plain: Option<RtColor>,
    /// The scrollbar thumb color (config `scrollbar-thumb-color`,
    /// `#rrggbb` hex; `None` = the accent in force at reduced intensity
    /// (dim) — the theme's, else bright cyan — a shade apart from the
    /// bold border): every scrollbar thumb the renderer paints takes it.
    scrollbar_thumb: Option<RtColor>,
    /// The color theme's palette (config `theme`); `None` = the built-in
    /// look. Explicit border colors win over it.
    palette: Option<crate::mux::theme::Palette>,
    /// The per-cell pixel size this client reported to the daemon (the
    /// handshake's 10x20 until the host probe answers): every emulator's
    /// image cell-span math uses it, so an image advances the mirror's
    /// cursor by the same rows the daemon's pane advanced.
    cell_px: (u32, u32),
    /// The daemon's cell size, which its panes lay images out with. `None`
    /// from a daemon that does not say.
    daemon_cell_px: Option<(u32, u32)>,
    /// Whether frames carry the panes' cell borders (config
    /// `cell-borders` and the host's capability answer, decided by the
    /// session): the diff then includes border-only changes and the
    /// flush resolves each bordered cell's pen. The emulators store
    /// borders either way.
    emit_borders: bool,
    previous_emit_borders: bool,
}

/// Sink the flush loop writes through, so the frame path is testable
/// headless (the real sink writes to stdout; a test records cells).
pub(crate) trait FlushSink {
    /// Write one frame's diff. `borders` lists the bordered cells by
    /// index into `diff` (empty for the chrome rows); a sink that cannot
    /// draw them ignores the list. `links` lists the OSC 8 linked cells
    /// the same way (empty for the chrome rows).
    fn flush(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        borders: &[(u32, CellBorder)],
        links: &[(u32, CellLink)],
    );
    /// [`Self::flush`] for a pane frame, with the cells whose underline is
    /// not a plain one, by index into `diff`. A sink that cannot draw them
    /// ignores the list.
    fn flush_frame(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        borders: &[(u32, CellBorder)],
        links: &[(u32, CellLink)],
        _underlines: &[(u32, underline::Underline)],
    ) {
        self.flush(diff, borders, links);
    }
    /// Bracket a full repaint (first frame, resize re-fit): the real sink
    /// clears the screen and hides the cursor here.
    fn repaint_all(&mut self);
    /// Position (and shape) the host cursor for the frame just flushed:
    /// `Some((x, y, style))` places it at the window-relative 0-based
    /// cell with the DECSCUSR shape, `None` hides it. Default: nothing
    /// (the cursor state the repaint_all/flush left stands).
    fn place_cursor(&mut self, _cursor: Option<(u16, u16, CursorStyle)>) {
        let _ = _cursor;
    }
    /// Park the HIDDEN host cursor at the window-relative 0-based cell
    /// `(x, y)` (the IME anchor; see [`PaneRenderer::focused_ime_anchor`]).
    /// Called after a `place_cursor(None)`. Default: nothing.
    fn anchor_hidden_cursor(&mut self, _x: u16, _y: u16) {}
    /// Write raw bytes to the host between frames — a notification
    /// escape, which moves no cursor and paints no cell. Default: drop
    /// them.
    fn write_raw(&mut self, _bytes: &[u8]) {}
}

/// One render-mode session's live state: the window being mirrored, its
/// renderer, the status row, and any layout change waiting to be applied
/// (applying one needs the connection for the re-seeding replays, so the
/// event handler parks it for the pump).
struct WindowSession {
    /// The window id this session mirrors, `@N`.
    window: String,
    /// The host was set up again: everything on it has to be drawn.
    repaint_owed: bool,
    /// Whether the host's window has focus, by its last report.
    host_focused: bool,
    /// The pane last reported to as focused, with the focus-out it is owed:
    /// its emulator may be gone by the time the focus leaves it (`None`
    /// inside: no pane, the host having lost focus); `None` until there was
    /// one.
    focus_receiver: Option<Option<(u32, Vec<u8>)>>,
    renderer: PaneRenderer,
    /// Work the nonblocking handlers parked for the pump (it needs the
    /// connection or the flush sink): see [`PendingWork`].
    pending: PendingWork,
    /// The bottom row: queried state + paint/diff pair.
    status: status::StatusState,
    /// The status row, tab strip, status-bar toggle and flash cue.
    chrome: ChromeRows,
    /// The status/seed snapshot coordination: the one owed
    /// `client-snapshot` and its issuer's role, the stale mark, the
    /// seed's raced panes, and the pump-visible nothing-left-to-show
    /// `End` — see [`StatusInflight`].
    status_inflight: StatusInflight,
    /// The modal stack: the one modal that owns the keyboard (and, for
    /// most, the pointer), the popup command window that outranks it,
    /// and the state the modal family shares — see [`ModalStack`]. One
    /// current modal, so two open modals are unrepresentable.
    modals: ModalStack,
    /// Chord routing's live state: the prefix chord machinery, the
    /// management chord table, and the resize step — see [`ChordRouter`].
    chords: ChordRouter,
    /// The side panel's agent entry lines (config `agent-rows`).
    agent_rows: Vec<Vec<String>>,
    /// Agent state-change notifications: the delivery, the states that
    /// notify, and the terminal escapes the next frame writes.
    notify: notify::NotifyState,
    /// Panes the daemon holds dead (`%pane-exited`, including the
    /// registration replay), with their exit code — the status row's exit
    /// cue and the respawn chord's gate. `%pane-respawned` clears one.
    held: std::collections::HashMap<u32, Option<i32>>,
    /// Per-pane replay fences (card 01a205ba): the damage generation a
    /// pane's replay export covered (`gen=<N>` on the reply's closing
    /// flag). A `%output` chunk stamped at or before it was already on the
    /// replayed screen — re-applying it holes the grid with mixed-era
    /// content — so `feed_pane` drops it. Cleared when the pane respawns
    /// (a fresh terminal, a fresh generation chain).
    output_fences: std::collections::HashMap<u32, u64>,
    /// The config's `sidebar-on-launch` (the settings dialog shows and
    /// edits it; the live panel's visibility is `sidebar`).
    sidebar_on_launch: bool,
    /// The config's `session-picker` (launch-only like
    /// `sidebar_on_launch`: the next target-less attach reads it).
    session_picker: bool,
    /// The config's `prefer-default-workspace` (launch-only: the next
    /// target-less attach's workspace preference).
    prefer_default_workspace: bool,
    /// The config's `git-status` (the sidebar badge's render gate and
    /// its idle refresh poll's gate). Live on reload.
    git_status: bool,
    /// The session strip's visibility mode (config `session-strip`).
    /// Live on reload; `auto` hides the row at one workspace session.
    session_strip_mode: SessionStripMode,
    /// The agent-state dots on the session strip and the window tabs
    /// (config `agent-state-dots`). Live on reload.
    agent_state_dots: bool,
    /// Whether the restart toast already fired this attach — it reads
    /// the seed snapshot's restore age once (the toast must not refire
    /// on later refreshes).
    restart_toast_shown: bool,
    /// The git badge's snapshot re-query interval
    /// (`[client] git-poll-secs`, live on reload; the clock
    /// `git_poll` runs on). 0 disables the poll.
    git_poll_secs: u64,
    /// When the git badge's snapshot re-query last ran (the
    /// `git_poll_secs` clock).
    git_poll: std::time::Instant,
    /// The config file the settings dialog writes; set only by a real
    /// attach, so a unit-test session never writes.
    settings_path: Option<std::path::PathBuf>,
    /// Copy mode's editor lookup, `($VISUAL, $EDITOR)`: the process
    /// environment in a real attach, swapped by tests.
    editor_lookup: fn() -> (Option<String>, Option<String>),
    /// The `[client]` section last re-resolved (launch or reload). A
    /// `%config-changed` whose re-read file states the same section is
    /// a no-op — the client whose own reload caused the broadcast.
    applied_client: crate::mux::config::ClientSection,
    /// The `[themes]` last applied, compared the same way.
    applied_themes: std::collections::BTreeMap<String, crate::mux::theme::ThemeEntry>,
    /// When the roster was last re-queried for a missing project.
    project_poll: std::time::Instant,
    /// The divider drag in flight, if any.
    drag: Option<DragState>,
    /// A text-selection drag in flight (the mouse's sweep over a pane
    /// that is not capturing the pointer); see [`TextDrag`].
    text_drag: Option<TextDrag>,
    /// The session's configured display options (background probe,
    /// glyphs, pane chrome, side-panel width, border colors), kept
    /// OUTSIDE the renderer as the configured record; the in-place refit
    /// reads the panel's effective width from
    /// [`Self::effective_render_opts`]. Setters update this first, then
    /// the live renderer.
    render_opts: RenderOptions,
    /// Whether a pane's OSC 52 clipboard writes are forwarded to the host
    /// (`[client] pane-clipboard`).
    relay_clipboard: bool,
    /// Whether the side panel is shown (toggled by the `sidebar`
    /// chord); its width is `render_opts.sidebar_width`.
    sidebar: SidebarState,
    /// A sidebar drag in flight (width or split); `None` idle.
    pub(super) sidebar_drag: Option<sidebar::SidebarDrag>,
    /// The zoom cue (the daemon's `resize-pane -Z` state, as the chord
    /// last saw it) — bolds a ` Z |` head on the status row. The daemon
    /// holds the truth; a window switch resets the cue.
    zoomed: bool,
    /// The visible-tab index a tab drag was armed on (the press), so the
    /// strip's motion/release can reorder — `None` when no drag is in
    /// flight.
    tab_drag_from: Option<usize>,
    /// The daemon's last known (unzoomed) tree layout, so the
    /// prefix+arrow navigation can aim through a zoom.
    daemon_layout: Vec<PaneRect>,
    /// Stdin bytes the OSC 11 background probe consumed before the pump
    /// started — primed back into the stdin stream on the first pump.
    stdin_primer: Vec<u8>,
    /// Input bytes `forward_keys` could not send under the outstanding-reply
    /// bound, as (pane, bytes) in typed order; flushed at the head of pump
    /// step 3.
    stdin_backlog: VecDeque<(String, Vec<u8>)>,
    /// Continuations awaiting their command replies: see [`pending_cmd`].
    pending_cmds: pending_cmd::PendingCommands,
    /// Generation of the latest user navigation: see [`WindowSession::begin_nav`].
    nav_gen: u64,
    /// The window a deliberate `switch-client` landing is in flight
    /// toward, `None` when none is. The pump's shared-selection follows
    /// skip a re-seed aimed at the same window: the landing's own
    /// `%client-session-changed`/`%session-window-changed` broadcast
    /// parks a follow that must not beat its reply (which would re-seed
    /// the window's first pane and nav-veto the clicked-pane landing —
    /// the cross-workspace roster report).
    nav_landing: Option<String>,
    /// The roster click's in-flight landing: its `switch-client -t %pane`
    /// reply token. While the reply is owed, `apply_pending` defers
    /// consuming parked follows — the click's own broadcasts park follows
    /// aimed at the landing's target, and one consumed early would re-seed
    /// the window's first pane and veto the clicked-pane landing (the
    /// race `nav_landing` covered; card 01a1995a6). Cleared the first
    /// `apply_pending` after the reply dispatches (the token leaves the
    /// table), so it cannot outlive the landing.
    click_landing: Option<u64>,
    /// Host-cursor placement bookkeeping: the emit guard, the heartbeat
    /// clock, and the drag-shape option (see [`CursorState`]).
    cursor: CursorState,
    /// The host POINTER's shape (OSC 22): the resize cue `change-cursor-shape`
    /// raises on hover/drag (see [`pointer::PointerState`]).
    pointer: pointer::PointerState,
    /// The panes' kitty graphics as the host holds them (config
    /// `kitty-graphics`, gated on the host's query answer).
    kitty: kitty::HostGraphics,
    /// The panes' cell borders on the host (config `cell-borders`, gated
    /// on the host's capability answer) and the report the daemon holds
    /// of this client's host.
    borders: cell_borders::HostBorders,
    /// The color theme choice and the host appearance it follows (config
    /// `theme`/`theme-dark`/`theme-light`; the OSC 11 background and
    /// mode-2031 reports feed the appearance).
    theme: crate::mux::theme::ThemeSelection,
    /// The configured and the host's background; [`Self::theme`] and these
    /// decide the one in force.
    background: Backgrounds,
    /// A mouse path (the command menu's `detach` row) asked to end the
    /// view; the pump takes it after the mouse token and exits the same
    /// way prefix `d` does.
    detach_requested: bool,
    /// When the frame hold started (step 9's coalescing window): a push
    /// burst still streaming must not frame a partial state and re-frame
    /// a millisecond later — the whole-screen flash-and-repaint of the
    /// manual-pass htop report. `None` while no hold is running.
    frame_hold_since: Option<std::time::Instant>,
    /// An `%exit` (or other `End` outcome) the synchronous drain around
    /// a refit's layout change consumed ([`Self::drain_around_layout`]);
    /// the pump ends the view on it right after the refit returns.
    pending_end: bool,
    /// Why the view ended when the user did not detach: the entry turns
    /// it into the exit message and code so a crash never reads as a
    /// detach.
    end_reason: Option<EndReason>,
    /// Pushes the seed drained before the view existed, in arrival
    /// order: the pump handles them ahead of the channel on its first
    /// drain, so an event that landed mid-seed (an agent's state change)
    /// is not discarded with the replay-covered output around it.
    deferred: std::collections::VecDeque<TmuxNotification>,
    /// The frame's chrome layout over the host grid (strip, status bar,
    /// side panel, content) — the one owner of the host ↔ frame ↔
    /// content mapping. Recomputed by [`Self::refresh_geometry`] at the
    /// top of every pump tick and before every refit, so paint, hit-test,
    /// and size report read one consistent snapshot per frame.
    geometry: geometry::FrameGeometry,
}

/// What the modal prompt edits: rename flows seeded from the live name,
/// and the `+`/` new ` chips' create flows seeded with the next free
/// index. The rename flows carry their target's id (the context menu
/// renames a window the view may not be showing; the shown-window
/// paths pass the shown id).
#[derive(Debug, Clone, PartialEq, Eq)]
enum PromptTarget {
    /// A pane's sticky user title, by pane id: the pane focused when the
    /// prompt opened.
    Pane(u32),
    /// A window's name, by id (`@N`).
    Window(String),
    /// A new window's name (the daemon creates the window on commit).
    NewWindow,
    /// The new tab's name for a promoted pane with no name of its own,
    /// by pane id (the daemon breaks the pane out on commit).
    PromotePane(u32),
    /// A workspace's name, by id (`+N`).
    Workspace(String),
    /// A new workspace's name (the daemon creates it on commit).
    NewWorkspace,
    /// A `[client]` setting edited as text (the settings dialog's
    /// number/hex/chord rows): what to validate and write on commit,
    /// plus the dialog state to restore when the prompt closes.
    Setting(Box<modal_settings::SettingEdit>),
}

/// Which entity an open context menu targets.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuTarget {
    /// The tab context menu: the window id (`@N`) the actions run
    /// against.
    Tab(String),
    /// The workspace menu: the workspace id (`+N`) the actions run
    /// against.
    Workspace(String),
    /// The side panel's ` menu ` chip: client commands with no target
    /// entity (keybinds, reload config, detach).
    Commands,
}

/// The context menus' action vocabulary: rename/close per target, the
/// tab menu's add-tab, the workspace menu's new-workspace, and the
/// command menu's keybinds/reload-config/detach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Rename,
    Close,
    AddTab,
    /// The tab menu's move actions: one slot left/right (an edge
    /// flashes, the chords' rule), or the first/last slot outright —
    /// `move-window -s {id} -t {slot}` for the right-clicked tab.
    MoveLeft,
    MoveRight,
    MoveFirst,
    MoveLast,
    NewWorkspace,
    /// Toggle the workspace's keep-one-tab respawn option.
    RespawnToggle,
    /// The workspace menu's exit-action rows: the value word sent as
    /// `set-exit-action -t {id} {value}`.
    ExitAction(&'static str),
    Keybinds,
    Settings,
    /// The command menu's `Layouts…`: the save/load-layout dialog.
    Layouts,
    ReloadConfig,
    Detach,
    /// The armed group close: `kill-workspace -g` (see [`GroupCloseArm`]).
    CloseGroup,
}

/// A refused workspace close's offer: the repo workspace, the linked
/// worktree workspaces the refusal named, and when the offer lapses.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GroupCloseArm {
    workspace: String,
    members: Vec<String>,
    until: std::time::Instant,
}

/// How long a refused workspace close keeps offering `close group`.
const GROUP_CLOSE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

/// The open menu's state: its target plus the action dispatched per
/// overlay row (the parallel mapping `compose_menu_panel` returns; row
/// `None` entries — the header and the footer — consume the click) and
/// the selected action row — the pointer's hover and the arrow keys
/// write the same index, so one reversed-label highlight serves both.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuState {
    target: MenuTarget,
    actions: Vec<Option<MenuAction>>,
    selected: usize,
}

/// The modal that owns input. At most one is up; opening one assigns
/// [`ModalStack::current`], replacing whatever was there.
///
/// Dispatch precedence, kept identical across the three dispatchers:
/// a functional key ([`WindowSession::route_key`]) goes to whichever
/// modal is up, then to the pane. A plain run
/// ([`WindowSession::route_plain`]) goes to every modal except
/// `Scroll` first; the scroll viewport sees the run through the prefix
/// scanner, so a prefix chord still works while scrolling. The pointer
/// ([`WindowSession::mouse_hit`]) checks the menu before the side
/// panel and a drag in flight, and the prompt, picker, and help panel
/// after them; `Scroll` and `Resize` leave the pointer to the panes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum Modal {
    /// No modal: input goes to the panes.
    #[default]
    None,
    /// The prefix-[ vi copy mode on the focused pane: an independent
    /// cursor roams scrollback plus the frozen screen, selects, yanks
    /// (OSC 52), and searches. State in [`copy_mode::CopyModeState`].
    Copy(copy_mode::CopyModeState),
    /// The rename/create prompt.
    Prompt(PromptState),
    /// A context menu.
    Menu(MenuState),
    /// The bindings help panel.
    Help(HelpState),
    /// The window picker or the workspace picker.
    Picker(PickerState),
    /// The settings dialog (the command menu's `settings`).
    Settings(modal_settings::SettingsState),
    /// The layouts dialog (the command menu's `Layouts…`).
    Layouts(modal_layouts::LayoutsState),
    /// The color palette: a border color row of the settings dialog, or
    /// the focused pane's own border color.
    Palette(modal_palette::PaletteState),
    /// Sticky resize mode: arrows adjust the focused pane's edges; Enter,
    /// Escape, and `q` exit; any other key leaves the mode (consumed, so
    /// keys never leak into the pane during a modal chord).
    Resize,
}

impl Modal {
    /// Whether this modal paints over the panes, so their images hide.
    /// Copy and resize mode leave the panes on screen.
    fn covers_panes(&self) -> bool {
        self.hides_cursor() && !matches!(self, Modal::Resize | Modal::Copy(_))
    }

    /// Whether the host cursor hides while this modal is up. Every modal
    /// that paints an overlay or owns the keys hides it; copy mode does
    /// too (its own cursor paints instead), the pane cursor would
    /// otherwise map through the scroll.
    fn hides_cursor(&self) -> bool {
        matches!(
            self,
            Modal::Prompt(_)
                | Modal::Menu(_)
                | Modal::Help(_)
                | Modal::Picker(_)
                | Modal::Settings(_)
                | Modal::Layouts(_)
                | Modal::Palette(_)
                | Modal::Resize
                | Modal::Copy(_)
        )
    }
}

/// The rename/create prompt's state.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PromptState {
    /// The edit buffer.
    text: String,
    /// What the prompt edits (rename pane/window, or a new window's
    /// name — the tab strip's `+`).
    target: PromptTarget,
}

/// The bindings help panel's state.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct HelpState {
    /// The filter box's contents (the `/` control).
    filter: String,
    /// Whether the filter box is actively typing.
    filtering: bool,
    /// The content window's scroll offset.
    scroll: usize,
}

/// The picker's state: the window picker, or the workspace
/// picker when `workspaces` is set.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct PickerState {
    /// The filter box's contents (the `/` control).
    filter: String,
    /// Whether the filter box is actively typing.
    filtering: bool,
    /// The selection cursor, over the FILTERED content rows.
    selected: usize,
    /// The content-window start (the listbox panning state).
    start: usize,
    /// The roster query still in flight: the picker is up with no rows,
    /// and only the reply carrying this number fills it.
    awaiting: Option<u64>,
    /// The queried session/window roster, as opened.
    entries: Vec<super::PickerEntry>,
    /// The current composed content refs (one per filtered content row,
    /// in content order): the selection/click target map.
    refs: Vec<super::PickerRef>,
    /// The composed panel length (filter + content + footer): the click
    /// hit-test's boundary between content rows and the footer.
    panel_len: usize,
    /// When set, this is the WORKSPACE picker: the queried
    /// `(id, name, active)` roster its rows compose from.
    workspaces: Option<Vec<(String, String, bool)>>,
    /// Enter arrived before the roster: take the selected row once the
    /// rows are in.
    activate: bool,
    /// When set, this is the COMMAND palette: `(action index, label)`
    /// rows over [`crate::mux::attach::panels::PALETTE_ACTIONS`], filterable
    /// like any picker list.
    commands: Option<Vec<(usize, String)>>,
}

/// Work the nonblocking event handlers and the sink-less chords park for
/// the pump, which owns the connection and the flush sink.
#[derive(Debug, Default)]
struct PendingWork {
    /// A `%layout-change` whose re-fit + replay the pump still owes.
    layout: Option<Vec<PaneRect>>,
    /// A shared-selection move: the window another client's
    /// select-window landed the shown session on.
    follow_window: Option<String>,
    /// A shared-selection move: the displayed session a
    /// select-workspace landed on (`%client-session-changed`); the pump
    /// resolves its active window by query before reseeding.
    follow_session: Option<String>,
    /// Refit the grid (resize_to + full repaint) on the next loop: set by
    /// the sidebar and status-bar toggles, whose chords have no sink.
    grid_refit: bool,
    /// Panes a `%pane-respawned` restarted: their emulators still hold
    /// the dead process's screen, so the pump resets and replays them.
    respawned: Vec<u32>,
    /// A `%config-changed` arrived: re-read the file and re-apply the
    /// `[client]` settings (a burst collapses into one re-read).
    config_changed: bool,
    /// A landing's clicked pane, parked when the switched-to window's
    /// `%layout-change` lags the landing: the async install (step 2)
    /// re-focuses it after applying the layout, so a roster click on a
    /// multi-pane tab does not fall to the window's first pane.
    layout_focus: Option<u32>,
}

impl PendingWork {
    /// Forget work parked against a view a reseed just replaced: a
    /// follow aimed at the old window is done (the reseed IS the follow
    /// landing), and a parked layout was parsed against the old pane set.
    fn clear_view_work(&mut self) {
        self.layout = None;
        self.follow_window = None;
        self.follow_session = None;
        // A parked focus belongs to the view the last landing created; a
        // reseed replaces that view.
        self.layout_focus = None;
    }
}

impl WindowSession {
    fn new(cols: u16, rows: u16) -> Self {
        // The chords start at the canonical defaults (ARC-131: one source,
        // `Chords::with_defaults`); the launch config overrides them. The
        // display options start at the chrome-free RenderOptions baseline
        // and take their configured values from the same chords in
        // `render_session_inner`. The status bar starts shown and the side
        // panel hidden (the launch config applies its width afterwards).
        let chords = crate::mux::config::Chords::with_defaults();
        let geometry = geometry::FrameGeometry::new(cols, rows, true, false, 0);
        let (frame_w, frame_h) = geometry.frame_size();
        Self {
            window: String::new(),
            relay_clipboard: true,
            renderer: PaneRenderer::new(frame_w, frame_h, RenderOptions::default().glyphs),
            pending: PendingWork::default(),
            status: status::StatusState::default(),
            chrome: ChromeRows::new(cols),
            status_inflight: StatusInflight::new(),
            modals: ModalStack::from_chords(&chords),
            chords: ChordRouter::from_chords(&chords),
            agent_rows: chords.agent_rows.clone(),
            notify: notify::NotifyState::default(),
            held: std::collections::HashMap::new(),
            output_fences: std::collections::HashMap::new(),
            tab_drag_from: None,
            sidebar_on_launch: chords.sidebar_on_launch,
            session_picker: chords.session_picker,
            prefer_default_workspace: chords.prefer_default_workspace,
            git_status: chords.git_status,
            session_strip_mode: SessionStripMode::from_config(&chords.session_strip),
            agent_state_dots: chords.agent_state_dots == "on",
            restart_toast_shown: false,
            git_poll_secs: chords.git_poll_secs,
            git_poll: std::time::Instant::now(),
            settings_path: None,
            editor_lookup: scrollback_edit::env_editor_lookup,
            applied_client: crate::mux::config::ClientSection::default(),
            applied_themes: Default::default(),
            drag: None,
            text_drag: None,
            render_opts: RenderOptions::default(),
            sidebar: SidebarState::default(),
            sidebar_drag: None,
            zoomed: false,
            daemon_layout: Vec::new(),
            stdin_primer: Vec::new(),
            stdin_backlog: VecDeque::new(),
            pending_cmds: pending_cmd::PendingCommands::default(),
            nav_gen: 0,
            nav_landing: None,
            click_landing: None,
            cursor: CursorState::new(std::time::Instant::now()),
            repaint_owed: false,
            host_focused: true,
            focus_receiver: None,
            pointer: pointer::PointerState::default(),
            kitty: kitty::HostGraphics::default(),
            borders: cell_borders::HostBorders::default(),
            theme: crate::mux::theme::ThemeSelection::default(),
            background: Backgrounds::default(),
            project_poll: std::time::Instant::now(),
            detach_requested: false,
            frame_hold_since: None,
            pending_end: false,
            end_reason: None,
            deferred: std::collections::VecDeque::new(),
            geometry,
        }
    }

    /// Resolve the initial window, seed it, run the pump. `sink` receives
    /// the frames.
    fn run(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        target: Option<&str>,
        sink: &mut dyn FlushSink,
    ) -> Result<(), String> {
        // The seed draws for the size it reads.
        crate::mux::attach::lifecycle::take_resize();
        if !self.seed(conn, target, sink)? {
            return Ok(());
        }
        self.pump(conn, sink)
    }

    /// The pump: route daemon pushes into the renderer, poll the host
    /// size (SIGWINCH lands as a size change), frame at cadence. The
    /// step order (drain, pending, stdin, pending, resize, status, flash,
    /// drag, frame, wait) is the contract; `Break` ends the view with a
    /// clean exit.
    fn pump(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
    ) -> Result<(), String> {
        let mut stdin = super::Stdin::new_with_primer(std::mem::take(&mut self.stdin_primer));
        let mut current_size = self.renderer.window_size();
        loop {
            if let Err(err) = self.pump_connection(conn, sink, &mut stdin, &mut current_size) {
                if !self.connection_lost(conn) {
                    return Err(err);
                }
                self.end_reason = Some(EndReason::ServerLost);
            }
            if self.end_reason != Some(EndReason::ServerLost) {
                return Ok(());
            }
            let prefix = self.chords.input_route.prefix;
            let pending = self.chords.input_route.prefix_pending;
            let mut interrupted = || {
                crate::mux::attach::lifecycle::pending_signal().is_some()
                    || stdin.ends_while_waiting(prefix, pending)
            };
            if !self.reconnect(conn, sink, &mut interrupted) {
                return Ok(());
            }
            // The pane ids may be another daemon's now, so no pane is owed
            // a focus-out. The focused program is told again that it has
            // the focus: an earlier report may have gone to the lost
            // connection.
            self.focus_receiver = Some(None);
        }
    }

    /// The pump's steps over one daemon connection, until the view ends or
    /// that connection does.
    fn pump_connection(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
        stdin: &mut super::Stdin,
        current_size: &mut (u16, u16),
    ) -> Result<(), String> {
        loop {
            if crate::mux::attach::lifecycle::pending_signal().is_some() {
                return Ok(());
            }
            if crate::mux::attach::lifecycle::take_stop() && !self.stop_and_resume(sink) {
                return Ok(());
            }
            // A stop cleared the size on record: the resize step repaints.
            if std::mem::take(&mut self.repaint_owed) {
                *current_size = (0, 0);
            }
            // 0. This tick's frame geometry: every hit-test and paint
            //    below reads this snapshot rather than the live tty size.
            self.refresh_geometry();

            // 1, 2. What the daemon sent, and the input that waited on it.
            if self.pump_inbound(conn, sink)?.is_break() {
                return Ok(());
            }

            // 3. Stdin: first retry bytes the backpressure bound parked,
            //    then prefix routing (d detaches, [ enters scroll mode,
            //    n/p/(/) switch windows/sessions), then keys/mouse to the
            //    focused pane.
            self.flush_stdin_backlog(conn);
            if self.pump_stdin(conn, stdin) || self.flush_overdue_replies(conn) {
                return Ok(());
            }

            // 4. Parked work the chords just queued (a sidebar or status
            //    bar toggle's grid refit): the chords have no flush sink.
            if self.pump_pending(conn, sink)?.is_break() {
                return Ok(());
            }

            // 5. Host resize (SIGWINCH): report the new grid, re-fit.
            if self.pump_resize(conn, sink, current_size)?.is_break() {
                return Ok(());
            }

            // 5b. A reload moved the cell border decision: the daemon's
            //     record of this host follows it.
            self.flush_border_report(conn);

            // 6. Status: the slow-cadence polls, then the throttled re-query.
            if self.pump_status(conn).is_break() {
                return Ok(());
            }

            // 7. The flash clears about a second after it first rides a
            //    frame.
            self.tick_flash(std::time::Instant::now());

            // 8. Divider drag: apply the accumulated delta at frame
            //    cadence — one resize-pane per unapplied cell.
            self.apply_drag(conn);

            // 8b. Tell the panes' programs where the focus is now.
            self.report_focus(conn);

            // 9. Frame whatever accumulated, then wait for the next push.
            if self.pump_frame(conn, sink, stdin).is_break() {
                return Ok(());
            }
        }
    }

    /// Give the terminal back, stop, and take it again. False when the
    /// client was told to end while stopped.
    fn stop_and_resume(&mut self, sink: &mut dyn FlushSink) -> bool {
        use crate::mux::attach::lifecycle::Stopped;
        let kitty = &mut self.kitty;
        match crate::mux::attach::lifecycle::stop(|| {
            let images = kitty.invalidate();
            if !images.is_empty() {
                sink.write_raw(&images);
            }
            entry::RenderScreenGuard::write_exit();
            crate::mux::attach::TerminalGuard::give_back_host();
        }) {
            Stopped::SetUp => {
                if !crate::mux::attach::TerminalGuard::resume() {
                    return false;
                }
                entry::RenderScreenGuard::write_enter();
                self.pointer = Default::default();
                self.repaint_owed = true;
                // The host forgot the mode while stopped; it reports again
                // only on a change.
                self.host_focused = true;
                true
            }
            Stopped::CarryOn => true,
            Stopped::End => false,
        }
    }

    /// Pump step 6. 6a: a panel agent with no project yet — the host
    /// probe fills it on its 30 s sweep and broadcasts nothing, so
    /// re-query the roster on a slow cadence until every agent has one.
    /// 6b: the git badge — the status stream carries no event when a
    /// repo's branch or ahead/behind changes, so re-query on a slow
    /// cadence while the panel is up and the key is on (the daemon serves
    /// the rows from the refresher thread's cache — no git in the reply).
    ///
    /// Then the throttled re-query. Any %sessions-changed / %window-add /
    /// %window-close (and the other events whose payload lacks the fact)
    /// marked the state stale; one re-query per burst serves them all. A
    /// gone view lands up the tree (docs/MUX.md's %sessions-changed
    /// client contract): the shown window gone lands on the session's
    /// active window, the session gone on its workspace's landing
    /// session, the workspace gone on the daemon's active workspace. Only
    /// nothing left to show ends it — through the return value on the
    /// legacy path, through `status_inflight.end` on the async path (the snapshot
    /// reply's continuation raises it on the tick the reply arrives).
    fn pump_status(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> std::ops::ControlFlow<()> {
        if self.project_poll_due(std::time::Instant::now()) {
            self.status_inflight.dirty = true;
        }
        if self.git_poll_due(std::time::Instant::now()) {
            self.status_inflight.dirty = true;
        }
        if self.status_inflight.end
            || (self.status_inflight.dirty && self.refresh_status(conn) == EventOutcome::End)
        {
            self.end_reason.get_or_insert(EndReason::SessionEnded);
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    }

    /// Pump step 9: frame whatever accumulated (panes + the status row's
    /// own diff), then wait for the next push — the frame cadence floods
    /// coalesce into. But hold the frame while pushes keep arriving: a
    /// burst still streaming (htop's dialog redraw lands as dozens of
    /// chunks) framed a partial state and re-framed a millisecond later —
    /// the whole-screen flash-and-repaint of the manual-pass report. The
    /// extra drain costs one try_recv when idle; the 8 ms bound keeps a
    /// firehose pane from starving frames entirely. A held frame returns
    /// `Continue` without framing or waiting, so the loop re-runs every
    /// step against the new events.
    fn pump_frame(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
        stdin: &mut super::Stdin,
    ) -> std::ops::ControlFlow<()> {
        let mut handled = false;
        self.drain_pushes_counting(conn, &mut handled)?;
        let hold = *self
            .frame_hold_since
            .get_or_insert_with(std::time::Instant::now);
        if handled && hold.elapsed() < std::time::Duration::from_millis(8) {
            return std::ops::ControlFlow::Continue(());
        }
        self.frame_hold_since = None;
        self.bridge_pane_clipboard();
        self.frame(sink);
        self.wait_next_push(conn, stdin)
    }

    /// Bridge the focused pane's OSC 52 clipboard writes to the host
    /// terminal: a pane program's copy, local or over SSH, updates the pane
    /// emulator's clipboard state, and this re-emits the wire form to the
    /// host, once. A write made in a pane out of focus waits for the focus.
    /// The host's OSC 52 policy applies, the same contract the scroll-mode
    /// yank rides. A popup owns the input while it is up, so its writes are
    /// bridged instead.
    fn bridge_pane_clipboard(&mut self) {
        if self.renderer.popup.is_some() {
            self.bridge_popup_clipboard();
            return;
        }
        if !self.relay_clipboard {
            return;
        }
        let content = self
            .renderer
            .focused()
            .and_then(|pane| self.renderer.pane_terminal(pane))
            .and_then(|term| term.get_clipboard());
        if let Some(text) = content {
            self.send_osc52(&text);
        }
    }

    /// Pump step 1: route every queued daemon push. Breaks on `End` or a
    /// disconnected daemon (a clean exit-0 like passthrough's `%exit` path).
    fn drain_pushes(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> std::ops::ControlFlow<()> {
        let mut handled = false;
        self.drain_pushes_counting(conn, &mut handled)
    }

    /// [`Self::drain_pushes`] reporting whether any event was handled —
    /// the frame-hold's signal that the burst is still streaming.
    fn drain_pushes_counting(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        handled: &mut bool,
    ) -> std::ops::ControlFlow<()> {
        while let Some(event) = self.deferred.pop_front() {
            *handled = true;
            if self.handle_event(event) == EventOutcome::End {
                self.end_reason.get_or_insert(EndReason::SessionEnded);
                return std::ops::ControlFlow::Break(());
            }
        }
        loop {
            match conn.try_recv() {
                Ok(event) => {
                    *handled = true;
                    if self.handle_event(event) == EventOutcome::End {
                        self.end_reason.get_or_insert(EndReason::SessionEnded);
                        return std::ops::ControlFlow::Break(());
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {
                    return std::ops::ControlFlow::Continue(());
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.end_reason = Some(EndReason::ServerLost);
                    return std::ops::ControlFlow::Break(());
                }
            }
        }
    }

    /// Pump steps 1 and 2: pushes, replies, the work they parked, then
    /// the input that waited for it.
    fn pump_inbound(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
    ) -> Result<std::ops::ControlFlow<()>, String> {
        use std::ops::ControlFlow::{Break, Continue};
        // 1. Drain daemon pushes, then resolve arrived replies.
        if self.drain_pushes(conn).is_break() {
            return Ok(Break(()));
        }
        #[cfg(test)]
        if self.pending_cmds.arrive_before_replies {
            let _ = conn.send_checked_timeout("list-sessions", crate::mux::test_wait::CEILING);
        }
        // A push written ahead of a reply may have arrived since the drain.
        // Input, waiting or about to be read, needs what it says.
        if (self.dispatch_replies(conn) || !self.pending_cmds.input.is_empty())
            && self.drain_pushes(conn).is_break()
        {
            return Ok(Break(()));
        }
        self.drain_popup(conn);
        self.flash_stalled_daemon(conn, std::time::Instant::now());

        // 2. Parked work the event handlers queued (a layout re-fit,
        //    shared-selection follows), so this tick's input routes
        //    against the newest layout.
        if self.pump_pending(conn, sink)?.is_break() {
            return Ok(Break(()));
        }

        // 2b. Input that waited for a navigation, routed against the
        //     layout its landing left.
        if self.release_held_input(conn) {
            return Ok(Break(()));
        }
        Ok(Continue(()))
    }

    /// Pump steps 2 and 4: apply the parked work, then break when it
    /// ended the view.
    fn pump_pending(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
    ) -> Result<std::ops::ControlFlow<()>, String> {
        self.apply_pending(conn, sink)?;
        if std::mem::take(&mut self.pending_end) {
            return Ok(std::ops::ControlFlow::Break(()));
        }
        Ok(std::ops::ControlFlow::Continue(()))
    }

    /// Pump step 5: the daemon's window renders into the rows between the
    /// tab strip and the status bar, so the size report carries the
    /// content height.
    fn pump_resize(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
        current_size: &mut (u16, u16),
    ) -> Result<std::ops::ControlFlow<()>, String> {
        // Taken before the size is read, so that one resize repaints once.
        if crate::mux::attach::lifecycle::take_resize() {
            *current_size = (0, 0);
        }
        self.refresh_geometry();
        let content = self.geometry.frame_size();
        if content != *current_size {
            *current_size = content;
            self.resize_to(conn, content.0, content.1, sink)?;
            if std::mem::take(&mut self.pending_end) {
                return Ok(std::ops::ControlFlow::Break(()));
            }
            // A resize wiped the screen; the rows repaint whole.
            self.chrome.status_row.invalidate();
            self.draw_status_row();
            self.chrome.session_strip.invalidate();
            self.chrome.tab_strip.invalidate();
            self.draw_strips();
            self.fit_popup(conn);
        }
        Ok(std::ops::ControlFlow::Continue(()))
    }

    /// Pump step 9's wait: block until the next daemon push, the next
    /// stdin chunk, or one poll interval — whichever lands first. The
    /// stdin arm is the input-latency lever (card 01a19d78): the wait
    /// used to block on the daemon channel alone, so a host click waited
    /// out up to a full POLL tick before step 3 routed it. The stdin arm
    /// only wakes the tick — the chunk it consumes is parked on `Stdin`
    /// so step 3 sees it first, and all routing stays on the pump's
    /// step-3 path. Select picks randomly among ready arms, so a push and
    /// a click landing together serve both — the other stays queued for
    /// the next tick's drains.
    fn wait_next_push(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        stdin: &mut super::Stdin,
    ) -> std::ops::ControlFlow<()> {
        self.wait_next_push_with_tick(conn, stdin, crossbeam_channel::after(super::POLL))
    }

    /// [`Self::wait_next_push`] with the tick receiver in from the
    /// caller (production: the `after(POLL)` channel). The receiver
    /// seam is what lets a test park stdin ahead of a tick it fires
    /// itself instead of racing the fixed 16 ms bound (card 01a1d8e1).
    fn wait_next_push_with_tick(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        stdin: &mut super::Stdin,
        tick: crossbeam_channel::Receiver<std::time::Instant>,
    ) -> std::ops::ControlFlow<()> {
        crossbeam_channel::select! {
            recv(conn.notifications()) -> event => {
                match event {
                    Ok(event) => {
                        if self.handle_event(event) == EventOutcome::End {
                            self.end_reason.get_or_insert(EndReason::SessionEnded);
                            return std::ops::ControlFlow::Break(());
                        }
                    }
                    // Empty + disconnected: the reader thread ended and
                    // dropped the sender — the connection-ended signal
                    // (the recv-family disconnect contract).
                    Err(_) => {
                        self.end_reason = Some(EndReason::ServerLost);
                        return std::ops::ControlFlow::Break(());
                    }
                }
            }
            recv(stdin.wake_rx()) -> msg => stdin.stash_wake(msg),
            recv(tick) -> _ => {}
        }
        self.dispatch_replies(conn);
        self.drain_popup(conn);
        std::ops::ControlFlow::Continue(())
    }

    /// Perform the work parked in [`PendingWork`], in its fixed order: a
    /// layout re-fit (new, resized and respawned panes replay), the shared-selection
    /// follows, then a grid refit. No select is ever sent for a follow:
    /// the daemon already moved the shared pointer, and a re-select would
    /// echo the notification back as a loop.
    fn apply_pending(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        sink: &mut dyn FlushSink,
    ) -> Result<(), String> {
        let mut replay = Vec::new();
        let mut focus_after = None;
        if let Some(layout) = self.pending.layout.take() {
            // The `%layout-change` was consumed in stream order, so there
            // is no race list: the panes new to the renderer replay, and
            // the resized ones.
            // If the layout lagged a reseed, its target focus is parked
            // here. The layout install alone falls back to the first pane.
            focus_after = self.pending.layout_focus.take();
            replay = self.install_layout(layout, &[]);
        }
        // Joined to the layout's replays, so a pane is asked for once.
        for pane in std::mem::take(&mut self.pending.respawned) {
            // A respawned pane holds nothing copy mode pointed at.
            if self.modals.copy_pane() == Some(pane) {
                self.leave_copy_mode();
            }
            self.renderer.reset_pane(pane);
            if !replay.contains(&pane) {
                replay.push(pane);
            }
        }
        if !replay.is_empty() {
            self.replay_panes(conn, &replay);
        }
        if let Some(p) = focus_after {
            self.renderer.focus(p);
        }
        // A roster click's landing is in flight: its own switch broadcasts
        // park follows aimed at the landing's own target, and one consumed
        // before the reply would re-seed the window's first pane and veto
        // the clicked-pane landing (the follow race; card 01a1995a6).
        // Deferred consumption, keyed on the reply token: once the reply
        // dispatches, the token leaves the table and this clears itself.
        if let Some(token) = self.click_landing {
            if !self.pending_cmds.contains(token) {
                self.click_landing = None;
            }
        }
        let landing_in_flight = self.click_landing.is_some();
        if !landing_in_flight {
            if let Some(window) = self.pending.follow_window.take() {
                if window != self.window && self.nav_landing.as_deref() != Some(&window) {
                    self.reseed_window(conn, &window, false);
                }
            }
            if let Some(session) = self.pending.follow_session.take() {
                if let Some(window) = session_active_window(conn, &session) {
                    if window != self.window && self.nav_landing.as_deref() != Some(&window) {
                        self.reseed_window(conn, &window, false);
                    }
                }
            }
        }
        // Before the refit: a chrome option the re-apply changed parks
        // `grid_refit`, which the block below then performs this pass.
        if std::mem::take(&mut self.pending.config_changed) {
            self.on_config_changed();
            self.report_colors(conn, self.overrides_colors());
        }
        if std::mem::take(&mut self.pending.grid_refit) {
            // The toggle that parked this moved the status bar or the
            // side panel: re-derive the frame before refitting to it. The
            // resize_to's repaint_all is what erases the vacated region.
            self.refresh_geometry();
            let (frame_w, frame_h) = self.geometry.frame_size();
            self.resize_to(conn, frame_w, frame_h, sink)?;
            // The refit keeps the strip's sections in place (ENH-044); the
            // re-query refreshes the active workspace mark.
            if self.sidebar.is_on() {
                self.refresh_sidebar(conn);
            }
            self.fit_popup(conn);
        }
        Ok(())
    }

    /// The pump's throttled status step: re-query the bar's facts, reuse
    /// the reply rows for the side panel and pane titles, and repaint the
    /// bar and the strip. A gone session lands up the tree
    /// ([`cascade_landing`]); `End` only when nothing is left to show —
    /// as the return value on the legacy per-fact path, through the
    /// snapshot continuation's `status_inflight.end` on the async path.
    fn refresh_status(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) -> EventOutcome {
        if conn.has_command_feature("client-snapshot", "v1") {
            // The snapshot is written without waiting (ENH-049): the pump
            // keeps reading stdin while the reply is owed, and the reply
            // applies as a continuation ([`Self::apply_status_snapshot`]).
            self.refresh_status_async(conn);
            return EventOutcome::Continue;
        }
        self.status_inflight.dirty = false;
        match self.refresh_status_facts(conn) {
            Ok(()) => {}
            // A wedged daemon: the stale bar stands. No immediate
            // re-dirty — an immediate re-issue queues behind the same
            // slow reply and freezes input for one 500 ms bound per
            // pump pass (the storm behind the "temporarily
            // unresponsive" reports). The next poll tick or event
            // re-queries.
            Err(status::StatusError::TimedOut) => {}
            Err(status::StatusError::SessionGone) => {
                let session = self.status.session_id.clone();
                let workspace = self.status.session_workspace.clone();
                match cascade_landing(conn, session.as_deref(), workspace.as_deref()) {
                    // The reseed refreshes the status itself.
                    Ok(Some(window)) if window != self.window => {
                        self.reseed_window(conn, &window, false);
                    }
                    // A failed landing retries on the next poll tick or
                    // event, not immediately (the same storm rule).
                    Err(_) => {}
                    _ => return EventOutcome::End,
                }
            }
            Err(status::StatusError::Query) => {} // stale state survives; the next mark retries
        }
        self.draw_status_row();
        // The strips ride the same queried state: window and session
        // add/close/rename refresh them here.
        self.draw_strips();
        EventOutcome::Continue
    }

    /// The async status refresh's issue half: write `client-snapshot`
    /// through [`Self::send_then`] and return — the pump keeps reading
    /// stdin while the reply is owed. One snapshot in flight at a time;
    /// a dirty mark landing mid-flight stays set, and the reply's
    /// application re-issues on a later tick. A reply still owed past
    /// [`status::STATUS_TIMEOUT`] is abandoned in place (the async
    /// TimedOut): the stale bar stands and nothing re-issues now — the
    /// next poll tick or event re-queries (the storm rule).
    fn refresh_status_async(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        if let Some(flight) = self.status_inflight.flight {
            if flight.since().elapsed() >= status::STATUS_TIMEOUT {
                self.status_inflight.abandon();
            }
            return;
        }
        self.status_inflight.begin(SnapshotFlight::Refresh {
            since: std::time::Instant::now(),
        });
        let window = self.window.clone();
        self.send_then(
            conn,
            &format!("client-snapshot -t {window}"),
            move |s, c, reply| {
                s.apply_status_snapshot(c, reply, window);
            },
        );
    }

    /// The status snapshot's reply continuation (runs on the pump tick
    /// the reply arrives, [`Self::dispatch_replies`]): apply the facts,
    /// refresh the chrome that rides them, and land up the tree on the
    /// SessionGone contract. `status_inflight.end` carries the nothing-left-
    /// to-show `End` to the pump's status step, which cannot get it as
    /// a return value any more.
    fn apply_status_snapshot(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        reply: Reply,
        window: String,
    ) {
        self.status_inflight.complete();
        // A reply for a window the view already left is stale: the
        // switch's reseed re-queries (the nav_current rule).
        if self.window != window {
            return;
        }
        let focused = self.renderer.focused().unwrap_or(0);
        match self.status.apply_snapshot_reply(&reply, focused) {
            Ok(workspaces) => {
                self.seed_transitions();
                if self.sidebar.is_on() {
                    self.install_panel_sections(&workspaces);
                }
                // The snapshot carried every pane title: query-free.
                let _ = self.refresh_pane_titles(conn);
            }
            Err(status::StatusError::SessionGone) => self.land_gone_view(conn),
            // Stale state survives; the next mark retries.
            Err(status::StatusError::Query) => {}
            Err(status::StatusError::TimedOut) => {} // not produced by the reply half
        }
        self.draw_status_row();
        self.draw_strips();
    }

    /// The SessionGone landing both snapshot continuations share (the
    /// pump's and the seed's, [`Self::apply_status_snapshot`] /
    /// [`super::session`]): land up the tree per the gone-view contract
    /// — the session's active window while the session survives, else
    /// the workspace's landing session, else the daemon's active
    /// workspace. The last snapshot's cached window list resolves the
    /// first candidate (the cached active one when it survives the gone
    /// window, else the first listed sibling) with no query, so a
    /// pathological daemon parks nothing extra on the landing path; a
    /// cache with no survivor — or a cached landing that died before it
    /// could be shown — walks the interactive ladder. Nothing left to
    /// show raises `status_inflight.end`, the pump-visible `End`: during the
    /// seed it ends the view on the next tick, the way the sync seed's
    /// `Ok(false)` did. A landing that resolves back to the shown
    /// window ends too.
    fn land_gone_view(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        if let Some(window) = self.status.cached_cascade_landing(&self.window) {
            let moved = self.reseed_window(conn, &window, true);
            if moved {
                return;
            }
        }
        self.land_gone_ladder(conn);
    }

    /// The interactive-ladder half of the gone-view landing, shared by
    /// [`Self::land_gone_view`] and the landing re-seed's continuation:
    /// the session's active window while the session survives, else the
    /// workspace's landing session, else the daemon's active workspace.
    /// A failed landing retries on the next poll tick or event, not
    /// immediately (the storm rule); nothing left to show raises
    /// `status_inflight.end`, the pump-visible `End`. A ladder landing that
    /// resolves to a window re-seeds as a landing (`Reseed { landing: true }`),
    /// so its own `SessionGone` walks the ladder again instead of the
    /// stale cache.
    fn land_gone_ladder(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        let session = self.status.session_id.clone();
        let workspace = self.status.session_workspace.clone();
        match cascade_landing(conn, session.as_deref(), workspace.as_deref()) {
            // The reseed refreshes the status itself.
            Ok(Some(window)) if window != self.window => {
                self.reseed_window_armed(conn, &window);
            }
            // A failed landing retries on the next poll tick or
            // event, not immediately (the same storm rule).
            Err(_) => {}
            _ => self.status_inflight.end = true,
        }
    }

    /// Keep the "daemon busy" cue up while the daemon owes replies and
    /// sends none.
    fn flash_stalled_daemon(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        now: std::time::Instant,
    ) {
        if conn.replies_stalled(now) && self.chrome.flash_text().is_none() {
            self.chrome.flash("daemon busy".to_string());
            self.draw_status_row();
        }
    }

    /// The flash's frame tick at `now` (injected so tests drive the
    /// clock): paint the row the tick a fresh flash arms (flash sites
    /// do not repaint the row themselves — a raised flash used to wait
    /// for an unrelated repaint and often cleared unseen), arm the
    /// deadline the first time a flash is seen, and clear the flash
    /// and repaint the status row once it passes.
    fn tick_flash(&mut self, now: std::time::Instant) {
        if self.chrome.tick(now) {
            self.draw_status_row();
        }
        if self.notify.toast_until.is_some_and(|until| now >= until) {
            self.notify.toast_until = None;
            self.renderer.set_toast(None);
        }
    }

    /// The shown window's `%layout-change`: the zoom cue, then the
    /// geometry diff parked for the pump.
    fn on_layout_change(&mut self, layout: &str, visible: &str, flags: &str) {
        // Zoom truth is per-window and the daemon's: another
        // client's zoom (or a select-away unzoom) reaches this one
        // only through the flags, and a one-pane zoom leaves the
        // geometry unchanged — so the cue updates outside the
        // geometry guard below.
        let zoomed = flags.contains('Z');
        if zoomed != self.zoomed {
            self.zoomed = zoomed;
            self.status_inflight.dirty = true;
        }
        // Ahead of the geometry guard: a change under a zoom leaves the
        // visible layout alone.
        self.record_tree(layout);
        match layout::parse_layout_triple(layout, visible, flags) {
            Ok(next) => {
                let skipped = self.pending.layout.take();
                if let Some(skipped) = &skipped {
                    self.renderer.mark_skipped_layout(skipped);
                }
                // A geometry change re-fit the daemon's panes; the
                // install and the replays it owes are the pump's step 2
                // (PendingWork), since replay needs the connection. A
                // burst leaves one install, of the newest layout.
                if skipped.is_some() || next != self.renderer.layout() {
                    self.pending.layout = Some(next);
                }
            }
            Err(err) => eprintln!("par-mux: {err}"),
        }
    }

    /// A `%window-pane-changed`: an external focus move on the shown
    /// window re-points the local highlight; on any other window it is
    /// chrome-only.
    fn on_window_pane_changed(&mut self, window_id: &str, pane_id: &str) {
        if window_id == self.window {
            if let Some(pane) = pane_id.strip_prefix('%').and_then(|p| p.parse().ok()) {
                self.renderer.focus(pane);
            }
        }
        self.status_inflight.dirty = true;
    }

    /// A `%session-window-changed`: the shared selection moved this
    /// session to another window — park the follow; the pump performs
    /// the reseed (the handler runs in the nonblocking drain, where the
    /// queries and replays a reseed needs are not available).
    fn on_session_window_changed(&mut self, session_id: &str, window_id: &str) {
        if self.status.session_id.as_deref() == Some(session_id) && window_id != self.window {
            self.pending.follow_window = Some(window_id.to_string());
        }
        self.status_inflight.dirty = true;
    }

    /// One daemon push. `End` on `%exit` (or the window's pane roster
    /// emptying, which leaves nothing to render).
    fn handle_event(&mut self, event: TmuxNotification) -> EventOutcome {
        match event {
            TmuxNotification::Output { pane_id, data, generation } => {
                self.feed_pane(&pane_id, &data, generation);
                EventOutcome::Continue
            }
            TmuxNotification::CellSize { width, height } => {
                self.renderer
                    .set_daemon_cell_px(Some((width.into(), height.into())));
                EventOutcome::Continue
            }
            TmuxNotification::ExtendedOutput { pane_id, data, .. } => {
                // Flow-control extended output carries no generation token,
                // so it feeds unfenced (the pre-fence behavior).
                self.feed_pane(&pane_id, &data, None);
                EventOutcome::Continue
            }
            TmuxNotification::LayoutChange {
                window_id,
                window_layout,
                window_visible_layout,
                window_raw_flags,
            } if window_id == self.window => {
                self.on_layout_change(&window_layout, &window_visible_layout, &window_raw_flags);
                EventOutcome::Continue
            }
            TmuxNotification::Exit { .. } => {
                self.end_reason = Some(EndReason::DaemonExited);
                EventOutcome::End
            }
            // The status facts that the payload does not carry (session
            // churn, window add/close, selection moves) re-query (the
            // contract's throttled re-query; one burst of events collapses
            // into one refresh — one `client-snapshot` round trip against
            // a daemon that advertises it).
            TmuxNotification::WindowPaneChanged { window_id, pane_id } => {
                self.on_window_pane_changed(&window_id, &pane_id);
                EventOutcome::Continue
            }
            TmuxNotification::SessionWindowChanged {
                session_id,
                window_id,
            } => {
                self.on_session_window_changed(&session_id, &window_id);
                EventOutcome::Continue
            }
            TmuxNotification::ClientSessionChanged { session_id, .. } => {
                // The displayed session moved (a workspace switch): park
                // the follow; the pump resolves the session's active
                // window by query and reseeds. Re-selecting here would
                // echo the notification back into a loop.
                self.pending.follow_session = Some(session_id.clone());
                self.status_inflight.dirty = true;
                EventOutcome::Continue
            }
            TmuxNotification::PaneTitleChanged { pane_id, title } => {
                self.on_pane_title_changed(&pane_id, &title);
                EventOutcome::Continue
            }
            TmuxNotification::PaneBorderColor { pane_id, color } => {
                self.on_pane_border_color(&pane_id, &color);
                EventOutcome::Continue
            }
            // Agent churn carries its own fact: patch the cached roster
            // and rebuild the side panel's agents section from it — no
            // re-query (ENH-043). The status row shows no agents.
            TmuxNotification::AgentStateChanged {
                pane_id,
                agent,
                state,
                ws,
                msg,
                ..
            } => {
                self.on_agent_changed(&pane_id, &agent, Some(&state), &ws, &msg);
                EventOutcome::Continue
            }
            TmuxNotification::AgentReleased { pane_id, agent } => {
                self.on_agent_changed(&pane_id, &agent, None, "", "");
                EventOutcome::Continue
            }
            TmuxNotification::PaneExited { pane_id, exit_code } => {
                self.on_pane_exited(&pane_id, exit_code);
                EventOutcome::Continue
            }
            TmuxNotification::PaneRespawned { pane_id } => {
                self.on_pane_respawned(&pane_id);
                EventOutcome::Continue
            }
            TmuxNotification::Notification { title, body } => {
                self.notify_adhoc(&title, &body);
                EventOutcome::Continue
            }
            // Neither the status row nor the side panel renders
            // telemetry, so a telemetry sample changes nothing this
            // client shows.
            TmuxNotification::AgentTelemetryChanged { .. } => EventOutcome::Continue,
            // Some client's reload made the daemon re-read the config:
            // the pump re-applies this client's `[client]` settings.
            TmuxNotification::ConfigChanged => {
                self.pending.config_changed = true;
                EventOutcome::Continue
            }
            TmuxNotification::WindowRenamed { window_id, name } => {
                self.on_window_renamed(&window_id, &name);
                EventOutcome::Continue
            }
            // A layout load swaps the tree under every client: a dialog
            // left up would act on panes that no longer exist.
            TmuxNotification::SessionsChanged if matches!(self.modals.current, Modal::Layouts(_)) => {
                self.leave_layouts();
                self.status_inflight.dirty = true;
                EventOutcome::Continue
            }
            TmuxNotification::SessionsChanged
            | TmuxNotification::WorkspacesChanged
            | TmuxNotification::SessionRenamed { .. }
            // A window another client added or closed changes the shown
            // session's tab roster; `new-window` sends no
            // `%sessions-changed`, so without these the tab strip missed
            // it (card 01a11bd1).
            | TmuxNotification::WindowAdd { .. }
            | TmuxNotification::WindowClose { .. }
            | TmuxNotification::ClientAttached { .. }
            | TmuxNotification::ClientLeft { .. } => {
                self.status_inflight.dirty = true;
                EventOutcome::Continue
            }
            // Everything else — lifecycle elsewhere, paste buffers — is
            // not this window renderer's concern yet.
            _ => EventOutcome::Continue,
        }
    }

    /// Stdin pump: parse tokens, route the prefix (d detaches, C-b C-b
    /// sends the literal), re-encode keys against the focused pane's
    /// input modes, and route mouse reports (click focus, wheel
    /// scrollback, pane-relative forwarding). Returns true to end the
    /// session.
    fn pump_stdin(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        stdin: &mut super::Stdin,
    ) -> bool {
        loop {
            match stdin.read_available() {
                None => return false,
                Some(Ok(bytes)) if bytes.is_empty() => return true, // EOF
                Some(Ok(bytes)) => {
                    if self.route_stdin_bytes(conn, &bytes) {
                        return true;
                    }
                }
                Some(Err(_)) => return true,
            }
        }
    }

    /// Report a change of the focused program to the ones that set mode
    /// 1004: the popup's pane, else the focused one, none while the host
    /// has no focus. The first one after attach gets no report; after a
    /// reconnect the focused one is told it has the focus.
    fn report_focus(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) {
        let popup = self
            .renderer
            .popup_terminal()
            .and(self.modals.popup.as_ref())
            .and_then(|open| open.pane);
        let shown = popup.or_else(|| self.renderer.focused());
        let now = shown.filter(|_| self.host_focused);
        let term = now.and_then(|pane| {
            self.renderer
                .popup_terminal()
                .filter(|_| popup == Some(pane))
                .or_else(|| self.renderer.pane_terminal(pane))
        });
        // Read on every call: the program may set or reset the mode.
        let owed = term.map(|term| term.report_focus_out());
        let gained = term.map_or_else(Vec::new, |term| term.report_focus_in());
        let Some(before) = &mut self.focus_receiver else {
            self.focus_receiver = now.map(|pane| Some((pane, owed.unwrap_or_default())));
            return;
        };
        if before.as_ref().map(|(pane, _)| *pane) == now {
            if let (Some((_, bytes)), Some(owed)) = (before, owed) {
                *bytes = owed;
            }
            return;
        }
        let left = std::mem::replace(before, now.map(|pane| (pane, owed.unwrap_or_default())));
        for (pane, bytes) in left.into_iter().chain(now.map(|pane| (pane, gained))) {
            if !bytes.is_empty() {
                self.forward_keys(conn, format!("%{pane}"), &bytes);
            }
        }
    }

    /// The client asked the host something, DA1 last.
    pub(super) fn expect_host_replies(&mut self) {
        self.chords
            .input_route
            .parser
            .expect_replies(std::time::Instant::now() + super::REPLY_WAIT);
    }

    /// Read what was held for replies that did not come. True ends the
    /// session.
    fn flush_overdue_replies(&mut self, conn: &mut crate::mux::attach::conn::AttachConn) -> bool {
        let parser = &mut self.chords.input_route.parser;
        parser.replies_overdue(std::time::Instant::now()) && self.route_stdin_bytes(conn, &[])
    }

    /// Tokenize one stdin burst through the session's persistent parser
    /// and route every token. Returns true to end the session.
    fn route_stdin_bytes(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        bytes: &[u8],
    ) -> bool {
        let tokens = self.chords.input_route.parser.feed(bytes);
        for report in self.chords.input_route.parser.take_host_reports() {
            self.on_host_report(conn, report);
        }
        for token in tokens {
            // Not input: it leaves the prefix, popups and modals alone.
            if let Token::Focus(focused) = token {
                self.host_focused = focused;
                continue;
            }
            // Behind an unresolved navigation, in the order typed.
            if self.input_held() || !self.pending_cmds.input.is_empty() {
                self.pending_cmds.input.push_back(token);
                continue;
            }
            if self.route_token(conn, token) || std::mem::take(&mut self.detach_requested) {
                return true;
            }
        }
        false
    }

    /// Route one input token. Returns true to end the session.
    fn route_token(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        token: Token,
    ) -> bool {
        // The prefix chord's keys may arrive as key sequences (CSI u,
        // CSI 27): they are chords all the same.
        let token = match token {
            Token::Key(ev) => match legacy_byte(&ev) {
                Some(byte)
                    if byte == self.chords.input_route.prefix
                        || self.chords.input_route.prefix_pending =>
                {
                    Token::Bytes(vec![byte])
                }
                _ => Token::Key(ev),
            },
            other => other,
        };
        // A paste already under way keeps its pane, whatever owns the
        // input now.
        if let Token::Paste { body, first, last } = &token {
            if *first {
                self.chords.input_route.open_paste = None;
            } else if self.continue_paste(conn, body, *last) {
                return false;
            }
        }
        // An open popup owns every input (herdr's session-modal
        // popup); its own router handles the prefix chords.
        if self.modals.popup_active() {
            match token {
                Token::Bytes(run) => {
                    if self.popup_route_plain(conn, &run) {
                        return true;
                    }
                }
                Token::Key(ev) => self.popup_route_key(conn, &ev),
                Token::Paste { body, last, .. } => self.popup_route_paste(conn, &body, last),
                Token::Mouse(_) => {}
                // An overlay owns the pointer: a drop moves nothing
                // (the route_mouse-style consumers get nothing).
                Token::Drop { .. } | Token::Focus(_) => {}
            }
            return false;
        }
        match token {
            Token::Bytes(run) => {
                if self.route_plain(&run, conn) {
                    return true;
                }
            }
            Token::Key(ev) => self.route_key(conn, &ev),
            Token::Mouse(mouse) => {
                self.route_mouse(conn, mouse);
            }
            Token::Paste { body, last, .. } => self.route_paste(conn, &body, last),
            Token::Drop { col, row } => self.pane_drop_report(conn, col, row),
            Token::Focus(_) => {}
        }
        false
    }
}

/// The byte a character key sends without any keyboard protocol: with Ctrl
/// its control byte, unmodified or shifted ASCII itself. `None` for every
/// other key, Alt chords among them.
fn legacy_byte(ev: &par_term_emu_core::keyboard::TermKeyEvent) -> Option<u8> {
    use par_term_emu_core::keyboard::{modifiers, TermKey};
    if ev.key() != TermKey::Char {
        return None;
    }
    let byte = u8::try_from(ev.codepoint).ok().filter(u8::is_ascii)?;
    match ev.modifiers {
        0 => Some(byte),
        modifiers::SHIFT => Some(byte.to_ascii_uppercase()),
        modifiers::CTRL => match byte {
            letter if letter.is_ascii_alphabetic() => Some(letter & 0x1f),
            b' ' | b'@' => Some(0),
            punct @ b'['..=b'_' => Some(punct - b'@'),
            _ => None,
        },
        _ => None,
    }
}

/// Why a render view ended without the user detaching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndReason {
    /// The daemon closed or died under the client: an error exit.
    ServerLost,
    /// The connection was lost and the daemon, still there, did not take a
    /// new one: an error exit.
    DaemonBusy,
    /// The daemon announced `%exit` (a graceful shutdown).
    DaemonExited,
    /// The shown session, and every session to land on, is gone.
    SessionEnded,
}

/// What handling one event told the pump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventOutcome {
    Continue,
    End,
}

#[cfg(test)]
mod tests;
