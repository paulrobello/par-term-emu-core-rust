//! `Terminal` state sub-structs (ARC-001/ARC-003).
//!
//! The cohesive state groups `Terminal` holds as fields, with their
//! `Default` impls and small helper methods. Every non-private item is
//! re-exported from `terminal/mod.rs` at its historical `crate::terminal::*`
//! path.

use super::apc_filter::ApcFilterState;
use super::notification;
use super::{Bookmark, DamageRegion};
use super::{
    ClipboardEntry, ClipboardHistoryEntry, ClipboardSlot, ClipboardSyncEvent, ClipboardTarget,
    CommandExecution, CwdChange, EventBroker, FileTransferManager, FrameTiming,
    ITermMultipartState, InlineImage, NamedProgressBar, Notification, NotificationConfig,
    NotificationEvent, PerformanceMetrics, ProfilingData, ProgressBar, ProgressBarAction,
    RecordingSession, RegexMatch, RenderingHint, Terminal, TerminalEvent,
};
use crate::cell::CellFlags;
use crate::cell_borders::{BorderSet, BorderStore, BorderStoreError, CellBorderFeatures};
use crate::color::{Color, NamedColor};
use crate::cursor::Cursor;
use crate::graphics::budget::{BudgetStore, OutputMemoryBudget, DEFAULT_OUTPUT_MEMORY_BUDGET};
use crate::graphics::GraphicsStore;
use crate::mouse::{MouseEncoding, MouseEventRecord, MouseMode, MousePosition};
use crate::shell_integration::ShellIntegration;
use crate::sixel;
use crate::terminal::replay_snapshot::SavedDecState;
use crate::terminal::sequences::dcs::DcsKind;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

/// Character set designation for G0/G1 charset slots.
///
/// VT100 defines multiple character sets; the most commonly used are ASCII
/// and the DEC Special / Line Drawing set used by applications like tmux.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Charset {
    /// Standard ASCII character set (default)
    #[default]
    Ascii,
    /// DEC Special / Line Drawing character set (ESC ( 0 / ESC ) 0)
    DecLineDrawing,
}

impl Charset {
    /// Translate a character according to the DEC Special / Line Drawing table.
    ///
    /// Only characters in the printable ASCII range that appear in the ACS map
    /// are translated; everything else passes through unchanged.
    pub fn translate(self, c: char) -> char {
        if self != Charset::DecLineDrawing {
            return c;
        }
        // ACS byte → Unicode mapping (VT100 manual §3.3.4)
        match c {
            '`' => '◆', // U+25C6
            'a' => '▒', // U+2592
            'b' => '␉', // U+2409
            'c' => '␌', // U+240C
            'd' => '␍', // U+240D
            'e' => '␊', // U+240A
            'f' => '°', // U+00B0
            'g' => '±', // U+00B1
            'h' => '␤', // U+2424
            'i' => '␋', // U+240B
            'j' => '┘', // U+2518
            'k' => '┐', // U+2510
            'l' => '┌', // U+250C
            'm' => '└', // U+2514
            'n' => '┼', // U+253C
            'o' => '⎺', // U+23BA
            'p' => '⎻', // U+23BB
            'q' => '─', // U+2500
            'r' => '⎼', // U+23BC
            's' => '⎽', // U+23BD
            't' => '├', // U+251C
            'u' => '┤', // U+2524
            'v' => '┴', // U+2534
            'w' => '┬', // U+252C
            'x' => '│', // U+2502
            'y' => '≤', // U+2264
            'z' => '≥', // U+2265
            '{' => 'π', // U+03C0
            '|' => '≠', // U+2260
            '}' => '£', // U+00A3
            '~' => '·', // U+00B7
            _ => c,
        }
    }
}

/// cap: Terminal notifications queued from processed escape-sequence output.
const DEFAULT_MAX_NOTIFICATIONS: usize = 128;
/// cap: Clipboard sync events queued from processed escape-sequence output.
const DEFAULT_MAX_CLIPBOARD_SYNC_EVENTS: usize = 256;
/// cap: Bytes retained for one queued clipboard sync event.
const DEFAULT_MAX_CLIPBOARD_EVENT_BYTES: usize = 4096;
// =============================================================================
// Cohesive state sub-structs (ARC-001: decomposing the `Terminal` god object)
//
// `Terminal` historically carried ~120 flat fields spanning many unrelated
// concerns. Related fields are grouped into cohesive structs held as fields on
// `Terminal`. Each extraction is behavior-preserving; existing accessor methods
// on `Terminal` delegate to the sub-struct so callers (including the Python
// bindings) are unaffected.
// =============================================================================

/// OSC 52 clipboard-sync state (Feature 30).
///
/// Holds the clipboard-sync event log, per-target history, size caps, and the
/// remote session id. Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct ClipboardSyncState {
    /// Clipboard sync events log
    pub(crate) events: Vec<ClipboardSyncEvent>,
    /// Clipboard sync history across targets
    pub(crate) history: HashMap<ClipboardTarget, Vec<ClipboardHistoryEntry>>,
    /// Maximum clipboard sync history entries per target
    pub(crate) max_history: usize,
    /// Maximum clipboard sync events retained for diagnostics
    pub(crate) max_events: usize,
    /// Maximum bytes of clipboard content to persist per event/history entry
    pub(crate) max_event_bytes: usize,
    /// Remote session identifier for clipboard sync
    pub(crate) remote_session_id: Option<String>,
}

impl Default for ClipboardSyncState {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            history: HashMap::new(),
            max_history: 50,
            max_events: DEFAULT_MAX_CLIPBOARD_SYNC_EVENTS,
            max_event_bytes: DEFAULT_MAX_CLIPBOARD_EVENT_BYTES,
            remote_session_id: None,
        }
    }
}

/// Performance metrics and profiling state.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct ProfilingState {
    /// Performance metrics tracking (frames rendered, cells updated, etc.)
    pub(crate) metrics: PerformanceMetrics,
    /// Frame timing history (last N frames)
    pub(crate) frame_timings: Vec<FrameTiming>,
    /// Maximum frame timings to keep
    pub(crate) max_frame_timings: usize,
    /// Profiling data (when enabled)
    pub(crate) data: Option<ProfilingData>,
    /// Profiling enabled flag
    pub(crate) enabled: bool,
}

impl Default for ProfilingState {
    fn default() -> Self {
        Self {
            metrics: PerformanceMetrics::default(),
            frame_timings: Vec::new(),
            max_frame_timings: 100, // Keep last 100 frames
            data: None,
            enabled: false,
        }
    }
}

/// Mouse event/position history.
#[derive(Default)]
pub(crate) struct MouseHistoryState {
    pub(crate) mouse_events: Vec<MouseEventRecord>,
    pub(crate) mouse_positions: Vec<MousePosition>,
}

/// Regex search matches and current pattern.
#[derive(Default)]
pub(crate) struct SearchState {
    pub(crate) regex_matches: Vec<RegexMatch>,
    pub(crate) current_regex_pattern: Option<String>,
}

/// Inline image storage (iTerm2/Kitty protocols).
#[derive(Default)]
pub(crate) struct InlineImageState {
    pub(crate) inline_images: Vec<InlineImage>,
}

/// Rendering hints and accumulated damage regions.
#[derive(Default)]
pub(crate) struct RenderingState {
    pub(crate) rendering_hints: Vec<RenderingHint>,
    pub(crate) damage_regions: Vec<DamageRegion>,
}

/// tmux control-protocol parser and notification buffer.
pub(crate) struct TmuxState {
    pub(crate) tmux_parser: crate::tmux_control::TmuxControlParser,
    pub(crate) tmux_notifications: Vec<crate::tmux_control::TmuxNotification>,
}

impl Default for TmuxState {
    fn default() -> Self {
        // Control mode disabled — the default the tmux passthrough gates on.
        Self {
            tmux_parser: crate::tmux_control::TmuxControlParser::new(false),
            tmux_notifications: Vec::new(),
        }
    }
}

/// Terminal notification state.
///
/// Combines the OSC 9/777 notification buffer with the Feature 37 notification
/// config, event log, silence/activity tracking, size cap, and custom triggers.
/// Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct NotificationState {
    /// Notifications from OSC 9 / OSC 777 sequences
    pub(crate) notifications: Vec<Notification>,
    /// Notification configuration
    pub(crate) notification_config: NotificationConfig,
    /// Notification events log
    pub(crate) notification_events: Vec<NotificationEvent>,
    /// Last activity timestamp (for silence detection)
    pub(crate) last_activity_time: u64,
    /// Last silence check timestamp
    pub(crate) last_silence_check: u64,
    /// Last activity notification check timestamp (activity monitoring)
    pub(crate) last_activity_check: u64,
    /// Maximum OSC 9/777 notifications retained
    pub(crate) max_notifications: usize,
    /// Custom notification triggers (ID -> message)
    pub(crate) custom_triggers: HashMap<u32, String>,
    /// In-progress Kitty OSC 99 notifications awaiting a `d=1` (done) chunk,
    /// keyed by `i=` id (empty string key for id-less notifications).
    pub(crate) osc99_pending: HashMap<String, notification::PartialNotification>,
    /// Keys of `osc99_pending`, oldest first
    pub(crate) osc99_order: VecDeque<String>,
}

