//! Semantic snapshot data types for terminal state capture
//!
//! Provides structured types for capturing terminal state as semantic snapshots,
//! including visible text, scrollback, shell integration zones, command history,
//! and working directory tracking. All types support serde serialization for
//! JSON/YAML interchange.

use crate::cell_borders::{encode_pen_transition, BorderSet};
use crate::cursor::Cursor;
use crate::grid::Grid;
use crate::grid::{pen_sequence, push_open_link};
use crate::terminal::state::SavedCursorState;
use crate::terminal::Charset;
use serde::{Deserialize, Serialize};

/// Scope of a semantic snapshot capture
///
/// Controls how much terminal history is included in the snapshot.
/// This is a method parameter type and is not serialized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotScope {
    /// Capture only the visible screen content
    Visible,
    /// Capture the last N commands and their output
    Recent(usize),
    /// Capture everything including full scrollback
    Full,
}

/// A semantic snapshot of terminal state
///
/// Contains structured information about the terminal including visible text,
/// scrollback content, shell integration zones, command history, and
/// working directory tracking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticSnapshot {
    /// Unix timestamp (milliseconds) when the snapshot was captured
    pub timestamp: u64,
    /// Terminal width in columns
    pub cols: usize,
    /// Terminal height in rows
    pub rows: usize,
    /// Terminal title (from OSC 2)
    pub title: String,
    /// Current cursor column (0-indexed)
    pub cursor_col: usize,
    /// Current cursor row (0-indexed)
    pub cursor_row: usize,
    /// Whether the alternate screen buffer is active
    pub alt_screen_active: bool,
    /// Visible screen text content
    pub visible_text: String,
    /// Scrollback, oldest line first, wrapped lines joined (depends on scope)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrollback_text: Option<String>,
    /// Shell integration zones included in the snapshot
    #[serde(default)]
    pub zones: Vec<ZoneInfo>,
    /// Command history entries included in the snapshot
    #[serde(default)]
    pub commands: Vec<CommandInfo>,
    /// Current working directory
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Current hostname
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// Current username
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Working directory change history
    #[serde(default)]
    pub cwd_history: Vec<CwdChangeInfo>,
    /// Number of lines in the scrollback buffer
    pub scrollback_lines: usize,
    /// Total number of shell integration zones
    pub total_zones: usize,
    /// Total number of commands in history
    pub total_commands: usize,
}

/// Information about a shell integration zone
///
/// Zones represent semantic regions of terminal output identified by
/// shell integration sequences (prompt, input, output).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneInfo {
    /// Zone identifier
    pub id: usize,
    /// Zone type (e.g., "prompt", "input", "output")
    pub zone_type: String,
    /// Absolute row where the zone starts (in scrollback coordinates)
    pub abs_row_start: usize,
    /// Absolute row where the zone ends (in scrollback coordinates)
    pub abs_row_end: usize,
    /// Text content of the zone
    pub text: String,
    /// Command associated with this zone (if any)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Exit code of the command (if completed)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix timestamp (milliseconds) when the zone was created
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
}

/// Information about a command execution
///
/// Tracks command text, timing, exit status, and optionally the output text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandInfo {
    /// The command text
    pub command: String,
    /// Working directory when the command was executed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Unix timestamp (milliseconds) when the command started
    pub start_time: u64,
    /// Unix timestamp (milliseconds) when the command ended
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<u64>,
    /// Exit code of the command
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Duration in milliseconds
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Whether the command succeeded (exit code 0)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
    /// Command output text (if included)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// Information about a working directory change
///
/// Tracks transitions between directories, optionally with user/host context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CwdChangeInfo {
    /// Previous working directory (if known)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_cwd: Option<String>,
    /// New working directory
    pub new_cwd: String,
    /// Hostname where the change occurred
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// Username at time of change
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Unix timestamp (milliseconds) of the change
    pub timestamp: u64,
}

/// Export format for scrollback
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportFormat {
    /// Plain text (stripped of all formatting)
    Plain,
    /// HTML with colors and styles
    Html,
    /// Raw ANSI escape sequences preserved
    Ansi,
}

/// Scrollback statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrollbackStats {
    /// Total lines in scrollback
    pub total_lines: usize,
    /// Estimated memory usage in bytes
    pub memory_bytes: usize,
    /// Whether scrollback has wrapped around
    pub has_wrapped: bool,
}

/// Bookmark in scrollback
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    /// Unique bookmark ID
    pub id: usize,
    /// Row position (negative = scrollback)
    pub row: isize,
    /// User-defined label
    pub label: String,
}

/// Maximum bookmarks retained. `add_bookmark` is fed by both the user API
/// and trigger `MarkLine` actions, which can fire on every written line, so
/// the list is bounded by evicting the oldest (QA-197).
///
/// cap: Bookmark entries retained for one terminal session.
pub(super) const MAX_BOOKMARKS: usize = 1000;

/// Type of change in a diff
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffChangeType {
    /// Line added
    Added,
    /// Line removed
    Removed,
    /// Line modified
    Modified,
    /// Line unchanged
    Unchanged,
}

/// A single line diff
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineDiff {
    /// Type of change
    pub change_type: DiffChangeType,
    /// Row number in old snapshot
    pub old_row: Option<usize>,
    /// Row number in new snapshot
    pub new_row: Option<usize>,
    /// Old line content
    pub old_content: Option<String>,
    /// New line content
    pub new_content: Option<String>,
}

/// Complete diff between two snapshots
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    /// List of line diffs
    pub diffs: Vec<LineDiff>,
    /// Number of lines added
    pub added: usize,
    /// Number of lines removed
    pub removed: usize,
    /// Number of lines modified
    pub modified: usize,
    /// Number of lines unchanged
    pub unchanged: usize,
}

/// Compare two sets of screen lines and return the differences
pub fn diff_screen_lines(old_lines: &[String], new_lines: &[String]) -> SnapshotDiff {
    let mut diffs = Vec::new();
    let mut added = 0;
    let mut removed = 0;
    let mut modified = 0;
    let mut unchanged = 0;

    let max_rows = old_lines.len().max(new_lines.len());

    for row in 0..max_rows {
        let old_line = old_lines.get(row);
        let new_line = new_lines.get(row);

        match (old_line, new_line) {
            (Some(old_content), Some(new_content)) => {
                if old_content == new_content {
                    unchanged += 1;
                    diffs.push(LineDiff {
                        change_type: DiffChangeType::Unchanged,
                        old_row: Some(row),
                        new_row: Some(row),
                        old_content: Some(old_content.clone()),
                        new_content: Some(new_content.clone()),
                    });
                } else {
                    modified += 1;
                    diffs.push(LineDiff {
                        change_type: DiffChangeType::Modified,
                        old_row: Some(row),
                        new_row: Some(row),
                        old_content: Some(old_content.clone()),
                        new_content: Some(new_content.clone()),
                    });
                }
            }
            (None, Some(new_content)) => {
                added += 1;
                diffs.push(LineDiff {
                    change_type: DiffChangeType::Added,
                    old_row: None,
                    new_row: Some(row),
                    old_content: None,
                    new_content: Some(new_content.clone()),
                });
            }
            (Some(old_content), None) => {
                removed += 1;
                diffs.push(LineDiff {
                    change_type: DiffChangeType::Removed,
                    old_row: Some(row),
                    new_row: None,
                    old_content: Some(old_content.clone()),
                    new_content: None,
                });
            }
            (None, None) => {
                // This shouldn't happen
            }
        }
    }

    SnapshotDiff {
        diffs,
        added,
        removed,
        modified,
        unchanged,
    }
}

