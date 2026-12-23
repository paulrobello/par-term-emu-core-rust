//! Window-related CSI sequence handling (XTWINOPS, etc.)
//!
//! Capability boundary (ARC-002): the rectangle operations (`CSI … $ x/v/z/r/t`),
//! XTWINOPS/DECSWBV (`CSI … t`), and the margin setters (DECSTBM/DECSLRM)
//! are free functions over the grid, pen, host config, title state, and
//! margins they touch. The router takes that state as one `WindowCtx` and
//! matches the `$` forms first, then the bare forms.

use crate::cursor::Cursor;
use crate::grid::Grid;
use crate::terminal::{
    AttributeChangeExtent, HostConfig, MarginState, Terminal, TerminalModes, TextAttributes,
    TitleState,
};
use vte::Params;

/// The terminal state the window, margin and rectangle handlers share.
pub(super) struct WindowCtx<'a> {
    /// The active screen.
    grid: &'a mut Grid,
    attrs: &'a TextAttributes,
    modes: &'a TerminalModes,
    margins: &'a mut MarginState,
    cursor: &'a mut Cursor,
    pending_wrap: &'a mut bool,
    /// `(cols, rows)` of the active screen.
    size: (usize, usize),
    window_ops: XtwinopsCtx<'a>,
}

/// Hand the window handler exactly the state it touches: the active screen,
/// the pen, the modes, the margins and cursor, and the XTWINOPS bundle.
pub(super) fn window_ctx(term: &mut Terminal) -> WindowCtx<'_> {
    let size = term.size();
    let grid = if term.alt_screen_active {
        &mut term.alt_grid
    } else {
        &mut term.grid
    };
    WindowCtx {
        grid,
        attrs: &term.attrs,
        modes: &term.modes,
        margins: &mut term.margins,
        cursor: &mut term.cursor,
        pending_wrap: &mut term.pending_wrap,
        size,
        window_ops: XtwinopsCtx {
            response: &mut term.response_buffer,
            host: &term.host,
            title_state: &mut term.title_state,
            warning_bell_volume: &mut term.bell_volumes.warning,
            pixel_size: (term.pixels.width, term.pixels.height),
            size,
        },
    }
}

/// Route `CSI … t/r/s` and the `$` rectangle operations to their handlers.
pub(super) fn handle_csi_window(
    ctx: WindowCtx<'_>,
    action: char,
    params: &Params,
    intermediates: &[u8],
) {
    let WindowCtx {
        grid,
        attrs,
        modes,
        margins,
        cursor,
        pending_wrap,
        size,
        window_ops,
    } = ctx;

    if intermediates.contains(&b'$') {
        let extent = modes.attribute_change_extent;
        let area = RectArea::new(margins, modes.origin_mode, size);
        handle_rect_ops(grid, attrs, extent, area, size, action, params);
        return;
    }

    match action {
        't' => handle_xtwinops(window_ops, params, intermediates),
        'r' | 's' => {
            let homed = handle_margins(margins, cursor, modes.origin_mode, size, action, params);
            if homed {
                *pending_wrap = false;
            }
        }
        _ => {}
    }
}

/// The cells rectangle coordinates address: the screen, or the margins under
/// origin mode.
#[derive(Clone, Copy)]
pub(super) struct RectArea {
    pub(super) top: usize,
    pub(super) left: usize,
    pub(super) bottom: usize,
    pub(super) right: usize,
}

impl RectArea {
    /// The screen, or the margins under origin mode. `size` is `(cols, rows)`.
    pub(super) fn new(margins: &MarginState, origin_mode: bool, size: (usize, usize)) -> Self {
        let (cols, rows) = size;
        let mut area = Self {
            top: 0,
            left: 0,
            bottom: rows.saturating_sub(1),
            right: cols.saturating_sub(1),
        };
        if origin_mode {
            area.top = margins.scroll_region_top;
            area.bottom = margins.scroll_region_bottom;
            if margins.use_lr_margins {
                area.left = margins.left_margin;
                area.right = margins.right_margin;
            }
        }
        area
    }

    /// A 1-based start row as a screen row. A start past the area stays past
    /// it, so the operation does nothing.
    pub(super) fn row_from(&self, p: usize) -> usize {
        match self.top + p.saturating_sub(1) {
            row if row > self.bottom => usize::MAX,
            row => row,
        }
    }

