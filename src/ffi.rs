//! FFI-safe types and C API for embedding the terminal emulator
//!
//! This module provides `#[repr(C)]` types that can be safely shared across
//! FFI boundaries (Swift, Kotlin/JNI, C/C++, etc.) and extern "C" functions
//! for creating, querying, and observing terminal state.

use std::collections::HashSet;
use std::ffi::{c_char, CString};
use std::sync::Arc;

/// A C string plus its byte length for the FFI snapshot fields (SEC-117).
///
/// The length must always name the bytes of the string the pointer names —
/// `strlen` of the result, never the source's length. An interior NUL
/// cannot ride in a C string, so it is replaced with U+FFFD rather than
/// truncating (the old `unwrap_or_default` shape reported the source
/// length beside an empty string, and a consumer honoring the length
/// over-read the heap).
fn to_c_string(s: &str) -> (*mut c_char, u32) {
    // Infallible: the only failure mode of `CString::new` is an interior
    // NUL, replaced above.
    let cs = if s.contains('\0') {
        CString::new(s.replace('\0', "\u{FFFD}")).expect("interior NUL replaced")
    } else {
        CString::new(s).expect("no interior NUL")
    };
    let len = cs.as_bytes().len() as u32;
    (cs.into_raw(), len)
}

use crate::cell::UnderlineStyle;
use crate::color::Color;
use crate::graphics::kitty::FileMediaMode;
use crate::mouse::MouseMode;
use crate::observer::{HostNotice, TerminalObserver};
use crate::terminal::{
    grid_size_supported, Terminal, TerminalEvent, TerminalEventKind, TransferStatus, Urgency,
};

// ---------------------------------------------------------------------------
// SharedCell — one cell in the grid, repr(C)-safe
// ---------------------------------------------------------------------------

/// A single terminal cell in a C-compatible layout.
///
/// The `text` field holds the UTF-8 bytes of the base character (up to 4 bytes
/// for any Unicode scalar value). `text_len` indicates how many bytes are valid.
/// When the cell also carries combining marks, `attrs` has
/// `TERM_ATTR_HAS_COMBINING` set and `ptec_terminal_read_cell_grapheme` returns the
/// full UTF-8 cluster (ARC-101).
///
/// Colors are resolved for display (ARC-101): the live ANSI palette (OSC 4),
/// the terminal default colors (OSC 10/11) for default cells, flagged with
/// `TERM_ATTR_DEFAULT_FG` / `TERM_ATTR_DEFAULT_BG`, and bold brightening. A
/// color counts as default when it equals the unstyled color or the current
/// OSC 10/11 value ([`Terminal::resolve_cell_colors`]).
#[repr(C)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCell {
    /// UTF-8 encoded character bytes (up to 4 bytes for any Unicode scalar)
    pub text: [u8; 4],
    /// Number of valid bytes in `text`
    pub text_len: u8,
    /// Foreground color — red component
    pub fg_r: u8,
    /// Foreground color — green component
    pub fg_g: u8,
    /// Foreground color — blue component
    pub fg_b: u8,
    /// Background color — red component
    pub bg_r: u8,
    /// Background color — green component
    pub bg_g: u8,
    /// Background color — blue component
    pub bg_b: u8,
    /// Bitfield: `TERM_CELL_*` cell attributes (bits 0-11) plus the
    /// `TERM_ATTR_*` readback bits (12-15)
    pub attrs: u16,
    /// Display width of the character (typically 1 or 2)
    pub width: u8,
}

/// `SharedCell.attrs` readback bits above the `TERM_CELL_*` attribute bits
/// (ARC-101). The values are the `TERM_ATTR_*` defines in
/// terminal_core_layout.h, pinned by `layout_header_defines_match_rust`.
/// The `u16` is full: every bit 12-15 is assigned, so a further readback
/// bit needs a new field, not a bit here.
pub mod attr_bits {
    /// The foreground is the terminal default (OSC 10), not an SGR color.
    pub const DEFAULT_FG: u16 = 1 << 12;
    /// The background is the terminal default (OSC 11), not an SGR color.
    pub const DEFAULT_BG: u16 = 1 << 13;
    /// The cell carries combining marks after its base character; read the
    /// full cluster with `ptec_terminal_read_cell_grapheme`.
    pub const HAS_COMBINING: u16 = 1 << 14;
    /// The cell carries cell borders. Read which segments draw with
    /// `ptec_terminal_read_row_border_masks`; the bit alone says only that
    /// at least one does.
    pub const HAS_BORDERS: u16 = 1 << 15;
}

// ---------------------------------------------------------------------------
// SharedState — full terminal snapshot, repr(C)-safe
// ---------------------------------------------------------------------------

/// A complete, C-compatible snapshot of the terminal state.
///
/// All heap-allocated fields (`title`, `cwd`, `cells`) are owned by this struct
/// and freed on `Drop`.
#[repr(C)]
pub struct SharedState {
    /// Number of columns in the terminal grid
    pub cols: u32,
    /// Number of rows in the terminal grid
    pub rows: u32,
    /// Current cursor column (0-indexed)
    pub cursor_col: u32,
    /// Current cursor row (0-indexed)
    pub cursor_row: u32,
    /// Whether the cursor is visible
    pub cursor_visible: bool,
    /// Whether the alternate screen buffer is active
    pub alt_screen_active: bool,
    /// Mouse tracking mode (0=Off, 1=X10, 2=Normal, 3=ButtonEvent, 4=AnyEvent)
    pub mouse_mode: u8,
    /// Terminal title as a NUL-terminated C string (owned)
    pub title: *mut c_char,
    /// Length of the title string in bytes (not counting NUL)
    pub title_len: u32,
    /// Current working directory as a NUL-terminated C string (owned), or null
    pub cwd: *mut c_char,
    /// Length of the cwd string in bytes (not counting NUL), 0 if cwd is null
    pub cwd_len: u32,
    /// Pointer to an array of `cell_count` SharedCell values (owned)
    pub cells: *mut SharedCell,
    /// Total number of cells (cols * rows)
    pub cell_count: u32,
    /// Number of lines currently in the scrollback buffer
    pub scrollback_lines: u32,
    /// Total lines (visible + scrollback)
    pub total_lines: u32,
}

impl SharedState {
    /// Build a `SharedState` snapshot from the current terminal state.
    ///
    /// The returned value owns all heap memory and will free it on drop.
    /// Raw pointers (`title`, `cwd`, `cells`) are valid only for the lifetime
    /// of this `SharedState` — accessing them after `Drop` is undefined behavior.
    ///
    /// # Safety Contract
    ///
    /// Callers must ensure:
    /// - The `Terminal` reference is not accessed concurrently from other threads
    ///   while this snapshot is being built
    /// - The returned `SharedState` must not outlive any external references to its
    ///   raw pointer fields (`title`, `cwd`, `cells`)
    /// - The `cells` pointer is valid for `cell_count` elements only
    /// - The `title` pointer (if non-null) is a NUL-terminated C string of `title_len` bytes
    /// - The `cwd` pointer (if non-null) is a NUL-terminated C string of `cwd_len` bytes
    /// - Only one `SharedState` should be built from a `Terminal` at a time to prevent
    ///   data races on the underlying grid state
    pub fn from_terminal(term: &Terminal) -> Self {
        let grid = term.active_grid();
        let cols = grid.cols();
        let rows = grid.rows();
        let cursor = term.cursor();

        let mouse_mode = mouse_mode_code(term.mouse_mode());

        // Title
        let (title, title_len) = to_c_string(term.title());

        // CWD
        let (cwd, cwd_len) = match term.current_directory() {
            Some(s) => to_c_string(s),
            None => (std::ptr::null_mut(), 0u32),
        };

        // Cells
        let mut cells_vec: Vec<SharedCell> = Vec::with_capacity(cols * rows);
        let pad = SharedCell::padding(term);

        for row_idx in 0..rows {
            if let Some(row_cells) = grid.row(row_idx) {
                for col_idx in 0..cols {
                    let cell = row_cells
                        .get(col_idx)
                        .map(|c| SharedCell::from_cell(term, c))
                        .unwrap_or_else(|| pad.clone());
                    cells_vec.push(cell);
                }
            } else {
                // Row doesn't exist — fill with default cells
                for _ in 0..cols {
                    cells_vec.push(pad.clone());
                }
            }
        }

        // The count comes from the allocation itself, so `Drop` rebuilds
        // exactly the slice `Box::into_raw` released (QA-215).
        let cells: Box<[SharedCell]> = cells_vec.into_boxed_slice();
        let cell_count = u32::try_from(cells.len()).expect("grid cell count fits in u32");
        let cells = Box::into_raw(cells).cast::<SharedCell>();

        // The alternate screen has no scrollback of its own.
        let scrollback = if term.is_alt_screen_active() {
            0
        } else {
            term.scrollback_stats().total_lines
        };

        SharedState {
            cols: cols as u32,
            rows: rows as u32,
            cursor_col: cursor.col as u32,
            cursor_row: cursor.row as u32,
            cursor_visible: cursor.visible,
            alt_screen_active: term.is_alt_screen_active(),
            mouse_mode,
            title,
            title_len,
            cwd,
            cwd_len,
            cells,
            cell_count,
            scrollback_lines: scrollback as u32,
            total_lines: (scrollback + rows) as u32,
        }
    }
}

impl Drop for SharedState {
    fn drop(&mut self) {
        // Free the title CString
        if !self.title.is_null() {
            // SAFETY: `title` came from `CString::into_raw` in `to_c_string`;
            // nulling it below makes this the only reconstruction.
            unsafe {
                let _ = CString::from_raw(self.title);
            }
            self.title = std::ptr::null_mut();
        }

        // Free the cwd CString
        if !self.cwd.is_null() {
            // SAFETY: as for `title` — a non-null `cwd` is always a
            // `to_c_string` allocation, freed exactly once.
            unsafe {
                let _ = CString::from_raw(self.cwd);
            }
            self.cwd = std::ptr::null_mut();
        }

        // Free the cells array. A zero-length box round-trips through
        // into_raw/from_raw as a dangling non-null pointer, so no length
        // guard is needed.
        if !self.cells.is_null() {
            let slice = std::ptr::slice_from_raw_parts_mut(self.cells, self.cell_count as usize);
            // SAFETY: `cells` and `cell_count` came from one
            // `Box::<[SharedCell]>::into_raw` in `from_terminal`; nulling the
            // pointer below makes this the only reconstruction.
            drop(unsafe { Box::from_raw(slice) });
            self.cells = std::ptr::null_mut();
        }
    }
}

// ---------------------------------------------------------------------------
// TerminalObserverVtable — C function-pointer table for observers
// ---------------------------------------------------------------------------

/// The callback shape shared by the text slots of [`TerminalObserverVtable`]:
/// receives the vtable's `user_data` and a NUL-terminated, Debug-formatted
/// event description valid only for the duration of the call. A named alias
/// (not an inline type) so cbindgen emits the `term_event_cb` typedef the
/// C header promises (ENH-027).
// snake_case on purpose: the name is the C typedef the header exports.
#[allow(nonstandard_style)]
pub type term_event_cb =
    Option<unsafe extern "C" fn(user_data: *mut std::ffi::c_void, event_text: *const c_char)>;

/// The structured-event callback of [`TerminalObserverVtable::on_event_v2`]
/// (ARC-114): receives the vtable's `user_data` and one [`TermEvent`], both
/// valid only for the duration of the call.
// snake_case on purpose: the name is the C typedef the header exports.
#[allow(nonstandard_style)]
pub type term_event_v2_cb =
    Option<unsafe extern "C" fn(user_data: *mut std::ffi::c_void, event: *const TermEvent)>;

/// One terminal event in structured form, delivered to `on_event_v2`
/// (ARC-114).
///
/// `kind` is a `TERM_EVENT_*` code (terminal_core_layout.h). `payload` is a
/// UTF-8 JSON object of `payload_len` bytes, **not** NUL-terminated: text
/// fields are JSON strings, so an interior NUL arrives escaped (`\u0000`)
/// instead of truncating the payload. Its keys are the event's named fields
/// (the same keys as the Python event dicts, including `"type"`); an unset
/// optional field is present as `null`. The key set is part of the
/// `TERM_CORE_ABI_VERSION` contract. The struct and the bytes it points to
/// are owned by the library and valid only during the callback — copy what
/// you need.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TermEvent {
    /// `TERM_EVENT_*` kind code
    pub kind: u16,
    /// Reserved, always 0
    pub _pad: u16,
    /// Length of `payload` in bytes
    pub payload_len: u32,
    /// UTF-8 JSON object, `payload_len` bytes, not NUL-terminated
    pub payload: *const u8,
}

/// A C-compatible vtable for terminal event observation.
///
/// The five text slots receive the `user_data` pointer and a Debug-formatted
/// (`{:?}`) event description as a NUL-terminated C string. That text is
/// DIAGNOSTIC, not a stable format: it changes whenever the Rust event enum
/// changes — parse it only for logging. An interior NUL in the text is
/// replaced with U+FFFD, never dropped. The callee must NOT free the event
/// string — it is owned by the caller and valid only for the duration of the
/// callback.
///
/// `on_event_v2` is the structured channel (ARC-114): one [`TermEvent`] per
/// event, carrying a `TERM_EVENT_*` kind and a length-delimited JSON payload.
/// Any slot may be NULL; a NULL slot costs nothing (its text or JSON is never
/// built).
///
/// Callbacks fire inline while the terminal is processing input or
/// resizing (a resize can scroll zones out). A callback must NOT re-enter
/// the FFI on the same `Terminal` handle (any `ptec_terminal_*` function):
/// the terminal is mutably borrowed for the duration of the dispatch, so
/// re-entry aliases `&`/`&mut` — undefined behavior. Queue what you need
/// and call back after `ptec_terminal_feed` / `ptec_terminal_resize`
/// returns.
#[repr(C)]
pub struct TerminalObserverVtable {
    /// Called for zone lifecycle events (diagnostic text)
    pub on_zone_event: term_event_cb,
    /// Called for command/shell integration events (diagnostic text)
    pub on_command_event: term_event_cb,
    /// Called for environment change events (diagnostic text)
    pub on_environment_event: term_event_cb,
    /// Called for screen content events (diagnostic text)
    pub on_screen_event: term_event_cb,
    /// Called for ALL events (catch-all, diagnostic text)
    pub on_event: term_event_cb,
    /// Called for ALL events with the structured [`TermEvent`] (ARC-114)
    pub on_event_v2: term_event_v2_cb,
    /// Opaque pointer passed to every callback
    pub user_data: *mut std::ffi::c_void,
}

/// `TERM_EVENT_NOTIFICATION`: a [`HostNotice`], not a [`TerminalEventKind`].
const EVENT_NOTIFICATION: u16 = 29;
/// `TERM_EVENT_CLIPBOARD_WRITE`: a [`HostNotice`], not a [`TerminalEventKind`].
const EVENT_CLIPBOARD_WRITE: u16 = 30;

/// The kind, diagnostic text and `on_event_v2` payload of a notice.
fn notice_parts(notice: &HostNotice<'_>) -> (u16, String, serde_json::Value) {
    match notice {
        HostNotice::Notification(n) => {
            let urgency = match n.urgency {
                Urgency::Low => "low",
                Urgency::Normal => "normal",
                Urgency::Critical => "critical",
            };
            (
                EVENT_NOTIFICATION,
                format!("{n:?}"),
                serde_json::json!({
                    "type": "notification",
                    "title": n.title,
                    "message": n.message,
                    "id": n.id,
                    "urgency": urgency,
                }),
            )
        }
        HostNotice::ClipboardWrite(text) => (
            EVENT_CLIPBOARD_WRITE,
            format!("ClipboardWrite({text:?})"),
            serde_json::json!({ "type": "clipboard_write", "text": text }),
        ),
    }
}

/// Declares the `TERM_EVENT_*` code of every [`TerminalEventKind`] once: the
/// exhaustive match forces a code for a new kind, and the same invocation
/// feeds the header-define test, so the C constant cannot be forgotten.
/// Codes are stable ABI — never renumber; append new kinds.
macro_rules! term_event_kinds {
    ($($variant:ident = $code:literal => $cname:literal),* $(,)?) => {
        /// The `TERM_EVENT_*` code for an event kind (ARC-114).
        fn event_kind_code(kind: &TerminalEventKind) -> u16 {
            match kind {
                $(TerminalEventKind::$variant => $code,)*
            }
        }

        /// Every (`TERM_EVENT_*` name, code) pair, for the header pin test.
        #[cfg(test)]
        const TERM_EVENT_CODES: &[(&str, u16)] = &[
            $(($cname, $code),)*
            ("TERM_EVENT_NOTIFICATION", EVENT_NOTIFICATION),
            ("TERM_EVENT_CLIPBOARD_WRITE", EVENT_CLIPBOARD_WRITE),
        ];
    };
}

term_event_kinds! {
    BellRang = 1 => "TERM_EVENT_BELL",
    TitleChanged = 2 => "TERM_EVENT_TITLE_CHANGED",
    SizeChanged = 3 => "TERM_EVENT_SIZE_CHANGED",
    ModeChanged = 4 => "TERM_EVENT_MODE_CHANGED",
    GraphicsAdded = 5 => "TERM_EVENT_GRAPHICS_ADDED",
    HyperlinkAdded = 6 => "TERM_EVENT_HYPERLINK_ADDED",
    // Reserved: the core never emits this event.
    DirtyRegion = 7 => "TERM_EVENT_DIRTY_REGION",
    CwdChanged = 8 => "TERM_EVENT_CWD_CHANGED",
    TriggerMatched = 9 => "TERM_EVENT_TRIGGER_MATCHED",
    UserVarChanged = 10 => "TERM_EVENT_USER_VAR_CHANGED",
    ProgressBarChanged = 11 => "TERM_EVENT_PROGRESS_BAR_CHANGED",
    BadgeChanged = 12 => "TERM_EVENT_BADGE_CHANGED",
    ShellIntegrationEvent = 13 => "TERM_EVENT_SHELL_INTEGRATION",
    ZoneOpened = 14 => "TERM_EVENT_ZONE_OPENED",
    ZoneClosed = 15 => "TERM_EVENT_ZONE_CLOSED",
    ZoneScrolledOut = 16 => "TERM_EVENT_ZONE_SCROLLED_OUT",
    EnvironmentChanged = 17 => "TERM_EVENT_ENVIRONMENT_CHANGED",
    RemoteHostTransition = 18 => "TERM_EVENT_REMOTE_HOST_TRANSITION",
    SubShellDetected = 19 => "TERM_EVENT_SUB_SHELL_DETECTED",
    FileTransferStarted = 20 => "TERM_EVENT_FILE_TRANSFER_STARTED",
    FileTransferProgress = 21 => "TERM_EVENT_FILE_TRANSFER_PROGRESS",
    FileTransferCompleted = 22 => "TERM_EVENT_FILE_TRANSFER_COMPLETED",
    FileTransferFailed = 23 => "TERM_EVENT_FILE_TRANSFER_FAILED",
    UploadRequested = 24 => "TERM_EVENT_UPLOAD_REQUESTED",
    ScreenCleared = 25 => "TERM_EVENT_SCREEN_CLEARED",
    InlineImageDropped = 26 => "TERM_EVENT_INLINE_IMAGE_DROPPED",
    PointerShapeChanged = 27 => "TERM_EVENT_POINTER_SHAPE_CHANGED",
    OutputBudgetExceeded = 28 => "TERM_EVENT_OUTPUT_BUDGET_EXCEEDED",
}

/// The `on_event_v2` JSON payload for an event: an object of the event's
/// named fields (`event_fields`, shared with the Python dicts), `null` for an
/// unset optional.
fn event_payload_json(event: &TerminalEvent) -> Vec<u8> {
    use crate::terminal::event_fields::{event_fields, EventField};
    use serde_json::Value;
    let mut map = serde_json::Map::new();
    for (key, field) in event_fields(event) {
        let value = match field {
            EventField::Str(s) => Value::String(s),
            EventField::Int(i) => Value::from(i),
            EventField::Bool(b) => Value::Bool(b),
            EventField::None => Value::Null,
        };
        map.insert(key, value);
    }
    serde_json::to_vec(&Value::Object(map)).expect("a JSON object of scalars always serializes")
}

// SAFETY: The user_data pointer is opaque and the FFI contract requires the
// caller to ensure thread safety of the data it points to.
unsafe impl Send for TerminalObserverVtable {}
// SAFETY: same contract as `Send`: the vtable is never mutated after
// registration, and the caller owns any synchronization `user_data` needs.
unsafe impl Sync for TerminalObserverVtable {}

// ---------------------------------------------------------------------------
// FfiObserver — bridges TerminalObserverVtable to the Rust trait
// ---------------------------------------------------------------------------

/// An observer implementation that delegates to C function pointers.
pub struct FfiObserver {
    vtable: TerminalObserverVtable,
}

impl FfiObserver {
    /// Create a new `FfiObserver` from a vtable.
    pub fn new(vtable: TerminalObserverVtable) -> Self {
        Self { vtable }
    }

    /// Call an FFI text callback with diagnostic text. An interior NUL is
    /// replaced (U+FFFD) rather than dropping the event.
    fn call_text(&self, cb: term_event_cb, text: &str) {
        if let Some(f) = cb {
            let (ptr, _len) = to_c_string(text);
            // SAFETY: `ptr` came from `CString::into_raw` just above and is
            // reclaimed exactly once, after the call.
            let cstr = unsafe { CString::from_raw(ptr) };
            // SAFETY: `f` and `user_data` come from the caller's vtable,
            // which `ptec_terminal_add_observer`'s contract keeps valid while
            // registered; `cstr` outlives the call.
            unsafe {
                f(self.vtable.user_data, cstr.as_ptr());
            }
        }
    }

    /// Format a terminal event as a Debug-formatted (`{:?}`) string and call
    /// an FFI text callback with it.
    fn call_callback(&self, cb: term_event_cb, event: &TerminalEvent) {
        if cb.is_some() {
            self.call_text(cb, &format!("{:?}", event));
        }
    }

    /// Deliver one structured [`TermEvent`] to `on_event_v2`.
    fn send_v2(
        &self,
        f: unsafe extern "C" fn(*mut std::ffi::c_void, *const TermEvent),
        kind: u16,
        payload: &[u8],
    ) {
        let ev = TermEvent {
            kind,
            _pad: 0,
            payload_len: u32::try_from(payload.len()).unwrap_or(u32::MAX),
            payload: payload.as_ptr(),
        };
        // SAFETY: `f` and `user_data` come from the caller's vtable, which
        // `ptec_terminal_add_observer`'s contract keeps valid while
        // registered; `ev` and `payload` outlive the call.
        unsafe {
            f(self.vtable.user_data, &ev);
        }
    }

