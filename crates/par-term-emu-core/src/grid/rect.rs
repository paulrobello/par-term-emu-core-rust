//! Rectangular operations for the terminal grid

use crate::cell::{Cell, PackedColor};
use crate::color::{Color, NamedColor};
use crate::grid::Grid;

impl Grid {
    /// Fill a rectangular area with a character
    pub fn fill_rectangle(
        &mut self,
        fill_cell: Cell,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
    ) {
        if top >= self.rows || left >= self.cols {
            return;
        }
        let bottom = bottom.min(self.rows - 1);
        let right = right.min(self.cols - 1);
        if top > bottom || left > right {
            return;
        }

        for row in top..=bottom {
            // The rectangle's edges orphan the pair halves just outside it
            // when the inside half is overwritten; blank them first, with
            // the fill cell's pen.
            self.split_wide_chars_with_pen(row, left, right + 1, fill_cell.bg, fill_cell.border_id);
            for col in left..=right {
                if let Some(cell) = self.get_mut(col, row) {
                    *cell = fill_cell.clone();
                }
            }
            self.end_replaced_wraps(row, left, right);
        }
    }

    /// End the soft wraps that columns `[left, right]` of `row` were part
    /// of: into the row when they take its start, out of it when they take
    /// its end.
    pub(crate) fn end_replaced_wraps(&mut self, row: usize, left: usize, right: usize) {
        if left == 0 {
            self.end_wrap_into(row);
        }
        if right + 1 == self.cols {
            self.end_soft_wrap(row);
        }
    }

    /// Copy a rectangular area to another location (an empty border pen)
    pub fn copy_rectangle(
        &mut self,
        src_top: usize,
        src_left: usize,
        src_bottom: usize,
        src_right: usize,
        dst_top: usize,
        dst_left: usize,
    ) {
        self.copy_rectangle_with_pen(
            src_top, src_left, src_bottom, src_right, dst_top, dst_left, 0,
        );
    }

