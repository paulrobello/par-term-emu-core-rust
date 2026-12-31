//! The frame model (ARC-004): the double buffers, the staleness flag,
//! and the resize/invalidate/diff cycle — the owner of "the current
//! composite is stale", separate from the glyph rendering that fills
//! the buffer. [`super::PaneRenderer`] composes this; every refit path
//! goes through [`FrameBuffers::resize`] or [`FrameBuffers::invalidate`],
//! so the ENH-044 baseline invariant (both buffers re-fitted together)
//! holds by construction instead of by caller discipline.
//!
//! Beside each cell buffer sits a buffer of [`BorderRef`]s: the pane
//! cell a frame cell was painted from, and the border id in that pane's
//! store. Ratatui's cell diff cannot see a border change on an otherwise
//! equal cell, so the diff runs over both and a border-only change
//! re-emits its cell. Chrome paints go through [`FrameBuffers::chrome_cell`],
//! which drops the cell's border: a cell the chrome owns never carries a
//! pane's borders.

use super::super::tabs::force_width;
use super::super::text_input::cluster_width;
use super::cell_borders::BorderRef;
use super::hyperlinks::LinkRef;
use super::underline::Underline;
use ratatui::buffer::{Buffer, Cell as RtCell, CellDiffOption, CellWidth};
use ratatui::layout::Rect as RtRect;
use ratatui::style::{Color as RtColor, Style as RtStyle};
use unicode_segmentation::UnicodeSegmentation as _;

pub(super) struct FrameBuffers {
    pub(super) width: u16,
    pub(super) height: u16,
    /// The frame being painted.
    pub(super) buffer: Buffer,
    /// The last frame handed out; the diff reads it as the baseline.
    pub(super) prev_buffer: Buffer,
    /// The border of each cell in `buffer`, row-major beside it.
    borders: Vec<BorderRef>,
    /// The border of each cell in `prev_buffer`.
    prev_borders: Vec<BorderRef>,
    /// The OSC 8 link of each cell in `buffer`, row-major beside it.
    links: Vec<LinkRef>,
    /// The OSC 8 link of each cell in `prev_buffer`.
    prev_links: Vec<LinkRef>,
    /// The underline of each cell in `buffer` that a plain `SGR 4` does
    /// not say, row-major beside it.
    underlines: Vec<Underline>,
    /// The underline of each cell in `prev_buffer`.
    prev_underlines: Vec<Underline>,
    /// Whether `underlines` / `prev_underlines` hold any: the diff skips
    /// the per-cell scan while neither does.
    any_underlines: bool,
    prev_any_underlines: bool,
    /// Whether `links` / `prev_links` hold any link: the diff skips the
    /// per-cell link scan while neither does.
    any_links: bool,
    /// Whether links are recorded at all (`[client] pane-hyperlinks`).
    relay_links: bool,
    prev_any_links: bool,
    /// Where a chrome paint outside the frame lands.
    scratch: RtCell,
    /// The composite is stale — the next frame repaints it.
    pub(super) dirty: bool,
}

impl FrameBuffers {
    pub(super) fn new(width: u16, height: u16) -> Self {
        let area = RtRect::new(0, 0, width, height);
        Self {
            width,
            height,
            buffer: Buffer::empty(area),
            prev_buffer: Buffer::empty(area),
            borders: vec![BorderRef::default(); usize::from(width) * usize::from(height)],
            prev_borders: vec![BorderRef::default(); usize::from(width) * usize::from(height)],
            links: vec![LinkRef::default(); usize::from(width) * usize::from(height)],
            prev_links: vec![LinkRef::default(); usize::from(width) * usize::from(height)],
            underlines: vec![Underline::default(); usize::from(width) * usize::from(height)],
            prev_underlines: vec![Underline::default(); usize::from(width) * usize::from(height)],
            any_underlines: false,
            prev_any_underlines: false,
            any_links: false,
            relay_links: true,
            prev_any_links: false,
            scratch: RtCell::default(),
            dirty: true,
        }
    }

