//! Character and line editing operations for the terminal grid
//!
//! The cells the edits blank take a background colour and a border id. The
//! public methods mean the default background and an empty pen; the terminal
//! calls the `*_with_pen` twins with the live ones.

use crate::cell::{Cell, PackedColor};
use crate::color::Color;
use crate::grid::erase::DEFAULT_BG;
use crate::grid::Grid;

/// Reset `cell` to a blank that carries `bg` and `border_id`.
fn blank_with_pen(cell: &mut Cell, bg: Color, border_id: u32) {
    cell.reset();
    cell.bg = PackedColor::pack(bg);
    cell.border_id = border_id;
}

/// Whether [`blank_with_pen`] leaves a `Cell::default()`.
fn is_default_blank(bg: Color, border_id: u32) -> bool {
    let mut cell = Cell::default();
    blank_with_pen(&mut cell, bg, border_id);
    cell == Cell::default()
}

/// Rotate the cells of `columns` up `rows` by `n` (at most `rows.len()`),
/// leaving the other columns where they are. Three reversals, so nothing is
/// allocated or cloned.
fn rotate_columns(rows: &mut [Box<[Cell]>], columns: std::ops::Range<usize>, n: usize) {
    if columns.is_empty() {
        return;
    }
    let reverse = |rows: &mut [Box<[Cell]>]| {
        let mut rest = rows;
        while let [first, middle @ .., last] = rest {
            first[columns.clone()].swap_with_slice(&mut last[columns.clone()]);
            rest = middle;
        }
    };
    let (head, tail) = rows.split_at_mut(n);
    reverse(head);
    reverse(tail);
    reverse(rows);
}

impl Grid {
    /// Insert n blank lines at row
    pub fn insert_lines(&mut self, n: usize, row: usize, scroll_bottom: usize) {
        self.insert_lines_with_pen(n, row, scroll_bottom, DEFAULT_BG, 0);
    }

    /// [`Grid::insert_lines`] with a background and a border pen on the
    /// inserted lines.
    pub(crate) fn insert_lines_with_pen(
        &mut self,
        n: usize,
        row: usize,
        scroll_bottom: usize,
        bg: Color,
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
        self.rotate_region(n, row, effective_bottom, false, false, bg, border_id);
        self.mark_rows_damage(row, effective_bottom);
        if n > 0 {
            self.record_scroll_op(row, effective_bottom, -(n as i32));
        }
    }

    /// Delete n lines at row
    pub fn delete_lines(&mut self, n: usize, row: usize, scroll_bottom: usize) {
        self.delete_lines_with_pen(n, row, scroll_bottom, DEFAULT_BG, 0);
    }

    /// [`Grid::delete_lines`] with a background and a border pen on the lines
    /// that fill the bottom of the region.
    pub(crate) fn delete_lines_with_pen(
        &mut self,
        n: usize,
        row: usize,
        scroll_bottom: usize,
        bg: Color,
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
        self.rotate_region(n, row, effective_bottom, true, false, bg, border_id);
        // The row that was last in the region moved away from a continuation
        // below it. A scroll does not do this: a wrap at the bottom margin
        // scrolls the flagged row up above the row that continues it.
        if n > 0 && effective_bottom >= row + n && self.is_line_wrapped(effective_bottom - n) {
            self.set_line_wrapped(effective_bottom - n, false);
        }
        self.mark_rows_damage(row, effective_bottom);
        if n > 0 {
            self.record_scroll_op(row, effective_bottom, n as i32);
        }
    }

    /// Insert n blank characters at position
    pub fn insert_chars(&mut self, col: usize, row: usize, n: usize) {
        self.insert_chars_with_pen(col, row, n, DEFAULT_BG, 0);
    }

    /// [`Grid::insert_chars`] with a background and a border pen on the
    /// inserted blanks.
    pub(crate) fn insert_chars_with_pen(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.insert_chars_before(col, row, n, self.cols, bg, border_id);
    }

    /// Insert within the columns before `end`, leaving the rest of the row.
    pub(crate) fn insert_chars_before(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        end: usize,
        bg: Color,
        border_id: u32,
    ) {
        let cols = end.min(self.cols);
        if row >= self.rows || col >= cols || n == 0 {
            return;
        }
        let n = n.min(cols - col);
        // Read before `row_mut`, which raises it to the full width.
        let used = self.row_used[row];
        self.cut_wide_pair(row, cols, bg, border_id);

        if let Some(row_cells) = self.row_mut(row) {
            let row_cells = &mut row_cells[..cols];
            // A wide character the insertion splits is blanked (both
            // halves), and so is one pushed half off the row, as in xterm.
            if col > 0 && row_cells[col - 1].flags.wide_char() {
                blank_with_pen(&mut row_cells[col - 1], bg, border_id);
                if row_cells[col].flags.wide_char_spacer() {
                    blank_with_pen(&mut row_cells[col], bg, border_id);
                }
            }
            row_cells[col..].rotate_right(n);
            for cell in row_cells.iter_mut().skip(col).take(n) {
                blank_with_pen(cell, bg, border_id);
            }
            if row_cells[cols - 1].flags.wide_char() {
                blank_with_pen(&mut row_cells[cols - 1], bg, border_id);
            }
        }

        // Text moves right by `n`, and coloured or bordered blanks count.
        let mut now_used = used;
        if used > col {
            now_used = used.max((used + n).min(cols));
        }
        if !is_default_blank(bg, border_id) {
            now_used = now_used.max(col + n);
        }
        self.row_used[row] = now_used;
    }

