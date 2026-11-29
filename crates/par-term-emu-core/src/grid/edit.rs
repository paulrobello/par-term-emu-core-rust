//! Character and line editing operations for the terminal grid
//!
//! The edits apply no background colour; with a border pen the cells they
//! blank take the border id alone. The public methods mean "empty pen"; the
//! terminal calls the `*_with_pen` twins with the live pen.

use crate::cell::Cell;
use crate::grid::Grid;

/// Reset `cell` to a blank that carries `border_id`.
fn blank_with_border(cell: &mut Cell, border_id: u32) {
    cell.reset();
    cell.border_id = border_id;
}

impl Grid {
    /// Insert n blank lines at row
    pub fn insert_lines(&mut self, n: usize, row: usize, scroll_bottom: usize) {
        self.insert_lines_with_pen(n, row, scroll_bottom, 0);
    }

    /// [`Grid::insert_lines`] with a border pen on the inserted lines.
    pub(crate) fn insert_lines_with_pen(
        &mut self,
        n: usize,
        row: usize,
        scroll_bottom: usize,
        border_id: u32,
    ) {
        if row >= self.rows || row > scroll_bottom {
            return;
        }
        let effective_bottom = scroll_bottom.min(self.rows - 1);
        // Clamp n against the clamped bottom: a scroll_bottom past the
        // screen (or an n past the region size) must empty the region, not
        // underflow the copy range. row <= effective_bottom always holds
        // here (row < rows and row <= scroll_bottom), so this cannot
        // underflow either.
        let n = n.min(effective_bottom - row + 1);

        // Shift [row..=effective_bottom - n] down by n by rotating row
        // pointers; the rows pushed past the bottom wrap around to `row`
        // and are blanked. Content generations and wrap flags move with
        // their rows (ENH-038); the inserted blanks take fresh stamps.
        self.rotate_region(n, row, effective_bottom, false, false, border_id);
        self.mark_rows_damage(row, effective_bottom);
        if n > 0 {
            self.record_scroll_op(row, effective_bottom, -(n as i32));
        }
    }

    /// Delete n lines at row
    pub fn delete_lines(&mut self, n: usize, row: usize, scroll_bottom: usize) {
        self.delete_lines_with_pen(n, row, scroll_bottom, 0);
    }

    /// [`Grid::delete_lines`] with a border pen on the lines that fill the
    /// bottom of the region.
    pub(crate) fn delete_lines_with_pen(
        &mut self,
        n: usize,
        row: usize,
        scroll_bottom: usize,
        border_id: u32,
    ) {
        if row >= self.rows || row > scroll_bottom {
            return;
        }
        let effective_bottom = scroll_bottom.min(self.rows - 1);
        // Same clamped-region bound as insert_lines (see above).
        let n = n.min(effective_bottom - row + 1);

        // Shift [row + n..=effective_bottom] up by n by rotating row
        // pointers; the deleted rows wrap around to the bottom of the
        // region and are blanked (ENH-038 generations move with them).
        self.rotate_region(n, row, effective_bottom, true, false, border_id);
        self.mark_rows_damage(row, effective_bottom);
        if n > 0 {
            self.record_scroll_op(row, effective_bottom, n as i32);
        }
    }

    /// Insert n blank characters at position
    pub fn insert_chars(&mut self, col: usize, row: usize, n: usize) {
        self.insert_chars_with_pen(col, row, n, 0);
    }

    /// [`Grid::insert_chars`] with a border pen on the inserted blanks.
    pub(crate) fn insert_chars_with_pen(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        border_id: u32,
    ) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let n = n.min(self.cols - col);
        let cols = self.cols;

        if let Some(row_cells) = self.row_mut(row) {
            // A wide character the insertion splits is blanked (both
            // halves), and so is one pushed half off the row, as in xterm.
            if col > 0 && row_cells[col - 1].flags.wide_char() {
                blank_with_border(&mut row_cells[col - 1], border_id);
                if row_cells[col].flags.wide_char_spacer() {
                    blank_with_border(&mut row_cells[col], border_id);
                }
            }
            for i in ((col + n)..cols).rev() {
                row_cells[i] = row_cells[i - n].clone();
            }
            for cell in row_cells.iter_mut().skip(col).take(n) {
                blank_with_border(cell, border_id);
            }
            if row_cells[cols - 1].flags.wide_char() {
                blank_with_border(&mut row_cells[cols - 1], border_id);
            }
        }
    }

    /// Delete n characters at position
    pub fn delete_chars(&mut self, col: usize, row: usize, n: usize) {
        self.delete_chars_with_pen(col, row, n, 0);
    }

    /// [`Grid::delete_chars`] with a border pen on the vacated blanks.
    pub(crate) fn delete_chars_with_pen(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        border_id: u32,
    ) {
        if row >= self.rows || col >= self.cols || n == 0 {
            return;
        }
        let n = n.min(self.cols - col);
        let cols = self.cols;

        if let Some(row_cells) = self.row_mut(row) {
            for i in col..(cols - n) {
                row_cells[i] = row_cells[i + n].clone();
            }
            for cell in row_cells.iter_mut().skip(cols - n).take(n) {
                blank_with_border(cell, border_id);
            }
            // A wide character whose spacer was deleted, and a spacer whose
            // wide character was deleted, are blanked, as in xterm.
            if col > 0 && row_cells[col - 1].flags.wide_char() {
                blank_with_border(&mut row_cells[col - 1], border_id);
            }
            if row_cells[col].flags.wide_char_spacer() {
                blank_with_border(&mut row_cells[col], border_id);
            }
        }
    }

    /// Alias for insert_chars to satisfy CSI dispatcher
    pub fn insert_characters(&mut self, col: usize, row: usize, n: usize) {
        self.insert_chars(col, row, n);
    }

    /// Alias for delete_chars to satisfy CSI dispatcher
    pub fn delete_characters(&mut self, col: usize, row: usize, n: usize) {
        self.delete_chars(col, row, n);
    }
}
