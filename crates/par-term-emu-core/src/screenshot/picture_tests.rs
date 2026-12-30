//! What a screenshot shows, read back from the encoded image.

use super::*;
use crate::color::Color;
use crate::graphics::{next_graphic_id, GraphicProtocol};
use crate::test_time::{assert_within, TEST_DEADLINE};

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

/// Screens that give the default background the colour [`THEME_BG`] in each
/// of the three ways there are, fed with `input`.
fn themed(input: &str) -> Vec<(&'static str, Terminal, ScreenshotConfig)> {
    let [r, g, b] = THEME_BG;
    let mut set = Terminal::new(COLS, ROWS);
    set.set_default_bg(Color::Rgb(r, g, b));
    set.process(input.as_bytes());
    let config = ScreenshotConfig {
        background_color: Some((r, g, b)),
        ..ScreenshotConfig::default()
    };
    vec![
        (
            "OSC 11",
            term_with(&format!("\x1b]11;#c8d2dc\x07{input}")),
            ScreenshotConfig::default(),
        ),
        ("set_default_bg", set, ScreenshotConfig::default()),
        ("background_color", term_with(input), config),
    ]
}

fn svg_of(term: &Terminal, config: ScreenshotConfig) -> String {
    let config = ScreenshotConfig {
        format: ImageFormat::Svg,
        ..config
    };
    String::from_utf8(render_terminal(term, config, 0).unwrap()).unwrap()
}

