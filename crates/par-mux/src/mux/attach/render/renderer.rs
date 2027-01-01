//! The pane renderer's state: layout, focus, emulators, titles, scroll, display
//! options, and the frame orchestrator.

use super::cell_borders::{symbol_width, CellBorder};
use super::emulator::Reflow;
use super::row_text::RowText;
use super::selection::shift_line;
use super::{DividerHit, Glyphs, PaneChrome, PaneEmulator, PaneRect, PaneRenderer};
use par_term_emu_core::terminal::Terminal;
use ratatui::buffer::Cell as RtCell;
use ratatui::style::Color as RtColor;
use std::collections::HashMap;

pub(super) use super::{pane_chrome::*, sink::*};
// Reached only by the render tests (`map_color`).
#[cfg(test)]
pub(super) use super::paint::*;

/// Whether `rect` has a neighbour to its right and one below: the panes of a
/// layout tile the window, so any edge short of the layout's extent does.
fn neighbours(rect: &PaneRect, layout: &[PaneRect]) -> (bool, bool) {
    (
        layout.iter().any(|r| r.x + r.width > rect.x + rect.width),
        layout.iter().any(|r| r.y + r.height > rect.y + rect.height),
    )
}

/// Every display option a [`PaneRenderer`] paints with, as one value.
/// The session owns the configured value and [`PaneRenderer::with_options`]
/// applies it whole. Host resizes, sidebar refits, and window re-seeds
/// re-fit the live renderer in place ([`PaneRenderer::resize`]), so no
/// option is re-applied per site.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RenderOptions {
    /// The host background fill (the OSC 11 probe; `None` = terminal
    /// default).
    pub bg: Option<RtColor>,
    /// The divider/border glyph set (config `border-lines`).
    pub glyphs: Glyphs,
    /// Per-pane border boxes (config `pane-borders`).
    pub pane_borders: bool,
    /// The pane title embedded in its top border (config
    /// `show-label-in-border`).
    pub show_label_in_border: bool,
    /// Theme-bg gap bands per pane side (config `pane-gaps`).
    pub pane_gaps: u16,
    /// A reserved right-edge gutter column (config `scrollbar-gutter`).
    pub scrollbar_gutter: bool,
    /// The side panel's width. In the session's stored value this is
    /// the CONFIGURED width (config `sidebar-width`); the session's
    /// effective options zero it while the panel is hidden, and the
    /// renderer paints exactly what it is given.
    pub sidebar_width: u16,
    /// The focused border color (config `border-active-color`; `None`
    /// = the bright-cyan built-in).
    pub border_active: Option<RtColor>,
    /// The unfocused border color (config `border-color`; `None` = the
    /// dim built-in).
    pub border_plain: Option<RtColor>,
    /// The scrollbar thumb color (config `scrollbar-thumb-color`; `None`
    /// = the accent in force, dim).
    pub scrollbar_thumb: Option<RtColor>,
}

impl Default for RenderOptions {
    /// The chrome-free baseline a session renders with before its config
    /// applies: unicode dividers, no borders or labels, a 20-column side
    /// panel when shown, built-in colors. NOT the configured defaults:
    /// those live once in `Chords::with_defaults` (boxes glyphs, labels
    /// on) and reach the session through `render_session_inner`.
    fn default() -> Self {
        Self {
            bg: None,
            glyphs: Glyphs::Unicode,
            pane_borders: false,
            show_label_in_border: false,
            pane_gaps: 0,
            scrollbar_gutter: false,
            sidebar_width: 20,
            border_active: None,
            border_plain: None,
            scrollbar_thumb: None,
        }
    }
}

impl PaneRenderer {
    /// A renderer over a `width` x `height` window with no layout yet,
    /// default display options, and no side panel.
    pub fn new(width: u16, height: u16, glyphs: Glyphs) -> Self {
        Self::with_options(
            width,
            height,
            &RenderOptions {
                glyphs,
                sidebar_width: 0,
                ..RenderOptions::default()
            },
        )
    }

    /// A renderer over a `width` x `height` window with no layout yet,
    /// painting with `options` (its `sidebar_width` taken as the
    /// effective panel width).
    pub(crate) fn with_options(width: u16, height: u16, options: &RenderOptions) -> Self {
        Self {
            emulators: HashMap::new(),
            layout: Vec::new(),
            focused: None,
            // A session overrides this with its own (`set_geometry`).
            geometry: super::geometry::FrameGeometry::standalone(
                width,
                height,
                options.sidebar_width,
            ),
            sidebar_sections: None,
            sidebar_split: crate::mux::attach::panels::SIDEBAR_SPLIT_DEFAULT,
            agents_sort: crate::mux::attach::panels::AgentSortMode::default(),
            sidebar_collapsed: false,
            sidebar_scroll: crate::mux::attach::panels::SidebarScroll::default(),
            sidebar_active: crate::mux::attach::panels::SidebarActiveRow::default(),
            user_titles: HashMap::new(),
            pane_colors: HashMap::new(),
            glyphs: options.glyphs,
            bg: options.bg,
            text: None,
            drag_divider: None,
            overlay: None,
            overlay_anchor: None,
            toast: None,
            tab_tooltip: None,
            popup: None,
            selection: None,
            copy_cursor: None,
            overlay_highlights: Vec::new(),
            pane_borders: options.pane_borders,
            show_label_in_border: options.show_label_in_border,
            pane_gaps: options.pane_gaps,
            scrollbar_gutter: options.scrollbar_gutter,
            reserved_chrome: false,
            frames: super::frame::FrameBuffers::new(width, height),
            border_active: options.border_active,
            border_plain: options.border_plain,
            scrollbar_thumb: options.scrollbar_thumb,
            palette: None,
            cell_px: (10, 20),
            daemon_cell_px: None,
            emit_borders: false,
            previous_emit_borders: false,
        }
    }

