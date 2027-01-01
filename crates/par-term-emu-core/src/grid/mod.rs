//! Terminal grid implementation
//!
//! Provides a 2D grid of cells with scrollback support, reflow capability,
//! and semantic zone tracking.

use std::collections::VecDeque;

use crate::cell::{Cell, PackedColor};
use crate::zone::Zone;

mod edit;
pub(crate) mod erase;
mod export;
pub(crate) use export::{pen_sequence, push_open_link};
mod rect;
mod reflow;
mod scroll;
mod snapshot;
mod zone;
pub(crate) use zone::RowShift;

pub use reflow::{BufferPositions, BufferReflow};
pub use scroll::ScreenPositions;
pub use snapshot::GridSnapshot;

/// One recorded vertical scroll (ENH-038): `[top, bottom]` rotated by
/// `delta` rows at generation `gen` (positive = content moved up). The
/// scroll log lets `scroll_damage_since` tell a renderer "blit the region
/// by the net delta, redraw only the content-dirty rows".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollOp {
    pub(crate) gen: u64,
    pub(crate) top: u32,
    pub(crate) bottom: u32,
    pub(crate) delta: i32,
}

/// Cap on the scroll log. Beyond it the oldest entries would be lost
/// silently, so the log resets to the full-redraw epoch instead.
pub(crate) const MAX_SCROLL_OPS: usize = 64;

/// Scroll-aware damage report (ENH-038): how the visible content moved
/// since a generation. When [`ScrollDamage::full_redraw`] is false, a
/// renderer can blit its previous frame's `[top, bottom]` region by
/// `delta` rows and redraw only the rows `for_each_content_damage_range_since`
/// reports; otherwise it must fall back to a full redraw (today's behavior).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollDamage {
    /// The scroll history cannot describe the change (screen switch,
    /// resize, RIS, snapshot restore, scrollback clear, log overflow,
    /// mixed regions): treat every row as dirty.
    pub full_redraw: bool,
    /// First row of the scrolled region (inclusive, 0-indexed).
    pub top: u32,
    /// Last row of the scrolled region (inclusive, 0-indexed).
    pub bottom: u32,
    /// Net rows the region content moved; positive means content moved up.
    pub delta: i32,
}

/// A 2D grid of terminal cells
#[derive(Debug, Clone)]
pub struct Grid {
    /// Number of columns
    pub(in crate::grid) cols: usize,
    /// Number of rows
    pub(in crate::grid) rows: usize,
    /// The visible screen, top row first: one boxed row of exactly `cols`
    /// cells per screen line. Rows are separate allocations, so scrolling
    /// (and IL/DL) moves row pointers instead of cells, and a line scrolling
    /// off the top moves into the scrollback without a copy.
    pub(in crate::grid) screen: Vec<Box<[Cell]>>,
    /// Per screen row, how many leading cells may differ from
    /// `Cell::default()`: every cell at or past it is known to be blank.
    /// Every mutable access raises it, so blanking a row and copying it
    /// into the scrollback only touch the cells that were written.
    pub(in crate::grid) row_used: Vec<usize>,
    /// Scrollback buffer: one boxed row per retained line, oldest first.
    /// Each row keeps the column width it scrolled off at, so a grid resize
    /// only touches the viewport — stored lines are never reallocated or
    /// copied (they are re-sliced only by an explicit width reflow, which
    /// this grid no longer performs automatically). A ring buffer: evicting
    /// the oldest line at capacity is O(1), and the evicted row's
    /// allocation is reused for the blank line entering the screen.
    pub(in crate::grid) scrollback_rows: VecDeque<Box<[Cell]>>,
    /// Number of lines currently in scrollback
    pub(in crate::grid) scrollback_lines: usize,
    /// Maximum scrollback lines
    pub(in crate::grid) max_scrollback: usize,
    /// Store scrollback lines without their trailing default cells (see
    /// [`Grid::set_compact_scrollback`]).
    pub(in crate::grid) compact_scrollback: bool,
    /// Track which lines are wrapped
    pub(in crate::grid) wrapped: Vec<bool>,
    /// Wrapped state for scrollback lines (index 0 = oldest retained line)
    pub(in crate::grid) scrollback_wrapped: VecDeque<bool>,
    /// Semantic zones tracking logical blocks (Prompt, Command, Output)
    pub(in crate::grid) zones: Vec<Zone>,
    /// Zones that were evicted from scrollback
    pub(in crate::grid) evicted_zones: Vec<Zone>,
    /// Total number of lines that have ever been scrolled into scrollback.
    pub(in crate::grid) total_lines_scrolled: usize,
    /// Lines that left the top of a screen that keeps no history. They are
    /// not scrollback entries, so `total_lines_scrolled` leaves them out, but
    /// absolute rows count them.
    pub(in crate::grid) unkept_lines: usize,
    /// The newest zone ED 2 left in the history: no mark moves its end.
    pub(in crate::grid) sealed_zone: Option<usize>,
    /// Per-row damage generations over `rows` (ENH-025). Mutators stamp the
    /// rows they change with the grid's monotonic counter so the damage
    /// contract cannot be forgotten at a call site; `get_mut`/`row_mut`
    /// mark conservatively because they hand out `&mut`.
    pub(in crate::grid) row_gen: Vec<u64>,
    /// Positional damage of every row at once: a row counts as damaged at
    /// `max(row_gen[row], all_rows_gen)`. A full-screen mark (every
    /// scrolled line makes one) stamps this instead of every row.
    pub(in crate::grid) all_rows_gen: u64,
    /// Per-row content generations (ENH-038): the same clock as `row_gen`,
    /// but stamped only when a row's *content* may have changed and rotated
    /// with the cells by the scroll primitives. So while `row_gen` answers
    /// "this position needs a repaint", `row_content_gen` answers "this
    /// position's pixels differ from any earlier frame" — rows that merely
    /// moved keep the generation they already had.
    pub(in crate::grid) row_content_gen: Vec<u64>,
    /// Recorded scroll ops since the last invalidation (ENH-038), oldest
    /// first. Bounded by [`MAX_SCROLL_OPS`]; overflow resets the log to the
    /// full-redraw epoch.
    pub(in crate::grid) scroll_ops: VecDeque<ScrollOp>,
    /// Full-redraw floor (ENH-038): a consumer generation below this
    /// predates an event (resize, snapshot restore, scrollback clear,
    /// screen switch) after which the scroll log no longer describes how
    /// the visible content moved.
    pub(in crate::grid) scroll_epoch: u64,
    /// Monotonic damage generation counter — every mark stamps a fresh
    /// value from it, so consumers diff against a remembered generation
    /// instead of clearing shared state.
    pub(in crate::grid) gen: u64,
    /// Where the last xterm.js resize moved each line
    /// ([`Grid::resize_xterm`]).
    pub(in crate::grid) last_buffer_reflow: Option<BufferReflow>,
    /// Scrollback lines dropped by at-capacity eviction since the count was
    /// last drained ([`Grid::take_scrollback_evictions`]). The graphics
    /// store drains it after each scroll so its scrollback anchors follow
    /// the eviction, one line at a time.
    pub(in crate::grid) scrollback_evictions: usize,
    /// Cumulative count of scrollback lines whose storage could not be
    /// allocated at runtime ([`Grid::scrollback_alloc_failures`]).
    pub(in crate::grid) scrollback_alloc_failures: usize,
    /// No zone begins before this absolute row, so a floor at or below it
    /// evicts nothing without looking at them
    pub(in crate::grid) zones_min_row: usize,
    /// Whether `zones` is known to ascend by row without overlap, so the
    /// oldest ones alone decide an eviction
    pub(in crate::grid) zones_ordered: bool,
}

