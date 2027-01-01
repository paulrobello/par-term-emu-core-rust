//! Shell-integration accessors and semantic-zone queries (ARC-003).

use super::Terminal;
use crate::shell_integration::ShellIntegration;
use crate::zone::{Zone, ZoneType};

/// Where `zone` ends if it closes with the cursor at (`abs_row`, `col`). At
/// column 0 nothing of a command's output is on the cursor's row yet: the next
/// prompt goes there, so the output ends on the row above. A zone never ends
/// before it starts.
pub(super) fn close_row(zone: &Zone, abs_row: usize, col: usize) -> usize {
    let above = zone.zone_type == ZoneType::Output && col == 0;
    abs_row
        .saturating_sub(usize::from(above))
        .max(zone.abs_row_start)
}

impl Terminal {
    /// Get shell integration state
    pub fn shell_integration(&self) -> &ShellIntegration {
        &self.shell_state.shell_integration
    }

    /// Get shell integration state mutably
    pub fn shell_integration_mut(&mut self) -> &mut ShellIntegration {
        &mut self.shell_state.shell_integration
    }

    // ========== Semantic Zone Methods ==========

    /// Get all semantic zones from the primary grid
    pub fn get_zones(&self) -> &[crate::zone::Zone] {
        self.grid.zones()
    }

    /// The zone no marker has closed yet: the newest one, unless OSC 133;D
    /// closed it. Its `abs_row_end` is where a close would put it: the
    /// absolute row of the primary screen's cursor, or for an output zone with
    /// the cursor at column 0 the row above (never before its start).
    /// A zone ED 2 cut back to the history keeps that end.
    pub fn open_zone(&self) -> Option<crate::zone::Zone> {
        let zone = self.grid.zones().last()?;
        if self.shell_state.closed_zone_id == Some(zone.id) {
            return None;
        }
        // While the alternate screen is shown the primary cursor waits in
        // `alt_cursor`.
        let cursor = if self.alt_screen_active {
            self.alt_cursor
        } else {
            self.cursor
        };
        let mut zone = zone.clone();
        let row = self.grid.screen_top_row() + cursor.row;
        let end = self
            .grid
            .sealed_end()
            .unwrap_or_else(|| close_row(&zone, row, cursor.col));
        zone.close(end);
        Some(zone)
    }

    /// Get the zone containing the given absolute row
    pub fn get_zone_at(&self, abs_row: usize) -> Option<&crate::zone::Zone> {
        self.grid.zone_at(abs_row)
    }

    /// Extract the text content of the zone containing the given absolute row.
    /// Returns None if no zone contains this row.
    pub fn get_zone_text(&self, abs_row: usize) -> Option<String> {
        let zone = self.grid.zone_at(abs_row)?;
        self.extract_text_from_row_range(zone.abs_row_start, zone.abs_row_end)
    }

    /// Extract text from an absolute row range (inclusive).
    /// Returns None if no rows could be found (e.g., evicted from scrollback).
    /// Handles wrapped lines by omitting newlines between them.
    pub(super) fn extract_text_from_row_range(
        &self,
        abs_start: usize,
        abs_end: usize,
    ) -> Option<String> {
        let scrollback_len = self.grid.scrollback_len();

        // Rows of the buffer (scrollback first) that hold the range.
        let oldest = self.grid.oldest_row();
        let last = (scrollback_len + self.grid.rows()).checked_sub(1)?;
        let end = abs_end.checked_sub(oldest)?.min(last);
        let start = abs_start.saturating_sub(oldest);

        let mut text = String::new();
        let mut found_any = false;
        // Where the logical line being read starts in `text`.
        let mut line_start = 0;
        let mut continues = false;

        for row in start..=end {
            let (cells, wrapped) = match row.checked_sub(scrollback_len) {
                None => (
                    self.grid.scrollback_line_without_pad(row),
                    self.grid.is_scrollback_wrapped(row),
                ),
                Some(screen) => (
                    self.grid.row_without_pad(screen),
                    self.grid.is_line_wrapped(screen),
                ),
            };
            let Some(cells) = cells else {
                continue;
            };
            found_any = true;
            if !continues {
                if !text.is_empty() {
                    text.push('\n');
                }
                line_start = text.len();
            }
            text.push_str(&crate::text_utils::cells_to_plain_text(cells));
            // Only the end of a logical line is trimmed: a space ahead of a
            // wrap is part of the text.
            continues = wrapped;
            if !wrapped {
                let kept = text[line_start..].trim_end().len();
                text.truncate(line_start + kept);
            }
        }

        if found_any {
            Some(text)
        } else {
            None
        }
    }
}