    /// Deliver the structured [`TermEvent`] to `on_event_v2`, if set.
    fn call_v2(&self, event: &TerminalEvent) {
        if let Some(f) = self.vtable.on_event_v2 {
            self.send_v2(
                f,
                event_kind_code(&event.kind()),
                &event_payload_json(event),
            );
        }
    }
}

impl TerminalObserver for FfiObserver {
    fn on_zone_event(&self, event: &TerminalEvent) {
        self.call_callback(self.vtable.on_zone_event, event);
    }

    fn on_command_event(&self, event: &TerminalEvent) {
        self.call_callback(self.vtable.on_command_event, event);
    }

    fn on_environment_event(&self, event: &TerminalEvent) {
        self.call_callback(self.vtable.on_environment_event, event);
    }

    fn on_screen_event(&self, event: &TerminalEvent) {
        self.call_callback(self.vtable.on_screen_event, event);
    }

    fn on_event(&self, event: &TerminalEvent) {
        self.call_callback(self.vtable.on_event, event);
        self.call_v2(event);
    }

    fn on_host_notice(&self, notice: &HostNotice<'_>) {
        let (screen, all) = (self.vtable.on_screen_event, self.vtable.on_event);
        if screen.is_none() && all.is_none() && self.vtable.on_event_v2.is_none() {
            return;
        }
        let (kind, text, payload) = notice_parts(notice);
        self.call_text(screen, &text);
        self.call_text(all, &text);
        if let Some(f) = self.vtable.on_event_v2 {
            let payload = serde_json::to_vec(&payload).expect("a JSON object always serializes");
            self.send_v2(f, kind, &payload);
        }
    }

    fn subscriptions(&self) -> Option<&HashSet<TerminalEventKind>> {
        // FFI observers receive all events — no filtering
        None
    }
}

// ---------------------------------------------------------------------------
// Embedding surface — lifecycle, feed, damage, pinned readback, key encoding
// ---------------------------------------------------------------------------

/// An inclusive [start, end] range of dirty screen rows, in coalesced form.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermRowRange {
    /// First dirty row (0-indexed, inclusive)
    pub start: u32,
    /// Last dirty row (0-indexed, inclusive)
    pub end: u32,
}

/// `TermScrollDelta.flags` bit 0 (ENH-038): the scroll movement since the
/// generation cannot be expressed — a screen switch, resize or reflow, RIS,
/// snapshot restore, scrollback clear, scroll-log overflow, or mixed scroll
/// regions happened. The renderer must treat every row as dirty and skip
/// the blit (today's full-redraw behavior).
pub const TERM_SCROLL_FULL_REDRAW: u32 = 1;

/// Scroll-aware damage report (ENH-038, ABI v5 additive): how the visible
/// content moved since a generation. When `flags` has no
/// `TERM_SCROLL_FULL_REDRAW` bit, a renderer can blit its previous frame's
/// `[top, bottom]` region by `delta` rows and then redraw only the rows
/// `ptec_terminal_content_dirty_ranges_since` reports — rows vacated by the
/// blit always carry a fresh content generation and are in that set.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermScrollDelta {
    /// Net rows the region content moved; positive means content moved up.
    pub delta: i32,
    /// First row of the scrolled region (0-indexed, inclusive)
    pub top: u32,
    /// Last row of the scrolled region (0-indexed, inclusive)
    pub bottom: u32,
    /// Bit flags; bit 0 is `TERM_SCROLL_FULL_REDRAW`.
    pub flags: u32,
}

/// Cursor position and style, C-compatible.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermCursorState {
    /// Cursor column (0-indexed).
    pub col: u32,
    /// Cursor row (0-indexed).
    pub row: u32,
    /// Whether the cursor is visible (DECTCEM)
    pub visible: bool,
    /// Cursor style code: 0 blinking block, 1 steady block, 2 blinking
    /// underline, 3 steady underline, 4 blinking bar, 5 steady bar
    pub style: u8,
}

/// Terminal mode state a renderer needs per frame, C-compatible.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TermModeState {
    /// Alternate screen buffer active
    pub alt_screen: bool,
    /// Bracketed paste mode. Encode pasted text with
    /// `ptec_terminal_encode_paste`: text wrapped in ESC[200~ and ESC[201~ by
    /// hand can end the frame itself and have the rest read as typed input. A
    /// host that frames the text itself must first remove both the ESC[201~
    /// and the U+009B 201~ form until none is left.
    pub bracketed_paste: bool,
    /// Application cursor keys (arrows encode as SS3, not CSI)
    pub application_cursor: bool,
    /// Origin mode (DECOM) — cursor addresses are scroll-region-relative
    pub origin_mode: bool,
    /// Insert mode (IRM) — typed characters shift the row right
    pub insert_mode: bool,
    /// Autowrap (DECAWM)
    pub auto_wrap: bool,
    /// Mouse tracking mode (0=Off, 1=X10, 2=Normal, 3=ButtonEvent, 4=AnyEvent)
    pub mouse_mode: u8,
    /// Kitty keyboard protocol progressive-enhancement flags
    pub kitty_flags: u16,
    /// Grid width in columns.
    pub cols: u32,
    /// Grid height in rows.
    pub rows: u32,
    /// Drop-target reporting (DECSET 2032): while set, the host reports each
    /// file dropped onto this program's pane as `CSI ? 2032 ; col ; row n`
    /// (1-based, pane grid) ahead of its normal drop handling.
    pub drop_target: bool,
}

impl SharedCell {
    /// Build a `SharedCell` from one grid cell, with colors resolved through
    /// `term`'s palette and defaults ([`Terminal::resolve_cell_colors`]).
    fn from_cell(term: &Terminal, cell: &crate::cell::Cell) -> Self {
        let mut text = [0u8; 4];
        let text_len = cell.c().encode_utf8(&mut text).len() as u8;
        let colors = term.resolve_cell_colors(cell);
        let (fg_r, fg_g, fg_b) = colors.fg;
        let (bg_r, bg_g, bg_b) = colors.bg;
        let mut attrs = cell.flags().to_bitflags();
        if colors.default_fg {
            attrs |= attr_bits::DEFAULT_FG;
        }
        if colors.default_bg {
            attrs |= attr_bits::DEFAULT_BG;
        }
        if cell.has_combining_chars() {
            attrs |= attr_bits::HAS_COMBINING;
        }
        if cell_border_segment_mask(term, cell) != 0 {
            attrs |= attr_bits::HAS_BORDERS;
        }
        SharedCell {
            text,
            text_len,
            fg_r,
            fg_g,
            fg_b,
            bg_r,
            bg_g,
            bg_b,
            attrs,
            // The accessor widens the stored `u8`; the narrowing is lossless.
            width: cell.width() as u8,
        }
    }

    /// The cell that pads a line shorter than the grid: an unstyled space,
    /// resolved like any real blank cell (default colors and bits).
    fn padding(term: &Terminal) -> Self {
        Self::from_cell(term, &crate::cell::Cell::default())
    }

    /// A placeholder value for initializing caller-side buffers before a
    /// read. It is not what the readback writes for a blank cell: that is
    /// resolved through the terminal's default colors and carries the
    /// `TERM_ATTR_DEFAULT_*` bits.
    pub fn blank() -> Self {
        SharedCell {
            text: [b' ', 0, 0, 0],
            text_len: 1,
            fg_r: 255,
            fg_g: 255,
            fg_b: 255,
            bg_r: 0,
            bg_g: 0,
            bg_b: 0,
            attrs: 0,
            width: 1,
        }
    }
}

/// The `TERM_MOUSE_MODE_*` code for a mouse mode (0 Off, 1 X10, 2 Normal,
/// 3 ButtonEvent, 4 AnyEvent). The discriminants are the codes;
/// `layout_header_defines_match_rust` pins them to the header.
fn mouse_mode_code(mode: MouseMode) -> u8 {
    mode as u8
}

/// The cell border segment mask of `cell`: a bit per segment of the cell
/// whose stroke draws anything, in the protocol's segment order (top edge
/// halves, right, bottom, left, then the four centreline arms). 0 for a
/// cell whose border id is 0 or whose set has no stroke.
fn cell_border_segment_mask(term: &Terminal, cell: &crate::cell::Cell) -> u16 {
    let id = cell.border_id();
    if id == 0 {
        return 0;
    }
    let mut mask = 0u16;
    for (bit, stroke) in term.border_store().get(id).strokes.iter().enumerate() {
        if !stroke.is_absent() {
            mask |= 1 << bit;
        }
    }
    mask
}

/// Copy one grid line into a caller buffer — the shared body of
/// `ptec_terminal_read_row` and `ptec_terminal_read_scrollback_row`. With `out` NULL
/// returns the cells available from `col_start` (the sizing answer);
/// otherwise copies `cells[col_start..cols]` into `out` (up to `cap`),
/// padding a line shorter than `cols` with resolved blank cells, and returns
/// the number written.
///
/// # Safety
/// `out` must be NULL or valid for writes of `cap` `SharedCell` values.
unsafe fn copy_row(
    term: &Terminal,
    cells: &[crate::cell::Cell],
    cols: u32,
    col_start: u32,
    out: *mut SharedCell,
    cap: u32,
) -> u32 {
    if out.is_null() {
        return cols.saturating_sub(col_start);
    }
    let mut written = 0u32;
    let mut col = col_start;
    while col < cols && written < cap {
        let cell = cells
            .get(col as usize)
            .map(|c| SharedCell::from_cell(term, c))
            .unwrap_or_else(|| SharedCell::padding(term));
        // SAFETY: `written < cap`, and the caller guarantees `out` is valid
        // for `cap` writes.
        unsafe { out.add(written as usize).write(cell) };
        col += 1;
        written += 1;
    }
    written
}

/// Write the ranges `each` visits into `out` (up to `cap`) and return the
/// total visited — the shared body of the two dirty-range calls. `out` may
/// be NULL for a sizing call. Allocation-free: the render loop calls it
/// twice per frame (ENH-026, pinned by tests/ffi_dirty_ranges_alloc.rs).
///
/// # Safety
/// `out` must be NULL or valid for writes of `cap` `TermRowRange` values.
unsafe fn write_ranges(
    out: *mut TermRowRange,
    cap: u32,
    each: impl FnOnce(&mut dyn FnMut(u32, u32)),
) -> u32 {
    let mut total: u32 = 0;
    each(&mut |start, end| {
        if total < cap && !out.is_null() {
            // SAFETY: `total < cap` and `out` is non-null, and the caller
            // guarantees `out` is valid for `cap` writes.
            unsafe { out.add(total as usize).write(TermRowRange { start, end }) };
        }
        total += 1;
    });
    total
}

/// The shared body of the three `*_dirty_ranges*` exports (QA-241): a
/// NULL `term` reports 0; otherwise `each` visits the terminal's ranges
/// into [`write_ranges`].
///
/// # Safety
/// `term` must be NULL or point to a live `Terminal` not mutably borrowed
/// elsewhere; `out` must be NULL or valid for writes of `cap`
/// `TermRowRange` values.
unsafe fn dirty_ranges_export(
    term: *const Terminal,
    out: *mut TermRowRange,
    cap: u32,
    each: impl FnOnce(&Terminal, &mut dyn FnMut(u32, u32)),
) -> u32 {
    if term.is_null() {
        return 0;
    }
    // SAFETY: `term` is non-null (checked above) and, per this fn's
    // contract, points to a live `Terminal` not mutably borrowed elsewhere.
    let term_ref = unsafe { &*term };
    // SAFETY: the caller guarantees `out` is NULL or valid for `cap` writes,
    // which is `write_ranges`' contract.
    unsafe { write_ranges(out, cap, |f| each(term_ref, f)) }
}

/// Panic containment for the C ABI (QA-001): run `body` and, on a panic,
/// map it to `R::default()` — the same sentinel the export's null guards
/// return (0, false, NULL, no-op) — instead of letting the unwind cross
/// `extern "C"`, which aborts the C host process. The panic message is
/// written to stderr as a best-effort diagnostic; the host decides what a
/// sentinel return means for its render loop.
///
/// Export bodies wrap only the post-null-guard work: the guards themselves
/// are plain pointer checks that cannot panic. State a panic interrupts may
/// be partially applied (e.g. half a VT sequence processed); containment
/// guarantees process survival and memory safety, not transactionality.
fn ffi_guard<R: Default>(body: impl FnOnce() -> R) -> R {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let message = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            // Best-effort only: `eprintln!` would itself panic on a closed
            // stderr, and that panic would unwind out of `extern "C"`.
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "ptec_terminal FFI: panic contained: {message}"
            );
            R::default()
        }
    }
}

/// ABI version of the C surface (ARC-063). Must equal
/// `TERM_CORE_ABI_VERSION` in include/terminal_core_layout.h (included from
/// the cbindgen-generated include/terminal_core.h); bump both on any layout
/// or contract change. Version 4 (breaking, D4): the `ptec_` symbol prefix
/// (ARC-112), palette-resolved `SharedCell` colors with the `TERM_ATTR_*`
/// bits and `ptec_terminal_read_cell_grapheme` (ARC-101), the `on_event_v2`
/// vtable slot and `TermEvent` (ARC-114), and
/// `ptec_terminal_scrollback_total_scrolled`, which shipped while the
/// constant still read 3. Version 5 (additive, ENH-038):
/// scroll-aware damage — `TermScrollDelta`,
/// `ptec_terminal_scroll_delta_since`, `ptec_terminal_content_dirty_ranges_since`,
/// and `TERM_SCROLL_FULL_REDRAW`. Version 6 (additive): the v0.82.0
/// feature opt-ins — `ptec_terminal_set_xterm_resize`,
/// `ptec_terminal_set_codepoint_widths`, `ptec_terminal_set_max_scrollback`,
/// and `ptec_terminal_remove_graphic_everywhere`. Version 7 (additive):
/// cell borders — the `TERM_ATTR_HAS_BORDERS` readback bit and
/// `ptec_terminal_read_row_border_masks`. Version 8 (breaking):
/// `TermModeState.drop_target` grew the struct from 20 to 24 bytes (shipped
/// while the constant still read 7); adds `ptec_terminal_set_cell_borders`
/// and `ptec_terminal_set_accept_osc7`. Version 9 (breaking):
/// `ptec_terminal_create`/`ptec_terminal_resize` refuse sizes above the
/// documented maximum; adds `ptec_terminal_drain_responses` and the
/// notification and clipboard-write observer events. Version 10 (additive):
/// `ptec_terminal_encode_paste`, `ptec_terminal_mouse_encoding`,
/// `ptec_terminal_focus_tracking`, `ptec_terminal_set_pixel_size`,
/// `ptec_terminal_set_default_colors`,
/// `ptec_terminal_set_disable_insecure_sequences`,
/// `ptec_terminal_set_allow_file_media`,
/// `ptec_terminal_set_palette_color`, and the hyperlink and underline reads
/// `ptec_terminal_read_cell_hyperlink`, `ptec_terminal_read_cell_underline`,
/// their scrollback counterparts and the `TERM_UNDERLINE_*` constants, and
/// `ptec_terminal_take_transfer` and
/// `ptec_terminal_set_graphics_enabled`.
pub const TERM_CORE_ABI_VERSION: u32 = 10;

/// The ABI version this library implements. A binary detects a mismatch
/// by comparing this call's return against its compiled-in header macro.
/// Safe to call at any time — it touches no terminal state.
#[no_mangle]
pub extern "C" fn ptec_terminal_abi_version() -> u32 {
    ffi_guard(|| TERM_CORE_ABI_VERSION)
}

/// Create a terminal for C embedding.
///
/// Returns NULL when `cols` or `rows` is 0 or above 65535, or when
/// `cols * rows` is above 4000000. Allocation failure aborts the process —
/// this surface has no error channel, so OOM is fatal by design.
///
/// # Safety
/// Caller owns the returned `Terminal` and must release it with
/// `ptec_terminal_free`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_create(
    cols: u32,
    rows: u32,
    scrollback: u32,
) -> *mut Terminal {
    if !grid_size_supported(cols as usize, rows as usize) {
        return std::ptr::null_mut();
    }
    ffi_guard(|| {
        Box::into_raw(Box::new(Terminal::with_scrollback(
            cols as usize,
            rows as usize,
            scrollback as usize,
        )))
    })
}

/// Free a `Terminal` created by `ptec_terminal_create`.
///
/// # Safety
/// `term` must have been returned by `ptec_terminal_create` and must not be
/// used after this call.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_free(term: *mut Terminal) {
    if !term.is_null() {
        ffi_guard(|| {
            // SAFETY: non-null, and per this fn's contract it came from
            // `ptec_terminal_create`'s `Box::into_raw` and is not used afterwards.
            drop(unsafe { Box::from_raw(term) });
        });
    }
}

/// Observers have already received these events, and the C API has no call
/// that reads the queue, so keeping them would only hold memory.
fn discard_dispatched_events(term: &mut Terminal) {
    drop(term.poll_events());
}

/// Feed raw PTY/application output bytes into the terminal (VT parsing).
///
/// Output after `CSI ? 2026 h` (synchronized update) is held until
/// `CSI ? 2026 l`, 2 MiB, or a feed made more than 1 s after the hold began.
/// A terminal has no timer, so an idle host calls this with `len` 0 about
/// once a second and redraws if rows are dirty. `bytes` must not be NULL for
/// that: a NULL feed returns at once and releases nothing. When the child
/// exits, feed the 8 bytes `ESC [ ? 2026 l`, which releases the update
/// without the wait.
///
/// # Safety
/// `bytes` must be valid for reads of `len` bytes. `term` must be a valid
/// pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_feed(term: *mut Terminal, bytes: *const u8, len: u32) {
    if term.is_null() || bytes.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        // SAFETY: `bytes` is non-null (checked above) and the caller guarantees
        // it is valid for reads of `len` bytes.
        let data = unsafe { std::slice::from_raw_parts(bytes, len as usize) };
        let writes = term_ref.osc_clipboard_writes();
        term_ref.process(data);
        discard_dispatched_events(term_ref);
        term_ref.dispatch_host_notices(writes);
    });
}

/// Whether screen row `row` continues on the next one: `true` for a soft wrap,
/// `false` for a row that ended with a newline or was never full. `false` for a
/// row outside the screen and for NULL `term`.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_row_wrapped(term: *const Terminal, row: u32) -> bool {
    if term.is_null() {
        return false;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        term_ref.active_grid().is_line_wrapped(row as usize)
    })
}

/// Whether history line `line` continues on the next one, 0 the oldest as in
/// `ptec_terminal_read_scrollback_row`. The newest history line continues on
/// screen row 0. `false` for a line outside the history and for NULL `term`.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_scrollback_row_wrapped(
    term: *const Terminal,
    line: u32,
) -> bool {
    if term.is_null() {
        return false;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        term_ref.active_grid().is_scrollback_wrapped(line as usize)
    })
}

/// Answer an upload request (`TERM_EVENT_UPLOAD_REQUESTED`) with the file the
/// user agreed to send: queues `ok\n`, the base64 of `len` bytes of `data` and
/// a blank line for `ptec_terminal_drain_responses`. `len` 0 sends an empty
/// file. Returns `false` and queues nothing for a NULL `term`, or a NULL
/// `data` with `len` above 0. Call it after `ptec_terminal_feed` returns, not
/// inside the callback.
///
/// # Safety
/// `data` must be valid for reads of `len` bytes, or NULL with `len` 0.
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_send_upload(
    term: *mut Terminal,
    data: *const u8,
    len: u32,
) -> bool {
    if term.is_null() || (data.is_null() && len > 0) {
        return false;
    }
    ffi_guard(|| {
        let bytes = if len == 0 {
            &[][..]
        } else {
            // SAFETY: `data` is non-null (checked above) and the caller
            // guarantees it is valid for `len` byte reads.
            unsafe { std::slice::from_raw_parts(data, len as usize) }
        };
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.send_upload_data(bytes);
        true
    })
}

/// Refuse an upload request: queues Ctrl-C (0x03) for
/// `ptec_terminal_drain_responses`. NULL `term` is a no-op. Call it after
/// `ptec_terminal_feed` returns, not inside the callback.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_cancel_upload(term: *mut Terminal) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.cancel_upload();
    });
}

/// Take the replies the terminal owes the program (device attributes, cursor
/// position, colour queries, …). A host writes them to the PTY after each
/// `ptec_terminal_feed` or `ptec_terminal_resize`.
///
/// Returns the total pending length. The replies are copied into `out` and
/// removed only when all of them fit in `cap`; otherwise nothing is written
/// or lost, so call again with a buffer of the returned size. `out` may be
/// NULL with `cap` 0 as a sizing call. No NUL terminator is written. At most
/// 65536 bytes of replies to program output are retained between drains; an
/// upload the host queued with `ptec_terminal_send_upload` stays whole.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0.
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_drain_responses(
    term: *mut Terminal,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        let pending = term_ref.pending_responses();
        let total = u32::try_from(pending.len()).unwrap_or(u32::MAX);
        if total == 0 || total > cap || out.is_null() {
            return total;
        }
        // SAFETY: `pending.len() == total <= cap`, `out` is non-null and the
        // caller guarantees it is valid for `cap` byte writes; `pending` is a
        // separate allocation.
        unsafe { std::ptr::copy_nonoverlapping(pending.as_ptr(), out, pending.len()) };
        drop(term_ref.drain_responses());
        total
    })
}

/// Resize the terminal grid. A size `ptec_terminal_create` would refuse (a
/// zero side, a side above 65535, or more than 4000000 cells) is a no-op.
///
/// Observers receive any `ZoneScrolledOut` events the resize causes
/// before this returns (same no-re-entry rule as `ptec_terminal_feed`).
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_resize(term: *mut Terminal, cols: u32, rows: u32) {
    if term.is_null() || !grid_size_supported(cols as usize, rows as usize) {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        let writes = term_ref.osc_clipboard_writes();
        term_ref.resize(cols as usize, rows as usize);
        discard_dispatched_events(term_ref);
        term_ref.dispatch_host_notices(writes);
    });
}

/// Enable the opt-in xterm.js-style reflow resize (`Terminal::set_xterm_resize`):
/// later `ptec_terminal_resize` calls reflow the primary screen and its
/// scrollback as one buffer — the cursor follows its line, lines come back
/// from the scrollback on a taller screen — instead of the default
/// truncate/pad. Off by default; survives RIS. Embedders that pin the
/// mode at creation call this right after `ptec_terminal_create`.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_xterm_resize(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_xterm_resize(on);
    });
}