impl Default for NotificationState {
    fn default() -> Self {
        let now = crate::text_utils::unix_millis();
        Self {
            notifications: Vec::new(),
            notification_config: NotificationConfig::default(),
            notification_events: Vec::new(),
            last_activity_time: now,
            last_silence_check: now,
            last_activity_check: now,
            max_notifications: DEFAULT_MAX_NOTIFICATIONS,
            custom_triggers: HashMap::new(),
            osc99_pending: HashMap::new(),
            osc99_order: VecDeque::new(),
        }
    }
}

impl NotificationState {
    /// Queue a notification, evicting the oldest past `max_notifications`
    /// (0 disables buffering).
    pub(crate) fn enqueue(&mut self, notification: Notification) {
        if self.max_notifications == 0 {
            return;
        }

        if self.notifications.len() >= self.max_notifications {
            let excess = self.notifications.len() + 1 - self.max_notifications;
            self.notifications.drain(0..excess);
        }

        self.notifications.push(notification);
    }
}

/// Terminal replay/recording state (Feature 24).
///
/// Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct RecordingState {
    /// Current recording session
    pub(crate) recording_session: Option<RecordingSession>,
    /// Recording active flag, shared as an `Arc<AtomicBool>` so the PTY
    /// input path can check it with one atomic load instead of taking the
    /// exclusive Terminal lock (see [`Terminal::recording_flag`]). The Arc
    /// identity must stay stable for the Terminal's lifetime — the RIS
    /// path swaps the payload fields around it.
    pub(crate) is_recording: Arc<AtomicBool>,
    /// When the recording started. Monotonic, so event times never run
    /// backwards; the session's `created_at` holds the wall-clock time.
    pub(crate) recording_start: std::time::Instant,
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            recording_session: None,
            is_recording: Arc::new(AtomicBool::new(false)),
            recording_start: std::time::Instant::now(),
        }
    }
}

/// cap: Entries of the Kitty keyboard flag stack of one screen; a push past it drops the oldest.
pub(crate) const MAX_KEYBOARD_STACK: usize = 4096;

/// cap: Titles held by the window title stack; a push past it drops the oldest.
pub(crate) const MAX_TITLE_STACK: usize = 10;

/// Keyboard protocol state: Kitty flags and stack per screen, and modifyOtherKeys mode.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Default)]
pub(crate) struct KeyboardState {
    /// Kitty keyboard protocol flags (progressive enhancement)
    pub(crate) keyboard_flags: u16,
    /// The visible screen's stack for keyboard protocol flags
    pub(crate) keyboard_stack: Vec<u16>,
    /// The main screen's flags while the alternate screen is shown; 0 otherwise
    pub(crate) hidden_flags: u16,
    /// The main screen's stack while the alternate screen is shown
    pub(crate) hidden_stack: Vec<u16>,
    /// modifyOtherKeys mode (XTerm extension for enhanced keyboard input)
    /// 0 = disabled, 1 = report modifiers for special keys, 2 = report modifiers for all keys
    pub(crate) modify_other_keys_mode: u8,
}

impl KeyboardState {
    /// Save the current flags on the stack and make `flags` current.
    pub(crate) fn push_flags(&mut self, flags: u16) {
        if self.keyboard_stack.len() >= MAX_KEYBOARD_STACK {
            self.keyboard_stack.remove(0);
        }
        self.keyboard_stack.push(self.keyboard_flags);
        self.keyboard_flags = flags;
    }

    /// Set the main screen's pair aside; the alternate screen starts with none.
    pub(crate) fn enter_alternate(&mut self) {
        self.hidden_flags = std::mem::take(&mut self.keyboard_flags);
        self.hidden_stack = std::mem::take(&mut self.keyboard_stack);
    }

    /// Drop the alternate screen's pair and bring the main screen's back.
    pub(crate) fn leave_alternate(&mut self) {
        self.keyboard_flags = std::mem::take(&mut self.hidden_flags);
        self.keyboard_stack = std::mem::take(&mut self.hidden_stack);
    }
}

/// Synchronized update state (DEC 2026).
///
/// Holds the active flag, batched update buffer, and the "explicitly disabled
/// during flush" tracking flag. Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Default)]
pub(crate) struct SyncState {
    /// Synchronized update mode (DEC 2026)
    pub(crate) synchronized_updates: bool,
    /// Buffer for batched updates (when synchronized mode is active)
    pub(crate) update_buffer: Vec<u8>,
    /// Flag to track if synchronized updates were explicitly disabled during a flush
    pub(crate) sync_update_explicitly_disabled: bool,
    /// Progress through a begin or end marker, kept across reads
    pub(crate) scan: SyncMarkerScan,
    /// When the first byte of the buffered update arrived
    pub(crate) buffering_since: Option<std::time::Instant>,
}

/// cap: Bytes of one synchronized update buffered before it is shown anyway.
pub(crate) const MAX_SYNC_UPDATE_BYTES: usize = 2 * 1024 * 1024;

/// cap: Age at which a buffered synchronized update is shown anyway: by a PTY session's timer, otherwise on the next output.
pub(crate) const MAX_SYNC_UPDATE_AGE: std::time::Duration = std::time::Duration::from_secs(1);

/// Where a synchronized update may start or end in a byte stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncMarker {
    /// `CSI ? .. 2026 .. h`
    Begin,
    /// `CSI ? .. 2026 .. l`, or RIS
    End,
}

/// Recognizes [`SyncMarker`]s in a byte stream, so a marker may arrive in any
/// number of pieces. It only says where to look: whether an update began is
/// what the parser made of those bytes.
#[derive(Default, Clone, Copy)]
pub(crate) enum SyncMarkerScan {
    #[default]
    Ground,
    Escape,
    Bracket,
    Params {
        value: u32,
        in_subparam: bool,
        found: bool,
    },
}

impl SyncMarkerScan {
    /// The offset just past the first byte of `data` completing a `wanted`
    /// marker. Bytes up to there, or all of them, are consumed.
    pub(crate) fn find(&mut self, data: &[u8], wanted: SyncMarker) -> Option<usize> {
        let mut at = 0;
        while at < data.len() {
            if matches!(self, Self::Ground) {
                at += match wanted {
                    SyncMarker::End => memchr::memchr(0x1b, &data[at..])?,
                    // This runs over all ordinary output, so it may not stop
                    // at every ESC. A begin marker holds a `?`: only the ESC
                    // before one matters, and the last of the slice, whose
                    // sequence may continue in the next. Text without ESC
                    // takes the one search.
                    SyncMarker::Begin => {
                        let first = memchr::memchr(0x1b, &data[at..])?;
                        let tail = &data[at + first..];
                        let end = memchr::memchr(b'?', tail).unwrap_or(tail.len());
                        first + memchr::memrchr(0x1b, &tail[..end])?
                    }
                };
            }
            let marker = self.step(data[at]);
            at += 1;
            if marker == Some(wanted) {
                return Some(at);
            }
        }
        None
    }

    fn step(&mut self, byte: u8) -> Option<SyncMarker> {
        use SyncMarkerScan::{Bracket, Escape, Ground, Params};
        let mut marker = None;
        *self = match (*self, byte) {
            (_, 0x1b) => Escape,
            (_, 0x18 | 0x1a) => Ground,
            // vte runs or ignores these without leaving the sequence.
            (state, 0x00..=0x1f | 0x7f..=0xff) => state,
            (Escape, b'[') => Bracket,
            (Escape, b'c') => {
                marker = Some(SyncMarker::End);
                Ground
            }
            (Bracket, b'?') => Params {
                value: 0,
                in_subparam: false,
                found: false,
            },
            (
                Params {
                    value,
                    in_subparam,
                    found,
                },
                byte,
            ) => {
                let matches = found || (!in_subparam && value == 2026);
                match byte {
                    b'0'..=b'9' => Params {
                        value: if in_subparam {
                            value
                        } else {
                            value
                                .saturating_mul(10)
                                .saturating_add(u32::from(byte - b'0'))
                        },
                        in_subparam,
                        found,
                    },
                    b';' => Params {
                        value: 0,
                        in_subparam: false,
                        found: matches,
                    },
                    b':' => Params {
                        value: 0,
                        in_subparam: true,
                        found: matches,
                    },
                    _ => {
                        // `value` is already 0 inside a subparameter.
                        if matches {
                            marker = match byte {
                                b'h' => Some(SyncMarker::Begin),
                                b'l' => Some(SyncMarker::End),
                                _ => None,
                            };
                        }
                        Ground
                    }
                }
            }
            _ => Ground,
        };
        marker
    }
}

/// Window title, title stack, and answerback string.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Default)]
pub(crate) struct TitleState {
    /// Terminal title
    pub(crate) title: String,
    /// Window title stack for XTWINOPS 22/23 (push/pop title)
    pub(crate) title_stack: Vec<String>,
    /// Answerback string sent in response to ENQ (0x05).
    /// Default: empty (no response) for security
    /// Common values: "par-term", "vt100", or custom identification
    pub(crate) answerback_string: Option<String>,
}