    /// Re-fit the buffers to `cols` x `rows`: both rebuild at the new
    /// extent (ENH-044 — a half-refitted baseline diffs garbage), and
    /// the frame marks stale. An unchanged size is a no-op.
    pub(super) fn resize(&mut self, cols: u16, rows: u16) {
        if (cols, rows) == (self.width, self.height) {
            return;
        }
        // `relay_links` is a setting, not frame content.
        let relay_links = self.relay_links;
        *self = Self::new(cols, rows);
        self.relay_links = relay_links;
    }

    /// Forget the last painted frame so the next frame's diff emits
    /// every cell: the host screen no longer holds that frame (a
    /// `repaint_all` cleared it, or the view switched windows).
    /// `begin_frame` swaps the buffers first, so the baseline the next
    /// diff reads is the current `buffer`; both are cleared.
    pub(super) fn invalidate(&mut self) {
        let area = RtRect::new(0, 0, self.width, self.height);
        self.buffer = Buffer::empty(area);
        self.prev_buffer = Buffer::empty(area);
        self.borders.fill(BorderRef::default());
        self.prev_borders.fill(BorderRef::default());
        self.links.fill(LinkRef::default());
        self.prev_links.fill(LinkRef::default());
        self.underlines.fill(Underline::default());
        self.prev_underlines.fill(Underline::default());
        self.any_underlines = false;
        self.prev_any_underlines = false;
        self.any_links = false;
        self.prev_any_links = false;
        self.dirty = true;
    }

    /// The frame's full extent — the host grid the seed and `resize`
    /// derived.
    pub(super) fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Mark the border and link ids painted from `pane` as unknown: its
    /// terminal was replaced, and the new one numbers its own from the
    /// start, so the next diff must re-emit those cells.
    pub(super) fn forget_pane_refs(&mut self, pane: u32) {
        for border in &mut self.borders {
            if border.pane == pane && border.id != 0 {
                border.id = u32::MAX;
            }
        }
        for link in &mut self.links {
            if link.pane == pane && link.id != 0 {
                link.id = u32::MAX;
            }
        }
    }

    /// Open the next frame: `false` when the composite is clean (the
    /// caller hands back an empty diff). Otherwise consume the stale
    /// mark and make `buffer` the painting surface: the last frame
    /// becomes the diff baseline by a swap, not a clone (ARC-132 — both
    /// buffers share the area, and the recycled buffer is cleared next),
    /// then the buffer resets to the host background fill. A failed
    /// probe (`None`) paints NO color, so bg-fill cells stay at the
    /// terminal default and can never mismatch the host theme.
    pub(super) fn begin_frame(&mut self, bg: Option<RtColor>) -> bool {
        if !self.dirty {
            return false;
        }
        self.dirty = false;
        std::mem::swap(&mut self.buffer, &mut self.prev_buffer);
        std::mem::swap(&mut self.borders, &mut self.prev_borders);
        self.borders.fill(BorderRef::default());
        std::mem::swap(&mut self.links, &mut self.prev_links);
        std::mem::swap(&mut self.any_links, &mut self.prev_any_links);
        self.links.fill(LinkRef::default());
        self.any_links = false;
        std::mem::swap(&mut self.underlines, &mut self.prev_underlines);
        std::mem::swap(&mut self.any_underlines, &mut self.prev_any_underlines);
        self.underlines.fill(Underline::default());
        self.any_underlines = false;
        self.buffer.reset();
        if let Some(bg) = bg {
            let bg_style = RtStyle::default().bg(bg);
            self.buffer
                .set_style(RtRect::new(0, 0, self.width, self.height), bg_style);
        }
        true
    }

    /// Record the border of the pane cell painted into frame cell
    /// `(x, y)`. Out of range: nothing (the paint clamps to the frame
    /// before it writes the cell).
    pub(super) fn set_border(&mut self, x: u16, y: u16, border: BorderRef) {
        if x < self.width && y < self.height {
            self.borders[Self::index(x, y, self.width)] = border;
        }
    }

    /// Record the OSC 8 link of the pane cell painted into frame cell
    /// `(x, y)`. Out of range: nothing.
    pub(super) fn set_link(&mut self, x: u16, y: u16, link: LinkRef) {
        if self.relay_links && x < self.width && y < self.height {
            self.links[Self::index(x, y, self.width)] = link;
            self.any_links |= link.id != 0;
        }
    }

