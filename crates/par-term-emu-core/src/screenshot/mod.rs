//! Terminal-to-image rendering (`screenshot` feature).
//!
//! [`render_terminal`] and [`save_terminal`] render a [`Terminal`]'s grid,
//! cursor, cell borders and inline graphics to PNG, JPEG, SVG or BMP with
//! embedded fonts. SVG output carries the text and the cell backgrounds,
//! without the cursor, borders or graphics.

mod config;
mod error;
mod font_cache;
mod formats;
mod placeholders;
mod renderer;
mod shaper;
mod snapshot;
#[cfg(test)]
pub(crate) use snapshot::CAPTURED_HISTORY;
mod utils;

pub use config::{ImageFormat, ScreenshotConfig, SixelRenderMode};
pub use error::{ScreenshotError, ScreenshotResult};
pub use shaper::FontType;
pub use snapshot::{
    render_terminal_from_snapshot, save_terminal_from_snapshot, TerminalRenderSnapshot,
};

use crate::cell::Cell;
use crate::cell_borders::BorderStore;
use crate::color::{Color, NamedColor};
use crate::cursor::Cursor;
use crate::graphics::snapshot::VirtualImage;
use crate::graphics::TerminalGraphic;
use crate::grid::Grid;
use crate::terminal::Terminal;
use renderer::{PlacedGraphic, Renderer};
use std::borrow::Cow;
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
///
/// With `include_scrollback` the grid's scrollback is laid out above its
/// screen, as [`render_terminal`] does.
pub fn render_grid(
    grid: &Grid,
    cursor: Option<&Cursor>,
    graphics: &[TerminalGraphic],
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    let history = History::of_grid(grid, &config);
    let images = Images {
        placed: graphics,
        ..Default::default()
    };
    render_view(grid, &history, cursor, images, None, None, config)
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
    let history = History::of_grid(grid, &config);
    let borders = Borders {
        store: borders,
        default_fg,
        remap: &[],
    };
    render_view(
        grid,
        &history,
        cursor,
        Images {
            placed: graphics,
            ..Default::default()
        },
        Some(borders),
        None,
        config,
    )
}

/// A terminal's default colours. A render of a bare grid has none, and takes
/// every cell's colours as they are.
#[derive(Debug, Clone, Copy)]
struct DefaultColors {
    fg: Color,
    bg: Color,
}

/// A cell's foreground and background under `defaults`. The default
/// foreground reads as `defaults.fg` and the default background as
/// `background`, the colour of the canvas. A default is recognised by value,
/// as `Terminal::resolve_cell_colors` does (ARC-101).
fn cell_colors(
    cell: &Cell,
    defaults: Option<DefaultColors>,
    background: (u8, u8, u8),
) -> (Color, Color) {
    let (mut fg, mut bg) = (cell.fg(), cell.bg());
    if let Some(defaults) = defaults {
        if fg == Color::Named(NamedColor::White) || fg == defaults.fg {
            fg = defaults.fg;
        }
        if bg == Color::Named(NamedColor::Black) || bg == defaults.bg {
            bg = Color::Rgb(background.0, background.1, background.2);
        }
    }
    (fg, bg)
}

/// The foreground a cell's text is drawn in: `fg` from [`cell_colors`] with
/// bold brightening, the link colour and the bold colour applied, in that
/// order. Reverse video swaps after this.
fn themed_fg(cell: &Cell, mut fg: Color, config: &ScreenshotConfig) -> (u8, u8, u8) {
    if config.brightens_bold() && cell.flags.bold() {
        if let Color::Named(named) = fg {
            if (named as u8) < 8 {
                fg = Color::Named(NamedColor::from_u8(named as u8 + 8));
            }
        }
    }
    let mut rgb = fg.to_rgb();
    if cell.flags.hyperlink_id.is_some() {
        rgb = config.link_color.unwrap_or(rgb);
    }
    if cell.flags.bold() && config.uses_bold_color() {
        rgb = config.bold_color.unwrap_or(rgb);
    }
    rgb
}

/// The border table of a render.
struct Borders<'a> {
    store: &'a BorderStore,
    default_fg: (u8, u8, u8),
    /// What each cell's border id reads as; empty when every id is itself.
    remap: &'a [u32],
}

/// The scrollback a render lays out above its view.
#[derive(Default)]
struct History<'a> {
    /// Oldest first.
    rows: Vec<&'a [Cell]>,
    /// The scrollback index of `rows[0]`.
    first_line: usize,
    /// The graphics that have left the screen.
    graphics: &'a [TerminalGraphic],
}