impl TitleState {
    /// Push `title` on the title stack.
    pub(crate) fn push_title(&mut self, title: String) {
        if self.title_stack.len() >= MAX_TITLE_STACK {
            self.title_stack.remove(0);
        }
        self.title_stack.push(title);
    }

    /// Restore the newest pushed title. Returns it when the title changed.
    pub(crate) fn pop_title(&mut self) -> Option<String> {
        let title = self.title_stack.pop()?;
        if title == self.title {
            return None;
        }
        self.title = title.clone();
        Some(title)
    }
}

/// The pointer shape the host terminal was asked to adopt (OSC 22 in its
/// kitty/ghostty/iTerm2 pointer-shape meaning — NOT xterm's icon-label
/// stack pop, which stays on OSC 23).
///
/// Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Debug, Clone, Default)]
pub(crate) struct PointerShapeState {
    /// The requested shape name (`ew-resize`, `text`, …); `None` = the
    /// terminal's own pointer (the empty-shape reset).
    pub(crate) shape: Option<String>,
}

/// Shell-integration core: integration state, host/user tracking, nesting depth,
/// and command-output flag.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Default)]
pub(crate) struct ShellState {
    /// Shell integration state
    pub(crate) shell_integration: ShellIntegration,
    /// Last known hostname (for detecting remote host transitions)
    pub(crate) last_hostname: Option<String>,
    /// Last known username (for detecting remote host transitions)
    pub(crate) last_username: Option<String>,
    /// Current shell nesting depth (for sub-shell detection)
    pub(crate) shell_depth: usize,
    /// Whether we are currently inside command output (between OSC 133 C and D)
    pub(crate) in_command_output: bool,
    /// The zone `OSC 133;D` closed, so the next marker does not close it again
    pub(crate) closed_zone_id: Option<usize>,
}

/// Bookmark registry for quick navigation.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
#[derive(Default)]
pub(crate) struct BookmarksState {
    /// Bookmarks for quick navigation
    pub(crate) bookmarks: Vec<Bookmark>,
    /// Next available bookmark ID
    pub(crate) next_bookmark_id: usize,
}

/// ACS (Alternate Character Set) state: G0/G1 slot designations and active slot.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct CharsetState {
    /// G0 charset slot designation (ESC ( 0 / ESC ( B)
    pub(crate) g0_charset: Charset,
    /// G1 charset slot designation (ESC ) 0 / ESC ) B)
    pub(crate) g1_charset: Charset,
    /// Active charset slot: 0 = G0, 1 = G1 (toggled by SO/SI)
    pub(crate) active_g: u8,
    /// The graphic character printed last, which REP (`CSI Ps b`) repeats.
    /// Every other parser callback clears it, as in xterm.js, so REP only
    /// repeats a character it directly follows.
    pub(crate) rep_char: Option<char>,
    /// The last print ended in the last column with autowrap off: the cursor
    /// stays on that character, and a mark joins it. SGR, OSC and DCS keep
    /// this; every other control, ESC or CSI sequence clears it.
    pub(crate) printed_in_last_column: bool,
    /// Cells REP has printed since the last read began (see
    /// [`REP_SCREENFULS_PER_READ`]). RIS keeps it.
    pub(crate) rep_cells: usize,
}

/// How many screens of cells the REP sequences of one read may print between
/// them; past that each one still fills up to a row. A few bytes ask for a
/// whole screen, and the read is parsed under the terminal lock.
pub(crate) const REP_SCREENFULS_PER_READ: usize = 4;

impl Default for CharsetState {
    fn default() -> Self {
        Self {
            g0_charset: Charset::Ascii,
            g1_charset: Charset::Ascii,
            active_g: 0,
            rep_char: None,
            printed_in_last_column: false,
            rep_cells: 0,
        }
    }
}

/// Hyperlink storage (OSC 8): ID→URL map, current ID being written, next free ID.
///
/// Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct HyperlinkState {
    /// Hyperlink storage: ID -> URL mapping (for deduplication)
    pub(crate) hyperlinks: HashMap<u32, String>,
    /// Current hyperlink ID being written
    pub(crate) current_hyperlink_id: Option<NonZeroU32>,
    /// Next available hyperlink ID
    pub(crate) next_hyperlink_id: u32,
    /// URL -> ID, the inverse of `hyperlinks`
    ids_by_url: HashMap<String, u32>,
    /// Sum of the URL lengths in `hyperlinks`
    url_bytes: usize,
    /// When dead links were last swept
    pub(crate) last_sweep: Option<std::time::Instant>,
}

/// cap: Distinct OSC 8 links kept while cells still use them.
pub(crate) const MAX_HYPERLINKS: usize = 16 * 1024;

/// cap: Total bytes of the kept OSC 8 URLs.
pub(crate) const MAX_HYPERLINK_BYTES: usize = 4 * 1024 * 1024;

impl HyperlinkState {
    pub(crate) fn id_of(&self, url: &str) -> Option<u32> {
        self.ids_by_url.get(url).copied()
    }

    /// Whether storing `url` needs dead links swept out first.
    pub(crate) fn is_full_for(&self, url: &str) -> bool {
        self.hyperlinks.len() >= MAX_HYPERLINKS
            || self.url_bytes.saturating_add(url.len()) > MAX_HYPERLINK_BYTES
    }

    /// Store a new link; `None` when the table has no room. IDs are never
    /// reused, so a stale ID can only resolve to nothing.
    pub(crate) fn insert(&mut self, url: &str) -> Option<u32> {
        if self.is_full_for(url) {
            return None;
        }
        let id = self.next_hyperlink_id;
        self.next_hyperlink_id = id.checked_add(1)?;
        self.hyperlinks.insert(id, url.to_string());
        self.ids_by_url.insert(url.to_string(), id);
        self.url_bytes += url.len();
        Some(id)
    }

    /// Replace the table with `links` from a snapshot, returning each of its
    /// ids that survived mapped to the id it has now. The entries are file
    /// input, so they go through the same caps as OSC 8, and take fresh ids.
    pub(crate) fn replace(&mut self, links: Vec<(u32, String)>) -> HashMap<u32, NonZeroU32> {
        self.retain(|_| false);
        self.current_hyperlink_id = None;
        let mut ids = HashMap::new();
        for (old, url) in links {
            if url.is_empty() {
                continue;
            }
            let new = self.id_of(&url).or_else(|| self.insert(&url));
            if let Some(new) = new.and_then(NonZeroU32::new) {
                ids.insert(old, new);
            }
        }
        ids
    }

    /// Drop every link `is_live` rejects.
    pub(crate) fn retain(&mut self, is_live: impl Fn(u32) -> bool) {
        self.hyperlinks.retain(|&id, _| is_live(id));
        self.ids_by_url.retain(|_, id| is_live(*id));
        self.url_bytes = self.hyperlinks.values().map(String::len).sum();
    }
}

impl Default for HyperlinkState {
    fn default() -> Self {
        Self {
            hyperlinks: HashMap::new(),
            current_hyperlink_id: None,
            // Start at 1: hyperlink IDs are `NonZeroU32` on cells (ARC-010
            // niche optimization), so 0 is reserved for "no link" (None).
            next_hyperlink_id: 1,
            ids_by_url: HashMap::new(),
            url_bytes: 0,
            last_sweep: None,
        }
    }
}

/// OSC 52 clipboard core: current content, read/write-permission flags, per-slot
/// history, and per-slot size cap.
///
/// Extracted from `Terminal` for cohesion (ARC-001). Distinct from the
/// already-extracted `ClipboardSyncState` (Feature 30 event log).
pub(crate) struct ClipboardState {
    /// Clipboard content (OSC 52)
    pub(crate) clipboard_content: Option<String>,
    /// Allow clipboard read operations (security flag for OSC 52 queries)
    pub(crate) allow_clipboard_read: bool,
    /// Allow clipboard write operations (security flag for OSC 52 writes)
    pub(crate) allow_clipboard_write: bool,
    /// OSC 52 writes applied so far; a host compares it across a parse to
    /// learn that the program wrote the clipboard.
    pub(crate) osc_writes: u64,
    /// Clipboard history (multiple slots)
    pub(crate) clipboard_history: HashMap<ClipboardSlot, Vec<ClipboardEntry>>,
    /// Maximum clipboard history entries per slot
    pub(crate) max_clipboard_history: usize,
}

impl Default for ClipboardState {
    fn default() -> Self {
        Self {
            clipboard_content: None,
            allow_clipboard_read: false,
            allow_clipboard_write: true,
            osc_writes: 0,
            clipboard_history: HashMap::new(),
            max_clipboard_history: 10,
        }
    }
}

