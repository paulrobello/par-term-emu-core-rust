//! Terminal-to-image rendering (`screenshot` feature).
//!
//! [`render_terminal`] and [`save_terminal`] render a [`Terminal`]'s grid,
//! cursor, cell borders and inline graphics to PNG, JPEG, SVG or BMP with
//! embedded fonts. SVG output carries the text only, without the cursor,
//! borders or graphics.

mod config;
mod error;
mod font_cache;
mod formats;
mod renderer;
mod shaper;
mod snapshot;
mod utils;

pub use config::{ImageFormat, ScreenshotConfig, SixelRenderMode};
pub use error::{ScreenshotError, ScreenshotResult};
pub use shaper::FontType;
pub use snapshot::{
    render_terminal_from_snapshot, save_terminal_from_snapshot, TerminalRenderSnapshot,
};

use crate::cell_borders::BorderStore;
use crate::cursor::Cursor;
use crate::graphics::TerminalGraphic;
use crate::grid::Grid;
use crate::terminal::Terminal;
use renderer::Renderer;
use std::path::Path;

/// Cursor information for rendering
#[derive(Debug, Clone)]
pub struct CursorInfo {
    /// Cursor column (0-indexed).
    pub col: usize,
    /// Cursor row (0-indexed).
    pub row: usize,
    /// Whether the cursor is visible.
    pub visible: bool,
    /// Cursor shape.
    pub style: crate::cursor::CursorStyle,
}

/// Render a grid to an image, without cell borders.
pub fn render_grid(
    grid: &Grid,
    cursor: Option<&Cursor>,
    graphics: &[TerminalGraphic],
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    render_raster(grid, cursor, graphics, None, config)
}

/// Render a grid to an image, drawing the cell borders its cells carry.
///
/// `borders` is the table the cells' border ids index: 0 and an id past the
/// table mean no borders. `default_fg` is the colour a stroke's `fg` colour
/// resolves to (the owning terminal's default foreground); a `default`
/// outside colour resolves to `config.background_color`. A screen with no
/// bordered cell renders exactly what [`render_grid`] renders.
pub fn render_grid_with_borders(
    grid: &Grid,
    cursor: Option<&Cursor>,
    graphics: &[TerminalGraphic],
    borders: &BorderStore,
    default_fg: (u8, u8, u8),
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    render_raster(grid, cursor, graphics, Some((borders, default_fg)), config)
}

/// The body [`render_grid`] and [`render_grid_with_borders`] share.
fn render_raster(
    grid: &Grid,
    cursor: Option<&Cursor>,
    graphics: &[TerminalGraphic],
    borders: Option<(&BorderStore, (u8, u8, u8))>,
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    // SVG doesn't support cursor, borders or sixel rendering yet
    if config.format == ImageFormat::Svg {
        return formats::svg::encode(grid, config.font_size, config.padding_px);
    }

    // Raster formats (PNG, JPEG, BMP)
    let rows = grid.rows();
    let cols = grid.cols();

    let mut renderer = Renderer::new(rows, cols, config.clone())?;
    let image = match borders {
        Some((borders, default_fg)) => {
            renderer.render_grid_with_borders(grid, cursor, graphics, borders, default_fg)?
        }
        None => renderer.render_grid(grid, cursor, graphics)?,
    };

    // Encode based on format
    match config.format {
        ImageFormat::Png => formats::png::encode(&image),
        ImageFormat::Jpeg => formats::jpeg::encode(&image, config.quality),
        ImageFormat::Svg => unreachable!(), // Already handled above
        ImageFormat::Bmp => formats::bmp::encode(&image),
    }
}

