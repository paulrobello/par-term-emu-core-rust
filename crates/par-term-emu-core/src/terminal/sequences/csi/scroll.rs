//! Scroll-related CSI sequence handling

use crate::terminal::{damage::ScrollCtx, MarginState};
use vte::Params;

/// SU/SD.
pub(super) fn handle_csi_scroll(
    mut ctx: ScrollCtx<'_>,
    margins: &MarginState,
    action: char,
    params: &Params,
) {
    match action {
        'S' => {
            // Scroll up (SU)
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let n = if n == 0 { 1 } else { n };
            let top = margins.scroll_region_top;
            let bottom = margins.scroll_region_bottom;
            ctx.scroll_region_up_tracked(n, top, bottom);
        }
        'T' => {
            // Scroll down (SD)
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let n = if n == 0 { 1 } else { n };
            let top = margins.scroll_region_top;
            let bottom = margins.scroll_region_bottom;
            ctx.scroll_region_down_tracked(n, top, bottom);
        }
        _ => {}
    }
}
