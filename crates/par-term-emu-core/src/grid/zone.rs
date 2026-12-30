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

impl Grid {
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
        if let Some(previous) = self.zones.last_mut() {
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