    /// Delete n characters at position
    pub fn delete_chars(&mut self, col: usize, row: usize, n: usize) {
        self.delete_chars_with_pen(col, row, n, DEFAULT_BG, 0);
    }

    /// [`Grid::delete_chars`] with a background and a border pen on the
    /// vacated blanks.
    pub(crate) fn delete_chars_with_pen(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        bg: Color,
        border_id: u32,
    ) {
        self.delete_chars_before(col, row, n, self.cols, bg, border_id);
    }

    /// Delete within the columns before `end`, leaving the rest of the row.
    pub(crate) fn delete_chars_before(
        &mut self,
        col: usize,
        row: usize,
        n: usize,
        end: usize,
        bg: Color,
        border_id: u32,
    ) {
        let cols = end.min(self.cols);
        if row >= self.rows || col >= cols || n == 0 {
            return;
        }
        let n = n.min(cols - col);
        // Read before `row_mut`, which raises it to the full width.
        let used = self.row_used[row];
        self.cut_wide_pair(row, cols, bg, border_id);

        if let Some(row_cells) = self.row_mut(row) {
            let row_cells = &mut row_cells[..cols];
            row_cells[col..].rotate_left(n);
            for cell in row_cells.iter_mut().skip(cols - n).take(n) {
                blank_with_pen(cell, bg, border_id);
            }
            // A wide character whose spacer was deleted, and a spacer whose
            // wide character was deleted, are blanked, as in xterm.
            if col > 0 && row_cells[col - 1].flags.wide_char() {
                blank_with_pen(&mut row_cells[col - 1], bg, border_id);
            }
            if row_cells[col].flags.wide_char_spacer() {
                blank_with_pen(&mut row_cells[col], bg, border_id);
            }
        }

        // Text only moves left, so a written part that ends inside the edit
        // shrinks with it; coloured or bordered blanks reach `cols`.
        self.row_used[row] = if !is_default_blank(bg, border_id) {
            used.max(cols)
        } else if used > col && used <= cols {
            col.max(used.saturating_sub(n))
        } else {
            used
        };
    }

    /// Blank both halves of a wide pair that straddles the boundary before
    /// column `col`.
    fn cut_wide_pair(&mut self, row: usize, col: usize, bg: Color, border_id: u32) {
        if col == 0 || col >= self.cols {
            return;
        }
        if let Some(cells) = self.row_mut(row) {
            if cells[col - 1].flags.wide_char() && cells[col].flags.wide_char_spacer() {
                blank_with_pen(&mut cells[col - 1], bg, border_id);
                blank_with_pen(&mut cells[col], bg, border_id);
            }
        }
    }

    /// Move the cells of columns `[left, right]` in rows `[top, bottom]` up
    /// (when `up`) or down by `n` rows, blanking what is vacated. Rows are
    /// not whole lines here, so nothing enters the scrollback and the rows
    /// no longer continue one another.
    pub(crate) fn scroll_columns(
        &mut self,
        n: usize,
        (top, bottom): (usize, usize),
        (left, right): (usize, usize),
        up: bool,
        bg: Color,
        border_id: u32,
    ) {
        if top > bottom || bottom >= self.rows || left > right || right >= self.cols {
            return;
        }
        let height = bottom - top + 1;
        let width = right - left + 1;
        let n = n.min(height);
        if n == 0 {
            return;
        }
        for row in top..=bottom {
            self.cut_wide_pair(row, left, bg, border_id);
            self.cut_wide_pair(row, right + 1, bg, border_id);
        }
        // This runs at every line feed inside margins, so the work follows
        // the narrower side of the margin: either the inside columns move, or
        // whole rows move by pointer and the outside columns move back.
        let region = &mut self.screen[top..=bottom];
        if n < height {
            let turn = if up { n } else { height - n };
            if width <= self.cols - width {
                rotate_columns(region, left..right + 1, turn);
            } else {
                region.rotate_left(turn);
                rotate_columns(region, 0..left, height - turn);
                rotate_columns(region, right + 1..self.cols, height - turn);
            }
        }
        let blank = Cell {
            bg: PackedColor::pack(bg),
            border_id,
            ..Cell::default()
        };
        let vacated = if up { height - n..height } else { 0..n };
        for row in &mut region[vacated] {
            row[left..=right].fill(blank.clone());
        }
        for row in top..=bottom {
            self.row_used[row] = self.cols;
            self.set_line_wrapped(row, false);
        }
        self.mark_rows_content(top, bottom);
        self.mark_rows_damage(top, bottom);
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