/// Apply `DCS 1 + b cell-border` commands from the byte stream
/// (`Terminal::set_cell_borders`). Off by default: the commands are
/// discarded and `ptec_terminal_read_row_border_masks` reports 0. The
/// capability query is not answered.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_cell_borders(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_cell_borders(on);
    });
}

/// Track the working directory programs report with OSC 7 and OSC 1337
/// `CurrentDir` (`Terminal::set_accept_osc7`), which fills
/// `SharedState.cwd`. The value comes from untrusted program output.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_accept_osc7(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_accept_osc7(on);
    });
}

/// Drop potentially hostile escape sequences before their handlers run
/// (`Terminal::set_disable_insecure_sequences`): OSC 8, 9, 52, 99 and 777,
/// the color changes, Sixel graphics, and the OSC 1337 file and image
/// commands; "Escape Sequence Output Gating" in docs/SECURITY.md has the
/// list. Kitty graphics are not gated. Off by default; survives RIS.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_disable_insecure_sequences(
    term: *mut Terminal,
    on: bool,
) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_disable_insecure_sequences(on);
    });
}

/// Whether Kitty graphics commands may name a file. True, the default, allows
/// only the temp-file medium (`t=t`): a `tty-graphics-protocol` file under a
/// temp directory, which is deleted once it decodes. False refuses every file
/// medium, so no file is opened or deleted. This call cannot widen access
/// beyond the default. Survives RIS.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_allow_file_media(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    let mode = if on {
        FileMediaMode::TempOnly
    } else {
        FileMediaMode::Off
    };
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_allow_file_media(mode);
    });
}

/// Enable the opt-in per-code-point emoji width mode
/// (`Terminal::set_codepoint_widths`): ZWJ sequences and VS16 emoji take
/// one cell per code point instead of one wide cell per cluster, so a
/// host that measures emoji with per-code-point widths (e.g. wcwidth on
/// decomposed sequences) agrees with the grid. Regional-indicator pairs
/// are unaffected either way. Off by default; survives RIS.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_codepoint_widths(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_codepoint_widths(on);
    });
}

/// Tell the terminal the pixel size of its text area, which answers `CSI 14 t`
/// and `CSI 16 t` and sizes images in cells. The cell size is the area
/// divided by the grid at the time of the call, and a later
/// `ptec_terminal_resize` keeps it, so call this before the first feed and
/// again when the font changes. A zero side is a no-op. Unset, a cell is
/// 10x20 pixels.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_pixel_size(
    term: *mut Terminal,
    width_px: u32,
    height_px: u32,
) {
    if term.is_null() || width_px == 0 || height_px == 0 {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_pixel_size(width_px as usize, height_px as usize);
    });
}

/// Tell the terminal the host's default foreground and background, each
/// `0xRRGGBB`, which answer `OSC 10`/`OSC 11` queries and color default
/// cells. A color the program set with `OSC 10`/`11` stays in force, also
/// across `ESC c`; `OSC 110`/`111` return to the host's colors. Default cells
/// already written, in the screen and in the history, read back with the new
/// colors. No row is marked dirty, so after a change read the whole window
/// again, and any copy of the history the host keeps. Cells written while a
/// program's own `OSC 10`/`11` color was in force keep that color.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_default_colors(term: *mut Terminal, fg: u32, bg: u32) {
    if term.is_null() {
        return;
    }
    let rgb = |v: u32| Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8);
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_host_default_colors(Some(rgb(fg)), Some(rgb(bg)));
    });
}

/// The cursor colour as `0xRRGGBB`: the one a program set with `OSC 12`, else
/// the host's. 0 for NULL `term`. A change raises no event and marks no row
/// dirty, so read it with the cursor for each frame.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_cursor_color(term: *const Terminal) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let (r, g, b) = term_ref.resolve_color(&term_ref.cursor_color());
        u32::from_be_bytes([0, r, g, b])
    })
}

/// Set the host's cursor colour as `0xRRGGBB`, which answers `OSC 12` queries.
/// A colour a program set with `OSC 12` stays in force, also across `ESC c`,
/// until `OSC 112` returns to the host's. NULL `term` is a no-op.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`, or NULL.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_cursor_color(term: *mut Terminal, rgb: u32) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        let [_, r, g, b] = rgb.to_be_bytes();
        term_ref.set_host_cursor_color(Color::Rgb(r, g, b));
    });
}

/// Take the bytes of a completed file transfer, `id` as in the
/// `file_transfer_completed` event, and return their count. When `out` is not
/// NULL and `cap` holds them all, they are copied and the transfer is
/// removed. Otherwise nothing is copied and the transfer is kept, so a sizing
/// call loses no data. Returns 0 for an unknown, unfinished, failed or
/// cancelled id. The bytes come from the program. Call it after
/// `ptec_terminal_feed` returns, not inside the callback.
///
/// The newest 32 finished transfers are always kept. Older ones are kept
/// while there are at most 2048 and their data, names and parameters total at
/// most 16 MiB; past that the oldest are discarded without an event, and
/// their ids give 0. Take each file after the feed that completed it.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0.
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_take_transfer(
    term: *mut Terminal,
    id: u64,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        let Some(transfer) = term_ref
            .completed_transfer(id)
            .filter(|t| t.status == TransferStatus::Completed)
        else {
            return 0;
        };
        let len = transfer.data.len();
        let total = u32::try_from(len).unwrap_or(u32::MAX);
        if out.is_null() || len > cap as usize {
            return total;
        }
        if len > 0 {
            // SAFETY: `len <= cap`, `out` is non-null and the caller
            // guarantees it is valid for `cap` byte writes; the payload is a
            // separate allocation.
            unsafe { std::ptr::copy_nonoverlapping(transfer.data.as_ptr(), out, len) };
        }
        drop(term_ref.take_completed_transfer(id));
        total
    })
}

/// Say whether this host draws images (`Terminal::set_graphics_enabled`). On
/// by default. The C API cannot read images, so a host that does not draw
/// them turns this off before the first feed. While off, the device
/// attributes reply does not offer Sixel, Kitty graphics commands get no
/// reply and open no file, Sixel data is discarded and an OSC 1337 inline
/// image is dropped. File downloads still work. Survives RIS.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_graphics_enabled(term: *mut Terminal, on: bool) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_graphics_enabled(on);
    });
}

/// Set one of the host's 16 ANSI colors, `rgb` as `0xRRGGBB`. It is the
/// color `OSC 104`, `OSC 4` resets and `ESC c` return to, and it replaces
/// the live entry too, a program's `OSC 4` color included. Call it before the
/// first feed; after a later change no row is marked dirty, so redraw the
/// whole window. An `index` above 15 is a no-op.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_palette_color(
    term: *mut Terminal,
    index: u32,
    rgb: u32,
) {
    if term.is_null() {
        return;
    }
    let color = Color::Rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        // The one error is an index above 15, the documented no-op.
        let _ = term_ref.set_ansi_palette_color(index as usize, color);
    });
}

/// Coalesce ascending row numbers into inclusive ranges.
///
/// Reference algorithm for the `for_each_dirty_range` equivalence tests —
/// the FFI entry points coalesce in place since ENH-026.
#[cfg(test)]
fn coalesce_row_ranges(rows: impl Iterator<Item = usize>) -> Vec<TermRowRange> {
    let mut ranges: Vec<TermRowRange> = Vec::new();
    for row in rows {
        let row = row as u32;
        match ranges.last_mut() {
            // Consecutive rows coalesce; anything else starts a new range.
            Some(last) if last.end + 1 == row => last.end = row,
            _ => ranges.push(TermRowRange {
                start: row,
                end: row,
            }),
        }
    }
    ranges
}

/// Coalesce the dirty-row generations into inclusive row ranges.
///
/// Writes up to `cap` ranges into `out` (caller-owned) and returns the
/// total range count — if the return exceeds `cap`, call again with a
/// larger buffer. A renderer redraws only rows inside the returned ranges.
/// Serves the built-in default consumer; `ptec_terminal_mark_clean` advances it.
///
/// # Safety
/// `out` must be valid for writes of `cap` `TermRowRange` values. It may
/// be NULL only as a sizing call, with `cap` 0 — the call then just
/// returns the total range count.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_dirty_ranges(
    term: *const Terminal,
    out: *mut TermRowRange,
    cap: u32,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: this fn's contract is `dirty_ranges_export`'s.
        unsafe { dirty_ranges_export(term, out, cap, |t, f| t.for_each_dirty_range(f)) }
    })
}

/// Current damage generation. A renderer remembers this value between
/// frames and passes it to `ptec_terminal_dirty_ranges_since` to observe only
/// what changed since — independent of `ptec_terminal_mark_clean`, which
/// advances the default consumer's generation and cannot hide damage from
/// generation consumers (ENH-025).
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_damage_generation(term: *const Terminal) -> u64 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        unsafe { &*term }.damage_generation()
    })
}

/// Coalesced dirty-row ranges since generation `gen`, from an earlier
/// `ptec_terminal_damage_generation` call. Same buffer contract as
/// `ptec_terminal_dirty_ranges`: fills up to `cap` ranges into `out` and
/// returns the total count; `out` may be NULL with `cap` 0 as a sizing
/// call. A screen switch dirties every row of the newly visible grid.
///
/// # Safety
/// `out` must be valid for writes of `cap` `TermRowRange` values, or NULL
/// with `cap` 0 for a sizing call. `term` must be a valid pointer to a
/// `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_dirty_ranges_since(
    term: *const Terminal,
    gen: u64,
    out: *mut TermRowRange,
    cap: u32,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: this fn's contract is `dirty_ranges_export`'s.
        unsafe { dirty_ranges_export(term, out, cap, |t, f| t.for_each_dirty_range_since(gen, f)) }
    })
}

/// Scroll-aware damage since generation `gen` (ENH-038): writes how the
/// visible content moved into `*out` and returns true. `flags` bit 0
/// (`TERM_SCROLL_FULL_REDRAW`) marks the fallback contract: blitting is
/// unsafe, treat every row as dirty. Returns false only when `term` or
/// `out` is null.
///
/// # Safety
/// `out` must be a valid pointer to a `TermScrollDelta`. `term` must be a
/// valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_scroll_delta_since(
    term: *const Terminal,
    gen: u64,
    out: *mut TermScrollDelta,
) -> bool {
    if term.is_null() || out.is_null() {
        return false;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let report = term_ref.scroll_damage_since(gen);
        // SAFETY: `out` is non-null (checked above) and the caller guarantees
        // it points to a writable `TermScrollDelta`.
        unsafe {
            out.write(TermScrollDelta {
                delta: report.delta,
                top: report.top,
                bottom: report.bottom,
                flags: if report.full_redraw {
                    TERM_SCROLL_FULL_REDRAW
                } else {
                    0
                },
            });
        }
        true
    })
}

/// Coalesced *content*-dirty row ranges since generation `gen` (ENH-038):
/// only the rows whose content changed — the blit-complement of
/// `ptec_terminal_scroll_delta_since`. After blitting the reported region
/// by the reported delta, redraw exactly these rows. Same buffer contract
/// as `ptec_terminal_dirty_ranges_since` (NULL/0 sizing call, total-count
/// return). A screen switch dirties the content of every row of the newly
/// visible grid for any older generation.
///
/// # Safety
/// `out` must be valid for writes of `cap` `TermRowRange` values, or NULL
/// with `cap` 0 for a sizing call. `term` must be a valid pointer to a
/// `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_content_dirty_ranges_since(
    term: *const Terminal,
    gen: u64,
    out: *mut TermRowRange,
    cap: u32,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: this fn's contract is `dirty_ranges_export`'s.
        unsafe {
            dirty_ranges_export(term, out, cap, |t, f| {
                t.for_each_content_dirty_range_since(gen, f)
            })
        }
    })
}

/// Mark the screen clean (all damage consumed).
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_mark_clean(term: *mut Terminal) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        unsafe { &mut *term }.mark_clean();
    });
}

/// Copy a run of grid cells into a caller-owned buffer (pinned readback —
/// no allocation, no full-grid copy). Returns the number of cells written;
/// with `out` NULL it returns the number of cells available from
/// `col_start` (the sizing answer) instead. Reads target the active grid,
/// so while the alternate screen is active there is no scrollback.
///
/// # Safety
/// `out` must be valid for writes of `cap` `SharedCell` values, or NULL
/// with `cap` 0 for a sizing call.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_row(
    term: *const Terminal,
    row: u32,
    col_start: u32,
    out: *mut SharedCell,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let grid = term_ref.active_grid();
        let Some(row_cells) = grid.row(row as usize) else {
            return 0;
        };
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap` writes,
        // which is `copy_row`'s contract.
        unsafe { copy_row(term_ref, row_cells, grid.cols() as u32, col_start, out, cap) }
    })
}

/// Copy a run of scrollback cells into a caller-owned buffer.
/// `line` indexes scrollback from the oldest (0) to the newest
/// (`scrollback_count - 1`). A line stored before the screen narrowed is
/// longer than the grid. Returns the number of cells written; with
/// `out` NULL it returns the number of cells available from `col_start`
/// (the sizing answer) instead.
///
/// # Safety
/// `out` must be valid for writes of `cap` `SharedCell` values, or NULL
/// with `cap` 0 for a sizing call.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_scrollback_row(
    term: *const Terminal,
    line: u32,
    col_start: u32,
    out: *mut SharedCell,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let grid = term_ref.active_grid();
        let Some(line_cells) = grid.scrollback_line(line as usize) else {
            return 0;
        };
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap` writes,
        // which is `copy_row`'s contract.
        unsafe {
            copy_row(
                term_ref,
                line_cells,
                // A line stored before the screen narrowed stays readable.
                grid.cols().max(line_cells.len()) as u32,
                col_start,
                out,
                cap,
            )
        }
    })
}

/// Copy one grid row's cell border segment masks into a caller-owned buffer.
/// Each `u16` is the mask of the segments of that cell whose stroke draws
/// anything, in the protocol's segment order: bit 0 the left half of the
/// top edge, bit 1 the right half, bits 2-3 the right edge, 4-5 the bottom,
/// 6-7 the left, 8-9 the horizontal centreline arms and 10-11 the vertical
/// arms. 0 means the cell draws no border. Stroke width, colour, layer,
/// joints and radius are not reported here.
///
/// Returns the number of masks written; with `out` NULL it returns the
/// number available from `col_start` (the sizing answer) instead. A line
/// shorter than the grid is padded with 0. Reads target the active grid and
/// return 0 for a row outside it. Allocation-free, like `ptec_terminal_read_row`.
///
/// # Safety
/// `out` must be valid for writes of `cap` `u16` values, or NULL with `cap` 0
/// for a sizing call. `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_row_border_masks(
    term: *const Terminal,
    row: u32,
    col_start: u32,
    out: *mut u16,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let grid = term_ref.active_grid();
        let Some(row_cells) = grid.row(row as usize) else {
            return 0;
        };
        let cols = grid.cols() as u32;
        if out.is_null() {
            return cols.saturating_sub(col_start);
        }
        let mut written = 0u32;
        let mut col = col_start;
        while col < cols && written < cap {
            let mask = row_cells
                .get(col as usize)
                .map(|cell| cell_border_segment_mask(term_ref, cell))
                .unwrap_or(0);
            // SAFETY: `written < cap`, and the caller guarantees `out` is
            // valid for `cap` writes.
            unsafe { out.add(written as usize).write(mask) };
            col += 1;
            written += 1;
        }
        written
    })
}

/// Copy the full grapheme cluster of one screen cell — the base character
/// plus every combining mark — as UTF-8 into a caller-owned buffer
/// (ARC-101). `SharedCell.text` holds only the base character; a cell whose
/// `attrs` has `TERM_ATTR_HAS_COMBINING` needs this call for the rest.
///
/// Writes up to `cap` bytes (no NUL terminator) and returns the cluster's
/// total byte length — if the return exceeds `cap`, call again with a larger
/// buffer; `out` NULL with `cap` 0 is the sizing call. Returns 0 for a
/// position outside the active grid. Same active-grid addressing as
/// `ptec_terminal_read_row`.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0 for a
/// sizing call. `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_cell_grapheme(
    term: *const Terminal,
    row: u32,
    col: u32,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let Some(cell) = term_ref.active_grid().get(col as usize, row as usize) else {
            return 0;
        };
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap` writes,
        // which is `copy_cluster`'s contract.
        unsafe { copy_cluster(cell.c(), cell.combining(), out, cap) }
    })
}

/// The scrollback counterpart of `ptec_terminal_read_cell_grapheme`: the full
/// grapheme cluster of one history cell, with the same buffer convention.
/// `line` indexes scrollback as `ptec_terminal_read_scrollback_row` does, from
/// the oldest (0) to the newest, and `col` reaches as far as that call reads.
/// Returns 0 for a position outside the history.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0 for a
/// sizing call. `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_scrollback_cell_grapheme(
    term: *const Terminal,
    line: u32,
    col: u32,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let grid = unsafe { &*term }.active_grid();
        let Some(line_cells) = grid.scrollback_line(line as usize) else {
            return 0;
        };
        let col = col as usize;
        let (base, combining) = match line_cells.get(col) {
            Some(cell) => (cell.c(), cell.combining()),
            // A trimmed line reads as blanks out to the screen width.
            None if col < grid.cols() => (' ', &[][..]),
            None => return 0,
        };
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap` writes,
        // which is `copy_cluster`'s contract.
        unsafe { copy_cluster(base, combining, out, cap) }
    })
}

/// Read the URL of the hyperlink (OSC 8) a cell belongs to.
///
/// Writes up to `cap` bytes (no NUL terminator) and returns the URL's total
/// byte length, with the buffer convention of
/// `ptec_terminal_read_cell_grapheme`. Returns 0 for a cell with no link and
/// for a position outside the active grid. The URL comes from the program:
/// check it before opening it.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0 for a
/// sizing call. `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_cell_hyperlink(
    term: *const Terminal,
    row: u32,
    col: u32,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let cell = term_ref.active_grid().get(col as usize, row as usize);
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap`
        // writes, which is `copy_link`'s contract.
        unsafe { copy_link(term_ref, cell, out, cap) }
    })
}

/// The scrollback counterpart of `ptec_terminal_read_cell_hyperlink`, with
/// `line` and `col` as in `ptec_terminal_read_scrollback_cell_grapheme`.
///
/// # Safety
/// `out` must be valid for writes of `cap` bytes, or NULL with `cap` 0 for a
/// sizing call. `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_scrollback_cell_hyperlink(
    term: *const Terminal,
    line: u32,
    col: u32,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let cell = scrollback_cell(term_ref, line, col);
        // SAFETY: the caller guarantees `out` is NULL or valid for `cap`
        // writes, which is `copy_link`'s contract.
        unsafe { copy_link(term_ref, cell, out, cap) }
    })
}

/// Read how a cell is underlined: a `TERM_UNDERLINE_*` code. When `color` is
/// not NULL it receives the underline color (SGR 58) as `0xRRGGBB`, resolved
/// through the palette, or `UINT32_MAX` when the program set none. A position
/// outside the active grid gives `TERM_UNDERLINE_NONE` and `UINT32_MAX`.
///
/// # Safety
/// `color` must be NULL or valid for one write. `term` must be NULL or a
/// valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_cell_underline(
    term: *const Terminal,
    row: u32,
    col: u32,
    color: *mut u32,
) -> u8 {
    // SAFETY: the caller guarantees `term` is NULL or a live `Terminal` not
    // mutably borrowed elsewhere.
    let term_ref = unsafe { term.as_ref() };
    ffi_guard(|| {
        let cell = term_ref.and_then(|t| t.active_grid().get(col as usize, row as usize));
        // SAFETY: the caller guarantees `color` is NULL or valid for a write,
        // which is `underline_of`'s contract.
        unsafe { underline_of(term_ref, cell, color) }
    })
}

/// The scrollback counterpart of `ptec_terminal_read_cell_underline`, with
/// `line` and `col` as in `ptec_terminal_read_scrollback_cell_grapheme`.
///
/// # Safety
/// `color` must be NULL or valid for one write. `term` must be NULL or a
/// valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_read_scrollback_cell_underline(
    term: *const Terminal,
    line: u32,
    col: u32,
    color: *mut u32,
) -> u8 {
    // SAFETY: the caller guarantees `term` is NULL or a live `Terminal` not
    // mutably borrowed elsewhere.
    let term_ref = unsafe { term.as_ref() };
    ffi_guard(|| {
        let cell = term_ref.and_then(|t| scrollback_cell(t, line, col));
        // SAFETY: the caller guarantees `color` is NULL or valid for a write,
        // which is `underline_of`'s contract.
        unsafe { underline_of(term_ref, cell, color) }
    })
}

/// A stored history cell. A column a trimmed line no longer holds is a blank,
/// which has no link and no underline, so it reads like no cell at all.
fn scrollback_cell(term: &Terminal, line: u32, col: u32) -> Option<&crate::cell::Cell> {
    term.active_grid()
        .scrollback_line(line as usize)?
        .get(col as usize)
}

/// Copy the URL of `cell`'s hyperlink into `out`, truncated at `cap` bytes,
/// and return the untruncated length.
///
/// # Safety
/// `out` must be NULL or valid for `cap` byte writes.
unsafe fn copy_link(
    term: &Terminal,
    cell: Option<&crate::cell::Cell>,
    out: *mut u8,
    cap: u32,
) -> u32 {
    let Some(url) = cell
        .and_then(|c| c.flags().hyperlink_id)
        .and_then(|id| term.get_hyperlink_url(id.get()))
    else {
        return 0;
    };
    let fill = url.len().min(cap as usize);
    if fill > 0 && !out.is_null() {
        // SAFETY: `fill <= cap`, `out` is non-null and valid for `cap` byte
        // writes; `url` is a separate allocation.
        unsafe { std::ptr::copy_nonoverlapping(url.as_ptr(), out, fill) };
    }
    u32::try_from(url.len()).unwrap_or(u32::MAX)
}

/// The `TERM_UNDERLINE_*` code of `cell`, writing its underline color.
///
/// # Safety
/// `color` must be NULL or valid for one write.
unsafe fn underline_of(
    term: Option<&Terminal>,
    cell: Option<&crate::cell::Cell>,
    color: *mut u32,
) -> u8 {
    if !color.is_null() {
        let rgb = term
            .zip(cell.and_then(|c| c.underline_color()))
            .map(|(t, c)| {
                let (r, g, b) = t.resolve_color(&c);
                u32::from_be_bytes([0, r, g, b])
            });
        // SAFETY: `color` is non-null and the caller guarantees it is writable.
        unsafe { color.write(rgb.unwrap_or(u32::MAX)) };
    }
    cell.map_or(0, |c| underline_code(c.flags().underline_style))
}