impl<'a> History<'a> {
    /// The newest rows of `rows`, the oldest of which is scrollback line
    /// `first_line`, that `config` asks for.
    fn new(rows: Vec<&'a [Cell]>, first_line: usize, config: &ScreenshotConfig) -> Self {
        let wanted = wanted_history(rows.len(), config);
        let skipped = rows.len() - wanted;
        History {
            rows: rows[skipped..].to_vec(),
            first_line: first_line + skipped,
            graphics: &[],
        }
    }

    fn of_grid(grid: &'a Grid, config: &ScreenshotConfig) -> Self {
        let lines = 0..grid.scrollback_len();
        let rows = lines.filter_map(|i| grid.scrollback_line(i)).collect();
        History::new(rows, 0, config)
    }
}

/// How many of `available` history lines `config` asks for.
fn wanted_history(available: usize, config: &ScreenshotConfig) -> usize {
    if !config.include_scrollback {
        return 0;
    }
    config
        .scrollback_lines
        .map_or(available, |n| n.min(available))
}

/// `history` above `view`, as one grid as wide as the view.
fn stack(history: &[&[Cell]], view: &Grid) -> Grid {
    let mut grid = Grid::new(view.cols(), history.len() + view.rows(), 0);
    let screen = (0..view.rows()).filter_map(|row| view.row(row));
    for (row, line) in history.iter().copied().chain(screen).enumerate() {
        for (col, cell) in line.iter().enumerate() {
            grid.set(col, row, cell.clone());
        }
    }
    grid
}

/// `grid` with its border ids read through `remap`. A table copied from a
/// valid store maps every id to itself, so the grid stays borrowed; only an
/// edited table pays for the copy.
fn with_border_ids<'a>(mut grid: Cow<'a, Grid>, remap: &[u32]) -> Cow<'a, Grid> {
    if remap.iter().enumerate().any(|(id, to)| id as u32 != *to) {
        grid.to_mut().remap_border_ids(remap);
    }
    grid
}

/// The images of a render.
#[derive(Default)]
struct Images<'a> {
    /// Placed relative to the view.
    placed: &'a [TerminalGraphic],
    /// Drawn where placeholder cells name them.
    placeholders: &'a [VirtualImage],
}

/// Render `view` with `history` above it. The cursor and the placed images
/// are placed relative to the view.
fn render_view(
    view: &Grid,
    history: &History,
    cursor: Option<&Cursor>,
    images: Images,
    borders: Option<Borders>,
    defaults: Option<DefaultColors>,
    config: ScreenshotConfig,
) -> ScreenshotResult<Vec<u8>> {
    config.validate()?;

    let above = history.rows.len();
    let (rows, cols) = (above + view.rows(), view.cols());
    let remap = borders.as_ref().map_or(&[][..], |b| b.remap);
    // Called once the image's size has passed its limit.
    let lay_out = || {
        let grid = if above == 0 {
            Cow::Borrowed(view)
        } else {
            Cow::Owned(stack(&history.rows, view))
        };
        with_border_ids(grid, remap)
    };

    // SVG doesn't support cursor, borders or sixel rendering yet
    if config.format == ImageFormat::Svg {
        if above > 0 {
            let (width, height) =
                formats::svg::canvas_size(rows, cols, config.font_size, config.padding_px);
            renderer::check_canvas_size(width as u64, height as u64)?;
        }
        return formats::svg::encode(&lay_out(), &config, defaults);
    }

    // Raster formats (PNG, JPEG, BMP)
    let mut renderer = Renderer::new(rows, cols, config.clone())?;
    renderer.set_default_colors(defaults);
    let grid = lay_out();
    if config.sixel_render_mode != SixelRenderMode::Disabled {
        renderer.set_placeholders(placeholders::tiles(&grid, images.placeholders));
    }

    // A graphic's scrolled-off rows are not drawn: they left the screen, or
    // a scroll region at its top margin. With history, one partly scrolled
    // off the screen starts in the history rows instead. One cut at a margin
    // does not: those rows never reached the history.
    let mut placed: Vec<PlacedGraphic> = Vec::new();
    placed.extend(images.placed.iter().map(|graphic| {
        let row = (above as i64).saturating_add(graphic.position.1 as i64);
        let hidden = graphic.scroll_offset_rows;
        let skip = match (above, graphic.position.1) {
            (1.., 0) => 0,
            _ => hidden,
        };
        (row.saturating_sub(hidden as i64), graphic, skip)
    }));
    if above > 0 {
        let mut old: Vec<PlacedGraphic> = history
            .graphics
            .iter()
            .filter_map(|graphic| {
                let row = graphic.scrollback_row? as i64 - history.first_line as i64;
                Some((row, graphic, 0))
            })
            .collect();
        old.sort_by_key(|(_, graphic, _)| graphic.id);
        for entry in old {
            let at = placed.iter().position(|p| p.1.id > entry.1.id);
            placed.insert(at.unwrap_or(placed.len()), entry);
        }
    }
    let cursor = cursor.map(|c| Cursor {
        row: c.row.saturating_add(above),
        ..*c
    });

    let no_borders = BorderStore::new();
    let (store, default_fg) = borders
        .as_ref()
        .map_or((&no_borders, (0, 0, 0)), |b| (b.store, b.default_fg));
    let image = renderer.render_placed(&grid, cursor.as_ref(), &placed, store, default_fg)?;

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
/// image bytes. With `config.include_scrollback` the history above that view
/// is laid out over it, oldest line first, and the image grows with it; the
/// alternate screen has none. Free-function screenshot entry point over `&Terminal` so the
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
    let snap = term.render_snapshot_for(&config, scrollback_offset);
    render_terminal_from_snapshot(&snap, config)
}

