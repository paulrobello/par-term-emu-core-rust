//! Zone management for the terminal grid

use crate::grid::Grid;
use crate::zone::Zone;

/// Maximum number of evicted zones a grid retains until the owning terminal
/// drains them into `ZoneScrolledOut` events. Past this, the oldest evicted
/// zones are dropped (FIFO), so a host that never drains cannot grow the
/// buffer without bound. Matches `MAX_TERMINAL_EVENTS`, the cap on the event
/// queue these zones feed.
/// cap: Evicted zones buffered per grid before they become events.
pub(crate) const MAX_EVICTED_ZONES: usize = 10_000;

/// cap: Command zones kept per screen; the oldest tenth is dropped at the cap.
pub(crate) const MAX_ZONES: usize = 10_000;

/// A row operation that moved some of the primary screen's lines, in absolute
/// rows: a scroll, insert or delete of `n` lines in `top..=bottom`.
pub(crate) struct RowShift {
    pub(crate) top: usize,
    pub(crate) bottom: usize,
    pub(crate) n: usize,
    pub(crate) down: bool,
    /// The lines that left the top of the screen: the region's lines keep
    /// their absolute rows and those below the region move by this much.
    pub(crate) saved: usize,
}

impl RowShift {
    /// The lowest row whose number changes.
    fn first_changed(&self) -> usize {
        if self.saved > 0 {
            self.bottom + 1
        } else {
            self.top
        }
    }

    fn contains(&self, row: usize) -> bool {
        (self.top..=self.bottom).contains(&row)
    }

    /// Where a range starting on `row` starts now: its first surviving row.
    fn start(&self, row: usize) -> usize {
        if self.saved > 0 {
            return if row > self.bottom {
                row + self.saved
            } else {
                row
            };
        }
        if !self.contains(row) {
            row
        } else if self.down {
            if row + self.n > self.bottom {
                self.bottom + 1
            } else {
                row + self.n
            }
        } else if row >= self.top + self.n {
            row - self.n
        } else if self.top + self.n > self.bottom {
            self.bottom + 1
        } else {
            self.top
        }
    }

    /// Where a range ending on `row` ends now: its last surviving row.
    fn end(&self, row: usize) -> Option<usize> {
        if self.saved > 0 || !self.contains(row) {
            return Some(self.start(row));
        }
        let all = self.n > self.bottom - self.top;
        if self.down {
            if row + self.n <= self.bottom {
                Some(row + self.n)
            } else if all {
                self.top.checked_sub(1)
            } else {
                Some(self.bottom)
            }
        } else if row >= self.top + self.n {
            Some(row - self.n)
        } else {
            self.top.checked_sub(1)
        }
    }

    /// The rows of `start..=end` that are left, `None` when none is.
    pub(crate) fn range(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let new_start = self.start(start);
        let new_end = self.end(end)?;
        (new_start <= new_end).then_some((new_start, new_end))
    }

    /// Where a range that must be kept starts: in the region if it did. With
    /// every line of the region gone, that is its top, where a program that
    /// cleared it draws again.
    pub(crate) fn clamped_start(&self, row: usize) -> usize {
        let new = self.start(row);
        if self.saved > 0 || !self.contains(row) {
            new
        } else if self.n > self.bottom - self.top {
            self.top
        } else {
            new.min(self.bottom)
        }
    }
}

impl Grid {
    /// Move the zones with the lines of a row operation. A zone with no line
    /// left is retired, except the newest one, which the next OSC 133 mark
    /// closes: it stays in the region.
    pub(crate) fn shift_zones(&mut self, shift: &RowShift) {
        let floor = shift.first_changed();
        // Ordered zones end in ascending order, so those above are skipped.
        let skip = if self.zones_ordered {
            self.zones.partition_point(|z| z.abs_row_end < floor)
        } else {
            0
        };
        let moving = self.zones.split_off(skip);
        let newest = moving.len().wrapping_sub(1);
        let mut gone = Vec::new();
        for (index, mut zone) in moving.into_iter().enumerate() {
            match shift.range(zone.abs_row_start, zone.abs_row_end) {
                Some((start, end)) => {
                    zone.abs_row_start = start;
                    zone.abs_row_end = end;
                }
                None if index == newest => {
                    zone.abs_row_start = shift.clamped_start(zone.abs_row_start);
                    zone.abs_row_end = zone.abs_row_start;
                }
                None => {
                    gone.push(zone);
                    continue;
                }
            }
            self.zones_min_row = self.zones_min_row.min(zone.abs_row_start);
            self.zones.push(zone);
        }
        self.zones_ordered = self.zones[skip.saturating_sub(1).min(self.zones.len())..]
            .windows(2)
            .all(|w| w[1].abs_row_start >= w[0].abs_row_end);
        self.retire_zones(gone);
    }

    /// Get all semantic zones
    pub fn zones(&self) -> &[Zone] {
        &self.zones
    }

    /// Get all semantic zones mutably
    pub fn zones_mut(&mut self) -> &mut Vec<Zone> {
        // The caller may move them.
        self.forget_zone_order();
        &mut self.zones
    }

    /// The newest zone, for changes that leave its rows alone
    pub(crate) fn last_zone_mut(&mut self) -> Option<&mut Zone> {
        self.zones.last_mut()
    }

    /// Start the newest zone again at `abs_row`, ending the one before it on
    /// the row above.
    pub(crate) fn restart_last_zone(&mut self, abs_row: usize) {
        let Some(mut zone) = self.zones.pop() else {
            return;
        };
        let sealed = self.sealed_zone;
        if let Some(previous) = self.zones.last_mut().filter(|z| sealed != Some(z.id)) {
            previous.close(abs_row.saturating_sub(1));
        }
        zone.abs_row_start = abs_row;
        zone.abs_row_end = abs_row;
        self.push_zone(zone);
    }

