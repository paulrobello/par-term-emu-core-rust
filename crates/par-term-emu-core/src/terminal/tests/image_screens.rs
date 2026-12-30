//! Images follow the text of the screen they were placed on (CORE-10, 11, 20).

use crate::terminal::Terminal;

/// A one-cell red Kitty image at the cursor.
fn image(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=T,f=32,s=1,v=1,i={id},q=2,C=1;/wAA/w==\x1b\\").into_bytes()
}

/// `(kitty id, row, scroll offset)` of each image a query returns.
fn shown(term: &Terminal) -> Vec<(u32, usize, usize)> {
    term.all_graphics()
        .iter()
        .map(|g| {
            let id = g.kitty_image_id.unwrap();
            (id, g.position.1, g.scroll_offset_rows)
        })
        .collect()
}

fn with_primary_image() -> Terminal {
    let mut term = Terminal::with_scrollback(20, 6, 50);
    term.process(b"\x1b[3;1H");
    term.process(&image(1));
    term
}

#[test]
fn the_alternate_screen_leaves_the_primary_images_alone() {
    for output in [
        "\n".repeat(17),
        "\x1b[6;1H\x1b[5S".into(),
        "\x1b[H\x1b[5T".into(),
        "\x1b[2J".into(),
        "\x1b[?2J".into(),
        "\x1b[3J".into(),
    ] {
        for (enter, leave) in [("\x1b[?1049h", "\x1b[?1049l"), ("\x1b[?47h", "\x1b[?47l")] {
            let mut term = with_primary_image();
            let before = shown(&term);
            term.process(enter.as_bytes());
            term.process(output.as_bytes());
            assert_eq!(shown(&term), [], "{output:?} on the alternate screen");
            assert_eq!(term.graphics_count(), 0);
            assert!(term.graphics_at_row(2).is_empty());
            term.process(leave.as_bytes());
            assert_eq!(shown(&term), before, "{output:?}");
            assert_eq!(term.scrollback_graphics_count(), 0, "{output:?}");
        }
    }
}

#[test]
fn an_alternate_screen_image_is_not_listed_on_the_primary() {
    let mut term = with_primary_image();
    term.process(b"\x1b[?47h\x1b[2;1H");
    term.process(&image(2));
    assert_eq!(shown(&term), [(2, 1, 0)]);
    term.process(b"\x1b[?47l");
    assert_eq!(shown(&term), [(1, 2, 0)]);
    // Mode 47 keeps the alternate screen, images included; 1049 blanks it.
    term.process(b"\x1b[?47h");
    assert_eq!(shown(&term), [(2, 1, 0)]);
    term.process(b"\x1b[?47l\x1b[?1049h");
    assert_eq!(shown(&term), []);
    term.process(b"\x1b[?1049l");
    assert_eq!(shown(&term), [(1, 2, 0)]);
}

/// The restore sequence clears the alternate screen of its target.
#[test]
fn a_restore_keeps_the_images_its_target_already_has() {
    let mut source = Terminal::with_scrollback(20, 6, 50);
    source.process(b"$ vim\r\n\x1b[?1049hVIM");
    let mut target = with_primary_image();
    let before = shown(&target);
    target.process(source.export_screen_restore_sequence().as_bytes());
    target.process(b"\x1b[?1049l");
    assert_eq!(shown(&target), before);
}

#[test]
fn a_snapshot_restore_on_the_alternate_screen_shows_no_primary_image() {
    let mut source = Terminal::with_scrollback(20, 6, 50);
    source.process(b"\x1b[?1049h");
    let mut target = with_primary_image();
    target.restore_from_snapshot(source.capture_snapshot());
    assert_eq!(shown(&target), []);
    target.process(b"\x1b[?1049l");
    assert_eq!(shown(&target), [(1, 2, 0)]);
}

#[test]
fn an_image_leaves_a_scroll_region_with_its_line() {
    for margins in ["\x1b[2;4r", "\x1b[3;5r"] {
        let mut term = Terminal::with_scrollback(20, 6, 50);
        term.process(margins.as_bytes());
        let bottom = if margins.ends_with("4r") { 4 } else { 5 };
        term.process(format!("\x1b[{bottom};1HB").as_bytes());
        term.process(&image(1));
        term.process(b"\x1b[1C\n\n");
        assert_eq!(shown(&term), [(1, bottom - 3, 0)], "{margins:?}");
        term.process(b"\n");
        assert_eq!(shown(&term), [], "{margins:?}");
        assert_eq!(term.scrollback_graphics_count(), 0, "{margins:?}");
    }
}

/// A tall image is cut row by row as it passes the margin.
#[test]
fn an_image_leaving_a_scroll_region_counts_rows_from_the_margin() {
    let mut term = Terminal::with_scrollback(20, 8, 50);
    term.process(b"\x1b[3;8r\x1b[4;1H");
    // 4 cells high at the 10x20 default.
    let pixels = "A".repeat(427) + "=";
    term.process(format!("\x1b_Ga=T,f=32,s=1,v=80,i=1,q=2,C=1;{pixels}\x1b\\").as_bytes());
    let rows = term.all_graphics()[0].height_in_rows(1, 2);
    term.process(b"\x1b[8;1H\n\n");
    assert_eq!(shown(&term), [(1, 2, 1)]);
    term.process("\n".repeat(rows - 1).as_bytes());
    assert_eq!(shown(&term), []);
}