/// DCS / Sixel graphics-decode state.
///
/// Holds the active Sixel parser, the DCS byte buffer, the active flag, and
/// the action character. Extracted from `Terminal` for cohesion (ARC-001).
pub(crate) struct DcsState {
    /// Current Sixel parser (active during DCS)
    pub(crate) sixel_parser: Option<sixel::SixelParser>,
    /// Buffer for DCS data accumulation
    pub(crate) dcs_buffer: Vec<u8>,
    /// DCS active flag
    pub(crate) dcs_active: bool,
    /// DCS action character ('q' for Sixel/XTGETTCAP/DECRQSS)
    pub(crate) dcs_action: Option<char>,
    /// Which DCS sub-protocol is active (disambiguates Sixel/XTGETTCAP/DECRQSS,
    /// which all share action 'q' but differ by intermediate bytes)
    pub(crate) dcs_kind: DcsKind,
    /// SEC-003: the in-flight DCS exceeded `MAX_DCS_BUFFER`; drop the whole
    /// sequence at unhook instead of processing a truncated payload.
    pub(crate) dcs_overflow: bool,
}

impl Default for DcsState {
    fn default() -> Self {
        Self {
            sixel_parser: None,
            dcs_buffer: Vec::new(),
            dcs_active: false,
            dcs_action: None,
            dcs_kind: DcsKind::Other,
            dcs_overflow: false,
        }
    }
}

/// DECSTBM/DECSLRM scroll + left/right margins (ARC-001 sub-struct)
pub(crate) struct MarginState {
    /// Scroll region top (0-indexed)
    pub(crate) scroll_region_top: usize,
    /// Scroll region bottom (0-indexed)
    pub(crate) scroll_region_bottom: usize,
    /// Use left/right column scroll region (DECLRMM)
    pub(crate) use_lr_margins: bool,
    /// Left column margin (0-indexed, inclusive)
    pub(crate) left_margin: usize,
    /// Right column margin (0-indexed, inclusive)
    pub(crate) right_margin: usize,
}

impl MarginState {
    /// The column a line ends before for a cursor at `col`: past the right
    /// margin when the cursor is inside it, else the screen width.
    pub(crate) fn line_end(&self, col: usize, cols: usize) -> usize {
        if self.use_lr_margins && col <= self.right_margin {
            (self.right_margin + 1).min(cols)
        } else {
            cols
        }
    }

    /// The column leftward motion stops at for a cursor at `col`.
    pub(crate) fn line_start(&self, col: usize) -> usize {
        if self.use_lr_margins && col >= self.left_margin {
            self.left_margin
        } else {
            0
        }
    }

    /// Where a carriage return takes a cursor at `col`: the left margin,
    /// except that a cursor already left of it goes to the first column
    /// unless origin mode holds it inside.
    pub(crate) fn return_col(&self, col: usize, origin_mode: bool) -> usize {
        if self.use_lr_margins && (origin_mode || col >= self.left_margin) {
            self.left_margin
        } else {
            0
        }
    }

    /// Whether left/right margins exclude a cursor at `col`.
    pub(crate) fn excludes_col(&self, col: usize) -> bool {
        self.use_lr_margins && (col < self.left_margin || col > self.right_margin)
    }

    /// The `[left, right]` columns scrolling is confined to, or `None` when
    /// whole rows move.
    pub(crate) fn partial_columns(&self, cols: usize) -> Option<(usize, usize)> {
        let (left, right) = (self.left_margin, self.right_margin);
        (self.use_lr_margins && left <= right && right < cols && (left > 0 || right + 1 < cols))
            .then_some((left, right))
    }

    /// Full-screen margins for a `cols`×`rows` terminal — the geometry the
    /// constructor and every margin reset return to.
    pub(crate) fn new(cols: usize, rows: usize) -> Self {
        Self {
            scroll_region_top: 0,
            scroll_region_bottom: rows.saturating_sub(1),
            use_lr_margins: false,
            left_margin: 0,
            right_margin: cols.saturating_sub(1),
        }
    }
}

/// Saved dynamic- and ANSI-palette colors for one XTPUSHCOLORS stack entry (ENH-003)
#[derive(Debug, Clone)]
pub(crate) struct ColorPaletteSnapshot {
    /// Default foreground (OSC 10 target)
    pub(crate) default_fg: Color,
    /// Default background (OSC 11 target)
    pub(crate) default_bg: Color,
    /// Cursor color (OSC 12 target)
    pub(crate) cursor_color: Color,
    /// Which of the three a program had set (OSC 10, 11, 12)
    pub(crate) program_dynamic: [bool; 3],
    /// ANSI palette entries 0-15 (OSC 4 target)
    pub(crate) ansi_palette: [Color; 16],
    /// The palette entries a program had set (OSC 4)
    pub(crate) program_palette: BTreeMap<u8, (u8, u8, u8)>,
}

/// Color theme: OSC-queryable colors + iTerm2-style rendering color prefs (ARC-001 sub-struct)
#[derive(Debug, Clone)]
pub(crate) struct ColorThemeState {
    /// Default foreground color (for OSC 10 queries)
    pub(crate) default_fg: Color,
    /// Default background color (for OSC 11 queries)
    pub(crate) default_bg: Color,
    /// Cursor color (for OSC 12 queries)
    pub(crate) cursor_color: Color,
    /// The host's foreground, background and cursor colors (written by
    /// `set_default_fg` and its siblings), which OSC 110/111/112 restore.
    /// `None` restores the built-in color.
    pub(crate) configured_fg: Option<Color>,
    pub(crate) configured_bg: Option<Color>,
    pub(crate) configured_cursor: Option<Color>,
    /// Whether a program set the foreground, background and cursor color
    /// (OSC 10, 11, 12). Kept apart from the colors, because a value may
    /// equal the host's.
    pub(crate) program_dynamic: [bool; 3],
    /// ANSI color palette (0-15) - modified by OSC 4/104
    pub(crate) ansi_palette: [Color; 16],
    /// Embedder-configured palette (written by `set_ansi_palette_color`).
    /// RIS and OSC 104 restore `ansi_palette` from this copy, so OSC 4 drift resets to
    /// the configured colors the way xterm restores its resource palette.
    pub(crate) configured_palette: [Color; 16],
    /// The palette entries, 0-255, a program set with OSC 4: what
    /// [`Terminal::program_color_sequences`] sends again. Kept apart from
    /// the live palette, because a value may equal the host's and entries
    /// from 16 up are not rendered.
    pub(crate) program_palette: BTreeMap<u8, (u8, u8, u8)>,
    /// Color stack for XTPUSHCOLORS/XTPOPCOLORS (fg, bg, underline)
    pub(crate) color_stack: Vec<(Color, Color, Option<Color>)>,
    /// Palette stack for XTPUSHCOLORS/XTPOPCOLORS (dynamic + ANSI palette snapshots)
    pub(crate) palette_stack: Vec<ColorPaletteSnapshot>,
    /// High-water mark of palette_stack depth; XTREPORTCOLORS reports it after the
    /// current depth, matching xterm's s->last
    pub(crate) palette_stack_last: usize,
    /// Link/hyperlink color (iTerm2 default: blue #0645ad)
    pub(crate) link_color: Color,
    /// Bold text custom color (iTerm2 default: white #ffffff)
    pub(crate) bold_color: Color,
    /// Cursor guide color (iTerm2 default: light blue #a6e8ff with alpha)
    pub(crate) cursor_guide_color: Color,
    /// Badge color (iTerm2 default: red #ff0000 with alpha)
    pub(crate) badge_color: Color,
    /// Match/search highlight color (iTerm2 default: yellow #ffff00)
    pub(crate) match_color: Color,
    /// Selection background color (iTerm2 default: #b5d5ff)
    pub(crate) selection_bg_color: Color,
    /// Selection foreground/text color (iTerm2 default: #000000)
    pub(crate) selection_fg_color: Color,
    /// Use custom bold color instead of bright variant (iTerm2: "Use custom color for bold text")
    pub(crate) use_bold_color: bool,
    /// Use custom underline color (iTerm2: "Use custom underline color")
    pub(crate) use_underline_color: bool,
    /// Show cursor guide (iTerm2: "Use cursor guide")
    pub(crate) use_cursor_guide: bool,
    /// Use custom selected text color (iTerm2: "Use custom color for selected text")
    pub(crate) use_selected_text_color: bool,
    /// Smart cursor color - auto-adjust based on background (iTerm2: "Smart Cursor Color")
    pub(crate) smart_cursor_color: bool,
    /// Faint/dim text alpha multiplier (0.0-1.0, default 0.5)
    pub(crate) faint_text_alpha: f32,
}

impl ColorThemeState {
    /// The colours cells are resolved through: default pair and ANSI palette.
    pub(crate) fn cell_colors(&self) -> (Color, Color, [Color; 16]) {
        (self.default_fg, self.default_bg, self.ansi_palette)
    }
}

impl ColorThemeState {
    /// The colour a pen takes for "the default foreground" (SGR 0, 39,
    /// DECALN). While the default is the host's, this is the marker an
    /// unstyled cell carries, so the pen and what it writes follow a later
    /// change. A program's own OSC 10 value is stored as itself: embedders
    /// that configure no default read it from the cell.
    pub(crate) fn pen_fg(&self) -> Color {
        let marker = Color::Named(NamedColor::White);
        if self.default_fg == self.configured_fg.unwrap_or(marker) {
            marker
        } else {
            self.default_fg
        }
    }

