//! Character writing and text output
//!
//! Handles character output including:
//! - Special character handling (CR, LF, TAB, BS)
//! - Wide character support (emoji, CJK)
//! - Auto-wrap mode (DECAWM)
//! - Scrolling behavior
//! - Insert mode
//! - Character attributes and hyperlinks
//! - Grapheme clusters (variation selectors, ZWJ, skin tone modifiers, regional indicators)

use crate::cell::{Cell, CellFlags, PackedColor, PackedOptionColor};
use crate::color::Color;
use crate::debug;
use crate::grapheme;
use crate::terminal::{Charset, Terminal};
use unicode_width::UnicodeWidthChar;

#[cfg(test)]
thread_local! {
    /// Tests compare the run writer against the per-character path.
    pub(crate) static PER_CHAR_PRINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test asked this thread to write printable ASCII one
/// character at a time (always `false` outside tests).
fn per_char_print_for_tests() -> bool {
    #[cfg(test)]
    {
        PER_CHAR_PRINT.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        false
    }
}

/// How a non-ASCII-control character relates to the cell written before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachRole {
    /// Variation selector, ZWJ, skin tone modifier, combining mark or other
    /// zero-width character: always joins the previous cell.
    Mark,
    /// Joins the previous cell only when that cell ends in a ZWJ (an emoji
    /// continuing a ZWJ sequence).
    ZwjContinuation,
    /// Writes its own cell.
    Standalone,
}

/// Classify `c` for the attach-to-previous-cell decision.
///
/// With per-code-point widths a skin tone modifier is a character of its
/// own, and nothing that attaches to a cell changes its width, so ZWJ
/// continuations never apply either.
#[inline]
fn attach_role(c: char, codepoint_widths: bool) -> AttachRole {
    if codepoint_widths && grapheme::is_skin_tone_modifier(c) {
        return AttachRole::Standalone;
    }
    if grapheme::is_variation_selector(c)
        || grapheme::is_zwj(c)
        || grapheme::is_skin_tone_modifier(c)
        || grapheme::is_combining_mark(c)
        || grapheme::is_conjoining_jamo(c)
        // A cell of width 0 is overwritten by the next character, so every
        // zero-width non-control (`None` here) has to attach.
        || UnicodeWidthChar::width(c) == Some(0)
    {
        return AttachRole::Mark;
    }
    if codepoint_widths {
        return AttachRole::Standalone;
    }
    // Only emoji-range characters can continue a ZWJ sequence; most text
    // never reaches the previous-cell lookup.
    if grapheme::is_emoji_base(c) {
        AttachRole::ZwjContinuation
    } else {
        AttachRole::Standalone
    }
}

/// Whether `c` always joins the cell before it, so it has no cell to repeat.
pub(in crate::terminal) fn joins_previous_cell(c: char, codepoint_widths: bool) -> bool {
    attach_role(c, codepoint_widths) == AttachRole::Mark
}

/// Whether a wide character at `col` cannot fit and must wrap first.
#[inline]
fn wide_char_needs_wrap(char_width: usize, col: usize, cols: usize, auto_wrap: bool) -> bool {
    char_width == 2 && col >= cols - 1 && auto_wrap
}

/// The most combining characters one cell holds, so that a run of marks
/// costs bounded memory and time. Anything restoring saved cells bounds them
/// to the same value.
///
/// cap: Combining characters kept in one cell; further ones are dropped.
pub const MAX_COMBINING_MARKS: usize = 32;

fn cell_is_full(cell: &Cell) -> bool {
    cell.combining
        .as_ref()
        .is_some_and(|marks| marks.len() >= MAX_COMBINING_MARKS)
}

/// Whether a cell that took a combining mark should widen to two columns:
/// its grapheme is wide, it is still narrow, and the spacer fits on the row.
/// A wide pair must never end the row half-written.
#[inline]
fn cell_should_widen(cell: &Cell, col: usize, cols: usize) -> bool {
    col + 1 < cols && cell.width() == 1 && grapheme::is_wide_grapheme(&cell.get_grapheme())
}

/// Whether `prev` is a regional indicator still waiting for its pair.
#[inline]
fn is_unpaired_regional_indicator(prev: &Cell) -> bool {
    grapheme::is_regional_indicator(prev.c) && prev.combining_is_empty()
}

/// Mark `cell` as a two-column character and return its spacer. The pair
/// stores a masked variant of its border set on each half: the base takes
/// `pair.0` (the right edge dropped), the spacer `pair.1` (the left edge
/// dropped); see `Terminal::wide_pair_for`.
#[inline]
fn widen_with_spacer(cell: &mut Cell, pair: (u32, u32)) -> Cell {
    cell.width = 2;
    cell.flags.set_wide_char(true);
    cell.border_id = pair.0;
    cell.spacer_after(pair.1)
}

impl Terminal {
    /// Widen the cell at (col, row) into a wide pair and return the spacer
    /// to place after it. The pair's border variants derive from the border
    /// set the cell already carries, not from the current pen: the cell was
    /// written earlier. `None` when the cell is off the screen.
    fn widen_cell_at(&mut self, col: usize, row: usize) -> Option<Cell> {
        let border_id = self.active_grid().get(col, row)?.border_id;
        let pair = self.wide_pair_for(border_id);
        self.make_room_for_spacer(col + 1, row);
        // The spacer may land on half of the next wide character.
        let bg = self.active_grid().get(col, row)?.bg;
        let pen_border_id = self.attrs.border_id;
        self.active_grid_mut()
            .split_wide_chars_with_pen(row, col + 1, col + 2, bg, pen_border_id);
        let cell = self.active_grid_mut().get_mut(col, row)?;
        Some(widen_with_spacer(cell, pair))
    }

    /// The background insert mode blanks cells with, as ICH does.
    fn insert_bg(&self) -> Color {
        super::damage::blank_bg(self.attrs.bg, self.theme.default_bg)
    }

    /// Insert mode shifts the text once more when a written cell grows its
    /// second column.
    fn make_room_for_spacer(&mut self, col: usize, row: usize) {
        if !self.modes.insert_mode {
            return;
        }
        let cols = self.size().0;
        let end = self.margins.line_end(col - 1, cols);
        let (bg, border_id) = (self.insert_bg(), self.attrs.border_id);
        self.active_grid_mut()
            .insert_chars_before(col, row, 1, end, bg, border_id);
        self.triggers.mark_shifted(row, col);
    }

    /// DECALN (`ESC # 8`): fill the screen with default-attribute `E`s,
    /// reset the margins, clear origin mode and home the cursor, as xterm
    /// does (its DECALN clears ORIGIN and calls resetRendition, so the E
    /// cells and the ongoing pen carry default attributes, not the active
    /// pen). The border pen is not SGR rendition and is not listed among the
    /// operations that clear it, so the E cells take it. Used to check a
    /// screen's alignment, and by vttest.
    pub(crate) fn screen_alignment_pattern(&mut self) {
        let (cols, rows) = self.size();
        self.modes.origin_mode = false;
        self.attrs.flags = CellFlags::default();
        self.attrs.fg = self.theme.pen_fg();
        self.attrs.bg = self.theme.pen_bg();
        self.attrs.underline_color = None;
        let cell = Cell {
            c: 'E',
            combining: None,
            fg: PackedColor::pack(self.attrs.fg),
            bg: PackedColor::pack(self.attrs.bg),
            underline_color: PackedOptionColor::pack(None),
            flags: Default::default(),
            width: 1,
            border_id: self.attrs.border_id,
        };
        self.active_grid_mut().fill_screen(&cell);
        self.margins.scroll_region_top = 0;
        self.margins.scroll_region_bottom = rows.saturating_sub(1);
        self.margins.left_margin = 0;
        self.margins.right_margin = cols.saturating_sub(1);
        self.cursor.goto(0, 0);
        self.pending_wrap = false;
        for row in 0..rows {
            self.triggers.mark_written(row, 0, cols);
        }
    }

