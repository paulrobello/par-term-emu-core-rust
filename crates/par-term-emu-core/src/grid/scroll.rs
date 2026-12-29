//! Scrolling and reflow logic for the terminal grid

use crate::cell::{Cell, PackedColor};
use crate::color::Color;
use crate::grid::erase::DEFAULT_BG;
use crate::grid::Grid;

impl Grid {
    /// Rotate the rows `[top, bottom]` by `n` (up when `up`, else down)
    /// together with their wrap flags and content generations, then blank
    /// the `n` rows that wrapped around. Rows move by pointer; no cell is
    /// copied. When `to_scrollback` (an upward scroll of a region anchored
    /// at the top of the screen), the rows leaving the top move into the
    /// scrollback, oldest first, and the rows the scrollback evicts are
    /// reused as the blank rows. A blank row takes the background `bg` and
    /// the border pen `border_id`: a coloured or bordered blank is content,
    /// so such a row is whole its written part. Returns how many lines
    /// reached the scrollback.
    // The region, its direction, its destination and the blank pen.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::grid) fn rotate_region(
        &mut self,
        n: usize,
        top: usize,
        bottom: usize,
        up: bool,
        to_scrollback: bool,
        bg: Color,
        border_id: u32,
    ) -> usize {
        let n = n.min(bottom + 1 - top);
        if n == 0 {
            return 0;
        }
        let region = top..=bottom;
        let blanks = if up {
            self.screen[region.clone()].rotate_left(n);
            self.row_used[region.clone()].rotate_left(n);
            self.wrapped[region.clone()].rotate_left(n);
            self.row_content_gen[region].rotate_left(n);
            (bottom + 1 - n)..=bottom
        } else {
            self.screen[region.clone()].rotate_right(n);
            self.row_used[region.clone()].rotate_right(n);
            self.wrapped[region.clone()].rotate_right(n);
            self.row_content_gen[region].rotate_right(n);
            top..=(top + n - 1)
        };
        let unkept = up && to_scrollback && self.max_scrollback == 0;
        let to_scrollback = to_scrollback && self.max_scrollback > 0 && self.cols > 0;
        // Lines that leave for the scrollback take their wrap with them.
        // Otherwise the line above the region lost its continuation, and so
        // did the row a downward move left at the bottom.
        if !to_scrollback {
            self.end_wrap_into(top);
        }
        if !up && self.is_line_wrapped(bottom) {
            self.set_line_wrapped(bottom, false);
        }
        for row in blanks.clone() {
            let wrapped = std::mem::replace(&mut self.wrapped[row], false);
            let used = std::mem::replace(&mut self.row_used[row], 0).min(self.cols);
            if to_scrollback {
                self.scroll_row_off(row, used, wrapped);
            } else {
                self.screen[row][..used].fill(Cell::default());
            }
            if bg != DEFAULT_BG || border_id != 0 {
                self.screen[row].fill(Cell {
                    bg: PackedColor::pack(bg),
                    border_id,
                    ..Cell::default()
                });
                self.row_used[row] = self.cols;
            }
        }
        // Blanked rows changed content; rows that merely moved keep the
        // content generation they already had (ENH-038).
        self.mark_rows_content(*blanks.start(), *blanks.end());
        if to_scrollback {
            self.total_lines_scrolled += n;
            // The floor is computed after the pushes, so a batch that
            // crosses the cap mid-way still evicts zones in the rows it
            // dropped.
            self.evict_zones(self.oldest_row());
            n
        } else if unkept {
            self.drop_unkept_lines(n);
            0
        } else {
            0
        }
    }

    /// Count `count` lines that left the top of a screen without history.
    fn drop_unkept_lines(&mut self, count: usize) {
        self.unkept_lines += count;
        self.evict_zones(self.oldest_row());
    }

    /// Move screen row `row` (with `used` written cells) into the scrollback
    /// and leave a blank row in its place.
    ///
    /// A full-width line moves by pointer, and the row the scrollback
    /// evicts becomes the blank screen row. With compact scrollback
    /// ([`Grid::set_compact_scrollback`]) a line is stored without its
    /// trailing default cells instead: only the written cells are copied,
    /// so the cost of a scrolled line follows its text rather than the
    /// screen width, and the screen row stays in place (warm in cache) for
    /// the next line.
    fn scroll_row_off(&mut self, row: usize, used: usize, wrapped: bool) {
        let len = if wrapped || !self.compact_scrollback {
            self.cols
        } else {
            super::used_len(&self.screen[row][..used])
        };
        if len == self.cols {
            let line = std::mem::take(&mut self.screen[row]);
            let spare = self.push_scrollback_row(line, wrapped);
            self.screen[row] = self.recycle_row(spare);
        } else {
            // The row is taken out so the fallible copy can borrow `self`;
            // a failed copy still blanks the screen row and keeps the
            // line's scrollback slot (as an empty line).
            let mut cells = std::mem::take(&mut self.screen[row]);
            let line = self.copy_line_or_empty(&cells[..len]);
            cells[..used].fill(Cell::default());
            self.screen[row] = cells;
            let _evicted = self.push_scrollback_row(line, wrapped);
        }
    }

    /// Scroll up by n lines
    pub fn scroll_up(&mut self, n: usize) {
        self.scroll_up_with_pen(n, DEFAULT_BG, 0);
    }

    /// [`Grid::scroll_up`] with a background and a border pen on the lines that
    /// enter at the bottom.
    pub(crate) fn scroll_up_with_pen(&mut self, n: usize, bg: Color, border_id: u32) {
        let n = n.min(self.rows);
        if n == 0 {
            return;
        }
        // The top n rows move into scrollback by ownership (no per-cell
        // clone), the rest shift up by pointer, and the n fresh blank rows
        // at the bottom take fresh content stamps (ENH-038).
        let bottom = self.rows - 1;
        self.rotate_region(n, 0, bottom, true, true, bg, border_id);
        self.mark_rows_damage(0, bottom);
        self.record_scroll_op(0, bottom, n as i32);
    }

    /// Scroll down by n lines
    pub fn scroll_down(&mut self, n: usize) {
        self.scroll_down_with_pen(n, DEFAULT_BG, 0);
    }

    /// [`Grid::scroll_down`] with a background and a border pen on the lines that
    /// enter at the top.
    pub(crate) fn scroll_down_with_pen(&mut self, n: usize, bg: Color, border_id: u32) {
        let n = n.min(self.rows);
        if n == 0 {
            return;
        }
        // Rows move down by pointer; rows [0, n) land on stale bottom
        // content and are cleared.
        let bottom = self.rows - 1;
        self.rotate_region(n, 0, bottom, false, false, bg, border_id);
        self.mark_rows_damage(0, bottom);
        self.record_scroll_op(0, bottom, -(n as i32));
    }

    /// Scroll up within a region. Returns `false` if parameters are invalid.
    pub fn scroll_region_up(&mut self, n: usize, top: usize, bottom: usize) -> bool {
        self.scroll_region_up_with_pen(n, top, bottom, DEFAULT_BG, 0)
    }

    /// [`Grid::scroll_region_up`] with a background and a border pen on the lines
    /// that enter at the bottom of the region.
    pub(crate) fn scroll_region_up_with_pen(
        &mut self,
        n: usize,
        top: usize,
        bottom: usize,
        bg: Color,
        border_id: u32,
    ) -> bool {
        if top >= self.rows || bottom >= self.rows || top > bottom {
            #[cfg(debug_assertions)]
            eprintln!(
                "Invalid scroll region up: top={} bottom={} rows={}",
                top, bottom, self.rows
            );
            return false;
        }

        let n = n.min(bottom - top + 1);

        let whole_screen = top == 0 && bottom == self.rows - 1 && self.max_scrollback > 0;
        if whole_screen && n > 0 {
            // scroll_up marks every row damaged itself.
            self.scroll_up_with_pen(n, bg, border_id);
            return true;
        }
        self.mark_rows_damage(top, bottom);
        if whole_screen {
            return true;
        }

        // A region anchored at the top of the screen (a status line below
        // it) still sends its departing lines to the scrollback.
        self.rotate_region(n, top, bottom, true, top == 0, bg, border_id);
        if n > 0 {
            self.record_scroll_op(top, bottom, n as i32);
        }
        true
    }

    /// Scroll down within a region. Returns `false` if parameters are invalid.
    pub fn scroll_region_down(&mut self, n: usize, top: usize, bottom: usize) -> bool {
        self.scroll_region_down_with_pen(n, top, bottom, DEFAULT_BG, 0)
    }

    /// [`Grid::scroll_region_down`] with a background and a border pen on the lines
    /// that enter at the top of the region.
    pub(crate) fn scroll_region_down_with_pen(
        &mut self,
        n: usize,
        top: usize,
        bottom: usize,
        bg: Color,
        border_id: u32,
    ) -> bool {
        if top >= self.rows || bottom >= self.rows || top > bottom {
            #[cfg(debug_assertions)]
            eprintln!(
                "Invalid scroll region down: top={} bottom={} rows={}",
                top, bottom, self.rows
            );
            return false;
        }

        let n = n.min(bottom - top + 1);
        self.mark_rows_damage(top, bottom);
        self.rotate_region(n, top, bottom, false, false, bg, border_id);
        if n > 0 {
            self.record_scroll_op(top, bottom, -(n as i32));
        }
        true
    }

    /// Resize the grid
    /// Resize WITHOUT reflow: every row keeps its screen position and is
    /// truncated or right-padded to the new width; wrap flags are cleared.
    ///
    /// The alternate screen must resize this way. A full-screen app draws
    /// the alt screen cell by cell and redraws it on SIGWINCH — often only
    /// the cells it believes changed (ratatui, curses). Reflowing joins or
    /// splits its rows, so cells the app thinks are still in place move,
    /// and the scramble persists (kanban-tui/top garbled after any
    /// resize). xterm, tmux, and every other emulator leave the alt screen
    /// un-reflowed for exactly this reason.
    pub fn resize_without_reflow(&mut self, cols: usize, rows: usize) {
        if self.cols == cols && self.rows == rows {
            return;
        }
        if cols == 0 || rows == 0 {
            return;
        }
        let copy_cols = cols.min(self.cols);
        let mut screen = std::mem::take(&mut self.screen);
        screen.truncate(rows);
        for row in &mut screen {
            let mut cells = std::mem::take(row).into_vec();
            cells.truncate(copy_cols);
            if cols < self.cols && cells[cols - 1].flags.wide_char() {
                cells[cols - 1].reset();
            }
            cells.resize(cols, Cell::default());
            *row = cells.into_boxed_slice();
        }
        screen.resize_with(rows, || super::blank_row(cols));
        self.screen = screen;
        self.row_used.truncate(rows);
        for used in &mut self.row_used {
            *used = (*used).min(cols);
        }
        self.row_used.resize(rows, 0);
        self.wrapped = vec![false; rows];
        self.cols = cols;
        self.rows = rows;
        self.reset_damage_for_resize();
    }

    /// Reset per-row damage generations to the new row count and mark every
    /// row: a resize moves content even when the cell data survives
    /// unchanged.
    pub(in crate::grid) fn reset_damage_for_resize(&mut self) {
        self.row_gen = vec![0u64; self.rows];
        self.row_content_gen = vec![0u64; self.rows];
        self.mark_rows_content(0, self.rows.saturating_sub(1));
        // A resize or reflow moves/rewraps content wholesale; the scroll
        // log cannot describe it, so older generations get the full-redraw
        // sentinel (ENH-038).
        self.invalidate_scroll_log();
    }

    /// Resize the visible grid to `cols` × `rows`. A width change reflows the
    /// visible screen; the scrollback is never rebuilt — stored lines keep
    /// the width they scrolled off at (renderers handle short lines by
    /// padding). A height-only change pads or cuts rows at the bottom; a
    /// screen with a cursor goes through [`Grid::resize_with_cursor`], which
    /// keeps the cursor's line. Every visible row is marked damaged. A no-op when the size is unchanged or either
    /// dimension is zero.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.resize_inner(cols, rows, None, &mut false, &[]);
    }

    /// [`Grid::resize`] for a screen with a cursor, which follows its text
    /// through the reflow: `positions` holds the cursor and the saved cursor
    /// before the resize and where they land after it. On a width change a
    /// position lands on the same column of the same logical line, and on that
    /// line's first row still on the screen when the reflow pushed its own into
    /// the scrollback. The cursor's row counts as content, blank or not, so
    /// the reflow pushes as many rows as keep it below the text it stood
    /// below. Past its line's text it stays that far past it, as far as
    /// the row has room. A pending wrap survives only where the cursor lands in
    /// the last column, or one is gained where the cursor's text now ends exactly
    /// at the row's end. Without a width change, a shrink that would cut the
    /// cursor's row off first scrolls the rows above it into the scrollback
    /// (dropped when the grid keeps none), and both positions move up with
    /// their lines; otherwise the cursor is only clamped into the new width.
    /// For a size the grid refuses nothing changes ([`Grid::resize`]).
    pub fn resize_with_cursor(
        &mut self,
        cols: usize,
        rows: usize,
        positions: &mut ScreenPositions,
    ) {
        self.resize_inner(cols, rows, Some(positions), &mut false, &[]);
    }

    /// [`Grid::resize_with_cursor`] for a saved cursor that may hold a
    /// pending wrap. `saved_wrap` says whether it does, and on a width change
    /// comes back saying whether it still does; otherwise it is left as it
    /// was. After a reflow, returns the row each old screen row's first cell
    /// moved to and the row its last cell moved to, negative for one that left
    /// the screen at the top. Zones move with their rows here.
    ///
    /// `covered` holds `(row, rows)` spans something besides text occupies;
    /// a reflow counts them as content, so they stay on the screen.
    pub(crate) fn resize_with_saved_wrap(
        &mut self,
        cols: usize,
        rows: usize,
        positions: &mut ScreenPositions,
        saved_wrap: &mut bool,
        covered: &[(usize, usize)],
    ) -> Option<(Vec<isize>, Vec<isize>)> {
        self.resize_inner(cols, rows, Some(positions), saved_wrap, covered)
    }

    fn resize_inner(
        &mut self,
        cols: usize,
        rows: usize,
        positions: Option<&mut ScreenPositions>,
        saved_wrap: &mut bool,
        covered: &[(usize, usize)],
    ) -> Option<(Vec<isize>, Vec<isize>)> {
        if self.cols == cols && self.rows == rows {
            return None;
        }

        if cols == 0 || rows == 0 {
            return None;
        }

        if self.cols == cols {
            // Width unchanged: rows are padded or cut at the bottom. A screen
            // with a cursor first scrolls up by as many rows as keep the
            // cursor's line on screen, as xterm and xterm.js do; rows below
            // the cursor go, blank or not.
            let pushed = positions
                .as_ref()
                .map_or(0, |p| p.cursor.1.saturating_sub(rows - 1))
                .min(self.rows.saturating_sub(rows));
            self.scroll_up(pushed);

            self.screen.resize_with(rows, || super::blank_row(cols));
            self.row_used.resize(rows, 0);
            self.wrapped.resize(rows, false);
            self.rows = rows;
            self.reset_damage_for_resize();

            if let Some(positions) = positions {
                let (col, row, pending_wrap) = positions.cursor;
                let row = row.saturating_sub(pushed).min(rows - 1);
                positions.cursor = (col.min(cols - 1), row, pending_wrap);
                if pushed > 0 {
                    positions.saved = positions
                        .saved
                        .map(|(col, row)| (col, row.saturating_sub(pushed).min(rows - 1)));
                }
            }

            // Growing pulls nothing back from the scrollback
            return None;
        }

        // Width changed: reflow the visible screen. Scrollback lines keep
        // their original widths — resizing cost is bounded by the viewport
        // rows, never the scrollback. (`Grid::resize_xterm` is the other
        // way: the scrollback and the screen reflow as one buffer.)
        let (moved, moved_rows) =
            self.reflow_main_grid(cols, rows, positions.as_deref(), saved_wrap, covered);
        self.reset_damage_for_resize();
        if let (Some(positions), Some(moved)) = (positions, moved) {
            *positions = moved;
        }
        Some(moved_rows)
    }

    /// Push reflowed excess lines into scrollback (resize path) with the
    /// same bookkeeping as a scroll: every pushed row advances
    /// `total_lines_scrolled`, and zones that fall below the new scrollback
    /// floor are evicted into the evicted buffer for `ZoneScrolledOut`.
    fn reflow_push_lines(
        &mut self,
        rows: &[Vec<Cell>],
        wrapped: &[bool],
        cols: usize,
        count: usize,
    ) {
        if self.max_scrollback == 0 || count == 0 {
            return;
        }
        let mut full = Vec::with_capacity(cols);
        for (line_idx, row) in rows.iter().take(count).enumerate() {
            let is_wrapped = wrapped.get(line_idx).copied().unwrap_or(false);
            full.clear();
            full.extend_from_slice(row);
            full.resize(cols, Cell::default());
            let line = self.copy_line_or_empty(&full);
            let _evicted = self.push_scrollback_row(line, is_wrapped);
        }
        self.total_lines_scrolled += count;
        // The floor is computed after the pushes, so a batch that crosses
        // the cap mid-way still evicts zones in the rows it dropped.
        self.evict_zones(self.oldest_row());
    }

    /// Rewrap the visible screen at `new_cols` × `new_rows` from the first row.
    /// The cursor and the saved cursor of `positions`, positions on the old
    /// screen, follow their text through the reflow
    /// ([`Grid::resize_with_cursor`]).
    fn reflow_main_grid(
        &mut self,
        new_cols: usize,
        new_rows: usize,
        positions: Option<&ScreenPositions>,
        saved_wrap: &mut bool,
        covered: &[(usize, usize)],
    ) -> (Option<ScreenPositions>, (Vec<isize>, Vec<isize>)) {
        let (old_cols, old_rows) = (self.cols, self.rows);
        let positions = positions.copied();
        let tracked = positions.map(|positions| {
            [
                Some(positions.cursor),
                positions.saved.map(|(col, row)| (col, row, *saved_wrap)),
            ]
            .map(|position| {
                position.map(|(col, row, pending_wrap)| {
                    (
                        self.logical_position(col, row, pending_wrap),
                        pending_wrap,
                        self.follows_written_text(col, row),
                    )
                })
            })
        });
        let (logical_lines, row_starts) = self.extract_main_grid_logical_lines(old_cols, old_rows);
        let mut moved_rows = Vec::with_capacity(old_rows);
        let mut moved_ends = Vec::with_capacity(old_rows);
        // The reflowed rows without their blank padding: a tall screen made
        // wide holds far more lines than either size, so a row is padded only
        // where it is copied to.
        let mut all_cells: Vec<Vec<Cell>> = Vec::new();
        let mut all_wrapped = Vec::new();
        let mut all_used = Vec::new();
        // Each tracked position's row and column in the reflowed buffer.
        let mut tracked_screen: [Option<(usize, usize)>; 2] = [None, None];

        for (line_index, logical_line) in logical_lines.iter().enumerate() {
            if let Some(tracked) = &tracked {
                for (slot, screen) in tracked.iter().zip(tracked_screen.iter_mut()) {
                    if let Some(((index, logical_col), ..)) = slot {
                        if *index == line_index {
                            let (row_in_line, col) =
                                place_in_line(logical_line, new_cols, *logical_col);
                            *screen = Some((all_wrapped.len() + row_in_line, col));
                        }
                    }
                }
            }

            // Old rows start and end in ascending columns of their line.
            let mut starts = LinePlacer::new(logical_line, new_cols);
            let mut ends = LinePlacer::new(logical_line, new_cols);

            // Old rows are in line order, so theirs come next.
            while let Some(&(index, column)) = row_starts.get(moved_rows.len()) {
                if index != line_index {
                    break;
                }
                let row_in_line = starts.place(column).0;
                moved_rows.push((all_wrapped.len() + row_in_line) as isize);
            }

            let (cells, rows) = self.rewrap_logical_line(logical_line, new_cols);

            // An old row ends where the next one of its line starts, or with
            // the line.
            while moved_ends.len() < moved_rows.len() {
                let old = moved_ends.len();
                let end = match row_starts.get(old + 1) {
                    Some(&(index, column)) if index == line_index => {
                        let last = column.saturating_sub(1).max(row_starts[old].1);
                        all_wrapped.len() + ends.place(last).0
                    }
                    _ => all_wrapped.len() + rows.len().saturating_sub(1),
                };
                moved_ends.push((end as isize).max(moved_rows[old]));
            }

            if cells.is_empty() {
                all_cells.push(Vec::new());
                all_wrapped.push(false);
                all_used.push(0);
                continue;
            }

            for (i, row_cells) in cells.chunks(new_cols).enumerate() {
                all_cells.push(row_cells.to_vec());
                let (wrapped, used) = rows.get(i).copied().unwrap_or((false, new_cols));
                all_wrapped.push(wrapped);
                all_used.push(used);
            }
        }

        let last_content_line = all_cells
            .iter()
            .rposition(|row| {
                row.iter()
                    .any(|c| c.c != ' ' || !c.is_empty() || c.has_combining_chars())
            })
            .map_or(0, |line_idx| line_idx + 1);

        // A blank last row that says it wraps belongs to no line.
        moved_rows.resize(old_rows, all_wrapped.len() as isize);
        moved_ends.resize(old_rows, all_wrapped.len() as isize);
        let effective_lines = covered
            .iter()
            .filter_map(|&(row, rows)| Some(*moved_rows.get(row)? as usize + rows))
            .fold(last_content_line.max(1), usize::max);
        // The cursor's row is occupied, blank or not: the next output goes
        // there, not onto the text above it.
        let effective_lines = tracked_screen[0].map_or(effective_lines, |(row, _)| {
            effective_lines.max(row + 1)
        });
        // A span or the cursor can reach past the last reflowed line.
        if effective_lines > all_wrapped.len() {
            all_cells.resize_with(effective_lines, Vec::new);
            all_wrapped.resize(effective_lines, false);
            all_used.resize(effective_lines, 0);
        }
        let excess_lines = effective_lines.saturating_sub(new_rows);
        // Zones move before the push, which evicts by their rows.
        self.reflow_zones(&moved_rows, &moved_ends, excess_lines + new_rows);
        for row in moved_rows.iter_mut().chain(&mut moved_ends) {
            *row -= excess_lines as isize;
        }
        if excess_lines > 0 {
            self.reflow_push_lines(&all_cells, &all_wrapped, new_cols, excess_lines);
            all_cells.drain(..excess_lines);
            all_wrapped.drain(..excess_lines);
            all_used.drain(..excess_lines);
            if self.max_scrollback == 0 {
                self.drop_unkept_lines(excess_lines);
            }
        }

        // A position whose own row left for the scrollback lands on the
        // screen's first row.
        let landed = tracked_screen.map(|screen| {
            screen.map(|(row, col)| {
                if row < excess_lines {
                    (0, 0)
                } else {
                    (
                        col.min(new_cols - 1),
                        (row - excess_lines).min(new_rows - 1),
                    )
                }
            })
        });
        // No wrap is pending for a position whose row left the screen.
        let stayed = |slot: usize| tracked_screen[slot].filter(|(row, _)| *row >= excess_lines);
        // Still pending only past a full row, not on a free last column.
        let still_wraps = |slot: usize, wrapped: bool, col: usize| {
            wrapped && col == new_cols - 1 && stayed(slot).is_some_and(|(_, col)| col >= new_cols)
        };
        // A position also starts to wrap when the reflow leaves it past a
        // row that its own text fills.
        let wraps_now = |slot: usize, wrapped: bool, follows_text: bool, col: usize| {
            still_wraps(slot, wrapped, col)
                || (follows_text && stayed(slot).is_some_and(|(_, col)| col == new_cols))
        };
        if let (Some(tracked), Some((col, _))) = (&tracked, landed[1]) {
            *saved_wrap = tracked[1]
                .is_some_and(|(_, wrapped, follows_text)| wraps_now(1, wrapped, follows_text, col));
        }
        let moved =
            match (positions, tracked) {
                (Some(positions), Some(tracked)) => tracked[0].zip(landed[0]).map(
                    |((_, pending_wrap, follows_text), (col, row))| ScreenPositions {
                        cursor: (col, row, wraps_now(0, pending_wrap, follows_text, col)),
                        saved: landed[1].or(positions.saved),
                    },
                ),
                _ => None,
            };

        let mut new_wrapped = vec![false; new_rows];
        let lines_to_copy = all_wrapped.len().min(new_rows);
        new_wrapped[..lines_to_copy].copy_from_slice(&all_wrapped[..lines_to_copy]);
        self.cols = new_cols;
        self.rows = new_rows;
        all_cells.truncate(new_rows);
        self.screen = all_cells
            .into_iter()
            .map(|row| padded_row(row, new_cols))
            .collect();
        self.screen
            .resize_with(new_rows, || super::blank_row(new_cols));
        all_used.resize(new_rows, 0);
        self.row_used = all_used;
        self.wrapped = new_wrapped;
        (moved, (moved_rows, moved_ends))
    }

    /// Whether `col` of screen row `row` is directly after what was printed
    /// there: its written part, its last cell that is not blank, or its last
    /// character, with only coloured blanks behind it.
    fn follows_written_text(&self, col: usize, row: usize) -> bool {
        self.row(row).is_some_and(|cells| {
            col == self.row_used[row] || col == super::used_len(cells) || col == text_end(cells)
        })
    }

    /// The logical line screen row `row` is part of, by its index among the
    /// screen's logical lines, and the column `col` of that row counts from the
    /// line's first column. A wrap pending on the cursor stands past the row's
    /// last column.
    fn logical_position(&self, col: usize, row: usize, pending_wrap: bool) -> (usize, usize) {
        // A row's wrap flag says it continues on the row below, so a logical
        // line ends at every row without one.
        let mut line_start = row;
        while line_start > 0 && self.is_line_wrapped(line_start - 1) {
            line_start -= 1;
        }
        let line_index = (0..line_start)
            .filter(|row_above| !self.is_line_wrapped(*row_above))
            .count();
        // A wrap pending at a right margin inside the screen is not one past
        // the row.
        let col = if pending_wrap && col + 1 == self.cols {
            self.cols
        } else {
            col
        };
        // A one-column row holds one cell, and a wide one counts two of the
        // line's columns.
        if self.cols == 1 {
            let width = |row| self.row(row).map_or(1, |cells: &[Cell]| cells[0].width());
            let above: usize = (line_start..row).map(width).sum();
            return (line_index, above + col * width(row));
        }
        let pads = (line_start..row)
            .filter(|&above| {
                self.row_without_pad(above)
                    .is_some_and(|c| c.len() < self.cols)
            })
            .count();
        (line_index, (row - line_start) * self.cols + col - pads)
    }

    /// The screen's logical lines, and for each row the line it is part of
    /// and the column of that line its first cell holds.
    fn extract_main_grid_logical_lines(
        &self,
        old_cols: usize,
        old_rows: usize,
    ) -> (Vec<Line>, Vec<(usize, usize)>) {
        let mut logical_lines = Vec::new();
        let mut current_line: Line = Vec::new();
        let mut row_starts = Vec::with_capacity(old_rows);
        let mut column = 0;
        for row in 0..old_rows {
            row_starts.push((logical_lines.len(), column));
            let end = self.row_without_pad(row).map_or(old_cols, <[Cell]>::len);
            for col in 0..end {
                if let Some(cell) = self.get(col, row) {
                    if cell.flags.wide_char_spacer() {
                        continue;
                    }
                    // The spacer is rebuilt at the new width; it keeps the
                    // border set it carried, which is a masked variant of
                    // the base's and not the base's own.
                    let spacer_border_id = self
                        .get(col + 1, row)
                        .filter(|next| next.flags.wide_char_spacer())
                        .map_or(0, |next| next.border_id);
                    column += cell.width();
                    current_line.push(LogicalCell {
                        cell: cell.clone(),
                        spacer_border_id,
                    });
                }
            }
            if !self.is_line_wrapped(row) {
                while current_line
                    .last()
                    .is_some_and(|lc| lc.cell == Cell::default())
                {
                    current_line.pop();
                }
                logical_lines.push(std::mem::take(&mut current_line));
                column = 0;
            }
        }
        if !current_line.is_empty() {
            logical_lines.push(current_line);
        }
        (logical_lines, row_starts)
    }

    /// `line` cut into rows of `width`: the cells, and for each row whether it
    /// continues on the next one and its written part. The coloured blanks
    /// that end a line stop at the end of the text's last row.
    fn rewrap_logical_line(&self, line: &Line, width: usize) -> (Vec<Cell>, Vec<(bool, usize)>) {
        let mut new_cells = Vec::new();
        let mut rows = Vec::new();
        let mut current_col = 0;
        let text = text_len(line);

        for (index, lc) in line.iter().enumerate() {
            // A wide cell takes all of a one-column row, without a spacer.
            let char_width = lc.cell.width().min(width);
            if current_col + char_width > width {
                if index >= text {
                    break;
                }
                rows.push((true, current_col));
                while current_col < width {
                    new_cells.push(Cell::default());
                    current_col += 1;
                }
                current_col = 0;
            }
            new_cells.push(lc.cell.clone());
            current_col += char_width;
            for _ in 1..char_width {
                new_cells.push(lc.cell.spacer_after(lc.spacer_border_id));
            }
        }
        rows.push((false, current_col));
        (new_cells, rows)
    }
}

