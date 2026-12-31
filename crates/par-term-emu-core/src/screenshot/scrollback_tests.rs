//! `include_scrollback`: history laid out above the screen.

use super::*;
use crate::graphics::{next_graphic_id, GraphicProtocol};

const PAD: u32 = 10;

fn config(include_scrollback: bool) -> ScreenshotConfig {
    ScreenshotConfig {
        include_scrollback,
        minimum_contrast: 0.0,
        iterm2_color_boost: false,
        ..ScreenshotConfig::default()
    }
}

fn png(term: &Terminal, config: ScreenshotConfig, offset: usize) -> image::RgbaImage {
    let bytes = render_terminal(term, config, offset).unwrap();
    image::load_from_memory(&bytes).unwrap().to_rgba8()
}

/// The pixel size of one cell.
fn cell_size() -> (u32, u32) {
    let one = png(&Terminal::new(1, 1), config(false), 0);
    (one.width() - 2 * PAD, one.height() - 2 * PAD)
}

/// The red channel of line `i`'s background.
fn shade(i: usize) -> u8 {
    20 * (i as u8 + 1)
}

/// A 4x3 terminal fed `lines` lines, each marked in column 0 by its own
/// background, so the oldest `lines - 3` are in the scrollback.
fn striped(lines: usize) -> Terminal {
    let mut term = Terminal::with_scrollback(4, 3, 100);
    for i in 0..lines {
        let newline = if i == 0 { "" } else { "\r\n" };
        term.process(format!("{newline}\x1b[48;2;{};0;0m \x1b[0m", shade(i)).as_bytes());
    }
    term
}

/// The line numbers each image row shows in column 0.
fn lines_shown(image: &image::RgbaImage) -> Vec<usize> {
    let (cw, ch) = cell_size();
    (0..(image.height() - 2 * PAD) / ch)
        .map(|row| {
            let red = image.get_pixel(PAD + cw / 2, PAD + row * ch + ch / 2)[0];
            (usize::from(red) + 10) / 20 - 1
        })
        .collect()
}

#[test]
fn every_raster_format_lays_history_above_the_screen() {
    let term = striped(8);
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Bmp] {
        let image = png(&term, config(true).with_format(format), 0);
        assert_eq!(
            lines_shown(&image),
            (0..8).collect::<Vec<_>>(),
            "{format:?}"
        );
    }
    assert_eq!(lines_shown(&png(&term, config(false), 0)), [5, 6, 7]);
}

#[test]
fn svg_lays_history_above_the_screen() {
    let bytes = render_terminal(&striped(8), config(true).with_format(ImageFormat::Svg), 0);
    let svg = String::from_utf8(bytes.unwrap()).unwrap();
    let fills: Vec<&str> = svg
        .lines()
        .filter(|l| l.starts_with("<rect x="))
        .filter_map(|l| l.split("fill=\"").nth(1)?.split('"').next())
        .collect();
    let wanted: Vec<String> = (0..8).map(|i| format!("rgb({},0,0)", shade(i))).collect();
    assert_eq!(fills, wanted);
}

#[test]
fn scrollback_lines_keeps_the_newest() {
    let term = striped(8);
    let limited = |n| ScreenshotConfig {
        scrollback_lines: Some(n),
        ..config(true)
    };
    assert_eq!(lines_shown(&png(&term, limited(2), 0)), [3, 4, 5, 6, 7]);
    assert_eq!(lines_shown(&png(&term, limited(99), 0)).len(), 8);
    assert_eq!(
        render_terminal(&term, limited(0), 0).unwrap(),
        render_terminal(&term, config(false), 0).unwrap()
    );
}

#[test]
fn an_offset_view_ends_the_image_without_repeating_rows() {
    let term = striped(8);
    let cursor = ScreenshotConfig {
        render_cursor: true,
        ..config(true)
    };
    assert_eq!(
        lines_shown(&png(&term, cursor, 2)),
        (0..6).collect::<Vec<_>>()
    );
    for offset in [5, 99] {
        assert_eq!(
            render_terminal(&term, config(true), offset).unwrap(),
            render_terminal(&term, config(false), offset).unwrap(),
            "offset {offset} leaves no history above the view"
        );
    }
}