    /// Push a new zone. At the cap the oldest ones leave as if they had
    /// scrolled out.
    pub fn push_zone(&mut self, zone: Zone) {
        if self.zones.len() >= MAX_ZONES {
            let oldest: Vec<Zone> = self.zones.drain(..MAX_ZONES / 10).collect();
            self.retire_zones(oldest);
        }
        self.zones_min_row = self.zones_min_row.min(zone.abs_row_start);
        match self.zones.last() {
            Some(last) => self.zones_ordered &= zone.abs_row_start >= last.abs_row_end,
            None => self.zones_ordered = true,
        }
        self.zones.push(zone);
    }

    /// Replace the zones with those of a snapshot, which may come from a file.
    pub(in crate::grid) fn restore_zones(&mut self, zones: &[Zone]) {
        self.zones = zones[zones.len().saturating_sub(MAX_ZONES)..].to_vec();
        // The zones come from an untrusted state file.
        for command in self.zones.iter_mut().filter_map(|z| z.command.as_mut()) {
            crate::shell_integration::cut_command(command);
        }
        self.forget_zone_order();
    }

    /// The zones' rows changed in a way eviction cannot rely on.
    pub(in crate::grid) fn forget_zone_order(&mut self) {
        self.zones_min_row = 0;
        self.zones_ordered = false;
    }

    fn retire_zones(&mut self, zones: impl IntoIterator<Item = Zone>) {
        self.evicted_zones.extend(zones);
        let excess = self.evicted_zones.len().saturating_sub(MAX_EVICTED_ZONES);
        if excess > 0 {
            self.evicted_zones.drain(..excess);
        }
    }

    /// The id of the zone ED 2 sealed.
    pub(crate) fn sealed_zone(&self) -> Option<usize> {
        self.sealed_zone
    }

    pub(crate) fn set_sealed_zone(&mut self, id: Option<usize>) {
        self.sealed_zone = id;
    }

    /// The end of the newest zone, if ED 2 sealed it.
    pub(crate) fn sealed_end(&self) -> Option<usize> {
        let zone = self.zones.last()?;
        (self.sealed_zone == Some(zone.id)).then_some(zone.abs_row_end)
    }

    /// Close the current zone at the given row
    pub fn close_current_zone(&mut self, abs_row: usize) {
        if let Some(zone) = self.zones.last_mut() {
            zone.close(abs_row);
        }
    }

    /// Get the zone containing the given absolute row
    pub fn zone_at(&self, abs_row: usize) -> Option<&Zone> {
        self.zones.iter().find(|z| z.contains_row(abs_row))
    }

    /// Evict zones whose entire range is before the given floor
    pub fn evict_zones(&mut self, floor: usize) {
        // Runs on every line that reaches the scrollback, so the usual
        // case must not depend on the number of zones. A zone never ends
        // before it starts.
        if floor <= self.zones_min_row {
            return;
        }
        if self.zones_ordered {
            let gone = self
                .zones
                .iter()
                .position(|z| z.abs_row_end >= floor)
                .unwrap_or(self.zones.len());
            if gone > 0 {
                let evicted: Vec<Zone> = self.zones.drain(..gone).collect();
                self.retire_zones(evicted);
            }
            for zone in self
                .zones
                .iter_mut()
                .take_while(|z| z.abs_row_start < floor)
            {
                zone.abs_row_start = floor;
            }
            self.zones_min_row = self.zones.first().map_or(usize::MAX, |z| z.abs_row_start);
            return;
        }
        let (evicted, mut remaining): (Vec<_>, Vec<_>) =
            self.zones.drain(..).partition(|z| z.abs_row_end < floor);
        self.retire_zones(evicted);

        // Clamp start of remaining zones
        let mut min_row = usize::MAX;
        for zone in &mut remaining {
            if zone.abs_row_start < floor {
                zone.abs_row_start = floor;
            }
            min_row = min_row.min(zone.abs_row_start);
        }

        self.zones_min_row = min_row;
        self.zones_ordered = remaining
            .windows(2)
            .all(|w| w[1].abs_row_start >= w[0].abs_row_end);
        self.zones = remaining;
    }

    /// Move the zones' screen rows through a reflow: old screen row `i` now
    /// starts at row `first[i]` and ends at row `last[i]` of the reflowed
    /// buffer, whose row 0 is the old screen top. `rows` of it are kept.
    pub(in crate::grid) fn reflow_zones(&mut self, first: &[isize], last: &[isize], rows: usize) {
        let top = self.screen_top_row();
        let moved = |abs: usize, map: &[isize]| {
            let Some(index) = abs.checked_sub(top) else {
                return abs;
            };
            let row = map.get(index).map_or(rows, |&row| row.max(0) as usize);
            top + row.min(rows.saturating_sub(1))
        };
        for zone in &mut self.zones {
            zone.abs_row_start = moved(zone.abs_row_start, first);
            zone.abs_row_end = moved(zone.abs_row_end, last).max(zone.abs_row_start);
        }
        self.forget_zone_order();
    }

    /// Clear all zones
    pub fn clear_zones(&mut self) {
        self.zones.clear();
        self.zones_min_row = usize::MAX;
    }

    /// Drain evicted zones
    pub fn drain_evicted_zones(&mut self) -> Vec<Zone> {
        std::mem::take(&mut self.evicted_zones)
    }
}