/// Compare the visible text of two semantic snapshots
///
/// Splits each snapshot's `visible_text` into lines and diffs them with
/// [`diff_screen_lines`].
pub fn diff_snapshots(old: &SemanticSnapshot, new: &SemanticSnapshot) -> SnapshotDiff {
    let old_lines: Vec<String> = old.visible_text.split('\n').map(str::to_string).collect();
    let new_lines: Vec<String> = new.visible_text.split('\n').map(str::to_string).collect();
    diff_screen_lines(&old_lines, &new_lines)
}

use crate::cell::{Cell, UnderlineStyle};
use crate::cursor::CursorStyle;
use crate::mouse::{MouseEncoding, MouseMode};
use crate::terminal::Terminal;

/// CUP to a 0-based position.
fn push_cup(out: &mut String, row: usize, col: usize) {
    out.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
}

/// How many times over a snapshot's zone texts may cover the buffer.
const ZONE_TEXT_BUFFERS: usize = 4;

impl Terminal {
    // === Scrollback Operations ===

    /// Export scrollback to various formats
    ///
    /// # Arguments
    /// * `format` - Export format (Plain, Html, Ansi)
    /// * `max_lines` - Tail limit: export only the NEWEST `max_lines`
    ///   scrollback rows (None = all)
    ///
    /// Rows are emitted newest-first (the row directly above the screen
    /// leads), so for Plain and Html `Some(n)` is always the first `n` rows
    /// of the `None` export. Ansi joins soft-wrapped rows into one logical
    /// line (see [`crate::grid::Grid::export_scrollback_styled`]), so a cut
    /// inside a wrapped line keeps only that line's newest rows. Returns the
    /// exported content as a string.
    ///
    /// Ansi carries cell borders too, as `cell-border` pen commands in front
    /// of the cells that hold them; a terminal with
    /// [`set_cell_borders`](Self::set_cell_borders) enabled rebuilds them
    /// when it replays the export.
    pub fn export_scrollback(&self, format: ExportFormat, max_lines: Option<usize>) -> String {
        let scrollback_len = self.grid.scrollback_len();
        let lines_to_export = max_lines.unwrap_or(scrollback_len).min(scrollback_len);
        let newest = scrollback_len - lines_to_export..scrollback_len;

        match format {
            ExportFormat::Plain => {
                let mut output = String::new();
                for i in newest.rev() {
                    if let Some(line) = self.grid.scrollback_line(i) {
                        // PM-033: plain export trims the trailing blanks a
                        // rewrap wrote explicitly into the row; the styled
                        // export keeps them ("plain text trims them").
                        output.push_str(crate::text_utils::cells_to_plain_text(line).trim_end());
                        output.push('\n');
                        continue;
                    }
                }
                output
            }
            ExportFormat::Html => {
                let mut output = String::from("<pre>\n");
                for i in newest.rev() {
                    if let Some(line) = self.grid.scrollback_line(i) {
                        let text = crate::text_utils::cells_to_plain_text(line);
                        output.push_str(&crate::text_utils::html_escape(&text));
                        output.push('\n');
                    }
                }
                output.push_str("</pre>");
                output
            }
            ExportFormat::Ansi => self
                .grid
                .export_scrollback_styled_with_borders(max_lines, self.border_store()),
        }
    }

    /// Encode the current terminal state as a VT byte stream that, replayed
    /// into a fresh `Terminal` of the same size, reproduces the visible
    /// screen cell-for-cell and leaves it behaving the same on later output:
    /// the screen in use and the main screen's cursor under a full-screen
    /// app, the rows and position a hidden alternate screen kept, both saved cursors, scroll
    /// region and left/right margins, tab stops, cursor
    /// position/visibility/style, pending wrap, auto-wrap, insert, newline,
    /// origin and protection modes, character sets, the current pen and the
    /// input modes (DECCKM, application keypad, bracketed paste, drop-target
    /// reporting, focus tracking, mouse tracking and encoding). Only what
    /// differs from a fresh terminal is emitted.
    ///
    /// Not carried: colours set by OSC 4/10/11/12, the title, the kitty
    /// keyboard flags, soft-wrap marks (so a later resize may reflow
    /// differently), a half-received
    /// escape sequence, a saved pending wrap at a right margin inside the
    /// screen, and the character `CSI b` (REP) would repeat, so a repeat
    /// sent before the replay target prints again does not repeat the source
    /// terminal's last character.
    ///
    /// Modes left out, and why:
    /// - Kitty keyboard flags and modifyOtherKeys: a consumer that draws over
    ///   a terminal the program already set up keeps them itself, and setting
    ///   the flags here would not rebuild the stack the program pops.
    ///   [`keyboard_flags`](Self::keyboard_flags) and
    ///   [`modify_other_keys_mode`](Self::modify_other_keys_mode) read them.
    /// - Synchronized update (2026): it would hold back the replay's own
    ///   screen until the program ends the update.
    /// - Sixel display mode (80) and the DECSACE extent: they change how later
    ///   graphics and rectangle commands apply, not what input is reported.
    /// - Pixel mouse (1016), in-band resize (2048), color scheme reports
    ///   (2031): this terminal does not track them.
    ///
    /// Content uses absolute cursor addressing, so the modes that confine or
    /// home the cursor come after it.
    ///
    /// Cell borders ride along as `cell-border` pen commands in front of the
    /// cells that hold them, on screen and in the scrollback. A replay
    /// target with [`set_cell_borders`](Self::set_cell_borders) enabled
    /// rebuilds them; one without the protocol ignores the commands and shows
    /// the text alone. Each saved cursor is planted with its border pen, and
    /// the sequence ends with the current pen, border pen included, and then
    /// the hyperlink still open, so later output stays inside it. Protected
    /// (DECSCA) cells are written protected.
    pub fn export_screen_restore_sequence(&self) -> String {
        self.export_screen_restore_sequence_with_history(None)
    }

