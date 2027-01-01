//! Damage tracking (ARC-003): dirty rows, damage generations, trigger-tracked
//! scroll/insert/delete helpers, and dirty-range iteration.

use super::graphics::{
    adjust_graphics_for_scroll_down, adjust_graphics_for_scroll_up,
    adjust_graphics_for_scrolled_lines,
};
use super::trigger::TriggerScanCtx;
use super::{CommandHistoryState, Terminal, TriggerEngine};
use crate::color::Color;
use crate::graphics::GraphicsStore;
use crate::grid::erase::DEFAULT_BG;
use crate::grid::{Grid, RowShift};

/// The background of the cells a scroll or an edit blanks while the pen has
/// `current`. The host's default background, like the built-in one, leaves
/// default cells.
pub(super) fn blank_bg(current: Color, default_bg: Color) -> Color {
    if current == default_bg {
        DEFAULT_BG
    } else {
        current
    }
}

pub(super) struct TrackedRows<'a> {
    pub(super) grid: &'a mut Grid,
    pub(super) scan: TriggerScanCtx<'a>,
    graphics: &'a mut GraphicsStore,
    commands: &'a mut CommandHistoryState,
    /// The background and border pen of the cells a row operation blanks.
    bg: Color,
    border_id: u32,
    /// Set when left/right margins confine row operations to some columns
    columns: Option<(usize, usize)>,
}

pub(super) struct ScrollCtx<'a> {
    pub(super) rows: TrackedRows<'a>,
}

pub(super) struct RowOperationCtx<'a> {
    pub(super) scroll: ScrollCtx<'a>,
    pub(super) cursor: &'a mut crate::cursor::Cursor,
    pub(super) pending_wrap: &'a mut bool,
    pub(super) margins: &'a super::MarginState,
}

pub(super) fn row_operation_ctx(term: &mut Terminal) -> RowOperationCtx<'_> {
    let Terminal {
        grid,
        alt_grid,
        alt_screen_active,
        triggers,
        events,
        notifications_state,
        bookmarks_state,
        badge_state,
        attrs,
        graphics,
        cursor,
        pending_wrap,
        margins,
        theme,
        command_history_state,
        ..
    } = term;
    let active = if *alt_screen_active {
        &*alt_grid
    } else {
        &*grid
    };
    let columns = margins.partial_columns(active.cols());
    let ctx = ScrollCtx {
        rows: TrackedRows {
            grid: if *alt_screen_active { alt_grid } else { grid },
            scan: TriggerScanCtx {
                triggers,
                events,
                notifications: notifications_state,
                bookmarks: bookmarks_state,
                badge: badge_state,
                alt_screen: *alt_screen_active,
            },
            graphics: &mut graphics.graphics_store,
            commands: command_history_state,
            bg: blank_bg(attrs.bg, theme.default_bg),
            border_id: attrs.border_id,
            columns,
        },
    };
    RowOperationCtx {
        scroll: ctx,
        cursor,
        pending_wrap,
        margins,
    }
}

