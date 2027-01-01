//! Screen and rendering types
//!
//! Provides types for selections, rendering hints, and line operations.

/// Selection mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMode {
    /// Character-by-character selection
    Character,
    /// Line-by-line selection
    Line,
    /// Rectangular block selection
    Block,
}

/// Selection state
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// Start position (col, row)
    pub start: (usize, usize),
    /// End position (col, row)
    pub end: (usize, usize),
    /// Selection mode
    pub mode: SelectionMode,
}

/// Damage region for incremental rendering
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DamageRegion {
    /// Top-left column
    pub left: usize,
    /// Top-left row
    pub top: usize,
    /// Bottom-right column (exclusive)
    pub right: usize,
    /// Bottom-right row (exclusive)
    pub bottom: usize,
}

/// Z-order layer for rendering
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ZLayer {
    /// Background layer
    Background = 0,
    /// Normal content
    Normal = 1,
    /// Overlays (e.g., selections)
    Overlay = 2,
    /// Cursor and UI elements
    Cursor = 3,
}

/// Animation hint for smooth transitions
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationHint {
    /// No animation
    None,
    /// Smooth scroll
    SmoothScroll,
    /// Fade in/out
    Fade,
    /// Cursor blink
    CursorBlink,
}

/// Priority for partial updates
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UpdatePriority {
    /// Lowest priority.
    Low = 0,
    /// Default priority.
    Normal = 1,
    /// Elevated priority.
    High = 2,
    /// Highest priority.
    Critical = 3,
}

/// Rendering hint for optimization
#[derive(Debug, Clone)]
pub struct RenderingHint {
    /// Damaged region that needs redrawing
    pub damage: DamageRegion,
    /// Z-order layer
    pub layer: ZLayer,
    /// Animation hint
    pub animation: AnimationHint,
    /// Update priority
    pub priority: UpdatePriority,
}

/// Line join result
#[derive(Debug, Clone)]
pub struct JoinedLines {
    /// The joined text
    pub text: String,
    /// Start row of joined section
    pub start_row: usize,
    /// End row of joined section (inclusive)
    pub end_row: usize,
    /// Number of lines joined
    pub lines_joined: usize,
}

/// Reflow statistics
#[derive(Debug, Clone)]
pub struct ReflowStats {
    /// Number of lines before reflow
    pub lines_before: usize,
    /// Number of lines after reflow
    pub lines_after: usize,
    /// Number of wrap points changed
    pub wraps_changed: usize,
}

/// HSV color representation
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorHSV {
    /// Hue (0-360 degrees)
    pub h: f32,
    /// Saturation (0.0-1.0)
    pub s: f32,
    /// Value/Brightness (0.0-1.0)
    pub v: f32,
}

/// HSL color representation
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorHSL {
    /// Hue (0-360 degrees)
    pub h: f32,
    /// Saturation (0.0-1.0)
    pub s: f32,
    /// Lightness (0.0-1.0)
    pub l: f32,
}

/// Color theme generation mode
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    /// Complementary color (opposite on color wheel)
    Complementary,
    /// Analogous colors (adjacent on color wheel)
    Analogous,
    /// Triadic colors (evenly spaced on color wheel)
    Triadic,
    /// Tetradic/square colors
    Tetradic,
    /// Split complementary
    SplitComplementary,
    /// Monochromatic (varying lightness)
    Monochromatic,
}

/// Generated color palette
#[derive(Debug, Clone)]
pub struct ColorPalette {
    /// Base color
    pub base: (u8, u8, u8),
    /// Generated colors based on theme mode
    pub colors: Vec<(u8, u8, u8)>,
    /// Theme mode used
    pub mode: ThemeMode,
}

/// Convert RGB to HSV
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> ColorHSV {
    let r = r as f32 / 255.0;
    let g = g as f32 / 255.0;
    let b = b as f32 / 255.0;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;

    let h = if delta == 0.0 {
        0.0
    } else if (max - r).abs() < f32::EPSILON {
        60.0 * (((g - b) / delta) % 6.0)
    } else if (max - g).abs() < f32::EPSILON {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };

    let h = if h < 0.0 { h + 360.0 } else { h };
    let s = if max == 0.0 { 0.0 } else { delta / max };
    let v = max;

    ColorHSV { h, s, v }
}

