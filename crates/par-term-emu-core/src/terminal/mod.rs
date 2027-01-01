//! Terminal emulator implementation
//!
//! This module provides the main `Terminal` struct and its implementation,
//! split across multiple submodules for maintainability.

// Submodules
pub mod action;
mod apc_filter;
#[cfg(feature = "pty_session")]
mod respawn;
mod unfinished;
// Fuzz-only re-export (ENH-020): the module is pub(crate), the fuzz crate is
// an external path dependency, and cargo-fuzz is the only builder that sets
// the cfg.
#[cfg(fuzzing)]
pub use apc_filter::fuzz_apc_filter;
pub mod benchmarks;
pub mod clipboard;
mod colors;
pub mod compliance;
pub mod event;
mod event_broker;
// Consumed only by the Python event dicts and the FFI structured events.
#[cfg(any(feature = "python", feature = "ffi"))]
#[doc(hidden)]
pub mod event_fields;
mod export_snapshot;
pub mod file_transfer;
mod graphics;
pub mod image;
pub mod macros;
pub mod metrics;
mod mouse_api;
pub mod notification;
pub mod observer;
pub mod progress;
pub mod recording;
pub mod replay;
pub mod replay_snapshot;
pub mod screen;
pub mod search;
pub mod semantic_snapshot;
mod sequences;
pub mod shell_integration;
pub mod snapshot_manager;
mod state;
pub mod trigger;
mod write;
// Themed `impl Terminal` blocks split out of this hub file (ARC-003).
mod border_reclaim;
mod cell_border_api;
mod damage;
mod events_api;
mod host_config;
mod input;
mod keyboard_api;
mod modes_api;
mod notify_progress;
mod rect_api;
mod sixel_api;
mod title_badge;
mod tmux_api;
mod unicode_api;
mod zone_api;

// Re-export types as they're part of the public API
pub use benchmarks::TerminalBenchmarks;
pub use clipboard::{
    ClipboardEntry, ClipboardHistoryEntry, ClipboardOperation, ClipboardSlot, ClipboardSyncEvent,
    ClipboardTarget,
};
pub use colors::ResolvedCellColors;
pub use compliance::{ComplianceLevel, ComplianceReport, ComplianceTest};
pub use event::{BellEvent, CwdChange, ScreenClear, ShellEvent, TerminalEvent, TerminalEventKind};
pub(crate) use event_broker::EventBroker;
pub use event_broker::ObserverDispatchBatch;
#[cfg(test)]
pub(crate) use event_broker::{MAX_BELL_EVENTS, MAX_TERMINAL_EVENTS};
pub use export_snapshot::TextExportSnapshot;
pub use write::MAX_COMBINING_MARKS;

/// Largest side of a grid the constructors and resizes of the language
/// bindings accept.
pub const MAX_GRID_SIDE: usize = u16::MAX as usize;

/// Largest cell count of a grid the language bindings accept. Both screens are
/// allocated eagerly and a failed allocation aborts the process.
pub const MAX_GRID_CELLS: usize = 4_000_000;

/// Whether a binding may create or resize a grid of this size: both sides
/// non-zero and at most [`MAX_GRID_SIDE`], at most [`MAX_GRID_CELLS`] cells.
pub fn grid_size_supported(cols: usize, rows: usize) -> bool {
    cols != 0
        && rows != 0
        && cols <= MAX_GRID_SIDE
        && rows <= MAX_GRID_SIDE
        && cols.saturating_mul(rows) <= MAX_GRID_CELLS
}

/// Maximum undrained device-query response bytes retained (SEC-207). A
/// parse pass that would grow the queue past this drops the replies it
/// generated beyond it, so a query flood (`ESC[6n` …) into a terminal whose
/// host never drains responses cannot grow memory without bound. Bytes the
/// embedder pushes (`push_response`, uploads) are never dropped. A host that
/// drains every read never reaches it.
/// cap: Undrained device-query response bytes retained from processed output.
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024;
pub use file_transfer::{
    FileTransfer, FileTransferManager, TransferDirection, TransferId, TransferStatus,
};
pub(crate) use image::ITermMultipartState;
pub use image::{ImageFormat, ImagePlacement, ImageProtocol, InlineImage};
pub use macros::MacroEngine;
pub use metrics::{
    BenchmarkCategory, BenchmarkResult, BenchmarkSuite, EscapeSequenceProfile, FrameTiming,
    PerformanceMetrics, ProfileCategory, ProfilingData, TerminalStats,
};
pub use notification::{
    Notification, NotificationAlert, NotificationConfig, NotificationEvent, NotificationTrigger,
    Urgency,
};
pub use progress::{
    NamedProgressBar, ProgressBar, ProgressBarAction, ProgressBarCommand, ProgressState,
};
pub use recording::{
    RecordingEvent, RecordingEventType, RecordingExportFormat, RecordingFormat, RecordingSession,
};
pub use screen::{
    hsl_to_rgb, hsv_to_rgb, rgb_to_hsl, rgb_to_hsv, AnimationHint, ColorHSL, ColorHSV,
    ColorPalette, DamageRegion, JoinedLines, ReflowStats, RenderingHint, Selection, SelectionMode,
    ThemeMode, UpdatePriority, ZLayer,
};
pub use search::{DetectedItem, HyperlinkInfo, RegexMatch, RegexSearchOptions, SearchMatch};
pub use semantic_snapshot::{
    diff_screen_lines, diff_snapshots, Bookmark, CommandInfo, CwdChangeInfo, DiffChangeType,
    ExportFormat, LineDiff, ScrollbackStats, SemanticSnapshot, SnapshotDiff, SnapshotScope,
    ZoneInfo,
};
pub use shell_integration::{CommandExecution, CommandOutput, ShellIntegrationStats};
// State sub-structs live in `state` (ARC-003); re-exported so every
// `crate::terminal::*` path keeps resolving.
pub use keyboard_api::keyboard_push_sequences;
pub(crate) use state::{
    ApcPrefilterState, BadgeState, BellVolumeState, BookmarksState, BorderState, CharsetState,
    ClipboardState, ClipboardSyncState, ColorPaletteSnapshot, ColorThemeState, CommandHistoryState,
    DcsState, HostConfig, HyperlinkState, InlineImageState, KeyboardState, MarginState,
    MouseHistoryState, NotificationState, OutputBudgetState, ParseBuffers, PixelSizeState,
    PointerShapeState, ProfilingState, ProgressBellState, RecordingState, RenderingState,
    SavedCursorState, SearchState, SecurityFlagsState, ShellState, SyncMarker, SyncState,
    TerminalModes, TextAttributes, TitleState, TmuxState, UnicodeConfigState, MAX_SYNC_UPDATE_AGE,
    MAX_SYNC_UPDATE_BYTES,
};
pub use state::{AttributeChangeExtent, Charset, GraphicsState, DEFAULT_MAX_OSC_DATA_LENGTH};
// Generic helpers relocated to `crate::text_utils` (ARC-009); re-exported so
// the public `crate::terminal::*` paths keep resolving.
pub use crate::text_utils::{cells_to_text, html_escape, unix_millis};
pub use trigger::{
    ActionResult, Trigger, TriggerAction, TriggerEngine, TriggerHighlight, TriggerId, TriggerMatch,
    TriggerRegistry, TriggerSplitCommand, TriggerSplitDirection, TriggerSplitTarget,
};

// Imports
use crate::cell::CellFlags;
use crate::color::{Color, NamedColor};
use crate::cursor::Cursor;
use crate::graphics::kitty::KittyParser;
use crate::graphics::GraphicsStore;
use crate::graphics::PlacementBuffer;
use crate::grid::{Grid, ScreenPositions};
use crate::terminal::apc_filter::ApcFilterState;

use std::sync::atomic::Ordering;

const CLIPBOARD_TRUNCATION_SUFFIX: &str = " [truncated]";
/// Hard upper limit for clipboard content (10 MB), regardless of configured max_bytes
/// cap: Clipboard content bytes accepted from an OSC 52 sequence.
const MAX_CLIPBOARD_CONTENT_SIZE: usize = 10_485_760;

/// Truncate clipboard content in place to `max_bytes` (0 clears it), enforcing
/// the 10 MB hard cap and appending a truncation marker when cut.
pub fn sanitize_clipboard_content(content: &mut String, max_bytes: usize) {
    if max_bytes == 0 {
        content.clear();
        return;
    }

    // Enforce hard upper limit regardless of configured max_bytes
    let effective_max = max_bytes.min(MAX_CLIPBOARD_CONTENT_SIZE);

    if content.len() > effective_max {
        let suffix_len = CLIPBOARD_TRUNCATION_SUFFIX.len();
        let keep = effective_max.saturating_sub(suffix_len);
        content.truncate(content.floor_char_boundary(keep));
        if suffix_len <= effective_max {
            content.push_str(CLIPBOARD_TRUNCATION_SUFFIX);
        }
    }
}

/// How many bytes at the end of `bytes` start a UTF-8 character that needs
/// more bytes. Invalid bytes count as none.
fn incomplete_utf8_len(bytes: &[u8]) -> usize {
    for len in 1..=bytes.len().min(3) {
        let start = bytes.len() - len;
        if bytes[start] & 0xC0 != 0x80 {
            return match std::str::from_utf8(&bytes[start..]) {
                Err(err) if err.valid_up_to() == 0 && err.error_len().is_none() => len,
                _ => 0,
            };
        }
    }
    0
}

/// Get current timestamp in microseconds
pub fn get_timestamp_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

/// The start of an OSC 133 command-executed mark that carries its command.
const OSC133_C: &[u8] = b"133;C;";

/// The starts of the palette commands, which take any number of operands.
const OSC4: &[u8] = b"4;";
const OSC104: &[u8] = b"104;";

/// The starts of the commands whose text may hold any number of `;`: titles,
/// the working directory, hyperlinks and notifications.
const OSC_TEXT: [&[u8]; 8] = [b"0;", b"2;", b"7;", b"8;", b"9;", b"21;", b"99;", b"777;"];

/// Stands for a `;` inside the last OSC parameter vte keeps: a byte UTF-8
/// text never holds.
pub(crate) const FOLDED_SEMICOLON: u8 = 0xFF;

