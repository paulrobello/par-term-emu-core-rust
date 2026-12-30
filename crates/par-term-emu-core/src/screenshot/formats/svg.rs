use crate::cell::Cell;
use crate::color::{Color, NamedColor};
use crate::grid::Grid;
use crate::screenshot::{
    cell_colors, themed_fg, DefaultColors, ScreenshotConfig, ScreenshotResult,
};

/// Encode grid as SVG
///
/// SVG encoder for terminal screenshots that generates clean, scalable vector graphics
/// that preserve text as actual SVG text elements (not rasterized).
///
/// The config's background fills the canvas; each run of cells with another
/// background gets its own rectangle. Text takes the theme colours a raster
/// render gives it, reverse video swaps a cell's colours, and the text of a
/// concealed cell is not written to the file.
pub fn encode(
    grid: &Grid,
    config: &ScreenshotConfig,
    defaults: Option<DefaultColors>,
) -> ScreenshotResult<Vec<u8>> {
    let (font_size, padding) = (config.font_size, config.padding_px);
    let background = config.background_color.unwrap_or((0, 0, 0));
    let rows = grid.rows();
    let cols = grid.cols();

    // Calculate dimensions
    let (char_width, line_height) = cell_size(font_size);
    let (canvas_width, canvas_height) = canvas_size(rows, cols, font_size, padding);

    let mut svg = String::new();

    // SVG header
    svg.push_str(&format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {} {}">
"#,
        canvas_width as u32, canvas_height as u32, canvas_width as u32, canvas_height as u32
    ));

    // Add CSS styles for text
    svg.push_str(
        r#"<style>
    text {
        font-family: 'Courier New', 'Monaco', 'Menlo', 'Consolas', monospace;
        white-space: pre;
    }
    .bold { font-weight: bold; }
    .italic { font-style: italic; }
    .underline { text-decoration: underline; }
    .strikethrough { text-decoration: line-through; }
    .overline { text-decoration: overline; }
    .underline.strikethrough { text-decoration: underline line-through; }
    .underline.overline { text-decoration: underline overline; }
    .strikethrough.overline { text-decoration: line-through overline; }
    .underline.strikethrough.overline { text-decoration: underline line-through overline; }
    .dim { opacity: "#,
    );
    svg.push_str(&format!("{}; }}\n</style>\n", config.faint_alpha()));

    svg.push_str(&format!(
        r#"<rect width="100%" height="100%" fill="rgb({},{},{})" />
"#,
        background.0, background.1, background.2
    ));

    // Group for content with padding offset
    svg.push_str(&format!(
        r#"<g transform="translate({}, {})">
"#,
        padding, padding
    ));

    // All backgrounds come before any text, so that no row's rectangles
    // cover the descenders of the row above.
    for row in 0..rows {
        // The background a cell paints over the canvas; a wide character's
        // spacer carries the colours of its base.
        let painted = |col: usize| {
            let cell = grid.get(col, row)?;
            Some(colors(cell, defaults, config).1).filter(|&rgb| rgb != background)
        };
        let mut col = 0;
        while col < cols {
            let start_col = col;
            let fill = painted(col);
            col += 1;
            let Some((r, g, b)) = fill else {
                continue;
            };
            while col < cols && painted(col) == fill {
                col += 1;
            }
            svg.push_str(&format!(
                r#"<rect x="{}" y="{}" width="{}" height="{}" fill="rgb({},{},{})" />
"#,
                start_col as f32 * char_width,
                row as f32 * line_height,
                (col - start_col) as f32 * char_width,
                line_height,
                r,
                g,
                b
            ));
        }
    }

    // Render each row
    for row in 0..rows {
        let y = row as f32 * line_height + font_size; // Baseline position

        // Process cells in runs of same attributes
        let mut col = 0;
        while col < cols {
            let cell = match grid.get(col, row) {
                Some(c) => c,
                None => {
                    col += 1;
                    continue;
                }
            };

            // A blank shows its underline, strikethrough and overline.
            let decorated =
                cell.flags.underline() || cell.flags.strikethrough() || cell.flags.overline();

            // Skip empty cells (spaces with default colors) and the second
            // cell of a wide character, whose text the first one carries. A
            // blank right after a wide character separates it from what
            // follows, so it starts the next run.
            let after_wide = col > 0
                && grid
                    .get(col - 1, row)
                    .is_some_and(|c| c.flags.wide_char_spacer());
            if cell.flags.wide_char_spacer()
                || (!after_wide
                    && !decorated
                    && cell.c == ' '
                    && is_default_color(&untouched_fg(cell, background)))
            {
                col += 1;
                continue;
            }

            // Collect run of cells with same attributes
            let mut run_text = String::new();
            let fg = colors(cell, defaults, config).0;
            let start_col = col;
            let bold = cell.flags.bold();
            let italic = cell.flags.italic();
            let underline = cell.flags.underline();
            let strikethrough = cell.flags.strikethrough();
            let overline = cell.flags.overline();
            let dim = cell.flags.dim();

            while col < cols {
                let current = match grid.get(col, row) {
                    Some(c) => c,
                    None => break,
                };

                // Check if attributes match
                let current_fg = colors(current, defaults, config).0;
                if current_fg != fg
                    || current.flags.bold() != bold
                    || current.flags.italic() != italic
                    || current.flags.underline() != underline
                    || current.flags.strikethrough() != strikethrough
                    || current.flags.overline() != overline
                    || current.flags.dim() != dim
                {
                    break;
                }

                // Output full grapheme cluster (base char + combining chars)
                if current.flags.hidden() {
                    run_text.push(' ');
                } else {
                    run_text.push(current.c);
                    for &combining in current.combining() {
                        run_text.push(combining);
                    }
                }
                col += 1;

                // A viewer's glyph is not exactly two cells wide, so what
                // follows a wide character gets an element at its own column.
                // Concealed text is spaces, one per cell, and runs on.
                if current.flags.wide_char() {
                    if !current.flags.hidden() {
                        break;
                    }
                    if grid
                        .get(col, row)
                        .is_some_and(|c| c.flags.wide_char_spacer())
                    {
                        run_text.push(' ');
                        col += 1;
                    }
                }
            }

            // Skip spaces that show nothing
            if !decorated && run_text.trim().is_empty() {
                continue;
            }

            // Build SVG text element
            let x = start_col as f32 * char_width;

            let mut classes = Vec::new();
            if bold {
                classes.push("bold");
            }
            if italic {
                classes.push("italic");
            }
            if underline {
                classes.push("underline");
            }
            if strikethrough {
                classes.push("strikethrough");
            }
            if overline {
                classes.push("overline");
            }
            if dim {
                classes.push("dim");
            }

            let class_attr = if !classes.is_empty() {
                format!(r#" class="{}""#, classes.join(" "))
            } else {
                String::new()
            };

            // Escape XML special characters
            let escaped_text = escape_xml(&run_text);

            svg.push_str(&format!(
                r#"<text x="{}" y="{}" font-size="{}" fill="rgb({},{},{})"{}>{}</text>
"#,
                x, y, font_size, fg.0, fg.1, fg.2, class_attr, escaped_text
            ));
        }
    }

    svg.push_str("</g>\n");
    svg.push_str("</svg>\n");

    Ok(svg.into_bytes())
}

/// The size of one cell. SVG uses the font size directly for spacing, with a
/// monospace approximation of the width.
fn cell_size(font_size: f32) -> (f32, f32) {
    (font_size * 0.6, font_size * 1.2)
}

/// The width and height of the image of a `cols` by `rows` grid.
pub(crate) fn canvas_size(rows: usize, cols: usize, font_size: f32, padding: u32) -> (f32, f32) {
    let (char_width, line_height) = cell_size(font_size);
    (
        cols as f32 * char_width + (padding as f32 * 2.0),
        rows as f32 * line_height + (padding as f32 * 2.0),
    )
}

/// A cell's text and background colours under `defaults`, swapped for
/// reverse video.
fn colors(
    cell: &Cell,
    defaults: Option<DefaultColors>,
    config: &ScreenshotConfig,
) -> ((u8, u8, u8), (u8, u8, u8)) {
    let background = config.background_color.unwrap_or((0, 0, 0));
    let (fg, bg) = cell_colors(cell, defaults, background);
    let (fg, bg) = (themed_fg(cell, fg, config), bg.to_rgb());
    if cell.flags.reverse() {
        (bg, fg)
    } else {
        (fg, bg)
    }
}

/// The colour a blank's foreground names before any default or theme colour
/// replaces it.
fn untouched_fg(cell: &Cell, background: (u8, u8, u8)) -> Color {
    let (fg, bg) = cell_colors(cell, None, background);
    if cell.flags.reverse() {
        bg
    } else {
        fg
    }
}

/// Check if color is default foreground (white)
fn is_default_color(color: &Color) -> bool {
    matches!(color, Color::Named(NamedColor::White))
}

/// Escape XML special characters and replace those XML 1.0 cannot hold.
fn escape_xml(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&apos;"),
            '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' => result.push(c),
            '\u{10000}'.. => result.push(c),
            _ => result.push('\u{FFFD}'),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::Grid;

    fn encode_sized(grid: &Grid, font_size: f32, padding: u32) -> ScreenshotResult<Vec<u8>> {
        let config = ScreenshotConfig {
            font_size,
            padding_px: padding,
            ..Default::default()
        };
        encode(grid, &config, None)
    }

    #[test]
    fn test_svg_encode_basic() {
        let mut grid = Grid::new(80, 24, 1000);

        // Add some test content
        for col in 0..5 {
            let cell = Cell::new('H');
            grid.set(col, 0, cell);
        }

        let result = encode_sized(&grid, 14.0, 10);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains("<?xml"));
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
        assert!(svg.contains("HHHHH"));
    }

    #[test]
    fn test_svg_xml_escaping() {
        assert_eq!(escape_xml("Hello"), "Hello");
        assert_eq!(escape_xml("A & B"), "A &amp; B");
        assert_eq!(escape_xml("<tag>"), "&lt;tag&gt;");
        assert_eq!(escape_xml("\"quoted\""), "&quot;quoted&quot;");
    }

    #[test]
    fn test_escape_xml_all_special_chars() {
        let input = r#"<&"'>"#;
        let expected = "&lt;&amp;&quot;&apos;&gt;";
        assert_eq!(escape_xml(input), expected);
    }

    #[test]
    fn test_escape_xml_no_special_chars() {
        let input = "Hello World 123";
        assert_eq!(escape_xml(input), input);
    }

    #[test]
    fn test_escape_xml_mixed_content() {
        let input = "Hello <world> & \"friends\"!";
        let expected = "Hello &lt;world&gt; &amp; &quot;friends&quot;!";
        assert_eq!(escape_xml(input), expected);
    }

    #[test]
    fn escape_xml_replaces_what_xml_does_not_allow() {
        assert_eq!(
            escape_xml("a\u{FFFE}\u{FFFF}\u{1}b\t\u{1FFFE}"),
            "a\u{FFFD}\u{FFFD}\u{FFFD}b\t\u{1FFFE}"
        );
    }

    #[test]
    fn test_is_default_color_white() {
        let color = Color::Named(NamedColor::White);
        assert!(is_default_color(&color));
    }

    #[test]
    fn test_is_default_color_black() {
        let color = Color::Named(NamedColor::Black);
        assert!(!is_default_color(&color));
    }

    #[test]
    fn test_is_default_color_rgb() {
        let color = Color::Rgb(255, 255, 255);
        assert!(!is_default_color(&color));
    }

    #[test]
    fn test_is_default_color_indexed() {
        let color = Color::Indexed(7); // White index
        assert!(!is_default_color(&color));
    }

    #[test]
    fn test_dimension_calculations() {
        let font_size = 14.0;
        let char_width = font_size * 0.6;
        let line_height = font_size * 1.2;

        assert_eq!(char_width, 8.4);
        assert_eq!(line_height, 16.8);
    }

    #[test]
    fn test_canvas_size_with_padding() {
        let rows = 24;
        let cols = 80;
        let font_size = 14.0;
        let padding = 10u32;

        let char_width = font_size * 0.6;
        let line_height = font_size * 1.2;

        let content_width = cols as f32 * char_width;
        let content_height = rows as f32 * line_height;
        let canvas_width = content_width + (padding as f32 * 2.0);
        let canvas_height = content_height + (padding as f32 * 2.0);

        // Allow small floating point differences
        assert!((content_width - 672.0).abs() < 0.01); // 80 * 8.4
        assert!((content_height - 403.2).abs() < 0.01); // 24 * 16.8
        assert!((canvas_width - 692.0).abs() < 0.01); // 672 + 20
        assert!((canvas_height - 423.2).abs() < 0.01); // 403.2 + 20
    }

    #[test]
    fn test_baseline_position() {
        let row = 5;
        let font_size = 14.0;
        let line_height = font_size * 1.2;

        let y = row as f32 * line_height + font_size;

        // Allow small floating point differences
        assert!((y - 98.0).abs() < 0.01); // 5 * 16.8 + 14 = 84 + 14
    }

    #[test]
    fn test_svg_contains_xml_declaration() {
        let grid = Grid::new(10, 5, 100);
        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    }

    #[test]
    fn test_svg_contains_xmlns() {
        let grid = Grid::new(10, 5, 100);
        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"xmlns="http://www.w3.org/2000/svg""#));
    }

    #[test]
    fn test_svg_contains_css_styles() {
        let grid = Grid::new(10, 5, 100);
        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains("<style>"));
        assert!(svg.contains(".bold { font-weight: bold; }"));
        assert!(svg.contains(".italic { font-style: italic; }"));
        assert!(svg.contains(".underline { text-decoration: underline; }"));
        assert!(svg.contains(".strikethrough { text-decoration: line-through; }"));
        assert!(svg.contains(".dim { opacity: 0.5; }"));
    }

    #[test]
    fn test_svg_has_background_rect() {
        let grid = Grid::new(10, 5, 100);
        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"<rect width="100%" height="100%""#));
    }

    #[test]
    fn test_svg_with_bold_text() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('B');
        cell.flags.set_bold(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"class="bold""#));
    }

    #[test]
    fn test_svg_with_italic_text() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('I');
        cell.flags.set_italic(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"class="italic""#));
    }

    #[test]
    fn test_svg_with_underline_text() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('U');
        cell.flags.set_underline(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"class="underline""#));
    }

    #[test]
    fn test_svg_with_strikethrough_text() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('S');
        cell.flags.set_strikethrough(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"class="strikethrough""#));
    }

    #[test]
    fn test_svg_with_dim_text() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('D');
        cell.flags.set_dim(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"class="dim""#));
    }

    #[test]
    fn test_svg_with_multiple_classes() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('M');
        cell.flags.set_bold(true);
        cell.flags.set_italic(true);
        cell.flags.set_underline(true);
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains("bold"));
        assert!(svg.contains("italic"));
        assert!(svg.contains("underline"));
    }

    #[test]
    fn test_svg_with_custom_font_size() {
        let mut grid = Grid::new(10, 5, 100);
        // Add a character so there's actual text to render
        let cell = Cell::new('T');
        grid.set(0, 0, cell);

        let font_size = 20.0;
        let result = encode_sized(&grid, font_size, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // Font size should be in the SVG output (in CSS or on text elements)
        assert!(svg.contains("20"));
    }

    #[test]
    fn test_svg_with_custom_padding() {
        let grid = Grid::new(10, 5, 100);
        let padding = 25u32;
        let result = encode_sized(&grid, 14.0, padding);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // Transform should have padding offset
        assert!(svg.contains(r#"transform="translate(25, 25)""#));
    }

    #[test]
    fn test_svg_empty_grid() {
        let grid = Grid::new(10, 5, 100);
        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // Should still have valid SVG structure
        assert!(svg.contains("<?xml"));
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[test]
    fn test_svg_single_character() {
        let mut grid = Grid::new(80, 24, 1000);
        let cell = Cell::new('X');
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // SVG output may vary based on how text is grouped
        // Just verify the character is present in some form
        assert!(svg.contains('X'));
    }

    #[test]
    fn test_svg_with_rgb_color() {
        let mut grid = Grid::new(10, 5, 100);
        let mut cell = Cell::new('C');
        cell.set_fg(Color::Rgb(255, 128, 64));
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        assert!(svg.contains(r#"fill="rgb(255,128,64)""#));
    }

    #[test]
    fn test_svg_run_grouping() {
        let mut grid = Grid::new(10, 5, 100);

        // Add consecutive characters with same attributes
        for col in 0..5 {
            let cell = Cell::new('A');
            grid.set(col, 0, cell);
        }

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // Should contain the characters (may or may not be grouped)
        assert!(svg.contains('A'));
    }

    #[test]
    fn test_svg_special_chars_escaped() {
        let mut grid = Grid::new(10, 5, 100);
        let cell = Cell::new('<');
        grid.set(0, 0, cell);

        let result = encode_sized(&grid, 14.0, 0);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();
        // XML special characters should be escaped
        assert!(svg.contains("&lt;"));
    }

    #[test]
    fn test_class_attribute_building() {
        let classes = ["bold", "italic"];

        let class_attr = if !classes.is_empty() {
            format!(r#" class="{}""#, classes.join(" "))
        } else {
            String::new()
        };

        assert_eq!(class_attr, r#" class="bold italic""#);
    }

    #[test]
    fn test_empty_class_attribute() {
        let classes: Vec<&str> = Vec::new();

        let class_attr = if !classes.is_empty() {
            format!(r#" class="{}""#, classes.join(" "))
        } else {
            String::new()
        };

        assert_eq!(class_attr, "");
    }

    #[test]
    fn test_svg_viewbox_matches_dimensions() {
        let grid = Grid::new(80, 24, 1000);
        let result = encode_sized(&grid, 14.0, 10);
        assert!(result.is_ok());

        let svg = String::from_utf8(result.unwrap()).unwrap();

        // Extract width and height from svg tag
        // With 80 cols, 24 rows, font_size 14.0, padding 10:
        // char_width = 8.4, line_height = 16.8
        // canvas_width = 80 * 8.4 + 20 = 692
        // canvas_height = 24 * 16.8 + 20 = 423.2 -> 423
        assert!(svg.contains(r#"width="692""#));
        assert!(svg.contains(r#"height="423""#));
        assert!(svg.contains(r#"viewBox="0 0 692 423""#));
    }

    #[test]
    fn test_x_position_calculation() {
        let start_col = 10;
        let font_size = 14.0;
        let char_width = font_size * 0.6;

        let x = start_col as f32 * char_width;

        // Allow small floating point differences
        assert!((x - 84.0).abs() < 0.01); // 10 * 8.4
    }

    /// The SVG of a 30x2 terminal that was fed `input`, without its header
    /// and style block.
    fn terminal_svg(input: &[u8]) -> String {
        let mut term = crate::terminal::Terminal::new(30, 2);
        term.process(input);
        svg_of(&term)
    }

    fn svg_of(term: &crate::terminal::Terminal) -> String {
        let config = crate::screenshot::ScreenshotConfig {
            format: crate::screenshot::ImageFormat::Svg,
            ..Default::default()
        };
        let bytes = crate::screenshot::render_terminal(term, config, 0).unwrap();
        let svg = String::from_utf8(bytes).unwrap();
        svg.split("</style>").nth(1).unwrap().to_string()
    }

    /// The `<rect>` elements after the canvas one.
    fn cell_rects(svg: &str) -> Vec<&str> {
        svg.lines()
            .filter(|l| l.starts_with("<rect") && !l.contains(r#"width="100%""#))
            .collect()
    }

    fn rect(col: usize, row: usize, cells: usize, rgb: (u8, u8, u8)) -> String {
        let (cw, lh) = (14.0f32 * 0.6, 14.0f32 * 1.2);
        format!(
            r#"<rect x="{}" y="{}" width="{}" height="{}" fill="rgb({},{},{})" />"#,
            col as f32 * cw,
            row as f32 * lh,
            cells as f32 * cw,
            lh,
            rgb.0,
            rgb.1,
            rgb.2
        )
    }

    #[test]
    fn test_svg_draws_one_rect_per_background_run() {
        let svg = terminal_svg(b"\x1b[41mA\x1b[0m \x1b[44mBLUEBG\x1b[0m\r\n \x1b[41m   \x1b[0m");
        let red = Color::Named(NamedColor::Red).to_rgb();
        let blue = Color::Named(NamedColor::Blue).to_rgb();
        assert_eq!(
            cell_rects(&svg),
            [rect(0, 0, 1, red), rect(2, 0, 6, blue), rect(1, 1, 3, red)],
            "{svg}"
        );
        assert!(
            svg.find("<text").unwrap() > svg.rfind("<rect").unwrap(),
            "no background may paint over text"
        );
    }

    #[test]
    fn test_svg_canvas_is_the_default_background_not_the_first_cell() {
        let mut term = crate::terminal::Terminal::new(30, 2);
        term.set_default_bg(Color::Rgb(1, 2, 3));
        term.process(b"\x1b[41mA");
        let svg = svg_of(&term);
        assert!(
            svg.contains(r#"<rect width="100%" height="100%" fill="rgb(1,2,3)" />"#),
            "{svg}"
        );
    }

    #[test]
    fn test_svg_swaps_colours_for_reverse_video() {
        let svg = terminal_svg(b"\x1b[38;2;10;20;30;48;2;40;50;60;7mREV");
        assert_eq!(cell_rects(&svg), [rect(0, 0, 3, (10, 20, 30))], "{svg}");
        assert!(svg.contains(r#"fill="rgb(40,50,60)">REV<"#), "{svg}");
    }

    #[test]
    fn test_svg_leaves_concealed_text_out_of_the_file() {
        let svg = terminal_svg("ab\x1b[8mHIDDEN e\u{301}\x1b[0mcd".as_bytes());
        for concealed in ["H", "I", "DDEN", "e", "\u{301}"] {
            let texts: String = svg
                .lines()
                .filter_map(|l| l.strip_prefix("<text")?.split_once('>'))
                .map(|(_, t)| t.trim_end_matches("</text>"))
                .collect();
            assert!(!texts.contains(concealed), "{concealed:?} in {svg}");
        }
        // The visible text keeps its columns.
        assert!(svg.contains(">ab        cd"), "{svg}");
    }
}