/// Convert HSV to RGB
pub fn hsv_to_rgb(hsv: ColorHSV) -> (u8, u8, u8) {
    let h = hsv.h.rem_euclid(360.0);
    let c = hsv.v * hsv.s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = hsv.v - c;

    let (r, g, b) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };

    (
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    )
}

/// Convert RGB to HSL
///
/// Thin adapter over the canonical `color_utils::Color::to_hsl` (QA-009):
/// rescales its 0-100 saturation/lightness to this type's 0-1 convention.
pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> ColorHSL {
    let (h, s, l) = crate::color::Color::Rgb(r, g, b).to_hsl();
    ColorHSL {
        h,
        s: s / 100.0,
        l: l / 100.0,
    }
}

/// Convert HSL to RGB
///
/// Thin adapter over the canonical `color_utils::Color::from_hsl` (QA-009).
pub fn hsl_to_rgb(hsl: ColorHSL) -> (u8, u8, u8) {
    crate::color::Color::from_hsl(hsl.h, hsl.s * 100.0, hsl.l * 100.0).to_rgb()
}

use crate::debug;
use crate::terminal::{Terminal, TerminalEvent};

impl Terminal {
    /// Drop the primary screen's saved lines, whichever screen is shown: what
    /// `CSI 3 J` does on the primary screen. Their images, bookmarks and
    /// command output rows go with them, zones and command rows are renumbered
    /// from the screen's first row, and a `ScreenCleared` event with
    /// `include_scrollback` is raised, also when there were no saved lines.
    /// The screens' contents and the cursor stay. Observers are called before
    /// this returns.
    ///
    /// This is the host's clear. A program's `CSI 3 J` on the alternate screen
    /// still leaves the primary's history alone, where tmux drops it.
    pub fn clear_primary_scrollback(&mut self) {
        self.graphics
            .graphics_store
            .detach_alternate_children_of_history();
        self.erase_primary_saved_lines();
        // The clear stamps the primary grid only; the alternate one must not
        // fall behind a generation a consumer already holds.
        self.sync_damage_generations();
        self.finish_applied_actions();
    }

    /// The one place the primary screen's saved lines are erased.
    pub(in crate::terminal) fn erase_primary_saved_lines(&mut self) {
        // Read first: the clear restarts the row numbers.
        let lines_dropped = self.grid.scrollback_len();
        let screen_top_row = self.grid.screen_top_row();
        self.grid.clear_scrollback();
        self.graphics.graphics_store.clear_scrollback_graphics();
        self.command_history_state
            .drop_output_rows_above(screen_top_row);
        self.triggers
            .drop_saved_bookmarks(&mut self.bookmarks_state, 0);
        self.events.push(TerminalEvent::ScreenCleared {
            include_scrollback: true,
            lines_dropped,
            screen_top_row,
            alternate: false,
        });
        debug::log(
            debug::DebugLevel::Debug,
            "CLEAR",
            "Cleared scrollback and its graphics",
        );
    }

    // === Feature 9: Line Wrapping Utilities ===

    /// Join wrapped lines starting from a given row
    ///
    /// Unwraps soft-wrapped lines into a single logical line.
    pub fn join_wrapped_lines(&self, start_row: usize) -> Option<JoinedLines> {
        let grid = self.active_grid();
        if start_row >= grid.rows() {
            return None;
        }

        // A row that continues below keeps its trailing blanks, which the
        // program put there; only the column a wide character left free when
        // it wrapped goes (tmux capture-pane -J parity).
        let row_text = |row: usize| {
            grid.row_without_pad(row)
                .map(crate::text_utils::cells_to_plain_text)
        };
        let mut lines = vec![row_text(start_row)?];
        let mut current_row = start_row;

        // Follow wrapped lines
        while current_row < grid.rows() - 1 && grid.is_line_wrapped(current_row) {
            current_row += 1;
            match row_text(current_row) {
                Some(text) => lines.push(text),
                None => break,
            }
        }

        Some(JoinedLines {
            text: lines.join(""),
            start_row,
            end_row: current_row,
            lines_joined: lines.len(),
        })
    }