impl ScrollCtx<'_> {
    /// Scroll the active region up, preserving graphics and pending trigger rows.
    pub(super) fn scroll_region_up_tracked(&mut self, n: usize, top: usize, bottom: usize) {
        // Graphics stay put: an image is not cut at a margin.
        if self.rows.scroll_columns(n, top, bottom, true) {
            return;
        }
        self.rows.scroll_text_up(n, top, bottom);
        adjust_graphics_for_scroll_up(self.rows.grid, self.rows.graphics, n, top, bottom);
    }

    /// `n` line feeds at the bottom margin, of whole rows: the text scrolls a
    /// line at a time, the graphics once by the full count.
    pub(super) fn feed_lines_tracked(&mut self, n: usize, top: usize, bottom: usize) {
        let mut saved = 0;
        for _ in 0..n {
            if self.rows.grid.is_line_wrapped(bottom) {
                self.rows.grid.set_line_wrapped(bottom, false);
            }
            saved += self.rows.scroll_text_up(1, top, bottom);
        }
        adjust_graphics_for_scrolled_lines(
            self.rows.grid,
            self.rows.graphics,
            n,
            saved,
            top,
            bottom,
        );
    }

    /// [`ScrollCtx::scroll_region_up_tracked`] for a line feed or SU. The
    /// region's last row moves away from a continuation below the region, so
    /// its wrap ends. An autowrap scrolls without this: it has just marked
    /// that row, and the continuation follows it. A scroll of margin columns
    /// moves no whole row.
    pub(super) fn feed_region_up_tracked(&mut self, n: usize, top: usize, bottom: usize) {
        if self.rows.columns.is_none() && n > 0 && self.rows.grid.is_line_wrapped(bottom) {
            self.rows.grid.set_line_wrapped(bottom, false);
        }
        self.scroll_region_up_tracked(n, top, bottom);
    }

    /// Scroll the active region down, preserving graphics and pending trigger rows.
    pub(super) fn scroll_region_down_tracked(&mut self, n: usize, top: usize, bottom: usize) {
        if self.rows.scroll_columns(n, top, bottom, false) {
            return;
        }
        self.rows.scan_departing_trigger_rows(true, n, top, bottom);
        self.rows.grid.scroll_region_down_with_pen(
            n,
            top,
            bottom,
            self.rows.bg,
            self.rows.border_id,
        );
        adjust_graphics_for_scroll_down(self.rows.graphics, n, top, bottom);
        self.rows.scan.triggers.shift_pending(true, n, top, bottom);
        self.rows.scan.shift_marks(true, n, top, bottom, 0);
        let screen_top = self.rows.grid.screen_top_row();
        self.rows.shift_text_rows(true, n, top, bottom, screen_top);
    }
}

impl TrackedRows<'_> {
    /// Scroll the region's text, marks and pending trigger rows up, leaving
    /// the graphics to the caller. Returns the lines saved to the scrollback.
    fn scroll_text_up(&mut self, n: usize, top: usize, bottom: usize) -> usize {
        self.scan_departing_trigger_rows(false, n, top, bottom);
        let history = self.grid.total_lines_scrolled();
        let screen_top = self.grid.screen_top_row();
        self.grid
            .scroll_region_up_with_pen(n, top, bottom, self.bg, self.border_id);
        let saved = self.grid.total_lines_scrolled() - history;
        self.scan.shift_marks(false, n, top, bottom, saved);
        if saved > 0 {
            let stored = self.grid.scrollback_len();
            self.scan
                .triggers
                .drop_saved_bookmarks(self.scan.bookmarks, stored);
        }
        self.scan.triggers.shift_pending(false, n, top, bottom);
        // A scroll of the whole screen into the history, the common case,
        // moves no line's absolute row.
        let whole = top == 0 && bottom + 1 >= self.grid.rows();
        if !(whole && self.grid.screen_top_row() > screen_top) {
            self.shift_text_rows(false, n, top, bottom, screen_top);
        }
        saved
    }

    /// Move the zones and the command output rows with the lines of a row
    /// operation on the primary screen. `old_top` is the screen's first
    /// absolute row from before it.
    fn shift_text_rows(&mut self, down: bool, n: usize, top: usize, bottom: usize, old_top: usize) {
        let rows = self.grid.rows();
        if self.scan.alt_screen || rows == 0 {
            return;
        }
        let bottom = bottom.min(rows - 1);
        if n == 0 || top > bottom {
            return;
        }
        let shift = RowShift {
            top: old_top + top,
            bottom: old_top + bottom,
            n: n.min(bottom - top + 1),
            down,
            saved: self.grid.screen_top_row() - old_top,
        };
        self.grid.shift_zones(&shift);
        self.commands.map_output_rows(|start, end| match end {
            // Running: the next mark ends it.
            None => Some((shift.clamped_start(start), None)),
            // Printed nothing: the end stays above the start.
            Some(end) if start > end => {
                let start = shift.clamped_start(start);
                Some((start, Some(start.checked_sub(1)?)))
            }
            Some(end) => shift
                .range(start, end)
                .map(|(start, end)| (start, Some(end))),
        });
    }

    /// Do the row operation on the margin columns alone. `false` when whole
    /// rows move and the caller must do it.
    fn scroll_columns(&mut self, n: usize, top: usize, bottom: usize, up: bool) -> bool {
        let Some(columns) = self.columns else {
            return false;
        };
        let bottom = bottom.min(self.grid.rows().saturating_sub(1));
        // Only some columns move, so a pending row has nowhere to follow its
        // text to: scan all of the region's now.
        if top <= bottom {
            self.scan_departing_trigger_rows(false, bottom - top + 1, top, bottom);
        }
        self.grid
            .scroll_columns(n, (top, bottom), columns, up, self.bg, self.border_id);
        true
    }

    /// A departing row's match reports the visible row it occupied before
    /// the move (ARC-091).
    fn scan_departing_trigger_rows(&mut self, down: bool, n: usize, top: usize, bottom: usize) {
        let grid_rows = self.grid.rows();
        let departing = self
            .scan
            .triggers
            .take_departing(down, n, top, bottom, grid_rows);
        if departing.is_empty() {
            return;
        }
        TriggerEngine::scan_rows(self.grid, &mut self.scan, departing);
    }

    pub(super) fn insert_lines_tracked(&mut self, n: usize, row: usize, bottom: usize) {
        if self.scroll_columns(n, row, bottom, false) {
            return;
        }
        self.scan_departing_trigger_rows(true, n, row, bottom);
        self.grid
            .insert_lines_with_pen(n, row, bottom, self.bg, self.border_id);
        adjust_graphics_for_scroll_down(self.graphics, n, row, bottom);
        self.scan.triggers.shift_pending(true, n, row, bottom);
        self.scan.shift_marks(true, n, row, bottom, 0);
        let screen_top = self.grid.screen_top_row();
        self.shift_text_rows(true, n, row, bottom, screen_top);
    }

    pub(super) fn delete_lines_tracked(&mut self, n: usize, row: usize, bottom: usize) {
        if self.scroll_columns(n, row, bottom, true) {
            return;
        }
        self.scan_departing_trigger_rows(false, n, row, bottom);
        self.grid
            .delete_lines_with_pen(n, row, bottom, self.bg, self.border_id);
        // Deleted lines go nowhere, so their images enter no history.
        self.graphics.scroll_up(n, row, bottom, None);
        self.scan.triggers.shift_pending(false, n, row, bottom);
        self.scan.shift_marks(false, n, row, bottom, 0);
        let screen_top = self.grid.screen_top_row();
        self.shift_text_rows(false, n, row, bottom, screen_top);
    }

    pub(super) fn blank_pen(&self) -> (Color, u32) {
        (self.bg, self.border_id)
    }
}