impl Grid {
    /// Create a new grid with the specified dimensions
    pub fn new(cols: usize, rows: usize, max_scrollback: usize) -> Self {
        Self {
            cols,
            rows,
            screen: blank_rows(cols, rows),
            row_used: vec![0; rows],
            scrollback_rows: VecDeque::new(),
            scrollback_lines: 0,
            max_scrollback,
            compact_scrollback: false,
            wrapped: vec![false; rows],
            scrollback_wrapped: VecDeque::new(),
            zones: Vec::new(),
            evicted_zones: Vec::new(),
            total_lines_scrolled: 0,
            unkept_lines: 0,
            sealed_zone: None,
            row_gen: vec![0u64; rows],
            all_rows_gen: 0,
            row_content_gen: vec![0u64; rows],
            scroll_ops: VecDeque::new(),
            scroll_epoch: 0,
            gen: 0,
            last_buffer_reflow: None,
            scrollback_evictions: 0,
            scrollback_alloc_failures: 0,
            zones_min_row: usize::MAX,
            zones_ordered: true,
        }
    }

    /// What [`Grid::new`] with this grid's dimensions returns, reusing the
    /// screen rows. Only cells that were written are touched.
    pub(crate) fn into_blank(mut self) -> Self {
        let (cols, rows) = (self.cols, self.rows);
        if self.screen.len() != rows || self.row_used.len() != rows {
            return Self::new(cols, rows, self.max_scrollback);
        }
        for (row, used) in self.screen.iter_mut().zip(&mut self.row_used) {
            let end = (*used).min(row.len());
            row[..end].fill(Cell::default());
            *used = 0;
        }
        Self {
            rows,
            screen: self.screen,
            row_used: self.row_used,
            wrapped: vec![false; rows],
            row_gen: vec![0u64; rows],
            row_content_gen: vec![0u64; rows],
            ..Self::new(cols, 0, self.max_scrollback)
        }
    }

    /// Mark a row as damaged (needs redraw). Stamps the row with a fresh
    /// generation so every consumer decides dirtiness against its own
    /// remembered generation (ENH-025).
    pub fn mark_row_damage(&mut self, row: usize) {
        self.gen += 1;
        if row < self.row_gen.len() {
            self.row_gen[row] = self.gen;
        }
    }