    /// [`Self::pen_fg`] for the background (SGR 0, 49, DECALN; OSC 11).
    pub(crate) fn pen_bg(&self) -> Color {
        let marker = Color::Named(NamedColor::Black);
        if self.default_bg == self.configured_bg.unwrap_or(marker) {
            marker
        } else {
            self.default_bg
        }
    }
}

impl Default for ColorThemeState {
    fn default() -> Self {
        Self {
            default_fg: Color::Named(NamedColor::White),
            default_bg: Color::Named(NamedColor::Black),
            cursor_color: Color::Named(NamedColor::White),
            configured_fg: None,
            configured_bg: None,
            configured_cursor: None,
            program_dynamic: [false; 3],
            ansi_palette: Terminal::default_ansi_palette(),
            configured_palette: Terminal::default_ansi_palette(),
            program_palette: BTreeMap::new(),
            color_stack: Vec::new(),
            palette_stack: Vec::new(),
            palette_stack_last: 0,
            // iTerm2 default colors (matching Python implementation)
            link_color: Color::Rgb(0x06, 0x45, 0xad), // RGB(0.023, 0.270, 0.678)
            bold_color: Color::Rgb(0xff, 0xff, 0xff), // RGB(1.0, 1.0, 1.0)
            cursor_guide_color: Color::Rgb(0xa6, 0xe8, 0xff), // RGB(0.650, 0.910, 1.000)
            badge_color: Color::Rgb(0xff, 0x00, 0x00), // RGB(1.0, 0.0, 0.0)
            match_color: Color::Rgb(0xff, 0xff, 0x00), // RGB(1.0, 1.0, 1.0)
            selection_bg_color: Color::Rgb(0xb5, 0xd5, 0xff), // #b5d5ff
            selection_fg_color: Color::Rgb(0x00, 0x00, 0x00), // #000000
            // iTerm2 default rendering control options
            use_bold_color: false,
            use_underline_color: false,
            use_cursor_guide: false,
            use_selected_text_color: false,
            smart_cursor_color: false,
            faint_text_alpha: 0.5, // 50% dimming for SGR 2 (faint/dim) text
        }
    }
}

/// DECSACE attribute-change extent: whether DECCARA/DECRARA change the
/// rectangle or the stream between the two corners (VT420).
///
/// The terminal starts in `Rectangle` to preserve the pre-DECSACE behavior;
/// VT420 powers on in stream mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AttributeChangeExtent {
    /// Stream: everything in reading order from (top,left) to (bottom,right)
    Stream,
    /// Rectangle: strictly the addressed rectangle
    #[default]
    Rectangle,
}

/// VT operational modes toggled by DECSET/DECRST-style sequences (ARC-001 sub-struct)
pub(crate) struct TerminalModes {
    /// Auto wrap mode (DECAWM)
    pub(crate) auto_wrap: bool,
    /// Origin mode (DECOM) - cursor addressing relative to scroll region
    pub(crate) origin_mode: bool,
    /// Insert mode (IRM) - Mode 4: when enabled, new characters are inserted
    pub(crate) insert_mode: bool,
    /// Line Feed/New Line Mode (LNM) - Mode 20: when enabled, LF does CR+LF
    pub(crate) line_feed_new_line_mode: bool,
    /// Character protection mode (DECSCA) - when enabled, new chars are guarded
    pub(crate) char_protected: bool,
    /// Reverse video mode (DECSCNM) - globally inverts fg/bg colors
    pub(crate) reverse_video: bool,
    /// Application cursor keys mode
    pub(crate) application_cursor: bool,
    /// Application keypad mode (DECPAM/DECPNM, ESC = / ESC >)
    pub(crate) application_keypad: bool,
    /// Bracketed paste mode
    pub(crate) bracketed_paste: bool,
    /// Mouse tracking mode
    pub(crate) mouse_mode: MouseMode,
    /// Mouse encoding format
    pub(crate) mouse_encoding: MouseEncoding,
    /// Focus tracking enabled
    pub(crate) focus_tracking: bool,
    /// DECSACE extent for DECCARA/DECRARA attribute changes
    pub(crate) attribute_change_extent: AttributeChangeExtent,
    /// Sixel Display Mode (DECSDM, DECSET 80): when set, sixel graphics paint
    /// at the home position without scrolling; when reset (the default),
    /// they paint at the cursor with the scrolling-mode cursor advance.
    pub(crate) sixel_display_mode: bool,
    /// Drop-target reporting (DECSET 2032): while set, the host terminal
    /// reports each file dropped onto this program's pane as
    /// `CSI ? 2032 ; col ; row n` (1-based, pane grid) ahead of its normal
    /// drop handling. A host without the mode ignores it.
    pub(crate) drop_target_reporting: bool,
}

impl Default for TerminalModes {
    fn default() -> Self {
        Self {
            auto_wrap: true,
            origin_mode: false,
            insert_mode: false,
            line_feed_new_line_mode: false,
            char_protected: false,
            reverse_video: false,
            application_cursor: false,
            application_keypad: false,
            bracketed_paste: false,
            mouse_mode: MouseMode::Off,
            mouse_encoding: MouseEncoding::Default,
            focus_tracking: false,
            attribute_change_extent: AttributeChangeExtent::Rectangle,
            sixel_display_mode: false,
            drop_target_reporting: false,
        }
    }
}

/// Current SGR pen: the colors and flags applied to newly written cells
/// (ARC-002 sub-struct; the capability SGR and DECRQSS handlers take).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextAttributes {
    /// Current foreground color
    pub(crate) fg: Color,
    /// Current background color
    pub(crate) bg: Color,
    /// Current underline color (SGR 58) - None means use foreground color
    pub(crate) underline_color: Option<Color>,
    /// Current cell flags
    pub(crate) flags: CellFlags,
    /// The cell border pen: the id of the `BorderSet` every cell the
    /// terminal writes or blanks takes a copy of, 0 for none. A `u32` so
    /// this stays `Copy`: the set itself lives in the terminal's
    /// `BorderStore`.
    pub(crate) border_id: u32,
}

impl Default for TextAttributes {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::White),
            bg: Color::Named(NamedColor::Black),
            underline_color: None,
            flags: CellFlags::default(),
            border_id: 0,
        }
    }
}

/// One screen's DECSC/DECRC saved state (ARC-001 sub-struct). Each screen has
/// its own, as xterm's `sc[whichBuf]`.
pub(crate) struct SavedCursorState {
    /// Saved cursor position (for save/restore)
    pub(crate) saved_cursor: Option<Cursor>,
    /// Saved foreground color
    pub(crate) saved_fg: Color,
    /// Saved background color
    pub(crate) saved_bg: Color,
    /// Saved underline color (SGR 58)
    pub(crate) saved_underline_color: Option<Color>,
    /// Saved cell flags
    pub(crate) saved_flags: CellFlags,
    /// The border pen saved with the rest of the rendition
    pub(crate) saved_border_id: u32,
    /// Charsets, wrap, origin mode and protection
    pub(crate) saved_dec: SavedDecState,
}

impl Default for SavedCursorState {
    fn default() -> Self {
        Self {
            saved_cursor: None,
            // DECSC's saved SGR baseline mirrors the fresh-terminal colors.
            saved_fg: Color::Named(NamedColor::White),
            saved_bg: Color::Named(NamedColor::Black),
            saved_underline_color: None,
            saved_flags: CellFlags::default(),
            saved_border_id: 0,
            saved_dec: SavedDecState::default(),
        }
    }
}

impl SavedCursorState {
    /// DECSC / SCOSC: snapshot the cursor, the SGR pen and `dec`.
    pub(crate) fn save(&mut self, cursor: &Cursor, attrs: &TextAttributes, dec: SavedDecState) {
        self.saved_dec = dec;
        self.saved_cursor = Some(*cursor);
        self.saved_fg = attrs.fg;
        self.saved_bg = attrs.bg;
        self.saved_underline_color = attrs.underline_color;
        self.saved_flags = attrs.flags;
        self.saved_border_id = attrs.border_id;
    }

    /// DECRC / SCORC: restore the snapshot and return the rest of it for the
    /// caller to apply. With nothing saved the slot holds its defaults, which
    /// with the home position is what VT510 and xterm restore.
    pub(crate) fn restore(&self, cursor: &mut Cursor, attrs: &mut TextAttributes) -> SavedDecState {
        // Visibility and style are the terminal's, as in xterm: DECRC does
        // not bring back what they were at the save.
        (cursor.col, cursor.row) = self.saved_cursor.map_or((0, 0), |c| (c.col, c.row));
        attrs.fg = self.saved_fg;
        attrs.bg = self.saved_bg;
        attrs.underline_color = self.saved_underline_color;
        attrs.flags = self.saved_flags;
        attrs.border_id = self.saved_border_id;
        self.saved_dec
    }
}

/// Text-area pixel size in width and height (XTWINOPS 14, and the
/// `CSI 4;h;w t` / `CSI 16 t` reports; ARC-001 sub-struct). Starts derived
/// from the cell count and follows a resize proportionally until a host
/// sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PixelSizeState {
    /// Pixel width of the text area
    pub(crate) width: usize,
    /// Pixel height of the text area
    pub(crate) height: usize,
    /// The size last set or derived, and the grid it was for. A resize scales
    /// from these, so that rounding does not add up.
    pub(crate) base_width: usize,
    pub(crate) base_height: usize,
    pub(crate) base_cols: usize,
    pub(crate) base_rows: usize,
}