    /// [`export_screen_restore_sequence`](Self::export_screen_restore_sequence)
    /// carrying only the newest `max_history` scrollback rows (None = all),
    /// at a cost that does not grow with the rows left out.
    pub fn export_screen_restore_sequence_with_history(
        &self,
        max_history: Option<usize>,
    ) -> String {
        let mut out = String::new();

        // Main-screen scrollback first, on the main screen, top-down from
        // the home position: each line is written and line-fed, so once the
        // screen fills every line feed scrolls the oldest line into the
        // replay target's scrollback. The rows still on screen are then
        // pushed off from the bottom row, and erased for a target whose size
        // differs, leaving the visible screen blank for the content block
        // below. A line kept from a wider screen fills more than one row. Each line starts with CR (line feed
        // does not return the carriage) — which also keeps a line's text
        // from starting a control-mode reply line with `%`.
        let scrollback = self.grid.scrollback_len();
        let history = max_history.map_or(scrollback, |max| max.min(scrollback));
        if history > 0 {
            let rows = self.grid.rows();
            out.push_str("\x1b[H");
            let mut filled = 0usize;
            for index in scrollback - history..scrollback {
                out.push('\r');
                let line = self.grid.scrollback_line(index);
                filled =
                    filled.saturating_add(line.map_or(1, |line| self.grid.replayed_rows(line)));
                if let Some(line) = line {
                    out.push_str(&self.grid.export_history_line_styled(
                        line,
                        self.border_store(),
                        &self.hyperlink_state.hyperlinks,
                    ));
                }
                out.push('\n');
            }
            let on_screen = filled.min(rows.saturating_sub(1));
            out.push_str(&format!("\x1b[{rows};1H"));
            for _ in 0..on_screen {
                out.push('\n');
            }
            out.push_str("\x1b[H\x1b[J");
        }

        // Buffer selection first, so the replayed content lands on the
        // screen the source is showing. Under a full-screen app the main
        // screen is written first, so quitting the app returns to it.
        let [primary, alternate] = &self.saved_state;
        if self.alt_screen_active {
            out.push_str(
                &self
                    .grid
                    .export_visible_screen_styled_with_borders_and_links(
                        self.border_store(),
                        &self.hyperlink_state.hyperlinks,
                    ),
            );
            // While the alternate screen shows, `alt_cursor` is the main
            // screen's. 1049 saves what it finds, so it serves when the main
            // screen's save is at that position; otherwise the save is planted
            // first and 47 leaves it alone.
            let main = self.alt_cursor;
            let at_main = primary
                .saved_cursor
                .filter(|at| (at.col, at.row) == (main.col, main.row));
            if let Some(at) = at_main {
                self.push_saved_cursor(
                    &mut out,
                    primary,
                    at,
                    Some(&self.grid),
                    "\x1b[?1049h",
                    false,
                );
                out.push_str("\x1b[2J");
            } else {
                if let Some(at) = primary.saved_cursor {
                    self.push_saved_cursor(&mut out, primary, at, Some(&self.grid), "\x1b7", false);
                }
                push_cup(&mut out, main.row, main.col);
                out.push_str("\x1b[?47h\x1b[2J");
            }
        } else {
            // The alternate screen keeps its rows, save and cursor for the
            // next visit.
            let rows = self
                .alt_grid
                .export_visible_screen_styled_with_borders_and_links(
                    self.border_store(),
                    &self.hyperlink_state.hyperlinks,
                );
            // A blank screen exports the home sequence alone.
            if rows != "\x1b[H"
                || alternate.saved_cursor.is_some()
                || (self.alt_cursor.col, self.alt_cursor.row) != (0, 0)
            {
                out.push_str("\x1b[?47h\x1b[2J");
                out.push_str(&rows);
                if let Some(at) = alternate.saved_cursor {
                    self.push_saved_cursor(
                        &mut out,
                        alternate,
                        at,
                        Some(&self.alt_grid),
                        "\x1b7",
                        false,
                    );
                }
                push_cup(&mut out, self.alt_cursor.row, self.alt_cursor.col);
                out.push_str("\x1b[?47l");
            }
        }

        // The save of the screen being written; the other one went above.
        let slot = &self.saved_state[usize::from(self.alt_screen_active)];
        // A save made under origin mode is planted before any margin is set,
        // where its absolute position needs no translation.
        let origin_slot = slot.saved_dec.origin_mode;
        if let Some(at) = slot.saved_cursor.filter(|_| origin_slot) {
            self.push_saved_cursor(&mut out, slot, at, Some(self.active_grid()), "\x1b7", false);
        }

        // Scroll region next: DECSTBM homes the cursor, and the content
        // block positions every row absolutely anyway.
        let region_top = self.margins.scroll_region_top;
        let region_bottom = self.margins.scroll_region_bottom;
        if region_top != 0 || region_bottom != self.grid.rows().saturating_sub(1) {
            out.push_str(&format!("\x1b[{};{}r", region_top + 1, region_bottom + 1));
        }

        // Screen content: ESC[H anchor, per-row absolute CUP, SGR-diffed cells.
        out.push_str(
            &self
                .active_grid()
                .export_visible_screen_styled_with_borders_and_links(
                    self.border_store(),
                    &self.hyperlink_state.hyperlinks,
                ),
        );

        if self
            .tab_stops
            .iter()
            .enumerate()
            .any(|(col, &stop)| stop != (col % 8 == 0))
        {
            out.push_str("\x1b[3g");
            for (col, _) in self.tab_stops.iter().enumerate().filter(|(_, &stop)| stop) {
                out.push_str(&format!("\x1b[{}G\x1bH", col + 1));
            }
        }

        // DECSLRM homes the cursor, so it precedes the cursor position.
        let mut left = 0;
        if self.margins.use_lr_margins {
            left = self.margins.left_margin;
            out.push_str("\x1b[?69h");
            if (left, self.margins.right_margin) != (0, self.grid.cols().saturating_sub(1)) {
                out.push_str(&format!(
                    "\x1b[{};{}s",
                    left + 1,
                    self.margins.right_margin + 1
                ));
            }
        }

        // Planted after DECSLRM, which a host without margins reads as a
        // cursor save.
        if let Some(at) = slot.saved_cursor.filter(|_| !origin_slot) {
            self.push_saved_cursor(&mut out, slot, at, Some(self.active_grid()), "\x1b7", true);
        }

        // Cursor position is addressed absolutely while origin mode is off.
        out.push_str(&format!(
            "\x1b[{};{}H",
            self.cursor.row + 1,
            self.cursor.col + 1
        ));
        if !self.cursor.visible {
            out.push_str("\x1b[?25l");
        }
        if self.cursor.style != CursorStyle::default() {
            let style = match self.cursor.style {
                CursorStyle::SteadyBlock => 2,
                CursorStyle::BlinkingUnderline => 3,
                CursorStyle::SteadyUnderline => 4,
                CursorStyle::BlinkingBar => 5,
                CursorStyle::SteadyBar => 6,
                CursorStyle::BlinkingBlock => 1,
            };
            out.push_str(&format!("\x1b[{style} q"));
        }

        // Input modes.
        if self.modes.application_cursor {
            out.push_str("\x1b[?1h");
        }
        if self.modes.bracketed_paste {
            out.push_str("\x1b[?2004h");
        }
        if self.modes.drop_target_reporting {
            out.push_str("\x1b[?2032h");
        }
        if self.modes.focus_tracking {
            out.push_str("\x1b[?1004h");
        }
        match self.modes.mouse_mode {
            MouseMode::Off => {}
            MouseMode::X10 => out.push_str("\x1b[?9h"),
            MouseMode::Normal => out.push_str("\x1b[?1000h"),
            MouseMode::ButtonEvent => out.push_str("\x1b[?1002h"),
            MouseMode::AnyEvent => out.push_str("\x1b[?1003h"),
        }
        match self.modes.mouse_encoding {
            MouseEncoding::Default => {}
            MouseEncoding::Utf8 => out.push_str("\x1b[?1005h"),
            MouseEncoding::Sgr => out.push_str("\x1b[?1006h"),
            MouseEncoding::Urxvt => out.push_str("\x1b[?1015h"),
        }
        // Application keypad (DECPAM). Off is a fresh terminal's default, so
        // only the set side is emitted — same shape as DECCKM above.
        if self.modes.application_keypad {
            out.push_str("\x1b=");
        }

        // Origin mode homes the cursor, so it is restored last, with a
        // region-relative re-position (CUP is region-relative under origin
        // mode).
        if self.modes.origin_mode {
            out.push_str("\x1b[?6h");
            out.push_str(&format!(
                "\x1b[{};{}H",
                self.cursor.row.saturating_sub(region_top) + 1,
                self.cursor.col.saturating_sub(left) + 1
            ));
        }

        if self.pending_wrap {
            let origin = if self.modes.origin_mode {
                (region_top, left)
            } else {
                (0, 0)
            };
            let margin = self.replayed_right_margin(true);
            self.push_pending_wrap(&mut out, self.active_grid(), self.cursor, origin, margin);
        }

        // Modes that change how text is written come after all of it.
        if !self.modes.auto_wrap {
            out.push_str("\x1b[?7l");
        }
        if self.modes.insert_mode {
            out.push_str("\x1b[4h");
        }
        if self.modes.line_feed_new_line_mode {
            out.push_str("\x1b[20h");
        }
        if self.modes.char_protected {
            out.push_str("\x1b[1\"q");
        }
        if self.charset_state.g0_charset == Charset::DecLineDrawing {
            out.push_str("\x1b(0");
        }
        if self.charset_state.g1_charset == Charset::DecLineDrawing {
            out.push_str("\x1b)0");
        }
        if self.charset_state.active_g == 1 {
            out.push('\x0e');
        }

        // The pen later output is printed with.
        out.push_str(&pen_sequence(
            &self.attrs.fg,
            &self.attrs.bg,
            self.attrs.underline_color,
            &self.attrs.flags,
        ));
        self.push_border_pen(&mut out, self.attrs.border_id);
        // Last, so nothing the sequence writes falls inside the link.
        push_open_link(
            &mut out,
            self.hyperlink_state.current_hyperlink_id,
            &self.hyperlink_state.hyperlinks,
        );
        out
    }