    /// Get all logical lines (unwrapped) in the visible screen
    pub fn get_logical_lines(&self) -> Vec<String> {
        let grid = self.active_grid();
        let mut logical_lines = Vec::new();
        let mut row = 0;

        while row < grid.rows() {
            if let Some(joined) = self.join_wrapped_lines(row) {
                logical_lines.push(joined.text.trim_end().to_string());
                row = joined.end_row + 1;
            } else {
                row += 1;
            }
        }

        logical_lines
    }

    /// Check if a row starts a new logical line (not a continuation)
    pub fn is_line_start(&self, row: usize) -> bool {
        if row == 0 {
            return true;
        }
        let grid = self.active_grid();
        !grid.is_line_wrapped(row.saturating_sub(1))
    }

    /// Get a logical line by its row index
    ///
    /// Walks backwards to find the start of the logical line, then forward
    /// to collect the entire unwrapped content. This means calling with any
    /// physical row within a wrapped line returns the same full text.
    pub fn get_line_unwrapped(&self, row: usize) -> Option<String> {
        let grid = self.active_grid();
        // Walk backwards to find the start of the logical line
        let mut start = row;
        while start > 0 && grid.is_line_wrapped(start - 1) {
            start -= 1;
        }
        self.join_wrapped_lines(start).map(|j| j.text)
    }

    /// Get the word at the given position
    ///
    /// `col` is a display column. A column covered by a wide character —
    /// including its trailing spacer column — resolves to that character;
    /// multi-char grapheme clusters (emoji + ZWJ, combining marks) are kept
    /// whole. Defaults to the iTerm2 word set (`DEFAULT_WORD_CHARS`).
    pub fn get_word_at(&self, col: usize, row: usize, word_chars: Option<&str>) -> Option<String> {
        crate::text_utils::get_word_at(self.active_grid(), col, row, word_chars)
    }

    // === Feature 19: Custom Rendering Hints ===

    /// Add a rendering hint for the frontend
    pub fn add_rendering_hint(&mut self, hint: RenderingHint) {
        self.rendering.rendering_hints.push(hint);
    }

    /// Get all pending rendering hints and clear the list
    pub fn poll_rendering_hints(&mut self) -> Vec<RenderingHint> {
        std::mem::take(&mut self.rendering.rendering_hints)
    }

    /// Add a damage region
    pub fn add_damage_region(&mut self, left: usize, top: usize, right: usize, bottom: usize) {
        self.rendering.damage_regions.push(DamageRegion {
            left,
            top,
            right,
            bottom,
        });
    }

    /// Get all accumulated damage regions and clear the list
    pub fn poll_damage_regions(&mut self) -> Vec<DamageRegion> {
        std::mem::take(&mut self.rendering.damage_regions)
    }

    /// Get all damage regions without clearing
    pub fn get_damage_regions(&self) -> &[DamageRegion] {
        &self.rendering.damage_regions
    }

    /// Merge overlapping damage regions; disjoint ones stay separate
    pub fn merge_damage_regions(&mut self) {
        let mut merged: Vec<DamageRegion> = Vec::new();
        for mut region in std::mem::take(&mut self.rendering.damage_regions) {
            // A grown region can reach ones it did not touch before.
            while let Some(i) = merged.iter().position(|other| {
                region.left < other.right
                    && other.left < region.right
                    && region.top < other.bottom
                    && other.top < region.bottom
            }) {
                let other = merged.swap_remove(i);
                region.left = region.left.min(other.left);
                region.top = region.top.min(other.top);
                region.right = region.right.max(other.right);
                region.bottom = region.bottom.max(other.bottom);
            }
            merged.push(region);
        }
        self.rendering.damage_regions = merged;
    }

    /// Clear all damage regions
    pub fn clear_damage_regions(&mut self) {
        self.rendering.damage_regions.clear();
    }

