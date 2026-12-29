//! The buffer resize of xterm.js, ported from xterm.js 6.1 (`Buffer.resize`,
//! `Buffer._reflowLarger`, `Buffer._reflowSmaller` in `src/common/buffer/Buffer.ts` and the
//! helpers in `src/common/buffer/BufferReflow.ts`; MIT, Copyright (c) 2017-2019 The xterm.js
//! authors).
//!
//! xterm.js keeps the scrollback and the screen in one list of lines and resizes that list as a
//! whole: rows added at the bottom pull lines back from the scrollback while the cursor sits on
//! the last line, rows removed take the blank lines below the cursor first and then push the top
//! lines into the scrollback, and a width change rewraps every logical line, moving the cursor,
//! the saved cursor and the viewport with the lines. [`XtermBuffer`] is that list;
//! [`super::Grid::resize_xterm`] builds it from a grid, resizes it and stores it back.
//!
//! The port keeps xterm.js's statements and their order, including its edge cases (a cursor that
//! moves up when lines below it unwrap, lines dropped from the bottom when the screen is not
//! full), so the result matches xterm.js line for line, except for the cursor's line: xterm.js
//! leaves it unwrapped unless `reflowCursorLine` is set and only clamps the column, while here it
//! rewraps like any other and the cursor stays on its text. Where xterm.js would index past an
//! array (and throw) the port stops instead.

// The resize and reflow in this file are ported from xterm.js
// (https://github.com/xtermjs/xterm.js), which is under the MIT License:
//
// Copyright (c) 2017-2019, The xterm.js authors (https://github.com/xtermjs/xterm.js)
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

use crate::cell::Cell;
use crate::color::{Color, NamedColor};
use crate::grid::Grid;

/// The positions an xterm.js resize moves along with the lines
/// ([`Grid::resize_xterm`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BufferPositions {
    /// The cursor's column: the screen width while a wrap is pending (xterm.js's cursor stands
    /// past the last column then).
    pub cursor_col: usize,
    /// The cursor's screen row.
    pub cursor_row: usize,
    /// The saved cursor's column (DECSC).
    pub saved_col: usize,
    /// The saved cursor's screen row.
    pub saved_row: usize,
    /// The viewport's top line, a buffer line (scrollback first): the screen's first line when
    /// the viewport is at the bottom.
    pub viewport_top: usize,
}

/// Where an xterm.js resize moved the buffer's lines
/// ([`Grid::take_buffer_reflow`]), for callers that keep line numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferReflow {
    /// For every line before the resize (scrollback first, then the screen), its buffer line
    /// after the resize, or `None` when it went away: a row emptied by joining a wrapped line
    /// (xterm.js disposes the markers on it), a line dropped below the cursor, or one trimmed
    /// off the top.
    pub lines: Vec<Option<usize>>,
    /// Lines the resize trimmed off the top of the buffer; they count as trimmed lines, so the
    /// absolute number of buffer line `n` is the old first absolute line plus `trimmed + n`.
    pub trimmed: usize,
}

impl BufferReflow {
    /// The buffer line that holds the start of old line `old` after the resize: its own, or for
    /// a line that went away the nearest line above it that is still there.
    pub fn follow(&self, old: usize) -> Option<usize> {
        let end = old.min(self.lines.len().checked_sub(1)?);
        self.lines[..=end].iter().rev().find_map(|line| *line)
    }

    /// The last buffer line old line `old` reaches after the resize: the rows
    /// from [`Self::follow`] on that belong to the same logical line
    /// (`wraps_next` says whether a new line continues below) and come before
    /// the next old line that is still there. `None` when the line was trimmed
    /// off the top whole.
    fn follow_end(&self, old: usize, wraps_next: impl Fn(usize) -> bool) -> Option<usize> {
        let next = self.lines.iter().skip(old + 1).find_map(|line| *line);
        let mut end = match self.follow(old) {
            Some(line) => line,
            // Its head was trimmed. Only the last trimmed line before a
            // survivor can have a tail left in front of that survivor.
            None => match self.lines.get(old + 1) {
                Some(after) => after.filter(|after| *after > 0).map(|_| 0)?,
                None => 0,
            },
        };
        while wraps_next(end) && next.is_none_or(|next| end + 1 < next) {
            end += 1;
        }
        Some(end)
    }

    /// Where absolute row `abs`, the first row of something, is after the
    /// resize. `floor` was the oldest stored row before it, and the buffer has
    /// `new_len` lines now. A row that was trimmed gives the oldest row.
    pub(crate) fn start_row(&self, floor: usize, new_len: usize, abs: usize) -> usize {
        let first = floor + self.trimmed;
        match abs.checked_sub(floor) {
            Some(index) if index < self.lines.len() => {
                self.follow(index).map_or(first, |line| first + line)
            }
            Some(index) => first + new_len + (index - self.lines.len()),
            None => abs,
        }
    }

    /// [`Self::start_row`] for an inclusive last row. A row that was trimmed
    /// gives a row above the oldest one.
    pub(crate) fn end_row(
        &self,
        floor: usize,
        new_len: usize,
        abs: usize,
        wraps_next: impl Fn(usize) -> bool,
    ) -> usize {
        let first = floor + self.trimmed;
        match abs.checked_sub(floor) {
            Some(index) if index < self.lines.len() => self
                .follow_end(index, wraps_next)
                .map_or(first.saturating_sub(1), |line| first + line),
            _ => self.start_row(floor, new_len, abs),
        }
    }
}