impl PixelSizeState {
    /// A `width`×`height` pixel size set for a `cols`×`rows` text area.
    pub(crate) fn new(width: usize, height: usize, cols: usize, rows: usize) -> Self {
        Self {
            width,
            height,
            base_width: width,
            base_height: height,
            base_cols: cols.max(1),
            base_rows: rows.max(1),
        }
    }

    /// Scale the text area to `cols`×`rows`.
    pub(crate) fn resize(&mut self, cols: usize, rows: usize) {
        if self.base_width == 0 || self.base_height == 0 {
            *self = Self::derived(cols, rows);
        } else {
            self.width = self.base_width.saturating_mul(cols) / self.base_cols;
            self.height = self.base_height.saturating_mul(rows) / self.base_rows;
        }
    }

    /// The size a `cols`×`rows` text area starts with: 10×20 pixels per cell.
    pub(crate) fn derived(cols: usize, rows: usize) -> Self {
        Self::new(cols * 10, rows * 20, cols, rows)
    }
}

/// Cell border state (ARC-001 sub-struct): the terminal's interned table of
/// border sets and the cache of wide-character variants.
///
/// A cell's `border_id` is an id into `store` (0 = none), and so is the pen
/// in `TextAttributes`. A wide character does not store the pen whole on
/// both halves: the base cell drops the right-edge segments and corner
/// joints, the spacer the left ones, and each stores its own variant as a
/// separate set. The variants depend only on the pen's set, so they are
/// interned once per pen id and kept in `wide` (keyed by that id): a run of
/// wide characters printed with one pen interns nothing per character.
#[derive(Debug, Default)]
pub(crate) struct BorderState {
    /// The interned border sets.
    pub(crate) store: BorderStore,
    /// `(base variant id, spacer variant id)` for every border id a wide
    /// character has been printed with.
    wide: HashMap<u32, (u32, u32)>,
    /// Whether `cell-border` commands from the byte stream are applied. Host
    /// configuration, not state learned from the stream: it survives RIS and
    /// a snapshot restore and is never serialised. Off by default.
    pub(crate) enabled: bool,
    /// The feature list the capability query is answered with; `None` never
    /// answers. Host configuration like `enabled`. Off by default.
    pub(crate) features: Option<CellBorderFeatures>,
    /// Reclamation budget: whether this parse pass already ran a sweep.
    /// Reset at the start of every pass, so one pass costs at most one.
    swept_this_pass: bool,
    /// When the last sweep ran; `None` until the first.
    last_sweep: Option<Instant>,
    /// How many sweeps have run since the table was installed. Tests read
    /// it to prove the no-exhaustion path never sweeps.
    sweeps: u64,
}

impl BorderState {
    /// Install `store`, a table read back from a snapshot, in place of the
    /// current one and drop the cached variants: they are derived again from
    /// the new table on demand. The enablement switches are host
    /// configuration and stay as they were, and so does the sweep budget: a
    /// restore does not buy a fresh sweep.
    pub(crate) fn replace_store(&mut self, store: BorderStore) {
        self.store = store;
        self.wide = HashMap::new();
    }

    /// The `(base, spacer)` border ids a wide character stores when its pen
    /// or cell carries `id`, when they are cached: `None` until a pen
    /// command committed the pair or a print derived it, and again after a
    /// restore or a sweep dropped the entry. `Terminal::wide_pair_for` fills
    /// a miss.
    pub(crate) fn cached_wide_variants(&self, id: u32) -> Option<(u32, u32)> {
        self.wide.get(&id).copied()
    }

    /// Intern the `(base, spacer)` variants a wide character printed with
    /// `id` stores, as one batch: either both land or neither does
    /// ([`BorderStore::intern_all`]), so a table without room for the pair
    /// never keeps one half of it. The result is not cached; that is the
    /// caller's, once it commits.
    pub(crate) fn intern_wide_variants(&mut self, id: u32) -> Result<(u32, u32), BorderStoreError> {
        let [_, base, spacer] = Self::wide_variant_batch(self.store.get(id));
        let ids = self.store.intern_all(&[base, spacer])?;
        Ok((ids[0], ids[1]))
    }

    /// The sets a pen holding `set` needs interned before it commits: the
    /// set itself and the two variants a wide character printed with it
    /// stores on its cells. Interning them as one batch
    /// ([`BorderStore::intern_all`]) makes a full table refuse the pen
    /// command whole, with no pen set left behind.
    pub(crate) fn wide_variant_batch(set: BorderSet) -> [BorderSet; 3] {
        crate::cell_borders::wide_variants(set)
    }

    /// Remember that pen `id` prints its wide characters with
    /// `(base, spacer)`, the ids [`Self::wide_variant_batch`] interned to.
    /// Id 0 needs no entry: it never reaches the cache.
    pub(crate) fn cache_wide_variants(&mut self, id: u32, base: u32, spacer: u32) {
        if id != 0 {
            self.wide.insert(id, (base, spacer));
        }
    }

    /// Mark `base` and `spacer` in `live` for every cached pair whose key
    /// is already live: the cache promises that a live key resolves to its
    /// pair, so a live key keeps both variants with it. A dead key keeps
    /// nothing: its entry is dropped by [`Self::remap_wide_variants`].
    pub(crate) fn mark_cached_variants(&self, live: &mut [bool]) {
        for (key, (base, spacer)) in &self.wide {
            if live.get(*key as usize).copied().unwrap_or(false) {
                for id in [*base, *spacer] {
                    if let Some(slot) = live.get_mut(id as usize) {
                        *slot = true;
                    }
                }
            }
        }
    }

    /// Rebuild the cache through `remap` after a compaction: keys and both
    /// ids of every value are old ids. An entry whose key was dropped goes,
    /// so the cache never keeps a set alive on its own.
    pub(crate) fn remap_wide_variants(&mut self, remap: &[u32]) {
        let map = |id: u32| remap.get(id as usize).copied().unwrap_or(0);
        self.wide = self
            .wide
            .iter()
            .filter_map(|(key, (base, spacer))| {
                let key = map(*key);
                (key != 0).then_some((key, (map(*base), map(*spacer))))
            })
            .collect();
    }

    /// Start of a parse pass: this pass has not swept yet.
    pub(crate) fn begin_pass(&mut self) {
        self.swept_this_pass = false;
    }

    /// Whether a sweep may run now: at most one per pass, and
    /// `interval` at least between two.
    pub(crate) fn sweep_allowed(&self, interval: std::time::Duration) -> bool {
        !self.swept_this_pass && self.last_sweep.is_none_or(|at| at.elapsed() >= interval)
    }

    /// Charge the budget for a sweep, fruitful or not: both scan every cell.
    pub(crate) fn record_sweep(&mut self) {
        self.swept_this_pass = true;
        self.last_sweep = Some(Instant::now());
        self.sweeps += 1;
    }

    /// How many sweeps have run since the table was installed.
    #[cfg(test)]
    pub(crate) fn sweep_count(&self) -> u64 {
        self.sweeps
    }

    /// Test hook: forget the pass and the clock, so the next full table may
    /// sweep however recent the last one was.
    #[cfg(test)]
    pub(crate) fn allow_sweep_now(&mut self) {
        self.swept_this_pass = false;
        self.last_sweep = None;
    }

    /// Test hook: the opposite of [`Self::allow_sweep_now`]. Pins the clock
    /// so the interval refuses a sweep however slowly the test runs, where
    /// a real `Instant` would release under load.
    #[cfg(test)]
    pub(crate) fn hold_sweep_clock(&mut self) {
        self.last_sweep = Instant::now().checked_add(std::time::Duration::from_secs(3600));
    }
}

/// Feature 31 command/CWD execution history (ARC-001 sub-struct)
#[derive(Default)]
pub(crate) struct CommandHistoryState {
    /// Command execution history
    pub(crate) command_history: Vec<CommandExecution>,
    /// Current executing command
    pub(crate) current_command: Option<CommandExecution>,
    /// Working directory change history
    pub(crate) cwd_changes: Vec<CwdChange>,
}

