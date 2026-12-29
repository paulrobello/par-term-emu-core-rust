//! Erase-related CSI sequence handling
//!
//! Capability boundary (ARC-002): the handlers take the active grid, the
//! erase pen (the SGR pen's `bg`, for BCE, and its border id), and — for ED
//! 2/3 — the graphics store and event broker, not `&mut Terminal`.

use super::window::RectArea;
use crate::cell::PackedColor;
use crate::color::Color;
use crate::debug;
use crate::graphics::GraphicsStore;
use crate::graphics::PlacementBuffer;
use crate::grid::Grid;
use crate::terminal::{EventBroker, TerminalModes};
use vte::Params;

/// ED (`CSI J`), EL (`CSI K`), and ECH (`CSI X`); `cursor` is `(col, row)`.
/// Erased cells take `bg` and `border_id`.
// The capability boundary hands each collaborator in separately (ARC-002).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_csi_erase(
    grid: &mut Grid,
    graphics_store: &mut GraphicsStore,
    events: &mut EventBroker,
    bg: Color,
    border_id: u32,
    cursor: (usize, usize),
    action: char,
    params: &Params,
) {
    let (cursor_col, cursor_row) = cursor;
    match action {
        'J' => {
            // Erase in display (ED) — BCE: fill with current SGR background
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(0);
            match n {
                0 => {
                    grid.clear_screen_below_with_pen(cursor_col, cursor_row, bg, border_id);
                }
                1 => {
                    grid.clear_screen_above_with_pen(cursor_col, cursor_row, bg, border_id);
                }
                2 => {
                    grid.clear_with_pen(bg, border_id);
                    erase_screen_graphics(graphics_store);
                    events.push(crate::terminal::TerminalEvent::ScreenCleared {
                        include_scrollback: false,
                    });
                    debug::log(
                        debug::DebugLevel::Debug,
                        "CLEAR",
                        "Cleared screen and graphics (ED 2)",
                    );
                }
                3 => {
                    // The saved lines and their images only, as in xterm and
                    // tmux. The alternate screen has none, and the primary's
                    // are not its to erase.
                    grid.clear_scrollback();
                    if graphics_store.active_buffer() == PlacementBuffer::Primary {
                        graphics_store.clear_scrollback_graphics();
                        events.push(crate::terminal::TerminalEvent::ScreenCleared {
                            include_scrollback: true,
                        });
                    }
                    debug::log(
                        debug::DebugLevel::Debug,
                        "CLEAR",
                        "Cleared scrollback and its graphics (ED 3)",
                    );
                }
                _ => {}
            }
        }
        'K' => {
            // Erase in line (EL) — BCE: fill with current SGR background
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(0);
            match n {
                0 => {
                    grid.clear_line_right_with_pen(cursor_col, cursor_row, bg, border_id);
                }
                1 => {
                    grid.clear_line_left_with_pen(cursor_col, cursor_row, bg, border_id);
                }
                2 => {
                    grid.clear_row_with_pen(cursor_row, bg, border_id);
                }
                _ => {}
            }
        }
        'X' => {
            // Erase characters (ECH) — BCE: fill with current SGR background
            let n = params
                .iter()
                .next()
                .and_then(|p| p.first())
                .copied()
                .unwrap_or(1) as usize;
            let n = if n == 0 { 1 } else { n };
            grid.erase_characters_with_pen(cursor_col, cursor_row, n, bg, border_id);
        }
        _ => {}
    }
}

/// The images a whole-screen erase removes: those of the screen in use,
/// and from the primary screen those in its scrollback too.
fn erase_screen_graphics(graphics_store: &mut GraphicsStore) {
    let screen = graphics_store.active_buffer();
    graphics_store.clear_buffer(screen);
    if screen == PlacementBuffer::Primary {
        graphics_store.clear_scrollback_graphics();
    }
}