    /// Mark an inclusive row range as damaged. The whole range takes one
    /// fresh generation: consumers only compare stamps against a remembered
    /// generation, so one stamp per range answers them exactly as one per
    /// row did, without a counter bump per row on every scrolled line.
    pub fn mark_rows_damage(&mut self, top: usize, bottom: usize) {
        let bottom = bottom.min(self.row_gen.len().min(self.rows).saturating_sub(1));
        if top > bottom || self.row_gen.is_empty() {
            return;
        }
        self.gen += 1;
        if top == 0 && bottom + 1 == self.row_gen.len() {
            self.all_rows_gen = self.gen;
        } else {
            self.row_gen[top..=bottom].fill(self.gen);
        }
    }

    /// Mark a row's *content* as changed (ENH-038): stamps both the
    /// positional damage generation (today's behavior) and the content
    /// generation, so content mutators cannot forget either contract.
    pub fn mark_row_content(&mut self, row: usize) {
        self.mark_row_damage(row);
        if row < self.row_content_gen.len() {
            self.row_content_gen[row] = self.gen;
        }
    }

    /// Mark an inclusive row range's content as changed (one fresh
    /// generation for the range, as [`Grid::mark_rows_damage`]).
    pub fn mark_rows_content(&mut self, top: usize, bottom: usize) {
        let bottom = bottom.min(self.row_content_gen.len().min(self.rows).saturating_sub(1));
        if top > bottom || self.row_content_gen.is_empty() {
            return;
        }
        self.mark_rows_damage(top, bottom);
        self.row_content_gen[top..=bottom].fill(self.gen);
    }

    /// Record a completed scroll of `[top, bottom]` by `delta` rows
    /// (positive = content moved up). Must be called after the op's damage
    /// marks, so `op.gen` postdates every generation a pre-scroll consumer
    /// could hold. Overflow drops the history into the full-redraw epoch
    /// rather than silently losing entries.
    pub(crate) fn record_scroll_op(&mut self, top: usize, bottom: usize, delta: i32) {
        if self.scroll_ops.len() >= MAX_SCROLL_OPS {
            self.invalidate_scroll_log();
        }
        self.scroll_ops.push_back(ScrollOp {
            gen: self.gen,
            top: top as u32,
            bottom: bottom as u32,
            delta,
        });
    }

    /// Drop the scroll log and raise its full-redraw floor: every consumer
    /// generation handed out before this call now predates the epoch and
    /// queries with it fall back to a full redraw (ENH-038).
    pub(crate) fn invalidate_scroll_log(&mut self) {
        self.gen += 1;
        self.scroll_epoch = self.gen;
        self.scroll_ops.clear();
    }

    /// Current damage generation of this grid
    pub fn generation(&self) -> u64 {
        self.gen
    }

    /// Raise this grid's generation floor to `gen`. Screen switches and
    /// wholesale invalidations use this to keep both grids' stamps
    /// comparable against generations consumers captured earlier.
    pub fn raise_generation(&mut self, gen: u64) {
        self.gen = self.gen.max(gen);
    }