/// Embedder configuration RIS must not touch (ARC-100).
///
/// `reset()` carries this struct across with one swap, so a field added
/// here survives `ESC c` by construction. Settings a program can also
/// change by escape sequence keep a `configured_*` baseline here while the
/// live value stays on `Terminal`; RIS restores the live value from the
/// baseline, never the other way round, so a program's change cannot
/// outlive a reset.
pub(crate) struct HostConfig {
    /// Bold brightening: bold ANSI colors 0-7 render as 8-15.
    pub(crate) bold_brightening: bool,
    /// OSC 1337 file-transfer payload cap, mirrored into
    /// `FileTransferManager` (which enforces it) by `apply_host_config`.
    pub(crate) max_transfer_size: usize,
    /// Host-supplied window position in pixels, for XTWINOPS 13 (`CSI 13 t`).
    pub(crate) window_position: (i32, i32),
    /// Host-supplied iconified state, for XTWINOPS 11 (`CSI 11 t`).
    pub(crate) window_iconified: bool,
    /// Maximum mouse events and positions retained.
    pub(crate) max_mouse_history: usize,
    /// Maximum inline images retained.
    pub(crate) max_inline_images: usize,
    /// Maximum command history entries.
    pub(crate) max_command_history: usize,
    /// Maximum CWD change history entries.
    pub(crate) max_cwd_history: usize,
    /// Conformance level RIS restores; DECSCL changes only the live level.
    pub(crate) configured_conformance_level: crate::conformance_level::ConformanceLevel,
    /// Warning bell volume RIS restores; DECSWBV changes only the live value.
    pub(crate) configured_warning_bell_volume: u8,
    /// Margin bell volume RIS restores; DECSMBV changes only the live value.
    pub(crate) configured_margin_bell_volume: u8,
    /// Store scrollback lines without their trailing default cells
    /// ([`Terminal::set_compact_scrollback`]).
    pub(crate) compact_scrollback: bool,
    /// Resize the screens the way xterm.js resizes its buffers
    /// ([`Terminal::set_xterm_resize`]).
    pub(crate) xterm_resize: bool,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bold_brightening: true, // iTerm2 default behavior
            max_transfer_size: crate::terminal::file_transfer::DEFAULT_MAX_TRANSFER_SIZE,
            window_position: (0, 0),
            window_iconified: false,
            max_mouse_history: 100,
            max_inline_images: 100,
            max_command_history: 100,
            max_cwd_history: 50,
            // VT520 for maximum compatibility
            configured_conformance_level: crate::conformance_level::ConformanceLevel::default(),
            configured_warning_bell_volume: 4,
            configured_margin_bell_volume: 4,
            compact_scrollback: false,
            xterm_resize: false,
        }
    }
}

/// Progress bars (OSC 9;4 + named OSC 934) + bell event counter (ARC-001 sub-struct)
#[derive(Debug, Clone, Default)]
pub(crate) struct ProgressBellState {
    /// Progress bar state from OSC 9;4 sequences (ConEmu/Windows Terminal style)
    pub(crate) progress_bar: ProgressBar,
    /// Named progress bars from OSC 934 sequences (keyed by ID)
    pub(crate) named_progress_bars: HashMap<String, NamedProgressBar>,
    /// Keys of `named_progress_bars`, oldest first
    pub(crate) named_progress_order: VecDeque<String>,
    /// Bell event counter - incremented each time bell (BEL/\x07) is received
    pub(crate) bell_count: u64,
}

/// cap: Named progress bars kept at once; the oldest is removed.
const MAX_NAMED_PROGRESS_BARS: usize = 128;

/// cap: Bytes of a progress bar id or label; longer bars are ignored.
const MAX_PROGRESS_TEXT_BYTES: usize = 1024;

impl ProgressBellState {
    /// Set or update a named progress bar and publish the change.
    pub(crate) fn set_named(&mut self, bar: NamedProgressBar, events: &mut EventBroker) {
        let id = bar.id.clone();
        let state = bar.state;
        let percent = bar.percent;
        let label = bar.label.clone();
        if id.len() > MAX_PROGRESS_TEXT_BYTES
            || label
                .as_ref()
                .is_some_and(|l| l.len() > MAX_PROGRESS_TEXT_BYTES)
        {
            return;
        }
        if !self.named_progress_bars.contains_key(&id) {
            while self.named_progress_bars.len() >= MAX_NAMED_PROGRESS_BARS {
                let Some(oldest) = self.named_progress_order.pop_front() else {
                    break;
                };
                self.remove_named(&oldest, events);
            }
            self.named_progress_order.push_back(id.clone());
        }
        self.named_progress_bars.insert(id.clone(), bar);
        events.push(TerminalEvent::ProgressBarChanged {
            action: ProgressBarAction::Set,
            id,
            state: Some(state),
            percent: Some(percent),
            label,
        });
    }

    /// Remove a named progress bar; publishes and returns true only when it existed.
    pub(crate) fn remove_named(&mut self, id: &str, events: &mut EventBroker) -> bool {
        if self.named_progress_bars.remove(id).is_some() {
            self.named_progress_order.retain(|k| k != id);
            events.push(TerminalEvent::ProgressBarChanged {
                action: ProgressBarAction::Remove,
                id: id.to_string(),
                state: None,
                percent: None,
                label: None,
            });
            true
        } else {
            false
        }
    }

    /// Remove every named progress bar; publishes only when any existed.
    pub(crate) fn remove_all_named(&mut self, events: &mut EventBroker) {
        if !self.named_progress_bars.is_empty() {
            self.named_progress_bars.clear();
            self.named_progress_order.clear();
            events.push(TerminalEvent::ProgressBarChanged {
                action: ProgressBarAction::RemoveAll,
                id: String::new(),
                state: None,
                percent: None,
                label: None,
            });
        }
    }
}

/// VT520 bell volumes set by DECSWBV/DECSMBV (ARC-001 sub-struct). RIS
/// restores both from the host-configured baseline in [`HostConfig`].
pub(crate) struct BellVolumeState {
    /// Warning bell volume (0=off, 1-8=volume levels) - VT520 DECSWBV
    pub(crate) warning: u8,
    /// Margin bell volume (0=off, 1-8=volume levels) - VT520 DECSMBV
    pub(crate) margin: u8,
}

impl Default for BellVolumeState {
    fn default() -> Self {
        Self {
            warning: 4,
            margin: 4,
        }
    }
}

/// Byte buffers a parse pass reuses (ARC-001 sub-struct): their capacity is
/// kept between passes instead of being reallocated.
#[derive(Default)]
pub(crate) struct ParseBuffers {
    /// Printable ASCII the parser handed to `print` and that is not on the
    /// grid yet. It is written as one run (see `Terminal::flush_print_run`)
    /// before any other parser callback and before a parse pass returns, so
    /// no code ever observes it pending.
    pub(crate) print_run: Vec<u8>,
    /// The start of a UTF-8 character the last read cut off, held back until
    /// the rest arrives.
    pub(crate) utf8_tail: [u8; 4],
    pub(crate) utf8_tail_len: u8,
    /// The escape sequence received in part, for screen snapshots.
    pub(crate) unfinished: super::unfinished::Unfinished,
    /// See [`Terminal::forward_withholds_sequence`].
    pub(crate) forward_withheld: bool,
}

/// Kitty TGP APC pre-filter state (ARC-001 sub-struct). vte 0.15 does not
/// expose APC payloads to `Perform`, so `Terminal::process` strips them out
/// before the bytes reach the parser.
#[derive(Default)]
pub(crate) struct ApcPrefilterState {
    /// Streaming filter state carried across `process()` calls.
    pub(crate) filter: ApcFilterState,
    /// Accumulator for the in-flight Kitty APC payload bytes.
    pub(crate) buffer: Vec<u8>,
    /// Reusable scratch buffer for the non-APC bytes of a filtered chunk
    /// (ARC-008): its capacity is reused instead of reallocated per call.
    pub(crate) passthrough: Vec<u8>,
}

/// Unicode width configuration + normalization form (ARC-001 sub-struct)
#[derive(Default)]
pub(crate) struct UnicodeConfigState {
    /// Unicode width configuration for character width calculations
    pub(crate) width_config: crate::unicode_width_config::WidthConfig,
    /// Unicode normalization form for text stored in cells
    pub(crate) normalization_form: crate::unicode_normalization_config::NormalizationForm,
    /// Count widths per code point, as `wcwidth` does, instead of per
    /// grapheme cluster ([`crate::terminal::Terminal::set_codepoint_widths`]).
    pub(crate) codepoint_widths: bool,
}

/// Security flags: OSC 7 acceptance + insecure-sequence disable (ARC-001 sub-struct)
pub(crate) struct SecurityFlagsState {
    /// Accept OSC 7 directory tracking sequences. Defaults to `false`
    /// (audit finding SEC-005, defense in depth): the reported cwd is
    /// remote-emitted program output, so hosts that want directory
    /// tracking opt in with `Terminal::set_accept_osc7(true)`.
    pub(crate) accept_osc7: bool,
    /// Disable potentially insecure escape sequences
    pub(crate) disable_insecure_sequences: bool,
    /// Accept inline graphics from terminal output. Defaults to `true`; a
    /// host that does not draw images turns it off with
    /// [`Terminal::set_graphics_enabled`].
    pub(crate) graphics_enabled: bool,
    /// Maximum total OSC data length in bytes before a sequence is rejected as
    /// a memory-exhaustion guard (QA-012/SEC-003). Defaults to 1 MiB; the
    /// pre-SEC-003 default of 128 MiB only bounded the *dispatch* check while
    /// vte's internal buffer grew unbounded. Enforced incrementally by the
    /// guard in [`Terminal::advance_parser`], which stops feeding payload
    /// bytes to vte once the in-flight OSC exceeds this. Deployments pushing
    /// larger inline images (iTerm2/Kitty base64) can raise it via
    /// [`Terminal::set_max_osc_data_length`].
    pub(crate) max_osc_data_length: usize,
    /// SEC-003 incremental OSC guard: previous byte was ESC (candidate OSC
    /// start).
    pub(crate) osc_seen_esc: bool,
    /// SEC-003 incremental OSC guard: inside an OSC payload.
    pub(crate) osc_in_osc: bool,
    /// SEC-003 incremental OSC guard: payload bytes fed for the in-flight OSC.
    pub(crate) osc_in_flight: usize,
    /// The first bytes of the in-flight OSC payload, which name the commands
    /// that may hold more than 16 parameters.
    pub(crate) osc_prefix: [u8; 6],
    /// The `;` bytes of the in-flight OSC payload.
    pub(crate) osc_semicolons: usize,
    /// SEC-003 incremental OSC guard: set when the in-flight OSC exceeded
    /// `max_osc_data_length`; the next `osc_dispatch` is dropped whole.
    pub(crate) osc_discard_dispatch: bool,
}