    /// Write the printable ASCII collected by `print` (see
    /// `ParseBuffers::print_run`). Called before every other parser callback
    /// and at the end of every parse pass.
    pub(crate) fn flush_print_run(&mut self) {
        if self.parse_buffers.print_run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.parse_buffers.print_run);
        self.write_ascii_run(&run);
        self.parse_buffers.print_run = run;
        self.parse_buffers.print_run.clear();
    }

    /// Write a run of printable ASCII (`' '..='~'`) exactly as one
    /// `write_char` per byte would, but a screen row at a time: the pen is
    /// packed once, and each row segment is marked damaged once and written
    /// straight into the row. Anything that changes how a single character
    /// lands (a translating charset, insert mode, left/right margins,
    /// autowrap off, trace logging) takes the per-character path.
    fn write_ascii_run(&mut self, run: &[u8]) {
        if self.active_charset() != Charset::Ascii
            || self.modes.insert_mode
            || self.margins.use_lr_margins
            || !self.modes.auto_wrap
            || debug::is_enabled(debug::DebugLevel::Trace)
            || per_char_print_for_tests()
        {
            for &b in run {
                debug::log_print(b as char, self.cursor.col, self.cursor.row);
                self.write_char(b as char);
            }
            return;
        }

        let (cols, _rows) = self.size();
        let mut flags = self.attrs.flags;
        flags.hyperlink_id = self.hyperlink_state.current_hyperlink_id;
        flags.set_guarded(self.modes.char_protected);
        let pen = Cell {
            c: ' ',
            combining: None,
            fg: PackedColor::pack(self.attrs.fg),
            bg: PackedColor::pack(self.attrs.bg),
            underline_color: PackedOptionColor::pack(self.attrs.underline_color),
            flags,
            width: 1,
            border_id: self.attrs.border_id,
        };

        let mut rest = run;
        while !rest.is_empty() {
            if self.pending_wrap {
                self.resolve_pending_wrap();
            }
            let (col, row) = (self.cursor.col, self.cursor.row);
            if col >= cols {
                // Not a state the cursor is kept in; let the general path
                // decide what it means.
                for &b in rest {
                    self.write_char(b as char);
                }
                return;
            }
            let n = rest.len().min(cols - col);
            // Same invariant as the per-character path: halves of wide pairs
            // orphaned at the segment edges are blanked before the overwrite.
            self.active_grid_mut().split_wide_chars_with_pen(
                row,
                col,
                col + n,
                pen.bg,
                pen.border_id,
            );
            self.active_grid_mut()
                .write_ascii(col, row, &rest[..n], &pen);
            self.triggers.mark_written(row, col, col + n);
            self.cursor.col = col + n;
            if self.cursor.col >= cols {
                // Delayed autowrap: stay in the last column, wrap on the
                // next character.
                self.cursor.col = cols - 1;
                self.pending_wrap = true;
            }
            rest = &rest[n..];
        }
    }

    /// Fill the rest of the cursor's row, up to `max` times, with copies of
    /// the character `c` just printed there, and return how many were
    /// written. REP uses it so a long repeat costs one print per row. Writes
    /// nothing whenever a print could differ from a copy of the last one.
    pub(super) fn copy_print_across_row(&mut self, c: char, max: usize) -> usize {
        // Regional indicators pair with each other, so no two prints match.
        if grapheme::is_regional_indicator(c)
            || self.pending_wrap
            || self.modes.insert_mode
            || self.margins.use_lr_margins
            || !self.modes.auto_wrap
            || debug::is_enabled(debug::DebugLevel::Trace)
            || per_char_print_for_tests()
        {
            return 0;
        }
        let stored = if self.unicode_state.normalization_form.is_none() {
            c
        } else {
            let normalized = self.unicode_state.normalization_form.normalize_char(c);
            match normalized.chars().next() {
                Some(first) if normalized.chars().count() == 1 => first,
                _ => return 0,
            }
        };
        let (cols, _rows) = self.size();
        let (col, row) = (self.cursor.col, self.cursor.row);
        let Some((from, _)) = self.last_written_cell(cols).filter(|&(_, r)| r == row) else {
            return 0;
        };
        let Some(base) = self.active_grid().get(from, row) else {
            return 0;
        };
        let width = base.width();
        // Only a cell the print made on its own: not one it attached to.
        if base.c != stored || base.combining.is_some() || width == 0 || from + width != col {
            return 0;
        }
        let n = max.min((cols - col) / width);
        if n == 0 {
            return 0;
        }
        let pattern: Vec<Cell> = (from..col)
            .filter_map(|i| self.active_grid().get(i, row).cloned())
            .collect();
        let end = col + n * width;
        let (bg, border_id) = (pattern[0].bg, self.attrs.border_id);
        self.active_grid_mut()
            .split_wide_chars_with_pen(row, col, end, bg, border_id);
        // `set`, not `row_mut`: the row is written only as far as the copies.
        for (at, cell) in (col..end).zip(pattern.iter().cycle()) {
            self.active_grid_mut().set(at, row, cell.clone());
        }
        self.triggers.mark_written(row, col, end);
        self.cursor.col = end;
        if end >= cols {
            self.cursor.col = cols - 1;
            self.pending_wrap = true;
        }
        n
    }

    /// Perform the wrap a character written in the last column left
    /// pending (DECAWM): mark the row wrapped and move to the start of the
    /// next row, scrolling the region when the cursor is at its bottom.
    fn resolve_pending_wrap(&mut self) {
        let (cols, rows) = self.size();
        let was_outside_lr = self.margins.use_lr_margins
            && (self.cursor.col < self.margins.left_margin
                || self.cursor.col > self.margins.right_margin);

        // Mark the current row as wrapped (line continues to next row); a
        // line between partial margins is not a whole row
        let current_row = self.cursor.row;
        let whole_rows = self.margins.partial_columns(cols).is_none();
        self.active_grid_mut()
            .set_line_wrapped(current_row, whole_rows);

        // Move to left margin or column 0
        self.cursor.col = if self.margins.use_lr_margins {
            self.margins.left_margin.min(cols.saturating_sub(1))
        } else {
            0
        };
        if self.cursor.row == self.margins.scroll_region_bottom && !was_outside_lr {
            let scroll_top = self.margins.scroll_region_top;
            let scroll_bottom = self.margins.scroll_region_bottom;
            debug::log_scroll("wrap-pending-advance", scroll_top, scroll_bottom, 1);
            super::damage::row_operation_ctx(self)
                .scroll
                .scroll_region_up_tracked(1, scroll_top, scroll_bottom);
            // Cursor remains at bottom of region
        } else {
            self.cursor.row += 1;
            if self.cursor.row >= rows {
                self.cursor.row = rows - 1;
            }
        }
        self.pending_wrap = false;
    }

    /// Write a character to the terminal at the current cursor position
    pub(super) fn write_char(&mut self, c: char) {
        // Apply ACS (Alternate Character Set) translation when the active charset
        // is DEC Special / Line Drawing.  Only printable ASCII chars are mapped;
        // control characters pass through unchanged so CR/LF/etc. still work.
        let c = if c.is_ascii_graphic() {
            self.active_charset().translate(c)
        } else {
            c
        };

        let (cols, _rows) = self.size();

        // ASCII fast lane: printable ASCII with the plain charset active needs
        // none of the Unicode machinery below. Combining marks and regional
        // indicators are never ASCII, so skipping those checks is exact, not
        // approximate.
        if matches!(c, ' '..='~') && self.active_charset() == Charset::Ascii {
            self.write_normal_cell_known_width(c, 1, cols);
            return;
        }
        // C0 controls are never regional indicators or combining marks
        // either, so they go straight to their handling below.
        if c.is_ascii_control() {
            self.write_control(c, cols);
            return;
        }

        // Handle regional indicator pairs (flag emoji like 🇺🇸)
        // When the second regional indicator arrives, combine it with the first
        if grapheme::is_regional_indicator(c) {
            self.try_combine_regional_indicator(c, cols);
            return;
        }

        // Handle combining characters (variation selectors, ZWJ, skin tone
        // modifiers) and ZWJ-sequence continuations: these attach to the
        // previous cell instead of creating a new cell.
        if self.try_apply_combining_mark(c, cols) {
            return;
        }

        self.write_control(c, cols);
    }

    /// Handle CR, LF, TAB and BS; ignore other control characters; write
    /// anything else as a normal cell.
    fn write_control(&mut self, c: char, cols: usize) {
        // Handle special characters
        match c {
            '\r' => {
                // Carriage return moves to left margin when DECLRMM is enabled
                self.cursor.col = self
                    .margins
                    .return_col(self.cursor.col, self.modes.origin_mode)
                    .min(cols.saturating_sub(1));
                // CR clears pending wrap
                self.pending_wrap = false;
                self.charset_state.printed_in_last_column = false;
                return;
            }
            '\n' | '\x0b' | '\x0c' => {
                // Judged before LNM moves the column
                let outside_lr_margin = self.margins.excludes_col(self.cursor.col);
                // LNM (Line Feed/New Line Mode): when enabled, LF does CR+LF
                if self.modes.line_feed_new_line_mode {
                    // Do carriage return first
                    self.cursor.col = self
                        .margins
                        .return_col(self.cursor.col, self.modes.origin_mode)
                        .min(cols.saturating_sub(1));
                }
                // VT spec behavior: Line feed moves cursor down. If at bottom of scroll region, scroll the region.
                // Per VT220 manual: "Index (IND) moves the cursor down one line in the same column.
                // If the cursor is at the bottom margin, the screen performs a scroll up."
                let (_, rows) = self.size();
                let in_scroll_region = self.cursor.row >= self.margins.scroll_region_top
                    && self.cursor.row <= self.margins.scroll_region_bottom;
                // Outside left/right margins the scroll is ignored (iTerm2), to
                // avoid corrupting panes and status bars.
                if in_scroll_region
                    && self.cursor.row == self.margins.scroll_region_bottom
                    && !outside_lr_margin
                {
                    // At bottom of scroll region - scroll the region per VT spec
                    // The scroll is confined to the region boundaries, preserving content outside it
                    let top = self.margins.scroll_region_top;
                    let bottom = self.margins.scroll_region_bottom;
                    debug::log_scroll("newline-at-scroll-bottom", top, bottom, 1);
                    super::damage::row_operation_ctx(self)
                        .scroll
                        .feed_region_up_tracked(1, top, bottom);
                    // Cursor stays at scroll_region_bottom per VT spec
                } else {
                    // Not at scroll region bottom, or outside region - just move cursor down
                    self.cursor.row += 1;
                    if self.cursor.row >= rows {
                        self.cursor.row = rows - 1;
                    }
                }
                // LF/IND semantics clear pending wrap
                self.pending_wrap = false;
                self.charset_state.printed_in_last_column = false;
                return;
            }
            '\t' => {
                // Tab to next tab stop, stopping at the right margin
                let cols = self.margins.line_end(self.cursor.col, cols);
                let mut next_col = self.cursor.col + 1;
                while next_col < cols {
                    if self.tab_stops.get(next_col).copied().unwrap_or(false) {
                        break;
                    }
                    next_col += 1;
                }
                self.cursor.col = next_col.min(cols - 1);
                // Horizontal cursor movement clears pending wrap
                self.pending_wrap = false;
                self.charset_state.printed_in_last_column = false;
                return;
            }
            '\x08' => {
                // Backspace
                if self.cursor.col > self.margins.line_start(self.cursor.col) {
                    self.cursor.col -= 1;
                }
                // Horizontal movement clears pending wrap
                self.pending_wrap = false;
                self.charset_state.printed_in_last_column = false;
                return;
            }
            c if c.is_control() => {
                // Ignore other control characters
                return;
            }
            _ => {}
        }

        self.write_normal_cell(c, cols);
    }

    /// Write a normal (printable, non-combining) character cell,
    /// computing its display width first.
    fn write_normal_cell(&mut self, c: char, cols: usize) {
        let char_width =
            crate::unicode_width_config::char_width(c, &self.unicode_state.width_config);
        self.write_normal_cell_known_width(c, char_width, cols);
    }

    /// Write a normal (printable, non-combining) character cell whose width
    /// is already known (the ASCII fast lane knows it is 1).
    ///
    /// Handles pending-wrap resolution, wide-character wrapping, insert
    /// mode, the cell write itself (with wide-char spacer), and the
    /// delayed auto-wrap clamp at the right margin.
    fn write_normal_cell_known_width(&mut self, c: char, char_width: usize, cols: usize) {
        // If a wrap is pending from a prior write at the right margin, perform the wrap now
        if self.pending_wrap {
            self.resolve_pending_wrap();
        }

        // Where this line ends: the right margin when the cursor is inside it
        let end = self.margins.line_end(self.cursor.col, cols);

        // If wide character won't fit on current line, wrap first
        if wide_char_needs_wrap(char_width, self.cursor.col, end, self.modes.auto_wrap) {
            // Mark the current row as wrapped (line continues to next row)
            let current_row = self.cursor.row;
            let whole_rows = self.margins.partial_columns(cols).is_none();
            self.active_grid_mut()
                .set_line_wrapped(current_row, whole_rows);

            let outside_lr_margin = self.margins.excludes_col(self.cursor.col);

            // Wrap to left margin if DECLRMM is enabled
            self.cursor.col = if self.margins.use_lr_margins {
                self.margins.left_margin.min(cols.saturating_sub(1))
            } else {
                0
            };
            // VT spec behavior: scroll if at scroll region bottom
            let (_, rows) = self.size();
            if self.cursor.row == self.margins.scroll_region_bottom && !outside_lr_margin {
                let scroll_top = self.margins.scroll_region_top;
                let scroll_bottom = self.margins.scroll_region_bottom;
                super::damage::row_operation_ctx(self)
                    .scroll
                    .scroll_region_up_tracked(1, scroll_top, scroll_bottom);
                // Cursor stays at scroll_region_bottom
            } else {
                self.cursor.row += 1;
                if self.cursor.row >= rows {
                    self.cursor.row = rows - 1;
                }
            }
        }

        // Write the character with appropriate wide_char flag
        let mut cell_flags = self.attrs.flags;
        if char_width == 2 {
            cell_flags.set_wide_char(true);
        }
        // Apply current hyperlink ID
        cell_flags.hyperlink_id = self.hyperlink_state.current_hyperlink_id;
        // Apply character protection (DECSCA)
        cell_flags.set_guarded(self.modes.char_protected);
        // A wide character stores a masked variant of the pen on each half;
        // a cell this write blanks (insert mode, a half-overwritten pair)
        // takes the pen whole.
        let pen_border_id = self.attrs.border_id;
        let (base_border_id, spacer_border_id) = if char_width == 2 {
            self.pen_wide_pair()
        } else {
            (pen_border_id, 0)
        };

        let cell = Cell {
            c,
            combining: None,
            fg: PackedColor::pack(self.attrs.fg),
            bg: PackedColor::pack(self.attrs.bg),
            underline_color: PackedOptionColor::pack(self.attrs.underline_color),
            flags: cell_flags,
            width: char_width as u8,
            border_id: base_border_id,
        };

        let cursor_col = self.cursor.col;
        let cursor_row = self.cursor.row;
        let end = self.margins.line_end(cursor_col, cols);

        // Without autowrap a wide character has no room in the last column,
        // and half of one must never be stored.
        if char_width == 2 && cursor_col + 1 >= end {
            return;
        }

        // If insert mode (IRM) is enabled, insert space by shifting chars right
        if self.modes.insert_mode {
            let blank = self.insert_bg();
            self.active_grid_mut().insert_chars_before(
                cursor_col,
                cursor_row,
                char_width,
                end,
                blank,
                pen_border_id,
            );
            self.triggers.mark_shifted(cursor_row, cursor_col);
        }

        // A wide character this one half overwrites is blanked.
        let bg = cell.bg;
        self.active_grid_mut().split_wide_chars_with_pen(
            cursor_row,
            cursor_col,
            cursor_col + char_width.max(1),
            bg,
            pen_border_id,
        );
        self.active_grid_mut().set(cursor_col, cursor_row, cell);
        // New text landed: render damage plus trigger scan
        self.triggers
            .mark_written(cursor_row, cursor_col, cursor_col + char_width.max(1));

        // Advance cursor by character width
        self.cursor.col += char_width;

        // If it's a wide character, fill the next cell with a spacer
        if char_width == 2 && self.cursor.col - 1 < cols {
            let mut spacer_flags = self.attrs.flags;
            spacer_flags.set_wide_char_spacer(true);
            // Protected with its base, so a selective erase keeps the pair.
            spacer_flags.set_guarded(self.modes.char_protected);
            // Apply hyperlink ID to spacer as well
            spacer_flags.hyperlink_id = self.hyperlink_state.current_hyperlink_id;

            let spacer = Cell {
                c: ' ', // Spacer character
                combining: None,
                fg: PackedColor::pack(self.attrs.fg),
                bg: PackedColor::pack(self.attrs.bg),
                underline_color: PackedOptionColor::pack(self.attrs.underline_color),
                flags: spacer_flags,
                width: 1, // Spacers always have width 1
                border_id: spacer_border_id,
            };
            let spacer_col = self.cursor.col - 1;
            let spacer_row = self.cursor.row;
            self.active_grid_mut().set(spacer_col, spacer_row, spacer);
            // Spacer is on same row, already marked dirty above
        }

        // Delayed autowrap: a character (narrow or wide) that ends in the
        // last column leaves the cursor there with the wrap pending, so the
        // next character starts the next row instead of overwriting it (a
        // wide character's spacer included).
        if self.cursor.col >= end {
            self.cursor.col = end - 1;
            if self.modes.auto_wrap {
                self.pending_wrap = true;
            } else {
                self.charset_state.printed_in_last_column = true;
            }
        }
    }

    /// The cell holding the character written last, where a combining
    /// mark attaches: the cell before the cursor, or the cursor's own cell
    /// while a wrap is pending or after a print into the last column with
    /// autowrap off (the cursor stays on the character it wrote there). A wide
    /// character's spacer resolves to the wide character. `None` when there is
    /// no cell before the cursor on its row.
    fn last_written_cell(&self, cols: usize) -> Option<(usize, usize)> {
        let (col, row) = (self.cursor.col, self.cursor.row);
        let on_cursor = self.pending_wrap || self.charset_state.printed_in_last_column;
        let (prev_col, prev_row) = if on_cursor {
            (col.min(cols - 1), row)
        } else if col > 0 {
            (col - 1, row)
        } else {
            return None;
        };
        if !self
            .active_grid()
            .get(prev_col, prev_row)?
            .flags
            .wide_char_spacer()
        {
            return Some((prev_col, prev_row));
        }
        // A spacer: the wide character is one cell further left.
        if prev_col > 0 {
            Some((prev_col - 1, prev_row))
        } else if prev_row > 0 {
            Some((cols - 1, prev_row - 1))
        } else {
            None
        }
    }

    /// Attach a combining character (variation selector, ZWJ, skin tone
    /// modifier, combining mark) or a ZWJ-sequence continuation to the
    /// previous cell instead of creating a new one.
    ///
    /// Returns `true` when the character was consumed here.
    fn try_apply_combining_mark(&mut self, c: char, cols: usize) -> bool {
        // With per-code-point widths (`Terminal::set_codepoint_widths`) a
        // skin tone modifier is a character of its own, and nothing that
        // attaches to a cell changes its width.
        let codepoint_widths = self.unicode_state.codepoint_widths;
        let role = attach_role(c, codepoint_widths);
        if role == AttachRole::Mark {
            // The cell of the character written last; in column 0 there is
            // nothing to attach to.
            let Some((target_col, target_row)) = self.last_written_cell(cols) else {
                return true;
            };

            let end = self.margins.line_end(target_col, cols);

            // Copy normalization form before mutable borrow
            let norm_form = self.unicode_state.normalization_form;

            // Add combining character to the target cell
            let mut widen = false;
            if let Some(target_cell) = self.active_grid_mut().get_mut(target_col, target_row) {
                // Every mark rescans the cluster, so the length must be bounded.
                if cell_is_full(target_cell) {
                    return true;
                }
                target_cell.combining_push(c);

                // Fast path: Kitty TGP placeholder cells (base char U+10EEEE)
                // encode an image ID via combining marks, not real text. Skip
                // NFC/NFKC normalization and grapheme width recalc — both
                // would allocate strings per combining mark and dominate the
                // cost of rendering an N×M placeholder rectangle (e.g., 40×20
                // = 800 cells × 3 diacritics = 2400 normalize calls).
                if target_cell.c == crate::graphics::placeholder::PLACEHOLDER_CHAR {
                    return true;
                }

                // Apply Unicode normalization if NFC or NFKC (composition forms)
                // This composes base + combining into precomposed form when possible
                if matches!(
                    norm_form,
                    crate::unicode_normalization_config::NormalizationForm::NFC
                        | crate::unicode_normalization_config::NormalizationForm::NFKC
                ) {
                    let grapheme = target_cell.get_grapheme();
                    let normalized = norm_form.normalize(&grapheme);
                    let mut chars = normalized.chars();
                    if let Some(base) = chars.next() {
                        target_cell.c = base;
                        target_cell.combining_replace(chars.collect());
                    }
                }

                // Recalculate width if needed (e.g., emoji with variation
                // selector). The cell only widens when there is room for the
                // spacer after it: a wide pair must never end the row
                // half-written, so at the last column the mark still attaches
                // but the cell keeps width 1. The widening itself runs once
                // the cell borrow ends (it needs the border table).
                widen = !codepoint_widths && cell_should_widen(target_cell, target_col, end);
            }

            if widen {
                let Some(spacer) = self.widen_cell_at(target_col, target_row) else {
                    return true;
                };
                self.active_grid_mut()
                    .set(target_col + 1, target_row, spacer);
                // The cursor still sits ON the just-planted spacer (the
                // base's write advanced past the base only). A wide
                // character's own write leaves the cursor past both of
                // its cells; the widened pair must leave it the same
                // way, or the next write lands on the spacer and the
                // half-overwrite algebra blanks the emoji base — the
                // emoji vanished under "ab<U+263A><U+FE0F>b".
                self.cursor.col += 1;
                // The bump can land the cursor at `cols` when the pair
                // ends exactly at the row end; apply the same delayed-
                // wrap clamp the normal write path uses, or the next
                // character writes out of bounds and is silently
                // dropped ("ab☺︎FE0Fb" on a 4-column grid).
                if self.cursor.col >= end {
                    self.cursor.col = end - 1;
                    if self.modes.auto_wrap {
                        self.pending_wrap = true;
                    } else {
                        self.charset_state.printed_in_last_column = true;
                    }
                }
            }

            self.triggers
                .mark_written(target_row, target_col, target_col + 2);
            return true;
        }

        // Check if the previous cell ends in a ZWJ - if so, this char is part of ZWJ sequence
        // and should be added as combining character (e.g., 👨 + ZWJ + 💻 = 👨‍💻).
        // With per-code-point widths an emoji after a ZWJ takes its own cells.
        if role != AttachRole::ZwjContinuation {
            return false;
        }

        if let Some((target_col, target_row)) = self.last_written_cell(cols) {
            // Only a ZWJ that ends the cell joins: an earlier one already
            // has its continuation. Only an emoji takes one, or the joined
            // cell would not widen.
            let continues_zwj =
                self.active_grid()
                    .get(target_col, target_row)
                    .is_some_and(|cell| {
                        cell.combining().last() == Some(&'\u{200D}')
                            && grapheme::is_emoji_base(cell.c)
                    });
            if !continues_zwj {
                return false;
            }
            let end = self.margins.line_end(target_col, cols);
            // Previous cell has ZWJ, add current char as combining
            let mut widen = false;
            if let Some(target_cell_mut) = self.active_grid_mut().get_mut(target_col, target_row) {
                if cell_is_full(target_cell_mut) {
                    return true;
                }
                target_cell_mut.combining_push(c);

                // Recalculate width if needed. As in the combining
                // path above, the cell only widens when the spacer
                // still fits on the row; the widening runs after the
                // borrow ends.
                widen = cell_should_widen(target_cell_mut, target_col, end);
            }
            if widen {
                if let Some(spacer) = self.widen_cell_at(target_col, target_row) {
                    self.active_grid_mut()
                        .set(target_col + 1, target_row, spacer);
                }
            }

            self.triggers
                .mark_written(target_row, target_col, target_col + 2);
            return true;
        }

        false
    }

    /// Handle a regional indicator character (flag emoji pairing).
    ///
    /// When the previous cell holds a lone regional indicator, `c` completes
    /// the pair: it is appended as a combining mark, the cell grows to width
    /// 2, and a spacer is written at the current position. Otherwise `c`
    /// starts a new potential pair via [`Self::write_regional_indicator_first`].
    /// Always consumes the character.
    fn try_combine_regional_indicator(&mut self, c: char, cols: usize) {
        // While a wrap is pending the previous indicator sits in the last
        // column with no room for the pair's second cell: take it to the next
        // row, or start a new pair there.
        if self.pending_wrap && !self.wrap_unpaired_indicator(cols) {
            return self.write_regional_indicator_first(c, cols);
        }
        // Check if previous cell is also a regional indicator (first half of a flag)
        // A pair never spans rows. An indicator left in the last column is
        // under the cursor, with no room for a pair.
        if self.cursor.col == 0 || self.charset_state.printed_in_last_column {
            return self.write_regional_indicator_first(c, cols);
        }
        let (prev_col, prev_row) = (self.cursor.col - 1, self.cursor.row);

        // Check if previous cell is a regional indicator without a pair yet
        let should_combine = if let Some(prev_cell) = self.active_grid().get(prev_col, prev_row) {
            is_unpaired_regional_indicator(prev_cell)
        } else {
            false
        };

        if should_combine {
            // Extract cursor position before mutable borrow
            let cursor_col = self.cursor.col;
            let cursor_row = self.cursor.row;

            // The flag becomes a wide pair: its border variants derive from
            // the set the first half already carries (the pen when it was
            // written), not from the pen now.
            let first_border_id = self
                .active_grid()
                .get(prev_col, prev_row)
                .map_or(0, |cell| cell.border_id);
            let pair = self.wide_pair_for(first_border_id);

            // Extract spacer cell properties from target cell first
            let spacer = if cursor_col < cols {
                self.active_grid()
                    .get(prev_col, prev_row)
                    .map(|cell| cell.spacer_after(pair.1))
            } else {
                None
            };

            if spacer.is_some() {
                self.make_room_for_spacer(cursor_col, cursor_row);
            }

            // The spacer overwrites the cursor's cell: blank a wide
            // character it half overwrites (before the indicator widens).
            let pen_border_id = self.attrs.border_id;
            if let Some(spacer) = &spacer {
                let bg = spacer.bg;
                self.active_grid_mut().split_wide_chars_with_pen(
                    cursor_row,
                    cursor_col,
                    cursor_col + 1,
                    bg,
                    pen_border_id,
                );
            }

            // Previous cell is a lone regional indicator - combine them
            if let Some(target_cell) = self.active_grid_mut().get_mut(prev_col, prev_row) {
                target_cell.combining_push(c);
                target_cell.width = 2;
                target_cell.flags.set_wide_char(true);
                target_cell.border_id = pair.0;
            }

            // Create spacer cell at current position
            if let Some(spacer) = spacer {
                self.active_grid_mut().set(cursor_col, cursor_row, spacer);
            }

            // Advance cursor past the spacer
            let end = self.margins.line_end(cursor_col, cols);
            self.cursor.col += 1;
            if self.cursor.col >= end {
                if self.modes.auto_wrap {
                    self.cursor.col = end - 1;
                    self.pending_wrap = true;
                } else {
                    self.cursor.col = end - 1;
                    self.charset_state.printed_in_last_column = true;
                }
            }

            self.triggers.mark_written(prev_row, prev_col, prev_col + 2);
            if cursor_row != prev_row {
                self.triggers
                    .mark_written(cursor_row, cursor_col, cursor_col + 1);
            }
            return;
        }
        // Previous cell is not a lone regional indicator
        // Continue to write this as the first of a new pair
        self.write_regional_indicator_first(c, cols);
    }

    /// Move a lone regional indicator waiting in the last column to the start
    /// of the next row, so its pair lands there whole. Returns `false`, with
    /// nothing changed, when there is none or the next line has no room for
    /// a pair.
    fn wrap_unpaired_indicator(&mut self, cols: usize) -> bool {
        let (col, row) = (self.cursor.col.min(cols - 1), self.cursor.row);
        let start = if self.margins.use_lr_margins {
            self.margins.left_margin.min(cols - 1)
        } else {
            0
        };
        if self.margins.line_end(start, cols) < start + 2 {
            return false;
        }
        let Some(first) = self
            .active_grid()
            .get(col, row)
            .filter(|cell| is_unpaired_regional_indicator(cell))
            .cloned()
        else {
            return false;
        };
        self.active_grid_mut().vacate(col, row);
        self.triggers.mark_written(row, col, col + 1);
        self.resolve_pending_wrap();

        let row = self.cursor.row;
        let end = self.margins.line_end(start, cols);
        let (bg, border_id) = (first.bg, self.attrs.border_id);
        if self.modes.insert_mode {
            let blank = self.insert_bg();
            self.active_grid_mut()
                .insert_chars_before(start, row, 1, end, blank, border_id);
            self.triggers.mark_shifted(row, start);
        }
        self.active_grid_mut()
            .split_wide_chars_with_pen(row, start, start + 1, bg, border_id);
        self.active_grid_mut().set(start, row, first);
        self.cursor.col = start + 1;
        true
    }

    /// Write the first regional indicator of a potential flag pair.
    /// This is written as a width-1 character initially. If followed by another
    /// regional indicator, they will be combined into a width-2 flag emoji.
    fn write_regional_indicator_first(&mut self, c: char, cols: usize) {
        // If a wrap is pending from a prior write at the right margin, perform the wrap now
        if self.pending_wrap {
            self.resolve_pending_wrap();
        }

        // Write the regional indicator as width 1 initially
        // (It will become width 2 if followed by another regional indicator)
        let mut cell_flags = self.attrs.flags;
        cell_flags.hyperlink_id = self.hyperlink_state.current_hyperlink_id;
        cell_flags.set_guarded(self.modes.char_protected);

        let pen_border_id = self.attrs.border_id;
        let cell = Cell {
            c,
            combining: None,
            fg: PackedColor::pack(self.attrs.fg),
            bg: PackedColor::pack(self.attrs.bg),
            underline_color: PackedOptionColor::pack(self.attrs.underline_color),
            flags: cell_flags,
            width: 1, // Initially width 1, will become 2 when paired
            border_id: pen_border_id,
        };

        let cursor_col = self.cursor.col;
        let cursor_row = self.cursor.row;

        let end = self.margins.line_end(cursor_col, cols);

        // If insert mode (IRM) is enabled, insert space by shifting chars right
        if self.modes.insert_mode {
            let blank = self.insert_bg();
            self.active_grid_mut().insert_chars_before(
                cursor_col,
                cursor_row,
                1,
                end,
                blank,
                pen_border_id,
            );
            self.triggers.mark_shifted(cursor_row, cursor_col);
        }

        let bg = cell.bg;
        self.active_grid_mut().split_wide_chars_with_pen(
            cursor_row,
            cursor_col,
            cursor_col + 1,
            bg,
            pen_border_id,
        );
        self.active_grid_mut().set(cursor_col, cursor_row, cell);
        self.triggers
            .mark_written(cursor_row, cursor_col, cursor_col + 1);

        // Advance cursor by 1
        self.cursor.col += 1;

        // Handle delayed autowrap
        if self.modes.auto_wrap && self.cursor.col >= end {
            self.cursor.col = end - 1;
            self.pending_wrap = true;
        } else if self.cursor.col >= end {
            self.cursor.col = end - 1;
            self.charset_state.printed_in_last_column = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_role_classifies_marks_continuations_and_standalone() {
        assert_eq!(attach_role('\u{FE0F}', false), AttachRole::Mark); // VS16
        assert_eq!(attach_role('\u{200D}', false), AttachRole::Mark); // ZWJ
        assert_eq!(attach_role('\u{1F3FD}', false), AttachRole::Mark); // skin tone
        assert_eq!(attach_role('\u{0301}', false), AttachRole::Mark); // combining acute
        assert_eq!(attach_role('\u{1F4BB}', false), AttachRole::ZwjContinuation);
        assert_eq!(attach_role('\u{2764}', false), AttachRole::ZwjContinuation);
        assert_eq!(attach_role('a', false), AttachRole::Standalone);
        assert_eq!(attach_role('\u{4E2D}', false), AttachRole::Standalone);
        // PM-026: conjoining jamo are zero-width and CCC-0, but a Hangul
        // syllable written as jamo only holds together if the medial/final
        // code points attach to the preceding choseong cell.
        assert_eq!(attach_role('\u{1161}', false), AttachRole::Mark); // jungseong A
        assert_eq!(attach_role('\u{11A8}', false), AttachRole::Mark); // jongseong KIYEOK
        assert_eq!(attach_role('\u{D7B0}', false), AttachRole::Mark); // extended jamo
        assert_eq!(attach_role('\u{1100}', false), AttachRole::Standalone); // choseong: wide
    }

    /// PM-026: with the default (no normalization), a decomposed é stays
    /// decomposed in the cell, and a jamo syllable keeps its medial in the
    /// choseong's cell — nothing is composed away, nothing vanishes.
    #[test]
    fn verbatim_storage_keeps_decomposed_and_jamo_graphemes() {
        let mut term = crate::terminal::Terminal::new(80, 24);
        term.process("e\u{0301}\u{1100}\u{1161}".as_bytes());
        let grid = term.active_grid();
        let e_cell = grid.get(0, 0).expect("cell exists");
        assert_eq!(e_cell.c, 'e');
        assert!(e_cell.combining_has('\u{0301}'), "acute stays a combining");
        let ga_cell = grid.get(1, 0).expect("cell exists");
        assert_eq!(ga_cell.c, '\u{1100}');
        assert!(
            ga_cell.combining_has('\u{1161}'),
            "jungseong rides the choseong cell"
        );
        assert_eq!(ga_cell.width(), 2, "the choseong keeps its wide width");
    }

    #[test]
    fn attach_role_codepoint_widths_demote_skin_tones_and_continuations() {
        assert_eq!(attach_role('\u{1F3FD}', true), AttachRole::Standalone);
        assert_eq!(attach_role('\u{1F4BB}', true), AttachRole::Standalone);
        assert_eq!(attach_role('\u{FE0F}', true), AttachRole::Mark);
        assert_eq!(attach_role('\u{200D}', true), AttachRole::Mark);
    }

    /// R3-001: a zero-width character with combining class 0 (Thai and
    /// Devanagari vowel signs, ZWNJ, emoji tags) joins the previous cell.
    #[test]
    fn zero_width_characters_with_ccc_zero_are_kept() {
        let samples = [
            "\u{0e01}\u{0e34}\u{0e19} \u{0e17}\u{0e35}\u{0e48}\u{0e19}\u{0e35}\u{0e48}",
            "\u{0926}\u{0941}\u{0928}\u{093f}\u{092f}\u{093e} \u{0915}\u{0948}\u{0938}\u{0947}",
            "\u{0e81}\u{0eb4}\u{0e99}",
            "\u{0a97}\u{0ac1}\u{0a9c}\u{0ab0}\u{0abe}\u{0aa4}\u{0ac0}",
            "\u{0645}\u{06cc}\u{200c}\u{062e}",
            "\u{1f3f4}\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}.",
        ];
        for sample in samples {
            let mut term = Terminal::new(30, 2);
            term.process(sample.as_bytes());
            let line: String = (0..30)
                .filter_map(|col| term.active_grid().get(col, 0))
                .filter(|cell| !cell.flags.wide_char_spacer())
                .map(|cell| cell.get_grapheme())
                .collect();
            assert_eq!(line.trim_end(), sample);
        }
    }

    #[test]
    fn zero_width_mark_takes_no_cell() {
        let mut term = Terminal::new(12, 1);
        term.process("abcdef\r\u{0e01}\u{0e34}".as_bytes());
        assert_eq!(
            term.active_grid().get(0, 0).unwrap().get_grapheme(),
            "\u{0e01}\u{0e34}"
        );
        assert_eq!(term.active_grid().get(1, 0).unwrap().c, 'b');
        assert_eq!(term.cursor.col, 1);

        // Nothing before it on the row, and a C1 control: no cell is written.
        let mut term = Terminal::new(4, 2);
        term.process("\u{0e34}\u{0085}".as_bytes());
        assert_eq!(term.active_grid().get(0, 0).unwrap().get_grapheme(), " ");

        // With a wrap pending the mark joins the last column's character.
        let mut term = Terminal::new(2, 2);
        term.process("a\u{0e01}\u{0e34}b".as_bytes());
        assert_eq!(
            term.active_grid().get(1, 0).unwrap().get_grapheme(),
            "\u{0e01}\u{0e34}"
        );
        assert_eq!(term.active_grid().get(0, 1).unwrap().c, 'b');
    }

    /// R3-045: only a ZWJ that ends the previous cell joins the next emoji.
    #[test]
    fn emoji_after_a_zwj_sequence_takes_its_own_cell() {
        for (sample, col) in [
            ("\u{1F468}\u{200D}\u{1F469}\u{1F44B}X", 5),
            ("\u{1F469}\u{200D}\u{1F4BB}\u{1F44D}X", 5),
            ("\u{2764}\u{FE0F}\u{200D}\u{1F525}\u{1F44D}X", 5),
            (
                "\u{1F468}\u{200D}\u{1F469}\u{1F468}\u{200D}\u{1F469}\u{1F468}\u{200D}\u{1F469}X",
                7,
            ),
        ] {
            let mut term = Terminal::new(20, 2);
            term.process(sample.as_bytes());
            assert_eq!(term.cursor.col, col, "{sample:?}");
        }
        // A skin tone between the ZWJ sequence's members still continues it.
        let mut term = Terminal::new(20, 2);
        term.process("\u{1F468}\u{1F3FD}\u{200D}\u{1F4BB}X".as_bytes());
        assert_eq!(term.cursor.col, 3);
    }

    fn screen_rows(term: &Terminal, rows: usize) -> Vec<String> {
        let cols = term.size().0;
        (0..rows)
            .map(|row| {
                let line: String = (0..cols)
                    .filter_map(|col| term.active_grid().get(col, row))
                    .filter(|cell| !cell.flags.wide_char_spacer())
                    .map(|cell| cell.get_grapheme())
                    .collect();
                line.trim_end().to_string()
            })
            .collect()
    }

    const FLAG: &str = "\u{1F1FA}\u{1F1F8}";

    /// R3-096: a flag with one column left wraps as a whole.
    #[test]
    fn flag_in_the_last_column_wraps_as_a_whole() {
        let mut term = Terminal::new(9, 3);
        // The second half arrives under another pen; the pair keeps the first's.
        term.process("abcdefgh\x1b[31m\u{1F1FA}\x1b[32m\u{1F1F8}z".as_bytes());
        assert_eq!(
            screen_rows(&term, 2),
            ["abcdefgh".to_string(), format!("{FLAG}z")]
        );
        assert_eq!((term.cursor.col, term.cursor.row), (3, 1));
        assert!(term.active_grid().is_line_wrapped(0));
        let base = term.active_grid().get(0, 1).unwrap();
        assert_eq!(base.width(), 2);
        assert_eq!(base.fg, term.active_grid().get(1, 1).unwrap().fg);

        // On the bottom row the wrap scrolls.
        let mut term = Terminal::new(9, 2);
        term.process(format!("\r\nabcdefgh{FLAG}").as_bytes());
        assert_eq!(
            screen_rows(&term, 2),
            ["abcdefgh".to_string(), FLAG.to_string()]
        );

        // A one-column screen has no room for a pair anywhere.
        let mut term = Terminal::new(1, 3);
        term.process(FLAG.as_bytes());
        assert_eq!(term.active_grid().get(0, 0).unwrap().c, '\u{1F1FA}');
        assert_eq!(term.active_grid().get(0, 1).unwrap().c, '\u{1F1F8}');
    }

    /// R3-096, and VS16 widening: insert mode makes room for both columns.
    #[test]
    fn widening_in_insert_mode_keeps_the_text_to_the_right() {
        for emoji in [FLAG, "\u{263A}\u{FE0F}"] {
            let mut term = Terminal::new(14, 3);
            term.process(format!("abc\r\x1b[4h{emoji}").as_bytes());
            assert_eq!(screen_rows(&term, 1), [format!("{emoji}abc")]);
            assert_eq!(term.cursor.col, 2);
        }
        // And for a flag that wraps into existing text.
        let mut term = Terminal::new(9, 3);
        term.process(format!("\r\nxy\x1b[H\x1b[4habcdefgh\x1b[1;9H{FLAG}").as_bytes());
        assert_eq!(screen_rows(&term, 2)[1], format!("{FLAG}xy"));
    }

    #[test]
    fn wide_char_needs_wrap_only_for_wide_chars_at_the_last_column() {
        assert!(wide_char_needs_wrap(2, 79, 80, true));
        assert!(wide_char_needs_wrap(2, 80, 80, true));
        assert!(!wide_char_needs_wrap(2, 78, 80, true));
        assert!(!wide_char_needs_wrap(1, 79, 80, true));
        assert!(!wide_char_needs_wrap(2, 79, 80, false));
    }

    #[test]
    fn cell_should_widen_requires_wide_grapheme_narrow_cell_and_room() {
        let mut heart = Cell {
            c: '\u{2764}',
            width: 1,
            ..Cell::default()
        };
        assert!(!cell_should_widen(&heart, 0, 4), "bare heart is narrow");
        heart.combining_push('\u{FE0F}');
        assert!(cell_should_widen(&heart, 2, 4));
        assert!(!cell_should_widen(&heart, 3, 4), "no room for the spacer");
        heart.width = 2;
        assert!(!cell_should_widen(&heart, 0, 4), "already wide");
    }

    #[test]
    fn unpaired_regional_indicator_needs_no_combining_marks() {
        let mut flag = Cell {
            c: '\u{1F1FA}',
            ..Cell::default()
        };
        assert!(is_unpaired_regional_indicator(&flag));
        flag.combining_push('\u{1F1F8}');
        assert!(!is_unpaired_regional_indicator(&flag));
        let letter = Cell {
            c: 'U',
            ..Cell::default()
        };
        assert!(!is_unpaired_regional_indicator(&letter));
    }

    #[test]
    fn widen_with_spacer_marks_base_wide_and_inherits_colors() {
        let mut base = Cell {
            c: '\u{2764}',
            width: 1,
            ..Cell::default()
        };
        base.fg = PackedColor::pack(crate::color::Color::Rgb(1, 2, 3));
        base.border_id = 30;
        let spacer = widen_with_spacer(&mut base, (31, 32));
        assert_eq!(base.width, 2);
        assert!(base.flags.wide_char());
        assert!(spacer.flags.wide_char_spacer());
        assert!(!spacer.flags.wide_char());
        assert_eq!(spacer.c, ' ');
        assert_eq!(spacer.width, 1);
        assert_eq!(spacer.fg, base.fg);
        // Each half carries its own masked variant of the base's set.
        assert_eq!(base.border_id, 31);
        assert_eq!(spacer.border_id, 32);
    }
    use crate::color::Color;

    fn create_test_terminal() -> Terminal {
        Terminal::new(80, 24)
    }

    #[test]

    fn test_vs16_in_last_column_defers_widening() {
        let mut term = Terminal::new(4, 3);
        // x lands in the last column with wrap pending; VS16 must attach but
        // not widen, or the row ends in a spacerless width-2 cell.
        term.process("abcx\u{FE0F}".as_bytes());
        let cell = term.active_grid().get(3, 0).unwrap();
        assert_eq!(cell.width(), 1, "no room for the spacer: keep width 1");
        assert!(!cell.flags.wide_char());
        assert!(cell.combining_has('\u{FE0F}'));
    }

    #[test]
    fn test_vs16_expands_when_the_spacer_fits() {
        let mut term = Terminal::new(4, 3);
        term.process("a\u{FE0F}".as_bytes());
        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.width(), 2);
        assert!(cell.flags.wide_char());
        let spacer = term.active_grid().get(1, 0).unwrap();
        assert!(spacer.flags.wide_char_spacer());
    }

    #[test]
    fn test_vs16_widening_leaves_the_cursor_past_the_spacer() {
        // The widening plants the spacer and must advance the cursor past
        // it: with the cursor left ON the spacer, the next write trips the
        // half-overwrite algebra and blanks the emoji base ("ab<U+263A>
        // <U+FE0F>b" lost the emoji entirely).
        let mut term = Terminal::new(12, 4);
        term.process("ab".as_bytes());
        term.process("\u{263A}\u{FE0F}b".as_bytes());
        let grid = term.active_grid();
        let base = grid.get(2, 0).unwrap();
        assert_eq!(base.c, '\u{263A}');
        assert!(base.combining_has('\u{FE0F}'));
        assert_eq!(base.width(), 2);
        assert!(base.flags.wide_char());
        assert!(grid.get(3, 0).unwrap().flags.wide_char_spacer());
        assert_eq!(grid.get(4, 0).unwrap().c, 'b');
        assert_eq!(term.cursor.col, 5);
        // The widened pair survives a re-read through the same grid path
        // the FFI readback takes (base keeps its combining VS16).
        assert!(grid.get(2, 0).unwrap().combining_has('\u{FE0F}'));
    }

    #[test]
    fn test_vs16_widen_at_row_end_defers_the_next_char_to_the_next_row() {
        // The widen's cursor bump can land at `cols` when the pair ends
        // exactly at the row end; without the delayed-wrap clamp the next
        // character writes out of bounds and is silently dropped.
        let mut term = Terminal::new(4, 3);
        term.process("ab".as_bytes());
        term.process("\u{263A}\u{FE0F}b".as_bytes());
        let grid = term.active_grid();
        // The pair fills columns 2-3; 'b' must wrap to row 1 column 0,
        // not vanish into an out-of-bounds write.
        assert_eq!(grid.get(2, 0).unwrap().c, '\u{263A}');
        assert!(grid.get(3, 0).unwrap().flags.wide_char_spacer());
        assert_eq!(grid.get(0, 1).unwrap().c, 'b');
        assert_eq!(term.cursor.col, 1);
        assert_eq!(term.cursor.row, 1);
    }

    #[test]
    fn test_decaln_then_erase_blanks_every_column() {
        // DECALN fills the screen with a non-default cell; erase_span's
        // default-bg fast path trusts `row_used`, so a fill that forgets
        // to raise it makes EL a silent no-op on most columns.
        let mut term = Terminal::new(8, 3);
        term.process("\x1b#8".as_bytes());
        term.process("\x1b[2;1H\x1b[K".as_bytes());
        for col in 0..8 {
            assert_eq!(
                term.active_grid().get(col, 1).unwrap().c,
                ' ',
                "column {col} of row 1 still holds the DECALN 'E' after EL"
            );
        }
        // Rows outside the erased one keep their 'E's.
        assert_eq!(term.active_grid().get(0, 0).unwrap().c, 'E');
        assert_eq!(term.active_grid().get(0, 2).unwrap().c, 'E');
    }

    #[test]
    fn test_write_char_basic() {
        let mut term = create_test_terminal();
        term.write_char('A');

        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.c, 'A');
        assert_eq!(term.cursor.col, 1);
        assert_eq!(term.cursor.row, 0);
    }

    #[test]
    fn emoji_sequences_keep_their_own_widths_with_codepoint_widths() {
        fn terminal() -> Terminal {
            let mut term = Terminal::new(10, 3);
            term.set_codepoint_widths(true);
            term
        }

        // VS16 does not widen the heart: one column, as wcwidth counts it,
        // and the next character lands right after it.
        let mut term = terminal();
        term.process("\u{2764}\u{FE0F}xyz".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(0, 0).unwrap().get_grapheme(), "\u{2764}\u{FE0F}");
        assert_eq!(grid.get(0, 0).unwrap().width(), 1);
        assert_eq!(grid.row_text(0).trim_end(), "\u{2764}\u{FE0F}xyz");
        assert_eq!(term.cursor.col, 4);

        // After a ZWJ the next emoji takes its own cells: 2 + 0 + 2 columns.
        let mut term = terminal();
        term.process("\u{1F468}\u{200D}\u{1F4BB}x".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(0, 0).unwrap().get_grapheme(), "\u{1F468}\u{200D}");
        assert_eq!(grid.get(2, 0).unwrap().c, '\u{1F4BB}');
        assert_eq!(grid.get(4, 0).unwrap().c, 'x');
        assert_eq!(term.cursor.col, 5);

        // A narrow base joined by ZWJ does not widen either.
        let mut term = terminal();
        term.process("\u{2764}\u{FE0F}\u{200D}\u{1F525}x".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(0, 0).unwrap().width(), 1);
        assert_eq!(grid.get(1, 0).unwrap().c, '\u{1F525}');
        assert_eq!(grid.get(3, 0).unwrap().c, 'x');

        // A skin tone modifier is a wide character of its own.
        let mut term = terminal();
        term.process("\u{1F44D}\u{1F3FD}x".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(2, 0).unwrap().c, '\u{1F3FD}');
        assert_eq!(grid.get(4, 0).unwrap().c, 'x');
        assert_eq!(term.cursor.col, 5);

        // A combining mark still attaches, and a flag is still one
        // two-column cell. Storage is verbatim (PM-026).
        let mut term = terminal();
        term.process("e\u{301}\u{1F1FA}\u{1F1F8}x".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(0, 0).unwrap().get_grapheme(), "e\u{301}");
        assert_eq!(grid.get(1, 0).unwrap().get_grapheme(), "\u{1F1FA}\u{1F1F8}");
        assert_eq!(grid.get(3, 0).unwrap().c, 'x');
    }

    #[test]
    fn codepoint_widths_are_off_by_default_and_survive_ris() {
        // The default counts grapheme clusters: VS16 widens the heart and a
        // skin tone modifier joins the cell before it.
        let mut term = Terminal::new(10, 3);
        assert!(!term.codepoint_widths());
        term.process("\u{2764}\u{FE0F}".as_bytes());
        assert_eq!(term.active_grid().get(0, 0).unwrap().width(), 2);
        term.process("\r\n\u{1F44D}\u{1F3FD}".as_bytes());
        assert_eq!(
            term.active_grid().get(0, 1).unwrap().get_grapheme(),
            "\u{1F44D}\u{1F3FD}"
        );

        term.set_codepoint_widths(true);
        term.process(b"\x1bc");
        assert!(term.codepoint_widths());
        term.process("\u{2764}\u{FE0F}".as_bytes());
        assert_eq!(term.active_grid().get(0, 0).unwrap().width(), 1);
    }

    #[test]
    fn test_write_char_ascii_fast_lane_pending_wrap() {
        let mut term = create_test_terminal();
        // Fill the first row to the last column; the ASCII fast lane must
        // still run the delayed auto-wrap tail, not skip it.
        for _ in 0..79 {
            term.write_char('x');
        }
        assert_eq!(term.cursor.col, 79);
        assert!(!term.pending_wrap);

        term.write_char('y'); // 80th printable ASCII char
        assert_eq!(term.cursor.col, 79);
        assert!(term.pending_wrap);

        term.write_char('z'); // resolves the pending wrap onto row 1
        assert_eq!(term.cursor.col, 1);
        assert_eq!(term.cursor.row, 1);
        assert!(!term.pending_wrap);

        let cell = term.active_grid().get(79, 0).unwrap();
        assert_eq!(cell.c, 'y');
        let cell = term.active_grid().get(0, 1).unwrap();
        assert_eq!(cell.c, 'z');
    }

    #[test]
    fn test_write_char_dec_line_drawing_bypasses_fast_lane() {
        // The fast lane must not fire when a translating charset is active.
        let mut term = create_test_terminal();
        term.charset_state.g1_charset = Charset::DecLineDrawing;
        term.charset_state.active_g = 1; // SO
        term.write_char('q');
        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.c, '─');

        // With the plain charset active the same byte writes literally.
        term.charset_state.active_g = 0; // SI
        term.write_char('q');
        let cell = term.active_grid().get(1, 0).unwrap();
        assert_eq!(cell.c, 'q');
    }

    #[test]
    fn test_write_char_carriage_return() {
        let mut term = create_test_terminal();
        term.write_char('A');
        term.write_char('B');
        term.write_char('C');
        assert_eq!(term.cursor.col, 3);

        term.write_char('\r');
        assert_eq!(term.cursor.col, 0);
        assert_eq!(term.cursor.row, 0);
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_carriage_return_with_lr_margins() {
        let mut term = create_test_terminal();
        term.margins.use_lr_margins = true;
        term.margins.left_margin = 5;
        term.margins.right_margin = 75;

        term.cursor.col = 10;
        term.write_char('\r');

        assert_eq!(term.cursor.col, 5); // Should move to left margin
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_line_feed() {
        let mut term = create_test_terminal();
        term.cursor.col = 5;
        term.write_char('\n');

        assert_eq!(term.cursor.col, 5); // Column unchanged
        assert_eq!(term.cursor.row, 1); // Row advanced
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_line_feed_new_line_mode() {
        let mut term = create_test_terminal();
        term.modes.line_feed_new_line_mode = true;
        term.cursor.col = 5;
        term.write_char('\n');

        assert_eq!(term.cursor.col, 0); // CR+LF behavior
        assert_eq!(term.cursor.row, 1);
    }

    #[test]
    fn test_write_char_line_feed_at_scroll_bottom() {
        let mut term = create_test_terminal();
        term.margins.scroll_region_top = 0;
        term.margins.scroll_region_bottom = 23;
        term.cursor.row = 23;

        // Write some content in first row
        term.cursor.row = 0;
        term.write_char('X');

        // Go to bottom and trigger scroll
        term.cursor.row = 23;
        term.write_char('\n');

        // Should stay at row 23 after scrolling
        assert_eq!(term.cursor.row, 23);

        // First row should be blank after scroll
        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.c, ' ');
    }

    #[test]
    fn test_write_char_tab() {
        let mut term = create_test_terminal();
        term.cursor.col = 0;

        // Default tab stops at every 8 columns
        term.write_char('\t');
        assert_eq!(term.cursor.col, 8);
        assert!(!term.pending_wrap);

        term.write_char('\t');
        assert_eq!(term.cursor.col, 16);
    }

    #[test]
    fn test_write_char_tab_at_end() {
        let mut term = create_test_terminal();
        term.cursor.col = 78;

        term.write_char('\t');
        assert_eq!(term.cursor.col, 79); // Clamped to last column
    }

    #[test]
    fn test_write_char_backspace() {
        let mut term = create_test_terminal();
        term.cursor.col = 5;

        term.write_char('\x08');
        assert_eq!(term.cursor.col, 4);
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_backspace_at_start() {
        let mut term = create_test_terminal();
        term.cursor.col = 0;

        term.write_char('\x08');
        assert_eq!(term.cursor.col, 0); // Stays at 0
    }

    #[test]
    fn test_write_char_control_chars_ignored() {
        let mut term = create_test_terminal();
        term.cursor.col = 5;

        // Test various control characters (except CR, LF, TAB, BS)
        term.write_char('\x01'); // SOH
        term.write_char('\x02'); // STX
        term.write_char('\x1B'); // ESC

        assert_eq!(term.cursor.col, 5); // Cursor unchanged

        let cell = term.active_grid().get(5, 0).unwrap();
        assert_eq!(cell.c, ' '); // No character written
    }

    #[test]
    fn test_write_char_wide_character() {
        let mut term = create_test_terminal();

        term.write_char('😀'); // Emoji (wide char)

        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.c, '😀');
        assert_eq!(cell.width, 2);
        assert!(cell.flags.wide_char());

        // Check spacer cell
        let spacer = term.active_grid().get(1, 0).unwrap();
        assert_eq!(spacer.c, ' ');
        assert!(spacer.flags.wide_char_spacer());

        assert_eq!(term.cursor.col, 2); // Cursor advanced by 2
    }

    #[test]
    fn test_write_char_wide_character_wrap() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.cursor.col = 79; // Last column

        term.write_char('😀'); // Wide char won't fit

        // Should wrap to next line
        assert_eq!(term.cursor.col, 2);
        assert_eq!(term.cursor.row, 1);

        // Character should be on second row
        let cell = term.active_grid().get(0, 1).unwrap();
        assert_eq!(cell.c, '😀');

        // First row should be marked as wrapped
        assert!(term.active_grid().is_line_wrapped(0));
    }

    #[test]
    fn a_wide_character_ending_in_the_last_column_leaves_the_wrap_pending() {
        let mut term = Terminal::new(6, 3);
        term.process("abcd中".as_bytes());
        assert_eq!(term.cursor.col, 5);
        assert!(term.pending_wrap);

        // The next character starts the next row; the spacer stays.
        term.process(b"x");
        let grid = term.active_grid();
        assert_eq!(grid.get(4, 0).unwrap().c, '中');
        assert!(grid.get(5, 0).unwrap().flags.wide_char_spacer());
        assert_eq!(grid.get(0, 1).unwrap().c, 'x');
        assert!(grid.is_line_wrapped(0));
        assert_eq!((term.cursor.col, term.cursor.row), (1, 1));

        // Without autowrap the cursor stays in the last column.
        let mut term = Terminal::new(6, 3);
        term.process("\x1b[?7labcd中".as_bytes());
        assert_eq!(term.cursor.col, 5);
        assert!(!term.pending_wrap);
    }

    #[test]
    fn a_combining_mark_during_the_pending_wrap_joins_the_last_column() {
        let mut term = Terminal::new(3, 3);
        term.process("abc\u{301}".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(1, 0).unwrap().get_grapheme(), "b");
        assert_eq!(grid.get(2, 0).unwrap().get_grapheme(), "c\u{301}"); // c + acute, verbatim
        assert!(term.pending_wrap);

        // A wide character in the last column takes the mark, not its spacer.
        let mut term = Terminal::new(6, 3);
        term.process("abcd中\u{301}".as_bytes());
        let grid = term.active_grid();
        assert_eq!(grid.get(4, 0).unwrap().get_grapheme(), "中\u{301}");
        assert!(grid.get(5, 0).unwrap().combining_is_empty());

        // A ZWJ continuation looks at the same cell.
        let mut term = Terminal::new(3, 3);
        term.process("ab\u{1F468}\u{200D}".as_bytes()); // the man wraps to row 1
        assert_eq!(
            term.active_grid().get(0, 1).unwrap().get_grapheme(),
            "\u{1F468}\u{200D}"
        );
    }

    #[test]
    fn a_regional_indicator_during_the_pending_wrap_starts_a_new_pair() {
        let mut term = Terminal::new(4, 3);
        term.process("aa\u{1F1FA}x\u{1F1F8}".as_bytes());
        let grid = term.active_grid();
        // The x in the last column stays; the second indicator wraps.
        assert_eq!(grid.get(2, 0).unwrap().get_grapheme(), "\u{1F1FA}");
        assert_eq!(grid.get(3, 0).unwrap().c, 'x');
        assert_eq!(grid.get(0, 1).unwrap().c, '\u{1F1F8}');
        assert_eq!((term.cursor.col, term.cursor.row), (1, 1));
    }

    #[test]
    fn test_write_char_pending_wrap() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;

        // Fill line to last column
        for _ in 0..80 {
            term.write_char('A');
        }

        assert_eq!(term.cursor.col, 79);
        assert!(term.pending_wrap);

        // Next character should trigger wrap
        term.write_char('B');
        assert_eq!(term.cursor.col, 1);
        assert_eq!(term.cursor.row, 1);
        assert!(!term.pending_wrap);

        let cell = term.active_grid().get(0, 1).unwrap();
        assert_eq!(cell.c, 'B');
    }

    #[test]
    fn test_write_char_no_auto_wrap() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = false;

        // Fill line to last column
        for _ in 0..80 {
            term.write_char('A');
        }

        assert_eq!(term.cursor.col, 79); // Stays at last column
        assert!(!term.pending_wrap);

        // Next character overwrites last cell
        term.write_char('B');
        assert_eq!(term.cursor.col, 79);
        assert_eq!(term.cursor.row, 0);

        let cell = term.active_grid().get(79, 0).unwrap();
        assert_eq!(cell.c, 'B');
    }

    #[test]
    fn test_write_char_insert_mode() {
        let mut term = create_test_terminal();
        term.modes.insert_mode = true;

        // Write some characters
        term.write_char('A');
        term.write_char('B');
        term.write_char('C');

        // Move back and insert
        term.cursor.col = 1;
        term.write_char('X');

        // Should have: A X B C (C shifted right)
        assert_eq!(term.active_grid().get(0, 0).unwrap().c, 'A');
        assert_eq!(term.active_grid().get(1, 0).unwrap().c, 'X');
        assert_eq!(term.active_grid().get(2, 0).unwrap().c, 'B');
        assert_eq!(term.active_grid().get(3, 0).unwrap().c, 'C');
    }

    #[test]
    fn test_write_char_with_attributes() {
        let mut term = create_test_terminal();

        // Set some attributes
        term.attrs.fg = Color::Rgb(255, 0, 0);
        term.attrs.bg = Color::Rgb(0, 255, 0);
        term.attrs.flags.set_bold(true);
        term.attrs.flags.set_italic(true);

        term.write_char('A');

        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.c, 'A');
        assert_eq!(cell.fg(), Color::Rgb(255, 0, 0));
        assert_eq!(cell.bg(), Color::Rgb(0, 255, 0));
        assert!(cell.flags.bold());
        assert!(cell.flags.italic());
    }

    #[test]
    fn test_write_char_with_hyperlink() {
        let mut term = create_test_terminal();
        let id = std::num::NonZeroU32::new(42).unwrap();
        term.hyperlink_state.current_hyperlink_id = Some(id);

        term.write_char('A');

        let cell = term.active_grid().get(0, 0).unwrap();
        assert_eq!(cell.flags.hyperlink_id, Some(id));
    }

    #[test]
    fn test_write_char_guarded() {
        let mut term = create_test_terminal();
        term.modes.char_protected = true;

        term.write_char('A');

        let cell = term.active_grid().get(0, 0).unwrap();
        assert!(cell.flags.guarded());
    }

    #[test]
    fn test_write_char_pending_wrap_clears_on_cr() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.pending_wrap = true;

        term.write_char('\r');
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_pending_wrap_clears_on_lf() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.pending_wrap = true;

        term.write_char('\n');
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_pending_wrap_clears_on_tab() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.pending_wrap = true;

        term.write_char('\t');
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_pending_wrap_clears_on_backspace() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.pending_wrap = true;

        term.write_char('\x08');
        assert!(!term.pending_wrap);
    }

    #[test]
    fn test_write_char_line_wrapping_marks() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;

        // Fill first line
        for _ in 0..80 {
            term.write_char('A');
        }

        assert!(term.pending_wrap);

        // Next char triggers wrap and marks line
        term.write_char('B');

        assert!(term.active_grid().is_line_wrapped(0));
        assert!(!term.active_grid().is_line_wrapped(1));
    }

    #[test]
    fn test_write_char_wide_at_scroll_bottom() {
        let mut term = create_test_terminal();
        term.margins.scroll_region_top = 0;
        term.margins.scroll_region_bottom = 23;
        term.cursor.row = 23;
        term.cursor.col = 79;
        term.modes.auto_wrap = true;

        // Write wide char that triggers wrap and scroll
        term.write_char('😀');

        // Should be on row 23 after scroll
        assert_eq!(term.cursor.row, 23);
        assert_eq!(term.cursor.col, 2);
    }

    #[test]
    fn test_write_char_cjk_characters() {
        let mut term = create_test_terminal();

        // Test various CJK characters (all wide)
        term.write_char('中'); // Chinese
        assert_eq!(term.cursor.col, 2);

        term.write_char('日'); // Japanese
        assert_eq!(term.cursor.col, 4);

        term.write_char('한'); // Korean
        assert_eq!(term.cursor.col, 6);

        // Verify all are marked as wide
        assert!(term.active_grid().get(0, 0).unwrap().flags.wide_char());
        assert!(term.active_grid().get(2, 0).unwrap().flags.wide_char());
        assert!(term.active_grid().get(4, 0).unwrap().flags.wide_char());
    }

    #[test]
    fn test_write_char_insert_mode_wide_char() {
        let mut term = create_test_terminal();
        term.modes.insert_mode = true;

        term.write_char('A');
        term.write_char('B');

        term.cursor.col = 1;
        term.write_char('😀');

        // Should insert wide char (shifts by 2)
        assert_eq!(term.active_grid().get(0, 0).unwrap().c, 'A');
        assert_eq!(term.active_grid().get(1, 0).unwrap().c, '😀');
        assert!(term
            .active_grid()
            .get(2, 0)
            .unwrap()
            .flags
            .wide_char_spacer());
        assert_eq!(term.active_grid().get(3, 0).unwrap().c, 'B');
    }

    #[test]
    fn test_write_char_lf_with_lr_margins_outside() {
        let mut term = create_test_terminal();
        term.margins.use_lr_margins = true;
        term.margins.left_margin = 10;
        term.margins.right_margin = 70;
        term.margins.scroll_region_top = 0;
        term.margins.scroll_region_bottom = 23;

        // Position cursor outside left/right margins but in scroll region
        term.cursor.col = 5;
        term.cursor.row = 23;

        term.write_char('\n');

        // Should not scroll when outside LR margins (iTerm2 behavior)
        assert_eq!(term.cursor.row, 23); // Clamped to bottom
    }

    #[test]
    fn test_write_char_pending_wrap_with_lr_margins() {
        let mut term = create_test_terminal();
        term.modes.auto_wrap = true;
        term.margins.use_lr_margins = true;
        term.margins.left_margin = 10;
        term.margins.right_margin = 70;

        term.cursor.col = 79;
        term.pending_wrap = true;

        term.write_char('A');

        // Should wrap to left margin
        assert_eq!(term.cursor.col, 11);
        assert_eq!(term.cursor.row, 1);
    }

    /// Row `row`'s text, after checking that every wide character there
    /// has its spacer and every spacer its wide character.
    fn row_with_whole_wide_chars(term: &Terminal, row: usize) -> String {
        let grid = term.active_grid();
        let cells = grid.row(row).unwrap();
        for (col, cell) in cells.iter().enumerate() {
            if cell.flags.wide_char() && col + 1 < cells.len() {
                assert!(
                    cells[col + 1].flags.wide_char_spacer(),
                    "the wide character in column {col} lost its spacer"
                );
            }
            if cell.flags.wide_char_spacer() {
                assert!(
                    col > 0 && cells[col - 1].flags.wide_char(),
                    "the spacer in column {col} lost its wide character"
                );
            }
        }
        grid.row_text(row).trim_end().to_string()
    }

    #[test]
    fn overwriting_half_a_wide_character_blanks_the_other_half() {
        // The right half: X shows instead of hiding under the 中.
        let mut term = Terminal::new(6, 3);
        term.process("中\x1b[1;2HX".as_bytes());
        assert_eq!(row_with_whole_wide_chars(&term, 0), " X");
        // The left half, through the per-character path too.
        for text in ["中\x1b[1;1HX", "中\x1b[1;1H\u{e9}"] {
            let mut term = Terminal::new(6, 3);
            term.process(text.as_bytes());
            let first = text.chars().last().unwrap();
            assert_eq!(row_with_whole_wide_chars(&term, 0), first.to_string());
        }
        // A wide character over the right half of another.
        let mut term = Terminal::new(6, 3);
        term.process("中中\x1b[1;2H日".as_bytes());
        assert_eq!(row_with_whole_wide_chars(&term, 0), " 日");
        // Insert mode splits the wide character it is typed into.
        let mut term = Terminal::new(6, 3);
        term.process("a中b\x1b[1;3H\x1b[4hX".as_bytes());
        assert_eq!(row_with_whole_wide_chars(&term, 0), "a X b");
    }

    #[test]
    fn editing_half_a_wide_character_blanks_the_other_half() {
        // Columns: a 中 (spacer) b c, the cursor on the spacer or the 中.
        let cases = [
            ("\x1b[1;3H\x1b[P", "a bc"),   // DCH on the spacer
            ("\x1b[1;2H\x1b[P", "a bc"),   // DCH on the wide character
            ("\x1b[1;3H\x1b[@", "a   bc"), // ICH on the spacer
            ("\x1b[1;3H\x1b[X", "a  bc"),  // ECH on the spacer
            ("\x1b[1;2H\x1b[X", "a  bc"),  // ECH on the wide character
            ("\x1b[1;3H\x1b[K", "a"),      // EL 0 from the spacer
            ("\x1b[1;2H\x1b[1K", "   bc"), // EL 1 to the wide character
        ];
        for (edit, expected) in cases {
            let mut term = Terminal::new(8, 3);
            term.process(format!("a中bc{edit}").as_bytes());
            assert_eq!(row_with_whole_wide_chars(&term, 0), expected, "{edit:?}");
        }
        // ICH pushing a wide character half off the row blanks it.
        let mut term = Terminal::new(6, 3);
        term.process("abcd中\x1b[1;1H\x1b[@".as_bytes());
        assert_eq!(row_with_whole_wide_chars(&term, 0), " abcd");
        // A colored erase blanks the other half in its color.
        let mut term = Terminal::new(8, 3);
        term.process("a中bc\x1b[44m\x1b[1;3H\x1b[X".as_bytes());
        assert_eq!(
            term.active_grid().get(1, 0).unwrap().bg(),
            crate::color::Color::Named(crate::color::NamedColor::Blue)
        );
    }
}