impl Terminal {
    /// Mark a row as dirty (needs redrawing). Damage normally comes from the
    /// Grid mutators themselves (ENH-025); this forwarder stays for the
    /// non-grid visual changes (cursor shape, selection) and the Python API.
    pub fn mark_row_dirty(&mut self, row: usize) {
        self.active_grid_mut().mark_row_damage(row);
    }

    /// Scan pending rows before content moves somewhere row indices cannot
    /// follow (alt-screen grid swap, reflowing resize).
    pub(crate) fn flush_pending_trigger_rows(&mut self) {
        if self.triggers.has_pending() {
            crate::terminal::TriggerEngine::process_trigger_scans(self);
        }
    }

    /// Carry the maximum damage generation across both grids. Generations
    /// are per grid, but consumers remember one number; syncing before any
    /// wholesale mark keeps both grids' stamps comparable (ENH-025).
    ///
    /// Callers: `invalidate_visible_screen`, `resize` and
    /// `clear_primary_scrollback` only. `resize` syncs
    /// before the regrid because `Grid::resize` marks every row itself.
    pub(super) fn sync_damage_generations(&mut self) {
        let gen = self.grid.generation().max(self.alt_grid.generation());
        self.grid.raise_generation(gen);
        self.alt_grid.raise_generation(gen);
    }

    /// The only way to report a wholesale change of what the renderer
    /// sees; call it after the active grid or its content was replaced
    /// (screen switch, RIS, snapshot restore) (ARC-092).
    ///
    /// Generations are per grid but consumers remember one number
    /// (`damage_generation()`, the max of both), so the newly visible grid
    /// must stamp above everything either grid has handed out before its
    /// rows are marked.
    pub(super) fn invalidate_visible_screen(&mut self) {
        self.sync_damage_generations();
        let rows = self.active_grid().rows();
        // Content marks, not just positional ones (ENH-038): after a
        // wholesale change the content-dirty set must cover every row of
        // the newly visible grid, or a blit-aware renderer misses the
        // swap entirely.
        self.active_grid_mut()
            .mark_rows_content(0, rows.saturating_sub(1));
        // The visible content was replaced wholesale (screen switch, RIS,
        // snapshot restore): the scroll log cannot describe how it moved,
        // so every older generation gets the full-redraw sentinel (ENH-038).
        self.grid.invalidate_scroll_log();
        self.alt_grid.invalidate_scroll_log();
    }