impl Grid {
    /// Resize the way xterm.js resizes a buffer (`Buffer.resize`): the scrollback
    /// and the screen are one list of lines, so a taller screen pulls lines back from the
    /// scrollback, a shorter one drops the blank lines below the cursor before it pushes lines
    /// into the scrollback, and on a width change (`normal`, the buffer with scrollback) every
    /// logical line is rewrapped across the scrollback and the screen alike.
    /// `positions` (the cursor, the saved cursor and the viewport) move with their lines. Where
    /// every line went is kept for [`Grid::take_buffer_reflow`]. A no-op when the size is
    /// unchanged or either dimension is zero.
    pub fn resize_xterm(
        &mut self,
        cols: usize,
        rows: usize,
        normal: bool,
        positions: &mut BufferPositions,
    ) {
        if (self.cols == cols && self.rows == rows) || cols == 0 || rows == 0 {
            return;
        }
        let scrollback = self.scrollback_rows.len();
        let old_len = scrollback + self.rows;
        let floor = self.oldest_row();

        // A screen row written to its end has no free column.
        let full: Vec<bool> = (0..self.rows)
            .map(|row| {
                self.row_used[row] == self.cols
                    && self
                        .row_without_pad(row)
                        .is_some_and(|cells| cells.len() == self.cols)
            })
            .collect();

        // One list, xterm.js's way round: a line's flag says it continues the line above.
        let mut lines = Vec::with_capacity(old_len + rows);
        let mut continues = false;
        let stored = std::mem::take(&mut self.scrollback_rows);
        let stored_wrapped = std::mem::take(&mut self.scrollback_wrapped);
        for (index, (row, wraps)) in stored.into_iter().zip(stored_wrapped).enumerate() {
            lines.push(Line::from_cells(
                row.into_vec(),
                self.cols,
                continues,
                Some(index),
            ));
            continues = wraps;
        }
        for (row_index, row) in std::mem::take(&mut self.screen).into_iter().enumerate() {
            let mut line = Line::from_cells(
                row.into_vec(),
                self.cols,
                continues,
                Some(scrollback + row_index),
            );
            line.full = full[row_index];
            lines.push(line);
            continues = self.wrapped.get(row_index).copied().unwrap_or(false);
        }

        let mut buffer = XtermBuffer::new(
            lines,
            self.cols,
            self.rows,
            self.max_scrollback,
            normal,
            scrollback,
        );
        buffer.x = positions.cursor_col;
        buffer.y = positions.cursor_row;
        buffer.saved_x = positions.saved_col;
        buffer.saved_y = scrollback + positions.saved_row;
        buffer.ydisp = positions.viewport_top.min(scrollback);
        buffer.resize(cols, rows);

        // The engine keeps at most `max_scrollback` lines above the screen and exactly `rows`
        // screen rows.
        let mut ybase = buffer.ybase.min(buffer.lines.len());
        let over = ybase.saturating_sub(self.max_scrollback);
        if over > 0 {
            buffer.trim_start(over);
            ybase -= over;
            buffer.ydisp = buffer.ydisp.saturating_sub(over);
            buffer.saved_y = buffer.saved_y.saturating_sub(over);
        }
        buffer.lines.truncate(ybase + rows);

        let mut moved = vec![None; old_len];
        for (index, line) in buffer.lines.iter().enumerate() {
            if let Some(origin) = line.origin.filter(|origin| *origin < old_len) {
                moved[origin] = Some(index);
            }
        }
        let wraps_next: Vec<bool> = (0..buffer.lines.len())
            .map(|index| buffer.lines.get(index + 1).is_some_and(|line| line.wrapped))
            .collect();

        let mut lines = std::mem::take(&mut buffer.lines).into_iter().enumerate();
        for (index, line) in lines.by_ref().take(ybase) {
            let mut cells = line.cells;
            // A row that continues on the next one keeps the full width; a line's last row is
            // stored without its blank tail when the scrollback is compact.
            if wraps_next[index] || !self.compact_scrollback {
                cells.resize(cols, Cell::default());
            } else {
                cells.truncate(super::used_len(&cells));
            }
            self.scrollback_rows.push_back(cells.into_boxed_slice());
            self.scrollback_wrapped.push_back(wraps_next[index]);
        }
        let mut screen = Vec::with_capacity(rows);
        let mut row_used = Vec::with_capacity(rows);
        let mut wrapped = Vec::with_capacity(rows);
        for (index, line) in lines {
            let mut cells = line.cells;
            cells.resize(cols, Cell::default());
            // A printed blank at the end of a wrapped row is part of its text.
            row_used.push(if line.full && wraps_next[index] {
                cols
            } else {
                super::used_len(&cells)
            });
            screen.push(cells.into_boxed_slice());
            wrapped.push(wraps_next[index]);
        }
        while screen.len() < rows {
            screen.push(super::blank_row(cols));
            row_used.push(0);
            wrapped.push(false);
        }
        self.screen = screen;
        self.row_used = row_used;
        self.wrapped = wrapped;
        self.cols = cols;
        self.rows = rows;
        self.scrollback_lines = self.scrollback_rows.len();
        let trimmed = buffer.trimmed;
        self.total_lines_scrolled =
            (floor + trimmed + self.scrollback_lines).saturating_sub(self.unkept_lines);

        let reflow = BufferReflow {
            lines: moved,
            trimmed,
        };
        // Zones follow their lines.
        let new_len = ybase + rows;
        let first = floor + trimmed;
        let wraps = |line: usize| wraps_next.get(line).copied().unwrap_or(false);
        self.forget_zone_order();
        for zone in &mut self.zones {
            let start = reflow.start_row(floor, new_len, zone.abs_row_start);
            let end = reflow.end_row(floor, new_len, zone.abs_row_end, wraps);
            zone.abs_row_start = start;
            // A zone trimmed whole ends above `first` and is evicted.
            zone.abs_row_end = if end < first { end } else { end.max(start) };
        }
        self.evict_zones(first);

        positions.cursor_col = buffer.x;
        positions.cursor_row = buffer.y.min(rows - 1);
        positions.saved_col = buffer.saved_x;
        positions.saved_row = buffer.saved_y.saturating_sub(ybase).min(rows - 1);
        positions.viewport_top = buffer.ydisp.min(ybase);

        self.reset_damage_for_resize();
        self.last_buffer_reflow = Some(reflow);
    }