/// A terminal emulator covering VT100/VT220/VT320/VT420/VT520 sequences with
/// iTerm2 feature parity: scrollback, true color, Sixel/iTerm2/Kitty graphics,
/// mouse reporting, and shell integration.
///
/// State is grouped into `pub(crate)` sub-structs by feature area (ARC-001).
/// Feed input bytes through [`Terminal::process`] and query grid/cursor state
/// through the accessor methods.
pub struct Terminal {
    /// The primary terminal grid
    pub(crate) grid: Grid,
    /// Alternate screen grid
    pub(crate) alt_grid: Grid,
    /// Last damage generation observed by the built-in default consumer
    /// (`get_dirty_rows`/`mark_clean`). External consumers keep their own
    /// remembered generations and are unaffected by `mark_clean`.
    pub(crate) default_consumer_gen: u64,
    /// Whether we're using the alternate screen
    pub(crate) alt_screen_active: bool,
    /// Cursor position and state
    pub(crate) cursor: Cursor,
    /// Saved cursor for alternate screen
    pub(crate) alt_cursor: Cursor,
    /// Current SGR pen: fg/bg/underline color + cell flags (ARC-002 sub-struct)
    pub(crate) attrs: TextAttributes,
    /// DECSC/DECRC saved state of the primary and the alternate screen
    pub(crate) saved_state: [SavedCursorState; 2],
    /// Cell border table and wide-character variants (ARC-001 sub-struct)
    pub(crate) borders: BorderState,
    /// Window title, title stack, answerback string (ARC-001 sub-struct)
    pub(crate) title_state: TitleState,
    pub(crate) pointer_state: PointerShapeState,
    /// Synchronized update mode, buffer, disable-during-flush flag (ARC-001 sub-struct)
    pub(crate) sync_state: SyncState,
    /// Shell integration state, host/user, depth, command-output flag (ARC-001 sub-struct)
    pub(crate) shell_state: ShellState,
    /// DECSTBM/DECSLRM scroll + left/right margins (ARC-001 sub-struct)
    pub(crate) margins: MarginState,
    /// VT operational modes toggled by DECSET/DECRST-style sequences (ARC-001 sub-struct)
    pub(crate) modes: TerminalModes,
    /// Tab stops (columns where tab stops are set)
    pub(crate) tab_stops: Vec<bool>,
    /// Keyboard protocol flags, stacks, modifyOtherKeys mode (ARC-001 sub-struct)
    pub(crate) keyboard_state: KeyboardState,
    /// Response buffer for device queries (DA/DSR/etc). Parse-generated
    /// replies are capped at [`MAX_RESPONSE_BYTES`] per parse pass.
    pub(crate) response_buffer: Vec<u8>,
    /// Hyperlinks map, current ID, next ID (ARC-001 sub-struct)
    pub(crate) hyperlink_state: HyperlinkState,
    /// Unified graphics storage + Sixel limits + cell pixel dimensions +
    /// iTerm2 multipart transfer state + file transfer manager (ARC-001 sub-struct)
    pub(crate) graphics: GraphicsState,
    /// Sixel parser, DCS buffer, active flag, action char (ARC-001 sub-struct)
    pub(crate) dcs_state: DcsState,
    /// OSC 52 clipboard content, read flag, history, cap (ARC-001 sub-struct)
    pub(crate) clipboard_state: ClipboardState,
    /// Color theme: OSC-queryable colors + iTerm2-style rendering color prefs (ARC-001 sub-struct)
    pub(crate) theme: ColorThemeState,
    /// Notifications, config, events, silence/activity tracking (ARC-001 sub-struct)
    pub(crate) notifications_state: NotificationState,
    /// Progress bars + bell counter (ARC-001 sub-struct)
    pub(crate) progress_state: ProgressBellState,
    /// VTE parser instance (maintains state across process() calls)
    pub(crate) parser: vte::Parser,
    /// Kitty TGP APC pre-filter: filter state, payload accumulator, and
    /// reusable passthrough buffer (ARC-001 sub-struct)
    pub(crate) apc: ApcPrefilterState,
    /// Byte buffers a parse pass reuses: the OSC guard's scratch and the
    /// pending run of printable ASCII (ARC-001 sub-struct)
    pub(crate) parse_buffers: ParseBuffers,
    /// Long-lived Kitty TGP parser; reset between unrelated transmissions.
    pub(crate) kitty_parser: KittyParser,
    /// DECAWM delayed wrap: set after printing in last column
    pub(crate) pending_wrap: bool,
    /// Text-area pixel width and height (XTWINOPS 14; ARC-001 sub-struct)
    pub(crate) pixels: PixelSizeState,
    /// Embedder configuration carried whole across RIS (ARC-100)
    pub(crate) host: HostConfig,
    /// Security flags: OSC 7 acceptance + insecure-sequence disable (ARC-001 sub-struct)
    pub(crate) security_state: SecurityFlagsState,
    /// Terminal conformance level (VT100/VT220/VT320/VT420/VT520)
    pub(crate) conformance_level: crate::conformance_level::ConformanceLevel,
    /// VT520 DECSWBV/DECSMBV warning + margin bell volumes (ARC-001 sub-struct)
    pub(crate) bell_volumes: BellVolumeState,
    /// tmux control-protocol state (ARC-001 sub-struct)
    pub(crate) tmux: TmuxState,
    /// Event queue, observer registry, and dispatch bookkeeping (ARC-002 broker)
    pub(crate) events: EventBroker,
    /// Current selection state
    pub(crate) selection: Option<Selection>,
    /// Bookmarks and next bookmark ID (ARC-001 sub-struct)
    pub(crate) bookmarks_state: BookmarksState,
    /// Performance metrics and profiling state (ARC-001 sub-struct)
    pub(crate) profiling: ProfilingState,
    /// Mouse event/position history (ARC-001 sub-struct)
    pub(crate) mouse_history: MouseHistoryState,
    /// Rendering hints and damage regions (ARC-001 sub-struct)
    pub(crate) rendering: RenderingState,
    /// Regex search state (ARC-001 sub-struct)
    pub(crate) search: SearchState,
    /// Inline image storage (ARC-001 sub-struct)
    pub(crate) inline_image_state: InlineImageState,

    // === Feature 30: OSC 52 Clipboard Sync ===
    /// OSC 52 clipboard-sync state (ARC-001 sub-struct)
    pub(crate) clipboard_sync: ClipboardSyncState,

    // === Feature 31: Shell Integration++ ===
    /// Command/CWD execution history (ARC-001 sub-struct)
    pub(crate) command_history_state: CommandHistoryState,

    // === Feature 24: Terminal Replay/Recording ===
    /// Recording session, active flag, start timestamp (ARC-001 sub-struct)
    pub(crate) recording_state: RecordingState,

    // === Feature 38: Macro Recording and Playback ===
    /// Macro library and playback state (ARC-001 sub-struct)
    pub(crate) macros: macros::MacroState,

    // === Answerback String (ENQ response) ===
    /// Answerback handled by `title_state` (ARC-001 sub-struct)

    /// Unicode width configuration + normalization form (ARC-001 sub-struct)
    pub(crate) unicode_state: UnicodeConfigState,

    // === Badge Support (OSC 1337 SetBadgeFormat) ===
    /// OSC 1337 badge format + session variables (ARC-001 sub-struct)
    pub(crate) badge_state: BadgeState,

    // === Feature 18: Triggers & Automation ===
    /// Trigger & automation state (ARC-001 sub-struct; owned by `trigger`, ARC-102)
    pub(crate) triggers: trigger::TriggerState,

    // === ACS (Alternate Character Set) state ===
    /// G0/G1 charset designations and active slot (ARC-001 sub-struct)
    pub(crate) charset_state: CharsetState,

    // === Unified untrusted-output memory budget (ENH-062) ===
    /// Aggregate budget sub-struct: graphics store, iTerm2 multipart buffer,
    /// and file-transfer manager all reserve against one total (ARC-001)
    pub(crate) output_budget: OutputBudgetState,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal")
            .field("grid", &self.grid)
            .field("alt_grid", &self.alt_grid)
            .field("alt_screen_active", &self.alt_screen_active)
            .field("cursor", &self.cursor)
            .field("pending_wrap", &self.pending_wrap)
            .field("parser", &"<Parser>")
            .finish()
    }
}

impl Terminal {
    /// Create a new terminal with the default 10,000-line scrollback.
    pub fn new(cols: usize, rows: usize) -> Self {
        Self::with_scrollback(cols, rows, 10000)
    }

    /// Create a new terminal with custom scrollback size.
    ///
    /// Field defaults live with each sub-struct's `Default` impl (ARC-006);
    /// this constructor states only the geometry-derived fields: the grids,
    /// tab stops, margins, badge session variables, and pixel dimensions.
    pub fn with_scrollback(cols: usize, rows: usize, scrollback: usize) -> Self {
        // The alternate screen has no scrollback
        let grid = Grid::new(cols, rows, scrollback);
        Self::from_grids(cols, rows, grid, Grid::new(cols, rows, 0))
    }

    /// A new terminal around two blank `cols`x`rows` screens.
    fn from_grids(cols: usize, rows: usize, grid: Grid, alt_grid: Grid) -> Self {
        // Initialize tab stops at every 8 columns
        let mut tab_stops = vec![false; cols];
        for i in (0..cols).step_by(8) {
            tab_stops[i] = true;
        }

        let mut terminal = Self {
            grid,
            alt_grid,
            default_consumer_gen: 0,
            alt_screen_active: false,
            cursor: Cursor::new(),
            alt_cursor: Cursor::new(),
            attrs: TextAttributes::default(),
            saved_state: Default::default(),
            borders: BorderState::default(),
            title_state: TitleState::default(),
            pointer_state: PointerShapeState::default(),
            sync_state: SyncState::default(),
            shell_state: ShellState::default(),
            margins: MarginState::new(cols, rows),
            modes: TerminalModes::default(),
            tab_stops,
            keyboard_state: KeyboardState::default(),
            response_buffer: Vec::new(),
            hyperlink_state: HyperlinkState::default(),
            graphics: GraphicsState::default(),
            dcs_state: DcsState::default(),
            clipboard_state: ClipboardState::default(),
            theme: ColorThemeState::default(),
            progress_state: ProgressBellState::default(),
            parser: vte::Parser::new(),
            apc: ApcPrefilterState::default(),
            parse_buffers: ParseBuffers::default(),
            kitty_parser: KittyParser::new(),
            pending_wrap: false,
            // Pixel dimensions start derived from the cell count (10x20 per
            // cell), so CSI 14 t queries answer before a host sets them.
            pixels: PixelSizeState::derived(cols, rows),
            host: HostConfig::default(),
            security_state: SecurityFlagsState::default(),
            // VT520 conformance level - default to VT520 for maximum compatibility
            conformance_level: crate::conformance_level::ConformanceLevel::default(),
            // VT520 bell volume controls - default to moderate volume (4)
            bell_volumes: BellVolumeState::default(),
            tmux: TmuxState::default(),
            events: EventBroker::default(),
            selection: None,
            bookmarks_state: BookmarksState::default(),
            profiling: ProfilingState::default(),
            mouse_history: MouseHistoryState::default(),
            rendering: RenderingState::default(),
            search: SearchState::default(),
            inline_image_state: InlineImageState::default(),
            clipboard_sync: ClipboardSyncState::default(),
            command_history_state: CommandHistoryState::default(),
            notifications_state: NotificationState::default(),
            recording_state: RecordingState::default(),
            macros: macros::MacroState::default(),
            unicode_state: UnicodeConfigState::default(),
            badge_state: BadgeState {
                badge_format: None,
                announced: None,
                changed: false,
                host_edited: false,
                session_variables: crate::badge::SessionVariables::with_dimensions(
                    cols as u16,
                    rows as u16,
                ),
            },
            triggers: trigger::TriggerState::default(),
            charset_state: CharsetState::default(),
            output_budget: OutputBudgetState::default(),
        };
        terminal.wire_output_budget();
        terminal
    }