    /// Get all rendering hints without clearing
    pub fn get_rendering_hints(&self, sort_by_priority: bool) -> Vec<RenderingHint> {
        let mut hints = self.rendering.rendering_hints.clone();
        if sort_by_priority {
            hints.sort_by_key(|hint| std::cmp::Reverse(hint.priority));
        }
        hints
    }

    /// Clear all rendering hints
    pub fn clear_rendering_hints(&mut self) {
        self.rendering.rendering_hints.clear();
    }

    // === Selection Management ===

    /// Set the current selection
    ///
    /// Coordinates are clamped to the grid: client-supplied columns and rows
    /// arrive unvalidated. `end.0` may equal `cols` (word selections report an
    /// exclusive end column).
    pub fn set_selection(
        &mut self,
        start: (usize, usize),
        end: (usize, usize),
        mode: SelectionMode,
    ) {
        let grid = self.active_grid();
        let (cols, rows) = (grid.cols(), grid.rows());
        let max_row = rows.saturating_sub(1);
        let start = (start.0.min(cols.saturating_sub(1)), start.1.min(max_row));
        let end = (end.0.min(cols), end.1.min(max_row));
        self.selection = Some(Selection { start, end, mode });
    }

    /// Get the current selection
    pub fn get_selection(&self) -> Option<Selection> {
        self.selection.clone()
    }

    /// Get the text content of the current selection
    pub fn get_selected_text(&self) -> Option<String> {
        let sel = self.selection.as_ref()?;
        let grid = self.active_grid();

        // Points are (col, row). A block spans the column range on every
        // row; a character selection runs from the earlier point to the
        // later one in reading order.
        let ((start_col, start_row), (end_col, end_row)) = match sel.mode {
            SelectionMode::Block => (
                (sel.start.0.min(sel.end.0), sel.start.1.min(sel.end.1)),
                (sel.start.0.max(sel.end.0), sel.start.1.max(sel.end.1)),
            ),
            _ if (sel.end.1, sel.end.0) < (sel.start.1, sel.start.0) => (sel.end, sel.start),
            _ => (sel.start, sel.end),
        };

        let mut text = String::new();
        for row in start_row..=end_row {
            // A soft wrap is no line break, except in a block selection. The
            // column a wide character left free there is no space.
            let joins = sel.mode != SelectionMode::Block && grid.is_line_wrapped(row);
            let line = match sel.mode {
                SelectionMode::Block => grid.row(row),
                _ => grid.row_without_pad(row),
            };
            let Some(line) = line else {
                continue;
            };
            match sel.mode {
                SelectionMode::Character => {
                    let row_start = if row == start_row { start_col } else { 0 };
                    let row_end = if row == end_row { end_col } else { usize::MAX };
                    if row_start >= line.len() {
                        continue;
                    }
                    text.push_str(&crate::text_utils::cols_text(line, row_start, row_end));
                }
                SelectionMode::Line => {
                    text.push_str(&crate::text_utils::cells_to_plain_text(line));
                }
                SelectionMode::Block => {
                    text.push_str(&crate::text_utils::cols_text(line, start_col, end_col));
                }
            }
            if row < end_row && !joins {
                text.push('\n');
            }
        }
        Some(text)
    }

    /// Select the word at the given position
    pub fn select_word_at(&mut self, col: usize, row: usize) {
        if let Some((start, end)) =
            crate::text_utils::select_word(self.active_grid(), col, row, None)
        {
            self.selection = Some(Selection {
                start,
                end,
                mode: SelectionMode::Character,
            });
        }
    }

    /// Select the word at the given position
    ///
    /// Returns the selection bounds as display columns
    /// `((start_col, start_row), (end_col, end_row))`, with `end_col`
    /// exclusive.
    pub fn select_word(
        &mut self,
        col: usize,
        row: usize,
        word_chars: Option<&str>,
    ) -> Option<((usize, usize), (usize, usize))> {
        let bounds = crate::text_utils::select_word(self.active_grid(), col, row, word_chars)?;
        self.selection = Some(Selection {
            start: bounds.0,
            end: bounds.1,
            mode: SelectionMode::Character,
        });
        Some(bounds)
    }

