//! What a screenshot shows, read back from the encoded image.

use super::*;
use crate::color::Color;
use crate::graphics::{next_graphic_id, GraphicProtocol};

const COLS: usize = 6;
const ROWS: usize = 4;
const WHITE: [u8; 3] = [255, 255, 255];
const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const BLACK: [u8; 3] = [0, 0, 0];
const THEME_BG: [u8; 3] = [200, 210, 220];
const MODES: [SixelRenderMode; 2] = [SixelRenderMode::HalfBlocks, SixelRenderMode::Pixels];

/// A screenshot with the pixel geometry of its cells.
struct Shot {
    image: image::RgbaImage,
    cw: u32,
    ch: u32,
    rows_above: u32,
}

impl Shot {
    fn take(term: &Terminal, config: ScreenshotConfig) -> Self {
        let pad = config.padding_px;
        let rows_above = if config.include_scrollback {
            term.active_grid().scrollback_len() as u32
        } else {
            0
        };
        let bytes = render_terminal(term, config, 0).unwrap();
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        Shot {
            cw: (image.width() - 2 * pad) / term.active_grid().cols() as u32,
            ch: (image.height() - 2 * pad) / (term.active_grid().rows() as u32 + rows_above),
            image,
            rows_above,
        }
    }

    /// The pixel `(dx, dy)` of the cell at `(col, row)` of the image.
    fn at(&self, col: u32, row: u32, dx: u32, dy: u32) -> [u8; 3] {
        let p = self
            .image
            .get_pixel(10 + col * self.cw + dx, 10 + row * self.ch + dy);
        [p[0], p[1], p[2]]
    }

    fn top(&self, col: u32, row: u32) -> [u8; 3] {
        self.at(col, row, self.cw / 2, 1)
    }

    fn bottom(&self, col: u32, row: u32) -> [u8; 3] {
        self.at(col, row, self.cw / 2, self.ch - 2)
    }

    fn padding(&self) -> [u8; 3] {
        let p = self.image.get_pixel(2, 2);
        [p[0], p[1], p[2]]
    }
}

fn mode_config(mode: SixelRenderMode) -> ScreenshotConfig {
    ScreenshotConfig {
        sixel_render_mode: mode,
        ..ScreenshotConfig::default()
    }
}

/// The cell size of the default config, in pixels.
fn cell() -> (usize, usize) {
    let shot = Shot::take(&Terminal::new(COLS, ROWS), ScreenshotConfig::default());
    (shot.cw as usize, shot.ch as usize)
}

/// Add an image of `cols` by `rows` cells at `position`, coloured by
/// `rgba(y)` of its pixel rows.
fn add_image(
    term: &mut Terminal,
    position: (usize, usize),
    (cols, rows): (usize, usize),
    z: i32,
    rgba: impl Fn(usize, usize) -> [u8; 4],
) {
    let (cw, ch) = cell();
    let (width, height) = (cols * cw, rows * ch);
    let rgba = &rgba;
    let pixels = (0..height)
        .flat_map(|y| (0..width).flat_map(move |_| rgba(y, height)))
        .collect();
    let mut graphic = TerminalGraphic::new(
        next_graphic_id(),
        GraphicProtocol::Kitty,
        position,
        width,
        height,
        pixels,
    );
    graphic.set_cell_dimensions(cw as u32, ch as u32);
    graphic.placement.z_index = z;
    term.graphics_store_mut().add_graphic(graphic);
}

fn solid([r, g, b]: [u8; 3]) -> impl Fn(usize, usize) -> [u8; 4] {
    move |_, _| [r, g, b, 255]
}

fn term_with(input: &str) -> Terminal {
    let mut term = Terminal::new(COLS, ROWS);
    term.process(input.as_bytes());
    term
}

/// A screen whose every cell has a white background.
fn white_screen() -> Terminal {
    term_with(&format!(
        "\x1b[48;2;255;255;255m{}\x1b[H",
        " ".repeat(COLS * ROWS - 1)
    ))
}

#[test]
fn a_transparent_image_leaves_what_is_under_it() {
    for mode in MODES {
        let mut term = white_screen();
        add_image(&mut term, (0, 0), (2, 2), 0, |_, _| [0, 0, 0, 0]);
        let shot = Shot::take(&term, mode_config(mode));
        assert_eq!(shot.top(0, 0), WHITE, "{mode:?}");
        assert_eq!(shot.bottom(1, 1), WHITE, "{mode:?}");
    }
}

#[test]
fn each_half_of_a_cell_keeps_its_own_transparency() {
    for mode in MODES {
        let mut term = white_screen();
        add_image(&mut term, (0, 0), (1, 1), 0, |y, h| {
            [255, 0, 0, if y < h / 2 { 255 } else { 0 }]
        });
        add_image(&mut term, (2, 0), (1, 1), 0, |_, _| [255, 0, 0, 128]);
        add_image(&mut term, (4, 0), (1, 1), 0, solid(RED));
        let shot = Shot::take(&term, mode_config(mode));
        assert_eq!(shot.top(0, 0), RED, "{mode:?}");
        assert_eq!(shot.bottom(0, 0), WHITE, "{mode:?}");
        assert_eq!(shot.top(2, 0), [255, 126, 126], "{mode:?}");
        assert_eq!(shot.bottom(2, 0), [255, 126, 126], "{mode:?}");
        for dy in 0..shot.ch {
            assert_eq!(shot.at(4, 0, 0, dy), RED, "{mode:?} opaque row {dy}");
        }
    }
}