    /// Share the aggregate untrusted-output budget (ENH-062) with the two
    /// stores that enforce it. Called by the constructor and again after
    /// RIS, which replaces the graphics store wholesale (ARC-100).
    pub(crate) fn wire_output_budget(&mut self) {
        let budget = self.output_budget.budget.clone();
        self.graphics
            .graphics_store
            .set_shared_budget(budget.clone());
        self.graphics
            .file_transfer_manager
            .set_shared_budget(budget);
    }

    /// Return the currently-active character set (G0 or G1 based on SO/SI state).
    #[inline]
    pub(crate) fn active_charset(&self) -> Charset {
        if self.charset_state.active_g == 1 {
            self.charset_state.g1_charset
        } else {
            self.charset_state.g0_charset
        }
    }

    /// Get the active grid (primary or alternate based on current mode)
    pub fn active_grid(&self) -> &Grid {
        if self.alt_screen_active {
            &self.alt_grid
        } else {
            &self.grid
        }
    }

    /// Get the active grid mutably
    fn active_grid_mut(&mut self) -> &mut Grid {
        if self.alt_screen_active {
            &mut self.alt_grid
        } else {
            &mut self.grid
        }
    }

    /// Get the grid (always returns primary for scrollback access)
    pub fn grid(&self) -> &Grid {
        &self.grid
    }

    /// Get the alternate screen grid
    pub fn alt_grid(&self) -> &Grid {
        &self.alt_grid
    }

    /// Get the scrollback buffer content as text
    pub fn scrollback(&self) -> Vec<String> {
        export_snapshot::scrollback_lines(&self.grid)
    }

    /// Get the cursor
    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    /// Get terminal dimensions (of the ACTIVE screen)
    ///
    /// Returns (cols, rows) for whichever screen buffer is currently active
    /// to avoid stale dimensions when the alternate screen is in use.
    pub fn size(&self) -> (usize, usize) {
        let g = self.active_grid();
        (g.cols(), g.rows())
    }