    pub(super) fn col_from(&self, p: usize) -> usize {
        match self.left + p.saturating_sub(1) {
            col if col > self.right => usize::MAX,
            col => col,
        }
    }

    /// A 1-based end row: it stops at the area.
    pub(super) fn row_to(&self, p: usize) -> usize {
        (self.top + p.saturating_sub(1)).min(self.bottom)
    }

    pub(super) fn col_to(&self, p: usize) -> usize {
        (self.left + p.saturating_sub(1)).min(self.right)
    }

    /// `[top, left, bottom, right]` from the parameters at `index..`, where a
    /// missing or zero value spans the area.
    pub(super) fn bounds(&self, params: &[u16], index: usize) -> [usize; 4] {
        let at = |i: usize| params.get(index + i).map_or(0, |&v| usize::from(v));
        let end = |v: usize| if v == 0 { usize::from(u16::MAX) } else { v };
        [
            self.row_from(at(0)),
            self.col_from(at(1)),
            self.row_to(end(at(2))),
            self.col_to(end(at(3))),
        ]
    }
}

/// DEC rectangular-area operations (`CSI … $ x/v/z/r/t`): DECFRA, DECCRA,
/// DECERA, DECCARA, DECRARA. `size` is the active screen's `(cols, rows)`.
fn handle_rect_ops(
    grid: &mut Grid,
    attrs: &TextAttributes,
    extent: AttributeChangeExtent,
    area: RectArea,
    size: (usize, usize),
    action: char,
    params: &Params,
) {
    let (cols, _) = size;
    // Parameters are relative to the area and defaults span it.
    let rows = area.bottom - area.top + 1;
    let width = area.right - area.left + 1;
    let row_from = |p| area.row_from(p);
    let col_from = |p| area.col_from(p);
    let row_to = |p| area.row_to(p);
    let col_to = |p| area.col_to(p);
    match action {
        'x' => {
            // DECFRA - Fill Rectangular Area: CSI Pc ; Pt ; Pl ; Pb ; Pr $ x
            let mut iter = params.iter();
            // Only graphic characters: a control character in a cell would
            // reach every export and renderer as a live escape.
            let pc = match iter.next().and_then(|p| p.first()).copied().unwrap_or(0) {
                0 => ' ',
                pc @ (32..=126 | 160..=255) => pc as u8 as char,
                _ => return,
            };
            let pt = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pl = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pb = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(rows as u16) as usize;
            let pr = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(width as u16) as usize;

            let top = row_from(pt);
            let left = col_from(pl);
            let bottom = row_to(pb);
            let right = col_to(pr);

            let mut fill_cell = crate::cell::Cell::with_colors(pc, attrs.fg, attrs.bg);
            fill_cell.flags = attrs.flags;
            fill_cell.border_id = attrs.border_id;

            grid.fill_rectangle(fill_cell, top, left, bottom, right);
        }
        'v' => {
            // DECCRA - Copy Rectangular Area: CSI Pt ; Pl ; Pb ; Pr ; Pp ; Dt ; Dl ; Dp $ v
            let mut iter = params.iter();
            let pt = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pl = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pb = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(rows as u16) as usize;
            let pr = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(width as u16) as usize;
            let _pp = iter.next(); // Source page
            let dt = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let dl = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;

            let src_top = row_from(pt);
            let src_left = col_from(pl);
            let src_bottom = row_to(pb);
            let src_right = col_to(pr);
            let dst_top = row_from(dt);
            let dst_left = col_from(dl);

            grid.copy_rectangle_with_pen(
                src_top,
                src_left,
                src_bottom,
                src_right,
                dst_top,
                dst_left,
                attrs.border_id,
            );
            // The destination rows change; the untouched source
            // rows must not be marked (false dirty).
        }
        'z' => {
            // DECERA - Erase Rectangular Area: CSI Pt ; Pl ; Pb ; Pr $ z
            let mut iter = params.iter();
            let pt = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pl = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pb = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(rows as u16) as usize;
            let pr = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(width as u16) as usize;

            let top = row_from(pt);
            let left = col_from(pl);
            let bottom = row_to(pb);
            let right = col_to(pr);

            grid.erase_rectangle_unconditional_with_pen(top, left, bottom, right, attrs.border_id);
        }
        'r' | 't' => {
            // DECCARA - Change Attributes in Rectangular Area: CSI Pt ; Pl ; Pb ; Pr ; Ps1 ; Ps2 ... $ r
            // DECRARA - Reverse Attributes in Rectangular Area: CSI Pt ; Pl ; Pb ; Pr ; Ps1 ; Ps2 ... $ t
            let mut iter = params.iter();
            let pt = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pl = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let pb = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(rows as u16) as usize;
            let pr = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(width as u16) as usize;

            let top = row_from(pt);
            let left = col_from(pl);
            let bottom = row_to(pb);
            let right = col_to(pr);

            let mut attributes = Vec::new();
            for param_slice in iter {
                if let Some(&p) = param_slice.first() {
                    attributes.push(p);
                }
            }

            // DECSACE: stream extent covers everything in reading
            // order from (top,left) to (bottom,right); rectangle
            // extent is the addressed area only.
            let segments: Vec<(usize, usize, usize, usize)> = match extent {
                AttributeChangeExtent::Rectangle => {
                    vec![(top, left, bottom, right)]
                }
                AttributeChangeExtent::Stream if top == bottom => {
                    vec![(top, left, bottom, right)]
                }
                AttributeChangeExtent::Stream => {
                    let mut segs = vec![(top, left, top, cols - 1)];
                    if bottom > top.saturating_add(1) {
                        segs.push((top + 1, 0, bottom - 1, cols - 1));
                    }
                    segs.push((bottom, 0, bottom, right));
                    segs
                }
            };

            // A start past the area addresses nothing.
            let segments = segments
                .into_iter()
                .filter(|_| top != usize::MAX && left != usize::MAX);
            for (t, l, b, r) in segments {
                if action == 'r' {
                    grid.change_attributes_in_rectangle(t, l, b, r, &attributes);
                } else {
                    grid.reverse_attributes_in_rectangle(t, l, b, r, &attributes);
                }
            }
            // Every segment falls inside top..=bottom (stream
            // extent included), so one range covers them all.
        }
        _ => {}
    }
}