    /// The display options this renderer currently paints with (the
    /// sidebar width is the effective one).
    #[cfg(test)]
    pub(crate) fn options(&self) -> RenderOptions {
        RenderOptions {
            bg: self.bg,
            glyphs: self.glyphs,
            pane_borders: self.pane_borders,
            show_label_in_border: self.show_label_in_border,
            pane_gaps: self.pane_gaps,
            scrollbar_gutter: self.scrollbar_gutter,
            sidebar_width: self.geometry.sidebar_w,
            border_active: self.border_active,
            border_plain: self.border_plain,
            scrollbar_thumb: self.scrollbar_thumb,
        }
    }

    /// Set the border colors from the resolved config (`#rrggbb` hex;
    /// `None` keeps the built-ins). A change dirties the frame.
    pub fn set_border_colors(&mut self, active: Option<RtColor>, plain: Option<RtColor>) {
        if self.border_active != active || self.border_plain != plain {
            self.border_active = active;
            self.border_plain = plain;
            self.frames.dirty = true;
        }
    }

    /// Set or clear one pane's own border color (`select-pane -b`). A
    /// change dirties the frame.
    pub(crate) fn set_pane_color(&mut self, pane: u32, color: Option<RtColor>) {
        let changed = match color {
            Some(color) => self.pane_colors.insert(pane, color) != Some(color),
            None => self.pane_colors.remove(&pane).is_some(),
        };
        if changed {
            self.frames.dirty = true;
        }
    }

    /// One pane's own border color, when it has one.
    pub(crate) fn pane_color(&self, pane: u32) -> Option<RtColor> {
        self.pane_colors.get(&pane).copied()
    }

    /// Set the scrollbar thumb color from the resolved config (`#rrggbb`
    /// hex; `None` keeps the default shade). A change dirties the frame.
    pub(crate) fn set_scrollbar_thumb_color(&mut self, color: Option<RtColor>) {
        if self.scrollbar_thumb != color {
            self.scrollbar_thumb = color;
            self.frames.dirty = true;
        }
    }

    /// The style every scrollbar thumb paints in. With no configured
    /// color it is the accent in force at reduced intensity (DIM): a shade
    /// apart from the border, which is the same accent bold. A configured
    /// color paints as it always did, bold where `bold` (the panel
    /// thumbs) and plain in the pane gutter. The default also removes
    /// BOLD: a thumb painted over an overlay's ring inherits that cell's
    /// bold, since `set_style` merges modifiers.
    pub(super) fn scrollbar_thumb_style(&self, bold: bool) -> ratatui::style::Style {
        let color = self.scrollbar_thumb.unwrap_or_else(|| self.accent());
        match self.scrollbar_thumb {
            Some(_) if bold => ratatui::style::Style::default()
                .fg(color)
                .add_modifier(ratatui::style::Modifier::BOLD),
            Some(_) => ratatui::style::Style::default().fg(color),
            None => ratatui::style::Style::default()
                .fg(color)
                .add_modifier(ratatui::style::Modifier::DIM)
                .remove_modifier(ratatui::style::Modifier::BOLD),
        }
    }

    /// Set the color theme's palette (`None` = the built-in look). A
    /// change dirties the frame.
    pub(crate) fn set_palette(&mut self, palette: Option<crate::mux::theme::Palette>) {
        if self.palette != palette {
            self.palette = palette;
            self.frames.dirty = true;
        }
    }

    /// The theme palette in force, if any.
    pub(crate) fn palette(&self) -> Option<crate::mux::theme::Palette> {
        self.palette
    }

    /// The focused and unfocused border colors in force: the explicit
    /// config colors, else the theme's accent / overlay0, else `None`
    /// (the built-in bright-cyan accent and DIM).
    pub(super) fn border_colors(&self) -> (Option<RtColor>, Option<RtColor>) {
        let theme = |pick: fn(&crate::mux::theme::Palette) -> crate::mux::theme::Rgb| {
            self.palette
                .as_ref()
                .map(|p| crate::mux::theme::rt(pick(p)))
        };
        (
            self.border_active.or_else(|| theme(|p| p.accent)),
            self.border_plain.or_else(|| theme(|p| p.overlay0)),
        )
    }

    /// The overlay/indicator accent: the theme's, else bright cyan.
    pub(super) fn accent(&self) -> RtColor {
        self.palette
            .map_or(RtColor::Indexed(14), |p| crate::mux::theme::rt(p.accent))
    }

    /// Set the background the next frame fills every cell with — the
    /// host terminal's resolved background color. `None` (the probe
    /// failed) leaves the fill at the terminal default: bg-fill and
    /// divider cells carry no painted color, so a failed probe can never
    /// mismatch the theme. `Some` paints the probed value — including
    /// black, when the host truly is black.
    pub fn set_background(&mut self, bg: Option<RtColor>) {
        if self.bg != bg {
            self.bg = bg;
            self.frames.dirty = true;
        }
    }

    /// The colour default text takes; `None` = the host's. The core stores
    /// SGR 37 and the default foreground as one value, so both follow it.
    pub(crate) fn set_text(&mut self, text: Option<RtColor>) {
        if self.text != text {
            self.text = text;
            self.frames.dirty = true;
        }
    }

    /// The renderer's resolved background, if the probe reported one.
    pub fn background(&self) -> Option<RtColor> {
        self.bg
    }

    /// The current layout rects (window-relative), in leaf order.
    pub fn layout(&self) -> &[PaneRect] {
        &self.layout
    }

    /// The renderer's full frame extent — the host grid the seed and
    /// `resize_to` derived, strip/status included. `window_size` reports
    /// the pane extent; this is the buffer's own.
    pub fn frame_size(&self) -> (u16, u16) {
        (self.frames.width, self.frames.height)
    }

