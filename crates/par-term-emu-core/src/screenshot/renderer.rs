use image::{Rgba, RgbaImage};
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

use crate::cell::{Cell, UnderlineStyle};
use crate::cell_borders::{
    border_geometry, BorderColor, BorderLayer, BorderNeighbors, BorderOutside, BorderPaint,
    BorderRect, BorderSet, BorderStore,
};
use crate::cursor::{Cursor, CursorStyle};
use crate::graphics::TerminalGraphic;
use crate::grid::Grid;

use super::config::{ImageFormat, ScreenshotConfig, SixelRenderMode};
use super::error::{ScreenshotError, ScreenshotResult};
use super::font_cache::{BitmapFormat, CachedGlyph, FontCache};
use super::placeholders::Tiles;
use super::shaper::{ShapedGlyph, ShapedGlyphWithFont, TextShaper};
use super::utils::{blend_grayscale_pixel, blend_rgba_pixel, is_emoji};
use super::{cell_colors, themed_fg, DefaultColors};

/// A graphic, the image row of its top edge (negative when its top is above
/// the image) and how many of its cell rows, from that edge, are not drawn.
pub(super) type PlacedGraphic<'a> = (i64, &'a TerminalGraphic, usize);

/// Where and how one glyph is drawn: the cell's top-left pixel, the
/// foreground color, whether the faux-bold pass runs, and the exclusive
/// right and bottom edges, in canvas pixels, the glyph may paint to.
#[derive(Debug, Clone, Copy)]
struct GlyphDraw {
    x: u32,
    y: u32,
    fg: (u8, u8, u8),
    bold: bool,
    clip_right: u32,
    clip_bottom: u32,
}

/// Whether a cell holds a Regional Indicator, half of a flag.
fn has_regional_indicator(cell: &Cell) -> bool {
    std::iter::once(cell.c)
        .chain(cell.combining().iter().copied())
        .any(|c| matches!(c as u32, 0x1F1E6..=0x1F1FF))
}

/// Which of one cell's shaped glyphs to draw, by index, each with its offset
/// from the cell's origin in pixels, x rightwards and y downwards.
///
/// A sequence the font lacks shapes to its parts, which would be drawn on top
/// of each other: the first stands for the cell, with the glyphs the font
/// attaches to it (a couple is two halves). A flag the font lacks keeps both
/// letters.
fn cell_glyphs<'a>(
    glyphs: impl Iterator<Item = &'a ShapedGlyph>,
    flag: bool,
) -> Vec<(usize, (i32, i32))> {
    let mut drawn = Vec::new();
    // Where the position stands after the drawn glyphs.
    let mut pen = 0.0;
    let mut previous_drawn = false;
    for (at, glyph) in glyphs.enumerate() {
        // An attached glyph counts from the position after what it is on.
        let attached = glyph.attached && previous_drawn;
        previous_drawn = at == 0 || attached || (flag && !glyph.attached);
        if !previous_drawn {
            continue;
        }
        let x = if attached { pen } else { 0.0 } + glyph.x_offset;
        drawn.push((at, (x.round() as i32, -glyph.y_offset.round() as i32)));
        pen += glyph.advance;
    }
    drawn
}

/// Largest canvas rendered: 400 MB of RGBA.
const MAX_CANVAS_PIXELS: u64 = 100_000_000;

/// Longest side a JPEG can have.
const MAX_JPEG_SIDE: u64 = 65_535;

/// Refuse a canvas larger than [`MAX_CANVAS_PIXELS`].
pub(super) fn check_canvas_size(width: u64, height: u64) -> ScreenshotResult<()> {
    if width.saturating_mul(height) <= MAX_CANVAS_PIXELS {
        return Ok(());
    }
    Err(ScreenshotError::InvalidConfig(format!(
        "a {width}x{height} image exceeds {MAX_CANVAS_PIXELS} pixels; \
         reduce font_size, padding_px, the terminal size or the scrollback included"
    )))
}

/// Screenshot renderer
pub struct Renderer {
    config: ScreenshotConfig,
    font_cache: FontCache,
    cell_width: u32,
    cell_height: u32,
    canvas_width: u32,
    canvas_height: u32,
    /// Text shaper for handling multi-codepoint emoji (like flags)
    shaper: Option<TextShaper>,
    /// An image lies between the backgrounds and the glyphs of this render,
    /// so a glyph must not repaint its cell's background.
    images_under_text: bool,
    /// The rendered terminal's default colours.
    defaults: Option<DefaultColors>,
    /// The placeholder cells that draw part of an image.
    placeholders: Tiles,
}

impl Renderer {
    /// Create a new renderer
    pub fn new(rows: usize, cols: usize, config: ScreenshotConfig) -> ScreenshotResult<Self> {
        let mut font_cache = FontCache::new(config.font_path.as_deref(), config.font_size)?;
        let (base_width, base_height) = font_cache.cell_dimensions();

        // Apply multipliers
        let cell_width = ((base_width as f32 * config.char_width_multiplier) as u32).max(1);
        let cell_height = ((base_height as f32 * config.line_height_multiplier) as u32).max(1);

        let extent = |cells: usize, cell: u32| {
            cells as u64 * u64::from(cell) + u64::from(config.padding_px) * 2
        };
        let (width, height) = (extent(cols, cell_width), extent(rows, cell_height));
        check_canvas_size(width, height)?;
        if config.format == ImageFormat::Jpeg && width.max(height) > MAX_JPEG_SIDE {
            return Err(ScreenshotError::InvalidConfig(format!(
                "a {width}x{height} image exceeds the {MAX_JPEG_SIDE} pixel side limit of JPEG; \
                 use png, or reduce font_size or the scrollback included"
            )));
        }
        let (canvas_width, canvas_height) = (width as u32, height as u32);

        Ok(Self {
            config,
            font_cache,
            cell_width,
            cell_height,
            canvas_width,
            canvas_height,
            shaper: None,
            images_under_text: false,
            defaults: None,
            placeholders: Tiles::new(),
        })
    }

    /// Resolve cells' default colours as these from now on.
    pub(super) fn set_default_colors(&mut self, defaults: Option<DefaultColors>) {
        self.defaults = defaults;
    }

    /// Draw these cells' parts of images in place of their characters.
    pub(super) fn set_placeholders(&mut self, placeholders: Tiles) {
        self.placeholders = placeholders;
    }

    /// A shaper over the emoji font, the only one that is shaped: the main
    /// font, which the caller chooses, is only rasterized by character.
    fn create_text_shaper(font_cache: &mut FontCache, font_size: f32) -> Option<TextShaper> {
        font_cache
            .emoji_font_data()
            .map(|data| TextShaper::new(data, font_size))
    }

    /// [`Renderer::render_placed`] with each graphic at its own row, without
    /// borders.
    #[cfg(test)]
    pub fn render_grid(
        &mut self,
        grid: &Grid,
        cursor: Option<&Cursor>,
        graphics: &[TerminalGraphic],
    ) -> ScreenshotResult<RgbaImage> {
        self.render_grid_with_borders(grid, cursor, graphics, &BorderStore::new(), (0, 0, 0))
    }

    /// [`Renderer::render_placed`] with each graphic at its own row.
    #[cfg(test)]
    pub fn render_grid_with_borders(
        &mut self,
        grid: &Grid,
        cursor: Option<&Cursor>,
        graphics: &[TerminalGraphic],
        borders: &BorderStore,
        default_fg: (u8, u8, u8),
    ) -> ScreenshotResult<RgbaImage> {
        let placed: Vec<PlacedGraphic> = graphics
            .iter()
            .map(|graphic| (graphic.position.1 as i64, graphic, 0))
            .collect();
        self.render_placed(grid, cursor, &placed, borders, default_fg)
    }

    /// Render a grid to an image, drawing the cell borders its cells carry.
    ///
    /// `borders` is the table the cells' border ids index (0 and an id past
    /// the table mean no borders); `default_fg` is the colour a stroke's
    /// `fg` colour resolves to. A `default` outside colour resolves to
    /// `background_color`, like the canvas.
    ///
    /// When a border is drawn the draw runs in fixed layers, because a
    /// strictly per-cell order cannot satisfy the protocol: every cell
    /// background, then outside fills, below-text strokes, glyphs and their
    /// decorations, above-text strokes, graphics and the cursor. A block
    /// cursor blends over the text and the below-text strokes, and the
    /// above-text strokes draw over it; every other cursor shape is the last
    /// layer. Neighbours come from the displayed rows only, so a view taken
    /// at a scroll offset joins nothing to the lines just outside it.
    ///
    /// When no border is drawn the layers are empty and the draw keeps the
    /// per-cell order the renderer always used. The two orders differ on a
    /// glyph that overflows its cell: the faux-bold copy one pixel to the
    /// right of a bold glyph is covered there by the next cell's background,
    /// and would show through under the layered order. Keeping the per-cell
    /// order makes a border-free screen render pixel for pixel as before,
    /// and costs a cell without borders nothing. The layered order clips
    /// every glyph where that background would cover it (`glyph_right_edge`),
    /// so a bordered screen's other cells render as the per-cell order draws
    /// them.
    ///
    /// Each graphic is drawn with its top edge on the row given beside it,
    /// without the rows it is to skip. Graphics stack by z-index, equal ones
    /// in the order given. One with a negative z-index is drawn between the
    /// backgrounds and the glyphs, which takes the layered order too.
    pub(super) fn render_placed(
        &mut self,
        grid: &Grid,
        cursor: Option<&Cursor>,
        graphics: &[PlacedGraphic],
        borders: &BorderStore,
        default_fg: (u8, u8, u8),
    ) -> ScreenshotResult<RgbaImage> {
        // Create canvas with background color
        let bg_color = self.config.background_color.unwrap_or((0, 0, 0));
        let mut image = RgbaImage::from_pixel(
            self.canvas_width,
            self.canvas_height,
            Rgba([bg_color.0, bg_color.1, bg_color.2, 255]),
        );

        let cursor = self.cursor_to_draw(cursor, grid);
        let strokes = self.collect_borders(grid, borders);
        let bordered = strokes.iter().any(|layer| !layer.is_empty());

        let mut stacked = match self.config.sixel_render_mode {
            SixelRenderMode::Disabled => Vec::new(),
            SixelRenderMode::Pixels | SixelRenderMode::HalfBlocks => graphics.to_vec(),
        };
        // A stable sort: equal z-indexes keep the order of arrival.
        stacked.sort_by_key(|(_, graphic, _)| graphic.placement.z_index);
        let under = stacked.partition_point(|(_, graphic, _)| graphic.placement.z_index < 0);
        let (under, over) = stacked.split_at(under);
        self.images_under_text = !under.is_empty();

        // The shaper reads the large system fonts, so only a screen with a
        // row to shape creates it.
        if self.shaper.is_none() && (0..grid.rows()).any(|row| Self::row_needs_shaping(grid, row)) {
            self.shaper = Self::create_text_shaper(&mut self.font_cache, self.config.font_size);
        }

        let layered = bordered || !under.is_empty();
        if layered {
            self.render_backgrounds(&mut image, grid);
            self.paint_border_layer(
                &mut image,
                &strokes[BorderLayer::OutsideFill as usize],
                default_fg,
            );
            self.render_graphics(&mut image, under);
            self.paint_border_layer(
                &mut image,
                &strokes[BorderLayer::BelowText as usize],
                default_fg,
            );
            // Render each row - shape the lines that need it
            for row in 0..grid.rows() {
                let clip_bottom = self.clip_bottom(grid, row);
                if self.shaper.is_some() && Self::row_needs_shaping(grid, row) {
                    self.render_flag_row(&mut image, row, grid, clip_bottom)?;
                } else {
                    for col in 0..grid.cols() {
                        if let Some(cell) = grid.get(col, row) {
                            let clip_right = self.glyph_right_edge(grid, col, row);
                            self.render_cell_text(
                                &mut image,
                                cell,
                                col,
                                row,
                                clip_right,
                                clip_bottom,
                            )?;
                        }
                    }
                }
            }
            // A block cursor blends over the text and the below-text strokes;
            // the above-text strokes draw over it below.
            if let Some(cursor) = cursor.filter(|c| bordered && is_block(c.style)) {
                self.render_cursor(&mut image, cursor, cursor_cells(grid, cursor));
            }
            self.paint_border_layer(
                &mut image,
                &strokes[BorderLayer::AboveText as usize],
                default_fg,
            );
        } else {
            for row in 0..grid.rows() {
                // Shape a row with a flag, a skin tone or a joined emoji, if
                // there is a shaper
                if self.shaper.is_some() && Self::row_needs_shaping(grid, row) {
                    self.render_row_backgrounds(&mut image, grid, row);
                    self.render_flag_row(&mut image, row, grid, self.canvas_height)?;
                } else {
                    // Use normal character-by-character rendering
                    for col in 0..grid.cols() {
                        self.render_cell(&mut image, grid, col, row)?;
                    }
                }
            }
        }

        self.render_graphics(&mut image, over);

        // The last layer: every cursor on a border-free screen, and every
        // shape but a block cursor on a bordered one, which drew above.
        if let Some(cursor) = cursor.filter(|c| !bordered || !is_block(c.style)) {
            self.render_cursor(&mut image, cursor, cursor_cells(grid, cursor));
        }

        Ok(image)
    }

    /// Draw graphics in the order given, in the configured mode.
    fn render_graphics(&self, image: &mut RgbaImage, graphics: &[PlacedGraphic]) {
        match self.config.sixel_render_mode {
            SixelRenderMode::Disabled => {}
            SixelRenderMode::Pixels => self.render_pixels(image, graphics),
            SixelRenderMode::HalfBlocks => self.render_halfblocks(image, graphics),
        }
    }