    /// Mark the entire screen as clean
    ///
    /// Records the current damage generation for the built-in default
    /// consumer; consumers holding their own generations from
    /// `damage_generation()` are unaffected (ENH-025).
    pub fn mark_clean(&mut self) {
        self.default_consumer_gen = self.damage_generation();
    }

    /// Current damage generation. Consumers remember this value and pass it
    /// to `dirty_rows_since` to observe only what changed since.
    pub fn damage_generation(&self) -> u64 {
        self.grid.generation().max(self.alt_grid.generation())
    }

    /// Rows damaged since the given generation (ascending). The generation
    /// comes from an earlier `damage_generation()` call; a screen switch
    /// dirties every row of the newly visible grid.
    pub fn dirty_rows_since(&self, gen: u64) -> impl Iterator<Item = usize> + '_ {
        self.active_grid().damage_indices(gen)
    }

    /// Iterate the dirty row numbers in ascending order
    pub(super) fn dirty_row_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.dirty_rows_since(self.default_consumer_gen)
    }

    /// Invoke `f(start, end)` once per maximal run of consecutive dirty
    /// rows (inclusive, ascending) — the allocation-free coalescing behind
    /// the FFI dirty-range surface (ENH-026). Serves the built-in default
    /// consumer, like `dirty_row_indices`.
    #[cfg(feature = "ffi")]
    #[doc(hidden)]
    pub fn for_each_dirty_range(&self, f: impl FnMut(u32, u32)) {
        self.for_each_dirty_range_since(self.default_consumer_gen, f);
    }

    /// Generation-aware [`Terminal::for_each_dirty_range`]: a run per
    /// maximal streak of rows damaged since `gen`.
    #[cfg(feature = "ffi")]
    #[doc(hidden)]
    pub fn for_each_dirty_range_since(&self, gen: u64, f: impl FnMut(u32, u32)) {
        self.active_grid().for_each_damage_range_since(gen, f);
    }

    /// Scroll-aware damage report for a consumer holding generation `since`
    /// (ENH-038): the net movement of the visible content and the single
    /// region it moved in, or the full-redraw sentinel. A renderer blits
    /// its previous frame's `[top, bottom]` region by `delta` rows
    /// (positive = content moved up), then redraws the rows
    /// [`Terminal::for_each_content_dirty_range_since`] reports — rows
    /// vacated by the blit carry a fresh content generation, so they are
    /// always in that set.
    pub fn scroll_damage_since(&self, since: u64) -> crate::grid::ScrollDamage {
        self.active_grid().scroll_damage_since(since)
    }

    /// Invoke `f(start, end)` once per maximal run of consecutive rows whose
    /// *content* changed since `gen` — the blit-complement of
    /// [`Terminal::scroll_damage_since`].
    pub fn for_each_content_dirty_range_since(&self, since: u64, f: impl FnMut(u32, u32)) {
        self.active_grid()
            .for_each_content_damage_range_since(since, f);
    }

    /// Get all dirty rows (ascending)
    pub fn get_dirty_rows(&self) -> Vec<usize> {
        self.dirty_row_indices().collect()
    }

    /// Get the bounding box of the dirty region
    pub fn get_dirty_region(&self) -> Option<(usize, usize, usize, usize)> {
        // Ascending iteration: the first dirty row is the min, the last is the max.
        let mut indices = self.dirty_row_indices();
        let first_row = indices.next()?;
        let last_row = indices.last().unwrap_or(first_row);
        let cols = self.grid.cols();

        Some((first_row, 0, last_row, cols.saturating_sub(1)))
    }

    /// Count lines with non-whitespace content
    pub fn count_non_whitespace_lines(&self) -> usize {
        let mut count = 0;
        let grid = self.active_grid();
        for row in 0..grid.rows() {
            if let Some(line) = grid.row(row) {
                if line.iter().any(|c| c.c != ' ') {
                    count += 1;
                }
            }
        }
        count
    }
}