    /// Where the last [`Grid::resize_xterm`] moved the buffer's lines, once.
    pub fn take_buffer_reflow(&mut self) -> Option<BufferReflow> {
        self.last_buffer_reflow.take()
    }

    /// Where the last [`Grid::resize_xterm`] moved the buffer's lines, until it
    /// is taken.
    pub fn buffer_reflow(&self) -> Option<&BufferReflow> {
        self.last_buffer_reflow.as_ref()
    }
}

/// Whether xterm.js would count `cell` as content: a character a program wrote. Blank and erased
/// cells (a space with the built-in default foreground and no marks, whatever their background)
/// and the right half of a wide character have none, like xterm.js's null cells. A cell that
/// carries borders is content whatever its character: a bordered blank must not be trimmed as
/// trailing whitespace.
pub(crate) fn has_content(cell: &Cell) -> bool {
    !cell.flags.wide_char_spacer()
        && (cell.border_id != 0
            || (cell.c != '\0'
                && !(cell.c == ' '
                    && cell.combining.is_none()
                    && cell.fg.unpack() == Color::Named(NamedColor::White))))
}

/// One buffer line (xterm.js `BufferLine`). Cells past `cells.len()` (and below `len`) are null
/// cells, so a short scrollback row is used as it is stored.
#[derive(Debug, Clone, Default)]
pub(crate) struct Line {
    pub(crate) cells: Vec<Cell>,
    /// The line's length in cells (`BufferLine.length`).
    pub(crate) len: usize,
    /// `isWrapped`: this line continues the line above it.
    pub(crate) wrapped: bool,
    /// The line's index before the resize; `None` for a line the resize added.
    pub(crate) origin: Option<usize>,
    /// The first row of the cursor's wrapped line, while a resize reflows.
    holds_cursor_line: bool,
    /// Written to its end: a blank in the last column is a printed character,
    /// not the column a wide character left free. Scrollback lines do not say.
    full: bool,
}

impl Line {
    pub(crate) fn new(len: usize, wrapped: bool) -> Self {
        Self {
            cells: Vec::new(),
            len,
            wrapped,
            origin: None,
            holds_cursor_line: false,
            full: false,
        }
    }

    /// A line of `len` cells holding `cells` (cut to `len`).
    pub(crate) fn from_cells(
        mut cells: Vec<Cell>,
        len: usize,
        wrapped: bool,
        origin: Option<usize>,
    ) -> Self {
        cells.truncate(len);
        Self {
            cells,
            len,
            wrapped,
            origin,
            holds_cursor_line: false,
            full: false,
        }
    }

    fn cell(&self, index: usize) -> Cell {
        self.cells.get(index).cloned().unwrap_or_default()
    }

    /// `getWidth`: 2 for the left half of a wide character, 0 for its right half, else 1.
    pub(crate) fn width(&self, index: usize) -> usize {
        match self.cells.get(index) {
            Some(cell) if cell.flags.wide_char_spacer() => 0,
            Some(cell) if cell.flags.wide_char() => 2,
            _ => 1,
        }
    }

    /// `hasContent`.
    pub(crate) fn has_content(&self, index: usize) -> bool {
        index < self.len && self.cells.get(index).is_some_and(has_content)
    }

    /// `getTrimmedLength`: the cells up to and including the last one with content.
    pub(crate) fn trimmed_len(&self) -> usize {
        let end = self.cells.len().min(self.len);
        (0..end)
            .rev()
            .find(|&index| has_content(&self.cells[index]))
            .map_or(0, |index| index + self.width(index))
    }

    /// `setCell`.
    pub(crate) fn set_cell(&mut self, index: usize, cell: Cell) {
        if index >= self.len {
            return;
        }
        if index >= self.cells.len() {
            if cell == Cell::default() {
                return;
            }
            self.cells.resize(index + 1, Cell::default());
        }
        self.cells[index] = cell;
    }

    /// `replaceCells(start, end, nullCell)`: null cells over `[start, end)`, and over the other
    /// half of a wide character cut at either end.
    fn clear_cells(&mut self, start: usize, end: usize) {
        if start > 0 && self.width(start - 1) == 2 {
            self.set_cell(start - 1, Cell::default());
        }
        if end < self.len && end > 0 && self.width(end - 1) == 2 {
            self.set_cell(end, Cell::default());
        }
        let stop = end.min(self.len);
        if start >= stop {
            return;
        }
        if stop >= self.cells.len() {
            self.cells.truncate(start);
        } else {
            for cell in &mut self.cells[start..stop] {
                *cell = Cell::default();
            }
        }
    }

    /// `resize(cols, nullCell)`: a longer line gets null cells, a shorter one is cut (a wide
    /// character cut in half becomes a null cell).
    pub(crate) fn resize(&mut self, len: usize) {
        if len >= self.len {
            self.len = len;
            return;
        }
        self.cells.truncate(len);
        self.len = len;
        if len > 0 && self.width(len - 1) == 2 {
            self.set_cell(len - 1, Cell::default());
        }
    }
}