#[test]
fn the_cursor_stays_on_the_screen_part() {
    let term = striped(8);
    let with = |render_cursor| ScreenshotConfig {
        render_cursor,
        ..config(true)
    };
    let (cw, ch) = cell_size();
    let (plain, drawn) = (png(&term, with(false), 0), png(&term, with(true), 0));
    let changed: Vec<(u32, u32)> = plain
        .enumerate_pixels()
        .filter(|(x, y, p)| *drawn.get_pixel(*x, *y) != **p)
        .map(|(x, y, _)| ((x - PAD) / cw, (y - PAD) / ch))
        .collect();
    let cursor = term.cursor();
    assert!(!changed.is_empty());
    assert!(changed.iter().all(|&cell| cell == (cursor.col as u32, 7)));
}

#[test]
fn the_alternate_screen_has_no_history() {
    let mut term = striped(3);
    term.graphics_store_mut()
        .add_graphic(image_at((2, 0), 0..2));
    term.process(b"\r\n\n\n\n\n");
    assert_eq!(term.scrollback_graphics_count(), 1);
    term.process(b"\x1b[?1049h\x1b[Halternate");
    for format in [ImageFormat::Png, ImageFormat::Svg] {
        assert_eq!(
            render_terminal(&term, config(true).with_format(format), 0).unwrap(),
            render_terminal(&term, config(false).with_format(format), 0).unwrap(),
            "{format:?}"
        );
    }
}