/// The `TERM_UNDERLINE_*` code of a style, pinned to the header by
/// `layout_header_defines_match_rust`.
fn underline_code(style: UnderlineStyle) -> u8 {
    match style {
        UnderlineStyle::None => 0,
        UnderlineStyle::Straight => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Curly => 3,
        UnderlineStyle::Dotted => 4,
        UnderlineStyle::Dashed => 5,
    }
}

/// Copy `base` and its combining marks into `out` as UTF-8, truncated at
/// `cap` bytes, and return the untruncated length.
///
/// # Safety
/// `out` must be NULL or valid for `cap` byte writes.
unsafe fn copy_cluster(base: char, combining: &[char], out: *mut u8, cap: u32) -> u32 {
    let mut buf = [0u8; 4];
    let cap = if out.is_null() { 0 } else { cap as usize };
    let (mut total, mut written) = (0usize, 0usize);
    for ch in std::iter::once(base).chain(combining.iter().copied()) {
        let bytes = ch.encode_utf8(&mut buf).as_bytes();
        total += bytes.len();
        let take = bytes.len().min(cap - written);
        if take > 0 {
            // SAFETY: `written + take <= cap`, `out` is non-null when `cap` is
            // not 0, and `buf` is a stack array, so the ranges cannot overlap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.add(written), take) };
            written += take;
        }
    }
    u32::try_from(total).unwrap_or(u32::MAX)
}

/// Number of lines currently held in scrollback.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_scrollback_count(term: *const Terminal) -> u32 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        unsafe { &*term }.active_grid().scrollback_len() as u32
    })
}

/// Total lines ever pushed into scrollback.
///
/// `clear_scrollback` resets it to 0 together with the count, and an
/// xterm-mode resize recounts it, so it can go down. Re-read the whole window
/// after a resize or a capacity change. An embedder mirroring the scrollback window
/// pairs this with `ptec_terminal_scrollback_count`: the window holds lines
/// `[total - count, total)`, so head evictions and tail appends are both
/// derivable per frame, including when the ring is full and the count
/// alone stops moving. This counts buffer entries only — alt-screen and
/// in-region scrolls that never reach scrollback do not move it, which is
/// why it is a window-sync cursor and not a scroll-damage source (ENH-038
/// rejects that use).
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_scrollback_total_scrolled(term: *const Terminal) -> u64 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        unsafe { &*term }.active_grid().total_lines_scrolled() as u64
    })
}

/// Change the scrollback capacity while the terminal runs
/// (`Terminal::set_max_scrollback`): a smaller capacity drops the oldest
/// lines like a scroll at capacity, rebases the scrollback graphics
/// anchors with it, and drops the images whose lines left. The alternate
/// screen keeps none.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_set_max_scrollback(term: *mut Terminal, max: u64) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.set_max_scrollback(max as usize);
    });
}

/// Remove a graphic by ID from the screen placements and the scrollback
/// (`GraphicsStore::remove_graphic_everywhere`): a host enforcing its own
/// image storage limit evicts one image wherever it is. Idempotent — an
/// unknown id is a no-op.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_remove_graphic_everywhere(term: *mut Terminal, id: u64) {
    if term.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.graphics_store_mut().remove_graphic_everywhere(id);
    });
}

/// Read cursor position/style.
///
/// # Safety
/// `out` must be valid for writes of one `TermCursorState`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_get_cursor(
    term: *const Terminal,
    out: *mut TermCursorState,
) {
    if term.is_null() || out.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let cursor = term_ref.cursor();
        let style = match cursor.style {
            crate::cursor::CursorStyle::BlinkingBlock => 0u8,
            crate::cursor::CursorStyle::SteadyBlock => 1,
            crate::cursor::CursorStyle::BlinkingUnderline => 2,
            crate::cursor::CursorStyle::SteadyUnderline => 3,
            crate::cursor::CursorStyle::BlinkingBar => 4,
            crate::cursor::CursorStyle::SteadyBar => 5,
        };
        // SAFETY: `out` is non-null (checked above) and the caller guarantees it
        // is valid for one `TermCursorState` write.
        unsafe {
            *out = TermCursorState {
                col: cursor.col as u32,
                row: cursor.row as u32,
                visible: cursor.visible,
                style,
            };
        }
    });
}

/// Read per-frame mode state.
///
/// # Safety
/// `out` must be valid for writes of one `TermModeState`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_get_modes(term: *const Terminal, out: *mut TermModeState) {
    if term.is_null() || out.is_null() {
        return;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let mouse_mode = mouse_mode_code(term_ref.mouse_mode());
        let (cols, rows) = term_ref.size();
        // SAFETY: `out` is non-null (checked above) and the caller guarantees it
        // is valid for one `TermModeState` write.
        unsafe {
            *out = TermModeState {
                alt_screen: term_ref.is_alt_screen_active(),
                bracketed_paste: term_ref.bracketed_paste(),
                application_cursor: term_ref.application_cursor(),
                origin_mode: term_ref.origin_mode(),
                insert_mode: term_ref.insert_mode(),
                auto_wrap: term_ref.auto_wrap_mode(),
                mouse_mode,
                kitty_flags: term_ref.keyboard_flags(),
                cols: cols as u32,
                rows: rows as u32,
                drop_target: term_ref.drop_target_reporting(),
            };
        }
    });
}

/// Encode a key event against the terminal's negotiated input state
/// (application cursor keys, kitty keyboard flags). Writes up to `cap`
/// bytes into `out` (caller-owned) and returns the total encoded length —
/// if the return exceeds `cap`, call again with a larger buffer. The
/// returned bytes are what a frontend would write to the PTY.
///
/// # Safety
/// `ev` must be valid for reads of one `TermKeyEvent`; `out` must be valid
/// for writes of `cap` bytes, or NULL with `cap` 0 to fetch the total
/// encoded length.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_encode_key(
    term: *const Terminal,
    ev: *const crate::keyboard::TermKeyEvent,
    out: *mut u8,
    cap: u32,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: forwards this fn's own contract; a NULL `opts` is allowed by
        // `ptec_terminal_encode_key_ex`.
        unsafe { ptec_terminal_encode_key_ex(term, ev, std::ptr::null(), out, cap) }
    })
}

/// [`ptec_terminal_encode_key`] with explicit macOS Option-key modes
/// (`TermKeyOptions`, ENH-028). Pass NULL `opts` for the defaults (ESC
/// prefix on both sides — the classic xterm Alt behavior, identical to
/// `ptec_terminal_encode_key`). A zeroed struct means Normal passthrough on
/// both sides; see `terminal_core_layout.h` for the mode values.
///
/// # Safety
/// `ev` must be valid for reads of one `TermKeyEvent`; `opts`, when not
/// NULL, must be valid for reads of one `TermKeyOptions`; `out` must be
/// valid for writes of `cap` bytes, or NULL with `cap` 0 to fetch the
/// total encoded length.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_encode_key_ex(
    term: *const Terminal,
    ev: *const crate::keyboard::TermKeyEvent,
    opts: *const crate::keyboard::KeyEncodeOptions,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() || ev.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        // SAFETY: `ev` is non-null (checked above) and the caller guarantees it
        // is valid for reads of one `TermKeyEvent`.
        let ev_ref = unsafe { &*ev };
        // SAFETY: `as_ref` maps NULL to `None`; otherwise the caller guarantees
        // `opts` is valid for reads of one `TermKeyOptions`.
        let opts_ref = match unsafe { opts.as_ref() } {
            Some(o) => o,
            None => &crate::keyboard::KeyEncodeOptions::default(),
        };
        let bytes = crate::keyboard::encode_key_with(ev_ref, term_ref, opts_ref);
        let fill = (bytes.len() as u32).min(cap);
        if fill > 0 && !out.is_null() {
            // SAFETY: `fill <= cap`, `out` is non-null, and the caller guarantees
            // `out` is valid for `cap` byte writes; `bytes` is a separate
            // allocation, so the ranges cannot overlap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, fill as usize) };
        }
        bytes.len() as u32
    })
}

/// Encode pasted text against the terminal's bracketed paste mode. With the
/// mode on, the result is ESC[200~, `text` with every paste end marker
/// removed (`Terminal::strip_paste_end`), then ESC[201~; with it off, `text`
/// unchanged. Writes up to `cap` bytes into `out` (caller-owned) and returns
/// the total encoded length. If the return exceeds `cap`, call again with a
/// larger buffer: a cut paste has no end marker. Returns 0 for a NULL `term`,
/// or a NULL `text` with `len` above 0.
///
/// # Safety
/// `text` must be valid for reads of `len` bytes, or NULL with `len` 0; `out`
/// must be valid for writes of `cap` bytes, or NULL with `cap` 0 to fetch the
/// total encoded length. The two buffers may not overlap.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_encode_paste(
    term: *const Terminal,
    text: *const u8,
    len: u32,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if term.is_null() || (text.is_null() && len > 0) {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let body: &[u8] = if len == 0 {
            &[]
        } else {
            // SAFETY: `text` is non-null when `len > 0` (checked above) and the
            // caller guarantees it is valid for `len` byte reads.
            unsafe { std::slice::from_raw_parts(text, len as usize) }
        };
        let bytes = if term_ref.bracketed_paste() {
            [
                b"\x1b[200~".as_slice(),
                &Terminal::strip_paste_end(body),
                b"\x1b[201~",
            ]
            .concat()
        } else {
            body.to_vec()
        };
        let total = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let fill = total.min(cap);
        if fill > 0 && !out.is_null() {
            // SAFETY: `fill <= cap`, `out` is non-null, and the caller guarantees
            // `out` is valid for `cap` byte writes; `bytes` is a separate
            // allocation, so the ranges cannot overlap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, fill as usize) };
        }
        total
    })
}

/// The `TERM_MOUSE_ENCODING_*` code of the encoding the application asked
/// mouse reports in (DECSET 1005, 1006, 1015). Returns 0
/// (`TERM_MOUSE_ENCODING_DEFAULT`) for a NULL `term`.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_mouse_encoding(term: *const Terminal) -> u8 {
    if term.is_null() {
        return 0;
    }
    // SAFETY: `term` is non-null (checked above) and, per this fn's contract,
    // points to a live `Terminal` not mutably borrowed elsewhere.
    ffi_guard(|| unsafe { &*term }.mouse_encoding() as u8)
}

/// Whether the application asked for focus reports (DECSET 1004), so the host
/// should send ESC[I and ESC[O. Returns false for a NULL `term`.
///
/// # Safety
/// `term` must be NULL or a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_focus_tracking(term: *const Terminal) -> bool {
    if term.is_null() {
        return false;
    }
    // SAFETY: `term` is non-null (checked above) and, per this fn's contract,
    // points to a live `Terminal` not mutably borrowed elsewhere.
    ffi_guard(|| unsafe { &*term }.focus_tracking())
}

// ---------------------------------------------------------------------------
// C API extern functions
// ---------------------------------------------------------------------------