impl Default for SecurityFlagsState {
    fn default() -> Self {
        Self {
            accept_osc7: false,
            disable_insecure_sequences: false,
            graphics_enabled: true,
            max_osc_data_length: DEFAULT_MAX_OSC_DATA_LENGTH,
            osc_seen_esc: false,
            osc_in_osc: false,
            osc_in_flight: 0,
            osc_prefix: [0; 6],
            osc_semicolons: 0,
            osc_discard_dispatch: false,
        }
    }
}

/// Default max OSC data length: 1 MiB (SEC-003; was 128 MiB, which only
/// checked at dispatch after vte had already buffered the payload).
/// cap: Payload bytes accepted for one OSC sequence from terminal output.
pub const DEFAULT_MAX_OSC_DATA_LENGTH: usize = 1024 * 1024;

/// OSC 1337 badge format string + session variables for evaluation (ARC-001 sub-struct)
#[derive(Debug, Clone)]
pub(crate) struct BadgeState {
    /// Badge format string (from OSC 1337 SetBadgeFormat)
    /// Contains template with \(variable) placeholders
    pub(crate) badge_format: Option<String>,
    /// Session variables for badge format evaluation
    pub(crate) session_variables: crate::badge::SessionVariables,
    /// The badge text viewers were last told, or that the host last set.
    pub(crate) announced: Option<String>,
    /// Something `evaluate` reads changed since `announced` was compared.
    pub(crate) changed: bool,
    /// The host took the variables mutably: record its text before the next
    /// comparison.
    pub(crate) host_edited: bool,
}

/// cap: Distinct user variables (OSC 1337 SetUserVar and trigger set_variable actions) kept.
const MAX_USER_VARS: usize = 256;

/// cap: Total bytes of user variable names and values.
const MAX_USER_VAR_BYTES: usize = 1024 * 1024;

impl BadgeState {
    /// The badge format evaluated against the session variables, or `None`
    /// when no format is set.
    pub(crate) fn evaluate(&self) -> Option<String> {
        self.badge_format
            .as_ref()
            .map(|format| crate::badge::evaluate_badge_format(format, &self.session_variables))
    }

    /// Take the current text as known to viewers: nothing is announced for it.
    pub(crate) fn record_announced(&mut self) {
        self.announced = self.evaluate();
        self.changed = false;
    }

    /// Record, without announcing, what the host wrote into the variables.
    pub(crate) fn absorb_host_edits(&mut self) {
        if std::mem::take(&mut self.host_edited) {
            self.announced = self.evaluate();
        }
    }

    /// Publish `BadgeChanged` if a change since the last comparison altered
    /// the evaluated text. Several changes make one event.
    pub(crate) fn announce_change(&mut self, events: &mut EventBroker) {
        if !std::mem::take(&mut self.changed) || self.badge_format.is_none() {
            return;
        }
        let text = self.evaluate();
        if text != self.announced {
            self.announced.clone_from(&text);
            events.push(TerminalEvent::BadgeChanged(text));
        }
    }

    /// Set a user variable, publishing `UserVarChanged` only when the value changed.
    pub(crate) fn set_user_var(&mut self, name: String, value: String, events: &mut EventBroker) {
        let custom = &self.session_variables.custom;
        let old_value = custom.get(&name).cloned();
        let others: usize = custom
            .iter()
            .filter(|(key, _)| **key != name)
            .map(|(key, value)| key.len() + value.len())
            .sum();
        if (old_value.is_none() && custom.len() >= MAX_USER_VARS)
            || others + name.len() + value.len() > MAX_USER_VAR_BYTES
        {
            return;
        }
        let changed = old_value.as_deref() != Some(&value);
        self.session_variables
            .custom
            .insert(name.clone(), value.clone());
        if changed {
            self.changed = true;
            events.push(TerminalEvent::UserVarChanged {
                name,
                value,
                old_value,
            });
        }
    }
}

/// Unified graphics/inline-image/file machinery: graphics store, Sixel limits,
/// cell pixel dimensions, iTerm2 multipart transfer state, file transfer manager.
/// (ARC-001 sub-struct)
#[doc(hidden)]
pub struct GraphicsState {
    /// Unified graphics storage (Sixel, iTerm2, Kitty)
    pub(crate) graphics_store: GraphicsStore,
    /// Sixel resource limits (per-terminal, for decoding)
    pub(crate) sixel_limits: sixel::SixelLimits,
    /// Cell dimensions in pixels (width, height) for sixel graphics
    /// Default (1, 2) is for text-mode TUI with half-block rendering
    /// Pixel renderers should set actual cell dimensions
    pub(crate) cell_dimensions: (u32, u32),
    /// iTerm2 multi-part image transfer state (MultipartFile/FilePart protocol)
    pub(crate) iterm_multipart_buffer: Option<ITermMultipartState>,
    /// File transfer manager for tracking file downloads and uploads
    pub(crate) file_transfer_manager: FileTransferManager,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            // GraphicsStore::default() is with_limits(GraphicsLimits::default())
            graphics_store: GraphicsStore::default(),
            sixel_limits: sixel::SixelLimits::default(),
            cell_dimensions: (1, 2), // Default for TUI half-block rendering
            iterm_multipart_buffer: None,
            file_transfer_manager: FileTransferManager::default(),
        }
    }
}

/// Unified aggregate budget for everything untrusted PTY output can retain
/// (ENH-062): the graphics store, the iTerm2 multipart buffer, and the
/// file-transfer manager all reserve against this one total. The `Arc` is
/// shared into both stores by [`Terminal::wire_output_budget`]; RIS carries
/// the sub-struct across so the configured total survives resets (ARC-100).
pub(crate) struct OutputBudgetState {
    pub(crate) budget: Arc<OutputMemoryBudget>,
}

impl Default for OutputBudgetState {
    fn default() -> Self {
        Self {
            budget: Arc::new(OutputMemoryBudget::new(DEFAULT_OUTPUT_MEMORY_BUDGET)),
        }
    }
}

impl OutputBudgetState {
    /// Publish the unified `OutputBudgetExceeded` event for a store whose
    /// admission, growth, or eviction decision was refused by the budget.
    pub(crate) fn report_exceeded(
        &self,
        events: &mut EventBroker,
        store: BudgetStore,
        bytes: usize,
    ) {
        events.push(TerminalEvent::OutputBudgetExceeded { store, bytes });
    }
}

#[cfg(test)]
mod sync_marker_scan_tests {
    use super::{SyncMarker, SyncMarkerScan};

    /// `find` without its shortcuts.
    fn stepped(scan: &mut SyncMarkerScan, data: &[u8], wanted: SyncMarker) -> Option<usize> {
        data.iter()
            .position(|&byte| scan.step(byte) == Some(wanted))
            .map(|at| at + 1)
    }

    #[test]
    fn find_matches_stepping_every_byte() {
        const PIECES: &[&[u8]] = &[
            b"\x1b",
            b"[",
            b"?",
            b"2026",
            b";",
            b":",
            b"h",
            b"l",
            b"c",
            b"]",
            b"m",
            b" ",
            b"\n",
            b"\x18",
            b"\x7f",
            b"\x80",
            b"\x1b[",
            b"\x1b[?2026h",
            b"\x1b[?2026l",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for _ in 0..200_000 {
            let data: Vec<u8> = (0..next(12))
                .flat_map(|_| PIECES[next(PIECES.len())].iter().copied())
                .collect();
            let wanted = [SyncMarker::Begin, SyncMarker::End][next(2)];
            let (first, second) = data.split_at(next(data.len() + 1));
            let (mut fast, mut slow) = (SyncMarkerScan::default(), SyncMarkerScan::default());
            for chunk in [first, second] {
                let found = fast.find(chunk, wanted);
                assert_eq!(found, stepped(&mut slow, chunk, wanted), "{data:?}");
                // Both stop at the same byte, so they stay comparable.
                if found.is_some() {
                    break;
                }
            }
            // The state left behind shows in what completes it.
            for tail in [&b"?2026h"[..], b"[?2026h", b"2026h", b"h", b"c"] {
                let (mut a, mut b) = (fast, slow);
                assert_eq!(
                    a.find(tail, wanted),
                    stepped(&mut b, tail, wanted),
                    "{data:?}"
                );
            }
        }
    }
}