/// The positions a screen has before and after [`Grid::resize_with_cursor`]
/// reflowed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenPositions {
    /// The cursor's column, its screen row, and whether a wrap is pending on
    /// it.
    pub cursor: (usize, usize, bool),
    /// The saved cursor's column and screen row, when the screen has one.
    pub saved: Option<(usize, usize)>,
}

/// Where column `logical_col` of a logical line (counted from the line's first
/// column) is once the line is rewrapped at `width`: its `(row within the
/// line, column)`, cut where [`Grid::rewrap_logical_line`] cuts. Past the
/// line's cells the position stays on the line's last row, as far past its text
/// as it was; the column may be past the row, for the caller to clamp.
fn place_in_line(line: &Line, width: usize, logical_col: usize) -> (usize, usize) {
    LinePlacer::new(line, width).place(logical_col)
}

/// [`place_in_line`] for columns asked in ascending order: each call goes on
/// from where the last one stopped, so a line is walked once.
struct LinePlacer<'a> {
    text: &'a [LogicalCell],
    width: usize,
    index: usize,
    row: usize,
    col: usize,
    /// The line's columns before cell `index`; a wide cell that does not fit
    /// leaves `col` short of them at the row's end.
    columns: usize,
}

impl<'a> LinePlacer<'a> {
    fn new(line: &'a Line, width: usize) -> Self {
        Self {
            text: &line[..text_len(line)],
            width,
            index: 0,
            row: 0,
            col: 0,
            columns: 0,
        }
    }

