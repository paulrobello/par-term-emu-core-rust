//! Cell painting: a pane's live/scrollback grid into its content view, and the modal overlay.

use super::cell_borders::BorderRef;
use super::hyperlinks::LinkRef;
use super::{PaneRect, PaneRenderer};
use par_term_emu_core::cell::CellFlags;
use par_term_emu_core::color::{Color as CoreColor, NamedColor};
use ratatui::buffer::CellDiffOption;
use ratatui::style::{Color as RtColor, Modifier as RtModifier, Style as RtStyle};

pub(super) fn map_color(color: CoreColor) -> RtColor {
    match color {
        CoreColor::Named(named) => RtColor::Indexed(match named {
            NamedColor::Black => 0,
            NamedColor::Red => 1,
            NamedColor::Green => 2,
            NamedColor::Yellow => 3,
            NamedColor::Blue => 4,
            NamedColor::Magenta => 5,
            NamedColor::Cyan => 6,
            NamedColor::White => 7,
            NamedColor::BrightBlack => 8,
            NamedColor::BrightRed => 9,
            NamedColor::BrightGreen => 10,
            NamedColor::BrightYellow => 11,
            NamedColor::BrightBlue => 12,
            NamedColor::BrightMagenta => 13,
            NamedColor::BrightCyan => 14,
            NamedColor::BrightWhite => 15,
        }),
        CoreColor::Indexed(i) => RtColor::Indexed(i),
        CoreColor::Rgb(r, g, b) => RtColor::Rgb(r, g, b),
    }
}

/// A pane cell's foreground: the default takes `text` when one is in force.
pub(super) fn pane_fg(color: CoreColor, text: Option<RtColor>) -> RtColor {
    match (color, text) {
        (CoreColor::Named(NamedColor::White), Some(text)) => text,
        _ => map_color(color),
    }
}

pub(super) fn map_flags(flags: &CellFlags) -> RtStyle {
    let mut modifiers = RtModifier::empty();
    if flags.bold() {
        modifiers |= RtModifier::BOLD;
    }
    if flags.dim() {
        modifiers |= RtModifier::DIM;
    }
    if flags.italic() {
        modifiers |= RtModifier::ITALIC;
    }
    if flags.underline() {
        modifiers |= RtModifier::UNDERLINED;
    }
    if flags.blink() {
        modifiers |= RtModifier::SLOW_BLINK;
    }
    if flags.reverse() {
        modifiers |= RtModifier::REVERSED;
    }
    if flags.hidden() {
        modifiers |= RtModifier::HIDDEN;
    }
    if flags.strikethrough() {
        modifiers |= RtModifier::CROSSED_OUT;
    }
    RtStyle::default().add_modifier(modifiers)
}