/// `copyCellsFrom` between two lines of `lines` (or within one), as a move of the cell range:
/// xterm.js picks the copy direction so overlapping ranges behave the same.
fn copy_cells(
    lines: &mut [Line],
    src: usize,
    src_col: usize,
    dest: usize,
    dest_col: usize,
    count: usize,
) {
    if count == 0 {
        return;
    }
    if src == dest {
        let cells: Vec<Cell> = (src_col..src_col + count)
            .map(|index| lines[src].cell(index))
            .collect();
        for (offset, cell) in cells.into_iter().enumerate() {
            lines[dest].set_cell(dest_col + offset, cell);
        }
        return;
    }
    let (from, to) = if src < dest {
        let (head, tail) = lines.split_at_mut(dest);
        (&head[src], &mut tail[0])
    } else {
        let (head, tail) = lines.split_at_mut(src);
        (&tail[0], &mut head[dest])
    };
    for offset in 0..count {
        to.set_cell(dest_col + offset, from.cell(src_col + offset));
    }
}

/// `getWrappedLineTrimmedLength`: the cells a row of a wrapped line holds. A row other than the
/// last counts as full, except when it ends in a null cell because the next row starts with a
/// wide character that did not fit.
pub(crate) fn wrapped_line_trimmed_len(lines: &[Line], index: usize, cols: usize) -> usize {
    if index + 1 == lines.len() {
        // A wide character alone in a row of one column counts as two cells.
        let len = lines[index].trimmed_len();
        return if cols == 1 { len.min(1) } else { len };
    }
    // At one column no wide character leaves a column free: every row of a
    // wrapped line holds a character, a blank one too.
    if lines[index].full || cols == 1 {
        return cols;
    }
    let ends_in_null = !lines[index].has_content(cols - 1) && lines[index].width(cols - 1) == 1;
    let next_starts_wide = lines[index + 1].width(0) == 2;
    if ends_in_null && next_starts_wide {
        cols - 1
    } else {
        cols
    }
}

/// `reflowSmallerGetNewLineLengths`: the length of each row a wrapped line takes at `new_cols`
/// (`new_cols - 1` where a wide character moves on to the next row).
pub(crate) fn reflow_smaller_new_line_lengths(
    lines: &[Line],
    old_cols: usize,
    new_cols: usize,
) -> Vec<usize> {
    let mut lengths = Vec::new();
    let cells_needed: usize = (0..lines.len())
        .map(|index| wrapped_line_trimmed_len(lines, index, old_cols))
        .sum();
    let mut src_col = 0;
    let mut src_line = 0;
    let mut cells_available = 0;
    while cells_available < cells_needed {
        if cells_needed - cells_available < new_cols {
            lengths.push(cells_needed - cells_available);
            break;
        }
        src_col += new_cols;
        let old_trimmed = wrapped_line_trimmed_len(lines, src_line, old_cols);
        if src_col > old_trimmed {
            src_col -= old_trimmed;
            src_line += 1;
        }
        let ends_with_wide = lines
            .get(src_line)
            .is_some_and(|line| src_col > 0 && line.width(src_col - 1) == 2);
        if ends_with_wide {
            src_col -= 1;
        }
        let length = if ends_with_wide {
            new_cols - 1
        } else {
            new_cols
        };
        // xterm.js locks up here at one column with a wide character.
        if length == 0 {
            break;
        }
        lengths.push(length);
        cells_available += length;
    }
    lengths
}

/// The cells a wrapped group's rows carry within their trimmed lengths,
/// widest-row rule applied, with the wide characters' spacer halves
/// skipped (they are padding; everything else, including a program-written
/// space, is content). This is the one-column rewrap's cell order.
fn each_non_spacer_cell(lines: &[Line], cols: usize) -> Vec<Cell> {
    let mut content = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let row_len = wrapped_line_trimmed_len(lines, index, cols);
        for cell_index in 0..row_len {
            let cell = line.cell(cell_index);
            if !cell.flags.wide_char_spacer() {
                content.push(cell);
            }
        }
    }
    content
}

/// Lay the one-column rows of a wrapped line out again at `new_cols`, which is
/// at least 2, each wide character with its spacer. Returns the row and column
/// behind the last character, and adds to `moved_from` the rows a wide
/// character did not fit on. A row never takes less than one old row, so the
/// group is long enough.
fn lay_out_one_column_line(
    group: &mut [Line],
    new_cols: usize,
    moved_from: &mut Vec<usize>,
) -> (usize, usize) {
    let content = each_non_spacer_cell(group, 1);
    for line in group.iter_mut() {
        line.cells.clear();
    }
    let (mut row, mut col) = (0, 0);
    for cell in content {
        let width = if cell.flags.wide_char() { 2 } else { 1 };
        if col + width > new_cols {
            moved_from.push(row);
            (row, col) = (row + 1, 0);
        }
        // The border pen of a spacer is its own, not the base cell's.
        let spacer = (width == 2).then(|| cell.spacer_after(0));
        group[row].set_cell(col, cell);
        if let Some(spacer) = spacer {
            group[row].set_cell(col + 1, spacer);
        }
        col += width;
        if col == new_cols {
            (row, col) = (row + 1, 0);
        }
    }
    (row, col)
}

/// Where the cursor stands in its wrapped line, in characters: columns move
/// with the width.
struct CursorInLine {
    /// The width of each of the line's characters.
    widths: Vec<usize>,
    /// The characters before the cursor.
    offset: usize,
    /// The free cells between the text and the cursor.
    gap: usize,
    /// The cursor is on the right half of the wide character at `offset`.
    on_spacer: bool,
}