/// Create a snapshot of the terminal's current state.
///
/// The caller owns the returned `SharedState` and must free it by calling
/// `ptec_terminal_free_state`.
///
/// # Safety
/// `term` must be a valid pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_get_state(term: *const Terminal) -> *mut SharedState {
    if term.is_null() {
        return std::ptr::null_mut();
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` not mutably borrowed elsewhere.
        let term_ref = unsafe { &*term };
        let state = SharedState::from_terminal(term_ref);
        Box::into_raw(Box::new(state))
    })
}

/// Free a `SharedState` previously returned by `ptec_terminal_get_state`.
///
/// # Safety
/// `state` must be a pointer previously returned by `ptec_terminal_get_state`,
/// and must not be used after this call.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_free_state(state: *mut SharedState) {
    if !state.is_null() {
        ffi_guard(|| {
            // SAFETY: non-null, and per this fn's contract it came from
            // `ptec_terminal_get_state`'s `Box::into_raw` and is not used afterwards.
            unsafe {
                let _ = Box::from_raw(state);
            }
        });
    }
}

/// Register an FFI observer on the terminal.
///
/// Returns an observer ID that can be passed to `ptec_terminal_remove_observer`.
///
/// # Safety
/// `term` must be a valid, mutable pointer to a `Terminal`.
/// The `vtable` must remain valid (including its `user_data`) for as long as
/// the observer is registered.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_add_observer(
    term: *mut Terminal,
    vtable: TerminalObserverVtable,
) -> u64 {
    if term.is_null() {
        return 0;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        let observer = FfiObserver::new(vtable);
        term_ref.add_observer(Arc::new(observer))
    })
}

/// Remove a previously registered observer.
///
/// Returns `true` if the observer was found and removed.
///
/// # Safety
/// `term` must be a valid, mutable pointer to a `Terminal`.
#[no_mangle]
pub unsafe extern "C" fn ptec_terminal_remove_observer(term: *mut Terminal, id: u64) -> bool {
    if term.is_null() {
        return false;
    }
    ffi_guard(|| {
        // SAFETY: `term` is non-null (checked above) and, per this fn's
        // contract, points to a live `Terminal` with no other live borrow.
        let term_ref = unsafe { &mut *term };
        term_ref.remove_observer(id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::mem::{align_of, offset_of, size_of};

    // Pin the #[repr(C)] layout to the values asserted by the C header
    // (include/terminal_core.h). If a test here fails, the header's
    // _Static_asserts are stale too — update both, never just one.
    #[test]
    fn shared_cell_layout_matches_header() {
        assert_eq!(size_of::<SharedCell>(), 16);
        assert_eq!(align_of::<SharedCell>(), 2);
        assert_eq!(offset_of!(SharedCell, text), 0);
        assert_eq!(offset_of!(SharedCell, text_len), 4);
        assert_eq!(offset_of!(SharedCell, attrs), 12);
        assert_eq!(offset_of!(SharedCell, width), 14);
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn shared_state_layout_matches_header() {
        assert_eq!(size_of::<SharedState>(), 80);
        assert_eq!(align_of::<SharedState>(), 8);
        assert_eq!(offset_of!(SharedState, title), 24);
        assert_eq!(offset_of!(SharedState, cells), 56);
        assert_eq!(size_of::<TerminalObserverVtable>(), 56);
        assert_eq!(offset_of!(TerminalObserverVtable, on_event_v2), 40);
        assert_eq!(offset_of!(TerminalObserverVtable, user_data), 48);
        assert_eq!(size_of::<TermEvent>(), 16);
        assert_eq!(offset_of!(TermEvent, payload_len), 4);
        assert_eq!(offset_of!(TermEvent, payload), 8);
        assert_eq!(size_of::<TermRowRange>(), 8);
        assert_eq!(size_of::<TermScrollDelta>(), 16);
        assert_eq!(align_of::<TermScrollDelta>(), 4);
        assert_eq!(offset_of!(TermScrollDelta, delta), 0);
        assert_eq!(offset_of!(TermScrollDelta, top), 4);
        assert_eq!(offset_of!(TermScrollDelta, bottom), 8);
        assert_eq!(offset_of!(TermScrollDelta, flags), 12);
        assert_eq!(size_of::<TermCursorState>(), 12);
        assert_eq!(size_of::<TermModeState>(), 24);
        assert_eq!(offset_of!(TermModeState, drop_target), 20);
        assert_eq!(size_of::<crate::keyboard::TermKeyEvent>(), 8);
        assert_eq!(offset_of!(crate::keyboard::TermKeyEvent, codepoint), 4);
        assert_eq!(size_of::<crate::keyboard::KeyEncodeOptions>(), 2);
    }

    // ------------------------------------------------------------------
    // Panic containment (QA-001): every export wraps its body in
    // `ffi_guard`, so a panic maps to that export's sentinel instead of
    // unwinding through `extern "C"` and aborting the host process.
    // ------------------------------------------------------------------

    #[test]
    fn ffi_guard_maps_panics_to_default_sentinels() {
        assert_eq!(ffi_guard(|| -> u32 { panic!("u32 guard") }), 0);
        assert_eq!(ffi_guard(|| -> u64 { panic!("u64 guard") }), 0);
        assert!(!ffi_guard(|| -> bool { panic!("bool guard") }));
        assert!(ffi_guard(|| -> *mut std::ffi::c_void { panic!("ptr guard") }).is_null());
        ffi_guard(|| -> () { panic!("unit guard") });
    }

    #[test]
    fn ffi_guard_passes_values_through() {
        assert_eq!(ffi_guard(|| 7u32), 7);
    }

    /// The panicking observer of `ffi_export_contains_panic_from_rust_observer`.
    /// The flag is set before panicking so the test cannot pass vacuously if
    /// event delivery ever stops firing observers during `process()`.
    static OBSERVER_PANICKED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    struct PanickingObserver;
    impl TerminalObserver for PanickingObserver {
        fn on_screen_event(&self, _event: &TerminalEvent) {
            OBSERVER_PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
            panic!("rust observer panic must stay inside the FFI guard");
        }
    }

    #[test]
    fn ffi_export_contains_panic_from_rust_observer() {
        OBSERVER_PANICKED.store(false, std::sync::atomic::Ordering::SeqCst);
        let term = unsafe { ptec_terminal_create(20, 5, 100) };
        assert!(!term.is_null());

        // SAFETY: `term` is a live handle from `ptec_terminal_create` with
        // no other borrow; the Rust-side registration needs `&mut`.
        unsafe { (&mut *term).add_observer(Arc::new(PanickingObserver)) };

        // BEL fires BellRang; observers dispatch inline at the tail of
        // `Terminal::process`, in plain Rust frames inside this export's
        // `ffi_guard`. (A panicking `extern "C"` callback cannot simulate
        // this: its own ABI boundary aborts on unwind before the export's
        // guard sees anything — that abort is the host callback's contract,
        // not a failure of containment.)
        let bel = b"\x07";
        unsafe { ptec_terminal_feed(term, bel.as_ptr(), bel.len() as u32) };

        assert!(
            OBSERVER_PANICKED.load(std::sync::atomic::Ordering::SeqCst),
            "observer never fired — containment was not exercised"
        );

        // The export returned normally; the terminal is still queryable.
        let state = unsafe { ptec_terminal_get_state(term) };
        assert!(!state.is_null());
        unsafe { ptec_terminal_free_state(state) };
        unsafe { ptec_terminal_free(term) };
    }

    // ------------------------------------------------------------------
    // Embedding-surface round trip: a seeded VT replay through the FFI
    // must match the core's own screen state byte-for-byte, and the
    // dirty ranges must cover every row that actually changed.
    // ------------------------------------------------------------------

    const RT_COLS: usize = 20;
    const RT_ROWS: usize = 5;

    /// FFI-read one full row through a pinned caller buffer.
    fn read_row_ffi(term: *const Terminal, row: usize) -> Vec<SharedCell> {
        let mut buf = vec![SharedCell::blank(); RT_COLS];
        let n = unsafe {
            ptec_terminal_read_row(term, row as u32, 0, buf.as_mut_ptr(), RT_COLS as u32)
        };
        assert_eq!(n as usize, RT_COLS);
        buf
    }

    /// The core's own view of a row, through the same SharedCell conversion.
    fn reference_row(term: &Terminal, row: usize) -> Vec<SharedCell> {
        let grid = term.active_grid();
        grid.row(row)
            .expect("row exists")
            .iter()
            .map(|c| SharedCell::from_cell(term, c))
            .chain(std::iter::repeat(SharedCell::padding(term)))
            .take(RT_COLS)
            .collect()
    }

    // ------------------------------------------------------------------
    // The v0.82.0 feature opt-ins (ABI v6): the C surface reaches
    // set_xterm_resize, set_codepoint_widths, set_max_scrollback, and
    // remove_graphic_everywhere.
    // ------------------------------------------------------------------

    /// Reads one cell's grapheme as lossy UTF-8 through the C surface.
    fn cell_text(term: *const Terminal, row: u32, col: u32) -> String {
        let mut buf = [0u8; 16];
        let n = unsafe { ptec_terminal_read_cell_grapheme(term, row, col, buf.as_mut_ptr(), 16) };
        String::from_utf8_lossy(&buf[..n as usize]).into_owned()
    }

    #[test]
    fn ffi_xterm_resize_opt_in_returns_scrollback_lines_on_grow() {
        let term = unsafe { ptec_terminal_create(12, 4, 50) };
        for line in ["A\r\n", "B\r\n", "C\r\n", "D\r\n", "E\r\n", "F\r\n"] {
            unsafe { ptec_terminal_feed(term, line.as_ptr(), line.len() as u32) };
        }
        // The screen holds C..F and the scrollback holds A,B; growing under
        // the xterm.js rules pulls them back to the top.
        unsafe { ptec_terminal_set_xterm_resize(term, true) };
        unsafe { ptec_terminal_resize(term, 12, 8) };
        assert_eq!(cell_text(term, 0, 0), "A");
        assert_eq!(cell_text(term, 1, 0), "B");
        assert_eq!(cell_text(term, 2, 0), "C");
        unsafe { ptec_terminal_free(term) };
    }

    #[test]
    fn ffi_codepoint_widths_opt_in_counts_the_zwj_family_per_codepoint() {
        // The cursor is the width observable. Feed `ab`, `☺️b`, `👨‍💻b`
        // in both modes: cluster mode counts ☺️ as its xterm-correct two
        // columns (VS16 widening leaves the cursor past the spacer) and
        // the family as two, so the cursor ends at column 8; codepoint
        // mode counts the family per code point (👨 2 + ZWJ 0 + 💻 2) with
        // ☺️ at one column, so it ends at 9 — the documented `👨‍💻` is 4
        // columns.
        let feed = |term: *mut Terminal| {
            let seq = "ab".as_bytes();
            unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };
            let emoji = "\u{263A}\u{FE0F}b".as_bytes();
            unsafe { ptec_terminal_feed(term, emoji.as_ptr(), emoji.len() as u32) };
            let family = "\u{1F468}\u{200D}\u{1F4BB}b".as_bytes();
            unsafe { ptec_terminal_feed(term, family.as_ptr(), family.len() as u32) };
        };
        let cursor_col = |term: *const Terminal| -> u32 {
            let mut cur: TermCursorState = unsafe { std::mem::zeroed() };
            unsafe { ptec_terminal_get_cursor(term, &mut cur) };
            cur.col
        };
        let cluster = unsafe { ptec_terminal_create(12, 4, 10) };
        feed(cluster);
        assert_eq!(cursor_col(cluster), 8);
        // The widened pair survives the readback (the bug made this cell
        // read blank): the base keeps its VS16 through the C grapheme read.
        assert_eq!(cell_text(cluster, 0, 2), "\u{263A}\u{FE0F}");
        unsafe { ptec_terminal_free(cluster) };

        let term = unsafe { ptec_terminal_create(12, 4, 10) };
        unsafe { ptec_terminal_set_codepoint_widths(term, true) };
        feed(term);
        assert_eq!(cursor_col(term), 9);
        unsafe { ptec_terminal_free(term) };

        // A ZWJ family with a skin-tone modifier, on fresh terminals so
        // the cursor math cannot wrap: cluster mode joins it into one
        // wide cluster (👨🏽+💻 as 2 columns, then 'b' → cursor 3);
        // codepoint mode writes the modifier as a character of its own
        // (👨 2 + tone 2 + ZWJ 0 + 💻 2 + 'b' → cursor 7).
        let toned = "\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}b".as_bytes();
        let toned_cluster = unsafe { ptec_terminal_create(12, 4, 10) };
        unsafe { ptec_terminal_feed(toned_cluster, toned.as_ptr(), toned.len() as u32) };
        let toned_cluster_col = cursor_col(toned_cluster);
        unsafe { ptec_terminal_free(toned_cluster) };
        let toned_codepoint = unsafe { ptec_terminal_create(12, 4, 10) };
        unsafe { ptec_terminal_set_codepoint_widths(toned_codepoint, true) };
        unsafe { ptec_terminal_feed(toned_codepoint, toned.as_ptr(), toned.len() as u32) };
        let toned_codepoint_col = cursor_col(toned_codepoint);
        unsafe { ptec_terminal_free(toned_codepoint) };
        assert_eq!(toned_cluster_col, 3);
        assert_eq!(toned_codepoint_col, 7);
    }

    #[test]
    fn ffi_max_scrollback_grows_and_shrinks_like_a_scroll() {
        let term = unsafe { ptec_terminal_create(12, 4, 2) };
        for i in 0..10 {
            let line = format!("L{i}\n");
            unsafe { ptec_terminal_feed(term, line.as_ptr(), line.len() as u32) };
        }
        let capped = unsafe { ptec_terminal_scrollback_count(term) };
        assert!(capped <= 2, "capacity pinned at create: {capped}");
        unsafe { ptec_terminal_set_max_scrollback(term, 20) };
        let more = "x\ny\nz\n".as_bytes();
        unsafe {
            ptec_terminal_feed(term, more.as_ptr(), more.len() as u32);
        }
        let grown = unsafe { ptec_terminal_scrollback_count(term) };
        assert!(grown > capped, "grown capacity holds more: {grown}");
        unsafe { ptec_terminal_set_max_scrollback(term, 1) };
        let shrunk = unsafe { ptec_terminal_scrollback_count(term) };
        assert!(shrunk <= 1, "shrink drops like a scroll: {shrunk}");
        unsafe { ptec_terminal_free(term) };
    }

    #[test]
    fn ffi_remove_graphic_everywhere_unknown_id_is_a_noop() {
        let term = unsafe { ptec_terminal_create(12, 4, 10) };
        // The C surface has no graphic-creation export, so this pins the
        // export wiring only: an unknown id must be an idempotent no-op.
        unsafe { ptec_terminal_remove_graphic_everywhere(term, 4242) };
        assert_eq!(unsafe { ptec_terminal_scrollback_count(term) }, 0);
        unsafe { ptec_terminal_free(term) };
    }

    #[test]
    fn ffi_round_trip_matches_core_state() {
        let term = unsafe { ptec_terminal_create(RT_COLS as u32, RT_ROWS as u32, 200) };
        assert!(!term.is_null());

        // Frame chunks: text, colors, cursor moves, wide chars, full erase,
        // and enough lines to push rows into scrollback. The QA-150 frames
        // (ICH, DCH, the rectangle ops, RIS) pin the damage contract for
        // every mutator that used to skip marking.
        let frames: [&[u8]; 13] = [
            b"hello world",
            b"\x1b[31mred\x1b[0m plain \x1b[1;32mbold-green\x1b[0m",
            b"\x1b[3;2HX at 3;2",
            "\u{6F22}\u{5B57} wide".as_bytes(), // CJK wide chars
            b"\x1b[2J\x1b[Hcleared",
            b"one\ntwo\nthree\nfour\nfive\nsix\nseven\neight", // forces scroll
            b"\x1b[104;200H tail write",
            b"\x1b[3@",            // ICH
            b"\x1b[2P",            // DCH
            b"\x1b[65;1;1;3;5$x",  // DECFRA
            b"\x1b[1;1;3;5;4;1$v", // DECCRA
            b"\x1b[1;1;3;5$z",     // DECERA
            b"\x1b[1;1;2;5;7$r",   // DECCARA
        ];

        let mut prev_screen: Vec<Vec<SharedCell>> =
            (0..RT_ROWS).map(|r| read_row_ffi(term, r)).collect();

        for (i, frame) in frames.iter().enumerate() {
            unsafe { ptec_terminal_feed(term, frame.as_ptr(), frame.len() as u32) };

            // 1. Screen byte-for-byte: FFI readback == the core's own cells.
            for row in 0..RT_ROWS {
                let ffi = read_row_ffi(term, row);
                let core = reference_row(unsafe { &*term }, row);
                assert_eq!(ffi, core, "frame {i}: row {row} FFI != core");
            }

            // 2. Damage completeness: every row that differs from the
            //    previous frame must be inside a dirty range.
            let cap = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
            let mut ranges = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
            let got = unsafe { ptec_terminal_dirty_ranges(term, ranges.as_mut_ptr(), cap) };
            assert_eq!(got, cap);

            for (row, prev) in prev_screen.iter_mut().enumerate() {
                let now = read_row_ffi(term, row);
                if &now != prev {
                    let inside = ranges
                        .iter()
                        .any(|r| row >= r.start as usize && row <= r.end as usize);
                    assert!(
                        inside,
                        "frame {i}: row {row} changed but is not in any dirty range {ranges:?}"
                    );
                }
                *prev = now;
            }

            unsafe { ptec_terminal_mark_clean(term) };
            let after = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
            assert_eq!(after, 0, "frame {i}: mark_clean left dirty ranges");
        }

        // 3. Scrollback: FFI readback matches the core's scrollback cells,
        //    oldest first (line 0 = oldest).
        let sb = unsafe { ptec_terminal_scrollback_count(term) };
        assert!(sb >= 3, "expected scrollback after 8-line frame, got {sb}");
        let term_ref = unsafe { &*term };
        let grid = term_ref.active_grid();
        for line in 0..sb as usize {
            let mut buf = vec![SharedCell::blank(); RT_COLS];
            let n = unsafe {
                ptec_terminal_read_scrollback_row(
                    term,
                    line as u32,
                    0,
                    buf.as_mut_ptr(),
                    RT_COLS as u32,
                )
            };
            assert_eq!(n as usize, RT_COLS);
            let core: Vec<SharedCell> = grid
                .scrollback_line(line)
                .expect("scrollback line exists")
                .iter()
                .map(|c| SharedCell::from_cell(term_ref, c))
                .collect();
            assert_eq!(buf, core, "scrollback line {line} FFI != core");
        }

        // 3b. RIS clears screen and scrollback, so it runs after the
        // scrollback readback: every row must land in a dirty range
        // (ARC-058's damage contract, pinned here at the FFI boundary).
        {
            unsafe { ptec_terminal_feed(term, b"\x1bc".as_ptr(), 2) };
            let cap = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
            let mut ranges = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
            unsafe { ptec_terminal_dirty_ranges(term, ranges.as_mut_ptr(), cap) };
            for row in 0..RT_ROWS {
                let inside = ranges
                    .iter()
                    .any(|r| row >= r.start as usize && row <= r.end as usize);
                assert!(inside, "RIS: row {row} not in any dirty range {ranges:?}");
            }
            let sb = unsafe { ptec_terminal_scrollback_count(term) };
            assert_eq!(sb, 0, "RIS clears scrollback");
        }

        // 4. Cursor + modes match the core's accessors.
        let mut cur = TermCursorState {
            col: 0,
            row: 0,
            visible: false,
            style: 0,
        };
        unsafe { ptec_terminal_get_cursor(term, &mut cur) };
        let c = unsafe { &*term }.cursor();
        assert_eq!(cur.col as usize, c.col);
        assert_eq!(cur.row as usize, c.row);
        assert_eq!(cur.visible, c.visible);

        let mut modes = TermModeState::default();
        unsafe { ptec_terminal_get_modes(term, &mut modes) };
        let t = unsafe { &*term };
        assert_eq!(modes.cols as usize, RT_COLS);
        assert_eq!(modes.rows as usize, RT_ROWS);
        assert_eq!(modes.alt_screen, t.is_alt_screen_active());
        assert_eq!(modes.bracketed_paste, t.bracketed_paste());
        assert_eq!(modes.application_cursor, t.application_cursor());
        assert_eq!(modes.auto_wrap, t.auto_wrap_mode());

        // 5. Key encoding through the FFI matches the direct encoder.
        for ev in [
            crate::keyboard::TermKeyEvent::char_('a', crate::keyboard::modifiers::CTRL),
            crate::keyboard::TermKeyEvent::functional(crate::keyboard::TermKey::Up, 0),
            crate::keyboard::TermKeyEvent::functional(crate::keyboard::TermKey::Enter, 0),
        ] {
            let mut buf = [0u8; 32];
            let n = unsafe { ptec_terminal_encode_key(term, &ev, buf.as_mut_ptr(), 32) };
            assert_eq!(
                &buf[..n as usize],
                crate::keyboard::encode_key(&ev, unsafe { &*term }).as_slice()
            );
        }

        unsafe { ptec_terminal_free(term) };
    }

    fn paste_ffi(term: *const Terminal, text: &[u8]) -> Vec<u8> {
        let (ptr, len) = (text.as_ptr(), text.len() as u32);
        let total = unsafe { ptec_terminal_encode_paste(term, ptr, len, std::ptr::null_mut(), 0) };
        let mut out = vec![0u8; total as usize];
        let again = unsafe { ptec_terminal_encode_paste(term, ptr, len, out.as_mut_ptr(), total) };
        assert_eq!(total, again);
        out
    }

    #[test]
    fn ffi_encode_paste_removes_end_markers_and_reports_total() {
        let term = unsafe { ptec_terminal_create(80, 24, 100) };
        // A nested marker, a C1 marker, and nothing to frame them with yet.
        let text: &[u8] = b"a\x1b[20\x1b[201~1~\xc2\x9b201~b";
        assert_eq!(paste_ffi(term, text), text, "mode off: unchanged");

        let set = b"\x1b[?2004h";
        unsafe { ptec_terminal_feed(term, set.as_ptr(), set.len() as u32) };
        assert_eq!(paste_ffi(term, text), b"\x1b[200~ab\x1b[201~");

        // A too small buffer gets a prefix and the total; no byte past cap.
        let mut small = [0xAAu8; 8];
        let total = unsafe {
            ptec_terminal_encode_paste(
                term,
                text.as_ptr(),
                text.len() as u32,
                small.as_mut_ptr(),
                7,
            )
        };
        assert_eq!(total, 14);
        assert_eq!(&small, b"\x1b[200~a\xAA");

        let null = std::ptr::null_mut();
        assert_eq!(
            unsafe { ptec_terminal_encode_paste(std::ptr::null(), text.as_ptr(), 1, null, 0) },
            0
        );
        assert_eq!(
            unsafe { ptec_terminal_encode_paste(term, std::ptr::null(), 1, null, 0) },
            0
        );
        assert_eq!(
            unsafe { ptec_terminal_encode_paste(term, std::ptr::null(), 0, null, 0) },
            12,
            "an empty paste is still framed"
        );
        unsafe { ptec_terminal_free(term) };
    }

    #[test]
    fn ffi_reports_mouse_encoding_and_focus_tracking() {
        let term = unsafe { ptec_terminal_create(80, 24, 100) };
        let feed =
            |bytes: &[u8]| unsafe { ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32) };
        let state = || unsafe {
            (
                ptec_terminal_mouse_encoding(term),
                ptec_terminal_focus_tracking(term),
            )
        };
        assert_eq!(state(), (0, false));
        feed(b"\x1b[?1005h");
        assert_eq!(state(), (1, false));
        feed(b"\x1b[?1006h\x1b[?1004h");
        assert_eq!(state(), (2, true));
        feed(b"\x1b[?1015h");
        assert_eq!(state(), (3, true));
        feed(b"\x1bc");
        assert_eq!(state(), (0, false), "ESC c clears both");
        assert_eq!(unsafe { ptec_terminal_mouse_encoding(std::ptr::null()) }, 0);
        assert!(!unsafe { ptec_terminal_focus_tracking(std::ptr::null()) });
        unsafe { ptec_terminal_free(term) };
    }

    /// DECSET 2032 (drop-target reporting) roundtrips through
    /// `ptec_terminal_get_modes`: the FFI field reads the same as the core's
    /// `Terminal::drop_target_reporting()` on both the set and the reset.
    #[test]
    fn ffi_get_modes_reports_drop_target() {
        let term = unsafe { ptec_terminal_create(RT_COLS as u32, RT_ROWS as u32, 200) };
        assert!(!term.is_null());

        let set = b"\x1b[?2032h";
        unsafe { ptec_terminal_feed(term, set.as_ptr(), set.len() as u32) };
        let mut modes = TermModeState::default();
        unsafe { ptec_terminal_get_modes(term, &mut modes) };
        assert!(modes.drop_target, "DECSET 2032h arms drop-target reporting");
        assert_eq!(
            modes.drop_target,
            unsafe { &*term }.drop_target_reporting(),
            "FFI field == the core getter while armed"
        );

        let rst = b"\x1b[?2032l";
        unsafe { ptec_terminal_feed(term, rst.as_ptr(), rst.len() as u32) };
        unsafe { ptec_terminal_get_modes(term, &mut modes) };
        assert!(
            !modes.drop_target,
            "DECRST 2032l disarms drop-target reporting"
        );
        assert_eq!(
            modes.drop_target,
            unsafe { &*term }.drop_target_reporting(),
            "FFI field == the core getter while disarmed"
        );

        unsafe { ptec_terminal_free(term) };
    }

    /// ENH-028: `ptec_terminal_encode_key_ex` honors `TermKeyOptions` (NULL opts
    /// = the ESC defaults, a zeroed struct = Normal passthrough, and the
    /// modifyOtherKeys mode read from the terminal's own negotiated state).
    #[test]
    fn ffi_encode_key_ex_options_and_null_default() {
        use crate::keyboard::{modifiers, option_modes, KeyEncodeOptions, TermKeyEvent};

        let term = unsafe { ptec_terminal_create(10, 6, 50) };
        let seq = b"\x1b[>4;2m";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };
        let ev = TermKeyEvent::char_('f', modifiers::ALT);

        let mut buf = [0u8; 32];
        // modifyOtherKeys 2 outranks the option modes: CSI 27-form.
        let n = unsafe {
            ptec_terminal_encode_key_ex(
                term,
                &ev,
                &KeyEncodeOptions::default(),
                buf.as_mut_ptr(),
                32,
            )
        };
        assert_eq!(&buf[..n as usize], b"\x1b[27;3;102~");

        // Reset modifyOtherKeys; now the option modes decide.
        let seq = b"\x1b[>4m";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };
        let n = unsafe {
            ptec_terminal_encode_key_ex(
                term,
                &ev,
                &KeyEncodeOptions {
                    left_option: option_modes::META,
                    right_option: option_modes::NORMAL,
                },
                buf.as_mut_ptr(),
                32,
            )
        };
        assert_eq!(&buf[..n as usize], &[0xE6], "left Alt → Meta mode");

        // NULL opts = ESC defaults, byte-identical to ptec_terminal_encode_key.
        let n = unsafe {
            ptec_terminal_encode_key_ex(term, &ev, std::ptr::null(), buf.as_mut_ptr(), 32)
        };
        let m = unsafe { ptec_terminal_encode_key(term, &ev, buf.as_mut_ptr(), 32) };
        assert_eq!(&buf[..n as usize], &[0x1b, b'f']);
        assert_eq!(n, m);

        // A zeroed struct is Normal on both sides.
        let zeroed = KeyEncodeOptions {
            left_option: 0,
            right_option: 0,
        };
        let n = unsafe { ptec_terminal_encode_key_ex(term, &ev, &zeroed, buf.as_mut_ptr(), 32) };
        assert_eq!(&buf[..n as usize], b"f");

        unsafe { ptec_terminal_free(term) };
    }

    #[test]
    fn ffi_dirty_ranges_coalesce_and_resize_marks_damage() {
        let term = unsafe { ptec_terminal_create(10, 6, 50) };
        let seq = b"\x1b[Hrow0\x1b[3Hrow2\x1b[5Hrow4";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };

        let cap = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
        let mut ranges = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
        unsafe { ptec_terminal_dirty_ranges(term, ranges.as_mut_ptr(), cap) };
        // Rows 0, 2, 4 were written: three one-row ranges, none adjacent.
        assert_eq!(
            ranges,
            vec![
                TermRowRange { start: 0, end: 0 },
                TermRowRange { start: 2, end: 2 },
                TermRowRange { start: 4, end: 4 },
            ]
        );

        // A full-row write makes the ranges coalesce.
        let seq = b"\x1b[2Hxxxx\x1b[4Hxxxx";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };
        let cap = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
        let mut ranges = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
        unsafe { ptec_terminal_dirty_ranges(term, ranges.as_mut_ptr(), cap) };
        assert_eq!(ranges, vec![TermRowRange { start: 0, end: 4 }]);

        // Resize must mark the whole (new) screen dirty.
        unsafe { ptec_terminal_mark_clean(term) };
        unsafe { ptec_terminal_resize(term, 12, 4) };
        let cap = unsafe { ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0) };
        let mut ranges = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
        unsafe { ptec_terminal_dirty_ranges(term, ranges.as_mut_ptr(), cap) };
        assert_eq!(ranges, vec![TermRowRange { start: 0, end: 3 }]);

        unsafe { ptec_terminal_free(term) };
    }

    /// Damage localization gate for the readback benchmark: an in-place
    /// status rewrite must dirty only a small fraction of the screen. If
    /// this fails, damage tracking has regressed into full repaints and the
    /// ffi_readback dirty benchmark would be benchmarking a full copy.
    #[test]
    fn status_frames_localize_damage() {
        let (cols, rows) = (120usize, 40usize);
        let mut term = Terminal::with_scrollback(cols, rows, 500);
        // Fill the screen with a scrolling stream first.
        for f in 0..8 {
            let mut frame = format!("\x1b[1;1H\x1b[2K== frame {f:05} ==");
            for line in 0..3 {
                frame.push_str(&format!(
                    "\x1b[{row};1H\x1b[2Kstatus[{line}]: {val:x>16}",
                    row = line + 2,
                    val = f * (line + 1)
                ));
            }
            frame.push_str(&format!(
                "\x1b[{rows};1Hlog line {f} padding-padding-padding\r\n"
            ));
            term.process(frame.as_bytes());
            term.mark_clean();
        }
        // A status-only frame (no scroll append) must stay localized.
        term.process(b"\x1b[1;1H\x1b[2K== session frame 00100 ==\x1b[3;1H\x1b[2Kstatus[0]: hello");
        let dirty = term.get_dirty_rows();
        assert!(
            dirty.len() <= 3,
            "status frame dirtied {dirty:?} of {rows} rows — damage tracking degraded"
        );
    }

    /// DOC-071: every buffer-returning embedding call accepts
    /// out == NULL / cap == 0 as a sizing call and returns the total,
    /// the way ptec_terminal_dirty_ranges always has.
    #[test]
    fn ffi_sizing_calls_return_totals_without_buffers() {
        let term = unsafe { ptec_terminal_create(20, 5, 100) };
        assert!(!term.is_null());
        unsafe { ptec_terminal_feed(term, b"hello\nworld".as_ptr(), 11) };

        // read_row sizes to the columns available from col_start.
        let n = unsafe { ptec_terminal_read_row(term, 0, 0, std::ptr::null_mut(), 0) };
        assert_eq!(n, 20);
        let n = unsafe { ptec_terminal_read_row(term, 0, 17, std::ptr::null_mut(), 0) };
        assert_eq!(n, 3);
        let n = unsafe { ptec_terminal_read_row(term, 0, 20, std::ptr::null_mut(), 0) };
        assert_eq!(n, 0);
        let n = unsafe { ptec_terminal_read_row(term, 99, 0, std::ptr::null_mut(), 0) };
        assert_eq!(n, 0, "row past the screen sizes to 0");

        // read_scrollback_row sizes the same way, once scrollback exists.
        unsafe { ptec_terminal_feed(term, b"a\nb\nc\nd\ne\nf\ng\nh".as_ptr(), 15) };
        let sb = unsafe { ptec_terminal_scrollback_count(term) };
        assert!(sb >= 1, "expected scrollback after 8 lines on 5 rows");
        let n = unsafe { ptec_terminal_read_scrollback_row(term, 0, 0, std::ptr::null_mut(), 0) };
        assert_eq!(n, 20);
        let n =
            unsafe { ptec_terminal_read_scrollback_row(term, sb - 1, 18, std::ptr::null_mut(), 0) };
        assert_eq!(n, 2);

        // encode_key sizing total equals the written length for the event.
        let ev = crate::keyboard::TermKeyEvent::functional(crate::keyboard::TermKey::Up, 0);
        let total = unsafe { ptec_terminal_encode_key(term, &ev, std::ptr::null_mut(), 0) };
        let mut buf = [0u8; 16];
        let written = unsafe { ptec_terminal_encode_key(term, &ev, buf.as_mut_ptr(), 16) };
        assert_eq!(total, written);
        assert_eq!(&buf[..written as usize], b"\x1b[A");

        unsafe { ptec_terminal_free(term) };
    }

    /// The scrollback window cursor: `ptec_terminal_scrollback_total_scrolled`
    /// paired with `ptec_terminal_scrollback_count` gives an embedder the window
    /// `[total - count, total)`, so head evictions and tail appends are
    /// derivable even when the ring is full and the count freezes at the
    /// cap. Pinned here: the `count == min(total, cap)` invariant (a
    /// violation is the consumer's full-replace signal), the cap freeze,
    /// the alt-screen active-grid reads, and the ED 3J reset.
    #[test]
    fn ffi_scrollback_total_scrolled_tracks_the_window() {
        let cols = 20;
        let rows = 5;
        let cap = 4;
        let term = unsafe { ptec_terminal_create(cols, rows, cap) };
        assert!(!term.is_null());

        let total = |t: *const Terminal| unsafe { ptec_terminal_scrollback_total_scrolled(t) };
        let count = |t: *const Terminal| unsafe { ptec_terminal_scrollback_count(t) };

        assert_eq!(total(term), 0);
        assert_eq!(count(term), 0);

        // Fill past the screen and past the ring: every scrolled-off line
        // raises the total; the count tracks it only until the cap.
        for i in 0..(rows + cap + 3) {
            let line = format!("line{i}\r\n");
            unsafe { ptec_terminal_feed(term, line.as_ptr(), line.len() as u32) };
            let (t, c) = (total(term), count(term));
            assert_eq!(
                c as u64,
                t.min(cap as u64),
                "window invariant count == min(total, cap) broke after line {i}"
            );
        }
        assert_eq!(count(term), cap, "count freezes at the cap");
        assert_eq!(total(term), (rows + cap + 3 - (rows - 1)) as u64);
        assert!(total(term) > cap as u64, "total keeps counting evictions");

        // The alternate screen is a separate scrollback-less grid: reads
        // target it while active, and the primary window survives the
        // round trip (a switch is a replace, not a slide, for consumers).
        unsafe { ptec_terminal_feed(term, b"\x1b[?1049h".as_ptr(), 8) };
        assert_eq!(count(term), 0);
        assert_eq!(total(term), 0, "the alt grid has its own (empty) counters");
        unsafe { ptec_terminal_feed(term, b"\x1b[?1049l".as_ptr(), 8) };
        assert_eq!(count(term), cap);
        assert_eq!(total(term), (rows + cap + 3 - (rows - 1)) as u64);

        // ED 3J clears the buffer: both counters reset together, so a
        // delta consumer sees an empty window, never a negative one.
        unsafe { ptec_terminal_feed(term, b"\x1b[3J".as_ptr(), 4) };
        assert_eq!(count(term), 0);
        assert_eq!(total(term), 0);

        assert_eq!(
            unsafe { ptec_terminal_scrollback_total_scrolled(std::ptr::null()) },
            0
        );
        unsafe { ptec_terminal_free(term) };
    }

    /// ARC-063: the exported ABI version must equal the header's
    /// TERM_CORE_ABI_VERSION, so a binary can detect a layout mismatch by
    /// comparing the two. Bumping one side without the other fails here.
    #[test]
    fn abi_version_matches_header_macro() {
        assert_eq!(ptec_terminal_abi_version(), TERM_CORE_ABI_VERSION);
        let header = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/include/terminal_core_layout.h"
        ))
        .expect("header readable");
        assert!(
            header.contains("#define TERM_CORE_ABI_VERSION 10"),
            "header TERM_CORE_ABI_VERSION drifted from ptec_terminal_abi_version()"
        );
    }

    /// ENH-038: the scroll-aware damage surface. One linefeed at the bottom
    /// of a full screen reports delta 1 over the whole screen with only the
    /// cleared row content-dirty, while the positional surface still
    /// reports every row (pre-v5 behavior unchanged). The same contract
    /// holds on the alternate screen — where
    /// `ptec_terminal_scrollback_total_scrolled` stays 0: it is a
    /// window-sync counter, never a scroll-damage source — and under a
    /// DECSTBM region.
    #[test]
    fn scroll_delta_reports_blittable_damage() {
        unsafe {
            let term = ptec_terminal_create(80, 24, 1000);
            let mut fill = Vec::new();
            for i in 0..24 {
                if i > 0 {
                    fill.extend_from_slice(b"\r\n");
                }
                fill.extend_from_slice(format!("row {i:02}").as_bytes());
            }
            ptec_terminal_feed(term, fill.as_ptr(), fill.len() as u32);
            let gen = ptec_terminal_damage_generation(term);
            ptec_terminal_feed(term, b"\n".as_ptr(), 1);

            let mut delta = TermScrollDelta {
                delta: 0,
                top: 0,
                bottom: 0,
                flags: 0,
            };
            assert!(ptec_terminal_scroll_delta_since(term, gen, &mut delta));
            assert_eq!(delta.delta, 1);
            assert_eq!(delta.top, 0);
            assert_eq!(delta.bottom, 23);
            assert_eq!(delta.flags & TERM_SCROLL_FULL_REDRAW, 0);

            let mut ranges = vec![TermRowRange { start: 0, end: 0 }; 8];
            let n = ptec_terminal_content_dirty_ranges_since(term, gen, ranges.as_mut_ptr(), 8);
            assert_eq!(n, 1);
            assert_eq!(ranges[0], TermRowRange { start: 23, end: 23 });

            // Positional damage unchanged: every row of the screen is dirty.
            let n = ptec_terminal_dirty_ranges_since(term, gen, ranges.as_mut_ptr(), 8);
            assert_eq!(n, 1);
            assert_eq!(ranges[0], TermRowRange { start: 0, end: 23 });

            // Alternate screen: the delta is reported although the
            // window-sync counter stays 0.
            ptec_terminal_feed(term, b"\x1b[?1049h\x1b[H".as_ptr(), 11);
            ptec_terminal_feed(term, fill.as_ptr(), fill.len() as u32);
            let gen = ptec_terminal_damage_generation(term);
            ptec_terminal_feed(term, b"\n".as_ptr(), 1);
            assert!(ptec_terminal_scroll_delta_since(term, gen, &mut delta));
            assert_eq!(delta.delta, 1);
            assert_eq!(delta.top, 0);
            assert_eq!(delta.bottom, 23);
            assert_eq!(delta.flags & TERM_SCROLL_FULL_REDRAW, 0);
            assert_eq!(ptec_terminal_scrollback_total_scrolled(term), 0);

            // DECSTBM 2;23: the report carries the region, not the screen.
            ptec_terminal_feed(term, b"\x1b[?1049l\x1b[2;23r\x1b[H".as_ptr(), 17);
            for _ in 0..22 {
                ptec_terminal_feed(term, b"\n".as_ptr(), 1);
            }
            let gen = ptec_terminal_damage_generation(term);
            ptec_terminal_feed(term, b"\n".as_ptr(), 1);
            assert!(ptec_terminal_scroll_delta_since(term, gen, &mut delta));
            assert_eq!(delta.delta, 1);
            assert_eq!(delta.top, 1);
            assert_eq!(delta.bottom, 22);
            assert_eq!(delta.flags & TERM_SCROLL_FULL_REDRAW, 0);
            let n = ptec_terminal_content_dirty_ranges_since(term, gen, ranges.as_mut_ptr(), 8);
            assert_eq!(n, 1);
            assert_eq!(ranges[0], TermRowRange { start: 22, end: 22 });

            ptec_terminal_free(term);
        }
    }

    /// FFI guide, "Window sync": a colour change moves no scrollback counter,
    /// and the full-redraw flag is what reports it.
    #[test]
    fn scroll_delta_reports_full_redraw_after_a_colour_change() {
        unsafe {
            let term = ptec_terminal_create(20, 3, 100);
            let feed = |s: &str| ptec_terminal_feed(term, s.as_ptr(), s.len() as u32);
            let full_redraw = |s: &str| {
                let gen = ptec_terminal_damage_generation(term);
                feed(s);
                let mut delta = TermScrollDelta {
                    delta: 0,
                    top: 0,
                    bottom: 0,
                    flags: 0,
                };
                assert!(ptec_terminal_scroll_delta_since(term, gen, &mut delta));
                delta.flags & TERM_SCROLL_FULL_REDRAW != 0
            };
            feed("\x1b[31mred\x1b[0m\r\n\r\n\r\n\r\n");
            let total = ptec_terminal_scrollback_total_scrolled(term);
            for change in [
                "\x1b]4;1;#00ff00\x1b\\",
                "\x1b]10;#00ff00\x1b\\",
                "\x1b]11;#00ff00\x1b\\",
                "\x1b]104\x1b\\",
                "\x1b]110\x1b\\",
                "\x1b]111\x1b\\",
                "\x1b[#P\x1b]4;1;#0000ff\x1b\\\x1b[#Q",
            ] {
                assert!(full_redraw(change), "{change:?}");
            }
            assert!(full_redraw("\x1b[#P\x1b]4;2;#123456\x1b\\"));
            assert!(full_redraw("\x1b[#Q"), "XTPOPCOLORS");
            assert!(!full_redraw("plain"));
            assert_eq!(ptec_terminal_scrollback_total_scrolled(term), total);
            ptec_terminal_free(term);
        }
    }

    /// ENH-027: every `#define` in terminal_core_layout.h — the hand-written
    /// companion to the cbindgen-generated terminal_core.h — must equal its
    /// Rust source of truth. cbindgen cannot emit these constants, so this
    /// test is what keeps the C side from renumbering silently: change the
    /// Rust value and this fails until the companion is updated (and vice
    /// versa). It also fails on a define that no longer has a Rust
    /// counterpart, so stale macros cannot accumulate.
    #[test]
    fn layout_header_defines_match_rust() {
        use crate::cell::CellBitflags;
        use crate::keyboard::modifiers;
        use crate::keyboard::TermKey;
        use crate::mouse::MouseMode;

        let cb = |f: CellBitflags| f.bits() as u32;
        let mm = |m: MouseMode| m as u32;
        let tk = |k: TermKey| k as u16 as u32;
        let me = |e: crate::mouse::MouseEncoding| e as u32;
        let expected: Vec<(&str, u32)> = vec![
            ("TERM_CORE_ABI_VERSION", TERM_CORE_ABI_VERSION),
            ("TERM_SCROLL_FULL_REDRAW", TERM_SCROLL_FULL_REDRAW),
            ("TERM_CELL_BOLD", cb(CellBitflags::BOLD)),
            ("TERM_CELL_DIM", cb(CellBitflags::DIM)),
            ("TERM_CELL_ITALIC", cb(CellBitflags::ITALIC)),
            ("TERM_CELL_UNDERLINE", cb(CellBitflags::UNDERLINE)),
            ("TERM_CELL_BLINK", cb(CellBitflags::BLINK)),
            ("TERM_CELL_REVERSE", cb(CellBitflags::REVERSE)),
            ("TERM_CELL_HIDDEN", cb(CellBitflags::HIDDEN)),
            ("TERM_CELL_STRIKETHROUGH", cb(CellBitflags::STRIKETHROUGH)),
            ("TERM_CELL_OVERLINE", cb(CellBitflags::OVERLINE)),
            ("TERM_CELL_GUARDED", cb(CellBitflags::GUARDED)),
            ("TERM_CELL_WIDE_CHAR", cb(CellBitflags::WIDE_CHAR)),
            (
                "TERM_CELL_WIDE_CHAR_SPACER",
                cb(CellBitflags::WIDE_CHAR_SPACER),
            ),
            ("TERM_MOUSE_MODE_OFF", mm(MouseMode::Off)),
            ("TERM_MOUSE_MODE_X10", mm(MouseMode::X10)),
            ("TERM_MOUSE_MODE_NORMAL", mm(MouseMode::Normal)),
            ("TERM_MOUSE_MODE_BUTTON", mm(MouseMode::ButtonEvent)),
            ("TERM_MOUSE_MODE_ANY", mm(MouseMode::AnyEvent)),
            (
                "TERM_MOUSE_ENCODING_DEFAULT",
                me(crate::mouse::MouseEncoding::Default),
            ),
            (
                "TERM_MOUSE_ENCODING_UTF8",
                me(crate::mouse::MouseEncoding::Utf8),
            ),
            (
                "TERM_MOUSE_ENCODING_SGR",
                me(crate::mouse::MouseEncoding::Sgr),
            ),
            (
                "TERM_MOUSE_ENCODING_URXVT",
                me(crate::mouse::MouseEncoding::Urxvt),
            ),
            ("TERM_MOD_SHIFT", modifiers::SHIFT as u32),
            ("TERM_MOD_ALT", modifiers::ALT as u32),
            ("TERM_MOD_CTRL", modifiers::CTRL as u32),
            ("TERM_MOD_SUPER", modifiers::SUPER as u32),
            ("TERM_MOD_HYPER", modifiers::HYPER as u32),
            ("TERM_MOD_META", modifiers::META as u32),
            ("TERM_MOD_ALT_RIGHT", modifiers::ALT_RIGHT as u32),
            (
                "TERM_OPTION_MODE_NORMAL",
                crate::keyboard::option_modes::NORMAL as u32,
            ),
            (
                "TERM_OPTION_MODE_META",
                crate::keyboard::option_modes::META as u32,
            ),
            (
                "TERM_OPTION_MODE_ESC",
                crate::keyboard::option_modes::ESC as u32,
            ),
            ("TERM_KEY_UNKNOWN", tk(TermKey::Unknown)),
            ("TERM_KEY_CHAR", tk(TermKey::Char)),
            ("TERM_KEY_TAB", tk(TermKey::Tab)),
            ("TERM_KEY_ENTER", tk(TermKey::Enter)),
            ("TERM_KEY_ESCAPE", tk(TermKey::Escape)),
            ("TERM_KEY_BACKSPACE", tk(TermKey::Backspace)),
            ("TERM_KEY_INSERT", tk(TermKey::Insert)),
            ("TERM_KEY_DELETE", tk(TermKey::Delete)),
            ("TERM_KEY_LEFT", tk(TermKey::Left)),
            ("TERM_KEY_RIGHT", tk(TermKey::Right)),
            ("TERM_KEY_UP", tk(TermKey::Up)),
            ("TERM_KEY_DOWN", tk(TermKey::Down)),
            ("TERM_KEY_PAGE_UP", tk(TermKey::PageUp)),
            ("TERM_KEY_PAGE_DOWN", tk(TermKey::PageDown)),
            ("TERM_KEY_HOME", tk(TermKey::Home)),
            ("TERM_KEY_END", tk(TermKey::End)),
            ("TERM_KEY_F1", tk(TermKey::F1)),
            ("TERM_KEY_F2", tk(TermKey::F2)),
            ("TERM_KEY_F3", tk(TermKey::F3)),
            ("TERM_KEY_F4", tk(TermKey::F4)),
            ("TERM_KEY_F5", tk(TermKey::F5)),
            ("TERM_KEY_F6", tk(TermKey::F6)),
            ("TERM_KEY_F7", tk(TermKey::F7)),
            ("TERM_KEY_F8", tk(TermKey::F8)),
            ("TERM_KEY_F9", tk(TermKey::F9)),
            ("TERM_KEY_F10", tk(TermKey::F10)),
            ("TERM_KEY_F11", tk(TermKey::F11)),
            ("TERM_KEY_F12", tk(TermKey::F12)),
        ];
        let mut expected = expected;
        expected.extend(TERM_EVENT_CODES.iter().map(|&(n, c)| (n, c as u32)));
        expected.extend([
            ("TERM_ATTR_DEFAULT_FG", attr_bits::DEFAULT_FG as u32),
            ("TERM_ATTR_DEFAULT_BG", attr_bits::DEFAULT_BG as u32),
            ("TERM_ATTR_HAS_COMBINING", attr_bits::HAS_COMBINING as u32),
            ("TERM_ATTR_HAS_BORDERS", attr_bits::HAS_BORDERS as u32),
        ]);
        let ul = |s: UnderlineStyle| u32::from(underline_code(s));
        expected.extend([
            ("TERM_UNDERLINE_NONE", ul(UnderlineStyle::None)),
            ("TERM_UNDERLINE_STRAIGHT", ul(UnderlineStyle::Straight)),
            ("TERM_UNDERLINE_DOUBLE", ul(UnderlineStyle::Double)),
            ("TERM_UNDERLINE_CURLY", ul(UnderlineStyle::Curly)),
            ("TERM_UNDERLINE_DOTTED", ul(UnderlineStyle::Dotted)),
            ("TERM_UNDERLINE_DASHED", ul(UnderlineStyle::Dashed)),
        ]);
        // The readback bits must sit above every CellBitflags bit.
        let readback = attr_bits::DEFAULT_FG
            | attr_bits::DEFAULT_BG
            | attr_bits::HAS_COMBINING
            | attr_bits::HAS_BORDERS;
        assert_eq!(CellBitflags::all().bits() & readback, 0);

        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/include/terminal_core_layout.h"
        ))
        .expect("terminal_core_layout.h readable");

        // #define NAME VALUE — values are `0`, `1u`, `1024u`, …
        let mut actual: Vec<(String, u32)> = Vec::new();
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("#define ") {
                let mut parts = rest.split_whitespace();
                if let (Some(name), Some(raw)) = (parts.next(), parts.next()) {
                    if let Ok(v) = raw.trim_end_matches('u').parse::<u32>() {
                        actual.push((name.to_string(), v));
                    }
                }
            }
        }
        assert!(
            !actual.is_empty(),
            "no #defines parsed — terminal_core_layout.h shape changed?"
        );

        for (name, want) in &expected {
            match actual.iter().find(|(n, _)| n == name) {
                Some((_, got)) => assert_eq!(
                    got, want,
                    "{name} in terminal_core_layout.h drifted from Rust"
                ),
                None => panic!("{name} missing from terminal_core_layout.h"),
            }
        }
        for (name, _) in &actual {
            assert!(
                expected.iter().any(|(n, _)| n == name),
                "terminal_core_layout.h defines {name} with no Rust counterpart — stale macro?"
            );
        }
    }

    /// ENH-025: the FFI generation consumer and the built-in default
    /// consumer (`ptec_terminal_dirty_ranges`/`ptec_terminal_mark_clean`) each
    /// observe the same edit, and the default consumer's mark_clean does
    /// not hide damage from the generation consumer.
    #[test]
    fn two_damage_consumers_are_isolated() {
        let term = unsafe { ptec_terminal_create(20, 4, 0) };
        assert!(!term.is_null());
        unsafe {
            ptec_terminal_feed(term, b"hello\r\nworld".as_ptr(), 12);

            // Both consumers observe the edit.
            let gen0 = ptec_terminal_damage_generation(term);
            assert!(gen0 > 0, "feeding must advance the generation");
            assert_eq!(
                ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0),
                1,
                "default consumer sees rows 0-1 coalesced"
            );
            assert_eq!(
                ptec_terminal_dirty_ranges_since(term, gen0, std::ptr::null_mut(), 0),
                0,
                "nothing changed since gen0 was captured"
            );

            ptec_terminal_feed(term, b"!".as_ptr(), 1);

            let cap = ptec_terminal_dirty_ranges_since(term, gen0, std::ptr::null_mut(), 0);
            assert_eq!(cap, 1, "generation consumer sees only row 1");
            let mut since = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
            assert_eq!(
                ptec_terminal_dirty_ranges_since(term, gen0, since.as_mut_ptr(), cap),
                cap
            );
            assert_eq!(since[0], TermRowRange { start: 1, end: 1 });
            assert_eq!(
                ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0),
                1,
                "default consumer also sees row 1"
            );

            // The default consumer repaints; the generation consumer's
            // window is untouched.
            ptec_terminal_mark_clean(term);
            assert_eq!(
                ptec_terminal_dirty_ranges(term, std::ptr::null_mut(), 0),
                0,
                "mark_clean advances the default consumer"
            );
            assert_eq!(
                ptec_terminal_dirty_ranges_since(term, gen0, std::ptr::null_mut(), 0),
                1,
                "mark_clean must not hide damage from the generation consumer"
            );

            // A fresh generation window starts empty.
            let gen1 = ptec_terminal_damage_generation(term);
            assert!(gen1 > gen0);
            assert_eq!(
                ptec_terminal_dirty_ranges_since(term, gen1, std::ptr::null_mut(), 0),
                0
            );

            // A screen switch dirties every row of the new grid for any
            // consumer holding an older generation.
            let bytes = b"\x1b[?1049h";
            ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32);
            let cap = ptec_terminal_dirty_ranges_since(term, gen1, std::ptr::null_mut(), 0);
            let mut switched = vec![TermRowRange { start: 0, end: 0 }; cap as usize];
            assert_eq!(
                ptec_terminal_dirty_ranges_since(term, gen1, switched.as_mut_ptr(), cap),
                cap
            );
            assert_eq!(switched[0], TermRowRange { start: 0, end: 3 });

            ptec_terminal_free(term);
        }
    }

    /// ENH-026: `for_each_dirty_range` coalesces runs in place (no Vec)
    /// and must match the reference algorithm over `get_dirty_rows()`
    /// for every shape a renderer can meet.
    #[test]
    fn for_each_dirty_range_matches_reference() {
        // (rows, marked ranges): empty, a single row, a run crossing the
        // 64-row boundary, two separate runs, and every row at once.
        let cases: [(usize, &[(usize, usize)]); 5] = [
            (24, &[]),
            (24, &[(7, 7)]),
            (200, &[(62, 66)]),
            (24, &[(3, 5), (10, 12)]),
            (200, &[(0, 199)]),
        ];
        for (rows, marks) in cases {
            let mut term = Terminal::with_scrollback(10, rows, 0);
            for &(top, bottom) in marks {
                (top..=bottom).for_each(|row| term.mark_row_dirty(row));
            }
            let mut runs = Vec::new();
            term.for_each_dirty_range(|start, end| runs.push(TermRowRange { start, end }));
            let reference = coalesce_row_ranges(term.get_dirty_rows().into_iter());
            assert_eq!(runs, reference, "rows={rows} marks={marks:?}");
        }
    }

    /// SEC-117: the string length fields must always equal `strlen` of
    /// the NUL-terminated C string they accompany — an interior NUL is
    /// replaced (U+FFFD), never silently truncated while the length
    /// still names the source bytes.
    #[test]
    fn string_lengths_equal_strlen() {
        let (ptr, len) = to_c_string("a\0b");
        let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes().to_vec();
        drop(unsafe { CString::from_raw(ptr) });
        assert_eq!(bytes.len() as u32, len, "len == strlen");
        assert_eq!(
            bytes,
            b"a\xEF\xBF\xBDb".to_vec(),
            "NUL replaced, not dropped"
        );

        // End to end: OSC 7 carrying %00 is rejected at the source, so
        // the snapshot's cwd is absent — never a truncated string with a
        // stale length (the audit's cwd_len 4003 / strlen 0 shape).
        let mut term = Terminal::with_scrollback(10, 5, 100);
        term.process(b"\x1b]2;hello\x07");
        term.process(b"\x1b]7;file:///tmp/a%00b\x07");
        let state = SharedState::from_terminal(&term);
        assert!(state.cwd.is_null(), "decoded-NUL cwd is rejected upstream");
        assert_eq!(state.cwd_len, 0);
        let title = unsafe { CStr::from_ptr(state.title) };
        assert_eq!(title.to_bytes().len() as u32, state.title_len);
        assert_eq!(title.to_bytes(), b"hello");
        drop(state); // Drop frees title/cwd/cells
    }

    /// QA-215: `cell_count` is the length of the allocation `cells` points
    /// to, so the last cell is readable and `ptec_terminal_free_state` rebuilds
    /// exactly that slice.
    #[test]
    fn shared_state_cell_count_matches_grid() {
        let term = unsafe { ptec_terminal_create(7, 3, 10) };
        assert!(!term.is_null());
        unsafe { ptec_terminal_feed(term, b"\x1b[3;7HZ".as_ptr(), 7) };
        let state = unsafe { ptec_terminal_get_state(term) };
        assert!(!state.is_null());
        let s = unsafe { &*state };
        assert_eq!(s.cell_count, 21);
        let cells = unsafe { std::slice::from_raw_parts(s.cells, s.cell_count as usize) };
        let last = &cells[20];
        assert_eq!(&last.text[..last.text_len as usize], b"Z");
        unsafe { ptec_terminal_free_state(state) };
        unsafe { ptec_terminal_free(term) };
    }

    /// QA-151: an arbitrary uint16_t in `TermKeyEvent.key` — a value C or
    /// Swift is free to write — encodes to nothing instead of being
    /// undefined behavior. key=2 is not a discriminant, 57388 sits between
    /// the F-keys and Insert, 0xFFFF is the extreme.
    #[test]
    fn encode_key_rejects_invalid_discriminants_without_ub() {
        let term = unsafe { ptec_terminal_create(20, 5, 100) };
        assert!(!term.is_null());
        let mut out = [0u8; 16];
        for raw in [2u16, 57388, 0xFFFF] {
            let ev = crate::keyboard::TermKeyEvent {
                key: raw,
                modifiers: 0,
                _pad: 0,
                codepoint: 0,
            };
            let n =
                unsafe { ptec_terminal_encode_key(term, &ev, out.as_mut_ptr(), out.len() as u32) };
            assert_eq!(n, 0, "raw key {raw} has no encoding");
        }
        // A real key still encodes through the same path.
        let ev = crate::keyboard::TermKeyEvent::functional(crate::keyboard::TermKey::Up, 0);
        let n = unsafe { ptec_terminal_encode_key(term, &ev, out.as_mut_ptr(), out.len() as u32) };
        assert_eq!(&out[..n as usize], b"\x1b[A");
        unsafe { ptec_terminal_free(term) };
    }

    /// What an observer test callback recorded: (kind, payload bytes) from
    /// `on_event_v2`, and the text from `on_event`.
    #[derive(Default)]
    struct Recorded {
        v2: Vec<(u16, Vec<u8>)>,
        text: Vec<Vec<u8>>,
    }

    unsafe extern "C" fn record_v2(user_data: *mut std::ffi::c_void, ev: *const TermEvent) {
        let rec = unsafe { &mut *(user_data as *mut Recorded) };
        let ev = unsafe { &*ev };
        let bytes = unsafe { std::slice::from_raw_parts(ev.payload, ev.payload_len as usize) };
        assert_eq!(ev._pad, 0);
        rec.v2.push((ev.kind, bytes.to_vec()));
    }

    unsafe extern "C" fn record_text(user_data: *mut std::ffi::c_void, text: *const c_char) {
        let rec = unsafe { &mut *(user_data as *mut Recorded) };
        rec.text
            .push(unsafe { CStr::from_ptr(text) }.to_bytes().to_vec());
    }

    fn vtable_for(rec: &mut Recorded, text: bool, v2: bool) -> TerminalObserverVtable {
        TerminalObserverVtable {
            on_zone_event: None,
            on_command_event: None,
            on_environment_event: None,
            on_screen_event: None,
            on_event: if text { Some(record_text) } else { None },
            on_event_v2: if v2 { Some(record_v2) } else { None },
            user_data: rec as *mut Recorded as *mut std::ffi::c_void,
        }
    }

    /// ARC-114: `on_event_v2` delivers a `TERM_EVENT_*` kind and a JSON
    /// payload whose keys match the Python event dicts, once per event.
    #[test]
    fn event_v2_carries_kind_and_json_payload() {
        let mut rec = Recorded::default();
        let term = unsafe { ptec_terminal_create(20, 4, 10) };
        let id = unsafe { ptec_terminal_add_observer(term, vtable_for(&mut rec, false, true)) };
        assert_ne!(id, 0);

        let seq = b"\x1b]0;hello\x07\x07";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };

        let title = rec
            .v2
            .iter()
            .find(|(k, _)| *k == event_kind_code(&TerminalEventKind::TitleChanged))
            .expect("TitleChanged delivered");
        let json: serde_json::Value = serde_json::from_slice(&title.1).expect("payload is JSON");
        assert_eq!(json["type"], "title_changed");
        assert_eq!(json["title"], "hello");

        let bell = rec
            .v2
            .iter()
            .find(|(k, _)| *k == event_kind_code(&TerminalEventKind::BellRang))
            .expect("BellRang delivered");
        let json: serde_json::Value = serde_json::from_slice(&bell.1).expect("payload is JSON");
        assert_eq!(json["type"], "bell");
        assert!(json["bell_type"].is_string(), "bell_type rides the payload");

        // Exactly one v2 delivery per dispatched event (not one per slot).
        let before = rec.v2.len();
        unsafe { ptec_terminal_feed(term, b"\x07".as_ptr(), 1) };
        assert_eq!(rec.v2.len(), before + 1);

        assert!(unsafe { ptec_terminal_remove_observer(term, id) });
        unsafe { ptec_terminal_free(term) };
    }

    /// ARC-114: text that contains a NUL reaches both channels. The old
    /// `CString::new` path silently dropped such an event from every text
    /// slot; v2 carries it length-delimited (JSON-escaped), and the text
    /// slots carry it with U+FFFD.
    #[test]
    fn event_with_nul_is_delivered_on_both_channels() {
        let mut rec = Recorded::default();
        let observer = FfiObserver::new(vtable_for(&mut rec, true, true));
        let event = TerminalEvent::TitleChanged("a\0b".to_string());
        crate::observer::TerminalObserver::on_event(&observer, &event);

        assert_eq!(rec.text.len(), 1, "text slot no longer drops NUL events");
        assert!(!rec.text[0].contains(&0), "C string has no interior NUL");
        assert_eq!(rec.v2.len(), 1);
        let json: serde_json::Value = serde_json::from_slice(&rec.v2[0].1).expect("JSON");
        assert_eq!(json["title"], "a\u{0}b", "v2 carries the NUL intact");
        assert_eq!(
            rec.v2[0].0,
            event_kind_code(&TerminalEventKind::TitleChanged)
        );
    }

    /// ARC-114: unset optional fields are present as JSON null, and integer
    /// fields are JSON numbers (the Python dict value types).
    #[test]
    fn event_v2_payload_keeps_nulls_and_numbers() {
        let payload = event_payload_json(&TerminalEvent::HyperlinkAdded {
            url: "https://example.com".to_string(),
            row: 1,
            col: 2,
            id: None,
        });
        let json: serde_json::Value = serde_json::from_slice(&payload).expect("JSON");
        assert!(json["id"].is_null());
        assert_eq!(json["row"], 1);
        assert_eq!(json["col"], 2);
    }

    fn read_cell(term: *const Terminal, row: u32, col: u32) -> SharedCell {
        let mut buf = vec![SharedCell::blank(); 1];
        let n = unsafe { ptec_terminal_read_row(term, row, col, buf.as_mut_ptr(), 1) };
        assert_eq!(n, 1);
        buf.remove(0)
    }

    #[test]
    fn read_row_flags_cells_with_borders() {
        let mut term = Terminal::new(8, 4);
        term.set_cell_borders(true);
        term.process(b"\x1b[2;3H\x1bP1+bcell-border;set;67;16;fg;0;1;1;2\x1b\\");

        assert_eq!(
            read_cell(&term, 1, 2).attrs & attr_bits::HAS_BORDERS,
            attr_bits::HAS_BORDERS
        );
        assert_eq!(read_cell(&term, 1, 4).attrs & attr_bits::HAS_BORDERS, 0);
    }

    /// A rounded joint on an otherwise blank cell draws nothing, so it must
    /// not raise `TERM_ATTR_HAS_BORDERS`.
    #[test]
    fn read_row_does_not_flag_joint_only_borders() {
        let mut term = Terminal::new(8, 4);
        term.set_cell_borders(true);
        term.process(b"\x1bP1+bcell-border;round;1;1;1\x1b\\");

        assert_ne!(term.active_grid().get(0, 0).unwrap().border_id(), 0);
        assert_eq!(read_cell(&term, 0, 0).attrs & attr_bits::HAS_BORDERS, 0);
    }

    /// The mask buffer is one `u16` per cell: `ptec_terminal_read_row_border_masks`
    /// writes `size_of::<u16>()` bytes per element, which the header's
    /// `sizeof(uint16_t)` assert pins on the C side.
    #[test]
    fn border_mask_element_layout_matches_header() {
        assert_eq!(size_of::<u16>(), 2);
        assert_eq!(align_of::<u16>(), 2);
        assert_eq!(attr_bits::HAS_BORDERS, 1 << 15);
        assert_eq!(
            attr_bits::DEFAULT_FG
                | attr_bits::DEFAULT_BG
                | attr_bits::HAS_COMBINING
                | attr_bits::HAS_BORDERS,
            0xF000,
            "every readback bit 12-15 is assigned exactly once"
        );
    }

    #[test]
    fn read_row_border_masks_match_active_grid() {
        let mut term = Terminal::new(8, 4);
        term.set_cell_borders(true);
        term.process(b"\x1b[2;3H\x1bP1+bcell-border;set;67;16;fg;0;1;1;2\x1b\\");

        let mut masks = [u16::MAX; 5];
        let read = |row, col, out, cap| unsafe {
            ptec_terminal_read_row_border_masks(&term, row, col, out, cap)
        };
        assert_eq!(read(1, 1, std::ptr::null_mut(), 0), 7);
        assert_eq!(read(1, 1, masks.as_mut_ptr(), 4), 4);
        assert_eq!(masks, [0, 67, 67, 0, u16::MAX]);
        assert_eq!(read(4, 0, std::ptr::null_mut(), 0), 0);
        assert_eq!(read(4, 0, masks.as_mut_ptr(), 5), 0);
        assert_eq!(read(1, 8, masks.as_mut_ptr(), 5), 0);
        assert_eq!(read(1, 0, masks.as_mut_ptr(), 0), 0);
        assert_eq!(masks, [0, 67, 67, 0, u16::MAX]);

        term.process(b"\x1b[?1049h");
        assert_eq!(
            unsafe { ptec_terminal_read_row_border_masks(&term, 1, 1, masks.as_mut_ptr(), 4) },
            4,
        );
        assert_eq!(masks, [0, 0, 0, 0, u16::MAX]);
    }

    /// ARC-101 audit probe, replayed through the C entry points: after
    /// `OSC 4;1;rgb:00/00/ff`, SGR 31 reads back as the new palette color
    /// (it read (128,0,0) on ABI 3), and default cells carry the default
    /// bits with the OSC 10/11 colors.
    #[test]
    fn read_row_follows_palette_and_defaults() {
        let term = unsafe { ptec_terminal_create(20, 4, 10) };
        let seq = b"\x1b]4;1;rgb:00/00/ff\x07\x1b[31mR\x1b[0mD\x1b[1;31mB";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };

        let red = read_cell(term, 0, 0);
        assert_eq!((red.fg_r, red.fg_g, red.fg_b), (0, 0, 255));
        assert_eq!(red.attrs & attr_bits::DEFAULT_FG, 0);
        assert_ne!(red.attrs & attr_bits::DEFAULT_BG, 0);

        let plain = read_cell(term, 0, 1);
        assert_ne!(plain.attrs & attr_bits::DEFAULT_FG, 0);
        // The default fg is Named(White) out of the box: the live palette's
        // slot 7, not Color::to_rgb's fixed (192,192,192).
        let t = unsafe { &*term };
        assert_eq!(
            (plain.fg_r, plain.fg_g, plain.fg_b),
            t.resolve_color(&t.default_fg())
        );
        assert_eq!(
            (plain.fg_r, plain.fg_g, plain.fg_b),
            t.get_ansi_palette()[7].to_rgb()
        );

        // Bold brightening: bold SGR 31 → palette slot 9.
        let bold = read_cell(term, 0, 2);
        let slot9 = unsafe { &*term }.get_ansi_palette()[9].to_rgb();
        assert_eq!((bold.fg_r, bold.fg_g, bold.fg_b), slot9);

        let seq = b"\x1b]10;rgb:11/22/33\x07\x1b]11;rgb:44/55/66\x07";
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };
        let blank = read_cell(term, 3, 5);
        assert_eq!((blank.fg_r, blank.fg_g, blank.fg_b), (0x11, 0x22, 0x33));
        assert_eq!((blank.bg_r, blank.bg_g, blank.bg_b), (0x44, 0x55, 0x66));
        assert_ne!(blank.attrs & attr_bits::DEFAULT_FG, 0);
        assert_ne!(blank.attrs & attr_bits::DEFAULT_BG, 0);

        // The snapshot resolves the same way as the pinned readback.
        let state = unsafe { ptec_terminal_get_state(term) };
        let s = unsafe { &*state };
        let cells = unsafe { std::slice::from_raw_parts(s.cells, s.cell_count as usize) };
        assert_eq!(cells[0], read_cell(term, 0, 0));
        assert_eq!(cells[3 * 20 + 5], blank);
        unsafe { ptec_terminal_free_state(state) };
        unsafe { ptec_terminal_free(term) };
    }

    /// ARC-101 audit probe: `x` + U+0301 kept only `x`. The base char stays
    /// in `text`, `TERM_ATTR_HAS_COMBINING` flags the cell, and
    /// `ptec_terminal_read_cell_grapheme` returns the whole cluster with the
    /// cap/return-total protocol.
    #[test]
    fn read_cell_grapheme_returns_full_cluster() {
        let term = unsafe { ptec_terminal_create(10, 3, 0) };
        let seq = "x\u{301}y".as_bytes();
        unsafe { ptec_terminal_feed(term, seq.as_ptr(), seq.len() as u32) };

        let x = read_cell(term, 0, 0);
        assert_eq!(&x.text[..x.text_len as usize], b"x");
        assert_ne!(x.attrs & attr_bits::HAS_COMBINING, 0);
        let y = read_cell(term, 0, 1);
        assert_eq!(y.attrs & attr_bits::HAS_COMBINING, 0);

        let want = "x\u{301}".as_bytes();
        let total =
            unsafe { ptec_terminal_read_cell_grapheme(term, 0, 0, std::ptr::null_mut(), 0) };
        assert_eq!(total as usize, want.len());
        let mut buf = [0u8; 8];
        let n = unsafe { ptec_terminal_read_cell_grapheme(term, 0, 0, buf.as_mut_ptr(), 8) };
        assert_eq!(&buf[..n as usize], want);

        // A short buffer gets a prefix and the full total back.
        let mut short = [0u8; 2];
        let n = unsafe { ptec_terminal_read_cell_grapheme(term, 0, 0, short.as_mut_ptr(), 2) };
        assert_eq!(n as usize, want.len());
        assert_eq!(&short, &want[..2]);

        // A plain cell's cluster is its base char; off-grid is 0.
        let n = unsafe { ptec_terminal_read_cell_grapheme(term, 0, 1, buf.as_mut_ptr(), 8) };
        assert_eq!(&buf[..n as usize], b"y");
        assert_eq!(
            unsafe { ptec_terminal_read_cell_grapheme(term, 9, 0, buf.as_mut_ptr(), 8) },
            0
        );
        assert_eq!(
            unsafe {
                ptec_terminal_read_cell_grapheme(std::ptr::null(), 0, 0, buf.as_mut_ptr(), 8)
            },
            0
        );
        unsafe { ptec_terminal_free(term) };
    }

    /// The `TERM_EVENT_*` codes are exactly 1..=26 with no gaps or
    /// duplicates, so a new `TerminalEventKind` must take the next code.
    #[test]
    fn term_event_codes_are_dense_and_unique() {
        let mut codes: Vec<u16> = TERM_EVENT_CODES.iter().map(|&(_, c)| c).collect();
        codes.sort_unstable();
        let want: Vec<u16> = (1..=TERM_EVENT_CODES.len() as u16).collect();
        assert_eq!(codes, want);
    }
}

