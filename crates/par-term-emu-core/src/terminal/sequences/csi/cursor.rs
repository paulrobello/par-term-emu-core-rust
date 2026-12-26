//! Cursor-related CSI sequence handling
//!
//! Capability boundary (ARC-002): cursor motion (CUU/CUD/CUF/CUB, CUP/HVP,
//! CNL/CPL, CHA/HPA, VPA, CBT) is a free function over the cursor, the
//! delayed-wrap flag, the margins, and the tab stops. The router stays on
//! `Terminal`: CHT writes tab characters through `write_char` (the full
//! print path), and the remaining arms (DECSCUSR + DECSWBV, SCOSC/SCORC +
//! DECSMBV, TBC) each touch one or two loose `Terminal` fields.

use super::count_param;
use crate::cursor::Cursor;
use crate::terminal::{MarginState, Terminal};
use vte::Params;

/// The terminal state cursor motion reads and moves (QA-240).
pub(crate) struct CursorCtx<'a> {
    pub cursor: &'a mut Cursor,
    pub pending_wrap: &'a mut bool,
    pub origin_mode: bool,
    pub margins: &'a MarginState,
    pub tab_stops: &'a [bool],
    /// The active screen's `(cols, rows)`.
    pub size: (usize, usize),
}

/// CUU: a cursor at or below the top margin stops there.
fn cursor_up(row: usize, n: usize, margins: &MarginState) -> usize {
    let top = margins.scroll_region_top;
    let limit = if row >= top { top } else { 0 };
    row.saturating_sub(n).max(limit)
}

/// CUD: a cursor at or above the bottom margin stops there.
fn cursor_down(row: usize, n: usize, margins: &MarginState, rows: usize) -> usize {
    let bottom = margins.scroll_region_bottom;
    let limit = if row <= bottom {
        bottom
    } else {
        rows.saturating_sub(1)
    };
    row.saturating_add(n).min(limit)
}

/// Cursor motion sequences. Returns `false` (and changes nothing) for an
/// action this function does not handle.
pub(crate) fn handle_cursor_motion(ctx: CursorCtx<'_>, action: char, params: &Params) -> bool {
    let CursorCtx {
        cursor,
        pending_wrap,
        origin_mode,
        margins,
        tab_stops,
        size,
    } = ctx;
    let (cols, rows) = size;
    match action {
        'A' => {
            // Cursor up (CUU)
            cursor.row = cursor_up(cursor.row, count_param(params), margins);
        }
        'B' | 'e' => {
            // Cursor down (CUD), and VPR
            cursor.row = cursor_down(cursor.row, count_param(params), margins, rows);
        }
        'C' | 'a' => {
            // Cursor forward (CUF), and HPR
            let last = margins.line_end(cursor.col, cols).saturating_sub(1);
            cursor.move_right(count_param(params), last);
        }
        'D' => {
            // Cursor back (CUB)
            let first = margins.line_start(cursor.col);
            cursor.col = cursor.col.saturating_sub(count_param(params)).max(first);
        }
        'H' | 'f' => {
            // Cursor position (CUP/HVP)
            let mut iter = params.iter();
            let row = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let col = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;

            let col = col.saturating_sub(1);
            let row = row.saturating_sub(1);

            if origin_mode {
                let region_height = margins
                    .scroll_region_bottom
                    .saturating_sub(margins.scroll_region_top)
                    + 1;
                let actual_row =
                    margins.scroll_region_top + row.min(region_height.saturating_sub(1));
                let actual_col = match margins.partial_columns(cols) {
                    Some((left, right)) => left.saturating_add(col).min(right),
                    None => col.min(cols.saturating_sub(1)),
                };
                cursor.goto(actual_col, actual_row);
            } else {
                cursor.goto(
                    col.min(cols.saturating_sub(1)),
                    row.min(rows.saturating_sub(1)),
                );
            }
        }
        'E' => {
            // Cursor next line (CNL)
            cursor.row = cursor_down(cursor.row, count_param(params), margins, rows);
            cursor.col = margins.return_col(cursor.col, origin_mode);
        }
        'F' => {
            // Cursor preceding line (CPL)
            cursor.row = cursor_up(cursor.row, count_param(params), margins);
            cursor.col = margins.return_col(cursor.col, origin_mode);
        }
        'G' | '`' => {
            // Cursor horizontal absolute (CHA/HPA)
            let col = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let col = col.saturating_sub(1);
            cursor.col = match margins.partial_columns(cols) {
                Some((left, right)) if origin_mode => left.saturating_add(col).min(right),
                _ => col.min(cols.saturating_sub(1)),
            };
        }
        'd' => {
            // Line position absolute (VPA)
            let row = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let row = row.saturating_sub(1);
            cursor.row = if origin_mode {
                margins
                    .scroll_region_top
                    .saturating_add(row)
                    .min(margins.scroll_region_bottom)
            } else {
                row.min(rows.saturating_sub(1))
            };
        }
        'Z' => {
            // Horizontal tab back (CBT)
            for _ in 0..count_param(params).min(cols) {
                let mut col = cursor.col;
                if col > 0 {
                    col -= 1;
                    while col > 0 && !tab_stops.get(col).copied().unwrap_or(false) {
                        col -= 1;
                    }
                    cursor.col = col;
                }
            }
        }
        _ => return false,
    }
    *pending_wrap = false;
    true
}