#[test]
fn default_background_cells_take_the_colour_of_the_padding() {
    let input = "a\r\n\x1b[41m \x1b[0m\x1b[48;2;0;0;0m \x1b[0m\x1b[40m \x1b[0m";
    for (what, term, config) in themed(input) {
        let shot = Shot::take(&term, config.clone());
        assert_eq!(shot.padding(), THEME_BG, "{what}");
        assert_eq!(shot.top(3, 3), THEME_BG, "{what}: empty cell");
        assert_eq!(shot.top(2, 1), THEME_BG, "{what}: SGR 40 follows");
        assert_ne!(shot.top(0, 1), THEME_BG, "{what}: SGR 41");
        assert!(shot.top(0, 1)[0] > shot.top(0, 1)[1], "{what}: SGR 41 red");
        assert_eq!(shot.top(1, 1), BLACK, "{what}: explicit black");

        let svg = svg_of(&term, config);
        assert!(svg.contains(r#"fill="rgb(200,210,220)""#), "{what}: {svg}");
        let rects: Vec<&str> = svg.lines().filter(|l| l.starts_with("<rect x=")).collect();
        assert_eq!(rects.len(), 2, "{what}: red and black only: {rects:?}");
        assert!(rects[0].contains("rgb(128,0,0)"), "{what}: {rects:?}");
        assert!(rects[1].contains("rgb(0,0,0)"), "{what}: {rects:?}");
    }
}

#[test]
fn history_rows_take_the_default_background() {
    let input = "old\r\n".repeat(ROWS + 1);
    for (what, term, config) in themed(&input) {
        let config = ScreenshotConfig {
            include_scrollback: true,
            ..config
        };
        let shot = Shot::take(&term, config);
        assert!(shot.rows_above > 0);
        assert_eq!(shot.top(5, 0), THEME_BG, "{what}");
    }
}

#[test]
fn default_text_uses_the_default_foreground_and_reverse_swaps() {
    let mut term = Terminal::new(COLS, ROWS);
    term.set_default_fg(Color::Rgb(0, 0, 0));
    term.set_default_bg(Color::Rgb(255, 255, 255));
    term.process("\u{2588}\x1b[1m\u{2588}\x1b[0;7m \u{2588}".as_bytes());
    let shot = Shot::take(&term, ScreenshotConfig::default());
    assert_eq!(shot.top(0, 0), BLACK, "default text");
    assert_eq!(shot.top(1, 0), BLACK, "bold default text");
    assert_eq!(shot.top(2, 0), BLACK, "reversed blank");
    assert_eq!(shot.top(3, 0), WHITE, "reversed block");
    let svg = svg_of(&term, ScreenshotConfig::default());
    let text: Vec<&str> = svg.lines().filter(|l| l.starts_with("<text")).collect();
    assert!(!text.is_empty());
    assert!(
        text[..2].iter().all(|l| l.contains(r#"fill="rgb(0,0,0)""#)),
        "{svg}"
    );
}

/// The `x` and the content of every text element.
fn svg_texts(svg: &str) -> Vec<(f32, String)> {
    svg.lines()
        .filter_map(|line| line.strip_prefix(r#"<text x=""#))
        .map(|line| {
            let x = line.split('"').next().unwrap().parse().unwrap();
            let text = &line[line.find('>').unwrap() + 1..line.rfind("</text>").unwrap()];
            (x, text.to_string())
        })
        .collect()
}

#[test]
fn svg_text_of_wide_characters_reads_like_the_screen() {
    for line in [
        "\u{4F60}\u{597D}",
        "a\u{4F60}b",
        "\u{1F600}x",
        "a\u{4F60} b",
        "e\u{301}\u{4F60}e\u{301}",
    ] {
        let term = term_with(line);
        let texts = svg_texts(&svg_of(&term, ScreenshotConfig::default()));
        let joined: String = texts.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(joined.trim_end(), line, "{texts:?}");
    }
}

#[test]
fn svg_text_after_a_wide_character_starts_at_its_own_column() {
    let term = term_with("a\x1b[4m\u{4F60}\x1b[24mb");
    let svg = svg_of(&term, ScreenshotConfig::default());
    let char_width = 14.0f32 * 0.6;
    let b = svg_texts(&svg)
        .into_iter()
        .find(|(_, t)| t.trim_end() == "b");
    assert_eq!(b.map(|(x, _)| x), Some(3.0 * char_width), "{svg}");
    assert!(svg.contains("class=\"underline\">\u{4F60}</text>"), "{svg}");
    let hidden = term_with("\x1b[8m\u{4F60}\x1b[28mb");
    let texts = svg_texts(&svg_of(&hidden, ScreenshotConfig::default()));
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert_eq!((texts[0].0, texts[0].1.trim_end()), (0.0, "  b"));
}

#[test]
fn images_stack_by_z_index() {
    for mode in MODES {
        for red_first in [true, false] {
            let mut term = Terminal::new(COLS, ROWS);
            let mut images = [(RED, 5), (GREEN, 1)];
            if !red_first {
                images.reverse();
            }
            for (colour, z) in images {
                add_image(&mut term, (0, 0), (2, 2), z, solid(colour));
            }
            let shot = Shot::take(&term, mode_config(mode));
            assert_eq!(shot.top(0, 0), RED, "{mode:?} red first {red_first}");
        }
    }
}

#[test]
fn an_image_with_a_negative_z_index_is_under_the_text() {
    for mode in MODES {
        // A full block, an upper half block, a blank with a blue background.
        let mut term = term_with("\x1b[38;2;0;0;255m\u{2588}\u{2580}\x1b[0;48;2;0;0;255m ");
        add_image(&mut term, (0, 0), (3, 1), -1, solid(RED));
        let config = ScreenshotConfig {
            minimum_contrast: 0.0,
            iterm2_color_boost: false,
            ..mode_config(mode)
        };
        let shot = Shot::take(&term, config);
        assert_eq!(shot.top(0, 0), BLUE, "{mode:?} full block");
        assert_eq!(shot.top(1, 0), BLUE, "{mode:?} upper half");
        assert_eq!(shot.bottom(1, 0), RED, "{mode:?} below the upper half");
        assert_eq!(shot.top(2, 0), RED, "{mode:?} cell background");
    }
}

#[test]
fn an_image_under_a_flag_row_stays_visible() {
    for mode in MODES {
        let mut term = term_with("\u{1F1FA}\u{1F1F8}");
        add_image(&mut term, (4, 0), (2, 1), -1, solid(RED));
        let shot = Shot::take(&term, mode_config(mode));
        assert_eq!(shot.top(4, 0), RED, "{mode:?}");
        assert_eq!(shot.bottom(5, 0), RED, "{mode:?}");
    }
}

/// The x offsets within the cell at `(col, row)` lit on its pixel row `dy`.
fn lit(shot: &Shot, col: u32, row: u32, dy: u32) -> Vec<u32> {
    (0..shot.cw)
        .filter(|&dx| shot.at(col, row, dx, dy).iter().any(|&c| c > 100))
        .collect()
}

#[test]
fn box_corners_and_junctions_meet_the_lines_beside_them() {
    let term = term_with(
        "\u{250C}\u{2500}\u{252C}\u{2500}\u{2510}\r\n\
         \u{2502} \u{2502} \u{2502}\r\n\
         \u{251C}\u{2500}\u{253C}\u{2500}\u{2524}\r\n\
         \u{2514}\u{2500}\u{2534}\u{2500}\u{2518}",
    );
    for font_size in [8.0, 10.0, 14.0, 16.0, 20.0, 28.0] {
        let config = ScreenshotConfig {
            font_size,
            minimum_contrast: 0.0,
            ..ScreenshotConfig::default()
        };
        let shot = Shot::take(&term, config);
        for col in [0, 2, 4] {
            let line = lit(&shot, col, 1, shot.ch / 2);
            assert!(!line.is_empty(), "size {font_size} column {col}");
            // Near the edge of each neighbour that its vertical stroke reaches.
            for (row, dy) in [(0, shot.ch - 2), (2, 1), (2, shot.ch - 2), (3, 1)] {
                let junction = lit(&shot, col, row, dy);
                assert!(
                    junction.iter().any(|x| line.contains(x)),
                    "size {font_size} column {col} row {row} dy {dy}: \
                     line {line:?}, junction {junction:?}"
                );
            }
        }
        for row in [0, 2, 3] {
            let ink = |x: u32| {
                (0..shot.ch).any(|dy| {
                    let p = shot.at(x / shot.cw, row, x % shot.cw, dy);
                    p.iter().any(|&c| c > 100)
                })
            };
            let line = lit(&shot, 0, 1, shot.ch / 2)[0];
            let gaps: Vec<u32> = (line..4 * shot.cw + line).filter(|&x| !ink(x)).collect();
            assert!(gaps.is_empty(), "size {font_size} row {row}: gaps {gaps:?}");
        }
    }
}

/// Which of the first `cols` cells of the first row hold ink.
fn inked_cells(input: &str, cols: u32) -> Vec<bool> {
    let mut term = Terminal::new(20, 1);
    term.process(input.as_bytes());
    let shot = Shot::take(&term, ScreenshotConfig::default());
    (0..cols)
        .map(|col| (0..shot.ch).any(|dy| !lit(&shot, col, 0, dy).is_empty()))
        .collect()
}

#[test]
fn a_flag_leaves_the_rest_of_its_row_at_its_columns() {
    for before in [
        "xy",
        "\u{D55C}",
        "\u{1F44D}\u{1F3FD}",
        "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        "\u{2764}\u{FE0F}",
        "\x1b[8m\u{D55C}\x1b[28m",
    ] {
        let line = format!("{before}abc");
        let flagged = format!("{line}\x1b[1;17H\u{1F1E9}\u{1F1EA}");
        // The emoji's own cells are drawn by another font when shaped.
        let after = |input: &str| {
            let cells = inked_cells(input, 14);
            let mut term = Terminal::new(20, 1);
            term.process(line.as_bytes());
            let abc = term.cursor().col - 3;
            (abc, cells[abc..].to_vec())
        };
        assert_eq!(after(&flagged), after(&line), "{before:?}");
    }
}

#[test]
fn overlapping_half_block_images_blend_in_z_order() {
    // (colour, alpha, z), added in this order; the last two tie on z.
    let layers: [([u8; 3], u8, i32); 5] = [
        (GREEN, 128, 2),
        (RED, 255, 0),
        (BLUE, 128, 1),
        (GREEN, 0, 3),
        (RED, 64, 2),
    ];
    for under_text in [false, true] {
        let shift = if under_text { -10 } else { 0 };
        let mut term = white_screen();
        for ([r, g, b], a, z) in layers {
            add_image(&mut term, (0, 0), (2, 2), z + shift, move |_, _| {
                [r, g, b, a]
            });
        }
        let shot = Shot::take(&term, mode_config(SixelRenderMode::HalfBlocks));
        let mut stacked = layers;
        stacked.sort_by_key(|&(_, _, z)| z);
        let mut want = WHITE;
        for (colour, a, _) in stacked {
            let a = f32::from(a) / 255.0;
            want = std::array::from_fn(|i| {
                (f32::from(colour[i]) * a + f32::from(want[i]) * (1.0 - a)) as u8
            });
        }
        for got in [shot.top(0, 0), shot.bottom(1, 1)] {
            assert!(
                (0..3).all(|i| got[i].abs_diff(want[i]) <= 2),
                "under text {under_text}: {got:?}, one blend per image gives {want:?}"
            );
        }
    }
}

#[test]
#[ignore = "load-sensitive: compares two render timings"]
fn a_thousand_placements_in_half_blocks_render_quickly() {
    // One 2x2 half-transparent red image, placed over the whole screen.
    let placed = |count: usize| {
        let mut term = Terminal::new(200, 60);
        term.process(b"\x1b_Ga=t,i=1,s=2,v=2,q=2;/wAAgP8AAID/AACA/wAAgA==\x1b\\\x1b[H");
        for p in 1..=count {
            let place = format!("\x1b_Ga=p,i=1,p={p},C=1,q=2,c=200,r=60\x1b\\");
            term.process(place.as_bytes());
        }
        assert_eq!(term.graphics_store().graphics_count(), count);
        term
    };
    let (one, thousand) = (placed(1), placed(1000));
    let time = |term: &Terminal| {
        let start = std::time::Instant::now();
        Shot::take(term, mode_config(SixelRenderMode::HalfBlocks));
        start.elapsed()
    };
    // A blend per pixel per placement would cost hundreds of times one.
    assert_within(20, || time(&one), || time(&thousand));
}

/// A config that draws the colours given by SGR unchanged.
fn exact_colours() -> ScreenshotConfig {
    ScreenshotConfig {
        minimum_contrast: 0.0,
        iterm2_color_boost: false,
        ..ScreenshotConfig::default()
    }
}

/// The pixels of the cell at `(col, 0)`, row by row.
fn pixels_of(shot: &Shot, col: u32) -> Vec<[u8; 3]> {
    (0..shot.ch)
        .flat_map(|dy| (0..shot.cw).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| shot.at(col, 0, dx, dy))
        .collect()
}

#[test]
fn every_block_element_fills_its_part_of_the_cell() {
    let block = |c: char, sgr: &str| {
        let term = term_with(&format!("\x1b[{sgr}38;2;0;255;0m{c}"));
        Shot::take(&term, exact_colours())
    };
    let ink = |c: char| {
        pixels_of(&block(c, ""), 0)
            .iter()
            .filter(|&&p| p != BLACK)
            .count()
    };
    let blank: Vec<char> = ('\u{2580}'..='\u{259F}').filter(|&c| ink(c) == 0).collect();
    assert!(blank.is_empty(), "blank: {blank:?}");

    // Lower eighths grow upwards to the full block, left eighths shrink
    // from it.
    let lower: Vec<usize> = ('\u{2581}'..='\u{2588}').map(ink).collect();
    assert!(lower.windows(2).all(|w| w[0] < w[1]), "lower: {lower:?}");
    let left: Vec<usize> = ('\u{2588}'..='\u{258F}').map(ink).collect();
    assert!(left.windows(2).all(|w| w[0] > w[1]), "left: {left:?}");

    let (cw, ch) = (block(' ', "").cw, block(' ', "").ch);
    let check = |c: char, sgr: &str, want: &dyn Fn(u32, u32) -> bool| {
        let shot = block(c, sgr);
        for dy in 0..ch {
            for dx in 0..cw {
                let got = shot.at(0, 0, dx, dy) == GREEN;
                assert_eq!(got, want(dx, dy), "{c:?} {sgr:?} at ({dx}, {dy})");
            }
        }
    };
    check('\u{2581}', "", &|_, y| y >= ch * 7 / 8);
    check('\u{258F}', "", &|x, _| x < (cw / 8).max(1));
    check('\u{2594}', "", &|_, y| y < (ch / 8).max(1));
    check('\u{2595}', "", &|x, _| x >= cw * 7 / 8);
    // Upper left, upper right, lower left, lower right.
    for (c, parts) in [
        ('\u{2596}', [false, false, true, false]),
        ('\u{2597}', [false, false, false, true]),
        ('\u{2598}', [true, false, false, false]),
        ('\u{2599}', [true, false, true, true]),
        ('\u{259A}', [true, false, false, true]),
        ('\u{259B}', [true, true, true, false]),
        ('\u{259C}', [true, true, false, true]),
        ('\u{259D}', [false, true, false, false]),
        ('\u{259E}', [false, true, true, false]),
        ('\u{259F}', [false, true, true, true]),
    ] {
        let quadrant =
            |x: u32, y: u32| parts[usize::from(x >= cw / 2) + 2 * usize::from(y >= ch / 2)];
        check(c, "", &quadrant);
        // Reverse video swaps which part takes the green.
        let term = term_with(&format!("\x1b[7;38;2;0;255;0m{c}"));
        let shot = Shot::take(&term, exact_colours());
        for (x, y) in [(0, 0), (cw - 1, 0), (0, ch - 1), (cw - 1, ch - 1)] {
            let want = if quadrant(x, y) { BLACK } else { GREEN };
            assert_eq!(shot.at(0, 0, x, y), want, "reversed {c:?} at ({x}, {y})");
        }
    }

    let shades: Vec<u8> = ['\u{2591}', '\u{2592}', '\u{2593}']
        .map(|c| block(c, "").at(0, 0, cw / 2, ch / 2)[1])
        .to_vec();
    for (got, want) in shades.iter().zip([64u8, 128, 191]) {
        assert!(got.abs_diff(want) <= 1, "shades: {shades:?}");
    }
}

#[test]
fn an_image_under_a_block_element_shows_where_the_block_does_not_cover() {
    let mut term = term_with("\x1b[38;2;0;0;255m\u{2582}\u{2592}");
    add_image(&mut term, (0, 0), (2, 1), -1, solid(RED));
    let shot = Shot::take(&term, exact_colours());
    assert_eq!(shot.top(0, 0), RED);
    assert_eq!(shot.bottom(0, 0), BLUE);
    let shade = shot.top(1, 0);
    assert!(
        shade[0].abs_diff(127) <= 1 && shade[2].abs_diff(128) <= 1,
        "{shade:?}"
    );
}

/// How many pixels of the image are not the colour of its corner.
fn drawn(shot: &Shot) -> usize {
    let corner = *shot.image.get_pixel(0, 0);
    shot.image.pixels().filter(|&&p| p != corner).count()
}

/// An image of `width` by `height` pixels of `rgba` at the top left, placed
/// with `c=` and `r=` when given.
fn add_pixels(
    term: &mut Terminal,
    (width, height): (usize, usize),
    rgba: [u8; 4],
    (columns, rows): (Option<u32>, Option<u32>),
) {
    let (cw, ch) = cell();
    let mut graphic = TerminalGraphic::new(
        next_graphic_id(),
        GraphicProtocol::Kitty,
        (0, 0),
        width,
        height,
        rgba.repeat(width * height),
    );
    graphic.set_cell_dimensions(cw as u32, ch as u32);
    graphic.placement.columns = columns;
    graphic.placement.rows = rows;
    term.graphics_store_mut().add_graphic(graphic);
}

#[test]
fn an_image_placed_beyond_the_right_edge_draws_nothing() {
    for column in [100, 477_218_589, (1usize << 31) - 1] {
        let mut term = Terminal::new(COLS, ROWS);
        add_image(&mut term, (0, 0), (1, 1), 0, solid(RED));
        let mut placed = term.graphics_store().all_graphics()[0].clone();
        placed.position.0 = column;
        term.graphics_store_mut().clear();
        term.graphics_store_mut().add_graphic(placed);
        let shot = Shot::take(&term, mode_config(SixelRenderMode::Pixels));
        assert_eq!(drawn(&shot), 0, "column {column}");
    }
}

#[test]
fn pixels_mode_scales_an_image_to_the_cells_it_asks_for() {
    let (cw, ch) = cell();
    let take = |size| {
        let mut term = Terminal::new(24, 30);
        add_pixels(&mut term, (8, 8), [255, 0, 0, 255], size);
        Shot::take(&term, mode_config(SixelRenderMode::Pixels))
    };
    assert_eq!(drawn(&take((None, None))), 64, "native size");
    assert_eq!(drawn(&take((Some(20), Some(10)))), 20 * cw * 10 * ch);
    // The square source stays square, rounded up to whole rows.
    let high = (20 * cw).div_ceil(ch);
    assert_eq!(drawn(&take((Some(20), None))), 20 * cw * high * ch);
}

#[test]
#[ignore = "load-sensitive: a wall-clock bound"]
fn covered_images_in_pixels_mode_cost_little() {
    // One image drawn over itself, as placements of one Kitty image are.
    let mut term = Terminal::new(80, 24);
    add_pixels(&mut term, (16384, 400), [255, 0, 0, 128], (None, None));
    let graphic = term.graphics_store().all_graphics()[0].clone();
    let took = |placements: usize| {
        let placed = vec![(0i64, &graphic, 0usize); placements];
        let mut renderer = Renderer::new(24, 80, mode_config(SixelRenderMode::Pixels)).unwrap();
        let start = std::time::Instant::now();
        renderer
            .render_placed(
                term.active_grid(),
                None,
                &placed,
                &Default::default(),
                (255, 255, 255),
            )
            .unwrap();
        start.elapsed()
    };
    assert_within(40, || took(1), || took(300));
}

#[test]
fn a_flag_on_the_row_changes_no_other_cell() {
    for line in [
        "\u{2588}\u{2580}\u{2584}\u{258C}\u{2590}\u{2582}\u{2592}",
        "=> != -> <=",
        "e\u{301}a\u{308}",
        "\x1b[1mbold MW\x1b[0m",
        "\u{250C}\u{2500}\u{252C}\u{2500}\u{2510}\u{2502}",
        "\u{D55C}\u{4F60}\u{3042}",
        "\u{2192}\u{1F468}\u{200D}\u{1F469}",
        "\x1b[4;9;53mxy\x1b[0m\x1b[7mz",
    ] {
        let take = |flag: &str| {
            let mut term = Terminal::new(20, 1);
            term.process(format!("{line}\x1b[0m\x1b[1;17H{flag}").as_bytes());
            let shot = Shot::take(&term, ScreenshotConfig::default());
            (0..16).map(|col| pixels_of(&shot, col)).collect::<Vec<_>>()
        };
        let (with, without) = (take("\u{1F1FA}\u{1F1F8}"), take(""));
        let changed: Vec<usize> = (0..16).filter(|&c| with[c] != without[c]).collect();
        assert!(changed.is_empty(), "{line:?}: cells {changed:?}");
    }
}

/// A font whose GSUB table points its feature list elsewhere in the table
/// makes a shaper run practically without end.
#[test]
fn a_damaged_main_font_is_not_shaped_on_a_flag_row() {
    let system = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf";
    let mut font = std::fs::read(system)
        .unwrap_or_else(|_| include_bytes!("JetBrainsMono-Regular.ttf").to_vec());
    let tables = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let entry = (0..tables)
        .map(|i| 12 + 16 * i)
        .find(|&at| &font[at..at + 4] == b"GSUB")
        .expect("a GSUB table");
    let gsub = u32::from_be_bytes(font[entry + 8..entry + 12].try_into().unwrap()) as usize;
    font[gsub + 6] = 172;
    let path = std::env::temp_dir().join(format!("par-gsub-{}.ttf", std::process::id()));
    std::fs::write(&path, font).unwrap();

    let (done, rendered) = std::sync::mpsc::channel();
    let config = ScreenshotConfig {
        font_path: Some(path.clone()),
        ..ScreenshotConfig::default()
    };
    std::thread::spawn(move || {
        let term = term_with("H \u{1F1FA}\u{1F1F8}");
        done.send(render_terminal(&term, config, 0).map(|_| ()))
    });
    let result = rendered.recv_timeout(TEST_DEADLINE);
    std::fs::remove_file(path).ok();
    result
        .expect("the render did not finish")
        .expect("the screenshot renders");
}

#[test]
fn overlapping_pixel_images_blend_in_z_order() {
    // (colour, alpha, z, column, columns wide), added out of z order. All
    // cover column 2; only the first covers column 0; the opaque one lies in
    // the middle of the stack over columns 3 and 4.
    type Layer = ([u8; 3], u8, i32, usize, usize);
    let layers: [Layer; 4] = [
        (BLUE, 128, 2, 1, 3),
        (RED, 64, 0, 0, 3),
        (GREEN, 255, 1, 2, 3),
        (BLUE, 192, -1, 2, 3),
    ];
    let mut term = white_screen();
    for ([r, g, b], a, z, col, wide) in layers {
        add_image(&mut term, (col, 0), (wide, 1), z, move |_, _| [r, g, b, a]);
    }
    let shot = Shot::take(&term, mode_config(SixelRenderMode::Pixels));
    let mut stacked = layers;
    stacked.sort_by_key(|&(_, _, z, _, _)| z);
    for column in 0..COLS {
        let mut want = WHITE;
        for (colour, a, _, col, wide) in stacked {
            if (col..col + wide).contains(&column) {
                let a = f32::from(a) / 255.0;
                want = std::array::from_fn(|i| {
                    (f32::from(colour[i]) * a + f32::from(want[i]) * (1.0 - a)) as u8
                });
            }
        }
        let got = shot.top(column as u32, 0);
        assert!(
            (0..3).all(|i| got[i].abs_diff(want[i]) <= 2),
            "column {column}: {got:?}, one blend per image gives {want:?}"
        );
    }
}

/// Whether the first CJK fallback font of this host has a glyph for `c`: a
/// font having loaded is not enough.
fn a_cjk_font_maps(c: char) -> bool {
    let mut fonts = super::font_cache::FontCache::new(None, 14.0).unwrap();
    fonts.cjk_font_data().is_some_and(|data| {
        swash::FontRef::from_index(&data, 0).is_some_and(|font| font.charmap().map(c) > 0)
    })
}

#[test]
fn a_wide_character_is_painted_on_both_its_cells() {
    // A plain row, a row with a flag, and the layered draw order.
    for (what, flag, image_under) in [
        ("plain", "", false),
        ("flag row", "\x1b[1;5H\u{1F1FA}\u{1F1F8}", false),
        ("layered", "", true),
    ] {
        for text in ["\u{4E2D}", "\u{1F600}"] {
            let take = |sgr: &str| {
                let mut term = term_with(&format!("\x1b[?25l\x1b[{sgr}m{text}\x1b[0m{flag}"));
                if image_under {
                    add_image(&mut term, (0, 2), (1, 1), -1, solid(GREEN));
                }
                Shot::take(&term, exact_colours())
            };
            let edge = |sgr: &str, dy: fn(u32) -> u32| {
                let shot = take(sgr);
                let dy = dy(shot.ch);
                [shot.at(0, 0, 0, dy), shot.at(1, 0, shot.cw - 1, dy)]
            };
            let what = format!("{what} {text:?}");
            assert_eq!(edge("48;2;255;0;0", |_| 0), [RED; 2], "{what} background");
            assert_eq!(
                edge("7;38;2;255;0;0", |_| 0),
                [RED; 2],
                "{what} reverse video"
            );
            let underline = "4;58;2;0;255;0";
            assert_eq!(edge(underline, |ch| ch - 2), [GREEN; 2], "{what} underline");
            let line = "38;2;0;0;255";
            assert_eq!(
                edge(&format!("9;{line}"), |ch| ch / 2)[1],
                BLUE,
                "{what} strikethrough"
            );
            assert_eq!(
                edge(&format!("53;{line}"), |_| 1),
                [BLUE; 2],
                "{what} overline"
            );
            // The background of the second cell does not erase the glyph.
            // Without a CJK font the ideograph is the main font's box, which
            // lies inside the first cell. The embedded font draws the emoji.
            if text != "\u{4E2D}" || a_cjk_font_maps('\u{4E2D}') {
                let shot = take("48;2;255;0;0");
                assert!(
                    pixels_of(&shot, 1).iter().any(|&p| p != RED),
                    "{what}: right half of the glyph"
                );
            }
        }
    }
}

#[test]
fn svg_background_of_a_wide_character_is_two_cells_wide() {
    let rects = |input: &str| {
        let svg = svg_of(&term_with(input), ScreenshotConfig::default());
        svg.lines()
            .filter(|l| l.starts_with("<rect x="))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(rects("\x1b[41m\u{4E2D}"), rects("\x1b[41mab"));
}

#[test]
fn combining_marks_are_drawn() {
    let take = |text: &str| {
        let term = term_with(&format!("\x1b[?25l{text}"));
        Shot::take(&term, exact_colours())
    };
    let cells = |text: &str| {
        let shot = take(text);
        (0..4).map(|col| pixels_of(&shot, col)).collect::<Vec<_>>()
    };
    for (marked, base) in [
        ("e\u{301}", "e"),
        ("n\u{303}", "n"),
        ("u\u{308}", "u"),
        ("a\u{338}", "a"),
        ("x\u{302}", "x"),
    ] {
        assert_ne!(cells(marked), cells(base), "{marked:?}");
    }
    assert_eq!(cells("e\u{301}"), cells("\u{e9}"));
    // A mark the font cannot compose inks its own cell, not the one before.
    let (marked, bare) = (cells("ax\u{302}"), cells("ax"));
    assert_eq!(marked[0], bare[0], "the cell before");
    assert_ne!(marked[1], bare[1], "its own cell");
    assert_eq!(marked[2..], bare[2..]);
    // Concealed text shows no mark.
    assert_eq!(cells("\x1b[8mx\u{302}"), cells(""));
    // The diacritics of a Kitty placeholder encode its row and column.
    assert_eq!(cells("\u{10EEEE}\u{305}\u{30D}"), cells("\u{10EEEE}"));
}

#[test]
fn italic_text_leans_to_the_right() {
    let take = |sgr: &str, text: &str| {
        let term = term_with(&format!("\x1b[?25l\x1b[{sgr}m{text}"));
        Shot::take(&term, exact_colours())
    };
    let cells = |sgr: &str, text: &str| {
        let shot = take(sgr, text);
        (0..3).map(|col| pixels_of(&shot, col)).collect::<Vec<_>>()
    };
    let [plain, bold, italic, both] = ["0", "1", "3", "1;3"].map(|sgr| cells(sgr, "l"));
    assert_ne!(italic, plain);
    assert_ne!(italic, bold);
    assert_ne!(both, bold);
    assert_ne!(both, italic);
    // The mean x of the ink on the highest and lowest inked rows.
    let ends = |shot: Shot| {
        let rows: Vec<f32> = (0..shot.ch)
            .filter_map(|dy| {
                let ink = lit(&shot, 0, 0, dy);
                (!ink.is_empty()).then(|| ink.iter().sum::<u32>() as f32 / ink.len() as f32)
            })
            .collect();
        (rows[0], rows[rows.len() - 1])
    };
    let (upright, slanted) = (ends(take("0", "l")), ends(take("3", "l")));
    assert!(slanted.0 > upright.0 + 0.5, "top: {upright:?} {slanted:?}");
    assert!(
        (slanted.1 - upright.1).abs() <= 1.0,
        "foot: {upright:?} {slanted:?}"
    );
    for line in ["\u{2500}\u{253C}\u{2502}", "\u{2588}\u{258C}\u{2592}"] {
        assert_eq!(cells("3", line), cells("0", line), "{line:?}");
    }
}

#[test]
fn a_shaped_glyph_is_rasterized_once() {
    use super::font_cache::FontCache;
    use super::shaper::FontType;
    let mut fonts = FontCache::new(None, 14.0).unwrap();
    let mut get = |id, bold| {
        fonts
            .get_glyph_by_id(id, FontType::Regular, bold)
            .unwrap()
            .bitmap
    };
    let (first, again, bold) = (get(40, false), get(40, false), get(40, true));
    assert!(std::sync::Arc::ptr_eq(&first, &again), "cached");
    assert!(!std::sync::Arc::ptr_eq(&first, &bold), "bold is its own");
    assert_ne!(first, bold);
}

#[test]
fn a_glyph_the_emoji_font_lacks_comes_from_a_later_font() {
    if !std::path::Path::new("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf").exists() {
        return;
    }
    let cells = |text: &str| {
        let term = term_with(&format!("\x1b[?25l{text}"));
        let shot = Shot::take(&term, exact_colours());
        (0..2).map(|col| pixels_of(&shot, col)).collect::<Vec<_>>()
    };
    let signs = [
        "\u{280B}", "\u{28FF}", "\u{2610}", "\u{2718}", "\u{25A2}", "\u{21B5}",
    ];
    let drawn: Vec<_> = signs.iter().map(|s| cells(s)).collect();
    for (i, picture) in drawn.iter().enumerate() {
        assert_ne!(*picture, cells(""), "{:?} is blank", signs[i]);
        assert!(!drawn[..i].contains(picture), "{:?} repeats", signs[i]);
    }
    // A flag elsewhere on the row changes none of them.
    for (sign, picture) in signs.iter().zip(&drawn) {
        let flagged = cells(&format!("{sign}\x1b[1;5H\u{1F1FA}\u{1F1F8}"));
        assert_eq!(flagged, *picture, "{sign:?} on a flag row");
    }
}

#[test]
fn a_character_no_font_has_draws_the_box_and_invisible_ones_load_nothing() {
    use super::font_cache::FontCache;
    let mut fonts = FontCache::new(None, 14.0).unwrap();
    for c in [
        '\u{A0}',
        '\u{10EEEE}',
        '\u{E000}',
        '\u{100000}',
        '\u{200B}',
        '\u{FE0F}',
        '\u{1}',
    ] {
        let glyph = fonts.get_glyph(c, false, false);
        assert!(glyph.bitmap.iter().all(|&b| b == 0), "{c:?} draws");
    }
    assert!(!fonts.has_fallback_fonts());
    // U+0378 and U+0379 are unassigned, so no font maps them.
    let box_of = |fonts: &mut FontCache, c| fonts.get_glyph(c, false, false).bitmap.clone();
    let first = box_of(&mut fonts, '\u{378}');
    assert!(first.iter().any(|&b| b != 0), "no box");
    assert_eq!(first, box_of(&mut fonts, '\u{379}'));
}

#[test]
fn pixels_mode_starts_an_image_at_its_offset_in_the_cell() {
    let (cw, ch) = cell();
    // The bounds of what is drawn, relative to the first cell.
    let bounds = |offsets: (u32, u32), size: (Option<u32>, Option<u32>)| {
        let mut term = Terminal::new(COLS, ROWS);
        add_pixels(&mut term, (8, 8), [255, 0, 0, 255], size);
        let mut placed = term.graphics_store().all_graphics()[0].clone();
        (placed.placement.x_offset, placed.placement.y_offset) = offsets;
        // A terminal cell twice the screenshot's: offsets are halved.
        placed.set_cell_dimensions(2 * cw as u32, 2 * ch as u32);
        term.graphics_store_mut().clear();
        term.graphics_store_mut().add_graphic(placed);
        let shot = Shot::take(&term, mode_config(SixelRenderMode::Pixels));
        let red: Vec<(usize, usize)> = shot
            .image
            .enumerate_pixels()
            .filter(|(_, _, p)| p.0[..3] == RED)
            .map(|(x, y, _)| (x as usize - 10, y as usize - 10))
            .collect();
        (
            red.iter().map(|p| p.0).min().unwrap(),
            red.iter().map(|p| p.1).min().unwrap(),
            red.iter().map(|p| p.0).max().unwrap() + 1,
            red.iter().map(|p| p.1).max().unwrap() + 1,
        )
    };
    assert_eq!(bounds((6, 10), (None, None)), (3, 5, 11, 13));
    let (x, y, ..) = bounds((u32::MAX, u32::MAX), (None, None));
    assert!(x < cw && y < ch, "({x}, {y}) is past the first cell");
    assert_eq!(bounds((6, 10), (Some(2), Some(1))), (3, 5, 2 * cw, ch));
    // Without a cell size from the host the offsets are image pixels.
    let shot = {
        let term = term_with("\x1b_Ga=T,i=1,s=1,v=1,f=32,X=3,Y=5,q=2;/wAA/w==\x1b\\");
        Shot::take(&term, mode_config(SixelRenderMode::Pixels))
    };
    assert_eq!(shot.at(0, 0, 3, 5), RED);
    assert_eq!(drawn(&shot), 1);
}

#[test]
fn svg_draws_overlines_and_the_decorations_of_blanks() {
    let svg = |input: &str| svg_of(&term_with(input), ScreenshotConfig::default());
    assert_ne!(svg("\x1b[53mab"), svg("ab"));
    for (sgr, class) in [
        ("4", "underline"),
        ("9", "strikethrough"),
        ("53", "overline"),
    ] {
        let blanks = svg(&format!("\x1b[{sgr}m   "));
        assert!(
            blanks.contains(&format!("class=\"{class}\">   ")),
            "{blanks}"
        );
    }
    let both = svg("\x1b[4;9;53mab");
    for rule in [
        ".underline.strikethrough { text-decoration: underline line-through; }",
        ".underline.overline { text-decoration: underline overline; }",
        ".strikethrough.overline { text-decoration: line-through overline; }",
        ".underline.strikethrough.overline { text-decoration: underline line-through overline; }",
    ] {
        assert!(both.contains(rule), "{rule}");
    }
    assert!(!svg("").contains("<text"));
}

/// The first two cells of `text` drawn with `font_path`.
fn marked_cells(text: &str, font_path: Option<&str>) -> [Vec<[u8; 3]>; 2] {
    let term = term_with(&format!("\x1b[?25l{text}"));
    let config = ScreenshotConfig {
        font_path: font_path.map(std::path::PathBuf::from),
        font_size: 24.0,
        ..exact_colours()
    };
    let shot = Shot::take(&term, config);
    [pixels_of(&shot, 0), pixels_of(&shot, 1)]
}

#[test]
fn a_mark_drawn_inside_its_cell_stays_over_its_letter() {
    let font = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";
    if !std::path::Path::new(font).exists() {
        return;
    }
    for marked in ["x\u{323}", "x\u{301}", "\x1b[3mx\u{302}"] {
        let bare: String = marked.chars().take(marked.chars().count() - 1).collect();
        let [letter, next] = marked_cells(marked, Some(font));
        let [plain, empty] = marked_cells(&bare, Some(font));
        assert_ne!(letter, plain, "{marked:?} has no mark over its letter");
        assert_eq!(next, empty, "{marked:?} inks the next cell");
    }
}

#[test]
fn a_fallback_letter_keeps_the_marks_of_its_font() {
    if !std::path::Path::new("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf").exists() {
        return;
    }
    // U+1E8D0 is a mark that no font here has.
    let cases = [("\u{5E9}", '\u{5B8}'), ("\u{628}", '\u{64E}')];
    for (letter, mark) in cases {
        let [marked, next] = marked_cells(&format!("{letter}{mark}"), None);
        let [plain, empty] = marked_cells(letter, None);
        assert_ne!(marked, plain, "{mark:?} is not drawn");
        assert_eq!(next, empty, "{mark:?} inks the next cell");
        let [unknown, _] = marked_cells(&format!("{letter}\u{1E8D0}"), None);
        assert_eq!(unknown, plain, "a mark no font has");
    }
}

/// The first two cells of the row `text`, drawn in colour.
fn emoji_cells(text: &str) -> [Vec<[u8; 3]>; 2] {
    let mut term = Terminal::new(12, 1);
    term.process(format!("\x1b[?25l{text}").as_bytes());
    let shot = Shot::take(&term, exact_colours());
    [pixels_of(&shot, 0), pixels_of(&shot, 1)]
}

#[test]
fn a_skin_tone_shows_with_or_without_a_flag_on_the_line() {
    let flag = "\u{1F1FA}\u{1F1F8}";
    for emoji in ["\u{1F44B}\u{1F3FD}", "\u{1F44D}\u{1F3FF}"] {
        let base: String = emoji.chars().take(1).collect();
        let alone = emoji_cells(emoji);
        assert_eq!(
            alone,
            emoji_cells(&format!("{emoji}    {flag}")),
            "{emoji:?}"
        );
        assert_ne!(alone, emoji_cells(&base), "{emoji:?}");
    }
}

#[test]
fn a_joined_emoji_is_one_picture() {
    let man = "\u{1F468}";
    // No font joins two waving hands.
    let hand = "\u{1F44B}";
    assert_eq!(
        emoji_cells(&format!("{hand}\u{200D}{hand}")),
        emoji_cells(hand)
    );
    let colour = [
        "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
        "/System/Library/Fonts/Apple Color Emoji.ttc",
    ];
    if colour
        .iter()
        .any(|font| std::path::Path::new(font).exists())
    {
        let family = format!("{man}\u{200D}\u{1F469}\u{200D}\u{1F467}");
        assert_ne!(emoji_cells(&family), emoji_cells(man));
    }
}

#[test]
fn a_cursor_covers_both_cells_of_a_wide_character() {
    let config = |render_cursor| ScreenshotConfig {
        render_cursor,
        cursor_color: (255, 0, 0),
        ..exact_colours()
    };
    let bordered = "\x1b]1337;SetCellBorder=top=0000ff\x07";
    // Block and underline, without and with borders on the screen.
    for (style, border) in [(2, ""), (4, ""), (2, bordered), (4, bordered)] {
        for (text, col, covered) in [("\u{4E2D}", 0, [true, true]), ("ab", 0, [true, false])] {
            let input = format!("\x1b[{style} q{border}{text}\x1b[1;{}H", col + 1);
            let term = term_with(&input);
            let (with, without) = (
                Shot::take(&term, config(true)),
                Shot::take(&term, config(false)),
            );
            let got = [0, 1].map(|c| pixels_of(&with, c) != pixels_of(&without, c));
            assert_eq!(got, covered, "style {style} {text:?} {border:?}");
        }
    }
}

#[test]
fn box_lines_join_between_rows() {
    let mono = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf";
    let mut cases = vec![(None, 14.0), (None, 27.0), (None, 48.0)];
    if std::path::Path::new(mono).exists() {
        cases.extend([(Some(mono), 14.0), (Some(mono), 24.0)]);
    }
    // Each pair is a character above one below, both with a stroke between.
    let pairs = [
        "\u{2502}\u{2502}",
        "\u{2502}\u{2514}",
        "\u{250C}\u{2518}",
        "\u{251C}\u{2524}",
        "\u{253C}\u{253C}",
        "\u{252C}\u{2534}",
        "\u{2551}\u{255A}",
        "\u{256D}\u{256F}",
    ];
    for (font, font_size) in cases {
        for pair in pairs {
            let mut chars = pair.chars();
            let (above, below) = (chars.next().unwrap(), chars.next().unwrap());
            let term = term_with(&format!("\x1b[?25l{above}\r\n{below}"));
            let config = ScreenshotConfig {
                font_path: font.map(std::path::PathBuf::from),
                font_size,
                ..exact_colours()
            };
            let shot = Shot::take(&term, config);
            let brightest = |y: u32| {
                (0..shot.cw)
                    .map(|x| u32::from(shot.at(0, 0, x, y)[0]))
                    .max()
                    .unwrap()
            };
            // The stroke is unbroken around the boundary of the two rows.
            let gaps: Vec<u32> = (shot.ch - 4..shot.ch + 4)
                .filter(|&y| brightest(y) < 64)
                .collect();
            assert!(gaps.is_empty(), "{pair} {font:?} {font_size}: {gaps:?}");
        }
    }
}

/// The diacritics for 0..4.
const MARKS: [char; 4] = ['\u{305}', '\u{30D}', '\u{30E}', '\u{310}'];

/// A terminal with image 50, one pixel wide and high and red, as a virtual
/// placement of 4 by 2 cells, followed by `cells` in the image's colour.
fn placeholder_screen(cells: &str) -> Terminal {
    term_with(&format!(
        "\x1b[?25l\x1b_Ga=T,U=1,i=50,p=1,c=4,r=2,f=32,s=1,v=1,q=2;/wAA/w==\x1b\\\
         \x1b[38;2;0;0;50m{cells}"
    ))
}

/// Which cells of the 4 by 2 area are red in the middle.
fn red_cells(shot: &Shot) -> Vec<bool> {
    (0..2)
        .flat_map(|row| (0..4).map(move |col| (col, row)))
        .map(|(col, row)| shot.at(col, row, shot.cw / 2, shot.ch / 2) == RED)
        .collect()
}

#[test]
fn placeholder_cells_show_their_part_of_the_image() {
    // With every diacritic, and with those the cell to the left gives.
    let full: Vec<String> = (0..2)
        .map(|r| {
            let row: String = (0..4)
                .map(|c| format!("\u{10EEEE}{}{}", MARKS[r], MARKS[c]))
                .collect();
            row
        })
        .collect();
    let inherited: Vec<String> = (0..2)
        .map(|r| format!("\u{10EEEE}{}{}", MARKS[r], "\u{10EEEE}".repeat(3)))
        .collect();
    for rows in [full, inherited] {
        let term = placeholder_screen(&rows.join("\r\n"));
        for mode in MODES {
            let config = ScreenshotConfig {
                iterm2_color_boost: false,
                ..mode_config(mode)
            };
            let shot = Shot::take(&term, config);
            assert_eq!(red_cells(&shot), [true; 8], "{mode:?}");
        }
        let disabled = Shot::take(&term, mode_config(SixelRenderMode::Disabled));
        assert!(!red_cells(&disabled).contains(&true));
    }
}

/// A square image in a placement of 4 by 1 cells leaves its sides blank.
#[test]
fn a_placeholder_image_keeps_its_aspect_ratio() {
    let cells: String = (0..4)
        .map(|c| format!("\u{10EEEE}{}{}", MARKS[0], MARKS[c]))
        .collect();
    let term = term_with(&format!(
        "\x1b[?25l\x1b_Ga=T,U=1,i=50,p=1,c=4,r=1,f=32,s=1,v=1,q=2;/wAA/w==\x1b\\\
         \x1b[38;2;0;0;50m{cells}"
    ));
    let shot = Shot::take(&term, exact_colours());
    let middle = [0, 1, 2, 3].map(|col| shot.at(col, 0, shot.cw / 2, shot.ch / 2) == RED);
    assert_eq!(middle, [false, true, true, false]);
}

#[test]
fn a_placeholder_of_an_unknown_image_or_outside_its_area_stays_blank() {
    let blank = Shot::take(&term_with("\x1b[?25l"), exact_colours());
    for cells in [
        "\x1b[38;2;0;0;51m\u{10EEEE}\u{305}\u{30D}",
        "\x1b[58;2;0;0;9m\u{10EEEE}\u{305}\u{30D}",
        "\u{10EEEE}\u{30E}\u{30D}",
    ] {
        let shot = Shot::take(&placeholder_screen(cells), exact_colours());
        assert_eq!(pixels_of(&shot, 0), pixels_of(&blank, 0), "{cells:?}");
    }
}

#[test]
fn placeholder_cells_in_the_scrollback_show_their_image() {
    let mut term = placeholder_screen("\u{10EEEE}\u{305}\u{30D}");
    term.process("\r\n".repeat(ROWS).as_bytes());
    let config = ScreenshotConfig {
        include_scrollback: true,
        ..exact_colours()
    };
    let shot = Shot::take(&term, config);
    assert_eq!(shot.top(0, 0), RED);
}

#[test]
fn a_couple_of_two_glyphs_keeps_both_halves() {
    if !std::path::Path::new("/System/Library/Fonts/Apple Color Emoji.ttc").exists() {
        return;
    }
    let couple = "\u{1F469}\u{200D}\u{2764}\u{FE0F}\u{200D}\u{1F468}";
    assert_ne!(emoji_cells(couple)[1], emoji_cells("")[1]);
}

#[test]
fn a_cell_offset_adds_cells_to_an_unsized_image_but_not_to_half_blocks() {
    let (cw, ch) = cell();
    let offset = |y: u32| {
        let mut term = Terminal::new(COLS, ROWS);
        add_pixels(&mut term, (cw, ch), [255, 0, 0, 255], (None, None));
        let mut graphic = term.graphics_store().all_graphics()[0].clone();
        (graphic.placement.x_offset, graphic.placement.y_offset) = (y, y);
        term.graphics_store_mut().clear();
        term.graphics_store_mut().add_graphic(graphic.clone());
        (term, graphic)
    };
    let (plain, unmoved) = offset(0);
    let (moved, mut graphic) = offset(10);
    let size = (cw as u32, ch as u32);
    assert_eq!(unmoved.cell_span(size.0, size.1), (1, 1));
    assert_eq!(graphic.cell_span(size.0, size.1), (2, 2));
    // An offset is held inside its cell.
    graphic.placement.y_offset = u32::MAX;
    assert_eq!(graphic.cell_span(size.0, size.1), (2, 2));
    // An import may state any size for an image without pixels.
    let mut huge = graphic.clone();
    (huge.width, huge.height) = (u32::MAX as usize, u32::MAX as usize);
    let max = crate::graphics::MAX_IMAGE_DIMENSION;
    assert_eq!(huge.cell_span(size.0, size.1), (max, max));
    graphic.placement.y_offset = 10;
    graphic.scroll_offset_rows = 1;
    assert_eq!(graphic.visible_rgba(size).unwrap().1, 10);
    let halves = |term: &Terminal| Shot::take(term, mode_config(SixelRenderMode::HalfBlocks)).image;
    assert!(halves(&plain) == halves(&moved));
}