    /// Record the underline of the pane cell painted into frame cell
    /// `(x, y)`. Out of range: nothing.
    pub(super) fn set_underline(&mut self, x: u16, y: u16, underline: Underline) {
        if x < self.width && y < self.height {
            self.underlines[Self::index(x, y, self.width)] = underline;
            self.any_underlines |= underline != Underline::default();
        }
    }

    /// The underline recorded for frame cell `(x, y)`.
    pub(super) fn underline_at(&self, x: u16, y: u16) -> Underline {
        if x < self.width && y < self.height {
            self.underlines[Self::index(x, y, self.width)]
        } else {
            Underline::default()
        }
    }

    pub(super) fn relays_links(&self) -> bool {
        self.relay_links
    }

    /// Stop or resume recording links. The next diff re-emits every cell
    /// whose link this changes, so the host drops the ones it holds.
    pub(super) fn set_relay_links(&mut self, on: bool) {
        if self.relay_links != on {
            self.relay_links = on;
            self.dirty = true;
        }
    }

    /// The link recorded for frame cell `(x, y)` (the default when none
    /// was, or out of range).
    pub(super) fn link_at(&self, x: u16, y: u16) -> LinkRef {
        if x < self.width && y < self.height {
            self.links[Self::index(x, y, self.width)]
        } else {
            LinkRef::default()
        }
    }

    /// The border recorded for frame cell `(x, y)` (the default when
    /// none was, or out of range).
    pub(super) fn border_at(&self, x: u16, y: u16) -> BorderRef {
        if x < self.width && y < self.height {
            self.borders[Self::index(x, y, self.width)]
        } else {
            BorderRef::default()
        }
    }

    /// The frame cell `(x, y)` for the chrome to paint into, its border
    /// dropped: whatever pane cell was there no longer shows. Out of
    /// range is a scratch cell, so no chrome painter can index past a
    /// host terminal smaller than its box. Taking the right half of a
    /// wide character blanks its left half, which would otherwise be
    /// drawn over the chrome.
    pub(super) fn chrome_cell(&mut self, x: u16, y: u16) -> &mut RtCell {
        if x >= self.width || y >= self.height {
            return &mut self.scratch;
        }
        let index = Self::index(x, y, self.width);
        self.borders[index] = BorderRef::default();
        self.links[index] = LinkRef::default();
        self.underlines[index] = Underline::default();
        if x > 0 && self.buffer[(x, y)].diff_option == CellDiffOption::Skip {
            let left = &mut self.buffer[(x - 1, y)];
            if left.cell_width() >= 2 {
                left.set_symbol(" ");
                left.set_diff_option(CellDiffOption::None);
            }
        }
        let cell = &mut self.buffer[(x, y)];
        // A pane cell's forced width says nothing about the chrome's glyph.
        if matches!(cell.diff_option, CellDiffOption::ForcedWidth(_)) {
            cell.set_diff_option(CellDiffOption::None);
        }
        cell
    }

    /// Paint chrome text from `(x, y)` up to column `end`, cluster by
    /// cluster: `paint` gets each cell with its symbol, and a space for
    /// the right half of a wide cluster. A cluster that would cross
    /// `end` or the frame edge is left out with everything after it.
    pub(super) fn chrome_text(
        &mut self,
        x: u16,
        y: u16,
        end: u16,
        text: &str,
        mut paint: impl FnMut(&mut RtCell, u16, &str),
    ) {
        let end = usize::from(end.min(self.width));
        let mut at = usize::from(x);
        for cluster in text.graphemes(true) {
            let width = cluster_width(cluster);
            if width == 0 {
                continue;
            }
            if at + width > end {
                break;
            }
            // A mark left by the pane cells underneath would make the
            // cluster's right half blank its own left half.
            if y < self.height {
                for column in at + 1..at + width {
                    self.buffer[(column as u16, y)].set_diff_option(CellDiffOption::None);
                }
            }
            for half in 0..width {
                let column = (at + half) as u16;
                let symbol = if half == 0 { cluster } else { " " };
                let cell = self.chrome_cell(column, y);
                paint(cell, column, symbol);
                if half > 0 {
                    cell.set_diff_option(CellDiffOption::Skip);
                } else {
                    force_width(cell, width as u16);
                }
            }
            at += width;
        }
    }