    /// The commands that give a replay target, just after an SGR 0, the
    /// border pen `id`. Nothing for the empty pen.
    fn push_border_pen(&self, out: &mut String, id: u32) {
        out.push_str(&encode_pen_transition(
            BorderSet::EMPTY,
            self.border_store().get(id),
        ));
    }

    /// The SGR run for the pen held in a saved cursor slot.
    fn saved_pen(saved: &SavedCursorState) -> String {
        pen_sequence(
            &saved.saved_fg,
            &saved.saved_bg,
            saved.saved_underline_color,
            &saved.saved_flags,
        )
    }

    /// Put the replay target in the saved slot's state, have `save` store it,
    /// and put the defaults back. `grid` is the slot's screen when that is the
    /// one being written, which lets a pending wrap be recreated.
    fn push_saved_cursor(
        &self,
        out: &mut String,
        slot: &SavedCursorState,
        at: Cursor,
        grid: Option<&Grid>,
        save: &str,
        margins_set: bool,
    ) {
        let dec = slot.saved_dec;
        if dec.origin_mode {
            out.push_str("\x1b[?6h");
        }
        push_cup(out, at.row, at.col);
        if let Some(grid) = grid.filter(|_| dec.pending_wrap) {
            let margin = self.replayed_right_margin(margins_set);
            self.push_pending_wrap(out, grid, at, (0, 0), margin);
        }
        let charsets = [
            (
                dec.g0_charset == Charset::DecLineDrawing,
                "\x1b(0",
                "\x1b(B",
            ),
            (
                dec.g1_charset == Charset::DecLineDrawing,
                "\x1b)0",
                "\x1b)B",
            ),
            (dec.active_g == 1, "\x0e", "\x0f"),
            (dec.char_protected, "\x1b[1\"q", "\x1b[0\"q"),
        ];
        for (_, set, _) in charsets.iter().filter(|c| c.0) {
            out.push_str(set);
        }
        out.push_str(&Self::saved_pen(slot));
        self.push_border_pen(out, slot.saved_border_id);
        out.push_str(save);
        for (_, _, unset) in charsets.iter().filter(|c| c.0) {
            out.push_str(unset);
        }
        if dec.origin_mode {
            out.push_str("\x1b[?6l");
        }
        out.push_str("\x1b[0m");
    }

    /// The right margin inside the screen that the replay target holds, when
    /// the sequence has set the margins by now.
    fn replayed_right_margin(&self, margins_set: bool) -> Option<usize> {
        (margins_set && self.margins.use_lr_margins).then_some(self.margins.right_margin)
    }

    /// Leave a wrap pending at `at` by printing its cell again. `origin` is
    /// the offset the target's cursor addressing is relative to, `margin` the
    /// right margin the target holds. A wide character whose left half has
    /// borders is repainted with cursor moves, which end the wrap again: the
    /// borders are kept, the wrap is not.
    fn push_pending_wrap(
        &self,
        out: &mut String,
        grid: &Grid,
        at: Cursor,
        origin: (usize, usize),
        margin: Option<usize>,
    ) {
        // A zero-column screen has rows with no cell to print again.
        let Some(cells) = grid.row(at.row).filter(|cells| !cells.is_empty()) else {
            return;
        };
        let mut col = at.col.min(cells.len().saturating_sub(1));
        if col > 0 && cells[col].flags.wide_char_spacer() {
            col -= 1;
        }
        let (row, col_at) = (
            at.row.saturating_sub(origin.0),
            col.saturating_sub(origin.1),
        );
        push_cup(out, row, col_at);
        let last = at.col.min(cells.len().saturating_sub(1));
        let cell = grid.export_wrap_cell(
            &cells[col..=last],
            self.border_store(),
            &self.hyperlink_state.hyperlinks,
            // Whether the print leaves the cursor on the cell's last column.
            last + 1 == cells.len() || margin == Some(last),
        );
        // A default blank is not exported.
        out.push_str(if cell.is_empty() { " " } else { &cell });
    }