/// xterm.js's `Buffer` as far as a resize touches it.
#[derive(Debug, Clone)]
pub(crate) struct XtermBuffer {
    /// Scrollback, then the screen.
    pub(crate) lines: Vec<Line>,
    /// `lines.maxLength`: the rows plus the scrollback.
    pub(crate) max_length: usize,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    /// The scrollback option.
    pub(crate) scrollback: usize,
    /// The normal buffer (it has scrollback and reflows); the alternate one has neither.
    pub(crate) has_scrollback: bool,
    /// The first screen line.
    pub(crate) ybase: usize,
    /// The viewport's top line.
    pub(crate) ydisp: usize,
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) saved_x: usize,
    /// The saved cursor's line (absolute in the buffer, as xterm.js saves `ybase + y`).
    pub(crate) saved_y: usize,
    /// Lines the resize dropped off the top of the buffer.
    pub(crate) trimmed: usize,
}

impl XtermBuffer {
    /// A buffer of `cols` × `rows` holding `lines`, its screen starting at `ybase`.
    pub(crate) fn new(
        lines: Vec<Line>,
        cols: usize,
        rows: usize,
        scrollback: usize,
        has_scrollback: bool,
        ybase: usize,
    ) -> Self {
        let mut buffer = Self {
            lines,
            max_length: 0,
            cols,
            rows,
            scrollback,
            has_scrollback,
            ybase,
            ydisp: ybase,
            x: 0,
            y: 0,
            saved_x: 0,
            saved_y: 0,
            trimmed: 0,
        };
        buffer.max_length = buffer.correct_buffer_length(rows);
        buffer
    }

    /// `_getCorrectBufferLength`.
    fn correct_buffer_length(&self, rows: usize) -> usize {
        if self.has_scrollback {
            rows.saturating_add(self.scrollback)
        } else {
            rows
        }
    }

    /// Drop `count` lines off the top (`CircularList.trimStart`).
    fn trim_start(&mut self, count: usize) {
        let count = count.min(self.lines.len());
        self.lines.drain(..count);
        self.trimmed += count;
    }

    /// `Buffer.resize`.
    pub(crate) fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_max_length = self.correct_buffer_length(new_rows);
        if new_max_length > self.max_length {
            self.max_length = new_max_length;
        }

        // Read before the clamp below: the offset inside a wrapped line needs
        // the column the cursor really stood on (the width while a wrap is
        // pending).
        let cursor_x = self.x;

        if !self.lines.is_empty() {
            // Deal with columns increasing (reducing needs to happen after reflow).
            if self.cols < new_cols {
                for line in &mut self.lines {
                    line.resize(new_cols);
                }
            }

            // Resize rows in both directions as needed.
            let mut add_to_y = 0;
            if self.rows < new_rows {
                for _ in self.rows..new_rows {
                    if self.lines.len() < new_rows + self.ybase {
                        if self.ybase > 0 && self.lines.len() <= self.ybase + self.y + add_to_y + 1
                        {
                            // There is room above the buffer and there are no empty elements
                            // below the line: scroll up.
                            self.ybase -= 1;
                            add_to_y += 1;
                            if self.ydisp > 0 {
                                // The viewport is at the top of the buffer: it grows downwards.
                                self.ydisp -= 1;
                            }
                        } else {
                            // Add a blank line when there is no buffer left at the top to scroll
                            // to, or when there are blank lines after the cursor.
                            self.lines.push(Line::new(new_cols, false));
                        }
                    }
                }
            } else {
                for _ in new_rows..self.rows {
                    if self.lines.len() > new_rows + self.ybase {
                        if self.lines.len() > self.ybase + self.y + 1 {
                            // A line below the cursor: remove it.
                            self.lines.pop();
                        } else {
                            // The line is the cursor's: scroll down.
                            self.ybase += 1;
                            self.ydisp += 1;
                        }
                    }
                }
            }

            // Reduce the maximum length after the adjustments, which would otherwise cut lines
            // off the bottom of the buffer.
            if new_max_length < self.max_length {
                let amount = self.lines.len().saturating_sub(new_max_length);
                if amount > 0 {
                    self.trim_start(amount);
                    self.ybase = self.ybase.saturating_sub(amount);
                    self.ydisp = self.ydisp.saturating_sub(amount);
                    self.saved_y = self.saved_y.saturating_sub(amount);
                }
                self.max_length = new_max_length;
            }

            // Make sure that the cursor stays on screen.
            self.x = self.x.min(new_cols - 1);
            self.y = self.y.min(new_rows - 1);
            self.y += add_to_y;
            self.saved_x = self.saved_x.min(new_cols - 1);
        }

        // PM-017: the cursor's logical line reflows with every other line
        // (reflowCursorLine on), so note where the cursor stands in it.
        let kept = if self.has_scrollback && new_cols != self.cols {
            self.cursor_in_line(cursor_x, new_cols)
        } else {
            None
        };

        if self.has_scrollback {
            self.reflow(new_cols, new_rows);
        } else if self.cols < new_cols {
            for line in &mut self.lines {
                line.full = false;
            }
        }
        // Trim the end of the lines off when the columns shrank. (xterm.js leaves the alternate
        // buffer's lines long; the engine's screen rows are exactly as wide as the screen.)
        if self.cols > new_cols {
            for line in &mut self.lines {
                line.resize(new_cols);
            }
        }

        if let Some(kept) = kept {
            self.place_cursor_in_line(&kept, new_cols, new_rows);
        }

        self.cols = new_cols;
        self.rows = new_rows;