    /// Iterate row numbers damaged since generation `since`, ascending
    pub fn damage_indices(&self, since: u64) -> impl Iterator<Item = usize> + '_ {
        let all = self.all_rows_gen;
        self.row_gen
            .iter()
            .enumerate()
            .filter_map(move |(row, &gen)| (gen.max(all) > since).then_some(row))
    }

    /// Invoke `f(start, end)` once per maximal run of consecutive rows
    /// damaged since generation `since`, ascending, without allocating.
    /// Coalesces exactly the rows [`Grid::damage_indices`] would yield
    /// one by one (ENH-026).
    pub fn for_each_damage_range_since(&self, since: u64, mut f: impl FnMut(u32, u32)) {
        if self.all_rows_gen > since {
            if !self.row_gen.is_empty() {
                f(0, self.row_gen.len() as u32 - 1);
            }
            return;
        }
        for_each_run_above(&self.row_gen, since, f);
    }

    /// Invoke `f(start, end)` once per maximal run of consecutive rows whose
    /// *content* changed since generation `since`, ascending, without
    /// allocating (ENH-038). Coalesces exactly the rows whose
    /// `row_content_gen` exceeds `since` — the rows a scroll-aware renderer
    /// must redraw after blitting its previous frame.
    pub fn for_each_content_damage_range_since(&self, since: u64, f: impl FnMut(u32, u32)) {
        for_each_run_above(&self.row_content_gen, since, f);
    }

    /// Scroll-aware damage report for a consumer holding generation `since`
    /// (ENH-038): the net scroll of the visible content and the single
    /// region it moved in, or the full-redraw sentinel when the history
    /// cannot express the change. Pairs with
    /// [`Grid::for_each_content_damage_range_since`].
    pub fn scroll_damage_since(&self, since: u64) -> ScrollDamage {
        let last_row = self.rows.saturating_sub(1) as u32;
        let full = ScrollDamage {
            full_redraw: true,
            top: 0,
            bottom: last_row,
            delta: 0,
        };
        if since < self.scroll_epoch {
            return full;
        }
        let mut region: Option<(u32, u32)> = None;
        let mut net: i64 = 0;
        for op in &self.scroll_ops {
            if op.gen > since {
                match region {
                    None => region = Some((op.top, op.bottom)),
                    Some((top, bottom)) if top == op.top && bottom == op.bottom => {}
                    // Mixed scroll regions: one delta cannot describe them.
                    Some(_) => return full,
                }
                net += i64::from(op.delta);
            }
        }
        let delta = match i32::try_from(net) {
            Ok(delta) => delta,
            // Unrepresentable net delta (unreachable for real geometries):
            // fail closed to a full redraw rather than report a wrong blit.
            Err(_) => return full,
        };
        let (top, bottom) = region.unwrap_or((0, last_row));
        ScrollDamage {
            full_redraw: false,
            top,
            bottom,
            delta,
        }
    }

    /// Get the number of columns
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Get the number of rows
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Get a reference to a cell at (col, row)
    pub fn get(&self, col: usize, row: usize) -> Option<&Cell> {
        if col < self.cols && row < self.rows {
            Some(&self.screen[row][col])
        } else {
            None
        }
    }

    /// Get a mutable reference to a cell at (col, row). Marks the row's
    /// content changed conservatively — the caller may write through the
    /// reference.
    pub fn get_mut(&mut self, col: usize, row: usize) -> Option<&mut Cell> {
        if col < self.cols && row < self.rows {
            self.mark_row_content(row);
            self.row_used[row] = self.row_used[row].max(col + 1);
            Some(&mut self.screen[row][col])
        } else {
            None
        }
    }

    /// Blank the cell a character left to wrap to the next row, keeping only
    /// its background: nothing was printed there. A default blank that ends
    /// the row's written part leaves it, so it reads as wrap padding.
    pub(crate) fn vacate(&mut self, col: usize, row: usize) {
        let Some(bg) = self.get(col, row).map(|cell| cell.bg) else {
            return;
        };
        let blank = Cell {
            bg,
            ..Cell::default()
        };
        let unwritten = blank == Cell::default() && self.row_used[row] == col + 1;
        self.set(col, row, blank);
        if unwritten {
            self.row_used[row] = col;
        }
    }

    /// Set a cell at (col, row)
    pub fn set(&mut self, col: usize, row: usize, cell: Cell) {
        if col < self.cols && row < self.rows {
            self.mark_row_content(row);
            self.row_used[row] = self.row_used[row].max(col + 1);
            self.screen[row][col] = cell;
        }
    }

    /// Whether every screen cell past its row's written part is blank: the
    /// bound blanking and compact scrollback rely on.
    #[cfg(test)]
    pub(crate) fn blank_past_written_part(&self) -> bool {
        let blank = Cell::default();
        self.screen
            .iter()
            .zip(&self.row_used)
            .all(|(row, &used)| row.iter().skip(used).all(|cell| *cell == blank))
    }

    /// Write printable ASCII `text` into row `row` from column `col` on,
    /// each byte as a cell like `pen` (whose `c` is ignored). The row is
    /// marked changed once. Bytes past the last column are ignored.
    pub(crate) fn write_ascii(&mut self, col: usize, row: usize, text: &[u8], pen: &Cell) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let end = (col + text.len()).min(self.cols);
        self.mark_row_content(row);
        self.row_used[row] = self.row_used[row].max(end);
        for (cell, &byte) in self.screen[row][col..end].iter_mut().zip(text) {
            *cell = Cell {
                c: byte as char,
                combining: None,
                fg: pen.fg,
                bg: pen.bg,
                underline_color: pen.underline_color,
                flags: pen.flags,
                width: 1,
                border_id: pen.border_id,
            };
        }
    }

    /// Fill every screen cell with `cell` and clear the screen rows' wrap
    /// flags (DECALN). Every mutable write must raise `row_used` — DECALN
    /// fills with a non-default cell, and a stale short `row_used` makes
    /// `erase_span`/`rotate_region` treat the row tail as already-default
    /// blank, so later erases and region scrolls would leave `E` ghosts.
    pub(crate) fn fill_screen(&mut self, cell: &Cell) {
        for row in self.screen.iter_mut() {
            row.fill(cell.clone());
        }
        self.row_used.fill(self.cols);
        self.wrapped.fill(false);
        self.end_wrap_into(0);
        self.mark_rows_content(0, self.rows.saturating_sub(1));
    }

    /// Get a row as a slice
    pub fn row(&self, row: usize) -> Option<&[Cell]> {
        if row < self.rows {
            Some(&self.screen[row])
        } else {
            None
        }
    }

    /// Get a mutable row. Marks the row's content changed conservatively —
    /// the caller may write through the slice.
    pub fn row_mut(&mut self, row: usize) -> Option<&mut [Cell]> {
        if row < self.rows {
            self.mark_row_content(row);
            self.row_used[row] = self.cols;
            Some(&mut self.screen[row])
        } else {
            None
        }
    }

    /// Before cells `[start, end)` of screen row `row` are overwritten or
    /// erased, blank the half of a wide character that lies outside the
    /// span while its other half is inside it, as xterm does: no wide
    /// character is left without its spacer and no spacer without its
    /// character, which would hide the cell next to it from rendering and
    /// copying. The blanked half takes the background `bg` and the border
    /// pen `border_id`, like every cell the terminal blanks.
    pub(crate) fn split_wide_chars_with_pen(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        bg: PackedColor,
        border_id: u32,
    ) {
        self.split_wide_chars_if(row, start, end, bg, border_id, |_| true);
    }

    /// [`Grid::split_wide_chars_with_pen`] for a selective erase: a half
    /// outside the span is blanked only when `erase` resets its partner
    /// inside the span and holds for that half too (a protected half stays).
    pub(crate) fn split_wide_chars_if(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        bg: PackedColor,
        border_id: u32,
        erase: impl Fn(&Cell) -> bool,
    ) {
        let end = end.min(self.cols);
        if row >= self.rows || start >= end {
            return;
        }
        let cells = &mut self.screen[row];
        // A wide character just left of the span loses its spacer, and a
        // spacer just right of it loses its wide character.
        let head = start > 0
            && cells[start - 1].flags.wide_char()
            && erase(&cells[start - 1])
            && erase(&cells[start]);
        let spacer = end < self.cols
            && cells[end].flags.wide_char_spacer()
            && erase(&cells[end])
            && erase(&cells[end - 1]);
        if !(head || spacer) {
            return;
        }
        let blank = Cell {
            bg,
            border_id,
            ..Cell::default()
        };
        if head {
            cells[start - 1] = blank.clone();
        }
        if spacer {
            cells[end] = blank;
        }
        self.mark_row_content(row);
    }

    /// How many cells of screen row `row` are in use: those further right
    /// were never written, or were erased to the default blank.
    pub(crate) fn row_used(&self, row: usize) -> usize {
        self.row_used
            .get(row)
            .map_or(0, |used| (*used).min(self.cols))
    }

    /// Get the text content of a row
    pub fn row_text(&self, row: usize) -> String {
        // Write directly into one String instead of allocating a Vec<String>
        // per row (QA-006).
        match self.row(row) {
            Some(cells) => {
                let mut result = String::with_capacity(cells.len());
                for cell in cells.iter() {
                    if !cell.flags.wide_char_spacer() {
                        cell.push_grapheme(&mut result);
                    }
                }
                result
            }
            None => String::new(),
        }
    }

    /// Get total number of lines currently in scrollback
    pub fn scrollback_len(&self) -> usize {
        self.scrollback_lines
    }

    /// `zones` as a snapshot stores them: it numbers rows by
    /// `total_lines_scrolled` alone.
    fn snapshot_zones(&self, mut zones: Vec<Zone>) -> Vec<Zone> {
        for zone in &mut zones {
            zone.abs_row_start = zone.abs_row_start.saturating_sub(self.unkept_lines);
            zone.abs_row_end = zone.abs_row_end.saturating_sub(self.unkept_lines);
        }
        zones
    }

    /// Get total number of lines that have ever been scrolled
    pub fn total_lines_scrolled(&self) -> usize {
        self.total_lines_scrolled
    }

    /// The absolute row of the screen's first row. Absolute rows count the
    /// lines since the start, so a row keeps its number while the history
    /// drops older lines.
    pub(crate) fn screen_top_row(&self) -> usize {
        self.total_lines_scrolled + self.unkept_lines
    }

    /// The absolute row of the oldest line still stored: the origin of the
    /// retained lines. A zone row `abs` that is at least this is line
    /// `abs - oldest_row()` of the history followed by the screen, so it is
    /// [`Grid::scrollback_line`] of that index below
    /// [`Grid::scrollback_len`], and [`Grid::row`] of the remainder from there
    /// on. It counts the lines that scrolled off without being kept, which
    /// [`Grid::total_lines_scrolled`] leaves out.
    pub fn oldest_row(&self) -> usize {
        self.screen_top_row().saturating_sub(self.scrollback_lines)
    }

    /// Get maximum scrollback capacity
    pub fn max_scrollback(&self) -> usize {
        self.max_scrollback
    }

    /// Change the scrollback capacity of a running grid (a preference
    /// change, like xterm.js's `options.scrollback`). A smaller capacity
    /// drops the oldest lines, as a scroll at capacity evicts them: the
    /// lines count as trimmed (`total_lines_scrolled` is kept) and zones
    /// below the new floor are evicted. A larger one keeps every line and
    /// lets more in. Returns how many oldest lines were dropped, so graphics
    /// anchors can follow the same shrink.
    pub fn set_max_scrollback(&mut self, max_scrollback: usize) -> usize {
        self.max_scrollback = max_scrollback;
        if self.scrollback_rows.len() <= max_scrollback {
            return 0;
        }
        let excess = self.scrollback_rows.len() - max_scrollback;
        self.scrollback_rows.drain(..excess);
        self.scrollback_wrapped.drain(..excess);
        self.scrollback_lines = self.scrollback_rows.len();
        self.evict_zones(self.oldest_row());
        // The buffer's lines moved under every remembered position.
        self.invalidate_scroll_log();
        self.mark_rows_content(0, self.rows.saturating_sub(1));
        excess
    }

    /// Store the lines entering the scrollback without their trailing
    /// default cells (cells never written, or erased with the default
    /// background). Off by default: a stored line keeps the full width it
    /// scrolled off at. On, a scrolled line costs time and memory in
    /// proportion to its text instead of the screen width. A short line
    /// reads exactly like one padded with default cells — the form stored
    /// lines already take after the screen gets wider — so readers that pad
    /// short lines see no difference. Wrapped lines keep their full width
    /// (they continue on the next line). Lines already stored are kept as
    /// they are.
    pub fn set_compact_scrollback(&mut self, compact: bool) {
        self.compact_scrollback = compact;
    }

    /// Whether lines enter the scrollback without their trailing default
    /// cells ([`Grid::set_compact_scrollback`]).
    pub fn compact_scrollback(&self) -> bool {
        self.compact_scrollback
    }

    /// How many scrollback lines at-capacity eviction dropped since the
    /// last drain, resetting the count. The graphics store's scrollback
    /// anchors follow the same evictions (one line shifts every anchor, and
    /// the evicted lines' graphics leave the store).
    pub fn take_scrollback_evictions(&mut self) -> usize {
        std::mem::take(&mut self.scrollback_evictions)
    }

    /// Cumulative number of lines that reached the scrollback while its
    /// storage could not be allocated. Each one cost history: the oldest
    /// line was dropped to make room (also counted by
    /// [`Grid::take_scrollback_evictions`]), the new line was not kept when
    /// the scrollback was empty, or its text was replaced by an empty line
    /// when the copy failed. Zero in normal operation.
    pub fn scrollback_alloc_failures(&self) -> usize {
        self.scrollback_alloc_failures
    }

    /// Check if a line is wrapped
    pub fn is_line_wrapped(&self, row: usize) -> bool {
        self.wrapped.get(row).copied().unwrap_or(false)
    }

    /// Set wrapped state for a line. The wrap flag changes how the row
    /// renders (joined lines), so the row's content is marked changed too.
    pub fn set_line_wrapped(&mut self, row: usize, wrapped: bool) {
        if let Some(w) = self.wrapped.get_mut(row) {
            *w = wrapped;
            self.mark_row_content(row);
        }
    }

    /// Screen row `row` without the column a wide character left free when it
    /// wrapped. A space the program printed there is part of the written part
    /// of the row and stays.
    pub fn row_without_pad(&self, row: usize) -> Option<&[Cell]> {
        let cells = self.row(row)?;
        // A coloured row is written to its end, whatever the program printed,
        // so a coloured space printed there reads as free too.
        let pad = self.is_line_wrapped(row)
            && (self.row_used[row] < self.cols
                || cells.last().is_some_and(|c| c.bg != Cell::default().bg))
            && self
                .row(row + 1)
                .is_some_and(|next| is_wrap_pad(cells, next));
        Some(&cells[..cells.len() - usize::from(pad)])
    }

    /// [`Grid::row_without_pad`] for a scrollback line, which keeps no written
    /// part: a space printed ahead of a wrapping wide character reads as free.
    pub fn scrollback_line_without_pad(&self, index: usize) -> Option<&[Cell]> {
        let cells = self.scrollback_line(index)?;
        let pad = self.is_scrollback_wrapped(index)
            && self
                .scrollback_line(index + 1)
                .or_else(|| self.row(0))
                .is_some_and(|next| is_wrap_pad(cells, next));
        Some(&cells[..cells.len() - usize::from(pad)])
    }

    /// Get a line from scrollback by index
    pub fn scrollback_line(&self, index: usize) -> Option<&[Cell]> {
        self.scrollback_rows.get(index).map(|row| &**row)
    }

    /// Check if a scrollback line is wrapped
    pub fn is_scrollback_wrapped(&self, index: usize) -> bool {
        self.scrollback_wrapped.get(index).copied().unwrap_or(false)
    }

    /// Capture a snapshot of this grid's entire state.
    #[must_use]
    pub fn capture_snapshot(&self) -> GridSnapshot {
        GridSnapshot {
            cells: self
                .screen
                .iter()
                .flat_map(|row| row.iter().cloned())
                .collect(),
            scrollback_cells: Self::flatten_scrollback(&self.scrollback_rows, self.cols),
            scrollback_lines: self.scrollback_lines,
            max_scrollback: self.max_scrollback,
            cols: self.cols,
            rows: self.rows,
            wrapped: self.wrapped.clone(),
            scrollback_wrapped: self.scrollback_wrapped.iter().copied().collect(),
            zones: self.snapshot_zones(self.zones.clone()),
            total_lines_scrolled: self.total_lines_scrolled,
        }
    }

    /// Restore this grid's state from a previously captured snapshot.
    pub fn restore_from_snapshot(&mut self, snap: &GridSnapshot) {
        self.screen = rows_from_cells(&snap.cells, snap.cols, snap.rows);
        // A snapshot keeps no written part: trailing default cells are unused.
        self.row_used = self.screen.iter().map(|row| used_len(row)).collect();
        self.scrollback_rows = Self::unflatten_scrollback(&snap.scrollback_cells, snap.cols);
        // The snapshot's line counts come from disk: the stored lines are the
        // count, whatever `snap.scrollback_lines` says.
        self.scrollback_lines = self.scrollback_rows.len();
        self.max_scrollback = snap.max_scrollback;
        self.cols = snap.cols;
        self.rows = snap.rows;
        self.wrapped = snap.wrapped.clone();
        self.wrapped.resize(snap.rows, false);
        self.scrollback_wrapped = snap.scrollback_wrapped.iter().copied().collect();
        self.scrollback_wrapped.resize(self.scrollback_lines, false);
        // Absolute rows are added to, so they are kept far from overflow.
        const MAX_ROW: usize = usize::MAX / 2;
        let mut zones = snap.zones.clone();
        for zone in &mut zones {
            zone.abs_row_start = zone.abs_row_start.min(MAX_ROW);
            zone.abs_row_end = zone.abs_row_end.min(MAX_ROW);
        }
        self.restore_zones(&zones);
        self.evicted_zones.clear();
        self.sealed_zone = None;
        self.total_lines_scrolled = snap
            .total_lines_scrolled
            .max(self.scrollback_lines)
            .min(MAX_ROW);
        self.unkept_lines = 0;
        // `gen` is kept, never lowered: the fresh stamps land above every
        // generation this grid handed out before the restore. The other
        // grid's generations are the owning Terminal's to sync (ARC-092).
        self.row_gen = vec![0u64; self.rows];
        self.row_content_gen = vec![0u64; self.rows];
        self.mark_rows_content(0, self.rows.saturating_sub(1));
        // A restore replaces the screen wholesale; the scroll log's motion
        // history describes content that no longer exists (ENH-038).
        self.invalidate_scroll_log();
    }

    /// Append one line to the scrollback buffer, evicting the oldest line
    /// when the buffer is at capacity. Rows keep their own width; nothing
    /// is copied. Returns the row that left the buffer — the evicted oldest
    /// line, or `row` itself when there is no scrollback — so the caller
    /// can reuse its allocation (see [`Grid::recycle_row`]).
    ///
    /// Growing the two paired deques is fallible: both reserve their slot
    /// before either is mutated. When a reserve fails, the oldest line is
    /// dropped to make room (the same eviction a full buffer performs, so
    /// zones and graphics anchors follow), or, with nothing to drop, `row`
    /// itself is handed back and counted as an eviction. Either way the
    /// deques stay paired and the loss is counted in
    /// [`Grid::scrollback_alloc_failures`].
    pub(in crate::grid) fn push_scrollback_row(
        &mut self,
        row: Box<[Cell]>,
        wrapped: bool,
    ) -> Option<Box<[Cell]>> {
        if self.max_scrollback == 0 {
            return Some(row);
        }
        let mut evicted = None;
        while self.scrollback_rows.len() >= self.max_scrollback {
            evicted = self.scrollback_rows.pop_front();
            self.scrollback_wrapped.pop_front();
            self.scrollback_evictions += 1;
        }
        if !self.reserve_scrollback_slot() {
            self.scrollback_alloc_failures += 1;
            self.scrollback_evictions += 1;
            match self.scrollback_rows.pop_front() {
                Some(oldest) => {
                    // Both deques were full when a reserve failed, so the
                    // pop frees the slot the pushes below need.
                    self.scrollback_wrapped.pop_front();
                    evicted = Some(oldest);
                }
                None => {
                    self.scrollback_lines = 0;
                    return Some(row);
                }
            }
        }
        self.scrollback_rows.push_back(row);
        self.scrollback_wrapped.push_back(wrapped);
        self.scrollback_lines = self.scrollback_rows.len();
        evicted
    }

    /// Make room for one more line in both paired scrollback deques without
    /// mutating either. `false` when either allocation fails.
    fn reserve_scrollback_slot(&mut self) -> bool {
        !injected_alloc_failure()
            && self.scrollback_rows.try_reserve(1).is_ok()
            && self.scrollback_wrapped.try_reserve(1).is_ok()
    }

    /// Copy `cells` into a new boxed line. On allocation failure the line
    /// is an empty one instead (it keeps its scrollback slot, so absolute
    /// row numbering still lines up) and the failure is counted.
    pub(in crate::grid) fn copy_line_or_empty(&mut self, cells: &[Cell]) -> Box<[Cell]> {
        let mut line = Vec::new();
        if injected_alloc_failure() || line.try_reserve_exact(cells.len()).is_err() {
            self.scrollback_alloc_failures += 1;
            return Box::default();
        }
        line.extend_from_slice(cells);
        line.into_boxed_slice()
    }

    /// A blank screen row (default cells, `cols` wide), built in the
    /// allocation of `spare` when it has the screen's width — the row a
    /// scroll evicted — instead of a fresh allocation.
    pub(in crate::grid) fn recycle_row(&self, spare: Option<Box<[Cell]>>) -> Box<[Cell]> {
        match spare {
            Some(mut row) if row.len() == self.cols => {
                row.fill(Cell::default());
                row
            }
            _ => blank_row(self.cols),
        }
    }

    /// Serialize the per-line scrollback into the flat snapshot format
    /// (oldest first, every line padded to `cols`). Byte-compatible with
    /// the pre-refactor `GridSnapshot.scrollback_cells` payload, minus the
    /// ring rotation (lines are now always stored oldest-first, so the
    /// snapshot emits `scrollback_start = 0`).
    pub(in crate::grid) fn flatten_scrollback(
        rows: &VecDeque<Box<[Cell]>>,
        cols: usize,
    ) -> Vec<Cell> {
        let mut flat = Vec::with_capacity(rows.len() * cols);
        for row in rows {
            Self::push_fixed_row(&mut flat, row, cols);
        }
        flat
    }

    /// Append `row` to a flat snapshot payload as exactly `cols` cells. A row
    /// pushed before the grid narrowed is wider: the format is fixed-width,
    /// so it truncates, and a wide character cut from its spacer is blanked.
    pub(in crate::grid) fn push_fixed_row(flat: &mut Vec<Cell>, row: &[Cell], cols: usize) {
        let start = flat.len();
        flat.extend_from_slice(&row[..row.len().min(cols)]);
        if let Some(last) = flat[start..].last_mut() {
            if row.len() > cols && last.flags.wide_char() {
                *last = Cell {
                    fg: last.fg,
                    bg: last.bg,
                    border_id: last.border_id,
                    ..Cell::default()
                };
            }
        }
        flat.resize(start + cols, Cell::default());
    }

    /// Rebuild per-line rows from a flat snapshot payload. Lines shorter
    /// than `cols` are right-padded; a trailing run shorter than `cols` is
    /// kept as its own (shorter) line — this only occurs on hand-built
    /// snapshots, since [`Grid::flatten_scrollback`] always pads fully.
    pub(in crate::grid) fn unflatten_scrollback(
        flat: &[Cell],
        cols: usize,
    ) -> VecDeque<Box<[Cell]>> {
        if cols == 0 {
            return VecDeque::new();
        }
        let mut rows = VecDeque::with_capacity(flat.len() / cols.max(1));
        for chunk in flat.chunks(cols) {
            let mut row = chunk.to_vec();
            row.resize(cols, Cell::default());
            rows.push_back(row.into_boxed_slice());
        }
        rows
    }
}