#[cfg(test)]
mod embedder_surface_tests {
    use super::*;

    fn feed(term: &mut Terminal, bytes: &[u8]) {
        term.process(bytes);
    }

    /// RC-043: a C host can turn on cell borders and cwd tracking.
    #[test]
    fn borders_and_cwd_can_be_enabled() {
        let mut term = Terminal::new(20, 4);
        // SAFETY: `term` is a live, exclusively borrowed `Terminal`.
        unsafe {
            ptec_terminal_set_cell_borders(&mut term, true);
            ptec_terminal_set_accept_osc7(&mut term, true);
        }
        feed(
            &mut term,
            b"\x1bP1+bcell-border;set;3;16;fg;0;0;1;4\x1b\\\x1b]7;file:///tmp/x\x1b\\",
        );
        let mut mask = [0u16; 1];
        // SAFETY: `mask` is valid for one write.
        unsafe { ptec_terminal_read_row_border_masks(&term, 0, 0, mask.as_mut_ptr(), 1) };
        assert_ne!(mask[0], 0);
        assert_eq!(term.current_directory(), Some("/tmp/x"));
    }

    /// RC-047: narrowing the screen keeps long scrollback lines readable.
    #[test]
    fn narrowed_scrollback_lines_stay_readable() {
        let mut term = Terminal::new(20, 2);
        feed(&mut term, b"0123456789ABCDEFGHIJ\r\n\r\n\r\n");
        term.resize(10, 2);
        // SAFETY: a NULL `out` is the sizing call.
        let size =
            unsafe { ptec_terminal_read_scrollback_row(&term, 0, 10, std::ptr::null_mut(), 0) };
        assert_eq!(size, 10);
    }