/// DECSED (`CSI ? Ps J`) and DECSEL (`CSI ? Ps K`): the ED and EL ranges
/// over the cells that are not DECSCA-protected; `cursor` is `(col, row)`.
// The capability boundary hands each collaborator in separately (ARC-002).
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_csi_selective_erase(
    grid: &mut Grid,
    graphics_store: &mut GraphicsStore,
    events: &mut EventBroker,
    bg: Color,
    border_id: u32,
    cursor: (usize, usize),
    action: char,
    params: &Params,
) {
    let (cursor_col, cursor_row) = cursor;
    let n = params
        .iter()
        .next()
        .and_then(|p| p.first())
        .copied()
        .unwrap_or(0);
    match (action, n) {
        ('J', 0) => {
            grid.selective_clear_screen_below_with_pen(cursor_col, cursor_row, bg, border_id)
        }
        ('J', 1) => {
            grid.selective_clear_screen_above_with_pen(cursor_col, cursor_row, bg, border_id)
        }
        ('J', 2) => {
            grid.selective_clear_with_pen(bg, border_id);
            erase_screen_graphics(graphics_store);
            events.push(crate::terminal::TerminalEvent::ScreenCleared {
                include_scrollback: false,
            });
            debug::log(
                debug::DebugLevel::Debug,
                "CLEAR",
                "Selective-cleared screen and graphics (DECSED 2)",
            );
        }
        // DECSED 3 is ED 3: the saved lines go, protected cells or not.
        ('J', 3) => handle_csi_erase(
            grid,
            graphics_store,
            events,
            bg,
            border_id,
            cursor,
            'J',
            params,
        ),
        ('K', 0) => grid.selective_clear_line_right_with_pen(cursor_col, cursor_row, bg, border_id),
        ('K', 1) => grid.selective_clear_line_left_with_pen(cursor_col, cursor_row, bg, border_id),
        ('K', 2) => grid.selective_clear_row_with_pen(cursor_row, bg, border_id),
        _ => {}
    }
}

/// DECSCA - Select Character Protection Attribute
/// CSI Ps " q
/// Ps = 0 or 2: disable protection, Ps = 1: enable protection
pub(crate) fn handle_decsca(modes: &mut TerminalModes, params: &Params) {
    let ps = params
        .iter()
        .next()
        .and_then(|p| p.first())
        .copied()
        .unwrap_or(0);
    match ps {
        1 => {
            modes.char_protected = true;
            debug::log(debug::DebugLevel::Debug, "DECSCA", "Protection enabled");
        }
        0 | 2 => {
            modes.char_protected = false;
            debug::log(debug::DebugLevel::Debug, "DECSCA", "Protection disabled");
        }
        _ => {}
    }
}

/// DECSERA - Selective Erase Rectangular Area
/// CSI Pt ; Pl ; Pb ; Pr $ {
/// Erases characters in the specified rectangle that are NOT protected (guarded)
pub(super) fn handle_decsera(
    grid: &mut Grid,
    area: RectArea,
    bg: Color,
    border_id: u32,
    params: &Params,
) {
    let params_vec: Vec<u16> = params
        .iter()
        .flat_map(|subparams| subparams.iter().copied())
        .collect();

    let [top, left, bottom, right] = area.bounds(&params_vec, 0);

    // An empty or off-grid rectangle (left/top beyond the grid, or inverted
    // bounds) erases nothing; the pair-edge pass below indexes `cells[left]`.
    if top > bottom || left > right {
        return;
    }

    // First pass: collect which cells to erase (unprotected only)
    let mut to_erase: Vec<(usize, usize)> = Vec::new();
    for row in top..=bottom {
        if let Some(cells) = grid.row(row) {
            for (col, cell) in cells.iter().enumerate().take(right + 1).skip(left) {
                if !cell.flags.guarded() {
                    to_erase.push((col, row));
                }
            }
        }
    }
    // Second pass: erase the collected cells with BCE and the border pen
    for (col, row) in to_erase {
        if let Some(cells) = grid.row_mut(row) {
            cells[col].reset();
            cells[col].bg = PackedColor::pack(bg);
            cells[col].border_id = border_id;
        }
    }

    // Pair edges: erasing an unprotected half of a wide pair orphans its
    // partner just outside the rectangle; blank that partner when it is
    // unprotected too (a protected half stays, selective-erase semantics).
    let packed = PackedColor::pack(bg);
    for row in top..=bottom {
        if let Some(cells) = grid.row_mut(row) {
            if left > 0
                && cells[left - 1].flags.wide_char()
                && !cells[left - 1].flags.guarded()
                && !cells[left].flags.wide_char_spacer()
            {
                cells[left - 1].reset();
                cells[left - 1].bg = packed;
                cells[left - 1].border_id = border_id;
            }
            if right + 1 < cells.len()
                && cells[right + 1].flags.wide_char_spacer()
                && !cells[right + 1].flags.guarded()
                && !cells[right].flags.wide_char()
            {
                cells[right + 1].reset();
                cells[right + 1].bg = packed;
                cells[right + 1].border_id = border_id;
            }
        }
        // As selective ED does, protected cells or not.
        grid.end_replaced_wraps(row, left, right);
    }

    crate::debug_log!(
        "DECSERA",
        "Selective erase rect ({},{}) to ({},{})",
        left,
        top,
        right,
        bottom
    );
}