/// The terminal state XTWINOPS/DECSWBV reads and writes (QA-240).
struct XtwinopsCtx<'a> {
    response: &'a mut Vec<u8>,
    host: &'a HostConfig,
    title_state: &'a mut TitleState,
    warning_bell_volume: &'a mut u8,
    /// `(width, height)` in pixels.
    pixel_size: (usize, usize),
    /// `(cols, rows)`.
    size: (usize, usize),
}

/// XTWINOPS window reports/title stack (`CSI Ps t`) and DECSWBV.
fn handle_xtwinops(ctx: XtwinopsCtx<'_>, params: &Params, intermediates: &[u8]) {
    let XtwinopsCtx {
        response,
        host,
        title_state,
        warning_bell_volume,
        pixel_size,
        size,
    } = ctx;
    let (pixel_width, pixel_height) = pixel_size;
    let (cols, rows) = size;
    // Window manipulation (XTWINOPS) or DECSWBV (Set Warning Bell Volume)
    let mut iter = params.iter();
    let n = iter.next().and_then(|p| p.first()).copied().unwrap_or(0);

    // DECSWBV - Set Warning Bell Volume: CSI Ps t or CSI Ps SP t
    if params.iter().count() == 1 && (n <= 8 || intermediates.contains(&b' ')) {
        *warning_bell_volume = n.min(8) as u8;
        // If it was just a bell volume sequence, we can return early
        // unless it's a value that overlaps with XTWINOPS (unlikely for n > 8)
        if n > 8 {
            return;
        }
    }

    match n {
        1 | 2 | 3 | 4 | 5 | 6 | 9 | 10 => {
            // Window manipulation: deiconify(1)/iconify(2)/move(3)/
            // resize-pixels(4)/raise(5)/lower(6)/maximize-restore(9)/
            // fullscreen(10). No-op for a headless terminal core (no
            // window to act on).
        }
        11 => {
            // Report window state: iconified/non-iconified. The
            // core is headless, so this reflects whatever the
            // host last supplied via `Terminal::set_window_iconified`
            // (defaults to non-iconified when never set).
            if host.window_iconified {
                response.extend_from_slice(b"\x1b[2t");
            } else {
                response.extend_from_slice(b"\x1b[1t");
            }
        }
        13 => {
            // Report window position in pixels. Also covers the
            // text-area-position sub-form `CSI 13 ; 2 t` (n is still
            // 13, the second param is ignored). The core is
            // headless, so this reflects whatever the host last
            // supplied via `Terminal::set_window_position`
            // (defaults to the origin when never set). CSI
            // parameters are unsigned, so a negative host-supplied
            // coordinate (possible on multi-monitor setups where
            // the window sits left of/above the primary display)
            // is clamped to 0 for the reply -- xterm's own reply
            // grammar has no way to encode a negative parameter
            // either.
            let x = host.window_position.0.max(0);
            let y = host.window_position.1.max(0);
            let reply = format!("\x1b[3;{};{}t", x, y);
            response.extend_from_slice(reply.as_bytes());
        }
        14 => {
            // Report text area size in pixels. Also covers the
            // window-size-vs-text-area sub-form `CSI 14 ; 2 t` (n is
            // still 14); no separate window frame exists here, so the
            // reply is the same for both.
            let reply = format!("\x1b[4;{};{}t", pixel_height, pixel_width);
            response.extend_from_slice(reply.as_bytes());
        }
        16 => {
            // Report character cell size in pixels.
            // Derive from text-area pixel size / grid size so the
            // value matches what the renderer actually uses (set
            // via `Terminal::set_pixel_size`, which the host
            // updates from `cell_renderer.cell_width/_height` on
            // every resize). Falls back to a 10x20 default if the
            // pixel/grid dimensions have not been set yet.
            let cpw = if cols > 0 && pixel_width > 0 {
                (pixel_width / cols).max(1)
            } else {
                10
            };
            let cph = if rows > 0 && pixel_height > 0 {
                (pixel_height / rows).max(1)
            } else {
                20
            };
            let reply = format!("\x1b[6;{};{}t", cph, cpw);
            response.extend_from_slice(reply.as_bytes());
        }
        18 => {
            // Report text area size in characters
            let reply = format!("\x1b[8;{};{}t", rows, cols);
            response.extend_from_slice(reply.as_bytes());
        }
        19 => {
            // Report screen size in characters. No distinct "root
            // window" exists in a library core, so report the
            // terminal's own size.
            let reply = format!("\x1b[9;{};{}t", rows, cols);
            response.extend_from_slice(reply.as_bytes());
        }
        22 => {
            // Push icon name and window title to stack
            title_state.title_stack.push(title_state.title.clone());
        }
        23 => {
            // Pop icon name and window title from stack
            if let Some(title) = title_state.title_stack.pop() {
                title_state.title = title;
            }
        }
        0..=8 => {
            // Remaining values (0, 7, 8) already handled above, but
            // kept for match exhaustiveness/structure
        }
        _ => {
            // Ps >= 24: "resize to Ps lines" (DECSLPP) - no-op; a
            // library core does not self-resize.
        }
    }
}

