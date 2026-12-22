//! Dead border set reclamation (card 18).
//!
//! The table of interned border sets is capped at
//! [`MAX_BORDER_SETS`](crate::cell_borders::MAX_BORDER_SETS), and an
//! application that computes a new colour per cell per frame fills it.
//! A command that needs a new set when the table is full does not simply
//! fail: it sweeps. The sweep marks every id a cell of either grid, the
//! pen, the saved pen or a live wide-character pair still references,
//! compacts the table so those keep their relative order under ids
//! `1..=n`, rewrites every holder through the old-to-new map and marks
//! both grids for a full repaint. The command then retries once. When
//! nothing was dead the table really is exhausted and the command is
//! refused as before, existing sets untouched.
//!
//! A sweep is linear in the number of cells and an application can trigger
//! it on purpose, so it is rate limited: at most one per parse pass (the
//! flag [`Terminal::process`] resets) and one per [`SWEEP_INTERVAL`].
//! Between allowed sweeps a full table refuses new sets.

use std::time::Duration;

use super::{BorderState, Terminal};
use crate::cell_borders::{BorderChange, BorderSet, BorderStoreError};

/// The minimum wall-clock gap between two sweeps.
///
/// A sweep scans every cell of both grids, rewrites the table and remaps
/// every holder, so its cost is bounded by the grid, not by the command
/// that triggered it. Measured in a release build, one sweep over a
/// 10,000-line scrollback at 200 columns (two million cells) with a full
/// table took 8 to 40 ms on a host at load average 40, so one per second
/// caps a hostile application at under 5 % of a core even under
/// contention, and less on an idle one. A legitimate application that hit
/// the cap gets most of the table back from that one sweep, so the wait
/// for the next is rarely felt.
pub(crate) const SWEEP_INTERVAL: Duration = Duration::from_secs(1);

impl Terminal {
    /// Intern `sets` as one unit ([`crate::cell_borders::BorderStore::intern_all`]),
    /// sweeping the dead ids and retrying once when the table is full.
    ///
    /// Every intern on the command path goes through here. `TableFull`
    /// means the sweep was not allowed, or ran and found nothing dead;
    /// nothing was interned either way.
    pub(crate) fn intern_border_sets(
        &mut self,
        sets: &[BorderSet],
    ) -> Result<Vec<u32>, BorderStoreError> {
        match self.borders.store.intern_all(sets) {
            Ok(ids) => return Ok(ids),
            Err(BorderStoreError::TableFull) => {}
            Err(error) => return Err(error),
        }
        if !self.reclaim_borders() {
            return Err(BorderStoreError::TableFull);
        }
        self.borders.store.intern_all(sets)
    }

    /// The `(base, spacer)` border ids a wide character stores when its pen
    /// or cell carries `id`: the cached pair when there is one, otherwise
    /// the two variants interned as one batch and cached.
    ///
    /// A full table is swept first, once, and `id` is followed through the
    /// sweep's remap. When the pair still cannot be interned, the character
    /// stores `id` on both halves, so its borders draw rather than vanish,
    /// and nothing is cached: the next print tries again.
    pub(crate) fn wide_pair_for(&mut self, id: u32) -> (u32, u32) {
        if id == 0 {
            return (0, 0);
        }
        if let Some(pair) = self.borders.cached_wide_variants(id) {
            return pair;
        }
        let (id, pair) = match self.borders.intern_wide_variants(id) {
            Ok(pair) => (id, pair),
            Err(_) => {
                let Some(remap) = self.sweep_borders() else {
                    return (id, id);
                };
                let id = remap.get(id as usize).copied().unwrap_or(id);
                match self.borders.intern_wide_variants(id) {
                    Ok(pair) => (id, pair),
                    Err(_) => return (id, id),
                }
            }
        };
        self.borders.cache_wide_variants(id, pair.0, pair.1);
        pair
    }

    /// The pen `change` makes from the current pen, interned together with
    /// the two variants a wide character printed with it stores on its
    /// cells ([`BorderState::wide_variant_batch`]), and the pair cached.
    ///
    /// Returns the pen's new id for the caller to commit. A refused
    /// command has interned nothing: no pen set without its pair.
    pub(crate) fn intern_border_pen(
        &mut self,
        change: BorderChange,
    ) -> Result<u32, BorderStoreError> {
        let set = self.borders.store.derive(self.attrs.border_id, change);
        let ids = self.intern_border_sets(&BorderState::wide_variant_batch(set))?;
        self.borders.cache_wide_variants(ids[0], ids[1], ids[2]);
        Ok(ids[0])
    }

    /// How many sweeps have run since the border table was installed.
    #[cfg(test)]
    pub(crate) fn border_sweeps(&self) -> u64 {
        self.borders.sweep_count()
    }

    /// Reclaim the ids nothing references: mark, compact, rewrite. Returns
    /// whether a sweep ran: it does not when this pass or the interval
    /// already paid for one, and a sweep that finds every set live is
    /// charged to the budget like any other.
    ///
    /// The rectangle path calls this directly, then paints again only when
    /// it ran: its per-cell intern runs under the grid borrow, so it cannot
    /// go through [`Self::intern_border_sets`], and a change is idempotent.
    pub(crate) fn reclaim_borders(&mut self) -> bool {
        self.sweep_borders().is_some()
    }

    /// One sweep when one is allowed, returning the old-to-new id map of its
    /// compaction (empty when nothing was dead), or `None` when none ran.
    fn sweep_borders(&mut self) -> Option<Vec<u32>> {
        if !self.borders.sweep_allowed(SWEEP_INTERVAL) {
            return None;
        }
        self.borders.record_sweep();
        fn mark(live: &mut [bool], id: u32) {
            if let Some(slot) = live.get_mut(id as usize) {
                *slot = true;
            }
        }
        let mut live = vec![false; self.borders.store.len() + 1];
        self.grid.for_each_border_id(|id| mark(&mut live, id));
        self.alt_grid.for_each_border_id(|id| mark(&mut live, id));
        mark(&mut live, self.attrs.border_id);
        for slot in &self.saved_state {
            mark(&mut live, slot.saved_border_id);
        }
        self.borders.mark_cached_variants(&mut live);
        if live[1..].iter().all(|&is_live| is_live) {
            return Some(Vec::new());
        }
        let remap = self.borders.store.compact(|id| live[id as usize]);
        self.grid.remap_border_ids(&remap);
        self.alt_grid.remap_border_ids(&remap);
        let map = |id: u32| remap.get(id as usize).copied().unwrap_or(0);
        self.attrs.border_id = map(self.attrs.border_id);
        for slot in &mut self.saved_state {
            slot.saved_border_id = map(slot.saved_border_id);
        }
        self.borders.remap_wide_variants(&remap);
        Some(remap)
    }
}
