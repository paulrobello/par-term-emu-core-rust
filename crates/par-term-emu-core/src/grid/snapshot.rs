//! Grid snapshot type for the Instant Replay feature and par-mux persistence.
//!
//! Lives in `grid` so the grid can capture and restore itself without
//! depending on the `terminal` layer; `terminal::replay_snapshot` re-exports it.

use super::Grid;
use crate::cell::Cell;
use crate::zone::Zone;

/// Snapshot of a single Grid's state (primary or alternate screen).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GridSnapshot {
    /// Visible screen cells (row-major, cols * rows)
    pub cells: Vec<Cell>,
    /// Scrollback cells, flattened: one line per `cols` cells, OLDEST FIRST.
    /// Lines shorter than `cols` are right-padded with default cells. (The
    /// storage itself is per-line `Box<[Cell]>` — see `Grid`; this flat form
    /// keeps the serialized payload compatible with the pre-per-line format,
    /// except lines are no longer stored as a rotated ring, i.e. the old
    /// `scrollback_start` field is gone and was always effectively 0.)
    pub scrollback_cells: Vec<Cell>,
    /// Number of lines currently in scrollback
    pub scrollback_lines: usize,
    /// Maximum scrollback capacity
    pub max_scrollback: usize,
    /// Number of columns
    pub cols: usize,
    /// Number of rows
    pub rows: usize,
    /// Line-wrap flags for visible rows
    pub wrapped: Vec<bool>,
    /// Line-wrap flags for scrollback rows
    pub scrollback_wrapped: Vec<bool>,
    /// Semantic zones
    pub zones: Vec<Zone>,
    /// Total number of lines ever scrolled into scrollback
    pub total_lines_scrolled: usize,
}

impl GridSnapshot {
    /// Rewrite every cell's hyperlink id through `map`.
    pub(crate) fn map_hyperlink_ids(
        &mut self,
        map: impl Fn(Option<std::num::NonZeroU32>) -> Option<std::num::NonZeroU32>,
    ) {
        for cell in self.cells.iter_mut().chain(&mut self.scrollback_cells) {
            cell.flags.hyperlink_id = map(cell.flags.hyperlink_id);
        }
    }

    /// Map every cell's border id through `remap` (the table a restore
    /// installed: `remap[id]` is the id `id` reads as now). An id with no
    /// entry was never in the table, or the table was rejected whole, and
    /// reads as no borders; nothing here trusts the file.
    pub(crate) fn remap_border_ids(&mut self, remap: &[u32]) {
        let map = |cell: &mut Cell| {
            cell.border_id = remap.get(cell.border_id as usize).copied().unwrap_or(0)
        };
        self.cells.iter_mut().for_each(&map);
        self.scrollback_cells.iter_mut().for_each(&map);
    }
}

impl Grid {
    /// [`Grid::capture_snapshot`] with the scrollback bounded at the source:
    /// only the newest lines that fit in `max_scrollback_cells` cells are
    /// copied, so the flattened payload is never allocated at the full
    /// history's size. Lines are whole (`cap / cols` of them), oldest of the
    /// kept window first. Zones are dropped and clamped at the new floor the
    /// way live eviction does, so absolute rows and `total_lines_scrolled`
    /// keep their frame. The visible screen and `max_scrollback` are
    /// captured as-is.
    ///
    /// The scrollback buffers are reserved fallibly: a refused allocation
    /// returns the error, and no partial snapshot escapes.
    pub fn try_capture_snapshot_capped(
        &self,
        max_scrollback_cells: usize,
    ) -> Result<GridSnapshot, std::collections::TryReserveError> {
        let total = self.scrollback_rows.len();
        let keep = match self.cols {
            0 => total,
            cols => (max_scrollback_cells / cols).min(total),
        };
        let skip = total - keep;

        let mut scrollback_cells: Vec<Cell> = Vec::new();
        scrollback_cells.try_reserve_exact(keep.saturating_mul(self.cols))?;
        let mut scrollback_wrapped: Vec<bool> = Vec::new();
        scrollback_wrapped.try_reserve_exact(keep)?;
        for (row, wrapped) in self
            .scrollback_rows
            .iter()
            .zip(self.scrollback_wrapped.iter())
            .skip(skip)
        {
            // Same fixed-width shaping as `flatten_scrollback`.
            let start = scrollback_cells.len();
            scrollback_cells.extend_from_slice(&row[..row.len().min(self.cols)]);
            scrollback_cells.resize(start + self.cols, Cell::default());
            scrollback_wrapped.push(*wrapped);
        }

        let zones = if skip == 0 {
            self.zones.clone()
        } else {
            let floor = self.total_lines_scrolled.saturating_sub(keep);
            self.zones
                .iter()
                .filter(|zone| zone.abs_row_end >= floor)
                .cloned()
                .map(|mut zone| {
                    zone.abs_row_start = zone.abs_row_start.max(floor);
                    zone
                })
                .collect()
        };

        Ok(GridSnapshot {
            cells: self
                .screen
                .iter()
                .flat_map(|row| row.iter().cloned())
                .collect(),
            scrollback_cells,
            scrollback_lines: if skip == 0 {
                self.scrollback_lines
            } else {
                keep
            },
            max_scrollback: self.max_scrollback,
            cols: self.cols,
            rows: self.rows,
            wrapped: self.wrapped.clone(),
            scrollback_wrapped,
            zones,
            total_lines_scrolled: self.total_lines_scrolled,
        })
    }

    /// Call `visit` with the border id of every cell that carries one, on
    /// the screen and in the scrollback. Screen cells at or past
    /// `row_used` are `Cell::default()` and skipped; a scrollback line is
    /// visited whole, since a compact line is only as long as its written
    /// cells. The sweep that decides which interned sets are still
    /// referenced runs this over both grids.
    pub(crate) fn for_each_border_id(&self, mut visit: impl FnMut(u32)) {
        for (row, &used) in self.screen.iter().zip(&self.row_used) {
            for cell in &row[..used] {
                if cell.border_id != 0 {
                    visit(cell.border_id);
                }
            }
        }
        for line in &self.scrollback_rows {
            for cell in line.iter() {
                if cell.border_id != 0 {
                    visit(cell.border_id);
                }
            }
        }
    }

    /// Map every cell's border id through `remap` (`remap[id]` is the id
    /// `id` reads as now; a missing entry reads as no borders) and mark
    /// every row's content changed, so a renderer holding any earlier
    /// generation repaints the grid rather than drawing a reused id.
    pub(crate) fn remap_border_ids(&mut self, remap: &[u32]) {
        let map = |cell: &mut Cell| {
            cell.border_id = remap.get(cell.border_id as usize).copied().unwrap_or(0)
        };
        for row in &mut self.screen {
            row.iter_mut().for_each(&map);
        }
        for line in &mut self.scrollback_rows {
            line.iter_mut().for_each(&map);
        }
        self.mark_rows_content(0, self.rows.saturating_sub(1));
    }
}