    /// Re-size the frame to `cols` x `rows` in place (ENH-044): the frame
    /// buffers rebuild at the new extent, while the pane emulators, the
    /// layout, focus, titles, the side panel's sections, any open overlay,
    /// and every display option survive. Emulators are NOT re-fit here:
    /// their size follows the daemon's layout, which the caller installs
    /// next with [`Self::apply_layout`]. An unchanged size is a no-op.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if (cols, rows) == self.frames.size() {
            return;
        }
        self.frames.resize(cols, rows);
        // A divider mark is geometry from the old frame.
        self.drag_divider = None;
    }

    /// Forget the last painted frame so the next frame's diff emits every
    /// cell: the host screen no longer holds that frame (a `repaint_all`
    /// cleared it, or the view switched windows).
    /// `render_frame` swaps the buffers first, so the baseline the next
    /// diff reads is the current `buffer`; both are cleared.
    pub fn invalidate_frame(&mut self) {
        self.frames.invalidate();
    }

    pub(super) fn relays_links(&self) -> bool {
        self.frames.relays_links()
    }

    pub(super) fn set_relay_links(&mut self, on: bool) {
        self.frames.set_relay_links(on);
    }

    /// Drop the clipboard content every pane mirror holds.
    pub(super) fn forget_clipboards(&mut self) {
        for emulator in self.emulators.values_mut() {
            emulator.term.set_clipboard(None);
        }
        if let Some(emulator) = self.popup.as_mut().and_then(|p| p.emulator.as_mut()) {
            emulator.term.set_clipboard(None);
        }
    }

    /// The host's cell size in pixels, as probed (or the default).
    pub(super) fn cell_px(&self) -> (u32, u32) {
        self.cell_px
    }

    /// The window extent the daemon divides: the renderer's full width
    /// less the side panel's strip (the panel is a client-only overlay —
    /// the daemon never learns of it), full height.
    pub fn window_size(&self) -> (u16, u16) {
        (
            self.frames.width.saturating_sub(self.geometry.sidebar_w),
            self.frames.height,
        )
    }

    /// One painted cell of the last frame — the test/introspection read
    /// of what the renderer would flush.
    pub fn cell(&self, x: u16, y: u16) -> Option<&RtCell> {
        if x < self.frames.width && y < self.frames.height {
            Some(&self.frames.buffer[(x, y)])
        } else {
            None
        }
    }

    /// Install a new layout: pane terminals are created for new leaves,
    /// dropped for gone ones, and re-fit to their rect's geometry. A
    /// surviving pane's emulator re-fits at once, and one whose size
    /// changed owes a replay ([`Self::resized_panes`]); a pane new to the
    /// renderer starts empty and the caller replays it too. A focus on a pane that left the layout moves to the
    /// first pane.
    ///
    /// # Panics
    ///
    /// On an empty `layout`: a live window always has at least one pane
    /// (`%layout-change` never fires for an empty one), so an empty list
    /// is a caller contract violation, not a runtime state to degrade
    /// from.
    pub fn apply_layout(&mut self, layout: Vec<PaneRect>) {
        assert!(
            !layout.is_empty(),
            "apply_layout requires at least one pane"
        );
        let new_ids: Vec<u32> = layout.iter().map(|r| r.pane).collect();
        // Drop emulators and titles for panes that left the layout: a
        // title held across a window switch could not see a rename made
        // while the pane was off screen.
        self.emulators.retain(|id, _| new_ids.contains(id));
        self.user_titles.retain(|id, _| new_ids.contains(id));
        // A pane's own border color is dropped with it for the same
        // reason: the next client snapshot of a window that holds it
        // again re-seeds the entry.
        self.pane_colors.retain(|id, _| new_ids.contains(id));
        // Create / re-fit the rest to the pane's PTY grid.
        let cell_px = self.image_cell_px();
        for rect in &layout {
            let (cols, rows) = self.emulator_size(rect, &layout);
            let emulator = self
                .emulators
                .entry(rect.pane)
                .or_insert_with(|| PaneEmulator::with_cell_px(cols, rows, cell_px));
            if emulator.terminal().size() != (usize::from(cols), usize::from(rows)) {
                emulator.resize(cols, rows);
            }
        }
        if !self.focused.is_some_and(|f| new_ids.contains(&f)) {
            self.focused = Some(layout[0].pane);
        }
        self.layout = layout;
        self.frames.dirty = true;
    }

    /// Mark the focused pane (its dividers highlight). A pane the layout
    /// does not contain is ignored.
    pub fn focus(&mut self, pane: u32) {
        if self.layout.iter().any(|r| r.pane == pane) && self.focused != Some(pane) {
            self.focused = Some(pane);
            self.frames.dirty = true;
        }
    }

    /// The focused pane id.
    pub fn focused(&self) -> Option<u32> {
        self.focused
    }

    /// Mark the divider being dragged (orientation + pane ids) or clear
    /// the mark. The dragged divider renders reversed while the drag
    /// lasts.
    pub fn set_drag_divider(&mut self, divider: Option<(bool, u32, u32)>) {
        if self.drag_divider != divider {
            self.drag_divider = divider;
            self.frames.dirty = true;
        }
    }

    /// Swap the divider/border glyph set (the border-cycle chord and
    /// the `border-lines` config): the frame marks dirty so the
    /// dividers and pane boxes repaint at the new glyphs.
    pub(crate) fn set_glyphs(&mut self, glyphs: Glyphs) {
        if self.glyphs != glyphs {
            self.glyphs = glyphs;
            self.frames.dirty = true;
        }
    }

    /// The pane-border display mode (config `pane-borders`): each pane
    /// renders its own complete box with the content inset by the border
    /// cells, replacing the shared-divider look. Default off.
    pub(crate) fn set_pane_borders(&mut self, on: bool) {
        if self.pane_borders != on {
            self.pane_borders = on;
            self.refit_emulators();
        }
    }

    /// The label-in-border display mode (config `show-label-in-border`,
    /// only meaningful with `pane_borders`): each pane's user title
    /// renders embedded in its top border edge. Default off.
    pub(crate) fn set_show_label_in_border(&mut self, on: bool) {
        if self.show_label_in_border != on {
            self.show_label_in_border = on;
            self.frames.dirty = true;
        }
    }

    /// The divider within `tol` cells of window-relative `(x, y)`, if any
    /// — the shared edge of the two rects it separates. Dividers draw on
    /// the left/top pane's last column/row (the daemon's geometry tiles
    /// exactly), so the test measures against that cell line. Under
    /// `pane-borders` each pane paints its own ring, so the divider is
    /// two adjacent border cells (the left/top pane's far edge and the
    /// right/bottom pane's near edge): both are the same drag handle.
    pub fn divider_near(&self, x: u16, y: u16, tol: i32) -> Option<DividerHit> {
        let px = i32::from(x);
        let py = i32::from(y);
        for (i, first) in self.layout.iter().enumerate() {
            for second in self.layout.iter().skip(i + 1) {
                // Order the pair along each axis; only the side-by-side
                // (or stacked) case is a boundary.
                let (l, r) = if first.x <= second.x {
                    (first, second)
                } else {
                    (second, first)
                };
                let (t, b) = if first.y <= second.y {
                    (first, second)
                } else {
                    (second, first)
                };
                if l.x + l.width == r.x && rows_overlap(l, r) {
                    let div = i32::from(r.x) - 1;
                    if self
                        .divider_cells(div, l, r)
                        .iter()
                        .any(|cell| (px - cell).abs() <= tol)
                    {
                        return Some(DividerHit {
                            vertical: true,
                            a: l.pane,
                            b: r.pane,
                        });
                    }
                }
                if t.y + t.height == b.y && cols_overlap(t, b) {
                    let div = i32::from(b.y) - 1;
                    if self
                        .divider_cells(div, t, b)
                        .iter()
                        .any(|cell| (py - cell).abs() <= tol)
                    {
                        return Some(DividerHit {
                            vertical: false,
                            a: t.pane,
                            b: b.pane,
                        });
                    }
                }
            }
        }
        None
    }

    /// The cell lines (columns or rows) that start a drag on the boundary
    /// between `first` and `second`, `div` being the first pane's last
    /// cell line. Under `pane-borders` each pane paints its own ring, so
    /// the boundary is two border lines: the first pane's far ring and
    /// the second pane's near ring, each `pane-gaps` cells inside its
    /// rect. Without rings it is the one shared line.
    fn divider_cells(&self, div: i32, first: &PaneRect, second: &PaneRect) -> Vec<i32> {
        if !self.pane_borders {
            return vec![div];
        }
        let gap = |rect: &PaneRect| {
            let chrome = PaneChrome {
                gap: self.pane_gaps,
                ..PaneChrome::default()
            };
            i32::from(chrome.interior(rect.width, rect.height).0)
        };
        vec![div, div - gap(first), div + 1 + gap(second)]
    }

    /// The rect the pane's chrome and content paint into: the layout
    /// rect inset by the `pane_gaps` band per side (clamped so at least
    /// one cell of edge survives). The band cells keep the frame's
    /// theme-bg fill.
    pub(super) fn display_rect(&self, rect: &PaneRect) -> PaneRect {
        let gaps_only = PaneChrome {
            gap: self.pane_gaps,
            ..PaneChrome::default()
        };
        let (gap, _, width, height) = gaps_only.interior(rect.width, rect.height);
        let (x, y) = self.geometry.content_to_frame(rect.x + gap, rect.y + gap);
        PaneRect {
            x,
            y,
            width,
            height,
            ..*rect
        }
    }

    /// The per-pane chrome this renderer paints (`pane-borders`,
    /// `pane-gaps`, `scrollbar-gutter`) — what the size report declares
    /// (`refresh-client -I`) so the daemon sizes each pane's PTY to the
    /// same interior [`Self::content_view`] paints.
    pub(crate) fn chrome(&self) -> PaneChrome {
        PaneChrome {
            border: self.pane_borders,
            gap: self.pane_gaps,
            gutter: self.scrollbar_gutter,
            // With a ring, a gap or a gutter the line covers no content.
            divider: self.geometry.reserved_dividers
                && !self.pane_borders
                && self.pane_gaps == 0
                && !self.scrollbar_gutter,
        }
    }

    /// The content view of a pane rect: `(inset_x, inset_y, width,
    /// height)`, rect-RELATIVE (the callers add rect.x/rect.y and the
    /// side panel's width themselves) — the gap band inset, then the
    /// interior inside the one-cell border ring when the per-pane-border
    /// option is on (a pane too small to carry a ring keeps its full
    /// rect), narrowed by one more column when the scrollbar gutter is
    /// reserved. A reserved shared divider takes the last column or row of
    /// a pane with a neighbour there. The same
    /// [`PaneChrome::interior_beside`] the daemon's division sizes each
    /// pane's PTY with, so paint, mouse, cursor, and the PTY grid agree on
    /// one interior.
    pub(super) fn content_view(&self, rect: &PaneRect) -> (u16, u16, u16, u16) {
        let (right, below) = neighbours(rect, &self.layout);
        self.chrome()
            .interior_beside(rect.width, rect.height, right, below)
    }

    /// The daemon reserves the declared chrome (it advertised the
    /// `refresh-client` `chrome` feature): each pane's emulator then
    /// mirrors the PTY grid — the rect less the chrome — instead of the
    /// full rect. Re-fits the existing emulators.
    pub(crate) fn set_reserved_chrome(&mut self, on: bool) {
        if self.reserved_chrome != on {
            self.reserved_chrome = on;
            self.refit_emulators();
        }
    }

    /// The daemon reserves shared dividers (it advertised the
    /// `refresh-client` `divider` feature). Re-fits the existing emulators.
    pub(crate) fn set_reserved_dividers(&mut self, on: bool) {
        if self.geometry.reserved_dividers != on {
            self.geometry.reserved_dividers = on;
            self.refit_emulators();
        }
    }

    /// The grid a pane's emulator mirrors: the daemon's PTY size for the
    /// rect — [`PaneChrome::pty_size_beside`] under a reserving daemon, the
    /// full rect otherwise. `layout` is the one that holds `rect`.
    fn emulator_size(&self, rect: &PaneRect, layout: &[PaneRect]) -> (u16, u16) {
        if self.reserved_chrome {
            let (right, below) = neighbours(rect, layout);
            self.chrome()
                .pty_size_beside(rect.width, rect.height, right, below)
        } else {
            (rect.width, rect.height)
        }
    }

    /// The shown panes whose emulators owe a replay for a resize, in
    /// layout order.
    pub(crate) fn resized_panes(&self) -> Vec<u32> {
        self.layout
            .iter()
            .map(|r| r.pane)
            .filter(|p| self.emulators.get(p).is_some_and(PaneEmulator::resized))
            .collect()
    }

    /// A layout the daemon passed through and left again is never
    /// installed, but output produced under it was: mark the panes it
    /// sized differently.
    pub(crate) fn mark_skipped_layout(&mut self, skipped: &[PaneRect]) {
        for rect in skipped {
            let (cols, rows) = self.emulator_size(rect, skipped);
            if let Some(emulator) = self.emulators.get_mut(&rect.pane) {
                if emulator.terminal().size() != (usize::from(cols), usize::from(rows)) {
                    emulator.mark_resized();
                }
            }
        }
    }

    /// Re-fit every emulator to [`Self::emulator_size`] after a chrome
    /// change; unchanged sizes are left alone.
    fn refit_emulators(&mut self) {
        let sizes: Vec<(u32, (u16, u16))> = self
            .layout
            .iter()
            .map(|r| (r.pane, self.emulator_size(r, &self.layout)))
            .collect();
        for (pane, (cols, rows)) in sizes {
            if let Some(emulator) = self.emulators.get_mut(&pane) {
                if emulator.terminal().size() != (usize::from(cols), usize::from(rows)) {
                    emulator.resize(cols, rows);
                }
            }
        }
        self.frames.dirty = true;
    }

    /// The gap-band mode (config `pane-gaps`): every pane's chrome and
    /// content paint into the rect inset per side, leaving theme-bg gap
    /// bands between panes. Default 0.
    pub(crate) fn set_pane_gaps(&mut self, gaps: u16) {
        if self.pane_gaps != gaps {
            self.pane_gaps = gaps;
            self.refit_emulators();
        }
    }

    /// The scrollbar-gutter mode (config `scrollbar-gutter`): a
    /// right-edge gutter column is reserved in every pane rect; it
    /// renders a position indicator while the pane's client scroll
    /// offset is > 0. Default off.
    pub(crate) fn set_scrollbar_gutter(&mut self, on: bool) {
        if self.scrollbar_gutter != on {
            self.scrollbar_gutter = on;
            self.refit_emulators();
        }
    }

    /// Record a pane's effective title (the `pane-title` reply); marks
    /// dirty when it changed so the border label repaints.
    pub(crate) fn set_user_title(&mut self, pane: u32, title: &str) {
        let osc = self.osc_title(pane);
        match self.user_titles.get_mut(&pane) {
            Some((known, seen_osc)) => {
                *seen_osc = osc;
                if known != title {
                    *known = title.to_string();
                    self.frames.dirty = true;
                }
            }
            None => {
                self.user_titles.insert(pane, (title.to_string(), osc));
                self.frames.dirty = true;
            }
        }
    }

    /// Whether a pane's recorded title needs a `pane-title` re-query:
    /// never queried, invalidated by a clearing `%pane-title-changed`, or
    /// the pane set a new OSC title since (the effective title may follow
    /// it).
    pub(crate) fn title_stale(&self, pane: u32) -> bool {
        match self.user_titles.get(&pane) {
            Some((_, seen_osc)) => *seen_osc != self.osc_title(pane),
            None => true,
        }
    }

    /// Forget a pane's recorded title (a `%pane-title-changed` cleared the
    /// user title, so the effective title falls back to an OSC title the
    /// payload lacks), so the next status refresh re-queries it.
    pub(crate) fn invalidate_title(&mut self, pane: u32) {
        self.user_titles.remove(&pane);
    }

    /// The pane emulator's own OSC 0/2 title.
    fn osc_title(&self, pane: u32) -> String {
        self.emulators
            .get(&pane)
            .map(|e| e.terminal().title().to_string())
            .unwrap_or_default()
    }

    /// The pane's border label: the daemon's effective title (user label
    /// first), or the emulator's own OSC title when never queried.
    pub(super) fn border_label(&self, pane: u32) -> String {
        let raw = match self.user_titles.get(&pane) {
            Some((title, _)) => title.clone(),
            None => self
                .emulators
                .get(&pane)
                .map(|e| e.terminal().title().to_string())
                .unwrap_or_default(),
        };
        crate::mux::attach::chrome_safe(&raw).trim().to_string()
    }

    /// Give `pane` a fresh emulator at its current size — a respawned
    /// process starts on a clean grid, and the dead one's frozen screen
    /// must not mix with the replay. The resize reflow mode carries over:
    /// it is the daemon's pane's, and the replay that follows the reset
    /// decides it again. A pane the layout does not hold is ignored.
    pub fn reset_pane(&mut self, pane: u32) {
        let Some(rect) = self.layout.iter().find(|r| r.pane == pane).copied() else {
            return;
        };
        let reflow = self
            .emulators
            .get(&pane)
            .is_some_and(|emulator| emulator.terminal().xterm_resize());
        let (cols, rows) = self.emulator_size(&rect, &self.layout);
        let mut emulator = PaneEmulator::with_cell_px(cols, rows, self.image_cell_px());
        emulator.set_xterm_resize(reflow);
        self.emulators.insert(pane, emulator);
        self.frames.dirty = true;
    }

    /// The keyboard state `pane`'s replay reply named.
    pub(crate) fn set_pane_replay_keyboard(
        &mut self,
        pane: u32,
        keyboard: Option<(u16, u8)>,
        stack: Vec<u16>,
    ) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            emulator.set_replay_keyboard(keyboard, stack);
        }
    }

    /// The main screen's keyboard state `pane`'s replay reply named.
    pub(crate) fn set_pane_replay_hidden_keyboard(
        &mut self,
        pane: u32,
        hidden: Option<(Vec<u16>, u16)>,
    ) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            emulator.set_replay_hidden_keyboard(hidden);
        }
    }

    /// The program colours `pane`'s replay reply named.
    pub(crate) fn set_pane_replay_colors(&mut self, pane: u32, colors: Option<String>) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            emulator.set_replay_colors(colors);
        }
    }

    /// Put `pane`'s emulator on the daemon pane's resize reflow mode
    /// (ENH-045): `on` when the pane's replay reply carried `reflow=1`.
    /// From then on an in-place re-fit moves the emulator's lines the way
    /// the daemon's grid moved, so the pane's next output lands on the
    /// same rows in both (card 01a22d75). A pane the layout does not hold
    /// is ignored; nothing visible changes.
    pub fn set_pane_resize_reflow(&mut self, pane: u32, on: bool) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            emulator.set_xterm_resize(on);
        }
    }

    /// Feed one pane's `%output` (or replay) bytes. A pane the layout
    /// does not contain is dropped — its output is not on screen, and
    /// nothing is lost that the seed will not re-fetch: when the pane
    /// joins (a new pane, a window switch), the install/seed replays it
    /// from the daemon, and the daemon guarantees the captured grid
    /// strictly contains every chunk it broadcast (the PTY reader
    /// invokes the output sink under the terminal write lock —
    /// `MuxPane::detach_output`'s contract, mux/pane/output.rs). Returns the
    /// lines the pane's full history evicted: what absolute line numbers
    /// move down by.
    pub fn feed_output(&mut self, pane: u32, bytes: &[u8]) -> usize {
        match self.emulators.get_mut(&pane) {
            Some(emulator) => {
                let base = emulator.frozen_base().unwrap_or(usize::MAX);
                let evicted = emulator.feed(bytes);
                self.frames.dirty = true;
                if evicted > 0 {
                    if let Some(selection) = &mut self.selection {
                        if selection.pane() == pane {
                            selection.map_lines(|line| shift_line(line, base, evicted));
                        }
                    }
                }
                evicted
            }
            None => 0,
        }
    }

    /// Whether the last feed cleared `pane`'s history.
    /// A selection counts lines from the start of that history, so it goes.
    pub(crate) fn take_history_dropped(&mut self, pane: u32) -> bool {
        let dropped = self
            .emulators
            .get_mut(&pane)
            .is_some_and(|e| e.take_history_dropped());
        if dropped && self.selection.is_some_and(|s| s.pane() == pane) {
            self.selection = None;
        }
        dropped
    }

    /// Whether any fed bytes or layout/focus changes have not been framed
    /// yet. A flood of ten thousand feeds between two frames still yields
    /// exactly one true here.
    pub fn needs_frame(&self) -> bool {
        self.frames.dirty
    }

    /// The pane rect containing window-relative `(x, y)`, else `None`
    /// (dividers belong to no pane).
    pub fn pane_at(&self, x: u16, y: u16) -> Option<&PaneRect> {
        self.layout
            .iter()
            .find(|r| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
    }

    /// The pane's own layout rect, by pane id — the selection drag's
    /// lookup for the pane its press anchored on.
    pub(crate) fn pane_rect(&self, pane: u32) -> Option<PaneRect> {
        self.layout.iter().find(|r| r.pane == pane).copied()
    }

    /// The frame's row count (the pane renderer's grid height — the
    /// sidebar composes against it).
    pub(crate) fn frame_height(&self) -> u16 {
        self.frames.height
    }

    /// A pane's tracked input-mode state (its emulator's terminal), by
    /// pane id — what the input router reads to re-encode keys and decide
    /// mouse ownership. Unknown pane id → `None`.
    pub fn pane_terminal(&self, pane: u32) -> Option<&Terminal> {
        self.emulators.get(&pane).map(|e| e.terminal())
    }

    /// Reset a pane's client-side scroll offset to live (0). Typing
    /// forwards, so the view snaps back to the bottom — and the scroll
    /// hold must drop with it, or the pane's next output tick would push
    /// the freshly-live view back up into history.
    pub fn snap_to_live(&mut self, pane: u32) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            // A frozen screen stays: copy mode's own exit releases it.
            if emulator.scroll != 0 && emulator.frozen_base().is_none() {
                emulator.scroll_to_live();
                emulator.set_scroll_hold(false);
                self.frames.dirty = true;
            }
        }
    }

    /// Enter copy mode on `pane`: hold the offset against pane output
    /// and repaint, leaving the view at live — the cursor starts at the
    /// pane's host cursor and every pane has something to roam (an
    /// empty-scrollback or alt-screen pane roams its visible screen).
    /// `false` only for an unknown pane id.
    pub(crate) fn enter_copy_mode(&mut self, pane: u32) -> bool {
        let Some(emulator) = self.emulators.get_mut(&pane) else {
            return false;
        };
        emulator.freeze();
        self.frames.dirty = true;
        true
    }

    /// Enter the keyboard scroll viewport on `pane`: hold the offset
    /// against pane output and jump the view one viewport (the pane's
    /// row count) up from live. Kept for the engine tests (copy mode
    /// reuses the same hold/offset machinery); no production caller —
    /// prefix-[ enters copy mode.
    #[cfg(test)]
    pub(crate) fn enter_scroll_mode(&mut self, pane: u32) -> bool {
        let rows = {
            let Some(emulator) = self.emulators.get(&pane) else {
                return false;
            };
            emulator.terminal().active_grid().rows().max(1)
        };
        let Some(emulator) = self.emulators.get_mut(&pane) else {
            return false;
        };
        emulator.set_scroll_hold(true);
        emulator.scroll_by(rows as isize);
        self.frames.dirty = true;
        true
    }

    /// Whether `pane`'s scroll viewport is currently held (the pane is
    /// in copy mode or wheel-held). Unknown pane → false.
    #[cfg(test)]
    pub(crate) fn scroll_mode_active(&self, pane: u32) -> bool {
        self.emulators
            .get(&pane)
            .is_some_and(|e| e.scroll_offset() > 0 || e.hold_scroll)
    }

    /// Set (or clear) the selection. Repaints on change.
    pub(crate) fn set_selection(&mut self, sel: Option<super::Selection>) {
        if self.selection != sel {
            self.selection = sel;
            self.frames.dirty = true;
        }
    }

    /// Set (or clear) copy mode's painted cursor. Repaints on change.
    pub(crate) fn set_copy_cursor(&mut self, cursor: Option<(u32, usize, usize)>) {
        if self.copy_cursor != cursor {
            self.copy_cursor = cursor;
            self.frames.dirty = true;
        }
    }

    /// `pane`'s viewport-top absolute line: scrollback lines first, then
    /// live rows (the selection's coordinate).
    pub(crate) fn viewport_top_line(&self, pane: u32) -> Option<usize> {
        let emulator = self.emulators.get(&pane)?;
        Some(
            emulator
                .history_len()
                .saturating_sub(emulator.scroll_offset()),
        )
    }

    /// Map content coordinates onto the cell the pointer is over: the
    /// ABSOLUTE line (scrollback lines first, then live rows — the
    /// selection's coordinate) and its column. The press path's mapping
    /// of a mouse cell; clamped into the pane's view like
    /// [`Self::content_view`] paints it.
    pub(crate) fn pane_view_cell(
        &self,
        rect: &PaneRect,
        x: u16,
        cy: u16,
    ) -> Option<(usize, usize)> {
        let emulator = self.emulators.get(&rect.pane)?;
        let (inset_x, inset_y, view_w, view_h) = self.content_view(rect);
        let col = usize::from(
            x.saturating_sub(rect.x + inset_x)
                .min(view_w.saturating_sub(1)),
        );
        let row = usize::from(
            cy.saturating_sub(rect.y + inset_y)
                .min(view_h.saturating_sub(1)),
        );
        let scroll = emulator.scroll_offset();
        let len = emulator.history_len();
        // View row r: the live grid's row r - S when r >= S, else the
        // scrollback line len - S + r — the paint path's mapping.
        let line = if row < scroll {
            len - scroll + row
        } else {
            len + row - scroll
        };
        Some((line, col))
    }

    /// The selected text — one trimmed line per row, newline joined
    /// (the OSC 52 copy payload). A character selection slices the
    /// first and last rows at its cells; the rows between ride whole.
    pub(crate) fn selection_text(&self) -> Option<String> {
        let selection = self.selection?;
        let emulator = self.emulators.get(&selection.pane())?;
        Some(selection.text(|line| emulator.line_text(line)))
    }

    /// The history lines `pane`'s view counts from (0 for an unknown pane).
    pub(crate) fn history_len(&self, pane: u32) -> usize {
        self.emulators.get(&pane).map_or(0, |e| e.history_len())
    }

    /// The first line of `pane`'s frozen screen, while copy mode holds one.
    pub(crate) fn frozen_base(&self, pane: u32) -> Option<usize> {
        self.emulators.get(&pane)?.frozen_base()
    }

    /// The text of `pane`'s frozen screen.
    pub(crate) fn frozen_text(&self, pane: u32) -> Vec<RowText> {
        self.emulators
            .get(&pane)
            .map(|e| e.frozen_text())
            .unwrap_or_default()
    }

    /// Absolute line `line` of `pane` as its view paints it.
    pub(crate) fn line_text(&self, pane: u32, line: usize) -> RowText {
        self.emulators
            .get(&pane)
            .map(|e| e.line_text(line))
            .unwrap_or_default()
    }

    /// What `pane`'s last replay did to the line numbers copy mode holds.
    pub(crate) fn take_reflow(&mut self, pane: u32) -> Option<Reflow> {
        self.emulators.get_mut(&pane)?.take_reflow()
    }

    /// The history before `pane`'s frozen screen was cleared.
    pub(crate) fn drop_frozen_history(&mut self, pane: u32) {
        if let Some(emulator) = self.emulators.get_mut(&pane) {
            emulator.drop_frozen_history();
            self.frames.dirty = true;
        }
    }

    /// `pane`'s client scroll offset (0 for an unknown pane).
    pub fn scroll_offset_of(&self, pane: u32) -> usize {
        self.emulators
            .get(&pane)
            .map(|e| e.scroll_offset())
            .unwrap_or(0)
    }

    /// Drive the scroll viewport on `pane` by `delta` lines (positive =
    /// up into history). Returns the resulting offset; 0 for an unknown
    /// pane.
    pub fn scroll_viewport(&mut self, pane: u32, delta: isize) -> usize {
        let Some(emulator) = self.emulators.get_mut(&pane) else {
            return 0;
        };
        let after = emulator.scroll_by(delta);
        self.frames.dirty = true;
        after
    }

    /// Leave scroll mode on `pane`: clear the hold and snap to live.
    /// Repaints when anything changes.
    pub fn exit_scroll_mode(&mut self, pane: u32) {
        let Some(emulator) = self.emulators.get_mut(&pane) else {
            return;
        };
        let was_held = emulator.hold_scroll;
        emulator.set_scroll_hold(false);
        emulator.thaw();
        if was_held || emulator.scroll != 0 {
            emulator.scroll_to_live();
            self.frames.dirty = true;
        }
    }

    /// Wheel-scroll the pane under `(x, y)` client-side by `delta` lines
    /// (positive = up into history). Returns `false` when the point is in
    /// no pane or that pane OWNS mouse tracking (its wheel is the pane's
    /// to consume, so the router forwards the event instead).
    ///
    /// A view scrolled off live ARMS the scroll hold: pane output keeps
    /// pushing lines into history under a pinned view instead of snapping
    /// it back to the bottom (without this, a pane that keeps writing —
    /// omp's streaming chat, a log tail — swallows the scroll within one
    /// output tick, and the wheel looks dead). Scrolling back to the
    /// bottom (offset 0) releases the hold and the view follows live
    /// again; typing snaps it back as before.
    pub fn wheel_scroll(&mut self, x: u16, y: u16, delta: isize) -> bool {
        let rect = self.pane_at(x, y).cloned();
        let pane_id = rect.as_ref().map(|r| r.pane);
        let Some(pane_id) = pane_id else {
            return false;
        };
        let Some(emulator) = self.emulators.get_mut(&pane_id) else {
            return false;
        };
        if emulator.owns_mouse() {
            return false;
        }
        // The alternate screen has nothing to scroll, and the hold on the
        // main screen's view must survive the wheel.
        if emulator.frozen_base().is_none() && emulator.terminal().is_alt_screen_active() {
            return false;
        }
        let before = emulator.scroll_offset();
        let after = emulator.scroll_by(delta);
        emulator.set_scroll_hold(after > 0 || emulator.frozen_base().is_some());
        let moved = after != before;
        if moved {
            self.frames.dirty = true;
        }
        moved
    }

    /// Force the next `render_frame` to repaint everything (terminal
    /// restore after suspend, host resize without a layout change).
    pub fn mark_all_dirty(&mut self) {
        self.frames.dirty = true;
    }

    /// Whether frames carry the panes' cell borders (see
    /// [`Self::frame_borders`]). A change forgets the last frame, so the
    /// next one re-emits every cell: turning it on pens the borders
    /// already on screen, turning it off reprints their cells bare.
    pub fn set_cell_borders(&mut self, on: bool) {
        if self.emit_borders != on {
            self.emit_borders = on;
            self.frames.dirty = true;
        }
    }

    /// The bordered cells of a diff [`Self::render_frame`] just handed
    /// out, by index into it and in order: each cell's border resolved
    /// against the store of the pane it was painted from (the popup's
    /// pane included). A wide glyph's border comes from both of its
    /// cells. Empty while cell borders are off.
    pub(crate) fn frame_borders(&self, diff: &[(u16, u16, RtCell)]) -> Vec<(u32, CellBorder)> {
        if !self.emit_borders {
            return Vec::new();
        }
        let store_of = |pane: u32| -> Option<&par_term_emu_core::cell_borders::BorderStore> {
            if let Some(emulator) = self.emulators.get(&pane) {
                return Some(emulator.terminal().border_store());
            }
            self.popup
                .as_ref()
                .filter(|view| view.pane == Some(pane))
                .and_then(|view| view.emulator.as_ref())
                .map(|emulator| emulator.terminal().border_store())
        };
        let mut borders = Vec::new();
        for (index, &(x, y, ref cell)) in diff.iter().enumerate() {
            let reference = self.frames.border_at(x, y);
            if cell.symbol().is_empty() {
                continue;
            }
            let wide = symbol_width(cell.symbol()) == 2;
            let spacer = if wide {
                self.frames.border_at(x.saturating_add(1), y)
            } else {
                Default::default()
            };
            if reference.id == 0 && spacer.id == 0 {
                continue;
            }
            let Some(store) = store_of(reference.pane) else {
                continue;
            };
            let base = store.get(reference.id);
            let border = if wide {
                let spacer = if spacer.pane == reference.pane {
                    store.get(spacer.id)
                } else {
                    par_term_emu_core::cell_borders::BorderSet::EMPTY
                };
                CellBorder::wide(base, spacer)
            } else {
                CellBorder::printed(base)
            };
            if let Some(border) = border {
                borders.push((index as u32, border));
            }
        }
        borders
    }

    /// Paint one frame and return the changed cells against the previous
    /// frame: `(x, y, cell)` triples, the exact list a flush loop writes.
    /// A no-op frame (nothing dirty, or the frame changed nothing) returns
    /// an empty diff.
    pub fn render_frame(&mut self) -> Vec<(u16, u16, RtCell)> {
        if !self.frames.begin_frame(self.bg) {
            return Vec::new();
        }

        // Paint every pane's grid into its rect, then the chrome on top
        // (per-pane border boxes when the `pane-borders` option is on,
        // shared dividers otherwise), then the help overlay last (it
        // covers both).
        for index in 0..self.layout.len() {
            let rect = self.layout[index];
            self.paint_pane(&rect);
        }
        if self.pane_borders {
            self.paint_pane_borders();
        } else {
            self.paint_dividers();
        }
        self.paint_window_padding();
        self.paint_sidebar();
        self.paint_popup();
        self.paint_toast();
        self.paint_tab_tooltip();
        if self.overlay.is_some() {
            self.paint_overlay();
            if !self.overlay_highlights.is_empty() {
                self.paint_overlay_highlights();
            }
        }

        self.frames.diff(
            self.emit_borders,
            std::mem::replace(&mut self.previous_emit_borders, self.emit_borders),
        )
    }
}