/// Render a terminal's visible buffer and save it to a file (free-function
/// counterpart of `render_terminal`; ARC-021).
pub fn save_terminal(
    term: &Terminal,
    path: &Path,
    config: ScreenshotConfig,
    scrollback_offset: usize,
) -> ScreenshotResult<()> {
    let snap = term.render_snapshot_for(&config, scrollback_offset);
    save_terminal_from_snapshot(&snap, path, config)
}

#[cfg(test)]
mod tests {
    use super::*;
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

#[cfg(test)]
mod bounds_tests {
    use super::*;

    /// Only runs of emoji are shaped on a row with a flag, so a visible cell
    /// never depends on its concealed neighbour.
    #[test]
    fn a_shaped_row_draws_nothing_of_a_concealed_cell() {
        let render = |input: &str| {
            let mut term = Terminal::new(20, 2);
            term.process(input.as_bytes());
            render_terminal(&term, ScreenshotConfig::default(), 0).unwrap()
        };
        let flag = "\u{1F1FA}\u{1F1F8}";
        for (concealed, visible) in [("-", ">"), ("=", "="), ("!", "="), ("e\u{301}", "x")] {
            let hidden = render(&format!("{flag} \x1b[8m{concealed}\x1b[0m{visible}"));
            assert!(
                hidden == render(&format!("{flag}  {visible}")),
                "{concealed:?} shows beside {visible:?}"
            );
        }
    }

    #[test]
    fn a_graphic_spanning_billions_of_rows_renders() {
        let (done, rendered) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut term = Terminal::new(80, 24);
            term.process(b"\x1b_Ga=T,C=1,f=24,s=1,v=1,r=4294967295;/wAA\x1b\\");
            assert_eq!(term.all_graphics().len(), 1);
            let ok = render_terminal(&term, ScreenshotConfig::default(), 0).is_ok();
            let _ = done.send(ok);
        });
        assert!(rendered
            .recv_timeout(crate::test_time::TEST_DEADLINE)
            .expect("the renderer must visit only on-canvas cells"));
    }

    #[test]
    fn out_of_range_settings_are_rejected() {
        let grid = Grid::new(80, 24, 0);
        // Ordered so that an unvalidated renderer fails the assert on a
        // harmless value before reaching one that allocates without bound.
        let font_sizes = [0.0, f32::NAN, 0.5, 513.0, -1.0, f32::INFINITY, 1e6];
        let mut bad: Vec<ScreenshotConfig> = font_sizes
            .iter()
            .map(|&font_size| ScreenshotConfig {
                font_size,
                ..Default::default()
            })
            .collect();
        for multiplier in [0.0, f32::NAN, 100.0] {
            bad.push(ScreenshotConfig {
                line_height_multiplier: multiplier,
                ..Default::default()
            });
            bad.push(ScreenshotConfig {
                char_width_multiplier: multiplier,
                ..Default::default()
            });
        }
        for padding_px in [100_000, 1_000_000_000, u32::MAX] {
            bad.push(ScreenshotConfig {
                padding_px,
                ..Default::default()
            });
        }
        for config in bad {
            for format in [ImageFormat::Png, ImageFormat::Svg] {
                let config = ScreenshotConfig {
                    format,
                    ..config.clone()
                };
                let what = format!(
                    "{format:?} font {} padding {} multipliers {} {}",
                    config.font_size,
                    config.padding_px,
                    config.line_height_multiplier,
                    config.char_width_multiplier
                );
                // SVG has no multipliers or canvas, so only Png must reject all.
                let result = render_grid(&grid, None, &[], config);
                if format == ImageFormat::Png {
                    assert!(
                        matches!(result, Err(ScreenshotError::InvalidConfig(_))),
                        "{what}: {:?}",
                        result.map(|b| b.len())
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod scrollback_tests;

#[cfg(test)]
mod picture_tests;