    /// RC-040: C has no call that drains events, so none may queue up.
    #[test]
    fn feed_and_resize_leave_no_queued_events() {
        let mut term = Terminal::new(20, 4);
        let title = b"\x1b]0;title\x07\x07";
        // SAFETY: `term` is live and exclusively borrowed; `title` is valid
        // for its length.
        unsafe {
            ptec_terminal_feed(&mut term, title.as_ptr(), title.len() as u32);
            ptec_terminal_resize(&mut term, 30, 5);
        }
        assert!(term.poll_events().is_empty());
    }

    fn drain(term: &mut Terminal, cap: usize) -> (u32, Vec<u8>) {
        let mut out = vec![0u8; cap];
        // SAFETY: `term` is live; `out` is valid for `cap` writes.
        let total = unsafe { ptec_terminal_drain_responses(term, out.as_mut_ptr(), cap as u32) };
        (total, out)
    }

    #[test]
    fn drain_responses_returns_a_da1_reply_once() {
        let mut term = Terminal::new(20, 4);
        feed(&mut term, b"\x1b[c");
        // SAFETY: NULL with cap 0 is the sizing call.
        let total = unsafe { ptec_terminal_drain_responses(&mut term, std::ptr::null_mut(), 0) };
        assert!(total > 0);
        let (got, out) = drain(&mut term, 64);
        assert_eq!(got, total);
        assert!(out.starts_with(b"\x1b[?"));
        assert_eq!(out[total as usize - 1], b'c');
        assert_eq!(drain(&mut term, 64).0, 0);
    }

    #[test]
    fn a_small_drain_buffer_loses_no_reply_bytes() {
        let mut term = Terminal::new(20, 4);
        feed(&mut term, b"\x1b[6n");
        let (total, out) = drain(&mut term, 3);
        assert_eq!(out, [0, 0, 0], "a short buffer is left untouched");
        let (got, out) = drain(&mut term, total as usize);
        assert_eq!((got, &out[..]), (total, &b"\x1b[1;1R"[..]));
    }

    unsafe extern "C" fn record_notice(user_data: *mut std::ffi::c_void, ev: *const TermEvent) {
        // SAFETY: the test passes a live `Vec` and the library a live event.
        let (seen, ev) = unsafe { (&mut *user_data.cast::<Vec<(u16, String)>>(), &*ev) };
        // SAFETY: the payload is valid for `payload_len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(ev.payload, ev.payload_len as usize) };
        seen.push((ev.kind, String::from_utf8_lossy(bytes).into_owned()));
    }

