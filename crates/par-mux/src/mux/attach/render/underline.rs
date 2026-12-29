//! The underline style and colour of a painted cell, which the frame's
//! cells cannot hold.

use super::PaneRenderer;
use par_term_emu_core::cell::{Cell, UnderlineStyle};
use par_term_emu_core::color::Color as CoreColor;
use par_term_emu_core::terminal::Terminal;
use ratatui::buffer::Cell as RtCell;
use ratatui::style::Color as RtColor;
use std::fmt::Write as _;

/// What a cell's underline says beyond `SGR 4`; the default is a plain one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Underline {
    /// The `SGR 4:n` parameter of a style other than straight, 0 for that.
    style: u8,
    color: Option<RtColor>,
}

impl Underline {
    /// The underline `cell` of `term` paints.
    pub(super) fn of(cell: &Cell, term: &Terminal) -> Self {
        if !cell.flags().underline() {
            return Self::default();
        }
        let style = match cell.flags().underline_style {
            UnderlineStyle::None | UnderlineStyle::Straight => 0,
            UnderlineStyle::Double => 2,
            UnderlineStyle::Curly => 3,
            UnderlineStyle::Dotted => 4,
            UnderlineStyle::Dashed => 5,
        };
        let color = cell
            .underline_color()
            .map(|color: CoreColor| super::paint::program_color(color, term));
        Self { style, color }
    }

    /// The sequences that follow a style run's `SGR 4`. The colon forms: a
    /// host without sub-parameters keeps the plain underline instead of
    /// reading the numbers as other attributes.
    pub(super) fn write_sgr(self, out: &mut String) {
        if self.style != 0 {
            let _ = write!(out, "\x1b[4:{}m", self.style);
        }
        match self.color {
            Some(RtColor::Indexed(i)) => {
                let _ = write!(out, "\x1b[58:5:{i}m");
            }
            Some(RtColor::Rgb(r, g, b)) => {
                let _ = write!(out, "\x1b[58:2::{r}:{g}:{b}m");
            }
            _ => {}
        }
    }
}

impl PaneRenderer {
    /// The cells of a diff [`Self::render_frame`] just handed out whose
    /// underline is not a plain one, by index into it and in order.
    pub(crate) fn frame_underlines(&self, diff: &[(u16, u16, RtCell)]) -> Vec<(u32, Underline)> {
        diff.iter()
            .enumerate()
            .filter_map(|(index, &(x, y, _))| {
                let underline = self.frames.underline_at(x, y);
                (underline != Underline::default()).then_some((index as u32, underline))
            })
            .collect()
    }
}