impl Terminal {
    /// CSI dispatch entry for the cursor family. The pure-motion verbs
    /// (`A`..`d`) go through the capability-scoped `handle_cursor_motion`
    /// on a `CursorCtx`; the remaining arms (CHT, the space-intermediate
    /// DECSCUSR/DECSWBV `q`, the SCORC/DECSMBV `u`, TBC) need
    /// whole-`Terminal` state and stay here.
    pub(crate) fn handle_csi_cursor(
        &mut self,
        action: char,
        params: &Params,
        _intermediates: &[u8],
    ) {
        let size = self.size();
        let ctx = CursorCtx {
            cursor: &mut self.cursor,
            pending_wrap: &mut self.pending_wrap,
            origin_mode: self.modes.origin_mode,
            margins: &self.margins,
            tab_stops: &self.tab_stops,
            size,
        };
        if handle_cursor_motion(ctx, action, params) {
            return;
        }

        match action {
            'I' => {
                // Horizontal tab forward (CHT)
                // Past `cols` stops the cursor sits at the line's end.
                for _ in 0..count_param(params).min(size.0) {
                    self.write_char('\t');
                }
            }
            'q'
                // DECSCUSR - Set Cursor Style OR DECSWBV - Set Warning Bell Volume
                if _intermediates.contains(&b' ') => {
                    let mut iter = params.iter();
                    let n = iter.next().and_then(|p| p.first()).copied().unwrap_or(1);

                    // Handle DECSCUSR
                    use crate::cursor::CursorStyle;
                    self.cursor.style = match n {
                        0 | 1 => CursorStyle::BlinkingBlock,
                        2 => CursorStyle::SteadyBlock,
                        3 => CursorStyle::BlinkingUnderline,
                        4 => CursorStyle::SteadyUnderline,
                        5 => CursorStyle::BlinkingBar,
                        6 => CursorStyle::SteadyBar,
                        _ => CursorStyle::BlinkingBlock,
                    };

                    // Handle DECSWBV (VT520)
                    self.bell_volumes.warning = n.min(8) as u8;
                }
            's' => {
                // SCOSC - Save Cursor
                self.save_cursor();
            }
            'u' => {
                let mut iter = params.iter();
                let ps = iter.next().and_then(|p| p.first()).copied();
                // Treat None AND Some(0) as SCORC (Restore Cursor)
                // This prioritizes ANSI/SCO restore over DECSMBV volume 0
                if let Some(val) = ps {
                    if val == 0 {
                        self.restore_cursor();
                        self.bell_volumes.margin = 0;
                    } else {
                        // DECSMBV - Set Margin Bell Volume: CSI Ps u
                        self.bell_volumes.margin = val.min(8) as u8;
                    }
                } else {
                    // SCORC - Restore Cursor
                    self.restore_cursor();
                }
            }
            'g' => {
                // TBC - Tabulation Clear
                let n = params
                    .iter()
                    .next()
                    .and_then(|p| p.first())
                    .copied()
                    .unwrap_or(0);
                match n {
                    0 => {
                        if let Some(stop) = self.tab_stops.get_mut(self.cursor.col) {
                            *stop = false;
                        }
                    }
                    3 => self.tab_stops.fill(false),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