impl PaneRenderer {
    /// Copy one pane's visible grid into the buffer at its rect. A pane
    /// scrolled client-side (the wheel path) paints its scrollback: with
    /// offset S, the view shifts up S lines — the rect's TOP S rows show
    /// the newest S scrollback lines (logical index oldest-first:
    /// `len - S + row`), and live grid row `row - S` fills below. The
    /// emulator's grid is the rect's size, so the index math stays exact.
    pub(super) fn paint_pane(&mut self, rect: &PaneRect) {
        let Some(emulator) = self.emulators.get(&rect.pane) else {
            return;
        };
        // The content paints into the content view: inside the border
        // ring when the per-pane-border option is on (the grid's outer
        // columns/rows are cropped — the daemon's pane is the full rect;
        // the border overlays its perimeter), inside the gap band, and
        // beside the reserved gutter column.
        let (inset_x, inset_y, view_w, view_h) = self.content_view(rect);
        let grid = emulator.terminal().active_grid();
        let scroll = emulator.scroll_offset();
        let scrollback_len = grid.scrollback_len() as isize;
        // Clamped to the frame: a layout broadcast racing a host shrink
        // (or a test fixture) can carry rects past the buffer's edge,
        // and painting would panic on the index.
        let max_rows = view_h.min(grid.rows() as u16).min(
            self.frames
                .height
                .saturating_sub(rect.y.saturating_add(inset_y)),
        );
        // The clamp counts the side panel's offset: a layout broadcast
        // racing the toggle still carries full-width rects, and painting
        // them offset would run past the buffer's right edge.
        let max_cols = view_w.min(grid.cols() as u16).min(
            self.frames
                .width
                .saturating_sub(rect.x + self.geometry.sidebar_w + inset_x),
        );
        let mut grapheme = String::new();
        for row in 0..max_rows {
            // View row r: live grid row r - S when r >= S; otherwise the
            // scrollback line S_len - S + r (newest history first).
            let scrollback_row: isize = scrollback_len - scroll as isize + row as isize;
            let in_history = (row as usize) < scroll;
            // The painted cell's ABSOLUTE line (the selection's
            // coordinate): scrollback lines first, then live rows.
            let abs_line = if in_history {
                scrollback_row.max(0) as usize
            } else {
                scrollback_len.max(0) as usize + (row as usize - scroll)
            };
            let line = if in_history {
                grid.scrollback_line(abs_line)
            } else {
                grid.row(row as usize - scroll)
            };
            let Some(line) = line else { continue };
            for (col, core_cell) in line.iter().take(usize::from(max_cols)).enumerate() {
                let col = col as u16;
                let (x, y) = (
                    rect.x + self.geometry.sidebar_w + inset_x + col,
                    rect.y + inset_y + row,
                );
                // Recorded before the spacer skip: a wide glyph's pen is
                // derived from both of its cells.
                self.frames.set_border(
                    x,
                    y,
                    BorderRef {
                        pane: rect.pane,
                        id: core_cell.border_id(),
                    },
                );
                // The wide base already marked this spacer skip; painting
                // it would clear the mark (reset() clears diff_option).
                if core_cell.flags().wide_char_spacer() {
                    continue;
                }
                if let Some(id) = core_cell.flags().hyperlink_id {
                    self.frames.set_link(
                        x,
                        y,
                        LinkRef {
                            pane: rect.pane,
                            id: id.get(),
                        },
                    );
                }
                let cell = &mut self.frames.buffer[(x, y)];
                cell.reset();
                if let Some(bg) = self.bg {
                    cell.set_bg(bg);
                }
                if core_cell.has_combining_chars() {
                    grapheme.clear();
                    core_cell.push_grapheme(&mut grapheme);
                    cell.set_symbol(&grapheme);
                } else {
                    cell.set_char(core_cell.base_char());
                }
                cell.set_fg(pane_fg(core_cell.fg(), self.text));
                // Blank-cell background semantics: the core grid marks
                // unwritten cells bg-black. A blank carries the probed
                // theme bg when the probe succeeded (the frame fill rule)
                // and terminal-default when it failed — palette black is
                // never painted for blank cells.
                if matches!(core_cell.bg(), CoreColor::Named(NamedColor::Black)) {
                    if let Some(bg) = self.bg {
                        cell.set_bg(bg);
                    }
                } else {
                    cell.set_bg(map_color(core_cell.bg()));
                }
                cell.set_style(map_flags(core_cell.flags()));
                // The selection reverses its cells — whole lines in
                // scroll mode, the drag's span for a mouse selection,
                // the column slice for copy mode's block.
                if let Some(selection) = self.selection {
                    if selection.covers(rect.pane, abs_line, usize::from(col)) {
                        let style = cell.style().add_modifier(RtModifier::REVERSED);
                        cell.set_style(style);
                    }
                }
                // Copy mode's cursor cell paints reversed (the mode's
                // own cursor; the host cursor is hidden while it is up).
                if let Some((pane, line, cursor_col)) = self.copy_cursor {
                    if pane == rect.pane && line == abs_line && cursor_col == usize::from(col) {
                        let style = cell.style().add_modifier(RtModifier::REVERSED);
                        cell.set_style(style);
                    }
                }
                // A double-width base marks its right-hand spacer skip so
                // the diff's flush never draws into it.
                if core_cell.width() == 2 && col + 1 < view_w && x + 1 < self.frames.width {
                    self.frames.buffer[(x + 1, y)].set_diff_option(CellDiffOption::Skip);
                }
            }
        }
        // The reserved gutter column (config `scrollbar-gutter`): theme-bg
        // fill, with a minimal position indicator while the pane's client
        // scroll offset is > 0 — one `▐` at the view top's proportional
        // depth into the history, in the scrollbar thumb style: a
        // configured `scrollbar-thumb-color` plain, else the accent dim.
        // Without a reserved gutter nothing paints: view_w is not
        // narrowed, so the column right of the content sits outside the
        // rect — a neighbor's first content column, blanked full-height —
        // and the cue must not occlude content the pane does not own.
        if self.scrollbar_gutter && view_h > 0 {
            let thumb = self.scrollbar_thumb_style(false);
            let gx = rect.x + self.geometry.sidebar_w + inset_x + view_w;
            if gx < self.frames.width {
                let indicator_row = (scroll.min(u16::MAX as usize) as u32 * u32::from(view_h))
                    / (scroll.min(u16::MAX as usize) as u32 + u32::from(view_h));
                for gy in 0..view_h {
                    let y = rect.y + inset_y + gy;
                    if y >= self.frames.height {
                        break;
                    }
                    let cell = self.frames.chrome_cell(gx, y);
                    cell.reset();
                    if let Some(bg) = self.bg {
                        cell.set_bg(bg);
                    }
                    if scroll > 0 && u32::from(gy) == indicator_row {
                        cell.set_symbol("\u{2590}");
                        cell.set_style(thumb);
                    }
                }
            }
        }
    }

    /// Fill the content area past the window's extent with dim `.` cells
    /// (tmux's padding): the daemon sizes a window to its smallest viewer,
    /// so a larger client shows the window in its top-left corner and the
    /// rest marks where the other client's screen ends.
    pub(super) fn paint_window_padding(&mut self) {
        let window_w = self.layout.iter().map(|r| r.x + r.width).max().unwrap_or(0);
        let window_h = self
            .layout
            .iter()
            .map(|r| r.y + r.height)
            .max()
            .unwrap_or(0);
        let content = self.geometry.content_rect();
        if self.layout.is_empty() || (window_w >= content.width && window_h >= content.height) {
            return;
        }
        let mut style = RtStyle::default().add_modifier(ratatui::style::Modifier::DIM);
        if let Some(bg) = self.bg {
            style = style.bg(bg);
        }
        if let Some(text) = self.text {
            style = style.fg(text);
        }
        for row in 0..content.height {
            for col in 0..content.width {
                if col < window_w && row < window_h {
                    continue;
                }
                let (x, y) = self.geometry.content_to_frame(col, row);
                if x >= self.frames.width || y >= self.frames.height {
                    continue;
                }
                let cell = &mut self.frames.buffer[(x, y)];
                cell.reset();
                cell.set_symbol(".");
                cell.set_style(style);
            }
        }
    }
}
