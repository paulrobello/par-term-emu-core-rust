//! Cell painting: a pane's live/scrollback grid into its content view, and the modal overlay.

use super::cell_borders::BorderRef;
use super::hyperlinks::LinkRef;
use super::underline::Underline;
use super::{PaneRect, PaneRenderer};
use crate::mux::attach::tabs::force_width;
use par_term_emu_core::cell::{Cell, CellFlags};
use par_term_emu_core::color::{Color as CoreColor, NamedColor};
use par_term_emu_core::grapheme::is_wide_grapheme;
use par_term_emu_core::terminal::Terminal;
use ratatui::buffer::{Cell as RtCell, CellDiffOption};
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

/// A colour a pane names, with the palette entry its program set (OSC 4)
/// written out: the host's palette does not hold it.
pub(super) fn program_color(color: CoreColor, term: &Terminal) -> RtColor {
    let mapped = map_color(color);
    let RtColor::Indexed(index) = mapped else {
        return mapped;
    };
    term.program_palette()
        .get(&index)
        .map_or(mapped, |&(r, g, b)| RtColor::Rgb(r, g, b))
}

/// A pane cell's foreground: the default takes the program's (OSC 10),
/// else `text` when one is in force. The default marker follows no palette
/// entry.
pub(super) fn pane_fg(color: CoreColor, term: &Terminal, text: Option<RtColor>) -> RtColor {
    let marker = CoreColor::Named(NamedColor::White);
    if color != marker {
        return program_color(color, term);
    }
    match (term.default_fg(), text) {
        (set, _) if set != marker => map_color(set),
        (_, Some(text)) => text,
        _ => map_color(marker),
    }
}

/// A pane cell's background, `None` for the fill under it: the default
/// takes the program's (OSC 11), else `theme`.
pub(super) fn pane_bg(
    color: CoreColor,
    term: &Terminal,
    theme: Option<RtColor>,
) -> Option<RtColor> {
    let marker = CoreColor::Named(NamedColor::Black);
    if color != marker {
        return Some(program_color(color, term));
    }
    let set = term.default_bg();
    if set == marker {
        theme
    } else {
        Some(map_color(set))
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

/// Put a pane cell's character into the frame `cell` and give it the core's
/// width: the frame diff indexes past its buffer on a symbol it measures
/// wider than the columns there are. `right_fits` says whether the right
/// half of a wide character has a column; without one the cell is blank.
pub(super) fn set_pane_symbol(cell: &mut RtCell, core: &Cell, right_fits: bool) {
    let width = if core.width() == 2 { 2 } else { 1 };
    if width == 2 && !right_fits {
        cell.set_symbol(" ");
        force_width(cell, 1);
        return;
    }
    if core.has_combining_chars() {
        let cluster = core.get_grapheme();
        // A wide cluster the core had no room to widen: the host would
        // draw two columns, so only its base is painted.
        if width == 1 && is_wide_grapheme(&cluster) {
            cell.set_char(core.base_char());
        } else {
            cell.set_symbol(&cluster);
        }
    } else {
        cell.set_char(core.base_char());
    }
    force_width(cell, width);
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
        let scrollback_len = emulator.history_len();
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
        let blank = Cell::default();
        for row in 0..max_rows {
            // View row r is absolute line len - S + r: the history first
            // (the selection's coordinate), then the screen.
            let abs_line = scrollback_len.saturating_sub(scroll) + usize::from(row);
            let Some((line, ids_live)) = emulator.view_line(abs_line) else {
                continue;
            };
            // Past a frozen row's end (the pane grew under copy mode) the
            // cells are blank.
            for col in 0..max_cols {
                let core_cell = line.get(usize::from(col)).unwrap_or(&blank);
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
                        id: if ids_live { core_cell.border_id() } else { 0 },
                    },
                );
                // The wide base already marked this spacer skip; painting
                // it would clear the mark (reset() clears diff_option).
                if core_cell.flags().wide_char_spacer() {
                    continue;
                }
                if let Some(id) = core_cell.flags().hyperlink_id.filter(|_| ids_live) {
                    self.frames.set_link(
                        x,
                        y,
                        LinkRef {
                            pane: rect.pane,
                            id: id.get(),
                        },
                    );
                }
                self.frames
                    .set_underline(x, y, Underline::of(core_cell, emulator.terminal()));
                let cell = &mut self.frames.buffer[(x, y)];
                cell.reset();
                if let Some(bg) = self.bg {
                    cell.set_bg(bg);
                }
                let right_fits = col + 1 < max_cols;
                set_pane_symbol(cell, core_cell, right_fits);
                cell.set_fg(pane_fg(core_cell.fg(), emulator.terminal(), self.text));
                // Blank-cell background semantics: the core grid marks
                // unwritten cells bg-black. A blank carries the program's
                // or the probed theme bg, and terminal-default when there
                // is neither — palette black is never painted for blank
                // cells.
                if let Some(bg) = pane_bg(core_cell.bg(), emulator.terminal(), self.bg) {
                    cell.set_bg(bg);
                }
                cell.set_style(map_flags(core_cell.flags()));
                // The selection reverses its cells — whole lines in
                // scroll mode, the drag's span for a mouse selection,
                // the column slice for copy mode's block.
                // A wide character is one cell here: either of its
                // columns takes it.
                let at = usize::from(col);
                let right = (core_cell.width() == 2).then_some(at + 1);
                if let Some(selection) = self.selection {
                    if std::iter::once(at)
                        .chain(right)
                        .any(|c| selection.covers(rect.pane, abs_line, c))
                    {
                        let style = cell.style().add_modifier(RtModifier::REVERSED);
                        cell.set_style(style);
                    }
                }
                // Copy mode's cursor cell paints reversed (the mode's
                // own cursor; the host cursor is hidden while it is up).
                if let Some((pane, line, cursor_col)) = self.copy_cursor {
                    if pane == rect.pane
                        && line == abs_line
                        && (cursor_col == at || Some(cursor_col) == right)
                    {
                        let style = cell.style().add_modifier(RtModifier::REVERSED);
                        cell.set_style(style);
                    }
                }
                // A double-width base marks its right-hand spacer skip so
                // the diff's flush never draws into it.
                if core_cell.width() == 2 && right_fits {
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
