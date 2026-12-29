//! Rectangle operations (ARC-003): DECRQCRA checksums, rectangle reads,
//! fill/erase, and visible-region/row-range queries.

use super::Terminal;
use crate::cell::Cell;
use crate::unicode_width_config::char_width;

impl Terminal {
    /// Calculate a checksum for a rectangular region of cells
    pub fn calculate_rectangle_checksum(
        &self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
    ) -> u16 {
        let mut checksum: u32 = 0;
        let grid = self.active_grid();

        let (cols, rows) = self.size();
        let right = right.min(cols.saturating_sub(1));
        for row in top..=bottom.min(rows.saturating_sub(1)) {
            if let Some(line) = grid.row(row) {
                for col in left..=right {
                    if let Some(cell) = line.get(col) {
                        checksum = checksum.wrapping_add(cell.c as u32);
                        // Add other attributes to checksum if needed by spec
                    }
                }
            }
        }

        (checksum & 0xFFFF) as u16
    }

    /// Get a rectangular region of cells
    pub fn get_rectangle(
        &self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
    ) -> Vec<Vec<Cell>> {
        let mut rows = Vec::new();
        let grid = self.active_grid();
        let (cols, screen_rows) = self.size();
        let bottom = bottom.min(screen_rows.saturating_sub(1));
        let right = right.min(cols.saturating_sub(1));

        for row in top..=bottom {
            let mut cells = Vec::new();
            if let Some(line) = grid.row(row) {
                for col in left..=right {
                    if let Some(cell) = line.get(col) {
                        cells.push(cell.clone());
                    }
                }
            }
            rows.push(cells);
        }

        rows
    }

    /// Fill a rectangular region with a character, as DECFRA does: the wide
    /// characters the edges cut and the soft wraps of the replaced text end.
    ///
    /// Does nothing for a control character, or for a character that is not
    /// one column wide under the terminal's width settings.
    pub fn fill_rectangle(
        &mut self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
        ch: char,
    ) {
        if ch.is_control() || char_width(ch, &self.unicode_state.width_config) != 1 {
            return;
        }
        let cell = Cell::with_colors(ch, self.attrs.fg, self.attrs.bg);
        let cell = Cell {
            border_id: self.attrs.border_id,
            ..cell
        };

        self.active_grid_mut()
            .fill_rectangle(cell, top, left, bottom, right);
        self.mark_rectangle_rows_dirty(top, bottom);
    }

    /// Erase a rectangular region, as DECERA does: the cells become default
    /// blanks, without the pen's colors.
    pub fn erase_rectangle(&mut self, top: usize, left: usize, bottom: usize, right: usize) {
        let border_id = self.attrs.border_id;
        self.active_grid_mut()
            .erase_rectangle_unconditional_with_pen(top, left, bottom, right, border_id);
        self.mark_rectangle_rows_dirty(top, bottom);
    }

    fn mark_rectangle_rows_dirty(&mut self, top: usize, bottom: usize) {
        let (_, rows) = self.size();
        for row in top..=bottom.min(rows.saturating_sub(1)) {
            self.mark_row_dirty(row);
        }
    }

    /// Get the visible region bounds
    pub fn get_visible_region(&self) -> (usize, usize, usize, usize) {
        let (cols, rows) = self.size();
        (0, 0, rows.saturating_sub(1), cols.saturating_sub(1))
    }

    /// Get a range of rows as vectors of cells (end is exclusive)
    pub fn get_row_range(&self, start: usize, end: usize) -> Vec<Vec<Cell>> {
        let mut rows = Vec::new();
        let grid = self.active_grid();
        for r in start..end.min(grid.rows()) {
            if let Some(line) = grid.row(r) {
                rows.push(line.to_vec());
            }
        }
        rows
    }
}