/// An image enters the scrollback beside its line, full scrollback or not.
#[test]
fn an_image_keeps_its_line_at_a_full_scrollback() {
    for capacity in [100, 5, 8, 1] {
        for step in ["\n", "\x1b[3S"] {
            let mut term = Terminal::with_scrollback(20, 4, capacity);
            term.process("x\r\n".repeat(10).as_bytes());
            term.process(b"\x1b[3;1HMARK");
            term.process(&image(1));
            term.process(b"\x1b[4;1H");
            let mut seen = false;
            for _ in 0..4 {
                term.process(step.as_bytes());
                let Some(graphic) = term.all_scrollback_graphics().first() else {
                    continue;
                };
                let row = graphic.scrollback_row.unwrap();
                let line = term.grid().scrollback_line(row).unwrap();
                let text: String = line.iter().take(4).map(|c| c.c).collect();
                assert_eq!(text, "MARK", "capacity {capacity}, {step:?}");
                seen = true;
            }
            // MARK stays in the scrollback for two more steps of one line,
            // and one of three lines, unless it holds fewer lines than that.
            assert!(seen, "capacity {capacity}, {step:?}");
        }
    }
}

#[test]
fn an_image_starting_above_a_scroll_region_is_left_alone() {
    let mut term = Terminal::with_scrollback(20, 8, 50);
    let pixels = "A".repeat(427) + "=";
    term.process(format!("\x1b_Ga=T,f=32,s=1,v=80,i=1,q=2,C=1;{pixels}\x1b\\").as_bytes());
    term.process(b"\x1b[3;6r\x1b[6;1H\n\n");
    assert_eq!(shown(&term), [(1, 0, 0)]);
}

/// A tall image is kept beside the line it started on, however it left.
#[test]
fn a_tall_image_enters_the_scrollback_beside_its_first_line() {
    for step in ["\n", "\x1b[8S"] {
        let mut term = Terminal::with_scrollback(20, 8, 500);
        term.process(b"MARK\x1b[1;6H");
        let pixels = "A".repeat(427) + "=";
        term.process(format!("\x1b_Ga=T,f=32,s=1,v=80,i=1,q=2,C=1;{pixels}\x1b\\").as_bytes());
        term.process(b"\x1b[8;1H");
        let rows = term.all_graphics()[0].height_in_rows(1, 2);
        term.process(step.repeat(rows).as_bytes());
        let graphic = term
            .all_scrollback_graphics()
            .first()
            .expect("scrolled off");
        let line = term.grid().scrollback_line(graphic.scrollback_row.unwrap());
        let text: String = line.unwrap().iter().take(4).map(|c| c.c).collect();
        assert_eq!(text, "MARK", "{step:?}");
    }
}

/// The graphics limit counts each screen on its own.
#[test]
fn a_full_screen_program_evicts_no_image_of_the_main_screen() {
    let mut term = Terminal::with_scrollback(20, 6, 50);
    for id in 1..=10 {
        term.process(&image(id));
    }
    term.process(b"\x1b[?1049h");
    for id in 11..=1010 {
        term.process(&image(id));
    }
    term.process(b"\x1b[?1049l");
    let ids: Vec<u32> = shown(&term).iter().map(|image| image.0).collect();
    assert_eq!(ids, (1..=10).collect::<Vec<_>>());
}

/// A 10x4 cell iTerm2 image and a 2x3 cell Sixel image, at the cursor.
fn inline_images() -> [Vec<u8>; 2] {
    use base64::Engine as _;
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    [
        format!("\x1b]1337;File=inline=1;width=10;height=4;preserveAspectRatio=0:{data}\x07")
            .into_bytes(),
        b"\x1bPq#1;2;100;0;0#1!2~\x1b\\".to_vec(),
    ]
}

/// Images left after `output` follows `image` placed at `(row 2, col 3)`,
/// counted from 1.
fn left_after(image: &[u8], output: &str) -> usize {
    let mut term = Terminal::with_scrollback(20, 8, 50);
    term.process(b"\x1b[2;3H");
    term.process(image);
    assert_eq!(term.graphics_count(), 1);
    term.process(output.as_bytes());
    term.graphics_count()
}

#[test]
fn erasing_all_the_cells_of_an_inline_image_removes_it() {
    for image in inline_images() {
        let (cols, rows) = {
            let mut term = Terminal::new(20, 8);
            term.process(&image);
            term.all_graphics()[0].cell_span(1, 2)
        };
        let (last_row, last_col) = (2 + rows - 1, 3 + cols - 1);
        for decsed in ["", "?"] {
            // From the first cell of the image or before it, to the end.
            for (row, col) in [(1, 1), (2, 1), (2, 3), (1, 20)] {
                let output = format!("\x1b[{row};{col}H\x1b[{decsed}J");
                assert_eq!(left_after(&image, &output), 0, "{output:?}");
            }
            // From the start, to the last cell of the image or past it.
            for (row, col) in [(last_row, last_col), (last_row + 1, 1), (8, 20)] {
                let output = format!("\x1b[{row};{col}H\x1b[{decsed}1J");
                assert_eq!(left_after(&image, &output), 0, "{output:?}");
            }
            // Only a part of the image lies in the range.
            for output in [
                format!("\x1b[2;4H\x1b[{decsed}J"),
                format!("\x1b[3;1H\x1b[{decsed}J"),
                format!("\x1b[{last_row};{}H\x1b[{decsed}1J", last_col - 1),
            ] {
                assert_eq!(left_after(&image, &output), 1, "{output:?}");
            }
        }
        // The other screen keeps its images.
        let other = "\x1b[?47h\x1b[H\x1b[J\x1b[8;20H\x1b[1J\x1b[?47l";
        assert_eq!(left_after(&image, other), 1);
    }
}

#[test]
fn erasing_below_or_above_keeps_a_kitty_image() {
    for output in ["\x1b[H\x1b[J", "\x1b[6;20H\x1b[1J", "\x1b[H\x1b[?J"] {
        let mut term = with_primary_image();
        term.process(output.as_bytes());
        assert_eq!(term.graphics_count(), 1, "{output:?}");
    }
}