    fn index(x: u16, y: u16, width: u16) -> usize {
        usize::from(y) * usize::from(width) + usize::from(x)
    }

    /// The painted frame's cell diff against the baseline, row-major.
    /// With `borders`, a cell whose border changed joins the diff even
    /// when its cell did not; the spacer after a wide glyph maps to the
    /// glyph's own cell, whose pen is derived from both halves.
    pub(super) fn diff(&self, borders: bool, previous: bool) -> Vec<(u16, u16, RtCell)> {
        let cells = self.prev_buffer.diff(&self.buffer);
        let positions: Vec<(u16, u16)> = cells.iter().map(|(x, y, _)| (*x, *y)).collect();
        let positions = if borders || previous {
            self.with_border_changes(positions, borders, previous)
        } else {
            positions
        };
        let positions = self.with_link_changes(positions);
        let positions = self.with_underline_changes(positions);
        positions
            .into_iter()
            .map(|(x, y)| (x, y, self.buffer[(x, y)].clone()))
            .collect()
    }

    /// `positions` plus every cell whose OSC 8 link changed since the
    /// baseline: ratatui's cell diff cannot see a link on an otherwise
    /// equal cell. A spacer maps to its wide glyph's cell, which carries
    /// the link.
    fn with_link_changes(&self, positions: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
        if !self.any_links && !self.prev_any_links {
            return positions;
        }
        self.with_changes(&self.links, &self.prev_links, positions)
    }

    /// [`Self::with_link_changes`] for the underline style and colour.
    fn with_underline_changes(&self, positions: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
        if !self.any_underlines && !self.prev_any_underlines {
            return positions;
        }
        self.with_changes(&self.underlines, &self.prev_underlines, positions)
    }

    /// `positions` plus every cell where the side table differs.
    fn with_changes<T: PartialEq>(
        &self,
        now: &[T],
        before: &[T],
        mut positions: Vec<(u16, u16)>,
    ) -> Vec<(u16, u16)> {
        let width = usize::from(self.width);
        let changed = now
            .iter()
            .zip(before)
            .enumerate()
            .filter(|(_, (now, old))| now != old)
            .map(|(index, _)| {
                let (mut x, y) = ((index % width) as u16, (index / width) as u16);
                if self.buffer[(x, y)].diff_option == CellDiffOption::Skip && x > 0 {
                    x -= 1;
                }
                (x, y)
            });
        positions.extend(changed);
        positions.sort_unstable_by_key(|&(x, y)| (y, x));
        positions.dedup();
        positions
    }

    /// `positions` plus every cell whose border changed since the
    /// baseline, merged in row-major order.
    fn with_border_changes(
        &self,
        mut positions: Vec<(u16, u16)>,
        enabled: bool,
        previous: bool,
    ) -> Vec<(u16, u16)> {
        let width = usize::from(self.width);
        let changed = self
            .borders
            .iter()
            .zip(&self.prev_borders)
            .enumerate()
            .filter(|(_, (now, old))| {
                let now = if enabled && now.id != 0 {
                    **now
                } else {
                    BorderRef::default()
                };
                let old = if previous && old.id != 0 {
                    **old
                } else {
                    BorderRef::default()
                };
                now != old
            })
            .map(|(index, _)| {
                let (mut x, y) = ((index % width) as u16, (index / width) as u16);
                if self.buffer[(x, y)].diff_option == CellDiffOption::Skip && x > 0 {
                    x -= 1;
                }
                (x, y)
            });
        positions.extend(changed);
        positions.sort_unstable_by_key(|&(x, y)| (y, x));
        positions.dedup();
        positions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resize_keeps_the_hyperlink_setting() {
        let mut frames = FrameBuffers::new(10, 3);
        frames.set_relay_links(false);
        frames.resize(8, 2);
        assert!(!frames.relays_links());
        frames.set_link(0, 0, LinkRef { pane: 1, id: 1 });
        assert_eq!(frames.link_at(0, 0).id, 0);
    }
}