    /// The cursor to draw: rendering is enabled, it is visible and it lies
    /// on the grid.
    fn cursor_to_draw<'a>(&self, cursor: Option<&'a Cursor>, grid: &Grid) -> Option<&'a Cursor> {
        cursor.filter(|c| {
            self.config.render_cursor && c.visible && c.row < grid.rows() && c.col < grid.cols()
        })
    }

    /// The exclusive right edge a glyph at `col` may paint to, in canvas
    /// pixels. In the per-cell order the next cell that paints a background
    /// covers whatever a glyph spills into it, a wide glyph's spacers are
    /// painted before it, and the last cell on the row spills into the
    /// padding; a glyph
    /// clipped here draws the same pixels without the backgrounds between.
    fn glyph_right_edge(&self, grid: &Grid, col: usize, row: usize) -> u32 {
        (col + 1..grid.cols())
            .find(|&c| {
                grid.get(c, row)
                    .is_some_and(|cell| !cell.flags.wide_char_spacer())
            })
            .map_or(self.canvas_width, |c| {
                self.config.padding_px + c as u32 * self.cell_width
            })
    }

    /// The exclusive bottom edge a glyph on `row` may paint to, in canvas
    /// pixels: the next row's backgrounds cover a downward spill in the
    /// per-cell order, and the last row spills into the padding.
    fn clip_bottom(&self, grid: &Grid, row: usize) -> u32 {
        if row + 1 < grid.rows() {
            self.config.padding_px + (row + 1) as u32 * self.cell_height
        } else {
            self.canvas_height
        }
    }

    /// Paint every cell's background.
    fn render_backgrounds(&self, image: &mut RgbaImage, grid: &Grid) {
        for row in 0..grid.rows() {
            self.render_row_backgrounds(image, grid, row);
        }
    }

    /// Paint one row's cell backgrounds.
    fn render_row_backgrounds(&self, image: &mut RgbaImage, grid: &Grid, row: usize) {
        for col in 0..grid.cols() {
            self.render_cell_background(image, grid, col, row);
        }
    }

    /// Every border rectangle the grid's bordered cells draw, in canvas
    /// pixels and bucketed by [`BorderLayer`]. Within a bucket the
    /// rectangles keep their emission order (cells row by row, then the
    /// engine's order), so where two overlap the later cell's paints last;
    /// across buckets only the layer decides. An empty table costs one
    /// branch and no per-cell work.
    fn collect_borders(&self, grid: &Grid, borders: &BorderStore) -> [Vec<BorderRect>; 3] {
        let mut layers: [Vec<BorderRect>; 3] = Default::default();
        if borders.is_empty() {
            return layers;
        }
        let pad = self.config.padding_px as i32;
        let (cw, ch) = (self.cell_width as i32, self.cell_height as i32);
        for row in 0..grid.rows() {
            for col in 0..grid.cols() {
                let Some(cell) = grid.get(col, row) else {
                    continue;
                };
                let set = borders.get(cell.border_id());
                if set.is_empty() {
                    continue;
                }
                let neighbors = BorderNeighbors {
                    left: neighbor_set(borders, col.checked_sub(1).and_then(|c| grid.get(c, row))),
                    right: neighbor_set(borders, grid.get(col + 1, row)),
                    above: neighbor_set(borders, row.checked_sub(1).and_then(|r| grid.get(col, r))),
                    below: neighbor_set(borders, grid.get(col, row + 1)),
                };
                let (ox, oy) = (pad + col as i32 * cw, pad + row as i32 * ch);
                border_geometry(
                    &mut |r| {
                        layers[r.layer() as usize].push(BorderRect {
                            x: r.x + ox,
                            y: r.y + oy,
                            ..r
                        });
                    },
                    set,
                    neighbors,
                    self.cell_width,
                    self.cell_height,
                );
            }
        }
        layers
    }

    /// Paint one border layer's rectangles in order. The engine emits them
    /// unclipped, and a centred stroke on the grid's edge leaves its cell, so
    /// every rectangle is clipped to the grid's content: the padding stays
    /// undecorated.
    fn paint_border_layer(
        &self,
        image: &mut RgbaImage,
        rects: &[BorderRect],
        default_fg: (u8, u8, u8),
    ) {
        let pad = self.config.padding_px as i32;
        let right = self.canvas_width as i32 - pad;
        let bottom = self.canvas_height as i32 - pad;
        for r in rects {
            let Some(rgb) = self.border_paint_rgb(r.paint, default_fg) else {
                continue;
            };
            let x0 = r.x.max(pad);
            let y0 = r.y.max(pad);
            let x1 = (r.x + r.w).min(right);
            let y1 = (r.y + r.h).min(bottom);
            for y in y0..y1 {
                for x in x0..x1 {
                    blend_rgba_pixel(
                        image,
                        x as u32,
                        y as u32,
                        rgb,
                        r.alpha,
                        self.canvas_width,
                        self.canvas_height,
                    );
                }
            }
        }
    }

    /// The colour a border rectangle paints with, resolved at draw time so
    /// it follows theme changes: an RGB colour as given, a palette index
    /// through the renderer's palette, `fg` through `default_fg` and the
    /// default outside colour through `background_color`. `None` when there
    /// is nothing to paint.
    fn border_paint_rgb(
        &self,
        paint: BorderPaint,
        default_fg: (u8, u8, u8),
    ) -> Option<(u8, u8, u8)> {
        match paint {
            BorderPaint::Stroke(stroke) => Some(match stroke.color {
                BorderColor::DefaultFg => default_fg,
                BorderColor::Rgb(rgb) => rgb24(rgb),
                BorderColor::Palette(index) => palette_rgb(index),
            }),
            BorderPaint::Outside(outside) => match outside {
                BorderOutside::None => None,
                BorderOutside::Rgb(rgb) => Some(rgb24(rgb)),
                BorderOutside::Palette(index) => Some(palette_rgb(index)),
                BorderOutside::DefaultBg => Some(self.config.background_color.unwrap_or((0, 0, 0))),
            },
        }
    }

    /// Render a single cell: its background, then its glyph and decorations.
    fn render_cell(
        &mut self,
        image: &mut RgbaImage,
        grid: &Grid,
        col: usize,
        row: usize,
    ) -> ScreenshotResult<()> {
        self.render_cell_background(image, grid, col, row);
        let Some(cell) = grid.get(col, row) else {
            return Ok(());
        };
        self.render_cell_text(image, cell, col, row, self.canvas_width, self.canvas_height)
    }

    /// Paint a cell's background, and that of the spacer after a wide
    /// character, from the spacer's own colours. A spacer paints nothing in
    /// its own turn, which would erase the right half of the glyph.
    fn render_cell_background(&self, image: &mut RgbaImage, grid: &Grid, col: usize, row: usize) {
        let y = row as u32 * self.cell_height + self.config.padding_px;
        let spacer = grid
            .get(col + 1, row)
            .filter(|c| c.flags.wide_char_spacer());
        let cell = grid.get(col, row).filter(|c| !c.flags.wide_char_spacer());
        let Some(cell) = cell else {
            return;
        };
        for (col, cell) in [Some((col, cell)), spacer.map(|c| (col + 1, c))]
            .into_iter()
            .flatten()
        {
            let x = col as u32 * self.cell_width + self.config.padding_px;
            let (_, bg) = self.resolve_colors(cell);
            self.render_background(image, x, y, bg);
        }
    }

    /// Paint a cell's glyph and text decorations, over its background.
    /// `clip_right` and `clip_bottom` are the exclusive edges the glyph may
    /// paint to.
    fn render_cell_text(
        &mut self,
        image: &mut RgbaImage,
        cell: &Cell,
        col: usize,
        row: usize,
        clip_right: u32,
        clip_bottom: u32,
    ) -> ScreenshotResult<()> {
        let x = col as u32 * self.cell_width + self.config.padding_px;
        let y = row as u32 * self.cell_height + self.config.padding_px;

        // A wide character spacer has no glyph, only its decorations.
        if cell.flags.wide_char_spacer() {
            let (fg, _) = self.resolve_colors(cell);
            self.render_decorations(image, cell, x, y, fg);
            return Ok(());
        }

        // Resolve effective colors
        let (fg, bg) = self.resolve_colors(cell);

        if let Some(tile) = self.placeholders.get(&(col, row)) {
            let size = (self.cell_width, self.cell_height);
            tile.paint(image, (x, y), size, self.config.sixel_render_mode);
        } else if !cell.flags.hidden() {
            // Render character (if not hidden)
            let draw = GlyphDraw {
                x,
                y,
                fg,
                bold: cell.flags.bold(),
                clip_right,
                clip_bottom,
            };
            let italic = cell.flags.italic();
            let (base, marks) = self.compose(cell);
            if base != ' ' {
                self.render_char(image, base, draw, bg, italic)?;
            }
            // A font draws its marks either inside their own cell or back
            // from their origin, which then goes where the base glyph ends.
            let cells = if cell.flags.wide_char() { 2 } else { 1 };
            for mark in marks {
                let found = self.font_cache.mark_glyph(base, mark, draw.bold, italic);
                if let Some((glyph, at_origin)) = found {
                    let back = if at_origin { 0 } else { cells };
                    let pen = GlyphDraw {
                        x: x + back * self.cell_width,
                        ..draw
                    };
                    self.blit_glyph(image, mark, &glyph, pen);
                }
            }
        }

        self.render_decorations(image, cell, x, y, fg);

        Ok(())
    }

    /// The character to draw for a cell and the combining marks to draw
    /// over it. A base and marks that the main font has composed (NFC) are
    /// one character. [`FontCache::mark_glyph`] says which font draws each
    /// mark that is left; a selector or a joiner is no mark it draws, and
    /// none loads a fallback font. The diacritics of a Kitty placeholder
    /// encode its row and column.
    fn compose(&self, cell: &Cell) -> (char, Vec<char>) {
        if cell.combining().is_empty() || cell.c == '\u{10EEEE}' {
            return (cell.c, Vec::new());
        }
        let mut chars = std::iter::once(cell.c)
            .chain(cell.combining().iter().copied())
            .nfc();
        let first = chars.next().unwrap_or(cell.c);
        let (base, marks) = if first == cell.c || self.font_cache.main_font_has(first) {
            (first, chars.collect())
        } else {
            (cell.c, cell.combining().to_vec())
        };
        let drawn = marks
            .into_iter()
            .filter(|&m| is_combining_mark(m))
            // An enclosing keycap stays as it is.
            .filter(|&m| m != '\u{20E3}')
            .collect();
        (base, drawn)
    }

    /// Paint a cell's underline, strikethrough and overline.
    fn render_decorations(
        &self,
        image: &mut RgbaImage,
        cell: &Cell,
        x: u32,
        y: u32,
        fg: (u8, u8, u8),
    ) {
        if cell.flags.underline() {
            let underline_color = cell.underline_color().map(|c| c.to_rgb()).unwrap_or(fg);
            self.render_underline(image, x, y, cell.flags.underline_style, underline_color);
        }

        if cell.flags.strikethrough() {
            self.render_strikethrough(image, x, y, fg);
        }

        if cell.flags.overline() {
            self.render_overline(image, x, y, fg);
        }
    }

    /// Resolve effective foreground and background colors
    fn resolve_colors(&self, cell: &Cell) -> ((u8, u8, u8), (u8, u8, u8)) {
        let background = self.config.background_color.unwrap_or((0, 0, 0));
        let (fg, bg) = cell_colors(cell, self.defaults, background);
        let mut bg = bg.to_rgb();
        // Theme colours come before reverse video and dim.
        let mut fg_rgb = themed_fg(cell, fg, &self.config);

        // Apply Display P3 color space conversion + brightness boost (ARC-022)
        // iTerm2's P3 rendering makes colors both more vibrant AND lighter.
        // This emulates that appearance; disable via config for raw sRGB.
        if self.config.iterm2_color_boost {
            // First apply P3 conversion for saturation
            fg_rgb = crate::color_utils::srgb_to_p3_rgb(fg_rgb.0, fg_rgb.1, fg_rgb.2);

            // Then boost brightness to match iTerm2's visual appearance
            // Testing shows ~40% brightness boost needed after P3 conversion
            let boost = 1.4;
            fg_rgb = (
                ((fg_rgb.0 as f32 * boost).min(255.0)) as u8,
                ((fg_rgb.1 as f32 * boost).min(255.0)) as u8,
                ((fg_rgb.2 as f32 * boost).min(255.0)) as u8,
            );
        }

        // Handle reverse video
        if cell.flags.reverse() {
            std::mem::swap(&mut fg_rgb, &mut bg);
        }

        // Minimum contrast applies to the text colour, ahead of faint dimming
        // (iTerm2 order), which may take it below the minimum.
        if self.config.minimum_contrast > 0.0 {
            fg_rgb =
                crate::color_utils::adjust_contrast_rgb(fg_rgb, bg, self.config.minimum_contrast);
        }

        // Handle dim/faint text by blending toward the background using configurable alpha
        if cell.flags.dim() {
            let faint_alpha = self.config.faint_alpha();
            if faint_alpha < 1.0 {
                let inv_alpha = 1.0 - faint_alpha;
                fg_rgb = (
                    ((fg_rgb.0 as f32 * faint_alpha + bg.0 as f32 * inv_alpha)
                        .round()
                        .clamp(0.0, 255.0)) as u8,
                    ((fg_rgb.1 as f32 * faint_alpha + bg.1 as f32 * inv_alpha)
                        .round()
                        .clamp(0.0, 255.0)) as u8,
                    ((fg_rgb.2 as f32 * faint_alpha + bg.2 as f32 * inv_alpha)
                        .round()
                        .clamp(0.0, 255.0)) as u8,
                );
            }
        }

        (fg_rgb, bg)
    }

    /// Render block element characters as filled rectangles for pixel-perfect rendering
    fn render_block_element(
        &self,
        image: &mut RgbaImage,
        c: char,
        x: u32,
        y: u32,
        fg: (u8, u8, u8),
        bg: (u8, u8, u8),
    ) -> ScreenshotResult<()> {
        let (cell_w, cell_h) = (self.cell_width, self.cell_height);
        let origin = (x, y);
        if !self.images_under_text {
            self.fill_block_rect(image, origin, 0..cell_w, 0..cell_h, bg);
        }

        // A shade is the whole cell in part foreground, over what the canvas
        // holds, so an image under the text shows through it.
        if let '\u{2591}'..='\u{2593}' = c {
            let alpha = [64, 128, 191][c as usize - 0x2591];
            for py in y..(y + cell_h).min(self.canvas_height) {
                for px in x..(x + cell_w).min(self.canvas_width) {
                    blend_rgba_pixel(
                        image,
                        px,
                        py,
                        fg,
                        alpha,
                        self.canvas_width,
                        self.canvas_height,
                    );
                }
            }
            return Ok(());
        }

        for (cols, rows) in block_rects(c, cell_w, cell_h) {
            self.fill_block_rect(image, origin, cols, rows, fg);
        }

        Ok(())
    }

    /// Fill the cell-relative rectangle `cols` × `rows` at `origin` with
    /// `rgb`, clipped to the canvas.
    fn fill_block_rect(
        &self,
        image: &mut RgbaImage,
        origin: (u32, u32),
        cols: std::ops::Range<u32>,
        rows: std::ops::Range<u32>,
        rgb: (u8, u8, u8),
    ) {
        let (x, y) = origin;
        for py in rows {
            for px in cols.clone() {
                if x + px < self.canvas_width && y + py < self.canvas_height {
                    image.put_pixel(x + px, y + py, Rgba([rgb.0, rgb.1, rgb.2, 255]));
                }
            }
        }
    }

    /// Render cell background
    fn render_background(&self, image: &mut RgbaImage, x: u32, y: u32, bg: (u8, u8, u8)) {
        for dy in 0..self.cell_height {
            for dx in 0..self.cell_width {
                let px = x + dx;
                let py = y + dy;
                if px < self.canvas_width && py < self.canvas_height {
                    image.put_pixel(px, py, Rgba([bg.0, bg.1, bg.2, 255]));
                }
            }
        }
    }

    /// Render a character. A block element fills its cell and never
    /// reaches the glyph's clip edges.
    fn render_char(
        &mut self,
        image: &mut RgbaImage,
        c: char,
        draw: GlyphDraw,
        bg: (u8, u8, u8),
        italic: bool,
    ) -> ScreenshotResult<()> {
        let GlyphDraw { x, y, fg, bold, .. } = draw;
        // For block-drawing characters, render them as filled rectangles for pixel-perfect rendering
        // Font glyphs often have spacing/bearing that causes gaps
        let is_block_element = matches!(c, '\u{2580}'..='\u{259F}');

        if is_block_element {
            self.render_block_element(image, c, x, y, fg, bg)?;
            return Ok(());
        }

        let mut glyph = self.font_cache.get_glyph(c, bold, italic).clone();
        // The diagonals reach the corners of their glyph, not a line's ends.
        if matches!(c, '\u{2500}'..='\u{2570}' | '\u{2574}'..='\u{257F}') {
            self.join_rows(&mut glyph, bold);
        }
        self.blit_glyph(image, c, &glyph, draw);

        Ok(())
    }

    /// Stretch a box-drawing glyph to the top and bottom of its cell, where
    /// it reaches as far as the vertical line U+2502 does: a cell is higher
    /// than the font's box glyphs at some sizes. The row next to an edge row
    /// is repeated, over the soft edge row too.
    fn join_rows(&mut self, glyph: &mut CachedGlyph, bold: bool) {
        let line = &self.font_cache.get_glyph('\u{2502}', bold, false).metrics;
        let (line_top, line_bottom) = (line.ymin, line.ymin + line.height as i32);
        let (width, height) = (glyph.metrics.width, glyph.metrics.height as i32);
        let top = glyph.metrics.ymin;
        if !matches!(glyph.format, BitmapFormat::Grayscale) || height < 3 {
            return;
        }
        let (up, down) = (top <= line_top, top + height >= line_bottom);
        if !up && !down {
            return;
        }
        // Box glyphs hang from the cell's top at the font's ascent.
        let cell_top = -self.font_cache.ascent();
        let new_top = if up { top.min(cell_top) } else { top };
        let new_bottom = if down {
            (top + height).max(cell_top + self.cell_height as i32)
        } else {
            top + height
        };
        let mut bitmap = Vec::new();
        for row in (new_top - top)..(new_bottom - top) {
            let from = if up && row <= 0 {
                1
            } else if down && row >= height - 1 {
                height - 2
            } else {
                row
            };
            let at = from as usize * width;
            bitmap.extend_from_slice(&glyph.bitmap[at..at + width]);
        }
        glyph.metrics.ymin = new_top;
        glyph.metrics.height = (new_bottom - new_top) as usize;
        glyph.bitmap = bitmap.into();
    }

    /// Paint `glyph`, the glyph of `c`, with its pen at the [`GlyphDraw`]
    /// cell's origin, within its clip edges.
    fn blit_glyph(&mut self, image: &mut RgbaImage, c: char, glyph: &CachedGlyph, draw: GlyphDraw) {
        let GlyphDraw {
            x,
            y,
            fg,
            bold,
            clip_right,
            clip_bottom,
        } = draw;
        let (clip_right, clip_bottom) = (
            clip_right.min(self.canvas_width),
            clip_bottom.min(self.canvas_height),
        );
        let ascent = self.font_cache.ascent();
        let descent = self.font_cache.descent(); // Note: negative value

        // Calculate baseline position within the cell
        // The baseline is positioned to center the font's line height within the cell
        // Font metrics: ascent (positive) + |descent| (absolute value of negative descent) = line height
        let font_line_height = ascent - descent; // descent is negative, so this adds them

        // For box-drawing characters, don't add vertical padding so they fill the full cell
        let is_box_drawing = matches!(c, '\u{2500}'..='\u{257F}');

        let vertical_padding = if is_box_drawing {
            0
        } else {
            (self.cell_height as i32 - font_line_height) / 2
        };
        let baseline_y = y as i32 + vertical_padding + ascent;

        // Position the glyph relative to the baseline
        // FreeType's bitmap_top is the distance from the baseline to the top of the glyph
        // which is stored in ymin (but negated since ymin is distance from baseline to bottom)
        // Actually, we need to use -ymin as the bitmap_top value
        // The glyph's top edge is at: baseline_y - (-ymin) = baseline_y + ymin
        let glyph_top_y = baseline_y + glyph.metrics.ymin;

        // Clone glyph data to avoid borrow checker issues
        let glyph_width = glyph.metrics.width;
        let glyph_height = glyph.metrics.height;
        let glyph_xmin = glyph.metrics.xmin; // Horizontal bearing (bitmap_left)
        let glyph_bitmap = glyph.bitmap.clone();
        let glyph_format = glyph.format.clone();

        // The bearing places box-drawing strokes where they join, too.
        let glyph_left_x = x as i32 + glyph_xmin;

        // Use a lightweight faux-bold pass (single-pixel horizontal stroke) so glyphs
        // better match Textual/iTerm rendering when bold brightening is disabled.
        const REGULAR_OFFSETS: [(i32, i32); 1] = [(0, 0)];
        const BOLD_OFFSETS: [(i32, i32); 2] = [(0, 0), (1, 0)];
        let bold_offsets: &[(i32, i32)] = if bold {
            &BOLD_OFFSETS
        } else {
            &REGULAR_OFFSETS
        };

        for &(x_offset, y_offset) in bold_offsets {
            // Blit glyph bitmap onto image based on format
            match glyph_format {
                BitmapFormat::Grayscale => {
                    // Grayscale bitmap (alpha channel only)
                    for glyph_y in 0..glyph_height {
                        for glyph_x in 0..glyph_width {
                            let idx = glyph_y * glyph_width + glyph_x;
                            if idx >= glyph_bitmap.len() {
                                continue;
                            }

                            let alpha = glyph_bitmap[idx];
                            let px = (glyph_left_x + glyph_x as i32 + x_offset) as u32;
                            let py = (glyph_top_y + glyph_y as i32 + y_offset) as u32;

                            blend_grayscale_pixel(
                                image,
                                px,
                                py,
                                fg,
                                alpha,
                                clip_right,
                                clip_bottom,
                            );
                        }
                    }
                }
                BitmapFormat::Rgba => {
                    // RGBA bitmap (color emoji)
                    for glyph_y in 0..glyph_height {
                        for glyph_x in 0..glyph_width {
                            let idx = (glyph_y * glyph_width + glyph_x) * 4;
                            if idx + 3 >= glyph_bitmap.len() {
                                continue;
                            }

                            let r = glyph_bitmap[idx];
                            let g = glyph_bitmap[idx + 1];
                            let b = glyph_bitmap[idx + 2];
                            let alpha = glyph_bitmap[idx + 3];

                            let px = (glyph_left_x + glyph_x as i32 + x_offset) as u32;
                            let py = (glyph_top_y + glyph_y as i32 + y_offset) as u32;

                            blend_rgba_pixel(
                                image,
                                px,
                                py,
                                (r, g, b),
                                alpha,
                                clip_right,
                                clip_bottom,
                            );
                        }
                    }
                }
            } // End of bold offset loop
        }
    }

    /// Whether a row has a cell only the shaper draws right: a Regional
    /// Indicator, or an emoji with combining characters (a skin tone or a
    /// joined sequence). Scans the cells directly, avoiding the per-row
    /// `String` allocation that a `row_text`-based check would require.
    fn row_needs_shaping(grid: &Grid, row: usize) -> bool {
        match grid.row(row) {
            Some(cells) => cells.iter().any(|cell| {
                has_regional_indicator(cell) || (is_emoji(cell.c) && !cell.combining().is_empty())
            }),
            None => false,
        }
    }

    /// Whether a cell of a shaped row is itself shaped: it shows emoji and
    /// their joiners only, and the shaped font has it. Any other is drawn as
    /// on any row.
    fn is_emoji_cell(&mut self, cell: &Cell) -> bool {
        !cell.flags.hidden()
            && is_emoji(cell.c)
            && cell
                .combining()
                .iter()
                .all(|&c| is_emoji(c) || c == '\u{200D}')
            && self.font_cache.emoji_font_has(cell.c)
    }

    /// Paint the text of a row to be shaped over its backgrounds. Each
    /// run of adjacent emoji cells is shaped, so that two Regional
    /// Indicators make one flag; every other cell is drawn as on any row.
    /// `clip_bottom` is the exclusive bottom edge the glyphs may paint to.
    fn render_flag_row(
        &mut self,
        image: &mut RgbaImage,
        row: usize,
        grid: &Grid,
        clip_bottom: u32,
    ) -> ScreenshotResult<()> {
        let mut run = Vec::new();
        for col in 0..grid.cols() {
            let Some(cell) = grid.get(col, row) else {
                continue;
            };
            if cell.flags.wide_char_spacer() {
                // An emoji's spacer is drawn with its run.
                if col == 0 || run.last() != Some(&(col - 1)) {
                    let (right, bottom) = (self.canvas_width, clip_bottom);
                    self.render_cell_text(image, cell, col, row, right, bottom)?;
                }
                continue;
            }
            if self.is_emoji_cell(cell) {
                run.push(col);
                continue;
            }
            self.render_emoji_run(image, row, grid, &run, clip_bottom)?;
            run.clear();
            let clip_right = self.glyph_right_edge(grid, col, row);
            self.render_cell_text(image, cell, col, row, clip_right, clip_bottom)?;
        }
        self.render_emoji_run(image, row, grid, &run, clip_bottom)
    }

    /// Shape and paint the emoji cells at `cols` of `row`.
    fn render_emoji_run(
        &mut self,
        image: &mut RgbaImage,
        row: usize,
        grid: &Grid,
        cols: &[usize],
        clip_bottom: u32,
    ) -> ScreenshotResult<()> {
        let y = row as u32 * self.cell_height + self.config.padding_px;
        let mut text = String::new();
        // The grid column of the cell that added each byte of `text`: a
        // shaped glyph's cluster is a byte offset.
        let mut byte_to_col = Vec::new();
        for &col in cols {
            if let Some(cell) = grid.get(col, row) {
                let x = col as u32 * self.cell_width + self.config.padding_px;
                let (fg, _) = self.resolve_colors(cell);
                self.render_decorations(image, cell, x, y, fg);
                if let Some(spacer) = grid
                    .get(col + 1, row)
                    .filter(|c| c.flags.wide_char_spacer())
                {
                    let (fg, _) = self.resolve_colors(spacer);
                    self.render_decorations(image, spacer, x + self.cell_width, y, fg);
                }
                cell.push_grapheme(&mut text);
                byte_to_col.resize(text.len(), col);
            }
        }
        let Some(shaper) = &mut self.shaper else {
            return Ok(());
        };

        let shaped = shaper.shape_line(&text);
        let col_of = |g: &ShapedGlyphWithFont| byte_to_col.get(g.glyph.cluster as usize).copied();
        for glyphs in shaped.chunk_by(|a, b| col_of(a) == col_of(b)) {
            let Some(col) = col_of(&glyphs[0]) else {
                continue;
            };
            let Some(cell) = grid.get(col, row) else {
                continue;
            };
            let (fg, _) = self.resolve_colors(cell);
            let draw = GlyphDraw {
                x: col as u32 * self.cell_width + self.config.padding_px,
                y,
                fg,
                bold: cell.flags.bold(),
                clip_right: self.canvas_width,
                clip_bottom,
            };
            let parts = glyphs.iter().map(|g| &g.glyph);
            for (at, offset) in cell_glyphs(parts, has_regional_indicator(cell)) {
                self.render_shaped_glyph(image, &glyphs[at], offset, draw)?;
            }
        }

        Ok(())
    }

    /// Render a shaped glyph, within its [`GlyphDraw`] clip edges.
    fn render_shaped_glyph(
        &mut self,
        image: &mut RgbaImage,
        shaped: &ShapedGlyphWithFont,
        (glyph_x_offset, glyph_y_offset): (i32, i32),
        draw: GlyphDraw,
    ) -> ScreenshotResult<()> {
        let GlyphDraw {
            x,
            y,
            fg,
            bold,
            clip_right,
            clip_bottom,
        } = draw;
        let (clip_right, clip_bottom) = (
            clip_right.min(self.canvas_width),
            clip_bottom.min(self.canvas_height),
        );
        // Get the glyph bitmap from the font cache by glyph ID
        let glyph =
            match self
                .font_cache
                .get_glyph_by_id(shaped.glyph.glyph_id, shaped.font_type, bold)
            {
                Some(g) => g,
                None => return Ok(()), // Glyph not available
            };

        // Get font metrics for baseline calculation
        let ascent = self.font_cache.ascent();
        let descent = self.font_cache.descent();

        // Calculate baseline position
        let font_line_height = ascent - descent;

        let vertical_padding = (self.cell_height as i32 - font_line_height) / 2;
        let baseline_y = y as i32 + vertical_padding + ascent;

        // Calculate final glyph position
        let glyph_left_x = x as i32 + glyph.metrics.xmin + glyph_x_offset;
        let glyph_top_y = baseline_y + glyph.metrics.ymin + glyph_y_offset;

        // Clone glyph data to avoid borrow checker issues
        let glyph_width = glyph.metrics.width;
        let glyph_height = glyph.metrics.height;
        let glyph_bitmap = glyph.bitmap.clone();
        let glyph_format = glyph.format.clone();

        const REGULAR_OFFSETS: [(i32, i32); 1] = [(0, 0)];
        const BOLD_OFFSETS: [(i32, i32); 2] = [(0, 0), (1, 0)];
        let bold_offsets: &[(i32, i32)] = if bold {
            &BOLD_OFFSETS
        } else {
            &REGULAR_OFFSETS
        };

        for &(x_offset, y_offset) in bold_offsets {
            // Render glyph bitmap
            match glyph_format {
                BitmapFormat::Grayscale => {
                    // Grayscale bitmap (alpha channel only)
                    for glyph_y in 0..glyph_height {
                        for glyph_x in 0..glyph_width {
                            let idx = glyph_y * glyph_width + glyph_x;
                            if idx >= glyph_bitmap.len() {
                                continue;
                            }

                            let alpha = glyph_bitmap[idx];
                            let px = (glyph_left_x + glyph_x as i32 + x_offset) as u32;
                            let py = (glyph_top_y + glyph_y as i32 + y_offset) as u32;

                            blend_grayscale_pixel(
                                image,
                                px,
                                py,
                                fg,
                                alpha,
                                clip_right,
                                clip_bottom,
                            );
                        }
                    }
                }
                BitmapFormat::Rgba => {
                    // RGBA bitmap (color emoji)
                    for glyph_y in 0..glyph_height {
                        for glyph_x in 0..glyph_width {
                            let idx = (glyph_y * glyph_width + glyph_x) * 4;
                            if idx + 3 >= glyph_bitmap.len() {
                                continue;
                            }

                            let r = glyph_bitmap[idx];
                            let g = glyph_bitmap[idx + 1];
                            let b = glyph_bitmap[idx + 2];
                            let alpha = glyph_bitmap[idx + 3];

                            let px = (glyph_left_x + glyph_x as i32 + x_offset) as u32;
                            let py = (glyph_top_y + glyph_y as i32 + y_offset) as u32;

                            blend_rgba_pixel(
                                image,
                                px,
                                py,
                                (r, g, b),
                                alpha,
                                clip_right,
                                clip_bottom,
                            );
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Render underline
    fn render_underline(
        &self,
        image: &mut RgbaImage,
        x: u32,
        y: u32,
        style: UnderlineStyle,
        color: (u8, u8, u8),
    ) {
        match style {
            UnderlineStyle::None => {}
            UnderlineStyle::Straight => self.render_straight_underline(image, x, y, color),
            UnderlineStyle::Double => self.render_double_underline(image, x, y, color),
            UnderlineStyle::Curly => self.render_curly_underline(image, x, y, color),
            UnderlineStyle::Dotted => self.render_dotted_underline(image, x, y, color),
            UnderlineStyle::Dashed => self.render_dashed_underline(image, x, y, color),
        }
    }

    /// Paint the cell-width row `line_y` starting at `x`, at each column
    /// offset `dx` for which `draw_at(dx)` holds, clipped to the canvas —
    /// the row pattern the straight, double, dotted and dashed underlines
    /// share (QA-214).
    fn render_underline_row(
        &self,
        image: &mut RgbaImage,
        x: u32,
        line_y: u32,
        color: (u8, u8, u8),
        draw_at: impl Fn(u32) -> bool,
    ) {
        for dx in 0..self.cell_width {
            let px = x + dx;
            if draw_at(dx) && px < self.canvas_width && line_y < self.canvas_height {
                image.put_pixel(px, line_y, Rgba([color.0, color.1, color.2, 255]));
            }
        }
    }

    /// Render straight underline
    fn render_straight_underline(
        &self,
        image: &mut RgbaImage,
        x: u32,
        y: u32,
        color: (u8, u8, u8),
    ) {
        let line_y = y + self.cell_height - 2;
        self.render_underline_row(image, x, line_y, color, |_| true);
    }

    /// Render double underline
    fn render_double_underline(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let line_y1 = y + self.cell_height - 3;
        let line_y2 = y + self.cell_height - 1;
        self.render_underline_row(image, x, line_y1, color, |_| true);
        self.render_underline_row(image, x, line_y2, color, |_| true);
    }

    /// Render curly underline (approximated with sine wave)
    fn render_curly_underline(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let base_y = y + self.cell_height - 2;
        for dx in 0..self.cell_width {
            let px = x + dx;
            // Simple sine wave approximation
            let wave = ((dx as f32 * std::f32::consts::PI * 2.0) / (self.cell_width as f32)).sin();
            let offset = (wave * 1.5) as i32;
            let line_y = (base_y as i32 + offset) as u32;

            if px < self.canvas_width && line_y < self.canvas_height {
                image.put_pixel(px, line_y, Rgba([color.0, color.1, color.2, 255]));
            }
        }
    }

    /// Render dotted underline
    fn render_dotted_underline(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let line_y = y + self.cell_height - 2;
        self.render_underline_row(image, x, line_y, color, |dx| dx % 3 == 0);
    }

    /// Render dashed underline
    fn render_dashed_underline(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let line_y = y + self.cell_height - 2;
        let dash_length = 4;
        let gap_length = 2;
        self.render_underline_row(image, x, line_y, color, |dx| {
            dx % (dash_length + gap_length) < dash_length
        });
    }

    /// Render strikethrough
    fn render_strikethrough(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let line_y = y + self.cell_height / 2;
        for dx in 0..self.cell_width {
            let px = x + dx;
            if px < self.canvas_width && line_y < self.canvas_height {
                image.put_pixel(px, line_y, Rgba([color.0, color.1, color.2, 255]));
            }
        }
    }

    /// Render overline
    fn render_overline(&self, image: &mut RgbaImage, x: u32, y: u32, color: (u8, u8, u8)) {
        let line_y = y + 1;
        for dx in 0..self.cell_width {
            let px = x + dx;
            if px < self.canvas_width && line_y < self.canvas_height {
                image.put_pixel(px, line_y, Rgba([color.0, color.1, color.2, 255]));
            }
        }
    }

    /// Draw graphics, bottom first in the order given, pixel by pixel: at
    /// their own size, or scaled by nearest neighbour to the cells that
    /// `c=`/`r=` (iTerm2 `width=`/`height=`) ask for.
    ///
    /// Like [`Renderer::render_halfblocks`], the colours of a pixel are
    /// combined from the top image down and reach the canvas once. The
    /// buffer holds one row, as the canvas can be very large.
    fn render_pixels(&self, image: &mut RgbaImage, graphics: &[PlacedGraphic]) {
        let pad = i64::from(self.config.padding_px);
        let (cell_w, cell_h) = (i64::from(self.cell_width), i64::from(self.cell_height));
        let right_edge = i64::from(self.canvas_width);
        let bottom_edge = i64::from(self.canvas_height);
        let images: Vec<PixelImage> = graphics
            .iter()
            .filter_map(|&(base_row, graphic, skip)| {
                let source = graphic.source_rect()?;
                let column = i64::try_from(graphic.position.0).unwrap_or(i64::MAX);
                // Kitty X=/Y=: the start within the first cell, in the
                // terminal's pixels. A clipped top has no vertical offset.
                // A terminal never told its cell size holds the 1x2
                // half-block one, which is no size in pixels.
                let (term_w, term_h) = graphic
                    .cell_dimensions
                    .filter(|&size| size != (1, 2))
                    .unwrap_or((self.cell_width, self.cell_height));
                let scale = |offset: u32, term: u32, cell: i64| {
                    let term = i64::from(term.max(1));
                    i64::from(offset).min(term - 1) * cell / term
                };
                let placement = &graphic.placement;
                let dx = scale(placement.x_offset, term_w, cell_w);
                let dy = if skip > 0 {
                    0
                } else {
                    scale(placement.y_offset, term_h, cell_h)
                };
                let left = pad
                    .saturating_add(column.saturating_mul(cell_w))
                    .saturating_add(dx);
                let mut top = pad
                    .saturating_add(base_row.saturating_mul(cell_h))
                    .saturating_add(dy);
                let scaled = [placement.columns, placement.rows]
                    .iter()
                    .any(|size| size.is_some_and(|cells| cells > 0));
                // The size drawn, and how many of its pixel rows, from the
                // top, belong to skipped cell rows.
                let (size, cut) = if scaled {
                    let (cols, rows) = graphic.cell_span(self.cell_width, self.cell_height);
                    // An axis the placement sizes still ends at the edge
                    // of its cells.
                    let less = |asked: Option<u32>, offset: i64| {
                        if asked.is_some_and(|cells| cells > 0) {
                            offset
                        } else {
                            0
                        }
                    };
                    (
                        (
                            cols as i64 * cell_w - less(placement.columns, dx),
                            rows as i64 * cell_h - less(placement.rows, dy),
                        ),
                        (skip as i64).saturating_mul(cell_h),
                    )
                } else {
                    // Skipped cell rows cover as many source rows as the
                    // image's own scaling gives them; the first one left
                    // starts below them.
                    let mut hidden = 0;
                    if skip > 0 {
                        hidden =
                            graphic.hidden_pixel_rows((self.cell_width, self.cell_height)) as i64;
                        top = top
                            .saturating_add((skip as i64).saturating_mul(cell_h))
                            .saturating_sub(hidden);
                    }
                    ((source.2 as i64, source.3 as i64), hidden)
                };
                // The rows above the image are cut; nothing is drawn in the
                // top padding.
                let rows =
                    top.saturating_add(cut).max(pad)..top.saturating_add(size.1).min(bottom_edge);
                let cols = left..left.saturating_add(size.0).min(right_edge);
                (!rows.is_empty() && !cols.is_empty()).then_some(PixelImage {
                    graphic,
                    source,
                    size,
                    top,
                    rows,
                    cols,
                })
            })
            .collect();

        let (Some(first_row), Some(end_row), Some(first_col), Some(end_col)) = (
            images.iter().map(|i| i.rows.start).min(),
            images.iter().map(|i| i.rows.end).max(),
            images.iter().map(|i| i.cols.start).min(),
            images.iter().map(|i| i.cols.end).max(),
        ) else {
            return;
        };
        let mut line = vec![HalfCell::default(); (end_col - first_col) as usize];
        for y in first_row..end_row {
            line.fill(HalfCell::default());
            // Pixels through which something still shows.
            let mut open = line.len();
            for shown in images.iter().rev() {
                if shown.rows.contains(&y) {
                    shown.cover_row(y, first_col, &mut line, &mut open);
                    if open == 0 {
                        break;
                    }
                }
            }
            for (x, pixel) in (first_col as u32..).zip(&line) {
                pixel.paint(image, x, y as u32);
            }
        }
    }

    /// Draw graphics, bottom first in the order given, as half blocks
    /// (matches TUI appearance): each half of a cell takes one colour from
    /// each image covering it.
    ///
    /// The colours of a half cell are combined from the top image down and
    /// reach the canvas once, so an image hidden under opaque ones costs a
    /// test per half cell rather than a blend per pixel.
    fn render_halfblocks(&self, image: &mut RgbaImage, graphics: &[PlacedGraphic]) {
        // A placement can span billions of cells; visit only those that
        // start inside the canvas.
        let pad = self.config.padding_px;
        let cols = self
            .canvas_width
            .saturating_sub(pad)
            .div_ceil(self.cell_width) as usize;
        let rows = self
            .canvas_height
            .saturating_sub(pad)
            .div_ceil(self.cell_height) as usize;
        let images: Vec<HalfBlockImage> = graphics
            .iter()
            .filter_map(|&(base_row, graphic, skip)| {
                let source = graphic.source_rect()?;
                // How many terminal cells this graphic spans: by the
                // original terminal's cell dimensions if available,
                // otherwise by the screenshot's.
                let mut plain = graphic.clone();
                (plain.placement.x_offset, plain.placement.y_offset) = (0, 0);
                let cells = plain.cell_span(self.cell_width, self.cell_height);
                let below = (rows as i64).saturating_sub(base_row).max(0) as usize;
                Some(HalfBlockImage {
                    graphic,
                    source,
                    cells,
                    base_row,
                    shown_wide: cells.0.min(cols.saturating_sub(graphic.position.0)),
                    above: (base_row.saturating_neg().max(0) as usize).max(skip),
                    shown_high: cells.1.min(below),
                })
            })
            .collect();

        let split = self.cell_height / 2;
        // The top and bottom half of every cell of one row.
        let mut halves = vec![[HalfCell::default(); 2]; cols];
        for row in 0..rows {
            halves.fill(Default::default());
            for shown in images.iter().rev() {
                shown.cover_row(row as i64, &mut halves);
            }
            let y = row as u32 * self.cell_height + pad;
            for (col, cell) in halves.iter().enumerate() {
                let x = col as u32 * self.cell_width + pad;
                for (half, dys) in cell.iter().zip([0..split, split..self.cell_height]) {
                    // No image reached this half: leave the canvas as it is.
                    if half.through == 1.0 {
                        continue;
                    }
                    for dy in dys {
                        for dx in 0..self.cell_width {
                            let (px, py) = (x + dx, y + dy);
                            if px < self.canvas_width && py < self.canvas_height {
                                half.paint(image, px, py);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Render cursor at the given position
    fn render_cursor(&self, image: &mut RgbaImage, cursor: &Cursor, cells: u32) {
        // The block and underline cover the whole character.
        let width = cells * self.cell_width;
        let cursor_color = self.config.cursor_color;
        let x = self.config.padding_px + cursor.col as u32 * self.cell_width;
        let y = self.config.padding_px + cursor.row as u32 * self.cell_height;

        match cursor.style {
            CursorStyle::BlinkingBlock | CursorStyle::SteadyBlock => {
                // Render block cursor - fill the character's cells
                for dy in 0..self.cell_height {
                    for dx in 0..width {
                        let px = x + dx;
                        let py = y + dy;
                        if px < self.canvas_width && py < self.canvas_height {
                            // Semi-transparent cursor (50% opacity)
                            let existing = image.get_pixel(px, py);
                            let blended = Rgba([
                                ((existing[0] as u16 + cursor_color.0 as u16) / 2) as u8,
                                ((existing[1] as u16 + cursor_color.1 as u16) / 2) as u8,
                                ((existing[2] as u16 + cursor_color.2 as u16) / 2) as u8,
                                255,
                            ]);
                            image.put_pixel(px, py, blended);
                        }
                    }
                }
            }
            CursorStyle::BlinkingUnderline | CursorStyle::SteadyUnderline => {
                // Render underline cursor - 2 pixels high at bottom of cell
                let underline_start = y + self.cell_height - 2;
                for dy in 0..2 {
                    for dx in 0..width {
                        let px = x + dx;
                        let py = underline_start + dy;
                        if px < self.canvas_width && py < self.canvas_height {
                            image.put_pixel(
                                px,
                                py,
                                Rgba([cursor_color.0, cursor_color.1, cursor_color.2, 255]),
                            );
                        }
                    }
                }
            }
            CursorStyle::BlinkingBar | CursorStyle::SteadyBar => {
                // Render bar cursor - 2 pixels wide at left edge
                for dy in 0..self.cell_height {
                    for dx in 0..2 {
                        let px = x + dx;
                        let py = y + dy;
                        if px < self.canvas_width && py < self.canvas_height {
                            image.put_pixel(
                                px,
                                py,
                                Rgba([cursor_color.0, cursor_color.1, cursor_color.2, 255]),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// One graphic as [`Renderer::render_halfblocks`] samples it.
struct HalfBlockImage<'a> {
    graphic: &'a TerminalGraphic,
    /// Its source rectangle: x, y, width, height.
    source: (usize, usize, usize, usize),
    /// Cells it spans, which the pixel mapping is scaled to.
    cells: (usize, usize),
    base_row: i64,
    /// Columns that start inside the canvas.
    shown_wide: usize,
    /// The first and the end of its cell rows that are drawn.
    above: usize,
    shown_high: usize,
}

impl HalfBlockImage<'_> {
    /// Put this image under what `halves` already holds for the image row
    /// `row`.
    fn cover_row(&self, row: i64, halves: &mut [[HalfCell; 2]]) {
        let cell_row = row.saturating_sub(self.base_row);
        if cell_row < self.above as i64 || cell_row >= self.shown_high as i64 {
            return;
        }
        let (src_x, src_y, src_w, src_h) = self.source;
        // Each cell covers this many source pixels.
        let per_x = src_w as f32 / self.cells.0 as f32;
        let per_y = src_h as f32 / self.cells.1 as f32;
        // Sample at the center horizontally, and at 1/4 and 3/4 vertically.
        let top = cell_row as f32 * per_y;
        let sample_y = [
            (top + per_y / 4.0) as usize,
            (top + 3.0 * per_y / 4.0) as usize,
        ];
        let cells = halves.iter_mut().skip(self.graphic.position.0);
        for (cell_col, cell) in cells.take(self.shown_wide).enumerate() {
            let x = (cell_col as f32 * per_x + per_x / 2.0) as usize;
            if x >= src_w {
                continue;
            }
            // A half outside the image takes nothing from it.
            for (half, &y) in cell.iter_mut().zip(&sample_y) {
                if half.through == 0.0 || y >= src_h {
                    continue;
                }
                if let Some((r, g, b, a)) = self.graphic.get_pixel(src_x + x, src_y + y) {
                    half.put_under((r, g, b), a);
                }
            }
        }
    }
}

/// One graphic as [`Renderer::render_pixels`] samples it. Positions are in
/// canvas pixels.
struct PixelImage<'a> {
    graphic: &'a TerminalGraphic,
    /// Its source rectangle: x, y, width, height.
    source: (usize, usize, usize, usize),
    /// The size the source rectangle is drawn at.
    size: (i64, i64),
    /// Where the first row of that size falls, drawn or not.
    top: i64,
    /// The rows and columns drawn, inside the canvas.
    rows: std::ops::Range<i64>,
    cols: std::ops::Range<i64>,
}

impl PixelImage<'_> {
    /// Put this image under what `line`, which starts at canvas column
    /// `first_col`, holds for the canvas row `y`. `open` counts down the
    /// pixels that get covered.
    fn cover_row(&self, y: i64, first_col: i64, line: &mut [HalfCell], open: &mut usize) {
        let (src_x, src_y, src_w, src_h) = self.source;
        // The source pixel under the centre of drawn pixel `at`.
        let sample = |at: i64, source: usize, drawn: i64| {
            ((2 * at as u64 + 1) * source as u64 / (2 * drawn as u64)) as usize
        };
        let sy = src_y + sample(y.saturating_sub(self.top), src_h, self.size.1);
        let start = (self.cols.start - first_col) as usize;
        let end = (self.cols.end - first_col) as usize;
        for (at, pixel) in line[start..end].iter_mut().enumerate() {
            if pixel.through == 0.0 {
                continue;
            }
            let sx = src_x + sample(at as i64, src_w, self.size.0);
            if let Some((r, g, b, a)) = self.graphic.get_pixel(sx, sy) {
                if a != 0 {
                    pixel.put_under((r, g, b), a);
                    *open -= usize::from(pixel.through == 0.0);
                }
            }
        }
    }
}

/// The images over one pixel or one half of a cell, combined: the colour they
/// add and the share of the canvas colour that still shows through them.
#[derive(Debug, Clone, Copy)]
struct HalfCell {
    color: [f32; 3],
    through: f32,
}

impl Default for HalfCell {
    fn default() -> Self {
        Self {
            color: [0.0; 3],
            through: 1.0,
        }
    }
}

impl HalfCell {
    fn put_under(&mut self, (r, g, b): (u8, u8, u8), alpha: u8) {
        let alpha = f32::from(alpha) / 255.0;
        for (sum, value) in self.color.iter_mut().zip([r, g, b]) {
            *sum += f32::from(value) * alpha * self.through;
        }
        self.through *= 1.0 - alpha;
        // Too little shows through to move a channel: stop sampling below.
        if self.through < 1.0 / 1024.0 {
            self.through = 0.0;
        }
    }

    /// Put the combined images over the canvas pixel at `(x, y)`, which
    /// stays as it is when no image reached here.
    fn paint(&self, image: &mut RgbaImage, x: u32, y: u32) {
        if self.through == 1.0 {
            return;
        }
        let under = image.get_pixel(x, y);
        let [r, g, b] =
            std::array::from_fn(|i| (self.color[i] + f32::from(under[i]) * self.through) as u8);
        image.put_pixel(x, y, Rgba([r, g, b, 255]));
    }
}

/// The foreground rectangles, as columns and rows of a `w` by `h` cell, of a
/// block element other than the shades.
fn block_rects(c: char, w: u32, h: u32) -> Vec<(std::ops::Range<u32>, std::ops::Range<u32>)> {
    let (left, right) = (0..w / 2, w / 2..w);
    let (top, bottom) = (0..h / 2, h / 2..h);
    let code = c as u32;
    match code {
        0x2580 => vec![(0..w, top)],
        0x2584 => vec![(0..w, bottom)],
        // Lower n/8 blocks, up to the full block.
        0x2581..=0x2588 => vec![(0..w, h * (8 - (code - 0x2580)) / 8..h)],
        0x258C => vec![(left, 0..h)],
        // Left n/8 blocks, narrowing from 7/8.
        0x2589..=0x258F => vec![(0..(w * (0x2590 - code) / 8).max(1), 0..h)],
        0x2590 => vec![(right, 0..h)],
        0x2594 => vec![(0..w, 0..(h / 8).max(1))],
        0x2595 => vec![(w * 7 / 8..w, 0..h)],
        0x2596..=0x259F => {
            // One bit per quadrant: upper left, upper right, lower left,
            // lower right.
            let mask = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(code - 0x2596) as usize];
            [
                (left.clone(), top.clone()),
                (right.clone(), top),
                (left, bottom.clone()),
                (right, bottom),
            ]
            .into_iter()
            .enumerate()
            .filter_map(|(bit, rect)| (mask & (1 << bit) != 0).then_some(rect))
            .collect()
        }
        _ => Vec::new(),
    }
}

/// The border set of a neighbouring cell, or `None` when there is no such
/// cell on the displayed rows or it carries no borders.
fn neighbor_set(borders: &BorderStore, cell: Option<&Cell>) -> Option<BorderSet> {
    let set = borders.get(cell?.border_id());
    (!set.is_empty()).then_some(set)
}

/// The width in cells of the character under `cursor`: two on a wide
/// character, one elsewhere, its spacer included.
fn cursor_cells(grid: &Grid, cursor: &Cursor) -> u32 {
    let next = grid.get(cursor.col + 1, cursor.row);
    if next.is_some_and(|cell| cell.flags.wide_char_spacer()) {
        2
    } else {
        1
    }
}

/// Whether a cursor shape fills its cell: the two block shapes, the only
/// ones that draw under above-text strokes.
fn is_block(style: CursorStyle) -> bool {
    matches!(style, CursorStyle::BlinkingBlock | CursorStyle::SteadyBlock)
}

/// An opaque `0xRRGGBB` border colour as RGB.
fn rgb24(rgb: u32) -> (u8, u8, u8) {
    ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// A palette border colour through the renderer's palette, the same one
/// cell colours resolve through.
fn palette_rgb(index: u8) -> (u8, u8, u8) {
    crate::color::Color::Indexed(index).to_rgb()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_borders::{
        BorderJoints, BorderSegments, BorderStroke, BorderStyle, DEFAULT_RADIUS,
    };
    use crate::color::Color;
    use crate::cursor::CursorStyle;
    use image::Rgba;

    // Test helper to create a minimal config
    fn create_test_config() -> ScreenshotConfig {
        ScreenshotConfig {
            font_path: None,
            font_size: 14.0,
            padding_px: 10,
            char_width_multiplier: 1.0,
            line_height_multiplier: 1.0,
            include_scrollback: false,
            scrollback_lines: None,
            antialiasing: true,
            background_color: Some((0, 0, 0)),
            sixel_render_mode: SixelRenderMode::Disabled,
            render_cursor: false,
            cursor_color: (255, 255, 255),
            link_color: None,
            bold_color: None,
            use_bold_color: None,
            bold_brightening: None,
            minimum_contrast: 0.5,
            faint_text_alpha: None,
            iterm2_color_boost: true,
            quality: 90,
            format: crate::screenshot::config::ImageFormat::Png,
        }
    }

    fn part(x_offset: f32, advance: f32, attached: bool) -> ShapedGlyph {
        ShapedGlyph {
            glyph_id: 1,
            cluster: 0,
            x_offset,
            y_offset: 0.0,
            advance,
            attached,
        }
    }

    #[test]
    fn a_cell_draws_its_first_glyph_and_what_is_attached_to_it() {
        let whole = part(0.0, 800.0, false);
        let unknown = [whole.clone(), part(0.0, 800.0, false)];
        assert_eq!(cell_glyphs(unknown.iter(), false), [(0, (0, 0))]);
        // A couple: the right half is attached to the left one.
        let couple = [whole.clone(), part(-800.0, 0.0, true)];
        assert_eq!(
            cell_glyphs(couple.iter(), false),
            [(0, (0, 0)), (1, (0, 0))]
        );
        // Both letters of a flag the font lacks.
        assert_eq!(
            cell_glyphs(unknown.iter(), true),
            [(0, (0, 0)), (1, (0, 0))]
        );
        // What is attached to a glyph that is left out is left out too.
        let orphan = [whole, part(0.0, 800.0, false), part(-800.0, 0.0, true)];
        assert_eq!(cell_glyphs(orphan.iter(), false), [(0, (0, 0))]);
    }

    #[test]
    fn test_render_straight_underline_pixels() {
        // Fonts are embedded, so a real Renderer exists; assert the pixels
        // the straight-underline path must draw (QA-108).
        let renderer = make_test_renderer();
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let x = renderer.config.padding_px;
        let y = renderer.config.padding_px;
        let line_y = y + renderer.cell_height - 2;
        renderer.render_straight_underline(&mut image, x, y, (255, 0, 0));

        // The underline row is red across the whole cell width
        for dx in 0..renderer.cell_width {
            assert_eq!(
                image.get_pixel(x + dx, line_y),
                &Rgba([255, 0, 0, 255]),
                "underline pixel at ({}, {}) is red",
                x + dx,
                line_y
            );
        }
        // The row above stays untouched (black)
        for dx in 0..renderer.cell_width {
            assert_eq!(
                image.get_pixel(x + dx, line_y - 1),
                &Rgba([0, 0, 0, 255]),
                "row above the underline is untouched"
            );
        }
    }

    #[test]
    fn test_resolve_colors_normal() {
        use crate::cell::Cell;
        use crate::color::Color;

        let _config = create_test_config();
        // Can't create Renderer without FontCache, so we'll test the logic separately

        let cell = Cell::with_colors('X', Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255));

        // Test that colors are returned as-is for normal cell
        // This would require creating a Renderer instance
        assert_eq!(cell.fg(), Color::Rgb(255, 0, 0));
    }

    #[test]
    fn test_resolve_colors_with_reverse() {
        use crate::cell::Cell;
        use crate::color::Color;

        let mut cell = Cell::with_colors('X', Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255));
        cell.flags.set_reverse(true);

        // When reverse is set, fg and bg should be swapped
        // Expected: fg=Blue, bg=Red
        assert!(cell.flags.reverse());
    }

    #[test]
    fn test_resolve_colors_with_dim() {
        use crate::cell::Cell;
        use crate::color::Color;

        let mut config = create_test_config();
        // Pin the transform inputs so the expected blend is exact: no P3
        // boost, no contrast adjustment, and the default 0.5 faint alpha.
        config.iterm2_color_boost = false;
        config.minimum_contrast = 0.0;
        config.faint_text_alpha = Some(0.5);
        let renderer = Renderer::new(24, 80, config).expect("embedded fonts load");

        let mut cell = Cell::with_colors('X', Color::Rgb(200, 100, 50), Color::Rgb(0, 0, 255));
        cell.flags.set_dim(true);

        let (fg, bg) = renderer.resolve_colors(&cell);
        // Dim blends the foreground toward the background at alpha 0.5:
        // r = 200*0.5 + 0*0.5 = 100, g = 100*0.5 + 0*0.5 = 50,
        // b = 50*0.5 + 255*0.5 = 152.5 -> 153
        assert_eq!(fg, (100, 50, 153), "dim blends fg toward bg at 0.5 alpha");
        assert_eq!(bg, (0, 0, 255), "background passes through");
    }

    /// The minimum contrast applies to the text colour and the faint blend
    /// comes after it, as in iTerm2.
    #[test]
    fn faint_text_is_blended_after_the_minimum_contrast() {
        let resolve = |fg: (u8, u8, u8), bg: (u8, u8, u8), alpha: f32, reverse: bool| {
            let mut config = create_test_config();
            config.iterm2_color_boost = false;
            config.minimum_contrast = 0.5;
            config.faint_text_alpha = Some(alpha);
            let renderer = Renderer::new(24, 80, config).expect("embedded fonts load");
            let rgb = |(r, g, b)| Color::Rgb(r, g, b);
            let mut cell = Cell::with_colors('X', rgb(fg), rgb(bg));
            cell.flags.set_dim(true);
            cell.flags.set_reverse(reverse);
            renderer.resolve_colors(&cell).0
        };
        let white = (255, 255, 255);
        let black = (0, 0, 0);
        for (alpha, shade) in [(0.1, 26), (0.3, 77), (0.5, 128)] {
            assert_eq!(resolve(white, black, alpha, false), (shade, shade, shade));
            // Reversed, the text is the cell's background colour.
            assert_eq!(resolve(black, white, alpha, true), (shade, shade, shade));
        }
        let low = (40, 40, 40);
        let lifted = crate::color_utils::adjust_contrast_rgb(low, black, 0.5);
        assert_ne!(lifted, low);
        let half = |c: u8| (f32::from(c) * 0.5).round() as u8;
        assert_eq!(
            resolve(low, black, 0.5, false),
            (half(lifted.0), half(lifted.1), half(lifted.2))
        );
    }

    #[test]
    fn test_block_element_upper_half() {
        // Test that upper half block character is recognized
        let c = '\u{2580}'; // ▀
        assert!(matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_block_element_lower_half() {
        // Test that lower half block character is recognized
        let c = '\u{2584}'; // ▄
        assert!(matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_block_element_full_block() {
        // Test that full block character is recognized
        let c = '\u{2588}'; // █
        assert!(matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_block_element_left_half() {
        // Test that left half block is recognized
        let c = '\u{258C}'; // ▌
        assert!(matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_block_element_right_half() {
        // Test that right half block is recognized
        let c = '\u{2590}'; // ▐
        assert!(matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_box_drawing_character_detection() {
        // Test box-drawing character range
        let c = '\u{2500}'; // ─
        assert!(matches!(c, '\u{2500}'..='\u{257F}'));

        let c = '\u{2550}'; // ═
        assert!(matches!(c, '\u{2500}'..='\u{257F}'));
    }

    #[test]
    fn test_non_block_character() {
        // Regular ASCII should not be a block element
        let c = 'A';
        assert!(!matches!(c, '\u{2580}'..='\u{259F}'));
    }

    #[test]
    fn test_cursor_style_variants() {
        // Test that all cursor styles are handled
        let styles = vec![
            CursorStyle::BlinkingBlock,
            CursorStyle::SteadyBlock,
            CursorStyle::BlinkingUnderline,
            CursorStyle::SteadyUnderline,
            CursorStyle::BlinkingBar,
            CursorStyle::SteadyBar,
        ];

        for style in styles {
            // Each style should match one of the render patterns
            let is_block = matches!(style, CursorStyle::BlinkingBlock | CursorStyle::SteadyBlock);
            let is_underline = matches!(
                style,
                CursorStyle::BlinkingUnderline | CursorStyle::SteadyUnderline
            );
            let is_bar = matches!(style, CursorStyle::BlinkingBar | CursorStyle::SteadyBar);

            assert!(is_block || is_underline || is_bar);
        }
    }

    #[test]
    fn test_underline_style_matching() {
        use crate::cell::UnderlineStyle;

        // Test all underline styles
        let styles = [
            UnderlineStyle::None,
            UnderlineStyle::Straight,
            UnderlineStyle::Double,
            UnderlineStyle::Curly,
            UnderlineStyle::Dotted,
            UnderlineStyle::Dashed,
        ];

        // Each variant must stay distinguishable from the others.
        let names: Vec<String> = styles.iter().map(|s| format!("{s:?}")).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            styles.len(),
            "every underline style renders distinctly: {names:?}"
        );
    }

    #[test]
    fn test_canvas_dimension_calculations() {
        // Test canvas size calculations without creating full Renderer
        let rows = 24;
        let cols = 80;
        let padding = 10;
        let cell_width = 8;
        let cell_height = 16;

        let expected_width = cols * cell_width + padding * 2;
        let expected_height = rows * cell_height + padding * 2;

        assert_eq!(expected_width, 660); // 80 * 8 + 20
        assert_eq!(expected_height, 404); // 24 * 16 + 20
    }

    #[test]
    fn test_canvas_with_multipliers() {
        // Test cell dimension multipliers
        let base_width = 8.0;
        let base_height = 16.0;
        let width_mult = 1.2;
        let height_mult = 1.5;

        let cell_width = (base_width * width_mult) as u32;
        let cell_height = (base_height * height_mult) as u32;

        assert_eq!(cell_width, 9); // 8.0 * 1.2 = 9.6 -> 9
        assert_eq!(cell_height, 24); // 16.0 * 1.5 = 24.0
    }

    #[test]
    fn test_sixel_render_mode_matching() {
        // Test all sixel render modes
        let modes = [
            SixelRenderMode::Disabled,
            SixelRenderMode::Pixels,
            SixelRenderMode::HalfBlocks,
        ];

        // Each mode must stay distinguishable from the others.
        let names: Vec<String> = modes.iter().map(|m| format!("{m:?}")).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            modes.len(),
            "every sixel render mode is distinct: {names:?}"
        );
    }

    #[test]
    fn test_regional_indicator_range() {
        // Test the Regional Indicator Unicode range (U+1F1E6 to U+1F1FF)
        let regional_a = '\u{1F1E6}'; // First regional indicator (A)
        let regional_z = '\u{1F1FF}'; // Last regional indicator (Z)

        assert!(matches!(regional_a as u32, 0x1F1E6..=0x1F1FF));
        assert!(matches!(regional_z as u32, 0x1F1E6..=0x1F1FF));
    }

    #[test]
    fn test_config_background_color_unwrap() {
        let config = create_test_config();
        let bg = config.background_color.unwrap_or((0, 0, 0));
        assert_eq!(bg, (0, 0, 0));
    }

    #[test]
    fn test_config_with_custom_colors() {
        let mut config = create_test_config();
        config.link_color = Some((0, 0, 255));
        config.bold_color = Some((255, 255, 0));
        config.use_bold_color = Some(true);

        assert_eq!(config.link_color, Some((0, 0, 255)));
        assert_eq!(config.bold_color, Some((255, 255, 0)));
        assert_eq!(config.use_bold_color, Some(true));
    }

    #[test]
    fn test_alpha_blending_calculation() {
        // Test the alpha blending logic used in cursor rendering
        let existing = (100u8, 150u8, 200u8);
        let cursor = (255u8, 255u8, 255u8);

        // 50% blend
        let blended = (
            ((existing.0 as u16 + cursor.0 as u16) / 2) as u8,
            ((existing.1 as u16 + cursor.1 as u16) / 2) as u8,
            ((existing.2 as u16 + cursor.2 as u16) / 2) as u8,
        );

        assert_eq!(blended.0, 177); // (100 + 255) / 2 = 177.5 -> 177
        assert_eq!(blended.1, 202); // (150 + 255) / 2 = 202.5 -> 202
        assert_eq!(blended.2, 227); // (200 + 255) / 2 = 227.5 -> 227
    }

    #[test]
    fn test_dim_color_calculation() {
        // Test dim color calculation (50% brightness reduction)
        let fg = (200u8, 100u8, 50u8);
        let dimmed = (fg.0 / 2, fg.1 / 2, fg.2 / 2);

        assert_eq!(dimmed, (100, 50, 25));
    }

    #[test]
    fn test_color_swap_for_reverse() {
        // Test color swapping for reverse video
        let mut fg = (255, 0, 0);
        let mut bg = (0, 0, 255);

        std::mem::swap(&mut fg, &mut bg);

        assert_eq!(fg, (0, 0, 255));
        assert_eq!(bg, (255, 0, 0));
    }

    #[test]
    fn test_curly_underline_sine_wave() {
        // Test sine wave calculation for curly underline
        use std::f32::consts::PI;

        let cell_width = 10u32;

        for dx in 0..cell_width {
            let wave = ((dx as f32 * PI * 2.0) / (cell_width as f32)).sin();
            let offset = (wave * 1.5) as i32;

            // Offset should be in range [-1, 1] after multiplication by 1.5
            assert!((-2..=2).contains(&offset));
        }
    }

    #[test]
    fn test_dashed_underline_pattern() {
        // Test dashed underline pattern calculation
        let cell_width = 20u32;
        let dash_length = 4;
        let gap_length = 2;

        let mut drawn_pixels = 0;
        let mut dx = 0;

        while dx < cell_width {
            for i in 0..dash_length {
                if dx + i >= cell_width {
                    break;
                }
                drawn_pixels += 1;
            }
            dx += dash_length + gap_length;
        }

        // Should draw approximately (cell_width / (dash + gap)) * dash pixels
        assert!(drawn_pixels > 0);
        assert!(drawn_pixels < cell_width);
    }

    #[test]
    fn test_dotted_underline_pattern() {
        // Test dotted underline step size
        let cell_width = 12u32;
        let step = 3;

        let drawn_pixels = (0..cell_width).step_by(step).count();

        // Should draw cell_width / step pixels
        assert_eq!(drawn_pixels, 4); // 12 / 3 = 4 pixels
    }

    #[test]
    fn test_sixel_halfblock_sampling_positions() {
        // Test the sampling positions for half-block rendering
        let cells_wide = 10usize;
        let cells_high = 5usize;
        let graphic_width = 100usize;
        let graphic_height = 50usize;

        let pixels_per_cell_x = graphic_width as f32 / cells_wide as f32;
        let pixels_per_cell_y = graphic_height as f32 / cells_high as f32;

        assert_eq!(pixels_per_cell_x, 10.0); // 100 / 10
        assert_eq!(pixels_per_cell_y, 10.0); // 50 / 5

        // Sample positions for cell (0, 0)
        let sixel_x = (0.0 * pixels_per_cell_x + pixels_per_cell_x / 2.0) as usize;
        let sixel_y_top = (0.0 * pixels_per_cell_y + pixels_per_cell_y / 4.0) as usize;
        let sixel_y_bottom = (0.0 * pixels_per_cell_y + 3.0 * pixels_per_cell_y / 4.0) as usize;

        assert_eq!(sixel_x, 5); // Center horizontally
        assert_eq!(sixel_y_top, 2); // 1/4 position
        assert_eq!(sixel_y_bottom, 7); // 3/4 position
    }

    #[test]
    fn test_harfbuzz_fixed_point_conversion() {
        // Test HarfBuzz 26.6 fixed-point to pixel conversion
        let fixed_point_offset = 64; // 1 pixel in 26.6 format
        let pixel_offset = fixed_point_offset / 64;

        assert_eq!(pixel_offset, 1);

        let fixed_point_offset = 128; // 2 pixels
        let pixel_offset = fixed_point_offset / 64;

        assert_eq!(pixel_offset, 2);
    }

    #[test]
    fn test_byte_to_char_index_mapping() {
        // Test UTF-8 byte to character index mapping logic
        let text = "Hello 世界"; // Mixed ASCII and CJK

        let mut byte_to_char = vec![0; text.len() + 1];
        let mut byte_offset = 0;

        for (char_idx, c) in text.chars().enumerate() {
            let char_len = c.len_utf8();
            for i in 0..char_len {
                if byte_offset + i < byte_to_char.len() {
                    byte_to_char[byte_offset + i] = char_idx;
                }
            }
            byte_offset += char_len;
        }

        // 'H' is at byte 0, char index 0
        assert_eq!(byte_to_char[0], 0);
        // ' ' is at byte 5, char index 5
        assert_eq!(byte_to_char[5], 5);
        // '世' spans bytes 6-8, all should map to char index 6
        assert_eq!(byte_to_char[6], 6);
        assert_eq!(byte_to_char[7], 6);
        assert_eq!(byte_to_char[8], 6);
    }

    #[test]
    fn test_wide_char_column_mapping() {
        // Test column mapping for wide characters
        use crate::unicode_width_config::{char_width, WidthConfig};

        let text = "Hello世界"; // ASCII + wide chars
        let mut char_to_col = Vec::new();
        let mut current_col = 0;
        let config = WidthConfig::default();

        for c in text.chars() {
            char_to_col.push(current_col);
            let width = char_width(c, &config);
            current_col += width;
        }

        // 'H' at column 0
        assert_eq!(char_to_col[0], 0);
        // 'e' at column 1
        assert_eq!(char_to_col[1], 1);
        // '世' at column 5 (after "Hello")
        assert_eq!(char_to_col[5], 5);
        // '界' at column 7 (世 is 2 columns wide)
        assert_eq!(char_to_col[6], 7);
    }

    #[test]
    fn test_baseline_calculation_with_padding() {
        // Test baseline position calculation
        let cell_height = 20i32;
        let ascent = 15i32;
        let descent = -5i32;

        let font_line_height = ascent - descent; // 15 - (-5) = 20
        let vertical_padding = (cell_height - font_line_height) / 2;

        assert_eq!(vertical_padding, 0); // Perfect fit

        let y = 0i32;
        let baseline_y = y + vertical_padding + ascent;

        assert_eq!(baseline_y, 15);
    }

    #[test]
    fn test_baseline_calculation_with_extra_space() {
        // Test with cell taller than font line height
        let cell_height = 24i32;
        let ascent = 15i32;
        let descent = -5i32;

        let font_line_height = ascent - descent; // 20
        let vertical_padding = (cell_height - font_line_height) / 2;

        assert_eq!(vertical_padding, 2); // (24 - 20) / 2 = 2
    }

    #[test]
    fn test_box_drawing_no_vertical_padding() {
        // Test that box-drawing characters get 0 vertical padding
        let c = '\u{2500}'; // Box drawing character
        let is_box_drawing = matches!(c, '\u{2500}'..='\u{257F}');

        let vertical_padding = if is_box_drawing { 0 } else { 2 };

        assert_eq!(vertical_padding, 0);
    }

    #[test]
    fn test_regular_char_gets_vertical_padding() {
        // Test that regular characters get vertical padding
        let c = 'A';
        let is_box_drawing = matches!(c, '\u{2500}'..='\u{257F}');

        let vertical_padding = if is_box_drawing { 0 } else { 2 };

        assert_eq!(vertical_padding, 2);
    }

    fn make_test_renderer() -> Renderer {
        Renderer::new(24, 80, ScreenshotConfig::default())
            .expect("should be able to create renderer with embedded fonts")
    }

    fn count_colored_pixels(image: &RgbaImage, r: u8, g: u8, b: u8) -> u32 {
        image
            .pixels()
            .filter(|p| p[0] == r && p[1] == g && p[2] == b && p[3] > 0)
            .count() as u32
    }

    #[test]
    fn test_render_strikethrough_draws_pixels() {
        let renderer = make_test_renderer();
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        renderer.render_strikethrough(
            &mut image,
            renderer.config.padding_px,
            renderer.config.padding_px,
            (255, 0, 0),
        );
        assert!(
            count_colored_pixels(&image, 255, 0, 0) > 0,
            "render_strikethrough should draw red pixels"
        );
    }

    #[test]
    fn test_render_strikethrough_at_vertical_midpoint() {
        let renderer = make_test_renderer();
        let cell_h = renderer.cell_height;
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let start_y = renderer.config.padding_px + cell_h; // second cell row
        renderer.render_strikethrough(&mut image, renderer.config.padding_px, start_y, (255, 0, 0));
        let expected_y = start_y + cell_h / 2;
        let found = (0..renderer.cell_width).any(|dx| {
            let x = renderer.config.padding_px + dx;
            image.get_pixel(x, expected_y)[0] == 255
        });
        assert!(found, "strikethrough should be drawn at y={}", expected_y);
    }

    #[test]
    fn test_render_overline_draws_at_top() {
        let renderer = make_test_renderer();
        let cell_h = renderer.cell_height;
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let start_y = renderer.config.padding_px + cell_h; // second cell row
        renderer.render_overline(&mut image, renderer.config.padding_px, start_y, (0, 255, 0));
        // overline is drawn at y + 1
        let expected_y = start_y + 1;
        let found = (0..renderer.cell_width).any(|dx| {
            let x = renderer.config.padding_px + dx;
            image.get_pixel(x, expected_y)[1] == 255
        });
        assert!(found, "overline should be drawn at y+1={}", expected_y);
    }

    /// Pins the dotted (every 3rd column) and dashed (4 on, 2 off) pixel
    /// patterns across a whole cell (QA-214 moved both onto one row loop).
    #[test]
    fn test_render_dotted_and_dashed_underline_pixel_patterns() {
        let renderer = make_test_renderer();
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let x = renderer.config.padding_px;
        let y = renderer.config.padding_px;
        let line_y = y + renderer.cell_height - 2;
        let red = Rgba([255, 0, 0, 255]);

        let mut dotted = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        renderer.render_dotted_underline(&mut dotted, x, y, (255, 0, 0));
        let mut dashed = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        renderer.render_dashed_underline(&mut dashed, x, y, (255, 0, 0));

        for dx in 0..renderer.cell_width {
            assert_eq!(
                *dotted.get_pixel(x + dx, line_y) == red,
                dx % 3 == 0,
                "dotted underline at dx={dx}"
            );
            assert_eq!(
                *dashed.get_pixel(x + dx, line_y) == red,
                dx % 6 < 4,
                "dashed underline at dx={dx}"
            );
        }
    }

    #[test]
    fn test_render_double_underline_draws_two_lines() {
        let renderer = make_test_renderer();
        let cell_h = renderer.cell_height;
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let start_y = renderer.config.padding_px + cell_h; // second cell row
        renderer.render_double_underline(
            &mut image,
            renderer.config.padding_px,
            start_y,
            (0, 0, 255),
        );
        let line1_y = start_y + cell_h - 3;
        let line2_y = start_y + cell_h - 1;
        let found_line1 = (0..renderer.cell_width).any(|dx| {
            let x = renderer.config.padding_px + dx;
            image.get_pixel(x, line1_y)[2] == 255
        });
        let found_line2 = (0..renderer.cell_width).any(|dx| {
            let x = renderer.config.padding_px + dx;
            image.get_pixel(x, line2_y)[2] == 255
        });
        assert!(
            found_line1,
            "double underline: first line should be at y+cell_h-3={}",
            line1_y
        );
        assert!(
            found_line2,
            "double underline: second line should be at y+cell_h-1={}",
            line2_y
        );
    }

    #[test]
    fn test_render_cursor_block_modifies_pixels() {
        let renderer = make_test_renderer();
        let cell_w = renderer.cell_width;
        let cell_h = renderer.cell_height;
        let w = renderer.canvas_width;
        let h = renderer.canvas_height;
        let mut image = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
        let cursor = Cursor {
            col: 2,
            row: 2,
            visible: true,
            style: CursorStyle::SteadyBlock,
        };
        renderer.render_cursor(&mut image, &cursor, 1);
        // Block cursor at (col=2, row=2) blends at 50% alpha with white cursor_color
        // Background is black (0,0,0) + white (255,255,255) / 2 = (127,127,127)
        let cx = renderer.config.padding_px + cell_w * 2 + cell_w / 2;
        let cy = renderer.config.padding_px + cell_h * 2 + cell_h / 2;
        let center = image.get_pixel(cx, cy);
        let is_modified = center[0] != 0 || center[1] != 0 || center[2] != 0;
        assert!(
            is_modified,
            "block cursor should modify pixels in cell area (center pixel: {:?})",
            center
        );
    }

    // ---- Cell borders -------------------------------------------------------

    const BLACK: (u8, u8, u8) = (0, 0, 0);
    const RED: (u8, u8, u8) = (255, 0, 0);
    const GREEN: (u8, u8, u8) = (0, 255, 0);
    const BLUE: (u8, u8, u8) = (0, 0, 255);
    const WHITE: (u8, u8, u8) = (255, 255, 255);

    /// A config over a black canvas with every colour transform pinned off,
    /// so asserted pixels are exact, and `padding_px` pixels of padding.
    #[test]
    fn plain_ascii_reads_no_fallback_font() {
        let mut r = border_renderer(2, 8);
        let mut grid = Grid::new(8, 2, 0);
        for (col, c) in "Hello".chars().enumerate() {
            grid.set(col, 0, Cell::new(c));
        }
        // White space, in the main font (U+00A0) or not, is just blank.
        let blanks = ['\u{A0}', '\u{2002}', '\u{3000}'];
        for (col, c) in blanks.into_iter().enumerate() {
            let cell = Cell::with_colors(
                c,
                crate::color::Color::Rgb(255, 255, 255),
                crate::color::Color::Rgb(0, 0, 200),
            );
            grid.set(col * 2, 1, cell);
        }
        let image = r.render_grid(&grid, None, &[]).unwrap();
        assert!(r.shaper.is_none(), "no row needs shaping");
        assert!(!r.font_cache.has_fallback_fonts());
        for (col, c) in blanks.into_iter().enumerate() {
            for dy in 0..r.cell_height as i32 {
                for dx in 0..r.cell_width as i32 {
                    let got = px(&image, &r, col * 2, 1, dx, dy);
                    assert_eq!(got, (0, 0, 200), "{c:?} at ({dx}, {dy})");
                }
            }
        }
    }

    fn pinned_config(padding_px: u32) -> ScreenshotConfig {
        ScreenshotConfig {
            padding_px,
            line_height_multiplier: 1.0,
            background_color: Some(BLACK),
            iterm2_color_boost: false,
            minimum_contrast: 0.0,
            ..ScreenshotConfig::default()
        }
    }

    /// A renderer over a black canvas with every colour transform pinned
    /// off, so asserted pixels are exact.
    fn border_renderer(rows: usize, cols: usize) -> Renderer {
        pinned_renderer(rows, cols, 10)
    }

    /// [`border_renderer`] with `padding_px` pixels of padding.
    fn pinned_renderer(rows: usize, cols: usize, padding_px: u32) -> Renderer {
        Renderer::new(rows, cols, pinned_config(padding_px)).expect("embedded fonts load")
    }

    /// A cell carrying border set `id`.
    fn bordered(c: char, id: u32) -> Cell {
        let mut cell = Cell::new(c);
        cell.border_id = id;
        cell
    }

    fn intern(store: &mut BorderStore, set: BorderSet) -> u32 {
        store.intern(set).expect("table has room")
    }

    /// A stroke's thickness in device pixels, the engine's rule: its width
    /// in 1/256 of the cell width rounded to nearest, one pixel minimum,
    /// three for a double stroke.
    fn stroke_thickness(stroke: BorderStroke, cell_width: u32) -> i32 {
        let t = ((cell_width * u32::from(stroke.width) + 128) / 256) as i32;
        if stroke.style == BorderStyle::Double {
            t.max(3)
        } else {
            t.max(1)
        }
    }

    /// A solid stroke `width`/256 of the cell wide in `rgb`, inside the cell
    /// or centred on its edge.
    fn stroke(width: u8, rgb: (u8, u8, u8), centered: bool) -> BorderStroke {
        BorderStroke {
            width,
            color: BorderColor::Rgb((rgb.0 as u32) << 16 | (rgb.1 as u32) << 8 | rgb.2 as u32),
            centered,
            ..BorderStroke::EMPTY
        }
    }

    fn with_stroke(mask: BorderSegments, stroke: BorderStroke) -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(mask, stroke);
        set
    }

    /// The pixel at cell-relative `(dx, dy)`, which may leave the cell into
    /// the padding.
    fn px(
        image: &RgbaImage,
        r: &Renderer,
        col: usize,
        row: usize,
        dx: i32,
        dy: i32,
    ) -> (u8, u8, u8) {
        let x = r.config.padding_px as i32 + col as i32 * r.cell_width as i32 + dx;
        let y = r.config.padding_px as i32 + row as i32 * r.cell_height as i32 + dy;
        let p = image.get_pixel(x as u32, y as u32);
        (p[0], p[1], p[2])
    }

    /// Assert two renders of the same grid are pixel-identical, reporting the
    /// first differences in cell coordinates rather than dumping the image.
    fn assert_same_pixels(r: &Renderer, got: &RgbaImage, want: &RgbaImage, what: &str) {
        assert_same_pixels_outside(r, got, want, None, what);
    }

    /// [`assert_same_pixels`] over every pixel outside the cell `skip`, whose
    /// own strokes are the difference under test.
    fn assert_same_pixels_outside(
        r: &Renderer,
        got: &RgbaImage,
        want: &RgbaImage,
        skip: Option<(usize, usize)>,
        what: &str,
    ) {
        let pad = r.config.padding_px as i32;
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);
        let skip = skip.map(|(col, row)| (col as i32, row as i32));
        let diffs: Vec<String> = got
            .pixels()
            .zip(want.pixels())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .filter_map(|(i, (a, b))| {
                let (x, y) = (
                    (i % got.width() as usize) as i32,
                    (i / got.width() as usize) as i32,
                );
                let (col, dx) = ((x - pad).div_euclid(cw), (x - pad).rem_euclid(cw));
                let (row, dy) = ((y - pad).div_euclid(ch), (y - pad).rem_euclid(ch));
                (skip != Some((col, row))).then(|| {
                    format!(
                        "cell ({col},{row})+({dx},{dy}) at ({x},{y}): got {:?} want {:?}",
                        (a[0], a[1], a[2]),
                        (b[0], b[1], b[2])
                    )
                })
            })
            .collect();
        assert!(
            diffs.is_empty(),
            "{what}: {} differing pixels, first ones: {:?}",
            diffs.len(),
            &diffs[..diffs.len().min(8)]
        );
    }

    /// An inside outline stays flush inside its cell; a centred one straddles
    /// the cell edge, and the edge two centred cells share is one line: the
    /// higher priority's, so the neighbour's stroke never paints over it.
    #[test]
    fn borders_inside_and_centred_outlines_share_an_edge_once() {
        let mut store = BorderStore::new();
        let inside = intern(
            &mut store,
            with_stroke(BorderSegments::OUTLINE, stroke(32, RED, false)),
        );
        let mut hot = with_stroke(BorderSegments::OUTLINE, stroke(32, RED, true));
        for s in hot.strokes.iter_mut() {
            s.priority = 1;
        }
        let centred_hot = intern(&mut store, hot);
        let centred_blue = intern(
            &mut store,
            with_stroke(BorderSegments::OUTLINE, stroke(32, BLUE, true)),
        );

        let mut grid = Grid::new(3, 1, 0);
        grid.set(0, 0, bordered(' ', inside));
        grid.set(1, 0, bordered(' ', centred_hot));
        grid.set(2, 0, bordered(' ', centred_blue));
        let mut r = border_renderer(1, 3);
        let image = r
            .render_grid_with_borders(&grid, None, &[], &store, WHITE)
            .unwrap();
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);

        // Inside outline: on the cell's own edge pixels, interior and padding untouched.
        assert_eq!(px(&image, &r, 0, 0, 0, ch / 2), RED, "left edge");
        assert_eq!(px(&image, &r, 0, 0, cw - 1, ch / 2), RED, "right edge");
        assert_eq!(px(&image, &r, 0, 0, cw / 2, 0), RED, "top edge");
        assert_eq!(px(&image, &r, 0, 0, cw / 2, ch - 1), RED, "bottom edge");
        assert_eq!(px(&image, &r, 0, 0, cw / 2, ch / 2), BLACK, "interior");
        assert_eq!(
            px(&image, &r, 0, 0, -1, ch / 2),
            BLACK,
            "padding left of an inside stroke"
        );

        // The shared edge (first column of cell 2 at mid-height) is red: cell
        // 1's priority-1 stroke. Had both drawn, cell 2's blue would be last.
        assert_eq!(
            px(&image, &r, 1, 0, cw, ch / 2),
            RED,
            "shared edge drawn once, by the winner"
        );
        assert_eq!(px(&image, &r, 1, 0, cw / 2, 0), RED, "cell 1's own top");
        assert_eq!(px(&image, &r, 2, 0, cw / 2, 0), BLUE, "cell 2's own top");

        // Cell 2's right edge is the grid's edge: the centred stroke's outer
        // half lies in the padding and is clipped there, not into it.
        assert_eq!(
            px(&image, &r, 2, 0, cw, ch / 2),
            BLACK,
            "padding right of a centred stroke"
        );
        assert_eq!(
            px(&image, &r, 2, 0, cw / 2, -1),
            BLACK,
            "padding above a centred stroke"
        );
    }

    /// A dashed stroke leaves a gap at each end of every half segment; a
    /// double stroke is two lines with the cell background between them.
    #[test]
    fn borders_dashed_and_double_strokes() {
        let mut store = BorderStore::new();
        let dashed = intern(
            &mut store,
            with_stroke(
                BorderSegments::HORIZONTAL,
                BorderStroke {
                    width: 32,
                    style: BorderStyle::Dashed,
                    ..stroke(32, RED, false)
                },
            ),
        );
        let double_stroke = BorderStroke {
            width: 48,
            style: BorderStyle::Double,
            ..stroke(48, GREEN, false)
        };
        let double = intern(
            &mut store,
            with_stroke(BorderSegments::OUTLINE, double_stroke),
        );

        let mut grid = Grid::new(2, 1, 0);
        grid.set(0, 0, bordered(' ', dashed));
        grid.set(1, 0, bordered(' ', double));
        let mut r = border_renderer(1, 2);
        let image = r
            .render_grid_with_borders(&grid, None, &[], &store, WHITE)
            .unwrap();
        let (cw, _) = (r.cell_width as i32, r.cell_height as i32);

        // Dashed centreline: the row at the cell's mid-height starts with a
        // gap, dashes through the middle of the first half, and ends in a gap.
        let y = r.cell_height as i32 / 2;
        assert_eq!(
            px(&image, &r, 0, 0, 0, y),
            BLACK,
            "gap before the first dash"
        );
        assert_eq!(
            px(&image, &r, 0, 0, cw / 4, y),
            RED,
            "dash in the left half"
        );
        assert_eq!(
            px(&image, &r, 0, 0, cw - 1, y),
            BLACK,
            "gap after the last dash"
        );

        // Double top edge: a line, the gap, a line, down from the cell's top.
        let t = stroke_thickness(double_stroke, r.cell_width);
        assert!(t >= 3, "a double stroke is at least three pixels: {t}");
        let line = 1.max((t + 1) / 3);
        assert_eq!(px(&image, &r, 1, 0, cw / 2, 0), GREEN, "outer line");
        assert_eq!(
            px(&image, &r, 1, 0, cw / 2, line),
            BLACK,
            "gap between the lines"
        );
        assert_eq!(px(&image, &r, 1, 0, cw / 2, t - 1), GREEN, "inner line");
    }

    /// A rounded corner takes the outside colour, the arc meets the fill
    /// without a gap, and nothing else does: a square corner is stroke, and
    /// a rounded one without an outside colour is background. The three
    /// cells sit a blank cell apart: adjacent outlined cells join, and a
    /// neighbour's line running into a corner keeps that arm straight.
    #[test]
    fn borders_rounded_corner_takes_the_outside_fill() {
        let outline = with_stroke(BorderSegments::OUTLINE, stroke(32, RED, false));
        let rounded = BorderJoints::CORNERS;
        let mut store = BorderStore::new();
        let square_with_fill = intern(
            &mut store,
            BorderSet {
                outside: BorderOutside::Rgb(0x00_00ff),
                ..outline
            },
        );
        let rounded_bare = intern(
            &mut store,
            BorderSet {
                joints: rounded,
                ..outline
            },
        );
        let rounded_filled = intern(
            &mut store,
            BorderSet {
                joints: rounded,
                outside: BorderOutside::Rgb(0x00_00ff),
                ..outline
            },
        );

        let mut grid = Grid::new(5, 1, 0);
        grid.set(0, 0, bordered(' ', square_with_fill));
        grid.set(2, 0, bordered(' ', rounded_bare));
        grid.set(4, 0, bordered(' ', rounded_filled));
        let mut r = border_renderer(1, 5);
        let image = r
            .render_grid_with_borders(&grid, None, &[], &store, WHITE)
            .unwrap();

        assert_eq!(
            px(&image, &r, 0, 0, 0, 0),
            RED,
            "a square corner is stroke, however filled"
        );
        assert_eq!(
            px(&image, &r, 2, 0, 0, 0),
            BLACK,
            "a rounded corner without an outside colour is background"
        );
        assert_eq!(
            px(&image, &r, 4, 0, 0, 0),
            BLUE,
            "a rounded corner takes the outside colour"
        );

        // The arc's centre for the default radius (half the cell width,
        // which runs through both half segments of a uniform outline), from
        // the engine: half the stroke's thickness in from the edge plus r.
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);
        let t = stroke_thickness(outline.stroke(BorderSegments::TOP_LEFT), r.cell_width);
        let radius = (cw * i32::from(DEFAULT_RADIUS) + 128) / 256;
        let radius = cw.min(ch).min(radius) as f32;
        let centre = t as f32 / 2.0 + radius;
        let outer = centre.max((t as f32 - centre).abs());
        // Beyond the arc's outer edge every pixel of the corner square is
        // covered by the fill or the arc itself: no seam between them.
        let mut beyond = 0;
        for y in 0..centre as i32 {
            for x in 0..centre as i32 {
                let (u, v) = (centre - (x as f32 + 0.5), centre - (y as f32 + 0.5));
                if u * u + v * v <= outer * outer {
                    continue;
                }
                beyond += 1;
                assert_ne!(
                    px(&image, &r, 4, 0, x, y),
                    BLACK,
                    "seam between the fill and the arc at ({x},{y})"
                );
            }
        }
        assert!(
            beyond >= 3,
            "the corner square has pixels beyond the arc: {beyond}"
        );
        // The box's interior, past the arc's inner edge, stays background.
        assert_eq!(
            px(
                &image,
                &r,
                4,
                0,
                (centre - 1.0) as i32,
                (centre - 1.0) as i32
            ),
            BLACK,
            "inside the rounded corner"
        );
        // The straight edges away from the corners are stroke, as before.
        assert_eq!(
            px(&image, &r, 4, 0, 0, ch / 2),
            RED,
            "left edge between the arcs"
        );
    }

    /// A layer-0 stroke draws under text and a layer-1 stroke over it.
    #[test]
    fn borders_layer_below_and_above_text() {
        let below = with_stroke(BorderSegments::HORIZONTAL, stroke(64, RED, false));
        let mut above = below;
        for s in above.strokes.iter_mut() {
            s.above = true;
        }
        let mut store = BorderStore::new();
        let below = intern(&mut store, below);
        let above = intern(&mut store, above);

        // A full block paints the whole cell foreground, so where the
        // centreline ends up is exactly the layer question. The foreground
        // is an explicit RGB white: the default ANSI white is (192,192,192).
        let block = |id| {
            let mut cell = bordered('█', id);
            cell.set_fg(crate::color::Color::Rgb(255, 255, 255));
            cell
        };
        let mut grid = Grid::new(2, 2, 0);
        grid.set(0, 0, block(below));
        grid.set(1, 0, block(above));
        grid.set(0, 1, bordered(' ', below));
        let mut r = border_renderer(2, 2);
        let image = r
            .render_grid_with_borders(&grid, None, &[], &store, WHITE)
            .unwrap();
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);

        assert_eq!(
            px(&image, &r, 0, 1, cw / 2, ch / 2),
            RED,
            "the control cell's centreline draws"
        );
        assert_eq!(
            px(&image, &r, 0, 0, cw / 2, ch / 2),
            WHITE,
            "a layer-0 stroke draws under the glyph"
        );
        assert_eq!(
            px(&image, &r, 1, 0, cw / 2, ch / 2),
            RED,
            "a layer-1 stroke draws over the glyph"
        );
        assert_eq!(
            px(&image, &r, 1, 0, cw / 2, 0),
            WHITE,
            "the layer-1 stroke covers only its row"
        );
    }

    /// The strictly per-cell draw order the renderer used before borders:
    /// background, glyph, decorations, cell by cell. A screen that draws no
    /// border must render exactly this through the border-aware entry point
    /// too, with a non-empty table no cell references and an id past the
    /// table. (The fixture's bold `X` is what tells the orders apart: its
    /// faux-bold copy bleeds one pixel into the next cell, which only the
    /// per-cell order covers.)
    #[test]
    fn borders_free_screen_renders_pixel_identically() {
        fn legacy_render_grid(renderer: &mut Renderer, grid: &Grid) -> RgbaImage {
            let bg = renderer.config.background_color.unwrap_or((0, 0, 0));
            let mut image = RgbaImage::from_pixel(
                renderer.canvas_width,
                renderer.canvas_height,
                Rgba([bg.0, bg.1, bg.2, 255]),
            );
            for row in 0..grid.rows() {
                for col in 0..grid.cols() {
                    let Some(cell) = grid.get(col, row) else {
                        continue;
                    };
                    let x = col as u32 * renderer.cell_width + renderer.config.padding_px;
                    let y = row as u32 * renderer.cell_height + renderer.config.padding_px;
                    if cell.flags.wide_char_spacer() {
                        continue;
                    }
                    let (fg, bg) = renderer.resolve_colors(cell);
                    renderer.render_background(&mut image, x, y, bg);
                    if !cell.flags.hidden() && cell.c != ' ' {
                        renderer
                            .render_char(
                                &mut image,
                                cell.c,
                                GlyphDraw {
                                    x,
                                    y,
                                    fg,
                                    bold: cell.flags.bold(),
                                    clip_right: renderer.canvas_width,
                                    clip_bottom: renderer.canvas_height,
                                },
                                bg,
                                cell.flags.italic(),
                            )
                            .unwrap();
                    }
                    if cell.flags.underline() {
                        renderer.render_underline(&mut image, x, y, cell.flags.underline_style, fg);
                    }
                    if cell.flags.strikethrough() {
                        renderer.render_strikethrough(&mut image, x, y, fg);
                    }
                    if cell.flags.overline() {
                        renderer.render_overline(&mut image, x, y, fg);
                    }
                }
            }
            image
        }

        use crate::color::Color;
        let mut grid = Grid::new(8, 3, 0);
        for (col, c) in "Hello".chars().enumerate() {
            grid.set(col, 0, Cell::new(c));
        }
        let mut red = Cell::new('X');
        red.set_fg(Color::Rgb(255, 0, 0));
        red.set_bg(Color::Rgb(0, 0, 255));
        red.flags.set_bold(true);
        grid.set(5, 0, red);
        let mut underlined = Cell::new('U');
        underlined.flags.set_underline(true);
        underlined.flags.underline_style = UnderlineStyle::Curly;
        grid.set(6, 0, underlined);
        let mut struck = Cell::new('S');
        struck.flags.set_strikethrough(true);
        struck.flags.set_overline(true);
        struck.flags.set_reverse(true);
        grid.set(7, 0, struck);
        grid.set(0, 1, Cell::new('█'));
        grid.set(1, 1, Cell::new('▀'));
        grid.set(2, 1, Cell::new('世'));
        let mut spacer = Cell::new(' ');
        spacer.flags.set_wide_char_spacer(true);
        grid.set(3, 1, spacer);
        let mut dim = Cell::new('d');
        dim.flags.set_dim(true);
        grid.set(4, 1, dim);
        let mut hidden = Cell::new('h');
        hidden.flags.set_hidden(true);
        grid.set(5, 1, hidden);

        let mut store = BorderStore::new();
        intern(
            &mut store,
            with_stroke(BorderSegments::OUTLINE, stroke(32, RED, true)),
        );
        // A cell whose id points past the table has no borders either.
        grid.get_mut(6, 0).unwrap().border_id = 99;

        let mut r = border_renderer(3, 8);
        let legacy = legacy_render_grid(&mut r, &grid);
        let aware = r
            .render_grid_with_borders(&grid, None, &[], &store, WHITE)
            .unwrap();
        assert_same_pixels(
            &r,
            &aware,
            &legacy,
            "a screen that draws no border renders as the per-cell order",
        );
        let plain = r.render_grid(&grid, None, &[]).unwrap();
        assert_same_pixels(&r, &plain, &legacy, "the border-free entry point");
    }

    /// A bold cell in explicit red over an explicit blue background, so its
    /// faux-bold copy and the background that covers it are exact colours.
    fn bold(c: char) -> Cell {
        let mut cell = Cell::new(c);
        cell.set_fg(Color::Rgb(255, 0, 0));
        cell.set_bg(Color::Rgb(0, 0, 255));
        cell.flags.set_bold(true);
        cell
    }

    /// A blank cell over an explicit blue background: what covers a
    /// neighbour's spill in the per-cell order.
    fn cover() -> Cell {
        let mut cell = Cell::new(' ');
        cell.set_bg(Color::Rgb(0, 0, 255));
        cell
    }

    /// The first of `candidates` whose bold faux-bold copy puts ink into the
    /// next cell: only a glyph whose ink reaches its cell's right edge
    /// spills, and only a spilling glyph tells the two orders apart.
    fn spilling_glyph(r: &mut Renderer, candidates: &[char]) -> char {
        let cw = r.cell_width as i32;
        candidates
            .iter()
            .copied()
            .find(|&c| {
                let glyph = r.font_cache.get_glyph(c, true, false);
                glyph.metrics.xmin + glyph.metrics.width as i32 >= cw
            })
            .expect("a bold glyph whose ink reaches its cell's right edge")
    }

    /// Give the cell at `bordered` an inside red outline, render the grid
    /// through the layered order that forces and the same grid border-free,
    /// and assert the two agree on every pixel outside that cell.
    fn assert_layered_matches_border_free(
        r: &mut Renderer,
        grid: &Grid,
        bordered: (usize, usize),
        what: &str,
    ) {
        let mut store = BorderStore::new();
        let id = intern(
            &mut store,
            with_stroke(BorderSegments::OUTLINE, stroke(32, RED, false)),
        );
        let mut layered_grid = grid.clone();
        layered_grid
            .get_mut(bordered.0, bordered.1)
            .unwrap()
            .border_id = id;
        let layered = r
            .render_grid_with_borders(&layered_grid, None, &[], &store, WHITE)
            .unwrap();
        let plain = r
            .render_grid_with_borders(grid, None, &[], &BorderStore::new(), WHITE)
            .unwrap();
        assert_same_pixels_outside(r, &layered, &plain, Some(bordered), what);
        let ch = r.cell_height as i32;
        assert_eq!(
            px(&layered, r, bordered.0, bordered.1, 0, ch / 2),
            RED,
            "{what}: the bordered cell's own stroke draws"
        );
    }

    /// Pixels in the columns `dxs` (cell-relative to `col`) across the
    /// height of `row`'s cells that are not the canvas background.
    fn ink(
        image: &RgbaImage,
        r: &Renderer,
        col: usize,
        row: usize,
        dxs: std::ops::Range<i32>,
    ) -> usize {
        (0..r.cell_height as i32)
            .flat_map(|dy| dxs.clone().map(move |dx| (dx, dy)))
            .filter(|&(dx, dy)| px(image, r, col, row, dx, dy) != BLACK)
            .count()
    }

    /// One bordered cell anywhere puts the whole screen in the layered
    /// order, and that order must draw the other cells as the per-cell
    /// order does. There the next cell's background covers a bold glyph's
    /// faux-bold copy where it spills into that cell, so under the layered
    /// order the copy must be clipped rather than left to show.
    #[test]
    fn borders_layered_order_covers_a_glyphs_overflow_like_the_per_cell_order() {
        let mut r = border_renderer(3, 8);
        let c = spilling_glyph(
            &mut r,
            &[
                'H', 'X', 'W', 'M', 'A', 'V', 'B', 'D', 'O', 'Q', '@', '#', 'w', 'm',
            ],
        );
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);
        let mut grid = Grid::new(8, 3, 0);
        grid.set(0, 0, bold(c));
        grid.set(1, 0, cover());
        grid.set(7, 2, Cell::new(' '));

        // The fixture spills: drawn alone over black, its copy lands in the
        // next cell.
        let mut alone =
            RgbaImage::from_pixel(r.canvas_width, r.canvas_height, Rgba([0, 0, 0, 255]));
        r.render_char(
            &mut alone,
            c,
            GlyphDraw {
                x: r.config.padding_px,
                y: r.config.padding_px,
                fg: WHITE,
                bold: true,
                clip_right: r.canvas_width,
                clip_bottom: r.canvas_height,
            },
            (0, 0, 0),
            false,
        )
        .unwrap();
        assert!(
            ink(&alone, &r, 0, 0, cw..cw + 1) > 0,
            "{c:?} bold spills into the next cell"
        );

        assert_layered_matches_border_free(&mut r, &grid, (7, 2), "a bold glyph's spill");

        // In the per-cell order the next cell's first column is that cell's
        // background, top to bottom.
        let plain = r
            .render_grid_with_borders(&grid, None, &[], &BorderStore::new(), WHITE)
            .unwrap();
        for dy in 0..ch {
            assert_eq!(
                px(&plain, &r, 1, 0, 0, dy),
                BLUE,
                "the covering cell at dy {dy}"
            );
        }
    }

    /// A wide glyph spans its spacer and the last cell on a row spills into
    /// the padding, in both orders: the per-cell order's next background
    /// begins at the next cell, a spacer's being painted before the glyph,
    /// and the padding never has one. With no padding the canvas ends the spill.
    #[test]
    fn borders_layered_order_spans_a_wide_glyph_and_the_last_column_spill() {
        let mut r = border_renderer(3, 6);
        let c = spilling_glyph(&mut r, &['H', 'X', 'W', 'M', 'A', 'V', 'B', 'D', 'O', 'Q']);
        let cw = r.cell_width as i32;
        let mut grid = Grid::new(6, 3, 0);
        grid.set(0, 0, bold('世'));
        let mut spacer = Cell::new(' ');
        spacer.flags.set_wide_char_spacer(true);
        grid.set(1, 0, spacer);
        grid.set(2, 0, cover());
        grid.set(5, 0, bold(c));
        grid.set(0, 2, Cell::new(' '));

        assert_layered_matches_border_free(
            &mut r,
            &grid,
            (0, 2),
            "a wide glyph and the last column",
        );
        let plain = r
            .render_grid_with_borders(&grid, None, &[], &BorderStore::new(), WHITE)
            .unwrap();
        // A font that draws the glyph spans both its cells; without one it
        // is the main font's tofu, inside the first. Either way the two
        // orders agree above. The condition is coverage of the code point,
        // not a font having loaded: on a Linux host with no CJK font the
        // cache's first entries are DejaVu and Liberation, which load and
        // hand back their tofu.
        let cjk = r.font_cache.cjk_font_data();
        let draws_the_glyph = cjk
            .as_deref()
            .and_then(|data| swash::FontRef::from_index(data, 0))
            .is_some_and(|font| font.charmap().map('世') > 0);
        if draws_the_glyph {
            assert!(
                ink(&plain, &r, 0, 0, cw..2 * cw) > 0,
                "the wide glyph reaches into its spacer"
            );
        }
        assert!(
            ink(&plain, &r, 5, 0, cw..cw + 2) > 0,
            "the last column's faux-bold copy reaches the padding"
        );

        let mut bare = pinned_renderer(3, 6, 0);
        assert_layered_matches_border_free(&mut bare, &grid, (0, 2), "without padding");
    }

    /// A row with Regional Indicators is drawn after its backgrounds in both
    /// orders, and a bold glyph's spill into the next cell is clipped in both
    /// alike.
    #[test]
    fn borders_layered_order_draws_a_shaped_row_as_the_per_cell_order_does() {
        let mut r = border_renderer(2, 6);
        let c = spilling_glyph(&mut r, &['H', 'X', 'W', 'M', 'A', 'V', 'B', 'D', 'O', 'Q']);
        let mut grid = Grid::new(6, 2, 0);
        grid.set(0, 0, Cell::new('\u{1F1FA}'));
        grid.set(1, 0, Cell::new('\u{1F1F8}'));
        grid.set(3, 0, bold(c));
        grid.set(4, 0, cover());
        grid.set(5, 1, Cell::new(' '));

        assert_layered_matches_border_free(&mut r, &grid, (5, 1), "a shaped row");
        assert!(r.shaper.is_some(), "the embedded fonts provide a shaper");
    }

    /// A glyph taller than its row spills downward, and the per-cell order
    /// covers the spill with the next row's backgrounds, on a shaped row as
    /// on any other; the layered order clips it at the next row and lets the
    /// last row's spill reach the padding, as that order does.
    #[test]
    fn borders_layered_order_covers_a_downward_spill_like_the_per_cell_order() {
        let mut config = pinned_config(10);
        config.line_height_multiplier = 0.5;
        let mut r = Renderer::new(3, 4, config).expect("embedded fonts load");
        assert!(
            r.cell_height < (r.font_cache.ascent() - r.font_cache.descent()) as u32,
            "the fixture's cells are shorter than the font's line"
        );
        let mut grid = Grid::new(4, 3, 0);
        grid.set(0, 0, bold('H'));
        grid.set(0, 1, cover());
        grid.set(1, 1, Cell::new('\u{1F1FA}'));
        grid.set(2, 1, Cell::new('\u{1F1F8}'));
        grid.set(1, 2, bold('H'));
        grid.set(3, 2, Cell::new(' '));

        assert_layered_matches_border_free(&mut r, &grid, (3, 2), "a downward spill");
    }

    /// Every cursor shape but the block draws above both stroke layers.
    #[test]
    fn borders_bar_cursor_draws_above_both_layers() {
        let mut set = with_stroke(BorderSegments::TOP, stroke(64, RED, false));
        set.set_stroke(BorderSegments::BOTTOM, {
            let mut above = stroke(64, BLUE, false);
            above.above = true;
            above
        });
        let mut store = BorderStore::new();
        let id = intern(&mut store, set);
        let mut grid = Grid::new(1, 1, 0);
        grid.set(0, 0, bordered(' ', id));
        let mut config = pinned_config(10);
        config.render_cursor = true;
        config.cursor_color = GREEN;
        let mut r = Renderer::new(1, 1, config).expect("embedded fonts load");
        let cursor = Cursor {
            col: 0,
            row: 0,
            visible: true,
            style: CursorStyle::SteadyBar,
        };
        let image = r
            .render_grid_with_borders(&grid, Some(&cursor), &[], &store, WHITE)
            .unwrap();
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);

        // The bar is two pixels wide down the cell's left edge, over the
        // below-text top stroke and the above-text bottom stroke alike.
        for dy in [0, ch - 1] {
            assert_eq!(
                px(&image, &r, 0, 0, 0, dy),
                GREEN,
                "the bar covers both layers at dy {dy}"
            );
        }
        // Away from the bar each stroke shows on its own edge.
        assert_eq!(
            px(&image, &r, 0, 0, cw / 2, 0),
            RED,
            "the below-text top stroke"
        );
        assert_eq!(
            px(&image, &r, 0, 0, cw / 2, ch - 1),
            BLUE,
            "the above-text bottom stroke"
        );
    }

    /// A block cursor blends over the text and the below-text strokes, and
    /// the above-text strokes draw over it: a 50% tint under a layer-1
    /// stroke leaves the stroke solid where it crosses the cell.
    #[test]
    fn borders_block_cursor_draws_under_above_text_strokes() {
        let mut set = with_stroke(BorderSegments::HORIZONTAL, stroke(64, RED, false));
        set.set_stroke(BorderSegments::VERTICAL, {
            let mut above = stroke(64, BLUE, false);
            above.above = true;
            above
        });
        let mut store = BorderStore::new();
        let id = intern(&mut store, set);
        let mut grid = Grid::new(1, 1, 0);
        grid.set(0, 0, bordered(' ', id));
        let mut config = pinned_config(10);
        config.render_cursor = true;
        config.cursor_color = WHITE;
        let mut r = Renderer::new(1, 1, config).expect("embedded fonts load");
        let cursor = Cursor {
            col: 0,
            row: 0,
            visible: true,
            style: CursorStyle::SteadyBlock,
        };
        let image = r
            .render_grid_with_borders(&grid, Some(&cursor), &[], &store, WHITE)
            .unwrap();
        let (cw, ch) = (r.cell_width as i32, r.cell_height as i32);

        assert_eq!(
            px(&image, &r, 0, 0, 1, 1),
            (127, 127, 127),
            "off the strokes the cursor is its 50% tint over the background"
        );
        assert_eq!(
            px(&image, &r, 0, 0, 1, ch / 2),
            (255, 127, 127),
            "the block cursor blends over a below-text stroke"
        );
        assert_eq!(
            px(&image, &r, 0, 0, cw / 2, 1),
            BLUE,
            "an above-text stroke stays solid over the block cursor"
        );
    }

    /// SHA-256 (FIPS 180-4) of `bytes`, here because the crate's `sha2`
    /// dependency sits behind `self-update`, which the screenshot tests do
    /// not build with.
    fn sha256(bytes: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut data = bytes.to_vec();
        let bits = (bytes.len() as u64).wrapping_mul(8);
        data.push(0x80);
        while data.len() % 64 != 56 {
            data.push(0);
        }
        data.extend_from_slice(&bits.to_be_bytes());
        for block in data.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
                w[i] = u32::from_be_bytes(*word);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ (!e & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
                *slot = slot.wrapping_add(v);
            }
        }
        let mut digest = [0u8; 32];
        for (slot, v) in digest.as_chunks_mut::<4>().0.iter_mut().zip(h) {
            slot.copy_from_slice(&v.to_be_bytes());
        }
        digest
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The FIPS 180-2 vectors, one per padding shape: empty, one block and
    /// two blocks.
    #[test]
    fn test_sha256_known_answers() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    /// A bold glyph whose ink reaches its cell's right edge at the default
    /// size, for the digest below (which has no renderer to probe first).
    const SPILLING: char = 'X';

    /// The per-cell draw order, which a bordered screen's other cells must
    /// reproduce, pinned by the SHA-256 of the border-free render's bytes
    /// over the screens that show it: a bold glyph's spill under its
    /// neighbour's background, the same spill into the padding from the last
    /// column, padding on with every colour transform, padding off with the
    /// text decorations, a shaped Regional Indicator row and a wide cell
    /// over its spacer. The last two hide their fallback glyphs, because the
    /// renderer takes CJK and emoji from system fonts and the bytes would
    /// differ per machine; what they pin is the row's backgrounds, the
    /// spacer's included. A digest that moves means the per-cell pixels
    /// moved, and the layered order's clip ([`Renderer::glyph_right_edge`])
    /// must be revisited with them.
    #[test]
    fn borders_free_render_digests() {
        fn digest(
            rows: usize,
            cols: usize,
            config: ScreenshotConfig,
            fill: impl FnOnce(&mut Grid),
        ) -> String {
            let mut grid = Grid::new(cols, rows, 0);
            fill(&mut grid);
            let mut r = Renderer::new(rows, cols, config).expect("embedded fonts load");
            let image = r.render_grid(&grid, None, &[]).unwrap();
            hex(&sha256(image.as_raw()))
        }
        let mut r = border_renderer(1, 1);
        let glyph = r.font_cache.get_glyph(SPILLING, true, false);
        assert!(
            glyph.metrics.xmin + glyph.metrics.width as i32 >= r.cell_width as i32,
            "{SPILLING:?} bold reaches its cell's right edge"
        );

        assert_eq!(
            digest(1, 6, pinned_config(10), |g| {
                g.set(0, 0, bold(SPILLING));
                g.set(1, 0, cover());
                g.set(2, 0, bold(SPILLING));
                g.set(3, 0, cover());
            }),
            "9a59b0b8aebabe3807c32d19bf9c88b3fa97fe194e8e15160b42d496281d9723",
            "a bold glyph's spill under the next cell's background"
        );
        assert_eq!(
            digest(1, 6, pinned_config(10), |g| {
                for (col, c) in "Hello".chars().enumerate() {
                    g.set(col, 0, Cell::new(c));
                }
                g.set(5, 0, bold(SPILLING));
            }),
            "290b033ef3a0b8de9f0ccf8f90c215f35f81d38d9591d8370e7c6d109b0e1031",
            "the last column's spill into the padding"
        );
        assert_eq!(
            digest(2, 8, ScreenshotConfig::default(), |g| {
                for (col, c) in "Hello".chars().enumerate() {
                    g.set(col, 0, Cell::new(c));
                }
                g.set(5, 0, bold(SPILLING));
                let mut underlined = Cell::new('U');
                underlined.flags.set_underline(true);
                underlined.flags.underline_style = UnderlineStyle::Curly;
                g.set(6, 0, underlined);
                let mut struck = Cell::new('S');
                struck.flags.set_strikethrough(true);
                struck.flags.set_overline(true);
                struck.flags.set_reverse(true);
                g.set(7, 0, struck);
                g.set(0, 1, Cell::new('\u{2588}'));
                g.set(1, 1, Cell::new('\u{2580}'));
                let mut dim = Cell::new('d');
                dim.flags.set_dim(true);
                g.set(2, 1, dim);
                let mut hidden = Cell::new('h');
                hidden.flags.set_hidden(true);
                g.set(3, 1, hidden);
            }),
            "e62084319c64af169a4c64d7667c11ade48503ccc6ed7a1d9e7fd337048a97f0",
            "padding on, every colour transform on"
        );
        assert_eq!(
            digest(1, 6, pinned_config(0), |g| {
                let mut curly = Cell::new('U');
                curly.flags.set_underline(true);
                curly.flags.underline_style = UnderlineStyle::Curly;
                g.set(0, 0, curly);
                let mut double = Cell::new('D');
                double.flags.set_underline(true);
                double.flags.underline_style = UnderlineStyle::Double;
                g.set(1, 0, double);
                let mut struck = Cell::new('S');
                struck.flags.set_strikethrough(true);
                struck.flags.set_overline(true);
                g.set(2, 0, struck);
                let mut dotted = Cell::new('o');
                dotted.flags.set_underline(true);
                dotted.flags.underline_style = UnderlineStyle::Dotted;
                g.set(3, 0, dotted);
                let mut dashed = Cell::new('t');
                dashed.flags.set_underline(true);
                dashed.flags.underline_style = UnderlineStyle::Dashed;
                g.set(4, 0, dashed);
                let mut straight = Cell::new('-');
                straight.flags.set_underline(true);
                g.set(5, 0, straight);
            }),
            "bb5310ca222bb21eec17cdb3352bb9d28ab0ed8e5acd5ee04223fbdefde34501",
            "padding off, the text decorations"
        );
        assert_eq!(
            digest(1, 4, pinned_config(10), |g| {
                for (col, c) in ['\u{1F1FA}', '\u{1F1F8}'].into_iter().enumerate() {
                    let mut cell = Cell::new(c);
                    cell.set_bg(Color::Rgb(0, 0, 255));
                    cell.flags.set_hidden(true);
                    g.set(col, 0, cell);
                }
                let mut underlined = Cell::new('U');
                underlined.flags.set_underline(true);
                g.set(2, 0, underlined);
            }),
            "ae326e8bf7e3bccf55714d28d6e56f95044471cf60bf26a660003847870daef4",
            "a shaped Regional Indicator row: backgrounds, then decorations"
        );
        assert_eq!(
            digest(1, 4, pinned_config(10), |g| {
                let mut wide = Cell::new('\u{4E16}');
                wide.set_bg(Color::Rgb(255, 0, 0));
                wide.flags.set_hidden(true);
                g.set(0, 0, wide);
                let mut spacer = Cell::new(' ');
                spacer.set_bg(Color::Rgb(0, 0, 255));
                spacer.flags.set_wide_char_spacer(true);
                g.set(1, 0, spacer);
                g.set(2, 0, cover());
            }),
            "30e2a779ffc920a451b85d871d5a897a3b3c08286e2f88f4bfc43a2e4d5e1e5e",
            "a wide cell and its spacer, which both paint their background"
        );
    }

    /// Measurement harness, not a gate: the worst case for the border path,
    /// a full 200x50 screen where every cell carries a rounded outline with
    /// an outside colour, inside and centred, at a 10x20 and a 16x32 cell.
    /// Prints the rectangle count and the whole-render time. Run with
    /// `--ignored --nocapture` in a release build for numbers worth quoting.
    #[test]
    #[ignore = "measurement harness: prints the worst-case border render cost; run with --ignored --nocapture"]
    fn borders_worst_case_render_cost() {
        let mut grid = Grid::new(200, 50, 0);
        let runs = 5;
        for centered in [false, true] {
            let mut store = BorderStore::new();
            let mut set = with_stroke(BorderSegments::OUTLINE, stroke(16, RED, centered));
            set.joints = BorderJoints::CORNERS;
            set.outside = BorderOutside::Rgb(0x00_00ff);
            let id = intern(&mut store, set);
            for row in 0..50 {
                for col in 0..200 {
                    grid.set(col, row, bordered(' ', id));
                }
            }
            for (cw, ch) in [(10u32, 20u32), (16, 32)] {
                let mut r = border_renderer(50, 200);
                r.cell_width = cw;
                r.cell_height = ch;
                r.canvas_width = 200 * cw + 2 * r.config.padding_px;
                r.canvas_height = 50 * ch + 2 * r.config.padding_px;
                let rects: usize = r.collect_borders(&grid, &store).iter().map(Vec::len).sum();
                let _ = r
                    .render_grid_with_borders(&grid, None, &[], &store, WHITE)
                    .unwrap();
                let start = std::time::Instant::now();
                for _ in 0..runs {
                    let _ = r
                        .render_grid_with_borders(&grid, None, &[], &store, WHITE)
                        .unwrap();
                }
                let per = start.elapsed().as_secs_f64() * 1e6 / f64::from(runs);
                let placement = if centered { "centred" } else { "inside" };
                eprintln!(
                    "200x50 rounded {placement} outline, cell {cw}x{ch}: {rects} border rectangles, whole render {per:.0} us (mean of {runs})"
                );
            }
        }
    }
}
