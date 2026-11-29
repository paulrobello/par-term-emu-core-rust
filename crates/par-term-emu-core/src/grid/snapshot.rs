//! Grid snapshot type for the Instant Replay feature and par-mux persistence.
//!
//! Lives in `grid` so the grid can capture and restore itself without
//! depending on the `terminal` layer; `terminal::replay_snapshot` re-exports it.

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