    /// `logical_col` must not be below that of an earlier call.
    fn place(&mut self, logical_col: usize) -> (usize, usize) {
        while let Some(lc) = self.text.get(self.index) {
            let char_width = lc.cell.width();
            let taken = char_width.min(self.width);
            if self.col + taken > self.width {
                self.row += 1;
                self.col = 0;
            }
            if logical_col < self.columns + char_width {
                let into_wide = logical_col > self.columns && taken > 1;
                return (self.row, self.col + usize::from(into_wide));
            }
            self.columns += char_width;
            self.col += taken;
            self.index += 1;
        }
        let past = logical_col.saturating_sub(self.columns);
        (self.row, self.col + past)
    }
}

/// A reflowed row as a screen row of `cols` cells.
fn padded_row(mut row: Vec<Cell>, cols: usize) -> Box<[Cell]> {
    row.resize(cols, Cell::default());
    row.into_boxed_slice()
}

/// The column behind the last character of a screen row, by the rule of
/// [`text_len`].
fn text_end(cells: &[Cell]) -> usize {
    cells
        .iter()
        .enumerate()
        .rfind(|(_, cell)| {
            !cell.flags.wide_char_spacer()
                && (cell.c != ' ' || !cell.is_empty() || cell.has_combining_chars())
        })
        .map_or(0, |(col, cell)| col + cell.width())
}

