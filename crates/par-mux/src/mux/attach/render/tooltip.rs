//! The hover tooltip for truncated tab labels: a one-row floating box
//! on the frame's first content row showing the full name while the
//! pointer rests on a tab whose label the strip had to truncate. The
//! state rides on the renderer like the toast's, so the frame diff
//! paints it on show and erases it on hide.

use super::super::text_input::{display_width, truncate_to_width};
use super::PaneRenderer;
use ratatui::style::{Color as RtColor, Style as RtStyle};

/// One shown tooltip: the host column it anchors at (the hovered tab's
/// left pad) and the tab's full chrome-safe label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabTooltip {
    /// The host column the box starts on (the hovered tab's left pad).
    pub(crate) x: u16,
    /// The tab's full chrome-safe label.
    pub(crate) text: String,
}

/// The built-in look (no theme palette): a surface block with light
/// text, the strip's inactive-block pairing kept readable.
const TOOLTIP_BG: RtColor = RtColor::Rgb(43, 44, 60);
const TOOLTIP_FG: RtColor = RtColor::Rgb(226, 227, 240);

impl PaneRenderer {
    /// Show (or clear) the truncated-tab hover tooltip. Repaints only
    /// when the shown tooltip changes.
    pub(crate) fn set_tab_tooltip(&mut self, tip: Option<TabTooltip>) {
        if self.tab_tooltip != tip {
            self.tab_tooltip = tip;
            self.frames.dirty = true;
        }
    }

    /// The shown tooltip while one is up (tests read it).
    #[cfg(test)]
    pub(crate) fn tab_tooltip_state(&self) -> Option<&TabTooltip> {
        self.tab_tooltip.as_ref()
    }

    /// Paint the tooltip onto the frame's first content row, anchored at
    /// its tab's left pad and clamped to the row: a box that would run
    /// past the right edge shifts left; a name wider than the frame
    /// truncates to the row. The frame diff erases it when cleared.
    pub(super) fn paint_tab_tooltip(&mut self) {
        let Some(tip) = self.tab_tooltip.clone() else {
            return;
        };
        let (fg, bg) = match self.palette {
            Some(p) => (
                crate::mux::theme::rt(p.text),
                crate::mux::theme::rt(p.surface0),
            ),
            None => (TOOLTIP_FG, TOOLTIP_BG),
        };
        let (w, _) = self.frames.size();
        let style = RtStyle::default().fg(fg).bg(bg);
        let mut x = tip.x;
        let mut text = format!(" {} ", tip.text);
        let mut box_w = display_width(&text);
        if box_w > w as usize {
            let (head, _) = truncate_to_width(&tip.text, (w as usize).saturating_sub(3).max(1));
            text = format!(" {head}\u{2026} ");
            box_w = display_width(&text).min(w as usize);
            x = 0;
        } else if x as usize + box_w > w as usize {
            x = (w as usize - box_w) as u16;
        }
        for i in 0..box_w as u16 {
            let cell = self.frames.chrome_cell(x + i, 0);
            cell.reset();
            cell.set_style(style);
        }
        let end = x + box_w as u16;
        self.frames
            .chrome_text(x + 1, 0, end, &text, |cell, _, symbol| {
                cell.set_symbol(symbol);
                cell.set_style(style);
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::attach::render::Glyphs;

    /// The tooltip leaves an emoji's second column alone, and hiding it
    /// repaints that column.
    #[test]
    fn a_variation_selector_emoji_keeps_its_second_column() {
        let mut renderer = PaneRenderer::new(40, 10, Glyphs::Boxes);
        renderer.render_frame();
        let tip = |text: &str| {
            Some(TabTooltip {
                x: 0,
                text: text.to_string(),
            })
        };
        // A narrow name first: the diff looks at an emoji's second
        // column only when its symbol changed.
        renderer.set_tab_tooltip(tip("ab"));
        renderer.render_frame();
        renderer.set_tab_tooltip(tip("\u{2601}\u{fe0f}"));
        let diff = renderer.render_frame();
        let emoji = diff
            .iter()
            .find(|(_, _, cell)| cell.symbol() == "\u{2601}\u{fe0f}")
            .map(|(x, _, _)| *x)
            .expect("the emoji is painted");
        assert!(
            diff.iter().all(|(x, y, _)| (*x, *y) != (emoji + 1, 0)),
            "a cell is written over the emoji: {diff:?}"
        );
        renderer.set_tab_tooltip(None);
        let diff = renderer.render_frame();
        for column in [emoji, emoji + 1] {
            assert!(
                diff.iter().any(|(x, y, _)| (*x, *y) == (column, 0)),
                "column {column} is repainted: {diff:?}"
            );
        }
    }
}
