//! Edit-related CSI sequence handling (insertion/deletion)

use super::count_param;
use crate::cursor::Cursor;
use crate::grid::Grid;
use crate::terminal::{damage::TrackedRows, MarginState};
use vte::Params;

/// ICH (`CSI @`): insert `n` blank characters at the cursor, carrying the
/// border pen `border_id`.
pub(crate) fn handle_ich(
    grid: &mut Grid,
    cursor_col: usize,
    cursor_row: usize,
    border_id: u32,
    params: &Params,
) {
    grid.insert_chars_with_pen(cursor_col, cursor_row, count_param(params), border_id);
}

/// DCH (`CSI P`): delete `n` characters at the cursor; the vacated cells
/// carry the border pen `border_id`.
pub(crate) fn handle_dch(
    grid: &mut Grid,
    cursor_col: usize,
    cursor_row: usize,
    border_id: u32,
    params: &Params,
) {
    grid.delete_chars_with_pen(cursor_col, cursor_row, count_param(params), border_id);
}

pub(super) fn handle_csi_edit(
    mut rows: TrackedRows<'_>,
    cursor: &Cursor,
    margins: &MarginState,
    action: char,
    params: &Params,
) {
    let cursor_row = cursor.row;
    let scroll_top = margins.scroll_region_top;
    let scroll_bottom = margins.scroll_region_bottom;
    let border_id = rows.border_id();

    match action {
        'L' => {
            // Insert line (IL)
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let n = if n == 0 { 1 } else { n };
            // Insert lines within current scroll region if cursor is inside it
            if cursor_row >= scroll_top && cursor_row <= scroll_bottom {
                rows.insert_lines_tracked(n, cursor_row, scroll_bottom);
            }
        }
        'M' => {
            // Delete line (DL)
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let n = if n == 0 { 1 } else { n };
            // Delete lines within current scroll region if cursor is inside it
            if cursor_row >= scroll_top && cursor_row <= scroll_bottom {
                rows.delete_lines_tracked(n, cursor_row, scroll_bottom);
            }
        }
        '@' => {
            // Insert characters (ICH)
            let cursor_col = cursor.col;
            handle_ich(rows.grid, cursor_col, cursor_row, border_id, params);
        }
        'P' => {
            // Delete characters (DCH)
            let cursor_col = cursor.col;
            handle_dch(rows.grid, cursor_col, cursor_row, border_id, params);
        }
        _ => {}
    }
}
