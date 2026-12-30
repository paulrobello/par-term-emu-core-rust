//! Edit-related CSI sequence handling (insertion/deletion)

use super::count_param;
use crate::cursor::Cursor;
use crate::terminal::{damage::TrackedRows, MarginState};
use vte::Params;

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
    let (bg, border_id) = rows.blank_pen();
    // Line and character edits do nothing with the cursor outside the
    // left/right margins.
    if margins.excludes_col(cursor.col) {
        return;
    }
    let end = margins.line_end(cursor.col, rows.grid.cols());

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
            rows.grid.insert_chars_before(
                cursor_col,
                cursor_row,
                count_param(params),
                end,
                bg,
                border_id,
            );
            rows.scan.triggers.mark_shifted(cursor_row, cursor_col);
        }
        'P' => {
            // Delete characters (DCH)
            let cursor_col = cursor.col;
            rows.grid.delete_chars_before(
                cursor_col,
                cursor_row,
                count_param(params),
                end,
                bg,
                border_id,
            );
            rows.scan.triggers.mark_shifted(cursor_row, cursor_col);
        }
        _ => {}
    }
}