/// An image one cell wide and two tall, green above blue, of which only
/// `rows` are kept.
fn image_at(position: (usize, usize), rows: std::ops::Range<u32>) -> TerminalGraphic {
    let (cw, ch) = cell_size();
    let pixels = (rows.start * ch..rows.end * ch)
        .flat_map(|y| {
            let colour = if y < ch {
                [0, 255, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            std::iter::repeat_n(colour, cw as usize)
        })
        .flatten()
        .collect();
    let mut graphic = TerminalGraphic::new(
        next_graphic_id(),
        GraphicProtocol::Sixel,
        position,
        cw as usize,
        (rows.len() as u32 * ch) as usize,
        pixels,
    );
    graphic.set_cell_dimensions(cw, ch);
    graphic
}

/// What column 2 of each image row shows: `g`, `b` or `.`.
fn image_column(image: &image::RgbaImage) -> String {
    let (cw, ch) = cell_size();
    (0..(image.height() - 2 * PAD) / ch)
        .map(|row| {
            let p = image.get_pixel(PAD + 2 * cw + cw / 2, PAD + row * ch + ch / 2);
            match (p[1] > 128, p[2] > 128) {
                (true, false) => 'g',
                (false, true) => 'b',
                _ => '.',
            }
        })
        .collect()
}

#[test]
fn images_stay_beside_their_lines() {
    for mode in [SixelRenderMode::Pixels, SixelRenderMode::HalfBlocks] {
        let render = |term: &Terminal, lines| {
            let config = ScreenshotConfig {
                scrollback_lines: lines,
                sixel_render_mode: mode,
                ..config(true)
            };
            png(term, config, 0)
        };
        let mut term = striped(3);
        term.graphics_store_mut()
            .add_graphic(image_at((2, 0), 0..2));

        // Its top row has left the screen, its bottom row has not.
        term.process(b"\r\n");
        assert_eq!(image_column(&render(&term, None)), "gb..", "{mode:?} half");
        // No history: the screen as it renders without the flag.
        let none = ScreenshotConfig {
            sixel_render_mode: mode,
            ..config(false)
        };
        assert!(render(&term, Some(0)) == png(&term, none, 0), "{mode:?}");

        // All of it is in the scrollback.
        term.process(b"\n\n");
        assert_eq!(term.scrollback_graphics_count(), 1);
        assert_eq!(
            image_column(&render(&term, None)),
            "gb....",
            "{mode:?} scrolled off"
        );
        // Only the line its bottom row was on is included.
        let part = render(&term, Some(2));
        assert_eq!(image_column(&part), "b....", "{mode:?} cut");
        assert!(
            (0..part.width()).all(|x| part.get_pixel(x, PAD - 1)[1] == 0),
            "{mode:?}: nothing is drawn in the padding"
        );
    }
}

#[test]
fn an_oversized_history_is_refused_with_the_limit() {
    let mut term = Terminal::with_scrollback(100, 2, 4000);
    term.process("\r\n".repeat(3500).as_bytes());
    let error = |config: ScreenshotConfig| match render_terminal(&term, config, 0) {
        Err(ScreenshotError::InvalidConfig(message)) => message,
        other => panic!("expected a refusal, got {:?}", other.map(|b| b.len())),
    };
    for format in [ImageFormat::Png, ImageFormat::Svg, ImageFormat::Bmp] {
        let huge = ScreenshotConfig {
            font_size: 60.0,
            ..config(true).with_format(format)
        };
        let message = error(huge);
        assert!(message.contains("100000000 pixels"), "{message}");
    }
    // Under the pixel limit, but taller than a JPEG can be.
    let message = error(config(true).with_format(ImageFormat::Jpeg));
    assert!(message.contains("65535"), "{message}");
    // The screen alone, and a bounded history, still render.
    for limited in [
        config(false),
        ScreenshotConfig {
            scrollback_lines: Some(10),
            ..config(true)
        },
    ] {
        render_terminal(&term, limited.with_format(ImageFormat::Jpeg), 0).unwrap();
    }
}

#[test]
fn the_grid_entry_points_read_the_flag() {
    let term = striped(8);
    let bytes = render_grid(term.active_grid(), None, &[], config(true)).unwrap();
    let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(lines_shown(&image), (0..8).collect::<Vec<_>>());
}

#[test]
fn a_snapshot_holds_history_until_the_terminal_is_dropped() {
    let term = striped(8);
    let snap = term.render_snapshot(0);
    drop(term);
    let bytes = render_terminal_from_snapshot(&snap, config(true)).unwrap();
    let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(lines_shown(&image), (0..8).collect::<Vec<_>>());
}

/// Rows cut at a scroll region's top margin never reached the history, so
/// the image stays on its screen row.
#[test]
fn an_image_cut_by_a_scroll_region_stays_in_its_region() {
    for mode in [SixelRenderMode::Pixels, SixelRenderMode::HalfBlocks] {
        let mut term = striped(8);
        term.graphics_store_mut()
            .add_graphic(image_at((2, 1), 0..2));
        term.process(b"\x1b[2;3r\x1b[3;1H\n");
        let graphic = &term.all_graphics()[0];
        assert_eq!((graphic.position.1, graphic.scroll_offset_rows), (1, 1));

        let render = |include| ScreenshotConfig {
            sixel_render_mode: mode,
            ..config(include)
        };
        let screen = image_column(&png(&term, render(false), 0));
        let full = image_column(&png(&term, render(true), 0));
        assert_eq!(full, format!(".....{screen}"), "{mode:?}");
    }
}

fn settings_for(mode: SixelRenderMode, include_scrollback: bool) -> ScreenshotConfig {
    let mut settings = config(include_scrollback);
    settings.sixel_render_mode = mode;
    settings
}

/// Without history, the rows of an image that scrolled off the screen or out
/// of a scroll region are cut, not drawn from the image's top.
#[test]
fn a_partly_scrolled_image_starts_at_its_first_visible_row() {
    let (_, ch) = cell_size();
    for top in [0, 1] {
        let mut term = Terminal::new(4, 4);
        let mut graphic = TerminalGraphic::new(
            next_graphic_id(),
            GraphicProtocol::Sixel,
            (0, top),
            2,
            2 * ch as usize,
            // One cell row of blue above one of white.
            [
                [0, 0, 255, 255].repeat(2 * ch as usize),
                [255; 4].repeat(2 * ch as usize),
            ]
            .concat(),
        );
        graphic.scroll_offset_rows = 1;
        term.graphics_store_mut().add_graphic(graphic);
        for mode in [SixelRenderMode::Pixels, SixelRenderMode::HalfBlocks] {
            let image = png(&term, settings_for(mode, false), 0);
            let row = |r: u32| image.get_pixel(PAD, PAD + r * ch + 1).0;
            if mode == SixelRenderMode::Pixels {
                assert_eq!(row(top as u32), [255; 4], "top {top}");
            } else {
                assert_ne!(row(top as u32)[0], 0, "top {top} halfblocks");
            }
            for r in (0..4).filter(|&r| r != top as u32) {
                assert_eq!(row(r), [0, 0, 0, 255], "top {top} row {r} {mode:?}");
            }
            // With history above it, the screen part is the same.
            if top > 0 {
                term.process(b"\x1b[4;1H\n");
                term.process(b"\x1b[H");
                let mut graphic = term.all_graphics()[0].clone();
                (graphic.position.1, graphic.scroll_offset_rows) = (top, 1);
                graphic.id = next_graphic_id();
                term.graphics_store_mut().clear();
                term.graphics_store_mut().add_graphic(graphic);
                let plain = png(&term, settings_for(mode, false), 0);
                let full = png(&term, settings_for(mode, true), 0);
                let above = full.height() - plain.height();
                assert!(above > 0);
                for (x, y, pixel) in plain.enumerate_pixels().filter(|p| p.1 >= PAD) {
                    assert_eq!(full.get_pixel(x, y + above), pixel, "{mode:?} at {x},{y}");
                }
            }
        }
    }
}

/// A scaled image's cut follows its cell rows, not the screenshot's.
#[test]
fn a_scaled_partly_scrolled_image_keeps_its_last_row() {
    let (_, ch) = cell_size();
    let mut term = Terminal::new(4, 4);
    let mut graphic = TerminalGraphic::new(
        next_graphic_id(),
        GraphicProtocol::Kitty,
        (0, 0),
        2,
        40,
        [255; 4].repeat(2 * 40),
    );
    graphic.placement.rows = Some(4);
    graphic.scroll_offset_rows = 3;
    term.graphics_store_mut().add_graphic(graphic);
    let image = png(&term, settings_for(SixelRenderMode::Pixels, false), 0);
    assert_eq!(image.get_pixel(PAD, PAD + 1).0, [255; 4]);
    assert_eq!(image.get_pixel(PAD, PAD + ch + 1).0, [0, 0, 0, 255]);
}

use crate::graphics::serialization::SerializableGraphic;

/// A Kitty source crop is what is drawn: on screen, partly scrolled, scaled,
/// and in history.
#[test]
fn a_source_crop_is_drawn_and_nothing_beside_it() {
    let (cw, ch) = cell_size();
    let (w, h) = (cw as usize, ch as usize);
    // Three cells by four rows of red, but for a white block at cell (1, 1),
    // one cell wide and two high, whose lower half is blue.
    let mut pixels = [255, 0, 0, 255].repeat(3 * w * 4 * h);
    for y in h..3 * h {
        for x in w..2 * w {
            let shade = if y < 2 * h {
                [255; 4]
            } else {
                [0, 0, 255, 255]
            };
            pixels[(y * 3 * w + x) * 4..][..4].copy_from_slice(&shade);
        }
    }
    let white = [255u8; 4];
    let blue = [0, 0, 255, 255];
    let black = [0, 0, 0, 255];
    for mode in [SixelRenderMode::Pixels, SixelRenderMode::HalfBlocks] {
        // (rows given by r=, scrolled rows, the colour of each screen row)
        for (scaled, hidden, shown) in [
            (None, 0, [white, blue, black, black]),
            (None, 1, [blue, black, black, black]),
            (Some(4), 0, [white, white, blue, blue]),
            (Some(4), 3, [blue, black, black, black]),
        ] {
            // (on screen, history above the screen)
            for (stored, history) in [(false, false), (false, true), (true, true)] {
                let mut term = Terminal::with_scrollback(4, 4, 10);
                term.process(b"\n\n\n\n\n\n\n\n");
                let above = term.grid().scrollback_len();
                let mut graphic = TerminalGraphic::new(
                    next_graphic_id(),
                    GraphicProtocol::Kitty,
                    (0, 0),
                    3 * w,
                    4 * h,
                    pixels.clone(),
                );
                graphic.placement.source_x = cw;
                graphic.placement.source_y = ch;
                graphic.placement.source_width = cw;
                graphic.placement.source_height = 2 * ch;
                graphic.placement.rows = scaled;
                graphic.placement.columns = scaled.map(|_| 1);
                graphic.scroll_offset_rows = hidden;
                if stored {
                    if hidden > 0 {
                        continue;
                    }
                    let mut snapshot = term.graphics_store().export_snapshot();
                    let mut entry = SerializableGraphic::from(&graphic);
                    entry.scrollback_row = Some(0);
                    snapshot.scrollback.push(entry);
                    term.graphics_store_mut()
                        .import_snapshot(&snapshot)
                        .unwrap();
                } else {
                    term.graphics_store_mut().add_graphic(graphic);
                }
                let image = png(&term, settings_for(mode, history), 0);
                // History images start at the image's first row.
                let first = if history && !stored { above as u32 } else { 0 };
                let case = format!("{mode:?} {scaled:?} {hidden} {stored} {history}");
                for (row, want) in shown.into_iter().enumerate() {
                    let y = PAD + (first + row as u32) * ch + ch / 4;
                    let got = image.get_pixel(PAD + cw / 2, y).0;
                    if mode == SixelRenderMode::Pixels {
                        assert_eq!(got, want, "{case} row {row}");
                    } else {
                        // A half block blends its glyph over its background.
                        let lit = |p: [u8; 4]| (p[0] > 128, p[2] > 128);
                        assert_eq!(lit(got), lit(want), "{case} row {row}");
                    }
                    let beside = image.get_pixel(PAD + cw + cw / 2, y).0;
                    assert_eq!(beside, black, "{case} beside row {row}");
                }
            }
        }
    }
}

/// Overlapping images keep the order they arrived in, wherever they are.
#[test]
fn images_keep_their_order_across_the_history() {
    let (cw, ch) = cell_size();
    let put = |id: u32, rgba: &str| {
        let size = if id == 1 { "c=6,r=6" } else { "c=2,r=1" };
        format!("\x1b_Ga=T,i={id},p=1,f=32,s=1,v=1,{size},C=1,q=2;{rgba}\x1b\\")
    };
    let mut term = Terminal::with_scrollback(12, 8, 50);
    term.set_xterm_resize(true);
    term.process(put(1, "/wAA/w==").as_bytes());
    term.process(format!("\x1b[2;2H{}\x1b[8;1H", put(2, "AP8A/w==")).as_bytes());
    let shared = |term: &Terminal| {
        let image = png(term, config(true), 0);
        // The second line ever written, history or not.
        let y = PAD + ch + ch / 2;
        image.get_pixel(PAD + cw + cw / 2, y).0[..3].to_vec()
    };
    let green = vec![0, 255, 0];
    assert_eq!(shared(&term), green, "both on screen");
    term.process(b"\n\n");
    assert_eq!(shared(&term), green, "the upper one in history");
    term.resize(12, 10);
    assert_eq!(term.grid().scrollback_len(), 0);
    assert_eq!(shared(&term), green, "returned by a grow");
    term.process(&b"\n".repeat(12));
    assert_eq!(shared(&term), green, "both in history");
}