/// Whether the wrapped row `cells` ends in a blank that `next`, the row it
/// continues on, shows to be the room a wide character did not fit in.
fn is_wrap_pad(cells: &[Cell], next: &[Cell]) -> bool {
    // Whatever its background: a scroll or an erase may have coloured it.
    cells.last().is_some_and(|cell| {
        *cell
            == Cell {
                bg: cell.bg,
                ..Cell::default()
            }
    }) && next.first().is_some_and(|cell| cell.flags.wide_char())
}

/// How many leading cells of `cells` hold anything but `Cell::default()`.
pub(in crate::grid) fn used_len(cells: &[Cell]) -> usize {
    let blank = Cell::default();
    cells
        .iter()
        .rposition(|cell| *cell != blank)
        .map_or(0, |last| last + 1)
}

#[cfg(test)]
thread_local! {
    /// Remaining forced scrollback allocation failures on this thread.
    static INJECTED_ALLOC_FAILURES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Test hook: make the next `n` scrollback allocation points on this thread
/// report failure, without exhausting memory.
#[cfg(test)]
pub(in crate::grid) fn inject_alloc_failures(n: usize) {
    INJECTED_ALLOC_FAILURES.with(|c| c.set(n));
}

/// Consume one injected failure, if any are pending.
#[cfg(test)]
fn injected_alloc_failure() -> bool {
    INJECTED_ALLOC_FAILURES.with(|c| {
        let n = c.get();
        c.set(n.saturating_sub(1));
        n > 0
    })
}

#[cfg(not(test))]
#[inline(always)]
fn injected_alloc_failure() -> bool {
    false
}

/// One blank screen row of `cols` default cells.
pub(in crate::grid) fn blank_row(cols: usize) -> Box<[Cell]> {
    vec![Cell::default(); cols].into_boxed_slice()
}

/// `rows` blank screen rows of `cols` default cells.
pub(in crate::grid) fn blank_rows(cols: usize, rows: usize) -> Vec<Box<[Cell]>> {
    (0..rows).map(|_| blank_row(cols)).collect()
}

/// Screen rows from a row-major cell buffer (the snapshot and reflow
/// format): `rows` rows of exactly `cols` cells, padding a short buffer
/// with default cells.
pub(in crate::grid) fn rows_from_cells(
    cells: &[Cell],
    cols: usize,
    rows: usize,
) -> Vec<Box<[Cell]>> {
    let mut chunks = cells.chunks(cols.max(1));
    (0..rows)
        .map(|_| {
            let mut row = chunks.next().map(<[Cell]>::to_vec).unwrap_or_default();
            row.resize(cols, Cell::default());
            row.into_boxed_slice()
        })
        .collect()
}

/// Invoke `f(start, end)` once per maximal run of consecutive indices whose
/// generation in `gens` exceeds `since`, ascending, without allocating. The
/// shared walk behind [`Grid::for_each_damage_range_since`] and
/// [`Grid::for_each_content_damage_range_since`].
fn for_each_run_above(gens: &[u64], since: u64, mut f: impl FnMut(u32, u32)) {
    let mut run: Option<(u32, u32)> = None;
    for (row, &gen) in gens.iter().enumerate() {
        if gen > since {
            let row = row as u32;
            match run {
                Some((start, end)) if end + 1 == row => run = Some((start, row)),
                Some((start, end)) => {
                    f(start, end);
                    run = Some((row, row));
                }
                None => run = Some((row, row)),
            }
        }
    }
    if let Some((start, end)) = run {
        f(start, end);
    }
}

#[cfg(test)]
mod tests;