    /// Resize the terminal
    ///
    /// A width change reflows the visible screen and the cursor follows its
    /// line ([`Grid::resize_with_cursor`]): afterwards it sits on the same
    /// column of the same logical line, or on the first row when the reflow
    /// pushed its own row into the scrollback. The saved cursor follows its
    /// line the same way when it was saved on the primary screen. The
    /// alternate screen never reflows, so its cursor
    /// is only clamped.
    ///
    /// A size with a zero dimension changes nothing.
    ///
    /// Ends with the same tail as [`Terminal::process`]: zones the reflow
    /// pushed off the scrollback floor are queued as `ZoneScrolledOut` and
    /// delivered to observers before this returns.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.resize_internal(cols, rows, None);
        self.finish_applied_actions();
    }

    /// [`Terminal::resize`] for a host whose viewport on the
    /// primary screen is scrolled to `viewport_top` (a buffer line,
    /// scrollback first). Returns the viewport's top line after the
    /// resize: with [`Terminal::set_xterm_resize`] it moves by xterm.js's
    /// rules (a viewport at the bottom stays there), otherwise it is the
    /// bottom.
    pub fn resize_with_viewport(&mut self, cols: usize, rows: usize, viewport_top: usize) -> usize {
        let top = self.resize_internal(cols, rows, Some(viewport_top));
        self.finish_applied_actions();
        top
    }

    /// [`Terminal::resize`] without invoking observer callbacks: the
    /// counterpart of [`Terminal::process_deferred`] for callers that hold
    /// an exclusive lock around the resize. Deliver the returned batch after
    /// releasing that lock.
    #[doc(hidden)]
    pub fn resize_deferred(&mut self, cols: usize, rows: usize) -> ObserverDispatchBatch {
        self.resize_internal(cols, rows, None);
        self.flush_evicted_zones();
        let batch = self.take_observer_dispatch_batch();
        self.cap_terminal_events();
        batch
    }

    fn resize_internal(&mut self, cols: usize, rows: usize, viewport_top: Option<usize>) -> usize {
        crate::debug_log!("TERMINAL_RESIZE", "Requested resize to {}x{}", cols, rows);

        self.badge_state.absorb_host_edits();

        // The screens refuse a zero size, so nothing else may take it.
        if cols == 0 || rows == 0 {
            let history = self.grid.scrollback_len();
            return viewport_top.map_or(history, |top| top.min(history));
        }

        if (self.grid.cols(), self.grid.rows()) != (cols, rows) {
            self.events
                .push(crate::terminal::TerminalEvent::SizeChanged(cols, rows));
        }

        // Reflow moves rows across the scrollback boundary; pending trigger
        // indices cannot follow that, so scan before it happens (ARC-064).
        self.flush_pending_trigger_rows();

        // Both grids re-mark every row below; sync first so those stamps
        // outrun any generation a consumer captured earlier (ENH-025).
        self.sync_damage_generations();

        let old_cols = self.grid.cols().max(1);
        let old_rows = self.grid.rows().max(1);

        let viewport_top = if self.host.xterm_resize {
            let resizes = (self.grid.cols(), self.grid.rows()) != (cols, rows);
            let oldest = self.grid.oldest_row();
            let viewport_top = self.resize_screens_xterm(cols, rows, viewport_top);
            // A reflow kept from an earlier resize must not be applied twice.
            if resizes {
                self.reflow_command_rows(oldest);
            }
            viewport_top
        } else {
            // The primary cursor follows its line through the reflow
            // (Grid::resize_with_cursor). While the alternate screen is shown
            // it waits in `alt_cursor`, and the pending wrap is the shown
            // screen's. The saved cursor follows too when it is a position of
            // the primary screen: one saved there, such as 1049's entry save
            // before a full-screen app takes over. A cursor the application
            // saved on the alternate screen belongs to a screen that does not
            // reflow, so it stays.
            let primary_active = !self.alt_screen_active;
            let primary_cursor = if primary_active {
                self.cursor
            } else {
                self.alt_cursor
            };
            let mut positions = ScreenPositions {
                cursor: (
                    primary_cursor.col,
                    primary_cursor.row,
                    primary_active && self.pending_wrap,
                ),
                saved: self.saved_state[0]
                    .saved_cursor
                    .map(|saved| (saved.col, saved.row)),
            };
            // Rows the primary scrolls off the top to keep its cursor's line
            // (`Grid::resize_with_cursor`); a width change reflows instead.
            let pushed = match rows.checked_sub(1) {
                Some(last) if cols == self.grid.cols() => primary_cursor.row.saturating_sub(last),
                _ => 0,
            };
            let history = self.grid.scrollback_len();
            let same_width = cols == self.grid.cols();
            let mut saved_wrap = self.saved_state[0].saved_dec.pending_wrap;
            let covered = self.graphics.graphics_store.primary_rows(old_rows);
            let screen_top = self.grid.screen_top_row();
            let moved_rows = self.grid.resize_with_saved_wrap(
                cols,
                rows,
                &mut positions,
                &mut saved_wrap,
                &covered,
            );
            self.scroll_images_off(PlacementBuffer::Primary, pushed, old_rows, history);
            if let Some((moved_rows, moved_ends)) = moved_rows {
                self.reflow_images(&moved_rows);
                let new_top = self.grid.screen_top_row() as isize;
                let moved = |abs: usize, map: &[isize]| {
                    let Some(index) = abs.checked_sub(screen_top) else {
                        return Some(abs);
                    };
                    let row = map.get(index).map_or(rows as isize, |&row| row);
                    usize::try_from(new_top + row.min(rows as isize - 1)).ok()
                };
                self.command_history_state
                    .move_output_rows(|abs| moved(abs, &moved_rows), |abs| moved(abs, &moved_ends));
            }
            let (col, row, pending_wrap) = positions.cursor;
            if primary_active {
                self.cursor.col = col;
                self.cursor.row = row;
                self.pending_wrap = pending_wrap && self.modes.auto_wrap;
            } else {
                self.alt_cursor.col = col;
                self.alt_cursor.row = row;
            }
            if let Some((col, row)) = positions.saved {
                let slot = &mut self.saved_state[0];
                if let Some(saved) = slot.saved_cursor.as_mut() {
                    // A save that moved up with its line keeps its wrap; a
                    // reflow says for itself whether it still does.
                    if same_width {
                        slot.saved_dec.pending_wrap &=
                            saved.col == col && saved.row.checked_sub(pushed) == Some(row);
                    } else {
                        slot.saved_dec.pending_wrap = saved_wrap;
                    }
                    saved.col = col;
                    saved.row = row;
                }
            }
            // The alt screen never reflows (see Grid::resize_without_reflow).
            // It keeps its cursor's line the same way, into no scrollback.
            let alt_cursor = if primary_active {
                &mut self.alt_cursor
            } else {
                &mut self.cursor
            };
            let dropped = match rows.checked_sub(1) {
                Some(last) if cols > 0 => alt_cursor.row.saturating_sub(last),
                _ => 0,
            };
            alt_cursor.row -= dropped;
            self.alt_grid.scroll_up(dropped);
            self.scroll_images_off(PlacementBuffer::Alternate, dropped, old_rows, 0);
            let slot = &mut self.saved_state[1];
            if let Some(saved) = slot.saved_cursor.as_mut() {
                // A save whose row left loses its wrap with it.
                slot.saved_dec.pending_wrap &= saved.row >= dropped;
                saved.row = saved.row.saturating_sub(dropped);
            }
            // A wrap ends if it is no longer at the edge.
            slot.saved_dec.pending_wrap &=
                slot.saved_cursor.is_some_and(|saved| saved.col + 1 == cols);
            self.alt_grid.resize_without_reflow(cols, rows);
            // Its rows keep their text, so a new width moves the edge.
            if !primary_active && cols != old_cols {
                self.pending_wrap = false;
            }
            self.grid.scrollback_len()
        };
        if cols > 0 && rows > 0 {
            self.graphics.graphics_store.drop_placements_from_row(rows);
        }
        // The regrid can advance one grid's clock past the other's; later
        // edits must stamp above both.
        self.sync_damage_generations();
        // Both grids' damage bitsets were resized and fully marked by their
        // resize calls: a resize reflows/redraws the whole screen, and a
        // damage-driven renderer (FFI readback) must repaint all of it.

        // Update pixel dimensions proportionally (10x20 per cell if not explicitly set)
        // This ensures CSI 14 t queries return valid pixel dimensions after resize
        self.pixels.resize(cols, rows);

        // Update session variables for badges
        self.badge_state
            .session_variables
            .set_dimensions(cols as u16, rows as u16);

        crate::debug_trace!(
            "TERMINAL_RESIZE",
            "Applied resize: primary={}x{}, alt={}x{}, pixels={}x{}",
            self.grid.cols(),
            self.grid.rows(),
            self.alt_grid.cols(),
            self.alt_grid.rows(),
            self.pixels.width,
            self.pixels.height
        );

        // Kept columns keep their tab stops; only new ones get the default.
        // (guard against zero-width terminal)
        if cols > 0 {
            let kept = self.tab_stops.len();
            self.tab_stops.resize(cols, false);
            for (col, stop) in self.tab_stops.iter_mut().enumerate().skip(kept) {
                *stop = col % 8 == 0;
            }
        }

        // A new size resets the scroll region to the full screen, as in xterm,
        // so a stale region cannot confine the new one. A resize to the same
        // size, such as a cell pixel report, keeps the program's region.
        if (self.grid.cols(), self.grid.rows()) != (old_cols, old_rows) {
            self.margins.scroll_region_top = 0;
            self.margins.scroll_region_bottom = rows.saturating_sub(1);
            crate::debug_log!(
                "TERMINAL_RESIZE",
                "Reset scroll region to full screen: 0-{}",
                self.margins.scroll_region_bottom
            );
        }

        // A new width forgets the left/right margins: a stale pair would
        // confine a wider screen to its old width.
        if cols != old_cols {
            self.margins.left_margin = 0;
            self.margins.right_margin = cols.saturating_sub(1);
        }

        // Ensure cursor is within bounds
        let (active_cols, active_rows) = self.size();
        self.cursor.col = self.cursor.col.min(active_cols.saturating_sub(1));
        self.cursor.row = self.cursor.row.min(active_rows.saturating_sub(1));
        self.alt_cursor.col = self.alt_cursor.col.min(active_cols.saturating_sub(1));
        self.alt_cursor.row = self.alt_cursor.row.min(active_rows.saturating_sub(1));

        self.charset_state.printed_in_last_column = false;
        self.badge_state.changed |= (cols, rows) != (old_cols, old_rows);
        self.badge_state.announce_change(&mut self.events);

        self.record_resize(cols, rows);
        viewport_top
    }

    /// Move the primary images with the rows a default-mode reflow moved.
    fn reflow_images(&mut self, moved_rows: &[isize]) {
        let evicted = self.grid.take_scrollback_evictions();
        let history = self.grid.scrollback_len();
        let keeps = self.grid.max_scrollback() > 0;
        let store = &mut self.graphics.graphics_store;
        // Stored anchors first: the lines the reflow pushes are counted from
        // the trimmed history.
        store.rebase_scrollback_after_shrink(evicted);
        store.follow_primary_rows(moved_rows);
        store.exchange_with_history(history, keeps);
    }

    /// Move `buffer`'s images up with the `lines` a height shrink scrolled off
    /// that screen. `history` is the scrollback length before they left.
    fn scroll_images_off(
        &mut self,
        buffer: PlacementBuffer,
        lines: usize,
        old_rows: usize,
        history: usize,
    ) {
        if lines == 0 {
            return;
        }
        let keeps = self.grid.max_scrollback() > 0;
        let store = &mut self.graphics.graphics_store;
        // A screen has no more lines than rows to scroll off.
        for line in 0..lines.min(old_rows) {
            let entered = keeps.then_some(history + line);
            store.scroll_buffer_up(buffer, old_rows - 1, entered);
        }
        let evicted = self.grid.take_scrollback_evictions();
        if evicted > 0 {
            self.graphics
                .graphics_store
                .rebase_scrollback_after_shrink(evicted);
        }
    }

    /// Move the command rows through the reflow of an xterm.js resize, which
    /// moves the zones itself. `oldest` was the oldest stored row before it.
    fn reflow_command_rows(&mut self, oldest: usize) {
        let grid = &self.grid;
        let Some(reflow) = grid.buffer_reflow() else {
            return;
        };
        let history = grid.scrollback_len();
        let len = history + grid.rows();
        let wraps = |line: usize| match line.checked_sub(history) {
            Some(row) => grid.is_line_wrapped(row),
            None => grid.is_scrollback_wrapped(line),
        };
        self.command_history_state.move_output_rows(
            |abs| {
                let trimmed = abs
                    .checked_sub(oldest)
                    .is_some_and(|line| reflow.follow(line).is_none());
                (!trimmed).then(|| reflow.start_row(oldest, len, abs))
            },
            |abs| Some(reflow.end_row(oldest, len, abs, wraps)),
        );
    }

    /// Resize both screens as xterm.js resizes its normal and
    /// alternate buffers (`Grid::resize_xterm`), moving each screen's
    /// cursor, the saved cursor of the active one and the on-screen images
    /// with their lines. A pending wrap ends, as xterm.js clamps its cursor
    /// into the last column. Returns the primary viewport's new top line.
    fn resize_screens_xterm(
        &mut self,
        cols: usize,
        rows: usize,
        viewport_top: Option<usize>,
    ) -> usize {
        use crate::grid::BufferPositions;

        // xterm.js ignores a resize to the size it has (a pending wrap stays pending).
        if (self.grid.cols(), self.grid.rows()) == (cols, rows) || cols == 0 || rows == 0 {
            return viewport_top.unwrap_or(self.grid.scrollback_len());
        }
        let old_cols = self.grid.cols();
        let primary_active = !self.alt_screen_active;
        // Each screen's save moves with that screen's lines.
        let positions_of = |cursor: &Cursor,
                            active: bool,
                            pending_wrap: bool,
                            saved: Option<Cursor>| BufferPositions {
            cursor_col: if active && pending_wrap {
                old_cols
            } else {
                cursor.col
            },
            cursor_row: cursor.row,
            saved_col: saved.map_or(0, |saved| saved.col),
            saved_row: saved.map_or(0, |saved| saved.row),
            viewport_top: 0,
        };
        // While the alternate screen is shown the primary cursor waits in `alt_cursor`.
        let (primary_cursor, alternate_cursor) = if primary_active {
            (self.cursor, self.alt_cursor)
        } else {
            (self.alt_cursor, self.cursor)
        };
        let [primary_saved, alternate_saved] =
            [0, 1].map(|screen| self.saved_state[screen].saved_cursor);
        let mut primary = positions_of(
            &primary_cursor,
            primary_active,
            self.pending_wrap,
            primary_saved,
        );
        let mut alternate = positions_of(
            &alternate_cursor,
            !primary_active,
            self.pending_wrap,
            alternate_saved,
        );
        let scrollback = self.grid.scrollback_len();
        let alt_scrollback = self.alt_grid.scrollback_len();
        // A shorter screen first drops the lines below the cursor: the screen
        // row where that cut starts, for each buffer.
        let old_rows = self.grid.rows();
        let cut_from = |cursor_row: usize| match rows < old_rows {
            true => rows.max(cursor_row + 1) as isize,
            false => isize::MAX,
        };
        let primary_cut = cut_from(primary.cursor_row);
        let alternate_cut = cut_from(alternate.cursor_row);
        primary.viewport_top = viewport_top.unwrap_or(scrollback);

        self.grid.resize_xterm(cols, rows, true, &mut primary);
        self.alt_grid
            .resize_xterm(cols, rows, false, &mut alternate);
        // Placements follow their own buffer's reflow: primary-owned ones even
        // while the alternate screen is shown, alt-owned ones with the
        // alternate screen's lines. The alternate reflow is kept for them now;
        // nothing else follows the alternate screen.
        let primary_reflow = self.grid.buffer_reflow();
        let alternate_reflow = self.alt_grid.take_buffer_reflow();
        if let Some(reflow) = primary_reflow {
            self.graphics
                .graphics_store
                .reflow_scrollback(|row| reflow.follow(row));
        }
        if primary_reflow.is_some() || alternate_reflow.is_some() {
            let new_base = self.grid.scrollback_len() as isize;
            let alternate_base = self.alt_grid.scrollback_len() as isize;
            let old_scrollback = scrollback as isize;
            let old_alternate_scrollback = alt_scrollback as isize;
            // Where the reflow moved a top edge: the nearest surviving line at
            // or above it, or for a line trimmed off the top, its old line
            // number less the trimmed count.
            let follow = |reflow: Option<&crate::grid::BufferReflow>,
                          old_scrollback: isize,
                          new_base: isize,
                          cut: isize,
                          top: isize|
             -> isize {
                // A cut line's image goes past the screen to be dropped.
                if top >= cut {
                    return rows as isize;
                }
                let Some(reflow) = reflow else {
                    return top;
                };
                let old = old_scrollback + top;
                let last = reflow.lines.len() as isize - 1;
                // A narrower reflow cuts lines off the bottom too: nothing at
                // or below the line survived, and no lines could join.
                if cols <= old_cols
                    && (reflow.trimmed as isize..=last).contains(&old)
                    && reflow.lines[old as usize..].iter().all(Option::is_none)
                {
                    return rows as isize;
                }
                let line = if (0..=last).contains(&old) {
                    reflow.follow(old as usize).map(|line| line as isize)
                } else {
                    None
                };
                line.unwrap_or(old - reflow.trimmed as isize) - new_base
            };
            self.graphics.graphics_store.move_placements(
                |top| follow(primary_reflow, old_scrollback, new_base, primary_cut, top),
                |top| {
                    follow(
                        alternate_reflow.as_ref(),
                        old_alternate_scrollback,
                        alternate_base,
                        alternate_cut,
                        top,
                    )
                },
            );
            // Lines cross between history and screen, their images with them.
            self.graphics
                .graphics_store
                .exchange_with_history(new_base as usize, self.grid.max_scrollback() > 0);
        }

        let place = |cursor: &mut Cursor, positions: &BufferPositions| {
            cursor.col = positions.cursor_col;
            cursor.row = positions.cursor_row;
        };
        if primary_active {
            place(&mut self.cursor, &primary);
            place(&mut self.alt_cursor, &alternate);
        } else {
            place(&mut self.alt_cursor, &primary);
            place(&mut self.cursor, &alternate);
        }
        for (slot, moved) in self.saved_state.iter_mut().zip([&primary, &alternate]) {
            if let Some(saved) = slot.saved_cursor.as_mut() {
                // A wrap ends if it moved, or a new width leaves it off the edge.
                slot.saved_dec.pending_wrap &= (saved.col, saved.row)
                    == (moved.saved_col, moved.saved_row)
                    && (cols == old_cols || moved.saved_col + 1 == cols);
                saved.col = moved.saved_col;
                saved.row = moved.saved_row;
            }
        }
        self.pending_wrap = false;
        primary.viewport_top
    }

    /// Check if synchronized updates mode is enabled
    pub fn synchronized_updates(&self) -> bool {
        self.sync_state.synchronized_updates
    }

    /// Flush the synchronized update buffer, delivering observer events
    /// inline.
    pub fn flush_synchronized_updates(&mut self) {
        if self.replay_synchronized_buffer() {
            self.finish_applied_actions();
        }
    }

    /// [`Terminal::flush_synchronized_updates`] without invoking observer
    /// callbacks: deliver the returned batch after releasing any lock held
    /// around this call, as for [`Terminal::process_deferred`].
    #[must_use = "the batch holds the observer events until delivered"]
    pub fn flush_synchronized_updates_deferred(&mut self) -> ObserverDispatchBatch {
        if !self.replay_synchronized_buffer() {
            return ObserverDispatchBatch::default();
        }
        self.finish_applied_actions_deferred()
    }

    /// Parse the buffered synchronized update, leaving its events queued for
    /// the caller to deliver. Returns `false` when there was nothing to do.
    pub(crate) fn replay_synchronized_buffer(&mut self) -> bool {
        // Every `?2026l` calls this, mostly with nothing held: such a call
        // must not open a new pass in the middle of the running one.
        if self.sync_state.update_buffer.is_empty() {
            return false;
        }
        self.borders.begin_pass();
        let responses_before = self.response_buffer.len();
        let replayed = self.parse_buffered_update();
        self.cap_parsed_responses(responses_before);
        replayed
    }

    /// [`Terminal::replay_synchronized_buffer`] as part of a parse pass.
    fn parse_buffered_update(&mut self) -> bool {
        if self.sync_state.update_buffer.is_empty() {
            return false;
        }
        let buffer = std::mem::take(&mut self.sync_state.update_buffer);
        self.sync_state.buffering_since = None;
        crate::debug_log!("SYNC_UPDATE", "Flushing buffer ({} bytes)", buffer.len());
        // Process the buffered data without synchronized mode
        let saved_mode = self.sync_state.synchronized_updates;
        self.sync_state.sync_update_explicitly_disabled = false;
        self.sync_state.synchronized_updates = false;
        self.parse_now(&buffer);

        // Restore only if it was originally enabled and not explicitly disabled
        if saved_mode
            && !self.sync_state.sync_update_explicitly_disabled
            && !self.sync_state.synchronized_updates
        {
            self.sync_state.synchronized_updates = true;
        }
        true
    }

    /// Get the grid with scrollback applied (for screenshots/export)
    #[cfg(feature = "screenshot")]
    pub(crate) fn grid_with_scrollback(&self, scrollback_offset: usize) -> Grid {
        let grid = self.active_grid();
        let (cols, rows) = self.size();
        let scrollback_len = grid.scrollback_len();

        let mut view = Grid::new(cols, rows, 0); // No scrollback needed for the view

        for row in 0..rows {
            let abs_row = (scrollback_len + row).saturating_sub(scrollback_offset);
            if abs_row < scrollback_len {
                if let Some(line) = grid.scrollback_line(abs_row) {
                    for (col, cell) in line.iter().enumerate() {
                        view.set(col, row, cell.clone());
                    }
                }
            } else {
                let grid_row = abs_row - scrollback_len;
                if grid_row < rows {
                    if let Some(line) = grid.row(grid_row) {
                        for (col, cell) in line.iter().enumerate() {
                            view.set(col, row, cell.clone());
                        }
                    }
                }
            }
        }

        view
    }

    /// Drain and return pending responses
    pub fn drain_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.response_buffer)
    }

    /// The pending responses, without draining them.
    #[cfg(feature = "ffi")]
    pub fn pending_responses(&self) -> &[u8] {
        &self.response_buffer
    }

    /// Check if there are pending responses
    pub fn has_pending_responses(&self) -> bool {
        !self.response_buffer.is_empty()
    }

    /// Get the URL for a hyperlink ID
    pub fn get_hyperlink_url(&self, id: u32) -> Option<String> {
        self.hyperlink_state.hyperlinks.get(&id).cloned()
    }

    /// Run the Kitty APC pre-filter on `data` and feed the non-APC remainder
    /// to the VTE parser.
    ///
    /// vte 0.15 does not deliver APC payload bytes to `Perform`, so Kitty
    /// graphics sequences (`ESC _ G ... ST`) must be intercepted before they
    /// reach the parser. Each completed Kitty APC payload is forwarded to
    /// [`KittyParser::parse_chunk`]; once the final chunk arrives (the APC
    /// did not request more chunks via `m=1`), [`KittyParser::build_graphic`]
    /// commits the result into [`GraphicsStore`]. Errors during parsing
    /// reset the Kitty parser and discard the payload — they never panic.
    fn filter_apc_and_advance(&mut self, data: &[u8]) {
        // Fast path (ARC-008): if the APC filter is idle and this chunk has no
        // ESC byte, no APC sequence can begin here — feed the bytes straight to
        // vte, skipping the passthrough copy and the filter pass entirely.
        if self.apc.filter == ApcFilterState::Outside && !data.contains(&0x1b) {
            self.advance_parser(data);
            return;
        }

        // Filter path. Reuse the passthrough buffer's capacity across calls
        // (ARC-008) instead of reallocating `Vec::with_capacity(data.len())`
        // on every `process()`. Take it out of `self` so feeding it to vte
        // below doesn't alias a `&mut self` borrow.
        let mut passthrough = std::mem::take(&mut self.apc.passthrough);
        passthrough.clear();
        // Record (passthrough_offset, payload) pairs so each APC is processed
        // with the cursor state produced by the passthrough bytes that
        // precede it in the stream (e.g. Herdr's CSI row;col H before each a=p).
        let mut completed_with_offsets: Vec<(usize, Vec<u8>)> = Vec::new();

        apc_filter::feed(
            &mut self.apc.filter,
            &mut self.apc.buffer,
            data,
            &mut passthrough,
            |apc, offset| {
                completed_with_offsets.push((offset, apc.payload.to_vec()));
            },
        );

        // Process each APC with the cursor state from its preceding
        // passthrough bytes, then advance the remaining tail.
        let mut prev_offset = 0;
        for (offset, payload_bytes) in completed_with_offsets {
            if offset > prev_offset {
                self.advance_parser(&passthrough[prev_offset..offset]);
            }
            prev_offset = offset;
            self.end_held_character();
            self.handle_kitty_apc_payload(&payload_bytes);
        }

        // Feed the remaining passthrough tail to vte, then return the
        // (capacity-reused) buffer to the field for the next call.
        if prev_offset < passthrough.len() {
            self.advance_parser(&passthrough[prev_offset..]);
        }
        // What the filter holds back began with an ESC, after a held character.
        if self.apc.filter != ApcFilterState::Outside {
            self.end_held_character();
        }
        self.apc.passthrough = passthrough;
    }

    /// Feed one completed Kitty APC payload to the Kitty parser and act on
    /// the result: query replies, graphic placement, and the q= reply matrix.
    ///
    /// The graphics protocol allows other escape codes between the chunks
    /// of a transmission (m=1), including chunks of other transmissions, so
    /// one parser cannot hold them all: a probe (`a=q`), put (`a=p`),
    /// delete, or a rival header would overwrite the accumulated chunks.
    /// Every open transmission is therefore parked between its chunks,
    /// keyed by image id, and a payload first makes the transmission it
    /// continues the live one ([`KittyParser::resume_transmission`]); a
    /// payload naming no open transmission, such as a probe, runs on the
    /// fresh live parser and leaves the parked ones alone. Whatever is
    /// still open afterwards is parked again
    /// ([`KittyParser::park_transmission`]).
    // Out of line and cold: inlined into `filter_apc_and_advance` this body
    // bloats `process()`, whose plain-text path never sees an APC.
    #[cold]
    #[inline(never)]
    fn handle_kitty_apc_payload(&mut self, payload_bytes: &[u8]) {
        if !self.security_state.graphics_enabled {
            return;
        }
        // Kitty payloads are ASCII text (key=value pairs + base64). Any
        // non-UTF-8 byte indicates a malformed APC; reset and skip.
        let payload = match std::str::from_utf8(payload_bytes) {
            Ok(s) => s,
            Err(_) => {
                self.kitty_parser.reset();
                return;
            }
        };

        self.kitty_parser.resume_transmission(payload);
        self.run_kitty_command(payload);
        self.kitty_parser.park_transmission();
    }

    /// Dispatch one Kitty payload against `self.kitty_parser`: chunk
    /// accumulation plus the completion matrix (query replies, graphic
    /// placement, error replies, reset-on-final).
    #[cold]
    #[inline(never)]
    fn run_kitty_command(&mut self, payload: &str) {
        match self.kitty_parser.parse_chunk(payload) {
            Ok(true) => {
                // More chunks expected (m=1) — keep state, await next APC.
            }
            Ok(false) => {
                // Final chunk. A query (a=q) is checked and stores nothing;
                // other actions go to build_graphic. Errors here are
                // non-fatal: they become graphics replies per the spec's q=
                // matrix below.
                let position = (self.cursor.col, self.cursor.row);
                let mut failure: Option<crate::graphics::GraphicsError> = None;
                let dropped_before = self.graphics.graphics_store.dropped_count();
                if self.kitty_parser.action == crate::graphics::kitty::KittyAction::Delete {
                    self.kitty_parser.abort_transmissions();
                }
                let result =
                    if self.kitty_parser.action == crate::graphics::kitty::KittyAction::Query {
                        self.kitty_parser
                            .check_query(&self.graphics.graphics_store)
                            .map(|()| crate::graphics::kitty::KittyGraphicResult::None)
                    } else {
                        // reset() clears it, so it is handed over per command.
                        self.kitty_parser.cell_dimensions = self.graphics.cell_dimensions;
                        self.kitty_parser
                            .build_graphic(position, &mut self.graphics.graphics_store)
                    };
                match result {
                    Ok(crate::graphics::kitty::KittyGraphicResult::Graphic(mut graphic)) => {
                        let (cell_width, cell_height) = self.graphics.cell_dimensions;
                        graphic.set_cell_dimensions(cell_width, cell_height);
                        let span_rows = graphic.cell_span(cell_width, cell_height).1;
                        let image_id = graphic.id;
                        let row = graphic.position.1;
                        // A relative placement never moves the cursor.
                        let relative = graphic.parent_image_id.is_some();
                        self.add_placement(graphic);
                        // Graphic landed on screen: notify like the Sixel
                        // (DCS) and iTerm2 inline paths do, so observers
                        // and streaming graphics subscribers hear kitty
                        // placements too. Row is the placement row,
                        // captured before any cursor move.
                        self.events
                            .push(crate::terminal::TerminalEvent::GraphicsAdded { image_id, row });
                        if !relative && !self.kitty_parser.suppress_cursor_move {
                            // Kitty TGP: a placement at the cursor moves it
                            // to the first line below the image unless C=1
                            // suppresses the move. Written through the
                            // normal newline path so the scroll region and
                            // scrollback promotion apply exactly as they
                            // do for a multi-row text write. Virtual
                            // placements (U=1) never move the cursor.
                            self.advance_past_image(span_rows);
                        }
                    }
                    Ok(
                        crate::graphics::kitty::KittyGraphicResult::VirtualPlacement { .. }
                        | crate::graphics::kitty::KittyGraphicResult::None,
                    ) => {}
                    Err(crate::graphics::GraphicsError::ImageTooLarge(pixels, max)) => {
                        // A size/budget refusal: publish the unified
                        // budget event (ENH-062) so an oversized
                        // payload is visible alongside the per-store
                        // diagnostics. The error carries the attempted
                        // pixel count; the RGBA cost is 4 bytes/px.
                        let bytes = pixels.saturating_mul(4);
                        self.output_budget.report_exceeded(
                            &mut self.events,
                            crate::graphics::budget::BudgetStore::Graphics,
                            bytes,
                        );
                        failure = Some(crate::graphics::GraphicsError::ImageTooLarge(pixels, max));
                    }
                    Err(err) => {
                        crate::debug_log!("KITTY", "kitty command failed: {}", err);
                        failure = Some(err);
                    }
                }
                let dropped_after = self.graphics.graphics_store.dropped_count();
                if dropped_after > dropped_before {
                    self.output_budget.report_exceeded(
                        &mut self.events,
                        crate::graphics::budget::BudgetStore::Graphics,
                        0,
                    );
                }
                // Reply on the graphics channel per the spec's
                // quietness matrix: q=0 sends OK responses for
                // successful commands and error responses for
                // failures, q=1 suppresses the OK responses only,
                // q=2 suppresses all replies. Error codes are
                // ENOENT for unknown ids and EINVAL for malformed
                // commands; the response echoes the command's
                // i=/p= keys (see KittyParser::response_id_prefix).
                self.reply_to_kitty_command(failure.as_ref());
                self.kitty_parser.reset();
            }
            Err(err) => {
                // Malformed chunk: EINVAL reply per the q= matrix (q=2
                // suppresses), then reset and continue.
                self.reply_to_kitty_command(Some(&err));
                self.kitty_parser.reset();
            }
        }
    }

    /// Answer the live kitty command as kitty does: only one that names an
    /// image (a query is answered without one), and never an OK
    /// for a delete. An unwanted answer reaches the program's input, where a
    /// shell shows it as typed text.
    fn reply_to_kitty_command(&mut self, failure: Option<&crate::graphics::GraphicsError>) {
        let parser = &self.kitty_parser;
        let query = parser.action == crate::graphics::kitty::KittyAction::Query;
        if parser.image_id.is_none_or(|id| id == 0) && !query {
            return;
        }
        let reply = match failure {
            Some(err) if parser.quietness < 2 => {
                parser.error_response(err.kitty_code(), &err.kitty_message())
            }
            None if parser.quietness == 0
                && parser.action != crate::graphics::kitty::KittyAction::Delete =>
            {
                parser.ok_response()
            }
            _ => return,
        };
        self.response_buffer.extend_from_slice(reply.as_bytes());
    }

    /// Feed output bytes to the parser, never splitting a UTF-8 character
    /// between two calls: vte 0.15 drops text after a character that arrives
    /// in two parts.
    fn advance_parser(&mut self, mut bytes: &[u8]) {
        let mut held = self.parse_buffers.utf8_tail_len as usize;
        if held == 0 && bytes.last().is_none_or(u8::is_ascii) {
            return self.feed_parser(bytes);
        }
        if held > 0 {
            let mut tail = self.parse_buffers.utf8_tail;
            while held < tail.len() && incomplete_utf8_len(&tail[..held]) == held {
                let Some((&byte, rest)) = bytes.split_first() else {
                    break;
                };
                if byte & 0xC0 != 0x80 {
                    break;
                }
                tail[held] = byte;
                held += 1;
                bytes = rest;
            }
            if bytes.is_empty() && incomplete_utf8_len(&tail[..held]) == held {
                self.parse_buffers.utf8_tail = tail;
                self.parse_buffers.utf8_tail_len = held as u8;
                return;
            }
            self.parse_buffers.utf8_tail_len = 0;
            self.feed_ended(&tail[..held]);
        }
        let (complete, cut) = bytes.split_at(bytes.len() - incomplete_utf8_len(bytes));
        self.feed_ended(complete);
        self.parse_buffers.utf8_tail[..cut.len()].copy_from_slice(cut);
        self.parse_buffers.utf8_tail_len = cut.len() as u8;
    }

    /// Feed bytes that end where no later input can complete a character:
    /// each one cut off at their end is broken. A snapshot does not see what
    /// vte holds of one, so between sequences it gets the replacement
    /// character now instead. Inside a sequence the bytes pass unchanged.
    fn feed_ended(&mut self, bytes: &[u8]) {
        let mut end = bytes.len();
        let mut broken = 0;
        loop {
            let len = incomplete_utf8_len(&bytes[..end]);
            if len == 0 {
                break;
            }
            end -= len;
            broken += 1;
        }
        self.feed_parser(&bytes[..end]);
        if broken == 0 {
            return;
        }
        if self.parse_buffers.unfinished.is_ground() {
            self.feed_parser("\u{FFFD}".repeat(broken).as_bytes());
        } else {
            self.feed_parser(&bytes[end..]);
        }
    }

    /// An ESC the Kitty pre-filter keeps from vte ends a held character, as
    /// any other ESC does. A snapshot reports the held character after that
    /// ESC, so vte takes it now: between sequences as the replacement
    /// character, inside one as the bytes it is.
    fn end_held_character(&mut self) {
        let held = self.parse_buffers.utf8_tail_len as usize;
        if held == 0 {
            return;
        }
        self.parse_buffers.utf8_tail_len = 0;
        if self.parse_buffers.unfinished.is_ground() {
            self.feed_parser("\u{FFFD}".as_bytes());
        } else {
            let tail = self.parse_buffers.utf8_tail;
            self.feed_parser(&tail[..held]);
        }
    }

    /// Feed bytes to the vte parser. `vte::Parser::advance` needs `&mut self`
    /// (as the `Perform` impl) and `&mut parser`, but `parser` is a field of
    /// `self` — temporarily move it out to satisfy the borrow checker.
    ///
    /// SEC-003: enforces `max_osc_data_length` incrementally. vte 0.15 has no
    /// per-byte OSC hook (its internal `osc_raw` Vec grows unbounded under
    /// the `std` feature), so the guard lives here, at the only layer we
    /// control: payload bytes past the cap are never fed to vte, terminators
    /// always are (so vte's own state machine never desyncs), and the
    /// resulting truncated dispatch is dropped whole via
    /// `osc_discard_dispatch` in `osc_dispatch_impl`.
    fn feed_parser(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let needs_guard = self.security_state.osc_in_osc
            || self.security_state.osc_seen_esc
            || bytes.contains(&0x1b);
        if !needs_guard {
            let mut parser = std::mem::replace(&mut self.parser, vte::Parser::new());
            parser.advance(self, bytes);
            self.parser = parser;
            self.flush_print_run();
            self.parse_buffers.unfinished.follow_plain(bytes);
            return;
        }

        // The guard reads ahead of vte up to the first byte it has to drop,
        // then vte takes everything before it: `osc_discard_dispatch` must
        // meet the dispatch of the over-cap OSC and no earlier one. Outside an
        // OSC every byte but ESC passes, so those runs are skipped with memchr.
        let mut parser = std::mem::replace(&mut self.parser, vte::Parser::new());
        let mut fed = 0;
        let mut i = 0;
        while i < bytes.len() {
            let state = &self.security_state;
            if !state.osc_in_osc && !state.osc_seen_esc {
                i = memchr_esc(&bytes[i..]).map_or(bytes.len(), |offset| i + offset);
                if i == bytes.len() {
                    break;
                }
            }
            if self.osc_guard_step(bytes[i]) {
                if bytes[i] == b';' && self.osc_folds_semicolon() {
                    self.feed_guarded(&mut parser, &bytes[fed..i]);
                    parser.advance(self, &[FOLDED_SEMICOLON]);
                    self.parse_buffers.unfinished.follow_escaped(b";");
                    fed = i + 1;
                }
                i += 1;
                continue;
            }
            self.feed_guarded(&mut parser, &bytes[fed..i]);
            if !self.security_state.osc_discard_dispatch {
                self.security_state.osc_discard_dispatch = true;
                crate::debug_log!(
                    "SECURITY",
                    "OSC payload exceeds max_osc_data_length ({} bytes), dropping sequence",
                    self.security_state.max_osc_data_length
                );
            }
            // The rest of the payload goes too, up to its terminator.
            i += bytes[i..]
                .iter()
                .position(|&b| matches!(b, 0x1b | 0x07 | 0x18 | 0x1a))
                .unwrap_or(bytes.len() - i);
            fed = i;
        }
        self.feed_guarded(&mut parser, &bytes[fed..]);
        self.parser = parser;
        self.flush_print_run();
    }

    /// Advance vte over bytes the OSC guard passed.
    fn feed_guarded(&mut self, parser: &mut vte::Parser, bytes: &[u8]) {
        if !bytes.is_empty() {
            parser.advance(self, bytes);
            self.parse_buffers.unfinished.follow_escaped(bytes);
        }
    }

    /// One step of the SEC-003 incremental OSC guard. Updates the tracking
    /// state and returns `false` when the byte is an over-cap OSC payload
    /// byte that must not reach vte. Mirrors vte's OSC state transitions: the
    /// payload ends at BEL, ESC, CAN, or SUB.
    fn osc_guard_step(&mut self, b: u8) -> bool {
        let s = &mut self.security_state;
        if s.osc_seen_esc {
            // vte leaves the escape only on a printable byte, CAN or SUB: it
            // runs other controls and ignores DEL and high bytes in place.
            if matches!(b, 0x18 | 0x1a | 0x20..=0x7e) {
                s.osc_seen_esc = false;
                if b == b']' {
                    s.osc_in_osc = true;
                    s.osc_in_flight = 0;
                    s.osc_prefix = [0; OSC133_C.len()];
                    s.osc_semicolons = 0;
                }
            }
            return true;
        }
        if s.osc_in_osc {
            match b {
                0x1b | 0x07 | 0x18 | 0x1a => {
                    // vte dispatches on all four, which consumes
                    // `osc_discard_dispatch`.
                    s.osc_in_osc = false;
                    s.osc_in_flight = 0;
                    // The ESC that ends this OSC may open the next one.
                    s.osc_seen_esc = b == 0x1b;
                    return true;
                }
                _ => {
                    if s.osc_in_flight >= s.max_osc_data_length {
                        return false;
                    }
                    if let Some(slot) = s.osc_prefix.get_mut(s.osc_in_flight) {
                        *slot = b;
                    }
                    if b == b';' {
                        s.osc_semicolons += 1;
                    }
                    s.osc_in_flight += 1;
                    return true;
                }
            }
        }
        if b == 0x1b {
            s.osc_seen_esc = true;
        }
        true
    }

    /// Process incoming data from the PTY
    pub fn process(&mut self, data: &[u8]) {
        if !self.process_internal(data) {
            return;
        }
        self.finish_applied_actions();
    }

    /// Post-parse tail shared by [`Terminal::process`] and
    /// [`Terminal::apply_action`]/[`Terminal::apply_actions`]: queue evicted
    /// zones as `ZoneScrolledOut`, deliver pending events to observers
    /// inline, then cap the event queue.
    pub(crate) fn finish_applied_actions(&mut self) {
        self.sync_title_variable();
        self.badge_state.announce_change(&mut self.events);
        self.flush_evicted_zones();
        self.dispatch_events();
        self.cap_terminal_events();
    }

    /// Drop the replies a parse pass added past [`MAX_RESPONSE_BYTES`].
    /// `before` is the buffer length when the pass began: bytes already
    /// queued (embedder pushes, earlier passes) are never removed, so only
    /// output-driven growth is bounded. The escape-sequence handlers write
    /// `response_buffer` directly (they take it as a `&mut Vec<u8>`
    /// capability), so every parse entry point ends here.
    pub(crate) fn cap_parsed_responses(&mut self, before: usize) {
        self.response_buffer
            .truncate(before.max(MAX_RESPONSE_BYTES));
    }

    /// Process incoming data from the PTY without invoking observer
    /// callbacks synchronously (ARC-001).
    ///
    /// Identical to [`Terminal::process`] for all internal state (grid,
    /// cursor, event queue, dispatched-index bookkeeping); the only
    /// difference is that observer delivery is deferred instead of run
    /// inline. Returns an [`ObserverDispatchBatch`] that the caller must
    /// deliver via [`ObserverDispatchBatch::deliver`] — ideally *after*
    /// releasing any exclusive lock held around this call.
    ///
    /// Intended for callers that hold an exclusive lock around `process()`
    /// (e.g. `PtySession`'s `RwLock<Terminal>` write guard in its reader
    /// thread). Observer callbacks can be slow or re-entrant (a
    /// `PyCallbackObserver` re-enters Python under the GIL); running them
    /// while the exclusive lock is held blocks every concurrent reader
    /// (streaming clients, Python queries) — the exact problem the
    /// `Mutex`→`RwLock` migration was meant to solve. Call this instead of
    /// `process()`, drop the lock, then call `deliver()` on the batch.
    pub fn process_deferred(&mut self, data: &[u8]) -> ObserverDispatchBatch {
        if !self.process_internal(data) {
            return ObserverDispatchBatch::default();
        }
        self.finish_applied_actions_deferred()
    }

    /// [`Terminal::finish_applied_actions`], handing the observer delivery to
    /// the caller.
    fn finish_applied_actions_deferred(&mut self) -> ObserverDispatchBatch {
        self.sync_title_variable();
        self.badge_state.announce_change(&mut self.events);
        self.flush_evicted_zones();
        let batch = self.take_observer_dispatch_batch();
        self.cap_terminal_events();
        batch
    }

    /// Whether the `;` the guard just passed has to reach vte as
    /// [`FOLDED_SEMICOLON`]. vte keeps 16 OSC parameters and drops the text
    /// after the last one; the command of a `133;C` mark and the text of the
    /// [`OSC_TEXT`] commands may hold any number of `;`, and OSC 4 and 104
    /// take any number of operands, so for these
    /// the `;` from the 16th on stay inside that parameter.
    fn osc_folds_semicolon(&self) -> bool {
        let s = &self.security_state;
        s.osc_in_osc
            && s.osc_semicolons >= 16
            && [OSC133_C, OSC4, OSC104]
                .iter()
                .chain(&OSC_TEXT)
                .any(|start| s.osc_prefix.starts_with(start))
    }

    /// Shared parsing/state-mutation body for [`Terminal::process`] and
    /// [`Terminal::process_deferred`]. Returns `false` if the caller should
    /// skip dispatch/cap-eviction for this call — mirrors `process()`'s
    /// original early return when data is being buffered for synchronized-
    /// update coalescing rather than parsed immediately.
    fn process_internal(&mut self, data: &[u8]) -> bool {
        self.badge_state.absorb_host_edits();
        self.charset_state.rep_cells = 0;
        if self.recording_state.is_recording.load(Ordering::SeqCst) {
            self.record_event(RecordingEventType::Output, data.to_vec());
        }
        self.earn_decode_allowance(data.len());
        self.parse_chunk(data)
    }

    /// Images decoded from here on may draw on what `bytes` of new input
    /// earn. A held synchronized update has spent nothing yet, so it keeps
    /// all its bytes earned.
    pub(in crate::terminal) fn earn_decode_allowance(&mut self, bytes: usize) {
        let budget = &self.output_budget.budget;
        if self.sync_state.update_buffer.is_empty() {
            budget.cap_pixel_allowance();
        }
        budget.earn_pixels(bytes);
    }

    /// `process_internal` without the recording. A synchronized update may
    /// start or end anywhere in `data`: parse up to that point, then carry on
    /// with the rest under the new mode. Returns `false` when all of `data`
    /// was held back.
    fn parse_chunk(&mut self, data: &[u8]) -> bool {
        self.borders.begin_pass();
        let responses_before = self.response_buffer.len();
        let mut rest = data;
        let mut parsed = false;
        loop {
            // A local copy: a RIS met while parsing resets `sync_state`, and
            // the scan has to stay in step with the input.
            let mut scan = self.sync_state.scan;
            if self.sync_state.synchronized_updates {
                let since = *self
                    .sync_state
                    .buffering_since
                    .get_or_insert_with(std::time::Instant::now);
                let room =
                    (MAX_SYNC_UPDATE_BYTES + 1).saturating_sub(self.sync_state.update_buffer.len());
                let window = &rest[..rest.len().min(room.max(1))];
                let end = scan.find(window, SyncMarker::End);
                let (held, after) = rest.split_at(end.unwrap_or(window.len()));
                self.sync_state.update_buffer.extend_from_slice(held);
                rest = after;
                // Past a cap the end marker is not coming: show what there is.
                if end.is_some()
                    || self.sync_state.update_buffer.len() > MAX_SYNC_UPDATE_BYTES
                    || since.elapsed() > MAX_SYNC_UPDATE_AGE
                {
                    // Off before the flush: only the buffered bytes (an end
                    // marker, RIS, a new begin) decide the mode afterwards.
                    self.sync_state.synchronized_updates = false;
                    parsed |= self.parse_buffered_update();
                }
            } else {
                let begin = scan.find(rest, SyncMarker::Begin);
                let (now, after) = rest.split_at(begin.unwrap_or(rest.len()));
                self.parse_now(now);
                if self.sync_state.synchronized_updates {
                    self.sync_state.buffering_since = None;
                }
                rest = after;
                parsed = true;
            }
            self.sync_state.scan = scan;
            if rest.is_empty() {
                break;
            }
        }
        self.cap_parsed_responses(responses_before);
        parsed
    }

    /// Parse `data` onto the screen, whatever the synchronized-update mode.
    fn parse_now(&mut self, data: &[u8]) {
        if self.tmux.tmux_parser.is_control_mode() || self.tmux.tmux_parser.is_auto_detect() {
            // Process as tmux control protocol (handles auto-detect internally)
            let notifications = self.tmux.tmux_parser.parse(data);
            for notification in notifications {
                match notification {
                    crate::tmux_control::TmuxNotification::TerminalOutput { data } => {
                        // Feed non-control data back to standard VTE parser
                        // (with Kitty APC pre-filtering)
                        self.filter_apc_and_advance(&data);
                    }
                    _ => {
                        // Store tmux notification
                        self.tmux.tmux_notifications.push(notification);
                    }
                }
            }
        } else {
            // Process as standard terminal output (with Kitty APC pre-filtering)
            self.filter_apc_and_advance(data);
        }
    }

    /// Evict the oldest terminal events when the queue exceeds the cap
    /// (ARC-006). Bounds memory under sustained output when the host polls
    /// infrequently; shifts `events_dispatched_up_to` so observer dispatch
    /// stays consistent with the moved positions. Front (oldest) events are
    /// dropped — preferentially ones already dispatched to observers.
    fn cap_terminal_events(&mut self) {
        self.events.cap_pending();
    }

    /// Dispatch pending events to all registered observers, inline.
    /// Uses `events_dispatched_up_to` index to avoid sending duplicate events
    /// when `process()` is called multiple times before `poll_events()`.
    ///
    /// Used by `process()`, which callers may invoke while holding an
    /// exclusive lock — see [`Terminal::process_deferred`] and
    /// [`ObserverDispatchBatch`] for the ARC-001 alternative that lets
    /// callers deliver observer callbacks after releasing that lock.
    fn dispatch_events(&mut self) {
        self.take_observer_dispatch_batch().deliver();
    }

    /// Extract the not-yet-dispatched events plus a snapshot of the
    /// currently registered observers into an owned [`ObserverDispatchBatch`],
    /// advancing `events_dispatched_up_to` so the same events aren't
    /// re-dispatched later. Pure bookkeeping — no observer callback runs
    /// here, so this is safe to call while holding an exclusive lock (unlike
    /// [`ObserverDispatchBatch::deliver`]).
    fn take_observer_dispatch_batch(&mut self) -> ObserverDispatchBatch {
        self.events.take_dispatch_batch()
    }

    /// Reset the terminal to its initial state (RIS).
    ///
    /// xterm semantics: RIS clears the *terminal* — grids, scrollback,
    /// cursor, SGR, modes, margins, charsets, keyboard protocol,
    /// hyperlinks, graphics, title, selection — but not the embedder's
    /// configuration.
    ///
    /// The crate-private `HostConfig` is carried whole with one swap (ARC-100): the OSC
    /// 1337 transfer cap, bold brightening, window position/iconified
    /// state, and the mouse/inline-image/command/cwd history caps. The
    /// conformance level and bell volumes, which programs can also set
    /// (DECSCL/DECSWBV/DECSMBV), restore to the host-configured baseline,
    /// not the live value. The fields below the swap are still carried one
    /// by one (moving them into `HostConfig` is ARC-102): security policy
    /// ([`set_accept_osc7`](Self::set_accept_osc7),
    /// [`set_disable_insecure_sequences`](Self::set_disable_insecure_sequences),
    /// [`set_max_osc_data_length`](Self::set_max_osc_data_length)), file-media and clipboard policy,
    /// graphics/clipboard limits, the answerback string, theme colors,
    /// unicode config, observers, event subscriptions, triggers, macros,
    /// notification config, the badge format, active recordings, tmux
    /// control flags, pixel dimensions, and profiling (ARC-058). DECSTR
    /// (CSI ! p) is the softer [`Terminal::soft_reset`], which resets
    /// modes without touching the screen.
    pub fn reset(&mut self) {
        let (cols, rows) = self.size();
        // Carried into the new grids below (ENH-025).
        let max_gen = self.grid.generation().max(self.alt_grid.generation());

        // The screens are blanked in place: building new ones for every RIS
        // costs time in proportion to the screen size.
        let grid = std::mem::replace(&mut self.grid, Grid::new(0, 0, 0));
        let alt_grid = std::mem::replace(&mut self.alt_grid, Grid::new(0, 0, 0));
        let mut fresh = Self::from_grids(cols, rows, grid.into_blank(), alt_grid.into_blank());

        std::mem::swap(&mut fresh.host, &mut self.host);
        fresh.apply_host_config();
        // RIS is output too: it must not refill the read's REP budget.
        fresh.charset_state.rep_cells = self.charset_state.rep_cells;

        // Security policy survives; the in-flight OSC-guard fields reset
        // with the parser state they track.
        fresh.security_state.accept_osc7 = self.security_state.accept_osc7;
        fresh.security_state.disable_insecure_sequences =
            self.security_state.disable_insecure_sequences;
        fresh.security_state.graphics_enabled = self.security_state.graphics_enabled;
        fresh.security_state.max_osc_data_length = self.security_state.max_osc_data_length;

        // Kitty host policy survives; parser transmission state resets.
        fresh.kitty_parser.allow_file_media = self.kitty_parser.allow_file_media;
        fresh.kitty_parser.retain_temp_files = self.kitty_parser.retain_temp_files;

        // Cell border enablement is host configuration; the table, the pen
        // and every border on a cell reset with the grid.
        fresh.borders.enabled = self.borders.enabled;
        fresh.borders.features = self.borders.features;

        // Graphics limits survive; store contents reset with the grid.
        fresh.graphics.sixel_limits = self.graphics.sixel_limits;
        fresh.graphics.cell_dimensions = self.graphics.cell_dimensions;
        fresh.graphics.graphics_store =
            GraphicsStore::with_limits(*self.graphics.graphics_store.limits());

        // The aggregate output budget total survives RIS like the other
        // limits (ENH-062); stores are rewired below after the swap.
        std::mem::swap(
            &mut fresh.output_budget.budget,
            &mut self.output_budget.budget,
        );

        // Answerback is embedder identification, not terminal state.
        fresh.title_state.answerback_string = self.title_state.answerback_string.take();

        // Clipboard policy and caps survive; content and history reset.
        fresh.clipboard_state.allow_clipboard_read = self.clipboard_state.allow_clipboard_read;
        fresh.clipboard_state.allow_clipboard_write = self.clipboard_state.allow_clipboard_write;
        fresh.clipboard_state.max_clipboard_history = self.clipboard_state.max_clipboard_history;
        fresh.clipboard_state.osc_writes = self.clipboard_state.osc_writes;
        fresh.clipboard_sync.max_history = self.clipboard_sync.max_history;
        fresh.clipboard_sync.max_events = self.clipboard_sync.max_events;
        fresh.clipboard_sync.max_event_bytes = self.clipboard_sync.max_event_bytes;
        fresh.clipboard_sync.remote_session_id = self.clipboard_sync.remote_session_id.take();

        // Theme survives wholesale, except the OSC-driven parts: palette
        // drift resets to the configured copy and the XTPUSHCOLORS stacks
        // clear.
        std::mem::swap(&mut fresh.theme, &mut self.theme);
        fresh.theme.ansi_palette = fresh.theme.configured_palette;
        fresh.theme.program_palette.clear();
        fresh.theme.color_stack.clear();
        fresh.theme.palette_stack.clear();
        fresh.theme.palette_stack_last = 0;

        std::mem::swap(&mut fresh.unicode_state, &mut self.unicode_state);

        // Observers keep their registration and ID sequence, and the
        // subscription filter survives; buffered events reset with
        // everything else they describe.
        fresh.events.carry_observers_from(&mut self.events);

        // The trigger registry survives; highlights, action results, and
        // pending scan rows reset.
        fresh.triggers.carry_registry_from(&mut self.triggers);

        fresh.macros.carry_from(&mut self.macros);

        std::mem::swap(
            &mut fresh.notifications_state.notification_config,
            &mut self.notifications_state.notification_config,
        );
        fresh.notifications_state.max_notifications = self.notifications_state.max_notifications;
        std::mem::swap(
            &mut fresh.notifications_state.custom_triggers,
            &mut self.notifications_state.custom_triggers,
        );

        std::mem::swap(
            &mut fresh.badge_state.badge_format,
            &mut self.badge_state.badge_format,
        );
        // The host called `reset`: it is not told what it did.
        fresh.badge_state.record_announced();

        // An in-flight recording keeps recording. The whole-struct swap
        // carries the shared `is_recording` flag Arc through the `*self =
        // fresh` overwrite, so holders of `recording_flag()` clones (the
        // PTY input gate) keep observing the live flag across RIS.
        std::mem::swap(&mut fresh.recording_state, &mut self.recording_state);

        // tmux control-mode flag and auto-detect survive; buffered
        // notifications reset.
        std::mem::swap(&mut fresh.tmux.tmux_parser, &mut self.tmux.tmux_parser);

        fresh.pixels = self.pixels;
        std::mem::swap(&mut fresh.profiling, &mut self.profiling);

        // The new grids' counters start at zero; raising them to the old
        // maximum keeps the reset screen dirty for every consumer (ENH-025).
        *self = fresh;
        self.wire_output_budget();

        self.grid.raise_generation(max_gen);
        self.invalidate_visible_screen();
    }

    /// RIS met in the byte stream. The OSC guard and the APC pre-filter have
    /// already read past it, and what they and the parser track is still in
    /// flight, as are the replies not yet drained; only a reset the host calls
    /// drops them.
    pub(in crate::terminal) fn reset_from_stream(&mut self) {
        let parser = std::mem::replace(&mut self.parser, vte::Parser::new());
        let parse_buffers = std::mem::take(&mut self.parse_buffers);
        let apc = std::mem::take(&mut self.apc);
        let replies = std::mem::take(&mut self.response_buffer);
        let security = &self.security_state;
        let osc = (
            security.osc_seen_esc,
            security.osc_in_osc,
            security.osc_in_flight,
            security.osc_prefix,
            security.osc_semicolons,
            security.osc_discard_dispatch,
        );
        self.reset();
        self.parser = parser;
        self.parse_buffers = parse_buffers;
        self.apc = apc;
        self.response_buffer = replies;
        let security = &mut self.security_state;
        (
            security.osc_seen_esc,
            security.osc_in_osc,
            security.osc_in_flight,
            security.osc_prefix,
            security.osc_semicolons,
            security.osc_discard_dispatch,
        ) = osc;
    }

    /// Push a freshly swapped-in [`HostConfig`] into the state that
    /// enforces or mirrors it (ARC-100).
    ///
    /// Two things only: a cap enforced by a public sub-type that keeps its
    /// own copy (`FileTransferManager`; any future cap of that kind goes
    /// here too), and the live values of the program-settable settings,
    /// which restart from the host-configured baseline.
    fn apply_host_config(&mut self) {
        self.graphics
            .file_transfer_manager
            .set_max_transfer_size(self.host.max_transfer_size);
        self.conformance_level = self.host.configured_conformance_level;
        self.bell_volumes.warning = self.host.configured_warning_bell_volume;
        self.bell_volumes.margin = self.host.configured_margin_bell_volume;
        self.grid
            .set_compact_scrollback(self.host.compact_scrollback);
        self.alt_grid
            .set_compact_scrollback(self.host.compact_scrollback);
    }

    /// Store the lines entering the scrollback without their trailing
    /// default cells, so a scrolled line costs time and memory in
    /// proportion to its text instead of the screen width (see
    /// [`Grid::set_compact_scrollback`]). Off by default; survives RIS.
    ///
    /// Deliberately dormant on the Python side: no binding, no
    /// `API_REFERENCE.md` entry. ARC-001 freezes the flat `Terminal`
    /// surface, so this stays a Rust-host/test-only setting until a real
    /// configuration path needs to expose it.
    pub fn set_compact_scrollback(&mut self, compact: bool) {
        self.host.compact_scrollback = compact;
        self.grid.set_compact_scrollback(compact);
        self.alt_grid.set_compact_scrollback(compact);
    }

    /// Whether scrollback lines are stored compactly
    /// ([`Terminal::set_compact_scrollback`]).
    pub fn compact_scrollback(&self) -> bool {
        self.host.compact_scrollback
    }

    /// Change the scrollback capacity of the primary screen while the
    /// terminal runs (see [`Grid::set_max_scrollback`]): a smaller capacity
    /// drops the oldest lines. The alternate screen keeps none.
    pub fn set_max_scrollback(&mut self, max_scrollback: usize) {
        self.sync_damage_generations();
        let excess = self.grid.set_max_scrollback(max_scrollback);
        // The shrink stamps the primary grid only; the alternate one must not
        // fall behind a generation a consumer already holds.
        self.sync_damage_generations();
        // Graphics anchored in the scrollback follow the same shrink: the
        // dropped lines' images leave the store, survivors rebase.
        self.graphics
            .graphics_store
            .rebase_scrollback_after_shrink(excess);
        // Bookmarks on the dropped lines leave with them.
        if excess > 0 {
            self.triggers
                .drop_saved_bookmarks(&mut self.bookmarks_state, self.grid.scrollback_len());
        }
    }

    /// Resize the screens the way xterm.js resizes its buffers
    /// (`Grid::resize_xterm`): the primary screen and its scrollback reflow
    /// as one buffer, so lines come back from the scrollback on a taller
    /// screen, and both screens drop the rows below the cursor before the
    /// rows above it. The cursor follows its line in this mode too
    /// (`Terminal::resize`). Off by default; survives RIS.
    pub fn set_xterm_resize(&mut self, on: bool) {
        self.host.xterm_resize = on;
    }

    /// Whether xterm-style resize reflow is on
    /// ([`Terminal::set_xterm_resize`]) — the read side a mirror or
    /// capability advertisement checks to stay in lockstep with this
    /// terminal's resize behavior.
    pub fn xterm_resize(&self) -> bool {
        self.host.xterm_resize
    }

    /// Where the last resize moved the primary screen's lines,
    /// once ([`Grid::take_buffer_reflow`]; only with
    /// [`Terminal::set_xterm_resize`]).
    pub fn take_buffer_reflow(&mut self) -> Option<crate::grid::BufferReflow> {
        self.grid.take_buffer_reflow()
    }

    /// Soft terminal reset (DECSTR, `CSI ! p`) per VT510.
    ///
    /// Resets the state a program can set through escapes — cursor
    /// visibility (DECTCEM on), IRM/DECOM/DECAWM/
    /// DECCKM/DECKPAM, selective erase (DECSCA), scroll margins (DECSTBM
    /// full screen), charsets (G0-G3 ASCII, GL=G0), SGR defaults, DECSDM,
    /// DECSACE, pushed colors, and the DECSC saved state (home, default
    /// attributes) — while leaving screen content, scrollback, the cursor
    /// position, and all embedder configuration untouched.
    pub fn soft_reset(&mut self) {
        let (cols, rows) = self.size();

        self.cursor.visible = true;
        self.modes.insert_mode = false;
        self.modes.origin_mode = false;
        self.modes.auto_wrap = true;
        self.modes.application_cursor = false;
        self.modes.application_keypad = false;
        self.modes.char_protected = false;
        self.modes.sixel_display_mode = false;
        self.modes.attribute_change_extent = AttributeChangeExtent::Rectangle;
        self.margins = MarginState::new(cols, rows);

        // SGR default — the fresh-terminal baseline — and an empty border pen.
        self.attrs.fg = Color::Named(NamedColor::White);
        self.attrs.bg = Color::Named(NamedColor::Black);
        self.attrs.underline_color = None;
        self.attrs.flags = CellFlags::default();
        self.attrs.border_id = 0;

        self.charset_state = CharsetState::default();

        // DECSC saved state of the screen in use: home with default
        // attributes. The other screen keeps its save, as in xterm.
        self.saved_state[usize::from(self.alt_screen_active)] = SavedCursorState {
            saved_cursor: Some(Cursor::new()),
            ..SavedCursorState::default()
        };

        // Pushed colors are discarded.
        self.theme.color_stack.clear();
        self.theme.palette_stack.clear();
        self.theme.palette_stack_last = 0;

        self.pending_wrap = false;
    }

    /// Push bytes to the response buffer (to be sent back to PTY)
    pub fn push_response(&mut self, bytes: &[u8]) {
        self.response_buffer.extend_from_slice(bytes);
    }
}

mod perform;

/// Offset of the first ESC byte in `bytes`.
fn memchr_esc(bytes: &[u8]) -> Option<usize> {
    memchr::memchr(0x1b, bytes)
}

#[cfg(test)]
mod tests;
