//! Images shown through Kitty Unicode placeholders: each U+10EEEE cell draws
//! its part of a virtual placement's image.

use std::collections::HashMap;

use image::RgbaImage;

use crate::cell::Cell;
use crate::color::Color;
use crate::graphics::placeholder::diacritic_to_number;
use crate::graphics::snapshot::VirtualImage;
use crate::graphics::{PlaceholderInfo, PLACEHOLDER_CHAR};
use crate::grid::Grid;

use super::config::SixelRenderMode;
use super::utils::blend_rgba_pixel;

/// The part of an image one cell shows: the image and the cell's column and
/// row in its placement's area.
#[derive(Debug, Clone)]
pub(super) struct Tile {
    image: VirtualImage,
    col: u32,
    row: u32,
}

/// The tiles of a render, by the `(col, row)` of their cells.
pub(super) type Tiles = HashMap<(usize, usize), Tile>;

/// The id a colour encodes: its RGB value, or its palette index.
fn color_id(color: Color) -> u32 {
    match color {
        Color::Named(named) => named as u32,
        Color::Indexed(index) => u32::from(index),
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
    }
}

/// What a placeholder cell says itself, before inheriting from its left.
fn decode(cell: &Cell) -> PlaceholderInfo {
    let mut marks = cell
        .combining()
        .iter()
        .filter_map(|&c| diacritic_to_number(c));
    let (row, col) = (marks.next(), marks.next());
    let msb = marks.next().and_then(|n| u8::try_from(n).ok());
    PlaceholderInfo::from_color(color_id(cell.fg()))
        .with_placement_id(cell.underline_color().map_or(0, color_id))
        .with_diacritics(row, col, msb)
}

/// The tiles of `grid`'s placeholder cells that name a virtual placement in
/// `images` and lie inside its area.
pub(super) fn tiles(grid: &Grid, images: &[VirtualImage]) -> Tiles {
    let mut tiles = Tiles::new();
    if images.is_empty() {
        return tiles;
    }
    for row in 0..grid.rows() {
        let Some(cells) = grid.row(row) else {
            continue;
        };
        let mut left: Option<PlaceholderInfo> = None;
        for (col, cell) in cells.iter().enumerate() {
            if cell.c != PLACEHOLDER_CHAR {
                left = None;
                continue;
            }
            let mut info = decode(cell);
            if let Some(prev) = &left {
                let next = prev.col.map_or(0, |c| c.saturating_add(1));
                if info.can_inherit_from(prev, next) {
                    info.inherit_from(prev);
                }
            }
            info.row.get_or_insert(0);
            info.col.get_or_insert(0);
            left = Some(info);
            if cell.flags.hidden() {
                continue;
            }
            // Placement 0 is any placement of the image; the list is sorted.
            let id = info.full_image_id();
            let key = (id, info.placement_id);
            let first = images.partition_point(|i| (i.image_id, i.placement_id) < key);
            let image = images.get(first).filter(|i| {
                i.image_id == id && (info.placement_id == 0 || i.placement_id == info.placement_id)
            });
            let (tile_col, tile_row) = (
                u32::from(info.col.unwrap_or(0)),
                u32::from(info.row.unwrap_or(0)),
            );
            if let Some(image) = image.filter(|i| tile_col < i.cols && tile_row < i.rows) {
                let tile = Tile {
                    image: image.clone(),
                    col: tile_col,
                    row: tile_row,
                };
                tiles.insert((col, row), tile);
            }
        }
    }
    tiles
}

impl Tile {
    /// The colour and alpha at `(x, y)` of the placement's area of `cell`
    /// sized cells: the image keeps its aspect ratio and is centred. `None`
    /// outside it.
    fn sample(&self, (x, y): (f64, f64), cell: (u32, u32)) -> Option<((u8, u8, u8), u8)> {
        let image = &self.image;
        let (width, height) = (image.width as f64, image.height as f64);
        let area = (
            f64::from(image.cols) * f64::from(cell.0),
            f64::from(image.rows) * f64::from(cell.1),
        );
        let scale = (area.0 / width).min(area.1 / height);
        let sx = (x - (area.0 - width * scale) / 2.0) / scale;
        let sy = (y - (area.1 - height * scale) / 2.0) / scale;
        if !(0.0..width).contains(&sx) || !(0.0..height).contains(&sy) {
            return None;
        }
        let at = (sy as usize * image.width + sx as usize) * 4;
        let p = image.pixels.get(at..at + 4)?;
        Some(((p[0], p[1], p[2]), p[3]))
    }

    /// Paint the cell of `size` pixels at `origin` over its background: one
    /// sample per pixel, or one per half in half-block mode.
    pub(super) fn paint(
        &self,
        canvas: &mut RgbaImage,
        origin: (u32, u32),
        size: (u32, u32),
        mode: SixelRenderMode,
    ) {
        let (cw, ch) = size;
        let (width, height) = canvas.dimensions();
        let left = f64::from(self.col) * f64::from(cw);
        let top = f64::from(self.row) * f64::from(ch);
        for dy in 0..ch {
            for dx in 0..cw {
                let (x, y) = if mode == SixelRenderMode::HalfBlocks {
                    let half = if dy < ch / 2 { 0.25 } else { 0.75 };
                    (f64::from(cw) / 2.0, f64::from(ch) * half)
                } else {
                    (f64::from(dx) + 0.5, f64::from(dy) + 0.5)
                };
                if let Some((rgb, alpha)) = self.sample((left + x, top + y), size) {
                    let (px, py) = (origin.0 + dx, origin.1 + dy);
                    blend_rgba_pixel(canvas, px, py, rgb, alpha, width, height);
                }
            }
        }
    }
}