    /// [`Grid::copy_rectangle`] with a border pen on the pair halves the
    /// copy leaves alone; copied cells keep the borders they carry.
    // Two rectangles are six coordinates; the pen is the seventh.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn copy_rectangle_with_pen(
        &mut self,
        src_top: usize,
        src_left: usize,
        src_bottom: usize,
        src_right: usize,
        dst_top: usize,
        dst_left: usize,
        border_id: u32,
    ) {
        if src_top >= self.rows || src_left >= self.cols {
            return;
        }
        let src_bottom = src_bottom.min(self.rows - 1);
        let src_right = src_right.min(self.cols - 1);
        if src_top > src_bottom || src_left > src_right {
            return;
        }

        let height = src_bottom - src_top + 1;
        let width = src_right - src_left + 1;

        if dst_top >= self.rows || dst_left >= self.cols {
            return;
        }
        let dst_bottom = (dst_top + height - 1).min(self.rows - 1);
        let dst_right = (dst_left + width - 1).min(self.cols - 1);

        let mut buffer = Vec::with_capacity(height * width);
        for row in src_top..=src_bottom {
            for col in src_left..=src_right {
                if let Some(cell) = self.get(col, row) {
                    buffer.push(cell.clone());
                }
            }
        }

        // The buffer holds `width` cells a row, more than are written when
        // the destination is cut at the right edge.
        for row in dst_top..=dst_bottom {
            for col in dst_left..=dst_right {
                let index = (row - dst_top) * width + (col - dst_left);
                if let (Some(source), Some(cell)) = (buffer.get(index), self.get_mut(col, row)) {
                    *cell = source.clone();
                }
            }
            // A source edge that cut a wide pair copies one lone half; blank
            // it, and blank the outside halves the copy orphaned.
            self.fix_copy_pair_edges(row, dst_left, dst_right, border_id);
            self.end_replaced_wraps(row, dst_left, dst_right);
        }
    }

    /// After a rectangle copy into `[left, right]` on `row`, blank the pair
    /// halves the copy left without their partners (with border `border_id`):
    /// a lone half at either edge of the copied span, and the outside halves
    /// whose partner the copy overwrote.
    fn fix_copy_pair_edges(&mut self, row: usize, left: usize, right: usize, border_id: u32) {
        if row >= self.rows || left > right || right >= self.cols {
            return;
        }
        let cells = &mut self.screen[row];
        let blank = |cell: &mut Cell| {
            cell.reset();
            cell.border_id = border_id;
        };
        // Left edge: a copied spacer with no base beside it is lone; a copied
        // non-spacer orphans the base just outside the span.
        if cells[left].flags.wide_char_spacer() && (left == 0 || !cells[left - 1].flags.wide_char())
        {
            blank(&mut cells[left]);
        } else if !cells[left].flags.wide_char_spacer()
            && left > 0
            && cells[left - 1].flags.wide_char()
        {
            blank(&mut cells[left - 1]);
        }
        // Right edge: a copied base with no spacer beside it is lone; a
        // copied non-spacer orphans the spacer just outside the span.
        if cells[right].flags.wide_char()
            && (right + 1 >= self.cols || !cells[right + 1].flags.wide_char_spacer())
        {
            blank(&mut cells[right]);
        } else if !cells[right].flags.wide_char()
            && right + 1 < self.cols
            && cells[right + 1].flags.wide_char_spacer()
        {
            blank(&mut cells[right + 1]);
        }
    }

    /// Erase a rectangular area unconditionally (an empty border pen)
    pub fn erase_rectangle_unconditional(
        &mut self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
    ) {
        self.erase_rectangle_unconditional_with_pen(top, left, bottom, right, 0);
    }

    /// [`Grid::erase_rectangle_unconditional`] with a border pen on the
    /// erased cells; no background is applied either way.
    pub(crate) fn erase_rectangle_unconditional_with_pen(
        &mut self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
        border_id: u32,
    ) {
        if top >= self.rows || left >= self.cols {
            return;
        }
        let bottom = bottom.min(self.rows - 1);
        let right = right.min(self.cols - 1);
        if top > bottom || left > right {
            return;
        }

        for row in top..=bottom {
            // Same edge rule as the fill: halves just outside the rectangle
            // lose their overwritten partners.
            self.split_wide_chars_with_pen(
                row,
                left,
                right + 1,
                PackedColor::pack(Color::Named(NamedColor::Black)),
                border_id,
            );
            for col in left..=right {
                if let Some(cell) = self.get_mut(col, row) {
                    cell.reset();
                    cell.border_id = border_id;
                }
            }
            self.end_replaced_wraps(row, left, right);
        }
    }

    /// Apply `f` to the border id of every cell of the rectangle whose
    /// top-left is (`left`, `top`), `rows` tall and `cols` wide, clipped to
    /// the screen; scroll margins do not clip it. `f` takes the cell's
    /// current border id and returns the id to store, or `None` to stop:
    /// that cell and every cell after it keep their borders. Returns `false`
    /// when `f` stopped the sweep. Nothing else in a cell changes.
    ///
    /// Every row the sweep reached has its content marked changed, and so do
    /// the rows directly above and below the rectangle: a cell's shared edges
    /// and joins are resolved against its neighbours, so a border-only change
    /// alters what those rows draw.
    pub(crate) fn map_border_ids(
        &mut self,
        top: usize,
        left: usize,
        rows: usize,
        cols: usize,
        mut f: impl FnMut(u32) -> Option<u32>,
    ) -> bool {
        if rows == 0 || cols == 0 || top >= self.rows || left >= self.cols {
            return true;
        }
        let bottom = (top + rows - 1).min(self.rows - 1);
        let right = (left + cols - 1).min(self.cols - 1);
        let mut reached = top;
        let mut completed = true;
        'rows: for row in top..=bottom {
            reached = row;
            for col in left..=right {
                let cell = &mut self.screen[row][col];
                let Some(next) = f(cell.border_id()) else {
                    completed = false;
                    break 'rows;
                };
                cell.border_id = next;
                if next != 0 {
                    self.row_used[row] = self.row_used[row].max(col + 1);
                }
            }
        }
        self.mark_rows_content(top.saturating_sub(1), (reached + 1).min(self.rows - 1));
        completed
    }

    /// Change attributes in rectangular area
    pub fn change_attributes_in_rectangle(
        &mut self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
        attributes: &[u16],
    ) {
        if top >= self.rows || left >= self.cols {
            return;
        }
        let bottom = bottom.min(self.rows - 1);
        let right = right.min(self.cols - 1);
        if top > bottom || left > right {
            return;
        }

        for row in top..=bottom {
            for col in left..=right {
                if let Some(cell) = self.get_mut(col, row) {
                    for &attr in attributes {
                        match attr {
                            0 => {
                                cell.flags.set_bold(false);
                                cell.flags.set_dim(false);
                                cell.flags.set_italic(false);
                                cell.flags.set_straight_underline(false);
                                cell.flags.set_blink(false);
                                cell.flags.set_reverse(false);
                                cell.flags.set_hidden(false);
                                cell.flags.set_strikethrough(false);
                            }
                            1 => cell.flags.set_bold(true),
                            2 => cell.flags.set_dim(true),
                            3 => cell.flags.set_italic(true),
                            4 => cell.flags.set_straight_underline(true),
                            5 => cell.flags.set_blink(true),
                            7 => cell.flags.set_reverse(true),
                            8 => cell.flags.set_hidden(true),
                            9 => cell.flags.set_strikethrough(true),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// Reverse attributes in rectangular area
    pub fn reverse_attributes_in_rectangle(
        &mut self,
        top: usize,
        left: usize,
        bottom: usize,
        right: usize,
        attributes: &[u16],
    ) {
        if top >= self.rows || left >= self.cols {
            return;
        }
        let bottom = bottom.min(self.rows - 1);
        let right = right.min(self.cols - 1);
        if top > bottom || left > right {
            return;
        }

        for row in top..=bottom {
            for col in left..=right {
                if let Some(cell) = self.get_mut(col, row) {
                    for &attr in attributes {
                        match attr {
                            0 => {
                                cell.flags.set_bold(!cell.flags.bold());
                                cell.flags.set_straight_underline(!cell.flags.underline());
                                cell.flags.set_blink(!cell.flags.blink());
                                cell.flags.set_reverse(!cell.flags.reverse());
                            }
                            1 => cell.flags.set_bold(!cell.flags.bold()),
                            4 => cell.flags.set_straight_underline(!cell.flags.underline()),
                            5 => cell.flags.set_blink(!cell.flags.blink()),
                            7 => cell.flags.set_reverse(!cell.flags.reverse()),
                            8 => cell.flags.set_hidden(!cell.flags.hidden()),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}