/// How many leading cells of `line` are its text. The rest are blanks that
/// carry only colours: they are kept, but never start a row of their own.
fn text_len(line: &[LogicalCell]) -> usize {
    line.iter()
        .rposition(|lc| lc.cell.c != ' ' || !lc.cell.is_empty() || lc.cell.has_combining_chars())
        .map_or(0, |last| last + 1)
}

/// One non-spacer cell of a logical line during a reflow, with the border
/// id of the spacer that followed it on the screen when it is the base of
/// a wide pair (0 otherwise, and for a base without a spacer).
struct LogicalCell {
    cell: Cell,
    spacer_border_id: u32,
}

/// A logical line: the cells of one unwrapped screen line, spacers aside.
type Line = Vec<LogicalCell>;

#[cfg(test)]
mod tests {
    use crate::cell::Cell;
    use crate::color::Color;
    use crate::grid::{Grid, ScreenPositions, ScrollDamage, MAX_SCROLL_OPS};

    fn grid() -> Grid {
        Grid::new(8, 6, 100)
    }

    fn fill(grid: &mut Grid, ch: char) {
        for row in 0..grid.rows() {
            for col in 0..grid.cols() {
                grid.set(col, row, Cell::new(ch));
            }
        }
    }

    fn content_dirty_rows(grid: &Grid, since: u64) -> Vec<u32> {
        let mut rows = Vec::new();
        grid.for_each_content_damage_range_since(since, |s, e| rows.extend(s..=e));
        rows
    }

