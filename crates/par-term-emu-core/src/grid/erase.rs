//! Erase and clear operations for the terminal grid
//!
//! BCE (Background Color Erase): VT-compatible erase operations fill erased
//! cells with the current SGR background color rather than always defaulting
//! to black. All erase methods accept a `bg` parameter for this purpose.
//!
//! The erase pen has a second part, the cell border id: a cell erased with a
//! non-empty border pen carries that border, which makes it content. Every
//! public erase method here means "empty pen"; the terminal calls the
//! `*_with_pen` twins with the live pen. With a border id of 0 the twins are
//! exactly the public methods.

use crate::cell::{Cell, PackedColor};
use crate::color::{Color, NamedColor};
use crate::grid::Grid;

/// Default background used by non-erase callers (scroll, edit)
pub(crate) const DEFAULT_BG: Color = Color::Named(NamedColor::Black);

impl Grid {
    /// Clear the entire grid, filling cells with the given background color (BCE)
    pub fn clear_with_bg(&mut self, bg: Color) {
        self.clear_with_pen(bg, 0);
    }

    /// [`Grid::clear_with_bg`] with a border pen: every cell also takes
    /// `border_id`, and a non-empty pen leaves content behind even on the
    /// default background.
    pub(crate) fn clear_with_pen(&mut self, bg: Color, border_id: u32) {
        // A default background and no borders leave default cells behind, so
        // only the written part of each row has anything to reset.
        let blank = bg == DEFAULT_BG && border_id == 0;
        for (row, &used) in self.screen.iter_mut().zip(&self.row_used) {
            let end = if blank {
                used.min(row.len())
            } else {
                row.len()
            };
            for cell in &mut row[..end] {
                cell.reset();
                cell.bg = PackedColor::pack(bg);
                cell.border_id = border_id;
            }
        }
        self.wrapped.fill(false);
        self.end_wrap_into(0);
        self.row_used.fill(if blank { 0 } else { self.cols });
        self.zones.clear();
        self.sealed_zone = None;
        // Every cell changed, not just moved (ENH-038).
        self.mark_rows_content(0, self.rows.saturating_sub(1));
    }

    /// ED 2: [`Grid::clear_with_pen`] for the screen, keeping the zones of
    /// the history. A zone that crosses into the screen ends on the newest
    /// history line, and the newest zone left is sealed: no later mark moves
    /// its end. `closed_zone` names the zone `OSC 133;D` closed, and takes
    /// the newest zone left when the erase removed the ones after it.
    pub(crate) fn erase_screen_with_pen(
        &mut self,
        bg: Color,
        border_id: u32,
        closed_zone: &mut Option<usize>,
    ) {
        let top = self.screen_top_row();
        let newest = self.zones.last().map(|z| z.id);
        let mut zones = std::mem::take(&mut self.zones);
        self.clear_with_pen(bg, border_id);
        if self.oldest_row() == top {
            return;
        }
        zones.retain(|z| z.abs_row_start < top);
        for zone in &mut zones {
            // A running zone's end row is not set yet.
            zone.abs_row_end = if newest == Some(zone.id) && *closed_zone != newest {
                top - 1
            } else {
                zone.abs_row_end.min(top - 1)
            };
        }
        self.sealed_zone = zones.last().map(|z| z.id);
        if self.sealed_zone.is_some() && self.sealed_zone != newest {
            *closed_zone = self.sealed_zone;
        }
        self.zones = zones;
    }

    /// Clear the entire grid with default background
    pub fn clear(&mut self) {
        self.clear_with_bg(DEFAULT_BG);
    }

    /// Clear a specific row, filling cells with the given background color (BCE)
    pub fn clear_row_with_bg(&mut self, row: usize, bg: Color) {
        self.clear_row_with_pen(row, bg, 0);
    }