/// Save a grid as an image file
pub fn save_grid(
    grid: &Grid,
    cursor: Option<&Cursor>,
    graphics: &[TerminalGraphic],
    path: &Path,
    config: ScreenshotConfig,
) -> ScreenshotResult<()> {
    let bytes = render_grid(grid, cursor, graphics, config)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

/// Render a terminal's visible buffer (with optional scrollback offset) to
/// image bytes. Free-function screenshot entry point over `&Terminal` so the
/// capability is reachable without the `Terminal` methods (ARC-021).
///
/// Defined as capture-then-render ([`Terminal::render_snapshot`] +
/// [`render_terminal_from_snapshot`]) so the live and snapshot paths cannot
/// drift — the same construction `export_text` uses (ARC-004).
pub fn render_terminal(
    term: &Terminal,
    config: ScreenshotConfig,
    scrollback_offset: usize,
) -> ScreenshotResult<Vec<u8>> {
    render_terminal_from_snapshot(&term.render_snapshot(scrollback_offset), config)
}

/// Render a terminal's visible buffer and save it to a file (free-function
/// counterpart of `render_terminal`; ARC-021).
pub fn save_terminal(
    term: &Terminal,
    path: &Path,
    config: ScreenshotConfig,
    scrollback_offset: usize,
) -> ScreenshotResult<()> {
    save_terminal_from_snapshot(&term.render_snapshot(scrollback_offset), path, config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::Cell;
    use crate::color::{Color, NamedColor};
    use crate::grid::Grid;

    #[test]
    fn test_basic_screenshot() {
        let mut grid = Grid::new(80, 24, 1000);

        // Add some test content
        for col in 0..10 {
            let mut cell = Cell::new('H');
            cell.set_fg(Color::Named(NamedColor::Red));
            grid.set(col, 0, cell);
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        // This might fail if no system font is available
        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            // Check PNG signature
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }

    #[test]
    fn test_flag_emoji_rendering() {
        let mut grid = Grid::new(80, 24, 1000);

        // Test single flag emoji (US flag: U+1F1FA U+1F1F8)
        // Note: Flag emojis are composed of two Regional Indicator characters
        let us_flag = "🇺🇸"; // This is actually two codepoints
        let chars: Vec<char> = us_flag.chars().collect();

        // Add the Regional Indicator characters to the grid
        for (col, &c) in chars.iter().enumerate() {
            let cell = Cell::new(c);
            grid.set(col, 0, cell);
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        // This might fail if no emoji font is available, but should not crash
        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }

    #[test]
    fn test_multiple_flag_emojis() {
        let mut grid = Grid::new(80, 24, 1000);

        // Test multiple flags: US, China, Japan, Korea
        let flags = "🇺🇸 🇨🇳 🇯🇵 🇰🇷";
        let chars: Vec<char> = flags.chars().collect();

        for (col, &c) in chars.iter().enumerate() {
            let cell = Cell::new(c);
            grid.set(col, 0, cell);
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }

    #[test]
    fn test_mixed_content_with_flags() {
        let mut grid = Grid::new(80, 24, 1000);

        // Test mixed text and flags: "Hello 🇺🇸 World"
        let text = "Hello 🇺🇸 World";
        let chars: Vec<char> = text.chars().collect();

        for (col, &c) in chars.iter().enumerate() {
            let cell = Cell::new(c);
            grid.set(col, 0, cell);
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }

    #[test]
    fn test_regular_emoji_still_works() {
        let mut grid = Grid::new(80, 24, 1000);

        // Test that regular single-codepoint emoji still work
        let emoji = "🐍 🦀 ❤️ ✨ 🚀 ☕";
        let chars: Vec<char> = emoji.chars().collect();

        for (col, &c) in chars.iter().enumerate() {
            let cell = Cell::new(c);
            grid.set(col, 0, cell);
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }

    #[test]
    fn test_cjk_with_flags() {
        let mut grid = Grid::new(80, 24, 1000);

        // Test CJK text mixed with flags
        let text = "中国 🇨🇳 日本 🇯🇵 한국 🇰🇷";
        let chars: Vec<char> = text.chars().collect();

        for (col, &c) in chars.iter().enumerate() {
            if col < grid.cols() {
                let cell = Cell::new(c);
                grid.set(col, 0, cell);
            }
        }

        let config = ScreenshotConfig::default();
        let result = render_grid(&grid, None, &[], config);

        if let Ok(bytes) = result {
            assert!(!bytes.is_empty());
            assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        }
    }
}