    /// Get scrollback statistics
    pub fn scrollback_stats(&self) -> ScrollbackStats {
        let total_lines = self.grid.scrollback_len();
        let memory_bytes = total_lines * self.grid.cols() * std::mem::size_of::<Cell>();
        // Scrollback has wrapped if we've filled the buffer
        let has_wrapped = total_lines >= self.grid.max_scrollback();

        ScrollbackStats {
            total_lines,
            memory_bytes,
            has_wrapped,
        }
    }

    /// Get current scrollback usage (lines used)
    pub fn get_scrollback_usage(&self) -> usize {
        self.grid.scrollback_len()
    }

    /// Capture a semantic snapshot of the terminal state
    pub fn get_semantic_snapshot(&self, scope: SnapshotScope) -> SemanticSnapshot {
        let (cols, rows) = self.size();
        let scrollback_len = self.grid.scrollback_len();

        let mut snapshot = SemanticSnapshot {
            timestamp: crate::text_utils::unix_millis(),
            cols,
            rows,
            title: self.title().to_string(),
            cursor_col: self.cursor.col,
            cursor_row: self.cursor.row,
            alt_screen_active: self.alt_screen_active,
            visible_text: self.content(),
            scrollback_text: None,
            zones: Vec::new(),
            commands: Vec::new(),
            cwd: self
                .shell_state
                .shell_integration
                .cwd()
                .map(|s| s.to_string()),
            hostname: self
                .shell_state
                .shell_integration
                .hostname()
                .map(str::to_string),
            username: self
                .shell_state
                .shell_integration
                .username()
                .map(str::to_string),
            cwd_history: Vec::new(),
            scrollback_lines: scrollback_len,
            total_zones: self.grid.zones().len(),
            total_commands: self.command_history_state.command_history.len(),
        };

        if scope == SnapshotScope::Full {
            snapshot.scrollback_text = Some(super::export_snapshot::scrollback_text(&self.grid));
        }

        let max_commands = match scope {
            SnapshotScope::Visible => 0,
            SnapshotScope::Recent(n) => n,
            SnapshotScope::Full => usize::MAX,
        };
        if max_commands > 0 {
            snapshot.zones = self.snapshot_zones(max_commands);
            snapshot.commands = self.snapshot_commands(max_commands);
            let changes = &self.command_history_state.cwd_changes;
            snapshot.cwd_history = changes[changes.len().saturating_sub(max_commands)..]
                .iter()
                .map(|c| CwdChangeInfo {
                    old_cwd: c.old_cwd.clone(),
                    new_cwd: c.new_cwd.clone(),
                    hostname: c.hostname.clone(),
                    username: c.username.clone(),
                    timestamp: c.timestamp,
                })
                .collect();
        }

        snapshot
    }