/// DECSTBM (`CSI Pt ; Pb r`) and DECSLRM (`CSI Pl ; Pr s`, only while
/// DECLRMM is set). `size` is `(cols, rows)`.
fn handle_margins(
    margins: &mut MarginState,
    cursor: &mut Cursor,
    origin_mode: bool,
    size: (usize, usize),
    action: char,
    params: &Params,
) -> bool {
    let (cols, rows) = size;
    match action {
    'r' => {
        // Set scrolling region (DECSTBM)
        let mut iter = params.iter();
        let top = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
        let bottom = iter.next().and_then(|p| p.first()).copied().unwrap_or(0) as usize;

        let top = if top == 0 { 1 } else { top };
        let bottom = if bottom == 0 { rows } else { bottom };

        let top = top.saturating_sub(1);
        let bottom = bottom.saturating_sub(1).min(rows.saturating_sub(1));

        if top < bottom {
            margins.scroll_region_top = top;
            margins.scroll_region_bottom = bottom;
            // Reset cursor to (0,0) relative to region if origin mode
            if origin_mode {
                cursor.goto(margins.return_col(0, true), top);
            } else {
                cursor.goto(0, 0);
            }
            return true;
        }
    }
    's'
        // Set left and right margins (DECSLRM) - only if DECLRMM is set
        if margins.use_lr_margins => {
            let mut iter = params.iter();
            let left = iter.next().and_then(|p| p.first()).copied().unwrap_or(1) as usize;
            let right = iter
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(cols as u16) as usize;

            let left = left.saturating_sub(1);
            let right = if right == 0 { cols } else { right };
            let right = right.saturating_sub(1).min(cols.saturating_sub(1));

            if left < right {
                margins.left_margin = left;
                margins.right_margin = right;
                if origin_mode {
                    cursor.goto(left, margins.scroll_region_top);
                } else {
                    cursor.goto(0, 0);
                }
            }
        }
        _ => {}
    }
    false
}