    #[test]
    fn observers_hear_notifications_and_clipboard_writes() {
        let mut term = Terminal::new(20, 4);
        let mut seen: Vec<(u16, String)> = Vec::new();
        let vtable = TerminalObserverVtable {
            on_zone_event: None,
            on_command_event: None,
            on_environment_event: None,
            on_screen_event: None,
            on_event: None,
            on_event_v2: Some(record_notice),
            user_data: std::ptr::from_mut(&mut seen).cast(),
        };
        // SAFETY: `term` and `seen` outlive the registration's use.
        unsafe { ptec_terminal_add_observer(&mut term, vtable) };
        // Longer than the clipboard sync log keeps, so the event must not
        // come from that log.
        let text = "x".repeat(6000);
        let b64 = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(&text)
        };
        let input = format!("\x1b]9;build done\x07\x1b]52;c;{b64}\x07");
        for _ in 0..2 {
            seen.clear();
            // SAFETY: `input` is valid for its length.
            unsafe { ptec_terminal_feed(&mut term, input.as_ptr(), input.len() as u32) };
            let kinds: Vec<u16> = seen.iter().map(|(kind, _)| *kind).collect();
            assert_eq!(kinds, [EVENT_NOTIFICATION, EVENT_CLIPBOARD_WRITE]);
            assert!(seen[0].1.contains("\"message\":\"build done\""));
            assert!(seen[1].1.contains(&text), "the whole text arrives");
        }
        seen.clear();
        // SAFETY: the bytes are valid for their length.
        unsafe { ptec_terminal_feed(&mut term, b"plain".as_ptr(), 5) };
        assert!(seen.is_empty(), "an old write is not reported again");
    }

    #[test]
    fn create_and_resize_refuse_sizes_above_the_maximum() {
        // SAFETY: the call takes no pointers; a non-null result is freed.
        unsafe {
            for (cols, rows) in [(u32::MAX, 1), (1, 65536), (2001, 2000), (0, 1)] {
                assert!(
                    ptec_terminal_create(cols, rows, 0).is_null(),
                    "{cols}x{rows}"
                );
            }
            let term = ptec_terminal_create(65535, 1, 0);
            assert!(!term.is_null());
            ptec_terminal_free(term);
        }
        let mut term = Terminal::new(20, 4);
        for (cols, rows) in [(u32::MAX, 1), (1, u32::MAX), (2001, 2000), (0, 1)] {
            // SAFETY: `term` is live and exclusively borrowed.
            unsafe { ptec_terminal_resize(&mut term, cols, rows) };
            assert_eq!(term.size(), (20, 4), "{cols}x{rows}");
        }
    }

    #[test]
    fn a_scrollback_cell_reads_back_its_whole_cluster() {
        let mut term = Terminal::new(8, 2);
        feed(&mut term, "e\u{301}x\r\n2\r\n3\r\n".as_bytes());
        let read = |term: &Terminal, line, col, cap: u32| {
            let mut out = [0u8; 16];
            // SAFETY: `out` holds at least `cap` bytes.
            let total = unsafe {
                ptec_terminal_read_scrollback_cell_grapheme(term, line, col, out.as_mut_ptr(), cap)
            };
            (total, out[..(total.min(cap) as usize)].to_vec())
        };
        assert_eq!(read(&term, 0, 0, 16), (3, "e\u{301}".into()));
        assert_eq!(read(&term, 0, 0, 2), (3, vec![b'e', 0xcc]));
        assert_eq!(read(&term, 0, 1, 16), (1, b"x".to_vec()));
        assert_eq!(read(&term, 0, 7, 16), (1, b" ".to_vec()));
        assert_eq!(read(&term, 0, 8, 16).0, 0);
        assert_eq!(read(&term, 99, 0, 16).0, 0);
    }

    #[test]
    fn a_ris_inside_a_feed_reaches_a_c_observer() {
        let mut term = Terminal::new(20, 4);
        let mut seen: Vec<(u16, String)> = Vec::new();
        let vtable = TerminalObserverVtable {
            on_zone_event: None,
            on_command_event: None,
            on_environment_event: None,
            on_screen_event: None,
            on_event: None,
            on_event_v2: Some(record_notice),
            user_data: std::ptr::from_mut(&mut seen).cast(),
        };
        // SAFETY: `term` and `seen` outlive the registration's use.
        unsafe { ptec_terminal_add_observer(&mut term, vtable) };
        let input = b"a\r\nb\x1bcafter";
        // SAFETY: `input` is valid for its length.
        unsafe { ptec_terminal_feed(&mut term, input.as_ptr(), input.len() as u32) };
        assert!(seen.iter().any(|(kind, payload)| {
            *kind == event_kind_code(&TerminalEventKind::ScreenCleared)
                && payload.contains("\"include_scrollback\"")
        }));
    }

    /// RC-131: the alternate screen reports no scrollback.
    #[test]
    fn alternate_screen_snapshot_has_no_scrollback() {
        let mut term = Terminal::new(20, 2);
        feed(&mut term, b"a\r\nb\r\nc\r\nd\x1b[?1049h");
        let state = SharedState::from_terminal(&term);
        assert_eq!((state.scrollback_lines, state.total_lines), (0, 2));
    }
}

#[cfg(test)]
mod host_report_tests {
    use super::*;

    fn ask(term: *mut Terminal, bytes: &[u8]) -> String {
        let mut out = [0u8; 256];
        // SAFETY: `term` is live; `bytes` and `out` are valid for their lengths.
        let n = unsafe {
            ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32);
            ptec_terminal_drain_responses(term, out.as_mut_ptr(), out.len() as u32)
        };
        String::from_utf8_lossy(&out[..n as usize]).into_owned()
    }

    const SIZES: &[u8] = b"\x1b[14t\x1b[16t";
    const COLORS: &[u8] = b"\x1b]10;?\x07\x1b]11;?\x07";
    const HOST_COLORS: &str = "\x1b]10;rgb:1111/2222/3333\x1b\\\x1b]11;rgb:ffff/eeee/dddd\x1b\\";

    #[test]
    fn pixel_size_and_default_colors_answer_queries() {
        let mut term = Terminal::new(80, 24);
        let term: *mut Terminal = &mut term;
        // SAFETY: `term` is live; NULL is a documented no-op.
        unsafe {
            ptec_terminal_set_pixel_size(std::ptr::null_mut(), 1, 1);
            ptec_terminal_set_default_colors(std::ptr::null_mut(), 0, 0);
            ptec_terminal_set_pixel_size(term, 1280, 768);
            ptec_terminal_set_pixel_size(term, 0, 500);
            ptec_terminal_set_pixel_size(term, 500, 0);
            ptec_terminal_set_default_colors(term, 0x112233, 0xffeedd);
        }
        assert_eq!(ask(term, SIZES), "\x1b[4;768;1280t\x1b[6;32;16t");
        assert_eq!(ask(term, COLORS), HOST_COLORS);

        // A resize keeps the cell size.
        // SAFETY: `term` is live.
        unsafe { ptec_terminal_resize(term, 100, 30) };
        assert_eq!(ask(term, SIZES), "\x1b[4;960;1600t\x1b[6;32;16t");

        // A program's own colour holds against the host's until OSC 111.
        ask(term, b"\x1b]11;#102030\x07");
        // SAFETY: `term` is live.
        unsafe { ptec_terminal_set_default_colors(term, 0x112233, 0xffeedd) };
        assert_eq!(
            ask(term, b"\x1b]11;?\x07"),
            "\x1b]11;rgb:1010/2020/3030\x1b\\"
        );
        ask(term, b"\x1b]110\x07\x1b]111\x07");
        assert_eq!(ask(term, COLORS), HOST_COLORS);

        ask(term, b"\x1bc");
        assert_eq!(ask(term, SIZES), "\x1b[4;960;1600t\x1b[6;32;16t");
        assert_eq!(ask(term, COLORS), HOST_COLORS);
    }

    #[test]
    fn an_unclosed_synchronized_update_is_released_by_the_host() {
        let row = |term: *const Terminal| {
            let mut cells: Vec<SharedCell> = Vec::with_capacity(20);
            // SAFETY: `cells` has room for the 20 cells asked for, and the call
            // initialises the `n` it returns.
            unsafe {
                let n = ptec_terminal_read_row(term, 0, 0, cells.as_mut_ptr(), 20);
                cells.set_len(n as usize);
            }
            let text: String = cells
                .iter()
                .map(|c| String::from_utf8_lossy(&c.text[..c.text_len as usize]).into_owned())
                .collect();
            text.trim_end().to_string()
        };
        let feed = |term: *mut Terminal, bytes: &[u8]| {
            // SAFETY: `term` is live; `bytes` is valid for its length.
            unsafe { ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32) };
        };

        let mut term = Terminal::new(20, 4);
        let term: *mut Terminal = &mut term;
        feed(term, b"one");
        feed(term, b"\x1b[?2026h two");
        assert_eq!(row(term), "one");
        // timing: the wait is the contract; the hold ends by age, on the next feed.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        // SAFETY: a NULL pointer returns at once.
        unsafe { ptec_terminal_feed(term, std::ptr::null(), 0) };
        assert_eq!(row(term), "one", "a NULL feed releases nothing");
        feed(term, b"");
        assert_eq!(row(term), "one two");

        // The end marker releases without the wait.
        feed(term, b"\x1b[?2026h three");
        feed(term, b"\x1b[?2026l");
        assert_eq!(row(term), "one two three");
    }
}

#[cfg(test)]
mod host_control_tests {
    use super::*;

    #[test]
    fn security_controls_are_opt_in_and_reach_the_terminal() {
        let mut term = Terminal::new(20, 4);
        assert!(!term.disable_insecure_sequences());
        assert_eq!(term.allow_file_media(), FileMediaMode::TempOnly);
        let term: *mut Terminal = &mut term;
        // SAFETY: `term` is live; NULL is a documented no-op.
        unsafe {
            ptec_terminal_set_disable_insecure_sequences(std::ptr::null_mut(), true);
            ptec_terminal_set_allow_file_media(std::ptr::null_mut(), false);
            ptec_terminal_set_disable_insecure_sequences(term, true);
            ptec_terminal_set_allow_file_media(term, false);
            assert!((*term).disable_insecure_sequences());
            assert_eq!((*term).allow_file_media(), FileMediaMode::Off);
            // A program's reset keeps the host's policy.
            ptec_terminal_feed(term, b"\x1bc".as_ptr(), 2);
            assert!((*term).disable_insecure_sequences());
            assert_eq!((*term).allow_file_media(), FileMediaMode::Off);
            ptec_terminal_set_disable_insecure_sequences(term, false);
            ptec_terminal_set_allow_file_media(term, true);
            assert!(!(*term).disable_insecure_sequences());
            assert_eq!((*term).allow_file_media(), FileMediaMode::TempOnly);
        }
    }

    #[test]
    fn a_host_palette_colour_survives_a_programs_reset() {
        let mut term = Terminal::new(20, 4);
        let term: *mut Terminal = &mut term;
        let red = |term: *mut Terminal| {
            let feed = b"\r\x1b[31mx\x1b[m";
            let mut cell = SharedCell::blank();
            // SAFETY: `term` is live; `feed` and `cell` are valid for their lengths.
            unsafe {
                ptec_terminal_feed(term, feed.as_ptr(), feed.len() as u32);
                ptec_terminal_read_row(term, 0, 0, &mut cell, 1);
            }
            (cell.fg_r, cell.fg_g, cell.fg_b)
        };
        let feed = |bytes: &[u8]| {
            // SAFETY: `term` is live; `bytes` is valid for its length.
            unsafe { ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32) };
        };
        let before = red(term);
        // SAFETY: `term` is live; NULL and an index above 15 are no-ops.
        unsafe {
            ptec_terminal_set_palette_color(std::ptr::null_mut(), 1, 0);
            ptec_terminal_set_palette_color(term, 16, 0x010203);
        }
        assert_eq!(red(term), before);
        // SAFETY: `term` is live.
        unsafe { ptec_terminal_set_palette_color(term, 1, 0x010203) };
        assert_eq!(red(term), (1, 2, 3));
        feed(b"\x1b]4;1;#0a0b0c\x07");
        assert_eq!(red(term), (10, 11, 12));
        feed(b"\x1b]104\x07");
        assert_eq!(red(term), (1, 2, 3));
        feed(b"\x1bc");
        assert_eq!(red(term), (1, 2, 3));
    }

    #[test]
    fn a_small_transfer_buffer_loses_no_download() {
        let mut term = Terminal::new(20, 4);
        let id_of = |term: &Terminal| term.get_completed_transfers().last().unwrap().id;
        // File name "a.txt", content "abc".
        term.process(b"\x1b]1337;File=name=YS50eHQ=;size=3:YWJj\x07");
        let id = id_of(&term);
        let term: *mut Terminal = &mut term;
        let mut out = [0u8; 8];
        // SAFETY: `term` is live; `out` is NULL or valid for the cap given.
        unsafe {
            let take =
                |id: u64, out: *mut u8, cap: u32| ptec_terminal_take_transfer(term, id, out, cap);
            assert_eq!(
                ptec_terminal_take_transfer(std::ptr::null_mut(), id, out.as_mut_ptr(), 8),
                0
            );
            assert_eq!(take(id + 1, out.as_mut_ptr(), 8), 0);
            assert_eq!(take(id, std::ptr::null_mut(), 0), 3);
            assert_eq!(take(id, std::ptr::null_mut(), 8), 3);
            assert_eq!(take(id, out.as_mut_ptr(), 2), 3);
            assert_eq!(out, [0u8; 8], "a small buffer takes nothing");
            assert_eq!(take(id, out.as_mut_ptr(), 8), 3);
            assert_eq!(&out[..3], b"abc");
            assert_eq!(take(id, out.as_mut_ptr(), 8), 0, "taken once");
        }
    }

    #[test]
    fn a_failed_transfer_has_no_bytes() {
        let mut term = Terminal::new(20, 4);
        term.process(
            b"\x1b]1337;MultipartFile=name=YS50eHQ=;size=9\x07\x1b]1337;FilePart=YWJj\x07",
        );
        let id = term.get_active_transfers()[0].id;
        let term: *mut Terminal = &mut term;
        // SAFETY: `term` is live; NULL `out` with cap 0 is the sizing call.
        unsafe {
            let size = || ptec_terminal_take_transfer(term, id, std::ptr::null_mut(), 0);
            assert_eq!(size(), 0, "still active");
            assert!((*term).cancel_file_transfer(id));
            assert_eq!(size(), 0, "cancelled");
        }
    }

    #[test]
    fn graphics_can_be_turned_off_from_c() {
        let mut term = Terminal::new(20, 4);
        let term: *mut Terminal = &mut term;
        let da = || {
            let mut out = [0u8; 64];
            // SAFETY: `term` is live; the buffers are valid for their lengths.
            let n = unsafe {
                ptec_terminal_feed(term, b"\x1b[c".as_ptr(), 3);
                ptec_terminal_drain_responses(term, out.as_mut_ptr(), 64)
            };
            String::from_utf8_lossy(&out[..n as usize]).into_owned()
        };
        assert!(da().contains(";4;"));
        // SAFETY: NULL is a documented no-op; `term` is live.
        unsafe {
            ptec_terminal_set_graphics_enabled(std::ptr::null_mut(), false);
            ptec_terminal_set_graphics_enabled(term, false);
        }
        assert!(!da().contains(";4;"));
        // SAFETY: `term` is live.
        unsafe { ptec_terminal_set_graphics_enabled(term, true) };
        assert!(da().contains(";4;"));
    }

    #[test]
    fn links_and_underlines_read_back_on_screen_and_in_history() {
        const URL: &[u8] = b"http://a.example/";
        let mut term = Terminal::with_scrollback(20, 2, 10);
        let term: *mut Terminal = &mut term;
        let bytes: &[u8] =
            b"L\x1b]8;;http://a.example/\x1b\\L\x1b]8;;\x1b\\\x1b[4mU\x1b[4:3mU\x1b[0;4;58;2;255;0;0mU\x1b[m";
        // SAFETY: `term` is live; `bytes` is valid for its length.
        unsafe { ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32) };
        let styles = [
            (0, u32::MAX),
            (0, u32::MAX),
            (1, u32::MAX),
            (3, u32::MAX),
            (1, 0xff0000),
        ];

        for scrolled in [false, true] {
            if scrolled {
                // SAFETY: `term` is live.
                unsafe { ptec_terminal_feed(term, b"\r\n\r\n".as_ptr(), 4) };
            }
            let link = |col: u32, out: *mut u8, cap: u32| {
                // SAFETY: `term` is live; `out` is NULL or valid for `cap`.
                unsafe {
                    if scrolled {
                        ptec_terminal_read_scrollback_cell_hyperlink(term, 0, col, out, cap)
                    } else {
                        ptec_terminal_read_cell_hyperlink(term, 0, col, out, cap)
                    }
                }
            };
            let underline = |col: u32, color: *mut u32| {
                // SAFETY: `term` is live; `color` is NULL or writable.
                unsafe {
                    if scrolled {
                        ptec_terminal_read_scrollback_cell_underline(term, 0, col, color)
                    } else {
                        ptec_terminal_read_cell_underline(term, 0, col, color)
                    }
                }
            };
            assert_eq!(link(0, std::ptr::null_mut(), 0), 0);
            assert_eq!(link(1, std::ptr::null_mut(), 0), URL.len() as u32);
            let mut url = [0u8; 32];
            assert_eq!(link(1, url.as_mut_ptr(), 32), URL.len() as u32);
            assert_eq!(&url[..URL.len()], URL);
            let mut short = [0u8; 5];
            assert_eq!(link(1, short.as_mut_ptr(), 4), URL.len() as u32);
            assert_eq!(&short, b"http\0");
            for (col, &(style, rgb)) in styles.iter().enumerate() {
                let mut color = 7u32;
                assert_eq!(underline(col as u32, &mut color), style, "col {col}");
                assert_eq!(color, rgb, "col {col}");
                assert_eq!(underline(col as u32, std::ptr::null_mut()), style);
            }
            // Past the right edge, and a blank inside it.
            for col in [19, 20, u32::MAX] {
                let mut color = 7u32;
                assert_eq!(underline(col, &mut color), 0);
                assert_eq!(color, u32::MAX);
                assert_eq!(link(col, std::ptr::null_mut(), 0), 0);
            }
        }

        let null = std::ptr::null::<Terminal>();
        let mut color = 7u32;
        // SAFETY: NULL is a documented no-op; `term` is live.
        unsafe {
            assert_eq!(ptec_terminal_read_cell_underline(null, 0, 0, &mut color), 0);
            assert_eq!(color, u32::MAX);
            assert_eq!(
                ptec_terminal_read_cell_hyperlink(null, 0, 0, std::ptr::null_mut(), 0),
                0
            );
            // A row and a history line that do not exist.
            assert_eq!(
                ptec_terminal_read_cell_hyperlink(term, 9, 1, std::ptr::null_mut(), 0),
                0
            );
            assert_eq!(
                ptec_terminal_read_scrollback_cell_hyperlink(term, 99, 1, std::ptr::null_mut(), 0),
                0
            );
            assert_eq!(
                ptec_terminal_read_scrollback_cell_underline(term, 99, 2, std::ptr::null_mut()),
                0
            );
        }
    }
}

#[cfg(test)]
mod host_state_tests {
    use super::*;

    fn feed(term: *mut Terminal, bytes: &[u8]) {
        // SAFETY: `term` is live; `bytes` is valid for its length.
        unsafe { ptec_terminal_feed(term, bytes.as_ptr(), bytes.len() as u32) };
    }

    fn drain(term: *mut Terminal) -> Vec<u8> {
        // SAFETY: `term` is live; NULL with cap 0 is the sizing call, and
        // `out` holds the size it returned.
        unsafe {
            let len = ptec_terminal_drain_responses(term, std::ptr::null_mut(), 0);
            let mut out = vec![0u8; len as usize];
            assert_eq!(
                ptec_terminal_drain_responses(term, out.as_mut_ptr(), len),
                len
            );
            out
        }
    }

    #[test]
    fn a_wrapped_row_differs_from_one_ended_by_a_newline() {
        let mut term = Terminal::new(10, 4);
        let term: *mut Terminal = &mut term;
        let screen = |row| {
            // SAFETY: `term` is live.
            unsafe { ptec_terminal_row_wrapped(term, row) }
        };
        let history = |line| {
            // SAFETY: `term` is live.
            unsafe { ptec_terminal_scrollback_row_wrapped(term, line) }
        };
        feed(term, b"0123456789\r\nabc\r\n0123456789abc");
        assert_eq!([0, 1, 2, 3].map(screen), [false, false, true, false]);
        assert!(!screen(4) && !screen(u32::MAX));
        assert!(!history(0));

        feed(term, b"\r\n\n\n\n\n");
        assert_eq!([0, 1, 2, 3].map(history), [false, false, true, false]);
        assert!(!history(1000) && !history(u32::MAX));
        // SAFETY: NULL is a documented false.
        unsafe {
            assert!(!ptec_terminal_row_wrapped(std::ptr::null(), 2));
            assert!(!ptec_terminal_scrollback_row_wrapped(std::ptr::null(), 2));
        }
    }

    #[test]
    fn an_upload_request_is_answered_or_cancelled() {
        let mut term = Terminal::new(20, 4);
        let term: *mut Terminal = &mut term;
        feed(term, b"\x1b]1337;RequestUpload=format=tgz\x07");
        assert!(drain(term).is_empty());
        let send = |data: *const u8, len| {
            // SAFETY: `term` is live; `data` is NULL or valid for `len` bytes.
            unsafe { ptec_terminal_send_upload(term, data, len) }
        };

        assert!(send(b"abc".as_ptr(), 3));
        assert_eq!(drain(term), b"ok\nYWJj\n\n");
        assert!(send(std::ptr::null(), 0), "an empty file");
        assert_eq!(drain(term), b"ok\n\n\n");

        // Longer than the 65536 byte limit for replies, with output after it,
        // which must not shorten the answer.
        let file = vec![0u8; 90_000];
        assert!(send(file.as_ptr(), file.len() as u32));
        feed(term, b"\x1b[c");
        let answer = drain(term);
        assert!(answer.starts_with(b"ok\nAAAA"));
        assert_eq!(answer.len(), 3 + 120_000 + 2, "the whole answer is kept");
        assert!(answer.ends_with(b"\n\n"));

        // SAFETY: `term` is live.
        unsafe { ptec_terminal_cancel_upload(term) };
        assert_eq!(drain(term), b"\x03");

        assert!(!send(std::ptr::null(), 3));
        assert!(drain(term).is_empty());
        // SAFETY: NULL `term` is refused or ignored.
        unsafe {
            assert!(!ptec_terminal_send_upload(
                std::ptr::null_mut(),
                b"a".as_ptr(),
                1
            ));
            ptec_terminal_cancel_upload(std::ptr::null_mut());
        }
    }

    #[test]
    fn a_programs_cursor_colour_holds_against_the_hosts() {
        let mut term = Terminal::new(20, 4);
        let term: *mut Terminal = &mut term;
        let colour = || {
            // SAFETY: `term` is live.
            unsafe { ptec_terminal_cursor_color(term) }
        };
        let host = |rgb| {
            // SAFETY: `term` is live.
            unsafe { ptec_terminal_set_cursor_color(term, rgb) }
        };
        host(0x010203);
        assert_eq!(colour(), 0x010203);
        feed(term, b"\x1b]12;?\x07");
        assert_eq!(drain(term), b"\x1b]12;rgb:0101/0202/0303\x1b\\");

        feed(term, b"\x1b]12;#ff0000\x07");
        assert_eq!(colour(), 0xff0000);
        host(0x040506);
        assert_eq!(colour(), 0xff0000, "the program's colour stays");
        feed(term, b"\x1b]112\x07");
        assert_eq!(colour(), 0x040506);
        // RIS keeps a program's colour as the program's, as for OSC 10 and 11.
        feed(term, b"\x1b]12;#ff0000\x07\x1bc");
        assert_eq!(colour(), 0xff0000);
        feed(term, b"\x1b]112\x07");
        assert_eq!(colour(), 0x040506);
        // SAFETY: NULL is a documented 0 or no-op.
        unsafe {
            assert_eq!(ptec_terminal_cursor_color(std::ptr::null()), 0);
            ptec_terminal_set_cursor_color(std::ptr::null_mut(), 0);
        }
    }
}