    /// [`Grid::clear_row_with_bg`] with a border pen.
    pub(crate) fn clear_row_with_pen(&mut self, row: usize, bg: Color, border_id: u32) {
        if row < self.rows {
            let end = self.cols;
            self.erase_span(row, 0, end, bg, border_id);
        }
    }

    /// Reset `[start, end)` of screen row `row` with background `bg` and
    /// border `border_id`, marking the row changed once. With the default
    /// background and no borders the cells past the row's written part are
    /// already blank, so only the written part is touched; the written-part
    /// bound follows the erase.
    pub(in crate::grid) fn erase_span(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.erase_span_if(row, start, end, bg, border_id, |_| true);
    }

    /// [`Grid::erase_span`] over the cells for which `erase` holds; the
    /// other cells keep their content, colours and flags.
    fn erase_span_if(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        bg: Color,
        border_id: u32,
        erase: impl Fn(&Cell) -> bool,
    ) {
        let end = end.min(self.cols);
        if start >= end {
            return;
        }
        // Blank the halves of wide pairs cut by the span edges before the
        // span resets cells (the split also pre-blanks the partner cell).
        self.split_wide_chars_if(row, start, end, PackedColor::pack(bg), border_id, &erase);
        self.mark_row_content(row);
        let used = self.row_used[row];
        if bg == DEFAULT_BG && border_id == 0 {
            // A default cell is exactly what reset + the default bg write.
            // One past the last cell the predicate kept: it may still be
            // written, so the written-part bound follows it.
            let mut kept_end = 0;
            let cells = &mut self.screen[row];
            for (col, cell) in cells[start..end.min(used.max(start))]
                .iter_mut()
                .enumerate()
            {
                if erase(cell) {
                    cell.reset();
                } else {
                    kept_end = start + col + 1;
                }
            }
            if end >= used {
                self.row_used[row] = kept_end.max(used.min(start));
            }
        } else {
            // A bordered blank is content, so with a border pen every cell
            // in the span is written and the whole span is the written part.
            let packed = PackedColor::pack(bg);
            for cell in &mut self.screen[row][start..end] {
                if erase(cell) {
                    cell.reset();
                    cell.bg = packed;
                    cell.border_id = border_id;
                }
            }
            self.row_used[row] = used.max(end);
        }
    }

    /// [`Grid::erase_span`] over the cells that are not DECSCA-protected.
    pub(crate) fn erase_span_unprotected(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.erase_span_if(row, start, end, bg, border_id, |cell| !cell.flags.guarded());
    }

    /// Clear a specific row with default background
    pub fn clear_row(&mut self, row: usize) {
        self.clear_row_with_bg(row, DEFAULT_BG);
    }

    /// Clear from cursor to end of line, filling cells with the given background color (BCE)
    pub fn clear_line_right(&mut self, col: usize, row: usize, bg: Color) {
        self.clear_line_right_with_pen(col, row, bg, 0);
    }