    #[test]
    fn scroll_up_reports_delta_and_only_cleared_rows() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        g.scroll_up(1);

        let d = g.scroll_damage_since(since);
        assert_eq!(
            d,
            ScrollDamage {
                full_redraw: false,
                top: 0,
                bottom: 5,
                delta: 1
            }
        );
        assert_eq!(content_dirty_rows(&g, since), vec![5]);
        // Positional damage still covers every row: ENH-025 behavior unchanged.
        assert_eq!(g.damage_indices(since).count(), 6);
    }

    #[test]
    fn scroll_down_reports_negative_delta_and_cleared_top_rows() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        g.scroll_down(2);

        let d = g.scroll_damage_since(since);
        assert_eq!(d.delta, -2);
        assert_eq!(d.top, 0);
        assert_eq!(d.bottom, 5);
        assert!(!d.full_redraw);
        assert_eq!(content_dirty_rows(&g, since), vec![0, 1]);
    }

    #[test]
    fn region_scroll_reports_the_region() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        assert!(g.scroll_region_up(1, 2, 4));

        let d = g.scroll_damage_since(since);
        assert_eq!(d.top, 2);
        assert_eq!(d.bottom, 4);
        assert_eq!(d.delta, 1);
        assert!(!d.full_redraw);
        assert_eq!(content_dirty_rows(&g, since), vec![4]);
    }

    #[test]
    fn same_region_ops_compose_by_sum() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        g.scroll_up(1);
        g.scroll_up(2);

        assert_eq!(g.scroll_damage_since(since).delta, 3);
    }

    #[test]
    fn mixed_regions_fall_back_to_full_redraw() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        g.scroll_up(1);
        assert!(g.scroll_region_up(1, 1, 3));

        assert!(g.scroll_damage_since(since).full_redraw);
    }

    #[test]
    fn no_scrollback_grid_still_records_ops() {
        // Alt-screen-shaped grid: max_scrollback == 0, so scroll_region_up
        // takes the inline path instead of delegating to scroll_up.
        let mut g = Grid::new(8, 6, 0);
        fill(&mut g, 'x');
        let since = g.generation();
        assert!(g.scroll_region_up(1, 0, 5));

        let d = g.scroll_damage_since(since);
        assert_eq!(d.delta, 1);
        assert_eq!(content_dirty_rows(&g, since), vec![5]);
        assert_eq!(g.total_lines_scrolled(), 0);
    }

    #[test]
    fn resize_clears_scrollback_and_restore_invalidate_the_log() {
        let mut g = grid();
        fill(&mut g, 'x');
        let snap = g.capture_snapshot();

        let since = g.generation();
        g.resize(4, 3);
        assert!(g.scroll_damage_since(since).full_redraw);

        let since = g.generation();
        g.clear_scrollback();
        assert!(g.scroll_damage_since(since).full_redraw);

        let since = g.generation();
        g.restore_from_snapshot(&snap);
        assert!(g.scroll_damage_since(since).full_redraw);
    }

    #[test]
    fn resize_with_cursor_accounts_for_rows_moved_to_scrollback() {
        let mut g = Grid::new(8, 3, 100);
        for (row, text) in ["abcdefgh", "ijk", "last"].iter().enumerate() {
            for (col, c) in text.chars().enumerate() {
                g.set(col, row, Cell::new(c));
            }
        }
        let mut positions = ScreenPositions {
            cursor: (2, 1, false),
            saved: Some((5, 0)),
        };

        g.resize_with_cursor(4, 3, &mut positions);
        assert_eq!(g.scrollback_len(), 1);
        assert_eq!(g.get(2, 1).unwrap().c, 'k');
        assert_eq!(positions.cursor, (2, 1, false));
        assert_eq!(positions.saved, Some((1, 0)));
    }

    #[test]
    fn resize_without_reflow_clears_a_clipped_wide_character() {
        let mut g = grid_with_styled_pair("ab", "cdef");
        g.resize_without_reflow(3, 4);
        assert_eq!(g.get(1, 0).unwrap().c, 'b');
        assert_eq!(g.get(2, 0), Some(&Cell::default()));
        g.resize_without_reflow(8, 4);
        assert_eq!(g.get(2, 0), Some(&Cell::default()));
    }

    #[test]
    fn resize_with_cursor_follows_the_text_through_a_width_change_only() {
        let mut g = Grid::new(10, 4, 100);
        for (row, text) in ["abcdefghij", "klmn", "$ "].iter().enumerate() {
            for (col, c) in text.chars().enumerate() {
                g.set(col, row, Cell::new(c));
            }
        }
        g.set_line_wrapped(0, true);
        let mut positions = ScreenPositions {
            cursor: (2, 2, false),
            saved: Some((4, 1)),
        };

        g.resize_with_cursor(20, 4, &mut positions);
        assert_eq!(positions.cursor, (2, 1, false));
        assert_eq!(positions.saved, Some((14, 0)));

        positions.saved = Some((5, 3));
        g.resize_with_cursor(20, 1, &mut positions);
        assert_eq!(positions.cursor, (2, 0, false));
        // One row left the top to keep the cursor's line, and the save
        // moved with it, held on the screen.
        assert_eq!(positions.saved, Some((5, 0)));

        g.resize_with_cursor(0, 1, &mut positions);
        assert_eq!((g.cols(), g.rows()), (20, 1));
        assert_eq!(positions.cursor, (2, 0, false));
    }

    const PAIR_FG: Color = Color::Rgb(1, 2, 3);
    const PAIR_BG: Color = Color::Rgb(10, 20, 30);
    const PAIR_UNDERLINE: Color = Color::Rgb(200, 100, 50);

    /// A styled two-column cell: a non-default foreground, background and
    /// underline colour plus bold, so a spacer rebuilt without its
    /// attributes fails.
    fn styled_wide(c: char) -> Cell {
        let mut cell = Cell::new(c);
        cell.width = 2;
        cell.flags.set_wide_char(true);
        cell.flags.set_bold(true);
        cell.set_fg(PAIR_FG);
        cell.set_bg(PAIR_BG);
        cell.set_underline_color(Some(PAIR_UNDERLINE));
        cell
    }

    /// Row 0 of an 8-column grid: `prefix`, then the styled pair, then
    /// `suffix` (the row must be exactly full).
    fn grid_with_styled_pair(prefix: &str, suffix: &str) -> Grid {
        let mut g = Grid::new(8, 4, 100);
        for (col, c) in prefix.chars().enumerate() {
            g.set(col, 0, Cell::new(c));
        }
        let base = styled_wide('中');
        g.set(prefix.len(), 0, base);
        let mut spacer = Cell::default();
        spacer.flags.set_wide_char_spacer(true);
        g.set(prefix.len() + 1, 0, spacer);
        for (i, c) in suffix.chars().enumerate() {
            g.set(prefix.len() + 2 + i, 0, Cell::new(c));
        }
        assert_eq!(prefix.len() + 2 + suffix.len(), g.cols());
        g
    }

    /// Both halves of the pair at `(col, row)`: the base keeps the glyph,
    /// the spacer is still the spacer, and each carries the base's
    /// foreground, background, underline colour and bold flag.
    fn assert_styled_pair(g: &Grid, col: usize, row: usize) {
        let base = g.get(col, row).unwrap();
        let spacer = g.get(col + 1, row).unwrap();
        assert_eq!(base.c, '中');
        assert!(base.flags.wide_char());
        assert!(!base.flags.wide_char_spacer());
        assert!(spacer.flags.wide_char_spacer());
        assert!(!spacer.flags.wide_char());
        assert_eq!(spacer.c, ' ');
        assert_eq!(spacer.width(), 1);
        for cell in [base, spacer] {
            assert_eq!(cell.fg(), PAIR_FG);
            assert_eq!(cell.bg(), PAIR_BG);
            assert_eq!(cell.underline_color(), Some(PAIR_UNDERLINE));
            assert!(cell.flags.bold());
        }
    }

    #[test]
    fn resize_rewrap_keeps_wide_char_spacer_attributes() {
        // a b c d e 中(spacer) f: narrowing to 5 columns fills row 0 exactly
        // before the pair, so the pair moves whole onto row 1.
        let mut g = grid_with_styled_pair("abcde", "f");

        g.resize(5, 4);

        assert!(g.is_line_wrapped(0));
        assert_eq!(g.get(4, 0).unwrap().c, 'e');
        assert_styled_pair(&g, 0, 1);
        assert_eq!(g.get(2, 1).unwrap().c, 'f');
    }

    #[test]
    fn resize_rewrap_moves_a_wide_pair_whole_off_the_wrap_boundary() {
        // a b c d 中(spacer) e f: at 5 columns the base would land in the
        // last column and its spacer on the next row. The rewrap checks the
        // pair's full width first, so column 4 is padded and the pair moves
        // whole onto row 1 with its attributes intact.
        let mut g = grid_with_styled_pair("abcd", "ef");

        g.resize(5, 4);

        assert!(g.is_line_wrapped(0));
        assert!(g.get(4, 0).unwrap().is_empty());
        assert_styled_pair(&g, 0, 1);
        assert_eq!(g.get(2, 1).unwrap().c, 'e');
        assert_eq!(g.get(3, 1).unwrap().c, 'f');
    }

    #[test]
    fn log_overflow_falls_back_to_full_redraw() {
        let mut g = grid();
        fill(&mut g, 'x');
        let since = g.generation();
        for _ in 0..MAX_SCROLL_OPS {
            g.scroll_up(1);
        }
        // At the cap the whole history is still expressible.
        assert_eq!(g.scroll_damage_since(since).delta, MAX_SCROLL_OPS as i32);

        g.scroll_up(1);
        assert!(g.scroll_damage_since(since).full_redraw);
    }
}