    /// Zones from the `max_prompts`-th newest prompt onwards. When their rows
    /// add up to more than `ZONE_TEXT_BUFFERS` times the buffer, the oldest
    /// have an empty text.
    fn snapshot_zones(&self, max_prompts: usize) -> Vec<ZoneInfo> {
        let zones = self.grid.zones();
        let start = zones
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, z)| z.zone_type == crate::zone::ZoneType::Prompt)
            .nth(max_prompts - 1)
            .map_or(0, |(i, _)| i);
        // Zones can span the same rows, so their text is bounded by a number
        // of rows, spent newest first.
        let buffer = self.grid.scrollback_len() + self.grid.rows();
        let mut budget = ZONE_TEXT_BUFFERS * buffer;
        let mut infos: Vec<ZoneInfo> = zones[start..]
            .iter()
            .rev()
            .map(|z| {
                let rows = (z.abs_row_end.saturating_sub(z.abs_row_start) + 1).min(buffer);
                let text = match budget.checked_sub(rows) {
                    Some(left) => {
                        budget = left;
                        self.extract_text_from_row_range(z.abs_row_start, z.abs_row_end)
                            .unwrap_or_default()
                    }
                    None => {
                        budget = 0;
                        String::new()
                    }
                };
                ZoneInfo {
                    id: z.id,
                    zone_type: z.zone_type.to_string(),
                    abs_row_start: z.abs_row_start,
                    abs_row_end: z.abs_row_end,
                    text,
                    command: z.command.clone(),
                    exit_code: z.exit_code,
                    timestamp: z.timestamp,
                }
            })
            .collect();
        infos.reverse();
        infos
    }

    /// The newest `max_commands` commands, oldest first.
    fn snapshot_commands(&self, max_commands: usize) -> Vec<CommandInfo> {
        let history = &self.command_history_state.command_history;
        (0..history.len().min(max_commands))
            .rev()
            .map(|newest| {
                let c = &history[history.len() - 1 - newest];
                CommandInfo {
                    command: c.command.clone(),
                    cwd: c.cwd.clone(),
                    start_time: c.start_time,
                    end_time: c.end_time,
                    exit_code: c.exit_code,
                    duration_ms: c.duration_ms,
                    success: c.success,
                    output: self.get_command_output(newest).map(|o| o.output),
                }
            })
            .collect()
    }

    /// Capture a semantic snapshot and return it as a JSON string
    pub fn get_semantic_snapshot_json(&self, scope: SnapshotScope) -> String {
        serde_json::to_string(&self.get_semantic_snapshot(scope)).unwrap_or_default()
    }

    // === Bookmark Methods ===

    /// Add a bookmark at the given scrollback row
    ///
    /// # Arguments
    /// * `row` - Row index (negative for scrollback, 0+ for visible screen)
    /// * `label` - Optional label for the bookmark
    ///
    /// Returns the bookmark ID. The list is capped at MAX_BOOKMARKS (1000)
    /// entries; adding beyond the cap evicts the oldest bookmark.
    pub fn add_bookmark(&mut self, row: isize, label: Option<String>) -> usize {
        let id = self.bookmarks_state.add_bookmark(row, label);
        if self.alt_screen_active {
            self.triggers.note_alt_bookmark(id, &self.bookmarks_state);
        }
        id
    }

    /// Get all bookmarks
    pub fn get_bookmarks(&self) -> Vec<Bookmark> {
        self.bookmarks_state.bookmarks.clone()
    }

    /// Remove a bookmark by ID
    pub fn remove_bookmark(&mut self, id: usize) -> bool {
        if let Some(pos) = self
            .bookmarks_state
            .bookmarks
            .iter()
            .position(|b| b.id == id)
        {
            self.bookmarks_state.bookmarks.remove(pos);
            true
        } else {
            false
        }
    }

    /// Clear all bookmarks
    pub fn clear_bookmarks(&mut self) {
        self.bookmarks_state.bookmarks.clear();
    }

    /// Get the terminal content as a string (visible area)
    pub fn content(&self) -> String {
        self.get_logical_lines().join("\n")
    }

    /// Export the visible screen content with ANSI styling, carrying cell
    /// borders as `cell-border` pen commands in front of the cells that hold
    /// them; a terminal with [`set_cell_borders`](Self::set_cell_borders)
    /// enabled rebuilds them when it replays the export, and one without
    /// the protocol ignores the commands. A screen without borders exports
    /// the same bytes as before.
    pub fn export_visible_screen_styled(&self) -> String {
        self.active_grid()
            .export_visible_screen_styled_with_borders(self.border_store())
    }

    /// Export the visible screen as newline-framed styled rows — the
    /// `capture-pane -e` shape (one line per grid row, SGR inline). Cell
    /// borders ride along as they do in
    /// [`export_visible_screen_styled`](Self::export_visible_screen_styled).
    pub fn export_visible_screen_styled_lines(&self) -> String {
        self.active_grid()
            .export_visible_screen_styled_lines_with_borders(self.border_store())
    }

    /// Export entire buffer (scrollback + current screen) as plain text.
    ///
    /// For a lock-held terminal, [`Terminal::text_export_snapshot`] builds
    /// the same text from a copy taken under the lock (ARC-004).
    pub fn export_text(&self) -> String {
        super::export_snapshot::export_text(&self.grid, self.active_grid())
    }

    /// Export entire buffer (scrollback + current screen) with ANSI styling
    pub fn export_styled(&self) -> String {
        super::export_snapshot::export_styled(&self.grid, self.active_grid())
    }

    /// Export the current screen as HTML: a `<pre>` of the text with its
    /// colours and attributes as inline-styled spans, and OSC 8 `http`,
    /// `https` and `mailto` links as anchors. `include_styles` wraps it in a
    /// complete document whose CSS carries the default colours.
    pub fn export_html(&self, include_styles: bool) -> String {
        let rows = self.size().1;
        let mut body = String::from("<pre style=\"font-family: monospace\">\n");
        for row in 0..rows {
            if let Some(cells) = self.active_grid().row(row) {
                self.push_html_row(&mut body, cells);
                body.push('\n');
            }
        }
        body.push_str("</pre>");
        if !include_styles {
            return body;
        }
        let fg = css_color(self.resolve_color(&self.theme.default_fg));
        let bg = css_color(self.resolve_color(&self.theme.default_bg));
        format!(
            "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n<style>\n\
             body {{ margin: 0; color: {fg}; background-color: {bg}; }}\n\
             pre {{ margin: 0; padding: 8px; line-height: 1.2; }}\n\
             a {{ color: inherit; }}\n\
             </style>\n</head>\n<body>\n{body}\n</body>\n</html>\n"
        )
    }

    /// Append one row, a run per stretch of cells with one style and link.
    fn push_html_row(&self, out: &mut String, cells: &[Cell]) {
        let mut style = String::new();
        let mut link: Option<&str> = None;
        let mut text = String::new();
        for cell in cells.iter().filter(|c| !c.flags.wide_char_spacer()) {
            let cell_style = self.css_style(cell);
            let cell_link = cell
                .flags
                .hyperlink_id
                .and_then(|id| self.hyperlink_state.hyperlinks.get(&id.get()))
                .map(String::as_str)
                .filter(|url| is_web_link(url));
            if cell_style != style || cell_link != link {
                push_html_run(out, &style, link, &text);
                text.clear();
                style = cell_style;
                link = cell_link;
            }
            cell.push_grapheme(&mut text);
        }
        push_html_run(out, &style, link, &text);
    }

    /// The CSS declarations of a cell; empty for the default look.
    fn css_style(&self, cell: &Cell) -> String {
        let flags = &cell.flags;
        let colors = self.resolve_cell_colors(cell);
        let (mut fg, mut bg) = (colors.fg, colors.bg);
        // Bold brightens default text too.
        let brightened = colors.fg != self.resolve_color(&self.theme.default_fg);
        let (mut own_fg, mut own_bg) = (!colors.default_fg || brightened, !colors.default_bg);
        if flags.reverse() {
            std::mem::swap(&mut fg, &mut bg);
            (own_fg, own_bg) = (true, true);
        }
        if flags.dim() {
            let alpha = self.theme.faint_text_alpha.clamp(0.0, 1.0);
            let back = if flags.reverse() {
                colors.fg
            } else {
                colors.bg
            };
            let mix = |a: u8, b: u8| (f32::from(a) * alpha + f32::from(b) * (1.0 - alpha)) as u8;
            fg = (mix(fg.0, back.0), mix(fg.1, back.1), mix(fg.2, back.2));
            own_fg = true;
        }

        let mut css = Vec::new();
        if flags.hidden() {
            css.push("color: transparent".to_string());
        } else if own_fg {
            css.push(format!("color: {}", css_color(fg)));
        }
        if own_bg {
            css.push(format!("background-color: {}", css_color(bg)));
        }
        if flags.bold() {
            css.push("font-weight: bold".to_string());
        }
        if flags.italic() {
            css.push("font-style: italic".to_string());
        }
        // One declaration: a second `text-decoration` would replace the first.
        let underline = flags.underline() || flags.underline_style != UnderlineStyle::None;
        let lines: Vec<&str> = [
            (underline, "underline"),
            (flags.strikethrough(), "line-through"),
            (flags.overline(), "overline"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
        if !lines.is_empty() {
            css.push(format!("text-decoration: {}", lines.join(" ")));
        }
        match flags.underline_style {
            UnderlineStyle::Double => css.push("text-decoration-style: double".to_string()),
            UnderlineStyle::Curly => css.push("text-decoration-style: wavy".to_string()),
            UnderlineStyle::Dotted => css.push("text-decoration-style: dotted".to_string()),
            UnderlineStyle::Dashed => css.push("text-decoration-style: dashed".to_string()),
            _ => {}
        }
        if let Some(color) = cell.underline_color().filter(|_| underline) {
            css.push(format!(
                "text-decoration-color: {}",
                css_color(self.resolve_color(&color))
            ));
        }
        css.join("; ")
    }
}

fn css_color((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Schemes an exported anchor may carry; a program chooses the URL.
fn is_web_link(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
    })
}

fn push_html_run(out: &mut String, style: &str, link: Option<&str>, text: &str) {
    use crate::text_utils::html_escape;
    if text.is_empty() {
        return;
    }
    if let Some(url) = link {
        out.push_str(&format!("<a href=\"{}\">", html_escape(url)));
    }
    if style.is_empty() {
        out.push_str(&html_escape(text));
    } else {
        out.push_str(&format!(
            "<span style=\"{style}\">{}</span>",
            html_escape(text)
        ));
    }
    if link.is_some() {
        out.push_str("</a>");
    }
}

impl super::BookmarksState {
    pub(super) fn add_bookmark(&mut self, row: isize, label: Option<String>) -> usize {
        let id = self.next_bookmark_id;
        self.next_bookmark_id += 1;

        let bookmark = Bookmark {
            id,
            row,
            label: label.unwrap_or_else(|| format!("Bookmark {}", id)),
        };

        self.bookmarks.push(bookmark);
        while self.bookmarks.len() > MAX_BOOKMARKS {
            self.bookmarks.remove(0);
        }
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_snapshot_scope_variants() {
        let visible = SnapshotScope::Visible;
        let recent = SnapshotScope::Recent(5);
        let full = SnapshotScope::Full;

        assert_eq!(visible, SnapshotScope::Visible);
        assert_eq!(recent, SnapshotScope::Recent(5));
        assert_ne!(recent, SnapshotScope::Recent(10));
        assert_eq!(full, SnapshotScope::Full);
        assert_ne!(visible, full);
    }

    #[test]
    fn test_snapshot_scope_clone() {
        let scope = SnapshotScope::Recent(3);
        let cloned = scope.clone();
        assert_eq!(scope, cloned);
    }

    #[test]
    fn test_snapshot_scope_debug() {
        let scope = SnapshotScope::Visible;
        let debug_str = format!("{:?}", scope);
        assert_eq!(debug_str, "Visible");

        let scope = SnapshotScope::Recent(10);
        let debug_str = format!("{:?}", scope);
        assert_eq!(debug_str, "Recent(10)");
    }

    #[test]
    fn test_semantic_snapshot_serialization_roundtrip() {
        let snapshot = SemanticSnapshot {
            timestamp: 1700000000000,
            cols: 80,
            rows: 24,
            title: "bash".to_string(),
            cursor_col: 5,
            cursor_row: 10,
            alt_screen_active: false,
            visible_text: "$ ls\nfile1.txt  file2.txt\n$".to_string(),
            scrollback_text: Some("previous output\n".to_string()),
            zones: vec![ZoneInfo {
                id: 0,
                zone_type: "output".to_string(),
                abs_row_start: 100,
                abs_row_end: 105,
                text: "file1.txt  file2.txt".to_string(),
                command: Some("ls".to_string()),
                exit_code: Some(0),
                timestamp: Some(1700000000000),
            }],
            commands: vec![CommandInfo {
                command: "ls".to_string(),
                cwd: Some("/home/user".to_string()),
                start_time: 1700000000000,
                end_time: Some(1700000000050),
                exit_code: Some(0),
                duration_ms: Some(50),
                success: Some(true),
                output: Some("file1.txt  file2.txt".to_string()),
            }],
            cwd: Some("/home/user".to_string()),
            hostname: Some("myhost".to_string()),
            username: Some("user".to_string()),
            cwd_history: vec![CwdChangeInfo {
                old_cwd: Some("/home".to_string()),
                new_cwd: "/home/user".to_string(),
                hostname: Some("myhost".to_string()),
                username: Some("user".to_string()),
                timestamp: 1699999999000,
            }],
            scrollback_lines: 500,
            total_zones: 10,
            total_commands: 5,
        };

        let json = serde_json::to_string(&snapshot).expect("serialization failed");
        let deserialized: SemanticSnapshot =
            serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(deserialized.timestamp, 1700000000000);
        assert_eq!(deserialized.cols, 80);
        assert_eq!(deserialized.rows, 24);
        assert_eq!(deserialized.title, "bash");
        assert_eq!(deserialized.cursor_col, 5);
        assert_eq!(deserialized.cursor_row, 10);
        assert!(!deserialized.alt_screen_active);
        assert_eq!(deserialized.visible_text, "$ ls\nfile1.txt  file2.txt\n$");
        assert_eq!(
            deserialized.scrollback_text,
            Some("previous output\n".to_string())
        );
        assert_eq!(deserialized.zones.len(), 1);
        assert_eq!(deserialized.commands.len(), 1);
        assert_eq!(deserialized.cwd, Some("/home/user".to_string()));
        assert_eq!(deserialized.hostname, Some("myhost".to_string()));
        assert_eq!(deserialized.username, Some("user".to_string()));
        assert_eq!(deserialized.cwd_history.len(), 1);
        assert_eq!(deserialized.scrollback_lines, 500);
        assert_eq!(deserialized.total_zones, 10);
        assert_eq!(deserialized.total_commands, 5);
    }

    #[test]
    fn test_semantic_snapshot_skip_serializing_none_fields() {
        let snapshot = SemanticSnapshot {
            timestamp: 1700000000000,
            cols: 80,
            rows: 24,
            title: String::new(),
            cursor_col: 0,
            cursor_row: 0,
            alt_screen_active: false,
            visible_text: String::new(),
            scrollback_text: None,
            zones: vec![],
            commands: vec![],
            cwd: None,
            hostname: None,
            username: None,
            cwd_history: vec![],
            scrollback_lines: 0,
            total_zones: 0,
            total_commands: 0,
        };

        let json = serde_json::to_string(&snapshot).expect("serialization failed");

        // None fields should be omitted
        assert!(!json.contains("scrollback_text"));
        assert!(!json.contains("\"cwd\""));
        assert!(!json.contains("hostname"));
        assert!(!json.contains("username"));

        // Empty vecs keep their documented keys.
        assert!(json.contains("\"zones\":[]"));
        assert!(json.contains("\"commands\":[]"));
        assert!(json.contains("\"cwd_history\":[]"));

        // Required fields should always be present
        assert!(json.contains("timestamp"));
        assert!(json.contains("cols"));
        assert!(json.contains("rows"));
        assert!(json.contains("visible_text"));
        assert!(json.contains("scrollback_lines"));
        assert!(json.contains("total_zones"));
        assert!(json.contains("total_commands"));
    }

    #[test]
    fn test_zone_info_serialization() {
        let zone = ZoneInfo {
            id: 1,
            zone_type: "prompt".to_string(),
            abs_row_start: 50,
            abs_row_end: 51,
            text: "$ ".to_string(),
            command: None,
            exit_code: None,
            timestamp: None,
        };

        let json = serde_json::to_string(&zone).expect("serialization failed");

        // Optional None fields should be omitted
        assert!(!json.contains("command"));
        assert!(!json.contains("exit_code"));
        assert!(!json.contains("timestamp"));

        // Required fields should be present
        assert!(json.contains("\"id\":1"));
        assert!(json.contains("\"zone_type\":\"prompt\""));
        assert!(json.contains("\"abs_row_start\":50"));
        assert!(json.contains("\"abs_row_end\":51"));
        assert!(json.contains("\"text\":\"$ \""));
    }

    #[test]
    fn test_zone_info_with_optional_fields() {
        let zone = ZoneInfo {
            id: 2,
            zone_type: "output".to_string(),
            abs_row_start: 52,
            abs_row_end: 55,
            text: "hello world".to_string(),
            command: Some("echo hello world".to_string()),
            exit_code: Some(0),
            timestamp: Some(1700000000000),
        };

        let json = serde_json::to_string(&zone).expect("serialization failed");
        let deserialized: ZoneInfo = serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(deserialized.command, Some("echo hello world".to_string()));
        assert_eq!(deserialized.exit_code, Some(0));
        assert_eq!(deserialized.timestamp, Some(1700000000000));
    }

    #[test]
    fn test_command_info_serialization() {
        let cmd = CommandInfo {
            command: "cargo build".to_string(),
            cwd: Some("/home/user/project".to_string()),
            start_time: 1700000000000,
            end_time: Some(1700000005000),
            exit_code: Some(0),
            duration_ms: Some(5000),
            success: Some(true),
            output: None,
        };

        let json = serde_json::to_string(&cmd).expect("serialization failed");
        let deserialized: CommandInfo =
            serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(deserialized.command, "cargo build");
        assert_eq!(deserialized.cwd, Some("/home/user/project".to_string()));
        assert_eq!(deserialized.start_time, 1700000000000);
        assert_eq!(deserialized.end_time, Some(1700000005000));
        assert_eq!(deserialized.exit_code, Some(0));
        assert_eq!(deserialized.duration_ms, Some(5000));
        assert_eq!(deserialized.success, Some(true));
        assert_eq!(deserialized.output, None);

        // output should be omitted when None
        assert!(!json.contains("output"));
    }

    #[test]
    fn test_command_info_minimal() {
        let cmd = CommandInfo {
            command: "pwd".to_string(),
            cwd: None,
            start_time: 1700000000000,
            end_time: None,
            exit_code: None,
            duration_ms: None,
            success: None,
            output: None,
        };

        let json = serde_json::to_string(&cmd).expect("serialization failed");

        // Only required fields should be present
        assert!(json.contains("\"command\":\"pwd\""));
        assert!(json.contains("\"start_time\":1700000000000"));

        // All optional fields should be omitted
        assert!(!json.contains("cwd"));
        assert!(!json.contains("end_time"));
        assert!(!json.contains("exit_code"));
        assert!(!json.contains("duration_ms"));
        assert!(!json.contains("success"));
        assert!(!json.contains("output"));
    }

    #[test]
    fn test_cwd_change_info_serialization() {
        let change = CwdChangeInfo {
            old_cwd: Some("/home".to_string()),
            new_cwd: "/home/user".to_string(),
            hostname: Some("myhost".to_string()),
            username: Some("user".to_string()),
            timestamp: 1700000000000,
        };

        let json = serde_json::to_string(&change).expect("serialization failed");
        let deserialized: CwdChangeInfo =
            serde_json::from_str(&json).expect("deserialization failed");

        assert_eq!(deserialized.old_cwd, Some("/home".to_string()));
        assert_eq!(deserialized.new_cwd, "/home/user");
        assert_eq!(deserialized.hostname, Some("myhost".to_string()));
        assert_eq!(deserialized.username, Some("user".to_string()));
        assert_eq!(deserialized.timestamp, 1700000000000);
    }

    #[test]
    fn test_cwd_change_info_minimal() {
        let change = CwdChangeInfo {
            old_cwd: None,
            new_cwd: "/tmp".to_string(),
            hostname: None,
            username: None,
            timestamp: 1700000000000,
        };

        let json = serde_json::to_string(&change).expect("serialization failed");

        assert!(!json.contains("old_cwd"));
        assert!(!json.contains("hostname"));
        assert!(!json.contains("username"));
        assert!(json.contains("\"new_cwd\":\"/tmp\""));
        assert!(json.contains("\"timestamp\":1700000000000"));
    }

    #[test]
    fn test_terminal_visible_snapshot() {
        use crate::terminal::Terminal;
        let mut term = Terminal::new(80, 24);
        term.process(b"Hello, World!\r\n");
        term.process(b"Second line");
        let snap = term.get_semantic_snapshot(SnapshotScope::Visible);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        assert!(!snap.alt_screen_active);
        assert!(snap.visible_text.contains("Hello, World!"));
        assert!(snap.visible_text.contains("Second line"));
        assert!(snap.scrollback_text.is_none());
        assert!(snap.commands.is_empty());
        assert_eq!(snap.total_commands, 0);
    }

    #[test]
    fn test_replay_snapshot_json() {
        use crate::terminal::Terminal;
        let mut term = Terminal::new(80, 24);
        term.process(b"Test content");
        let json = term.get_semantic_snapshot_json(SnapshotScope::Visible);
        assert!(json.contains("\"cols\":80"));
        assert!(json.contains("Test content"));
        // Verify it's valid JSON
        let _parsed: SemanticSnapshot = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn test_terminal_full_snapshot() {
        use crate::terminal::Terminal;
        let mut term = Terminal::new(80, 24);
        term.process(b"Some content\r\n");
        let snap = term.get_semantic_snapshot(SnapshotScope::Full);
        assert_eq!(snap.cols, 80);
        assert!(snap.visible_text.contains("Some content"));
        // Full scope should have scrollback_text (or None if nothing in scrollback)
        assert_eq!(snap.total_commands, 0);
    }

    #[test]
    fn test_terminal_recent_snapshot() {
        use crate::terminal::Terminal;
        let term = Terminal::new(80, 24);
        // Recent(0) should have no commands
        let snap = term.get_semantic_snapshot(SnapshotScope::Recent(0));
        assert!(snap.commands.is_empty());
    }

    #[test]
    fn overlapping_zones_share_a_budget_of_rows() {
        let mut term = Terminal::with_scrollback(40, 20, 0);
        term.process("x".repeat(40 * 19).as_bytes());
        for _ in 0..500 {
            term.process(b"\x1b[H\x1b]133;C\x07\x1b[19H\x1b]133;C\x07");
        }
        let zones = term.get_semantic_snapshot(SnapshotScope::Full).zones;
        assert!(zones.len() > 500, "{}", zones.len());
        let total: usize = zones.iter().map(|z| z.text.len()).sum();
        assert!(total <= 4 * 20 * 41, "{total}");
        // The newest zones keep their text, the oldest give theirs up.
        assert!(!zones[zones.len() - 2].text.is_empty());
        assert!(zones[0].text.is_empty());
        assert!(zones.windows(2).all(|z| z[0].id < z[1].id));
    }

    #[test]
    fn every_zone_of_an_ordinary_session_keeps_its_text() {
        let mut term = Terminal::with_scrollback(40, 5, 1000);
        for i in 0..100 {
            term.process(
                format!(
                    "\x1b]133;A\x07$ \x1b]133;B\x07cmd{i}\r\n\x1b]133;C\x07out{i}\r\n\x1b]133;D;0\x07"
                )
                .as_bytes(),
            );
        }
        let zones = term.get_semantic_snapshot(SnapshotScope::Full).zones;
        assert_eq!(zones.len(), 300);
        assert!(zones.iter().all(|z| !z.text.is_empty()));
    }
}