/// DECSACE - Select Attribute Change Extent: CSI Ps * x
///
/// Ps = 0 or 1 selects stream extent, 2 selects rectangle; any other
/// value is ignored. Missing parameter defaults to 1.
pub(crate) fn handle_decsace(modes: &mut TerminalModes, params: &Params) {
    let ps = params
        .iter()
        .next()
        .and_then(|p| p.first())
        .copied()
        .unwrap_or(1);

    modes.attribute_change_extent = match ps {
        0 | 1 => AttributeChangeExtent::Stream,
        2 => AttributeChangeExtent::Rectangle,
        _ => return,
    };
}

#[cfg(test)]
mod tests {
    use crate::terminal::Terminal;

    // ========== XTWINOPS Report Tests (window.rs-local) ==========

    #[test]
    fn test_xtwinops_report_window_state() {
        let mut term = Terminal::new(80, 24);

        // Report window state (CSI 11 t) -> non-iconified
        term.process(b"\x1b[11t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[1t");
    }

    #[test]
    fn test_xtwinops_report_window_position() {
        let mut term = Terminal::new(80, 24);

        // Report window position in pixels (CSI 13 t)
        term.process(b"\x1b[13t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[3;0;0t");
    }

    #[test]
    fn test_xtwinops_report_screen_size_chars() {
        let mut term = Terminal::new(80, 24);

        // Report screen size in characters (CSI 19 t)
        term.process(b"\x1b[19t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[9;24;80t");
    }

    #[test]
    fn test_xtwinops_report_text_area_size_chars_still_works() {
        let mut term = Terminal::new(80, 24);

        // Report text area size in characters (CSI 18 t) - pre-existing behavior
        term.process(b"\x1b[18t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[8;24;80t");
    }

    #[test]
    fn test_xtwinops_report_window_state_iconified() {
        let mut term = Terminal::new(80, 24);

        term.set_window_iconified(true);
        term.process(b"\x1b[11t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[2t");
    }

    #[test]
    fn test_xtwinops_report_window_state_toggle_back_to_non_iconified() {
        let mut term = Terminal::new(80, 24);

        term.set_window_iconified(true);
        term.set_window_iconified(false);
        term.process(b"\x1b[11t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[1t");
    }

    #[test]
    fn test_xtwinops_report_window_position_host_supplied() {
        let mut term = Terminal::new(80, 24);

        term.set_window_position(100, 50);
        term.process(b"\x1b[13t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[3;100;50t");
    }

    #[test]
    fn test_xtwinops_report_window_position_text_area_subform_uses_host_value() {
        let mut term = Terminal::new(80, 24);

        term.set_window_position(200, 75);
        // CSI 13 ; 2 t - text-area-position sub-form; the second param is
        // ignored and the reply is identical to the plain CSI 13 t form.
        term.process(b"\x1b[13;2t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[3;200;75t");
    }

    #[test]
    fn test_xtwinops_report_window_position_negative_clamped_to_zero() {
        let mut term = Terminal::new(80, 24);

        term.set_window_position(-10, -20);
        term.process(b"\x1b[13t");
        let response = term.drain_responses();
        assert_eq!(response, b"\x1b[3;0;0t");
    }

    #[test]
    fn test_xtwinops_window_position_and_iconified_getters_default() {
        let term = Terminal::new(80, 24);

        assert_eq!(term.window_position(), (0, 0));
        assert!(!term.window_iconified());
    }

    #[test]
    fn test_xtwinops_window_position_and_iconified_getters_reflect_host_values() {
        let mut term = Terminal::new(80, 24);

        term.set_window_position(30, 40);
        term.set_window_iconified(true);

        assert_eq!(term.window_position(), (30, 40));
        assert!(term.window_iconified());
    }

    #[test]
    fn test_xtwinops_manipulation_ops_are_noop() {
        let mut term = Terminal::new(80, 24);

        // Raise window to front (CSI 5 t) - no window to act on, no response
        term.process(b"\x1b[5t");
        assert!(!term.has_pending_responses());
        let response = term.drain_responses();
        assert!(response.is_empty());
    }
}