    /// Select the entire line at the given row
    pub fn select_line(&mut self, row: usize) {
        let grid = self.active_grid();
        let cols = grid.cols();
        self.selection = Some(Selection {
            start: (0, row),
            end: (cols, row),
            mode: SelectionMode::Line,
        });
    }

    /// Clear the current selection
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// Select a semantic region based on delimiters
    ///
    /// With `delimiters`, returns the text between the pair around the
    /// position, or None when the position is inside none; the selection is
    /// not touched. With None, selects the word at the position.
    pub fn select_semantic_region(
        &mut self,
        col: usize,
        row: usize,
        delimiters: Option<&str>,
    ) -> Option<String> {
        if let Some(delims) = delimiters {
            let grid = self.active_grid();
            return crate::text_utils::select_semantic_region(grid, col, row, delims);
        }
        let word = self.get_word_at(col, row, None)?;
        let (start, end) = crate::text_utils::select_word(self.active_grid(), col, row, None)?;
        self.selection = Some(Selection {
            start,
            end,
            mode: SelectionMode::Character,
        });
        Some(word)
    }

    // === Text Extraction ===

    /// Get text lines around a specific row (with context)
    ///
    /// # Arguments
    /// * `row` - The center row (0-based)
    /// * `context_before` - Number of lines before the row
    /// * `context_after` - Number of lines after the row
    ///
    /// Returns a vector of text lines.
    pub fn get_line_context(
        &self,
        row: usize,
        context_before: usize,
        context_after: usize,
    ) -> Vec<String> {
        let grid = self.active_grid();
        let mut lines = Vec::new();

        let start_row = row.saturating_sub(context_before);
        let end_row = (row + context_after).min(grid.rows() - 1);

        for r in start_row..=end_row {
            if let Some(line) = grid.row(r) {
                lines.push(crate::text_utils::cells_to_plain_text(line));
            }
        }

        lines
    }

    /// Get the paragraph at the given position
    ///
    /// A paragraph is defined as consecutive non-empty lines. An empty row,
    /// or a row outside the screen, is in none and gives an empty string.
    pub fn get_paragraph_at(&self, row: usize) -> String {
        let grid = self.active_grid();
        let blank = |line| {
            crate::text_utils::cells_to_plain_text(line)
                .trim()
                .is_empty()
        };
        if grid.row(row).is_none_or(blank) {
            return String::new();
        }
        let mut lines = Vec::new();

        // Find start of paragraph (search backwards)
        let mut start_row = row;
        while start_row > 0 {
            if let Some(line) = grid.row(start_row - 1) {
                if blank(line) {
                    break;
                }
                start_row -= 1;
            } else {
                break;
            }
        }

        // Find end of paragraph (search forwards)
        let mut end_row = row;
        while end_row < grid.rows() - 1 {
            if let Some(line) = grid.row(end_row + 1) {
                if blank(line) {
                    break;
                }
                end_row += 1;
            } else {
                break;
            }
        }

        // Collect paragraph lines
        for r in start_row..=end_row {
            if let Some(line) = grid.row(r) {
                lines.push(crate::text_utils::cells_to_plain_text(line));
            }
        }

        lines.join("\n")
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn selection_coordinates_clamp_to_grid_bounds() {
        let mut term = Terminal::new(4, 2);
        term.set_selection((10, 5), (99, 9), SelectionMode::Character);
        let sel = term.get_selection().expect("selection stored");
        assert_eq!(sel.start, (3, 1));
        assert_eq!(sel.end, (4, 1));
    }

    #[test]
    fn wide_char_column_selects_the_whole_character() {
        let mut term = Terminal::new(6, 1);
        term.process("日x".as_bytes());
        for (cols, expected) in [((0, 1), "日"), ((1, 2), "日"), ((2, 3), "x")] {
            term.set_selection((cols.0, 0), (cols.1, 0), SelectionMode::Character);
            assert_eq!(term.get_selected_text().as_deref(), Some(expected));
        }
    }
}