    /// [`Grid::clear_line_right`] with a border pen.
    pub(crate) fn clear_line_right_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        if row < self.rows {
            let end = self.cols;
            self.erase_span(row, col, end, bg, border_id);
        }
    }

    /// Clear from beginning of line to cursor, filling cells with the given background color (BCE)
    pub fn clear_line_left(&mut self, col: usize, row: usize, bg: Color) {
        self.clear_line_left_with_pen(col, row, bg, 0);
    }

    /// [`Grid::clear_line_left`] with a border pen.
    pub(crate) fn clear_line_left_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        if row < self.rows && self.cols > 0 {
            let end = col.min(self.cols - 1) + 1;
            self.erase_span(row, 0, end, bg, border_id);
        }
    }

    /// An erased row no longer continues on the next one.
    pub(in crate::grid) fn end_soft_wrap(&mut self, row: usize) {
        if let Some(wrapped) = self.wrapped.get_mut(row) {
            *wrapped = false;
        }
    }

    /// `row` was erased from its first column or replaced, so the line above
    /// it, on the screen or the newest one in the scrollback, no longer
    /// continues into it.
    pub(in crate::grid) fn end_wrap_into(&mut self, row: usize) {
        match row.checked_sub(1) {
            Some(above) => {
                if self.is_line_wrapped(above) {
                    self.set_line_wrapped(above, false);
                }
            }
            None => {
                let Some(wrapped) = self.scrollback_wrapped.back_mut() else {
                    return;
                };
                // Compact scrollback keeps a line that ends here without its
                // trailing default cells.
                if std::mem::replace(wrapped, false) && self.compact_scrollback {
                    if let Some(line) = self.scrollback_rows.back_mut() {
                        let mut cells = std::mem::take(line).into_vec();
                        cells.truncate(super::used_len(&cells));
                        *line = cells.into_boxed_slice();
                    }
                }
            }
        }
    }

    /// Clear from cursor to end of screen, filling cells with the given background color (BCE)
    pub fn clear_screen_below(&mut self, col: usize, row: usize, bg: Color) {
        self.clear_screen_below_with_pen(col, row, bg, 0);
    }

    /// [`Grid::clear_screen_below`] with a border pen.
    pub(crate) fn clear_screen_below_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.clear_line_right_with_pen(col, row, bg, border_id);
        if col == 0 {
            self.end_wrap_into(row);
        }
        for r in (row + 1)..self.rows {
            self.clear_row_with_pen(r, bg, border_id);
            self.end_soft_wrap(r);
        }
    }

    /// Clear from beginning of screen to cursor, filling cells with the given background color (BCE)
    pub fn clear_screen_above(&mut self, col: usize, row: usize, bg: Color) {
        self.clear_screen_above_with_pen(col, row, bg, 0);
    }

    /// [`Grid::clear_screen_above`] with a border pen.
    pub(crate) fn clear_screen_above_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.end_wrap_into(0);
        for r in 0..row {
            self.clear_row_with_pen(r, bg, border_id);
            self.end_soft_wrap(r);
        }
        self.clear_line_left_with_pen(col, row, bg, border_id);
        if col >= self.cols.saturating_sub(1) {
            self.end_soft_wrap(row);
        }
    }

    /// Erase characters at (col, row), filling cells with the given background color (BCE)
    pub fn erase_characters(&mut self, col: usize, row: usize, n: usize, bg: Color) {
        self.erase_characters_with_pen(col, row, n, bg, 0);
    }

    /// [`Grid::erase_characters`] with a border pen.
    pub(crate) fn erase_characters_with_pen(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        bg: Color,
        border_id: u32,
    ) {
        if row < self.rows {
            let end = col.saturating_add(n).min(self.cols);
            self.erase_span(row, col, end, bg, border_id);
        }
    }

    /// Alias for erase_characters
    pub fn erase_chars(&mut self, col: usize, row: usize, n: usize, bg: Color) {
        self.erase_characters(col, row, n, bg);
    }

    // Selective erase (DECSEL / DECSED): the unprotected cells of the spans
    // the plain erases above cover, filled with the same BCE background.

    /// DECSEL 2: clear the unprotected cells of a row
    pub fn selective_clear_row_with_bg(&mut self, row: usize, bg: Color) {
        self.selective_clear_row_with_pen(row, bg, 0);
    }

    /// [`Grid::selective_clear_row_with_bg`] with a border pen.
    pub(crate) fn selective_clear_row_with_pen(&mut self, row: usize, bg: Color, border_id: u32) {
        if row < self.rows {
            self.erase_span_unprotected(row, 0, self.cols, bg, border_id);
        }
    }

    /// DECSEL 0: clear the unprotected cells from `col` to the end of the line
    pub fn selective_clear_line_right(&mut self, col: usize, row: usize, bg: Color) {
        self.selective_clear_line_right_with_pen(col, row, bg, 0);
    }

    /// [`Grid::selective_clear_line_right`] with a border pen.
    pub(crate) fn selective_clear_line_right_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        if row < self.rows {
            self.erase_span_unprotected(row, col, self.cols, bg, border_id);
        }
    }

    /// DECSEL 1: clear the unprotected cells from the start of the line through `col`
    pub fn selective_clear_line_left(&mut self, col: usize, row: usize, bg: Color) {
        self.selective_clear_line_left_with_pen(col, row, bg, 0);
    }

    /// [`Grid::selective_clear_line_left`] with a border pen.
    pub(crate) fn selective_clear_line_left_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        if row < self.rows && self.cols > 0 {
            let end = col.min(self.cols - 1) + 1;
            self.erase_span_unprotected(row, 0, end, bg, border_id);
        }
    }

    /// DECSED 0: clear the unprotected cells from the cursor to the end of the screen
    pub fn selective_clear_screen_below(&mut self, col: usize, row: usize, bg: Color) {
        self.selective_clear_screen_below_with_pen(col, row, bg, 0);
    }

    /// [`Grid::selective_clear_screen_below`] with a border pen.
    pub(crate) fn selective_clear_screen_below_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.selective_clear_line_right_with_pen(col, row, bg, border_id);
        // As the selective whole-screen erase does, protected cells or not.
        self.end_soft_wrap(row);
        if col == 0 {
            self.end_wrap_into(row);
        }
        for r in (row + 1)..self.rows {
            self.selective_clear_row_with_pen(r, bg, border_id);
            self.end_soft_wrap(r);
        }
    }

    /// DECSED 1: clear the unprotected cells from the start of the screen through the cursor
    pub fn selective_clear_screen_above(&mut self, col: usize, row: usize, bg: Color) {
        self.selective_clear_screen_above_with_pen(col, row, bg, 0);
    }

    /// [`Grid::selective_clear_screen_above`] with a border pen.
    pub(crate) fn selective_clear_screen_above_with_pen(
        &mut self,
        col: usize,
        row: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.end_wrap_into(0);
        for r in 0..row {
            self.selective_clear_row_with_pen(r, bg, border_id);
            self.end_soft_wrap(r);
        }
        self.selective_clear_line_left_with_pen(col, row, bg, border_id);
        if col >= self.cols.saturating_sub(1) {
            self.end_soft_wrap(row);
        }
    }

    /// DECSED 2: clear the unprotected cells of the screen; the wrap and
    /// zone bookkeeping follows `clear_with_bg`.
    pub fn selective_clear_with_bg(&mut self, bg: Color) {
        self.selective_clear_with_pen(bg, 0);
    }

    /// [`Grid::selective_clear_with_bg`] with a border pen.
    pub(crate) fn selective_clear_with_pen(&mut self, bg: Color, border_id: u32) {
        for row in 0..self.rows {
            self.erase_span_unprotected(row, 0, self.cols, bg, border_id);
        }
        self.wrapped.fill(false);
        self.end_wrap_into(0);
        self.zones.clear();
    }

    /// Drop the saved lines. The screen stays, and absolute rows count from
    /// its first row again: zones of the dropped lines leave the grid, and one
    /// that reaches the screen starts there.
    pub fn clear_scrollback(&mut self) {
        let top = self.screen_top_row();
        self.evict_zones(top);
        for zone in &mut self.zones {
            zone.abs_row_start -= top;
            zone.abs_row_end -= top;
        }
        self.forget_zone_order();
        self.scrollback_rows.clear();
        self.scrollback_rows.shrink_to_fit();
        self.scrollback_lines = 0;
        self.scrollback_wrapped.clear();
        self.total_lines_scrolled = 0;
        self.unkept_lines = 0;
        // ENH-038: a cleared scrollback cannot be reconciled with the scroll
        // log's history — older generations get the full-redraw sentinel.
        self.invalidate_scroll_log();
        self.mark_rows_content(0, self.rows.saturating_sub(1));
    }
}