        // The cursor's line must be in the buffer.
        if !self.lines.is_empty() {
            let max_y = self.lines.len().saturating_sub(self.ybase + 1);
            self.y = self.y.min(max_y);
        }
    }

    /// The cursor's place in its wrapped line, for a change to `new_cols`
    /// with the cursor at column `x`. `None` when that line will not be
    /// rewrapped: one row that still fits keeps the plain clamp.
    fn cursor_in_line(&mut self, x: usize, new_cols: usize) -> Option<CursorInLine> {
        let cursor = self.ybase + self.y;
        if cursor >= self.lines.len() {
            return None;
        }
        let mut start = cursor;
        while start > 0 && self.lines[start].wrapped {
            start -= 1;
        }
        let mut end = cursor + 1;
        while self.lines.get(end).is_some_and(|line| line.wrapped) {
            end += 1;
        }
        let rewraps = end - start > 1
            || (new_cols < self.cols && self.lines[cursor].trimmed_len() > new_cols);
        if !rewraps {
            return None;
        }
        self.lines[start].holds_cursor_line = true;
        let run = &self.lines[start..end];
        let row = cursor - start;
        let mut offset: usize = (0..row)
            .map(|index| {
                let len = wrapped_line_trimmed_len(run, index, self.cols);
                (0..len).filter(|&cell| run[index].width(cell) > 0).count()
            })
            .sum();
        let row_len = wrapped_line_trimmed_len(run, row, self.cols);
        offset += (0..x.min(row_len))
            .filter(|&cell| run[row].width(cell) > 0)
            .count();
        let on_spacer = x < row_len && run[row].width(x) == 0;
        if on_spacer {
            offset = offset.saturating_sub(1);
        }
        // Only the last row has free cells the cursor can stand on; on an
        // earlier one, past its text is the start of the next row.
        let gap = if cursor + 1 == end {
            x.saturating_sub(row_len)
        } else {
            0
        };
        let widths = each_non_spacer_cell(run, self.cols)
            .iter()
            .map(|cell| if cell.flags.wide_char() { 2 } else { 1 })
            .collect();
        Some(CursorInLine {
            widths,
            offset,
            gap,
            on_spacer,
        })
    }

    /// Put the cursor back where `kept` had it, after the reflow. The line's
    /// characters are laid out as the reflow does (a wide one that does not
    /// fit starts the next row); the rows themselves cannot say which of
    /// their blanks are characters. A line whose head was trimmed off the
    /// buffer leaves the cursor clamped.
    fn place_cursor_in_line(&mut self, kept: &CursorInLine, new_cols: usize, new_rows: usize) {
        let Some(start) = self.lines.iter().position(|line| line.holds_cursor_line) else {
            return;
        };
        self.lines[start].holds_cursor_line = false;
        // The row the cursor lands on, the characters before it there, and the
        // cells it stands past them.
        let (mut row, mut col, mut before) = (0usize, 0usize, 0usize);
        let mut found = None;
        for (index, &width) in kept.widths.iter().enumerate() {
            if col > 0 && col + width > new_cols {
                (row, col, before) = (row + 1, 0, 0);
            }
            if index == kept.offset {
                found = Some((row, before, usize::from(kept.on_spacer)));
                break;
            }
            col += width;
            before += 1;
        }
        let (mut row, before, past) = found.unwrap_or((row, before, kept.gap));
        // A row that held only blanks is gone.
        let rows = 1 + self.lines[start + 1..]
            .iter()
            .take_while(|line| line.wrapped)
            .count();
        let past = if row < rows { past } else { new_cols };
        row = row.min(rows - 1);
        // Read the column off the row itself, counting characters.
        let line = &self.lines[start + row];
        let col = (0..line.len)
            .filter(|&cell| line.width(cell) > 0)
            .nth(before)
            .unwrap_or(new_cols)
            + past;
        // A row that went into the history gives the top row. A pending wrap
        // ends on the last column.
        self.y = (start + row)
            .saturating_sub(self.ybase)
            .min(new_rows.saturating_sub(1));
        self.x = col.min(new_cols.saturating_sub(1));
    }

    /// `_reflow`.
    fn reflow(&mut self, new_cols: usize, new_rows: usize) {
        if self.cols == new_cols {
            return;
        }
        if new_cols > self.cols {
            self.reflow_larger(new_cols, new_rows);
        } else {
            self.reflow_smaller(new_cols, new_rows);
        }
    }

    /// `_reflowLarger`.
    fn reflow_larger(&mut self, new_cols: usize, new_rows: usize) {
        let to_remove = self.reflow_larger_lines_to_remove(new_cols);
        if to_remove.is_empty() {
            return;
        }
        // `reflowLargerCreateNewLayout` and `reflowLargerApplyNewLayout` in one pass.
        let mut removed = 0;
        let mut ranges = to_remove.iter().peekable();
        let mut kept = Vec::with_capacity(self.lines.len());
        let mut skip_until = 0;
        for (index, line) in std::mem::take(&mut self.lines).into_iter().enumerate() {
            if index < skip_until {
                continue;
            }
            if let Some(&&(start, count)) = ranges.peek() {
                if start == index {
                    ranges.next();
                    removed += count;
                    skip_until = index + count;
                    continue;
                }
            }
            kept.push(line);
        }
        self.lines = kept;
        self.reflow_larger_adjust_viewport(new_cols, new_rows, removed);
    }

    /// `reflowLargerGetLinesToRemove` (with `reflowCursorLine` on): joins every wrapped line
    /// at the new width, and returns the `(index, count)` runs of rows that are
    /// left empty.
    fn reflow_larger_lines_to_remove(&mut self, new_cols: usize) -> Vec<(usize, usize)> {
        let old_cols = self.cols;
        let mut to_remove = Vec::new();
        let mut y = 0;
        // At one column the last line is visited too: alone, it may still need
        // its spacer back.
        while y + usize::from(old_cols > 1) < self.lines.len() {
            // Check whether this row is wrapped, and for how many rows.
            let mut next = y + 1;
            // A line of one column holds its wide characters without their
            // spacer cells, so one with any is laid out again, however many
            // rows it takes.
            let relay = old_cols == 1
                && (y..self.lines.len())
                    .take_while(|&row| row == y || self.lines[row].wrapped)
                    .any(|row| self.lines[row].width(0) == 2);
            if !self.lines.get(next).is_some_and(|line| line.wrapped) && !relay {
                y += 1;
                continue;
            }
            while next < self.lines.len() && self.lines[next].wrapped {
                next += 1;
            }
            let count = next - y;

            let mut group: Vec<Line> = self.lines[y..next].iter_mut().map(std::mem::take).collect();
            // Read before the rows' `full` flags are rewritten below.
            let old_lengths: Vec<usize> = (0..group.len())
                .map(|index| wrapped_line_trimmed_len(&group, index, old_cols))
                .collect();
            // The rows a wide character moved away from.
            let mut moved_from = Vec::new();

            // Copy the cells to their new places.
            let mut dest = 0;
            let mut dest_col = old_lengths[0];
            let mut src = 1;
            let mut src_col = 0;
            if relay {
                (dest, dest_col) = lay_out_one_column_line(&mut group, new_cols, &mut moved_from);
                src = group.len();
            }
            while src < group.len() && dest < group.len() {
                let src_trimmed = old_lengths[src];
                let src_remaining = src_trimmed.saturating_sub(src_col);
                let dest_remaining = new_cols - dest_col;
                let cells = src_remaining.min(dest_remaining);

                copy_cells(&mut group, src, src_col, dest, dest_col, cells);

                dest_col += cells;
                if dest_col == new_cols {
                    dest += 1;
                    dest_col = 0;
                }
                src_col += cells;
                if src_col >= src_trimmed {
                    src += 1;
                    src_col = 0;
                }

                // Make sure the last cell is not wide; if it is, it moves to the next row.
                if dest_col == 0
                    && dest != 0
                    && dest < group.len()
                    && group[dest - 1].width(new_cols - 1) == 2
                {
                    copy_cells(&mut group, dest - 1, new_cols - 1, dest, dest_col, 1);
                    dest_col += 1;
                    // Null out the end of the last row.
                    group[dest - 1].set_cell(new_cols - 1, Cell::default());
                    moved_from.push(dest - 1);
                }
            }
            for (index, line) in group.iter_mut().enumerate() {
                line.full = index < dest && !moved_from.contains(&index);
            }

            // Clear out the remaining cells or fragments could remain.
            if let Some(line) = group.get_mut(dest) {
                line.clear_cells(dest_col, new_cols);
            }

            // Work backwards and remove the rows at the end that hold only null cells.
            let mut count_to_remove = 0;
            for index in (1..group.len()).rev() {
                if index > dest || group[index].trimmed_len() == 0 {
                    count_to_remove += 1;
                } else {
                    break;
                }
            }

            for (offset, line) in group.into_iter().enumerate() {
                self.lines[y + offset] = line;
            }
            if count_to_remove > 0 {
                to_remove.push((y + count - count_to_remove, count_to_remove));
            }
            y += count;
        }
        to_remove
    }

    /// `_reflowLargerAdjustViewport`.
    fn reflow_larger_adjust_viewport(&mut self, new_cols: usize, new_rows: usize, removed: usize) {
        for _ in 0..removed {
            if self.ybase == 0 {
                if self.y > 0 {
                    self.y -= 1;
                }
                if self.lines.len() < new_rows {
                    // Add an extra row at the bottom of the viewport.
                    self.lines.push(Line::new(new_cols, false));
                }
            } else {
                if self.ydisp == self.ybase {
                    self.ydisp -= 1;
                }
                self.ybase -= 1;
            }
        }
        self.saved_y = self.saved_y.saturating_sub(removed);
    }

    /// `_reflowSmaller` (with `reflowCursorLine` on).
    fn reflow_smaller(&mut self, new_cols: usize, new_rows: usize) {
        let old_cols = self.cols;
        // The rows to insert, gathered so the list is rebuilt once: (the last row of the wrapped
        // line they follow, the rows), bottom first.
        let mut to_insert: Vec<(usize, Vec<Line>)> = Vec::new();
        let mut count_to_insert = 0;
        // Go backwards, as many lines may be trimmed and this avoids considering them.
        let mut y = self.lines.len() as isize - 1;
        while y >= 0 {
            let last = y as usize;
            y -= 1;
            let Some(line) = self.lines.get(last) else {
                continue;
            };
            if !line.wrapped && line.trimmed_len() <= new_cols {
                continue;
            }

            // Gather the wrapped rows; `start` is the first.
            let mut start = last;
            while self.lines[start].wrapped && start > 0 {
                start -= 1;
            }
            y = start as isize - 1;
            let count = last + 1 - start;

            let last_line_length = self.lines[last].trimmed_len();
            // PM-002: at one column the generic rewrap drops a wide
            // character (xterm.js breaks out of its length computation
            // there) or, patched naively, double-counts its spacer half
            // against the grow-back join. For a group that carries a wide
            // character, place the content directly: one row per cell
            // (spacer halves are padding and are dropped; nothing else is),
            // so nothing is lost and every character grows back.
            let one_col_content: Option<Vec<Cell>> = if new_cols == 1
                && self.lines[start..=last]
                    .iter()
                    .any(|line| (0..line.len).any(|index| line.width(index) == 2))
            {
                Some(each_non_spacer_cell(&self.lines[start..=last], old_cols))
            } else {
                None
            };
            let lengths = match &one_col_content {
                Some(content) => vec![1; content.len().max(1)],
                None => {
                    reflow_smaller_new_line_lengths(&self.lines[start..=last], old_cols, new_cols)
                }
            };
            if lengths.is_empty() {
                continue;
            }
            let lines_to_add = lengths.len().saturating_sub(count);
            let trimmed_lines = if self.ybase == 0 && self.y + 1 != self.lines.len() {
                // The top of the buffer is not filled yet.
                (self.y + lines_to_add).saturating_sub(self.max_length)
            } else {
                (self.lines.len() + lines_to_add).saturating_sub(self.max_length)
            };

            let mut group: Vec<Line> = self.lines[start..=last]
                .iter_mut()
                .map(std::mem::take)
                .collect();
            group.extend((0..lines_to_add).map(|_| Line::new(new_cols, true)));

            if let Some(content) = one_col_content {
                // PM-002: place each surviving cell on its own row; the
                // rows past the content are blanked so stale cells from a
                // wider layout cannot ride along. The reused rows drop
                // their wider cells here: resize_xterm's trailing
                // truncation would read a lone wide character at index 0
                // of a still-long row as cut in half and null it.
                let placed = content.len();
                for (row_index, cell) in content.into_iter().enumerate() {
                    let line = &mut group[row_index];
                    line.cells.truncate(1);
                    line.len = 1;
                    line.set_cell(0, cell);
                }
                for line in group.iter_mut().skip(placed) {
                    line.set_cell(0, Cell::default());
                    line.len = 1;
                    line.cells.clear();
                }
            } else {
                // Copy the cells to their new places, backwards so it can be done in place.
                let mut dest = lengths.len() as isize - 1;
                let mut dest_col = lengths[dest as usize];
                if dest_col == 0 {
                    dest -= 1;
                    dest_col = if dest >= 0 { lengths[dest as usize] } else { 0 };
                }
                let mut src = count as isize - 1;
                let mut src_col = last_line_length;
                while src >= 0 {
                    // xterm.js checks the row exists (it has been known not to).
                    if dest < 0 || dest as usize >= group.len() {
                        break;
                    }
                    let cells = src_col.min(dest_col);
                    copy_cells(
                        &mut group,
                        src as usize,
                        src_col - cells,
                        dest as usize,
                        dest_col - cells,
                        cells,
                    );
                    dest_col -= cells;
                    if dest_col == 0 {
                        dest -= 1;
                        dest_col = if dest >= 0 {
                            lengths.get(dest as usize).copied().unwrap_or(0)
                        } else {
                            0
                        };
                    }
                    src_col -= cells;
                    if src_col == 0 {
                        src -= 1;
                        let index = src.max(0) as usize;
                        src_col = wrapped_line_trimmed_len(&group, index, old_cols);
                    }
                }

                // Null out the ends of the rows a wide character wrapped away from.
                for (index, line) in group.iter_mut().enumerate() {
                    if let Some(&length) = lengths.get(index) {
                        if length < new_cols {
                            line.set_cell(length, Cell::default());
                        }
                    }
                }
            }

            for (index, line) in group.iter_mut().enumerate() {
                line.full = lengths.get(index) == Some(&new_cols);
            }

            let new_lines = group.split_off(count);
            for (offset, line) in group.into_iter().enumerate() {
                self.lines[start + offset] = line;
            }
            if !new_lines.is_empty() {
                count_to_insert += new_lines.len();
                to_insert.push((last, new_lines));
            }

            // Adjust the viewport as needed.
            let mut adjustments = lines_to_add as isize - trimmed_lines as isize;
            while adjustments > 0 {
                adjustments -= 1;
                if self.ybase == 0 {
                    // Groups are visited bottom-up. Once the trailing rows
                    // are gone, popping would discard a pending group's
                    // original rows rather than make room for its inserts.
                    if self.y + 1 < new_rows
                        && to_insert
                            .first()
                            .is_none_or(|(last, _)| self.lines.len() > last + 1)
                    {
                        self.y += 1;
                        self.lines.pop();
                    } else {
                        self.ybase += 1;
                        self.ydisp += 1;
                    }
                } else {
                    // Ensure ybase does not exceed its maximum value.
                    let limit = self.max_length.min(self.lines.len() + count_to_insert) as isize
                        - new_rows as isize;
                    if (self.ybase as isize) < limit {
                        if self.ybase == self.ydisp {
                            self.ydisp += 1;
                        }
                        self.ybase += 1;
                    }
                }
            }
            self.saved_y = (self.saved_y + lines_to_add).min(self.ybase + new_rows - 1);
        }

        // Rearrange the lines once, rather than splicing per wrapped line. A wrapped line whose
        // last row was dropped from the bottom above has its new rows go last, as in xterm.js.
        if !to_insert.is_empty() {
            let original = std::mem::take(&mut self.lines);
            let last = original.len().saturating_sub(1);
            let mut merged = Vec::with_capacity(original.len() + count_to_insert);
            let mut inserts = to_insert.into_iter().rev().peekable();
            for (index, line) in original.into_iter().enumerate() {
                merged.push(line);
                while inserts
                    .peek()
                    .is_some_and(|(after, _)| (*after).min(last) == index)
                {
                    merged.extend(inserts.next().map(|(_, lines)| lines).unwrap_or_default());
                }
            }
            for (_, lines) in inserts {
                merged.extend(lines);
            }
            // Overflow drops the oldest scrollback lines from the top. This is an
            // intentional divergence from xterm.js's reflow, which drops the newly
            // inserted bottom rows instead; preserving history wins here.
            let excess = merged.len().saturating_sub(self.max_length);
            merged.drain(..excess);
            self.trimmed += excess;
            self.lines = merged;
        }
    }
}

#[cfg(test)]
mod tests;
