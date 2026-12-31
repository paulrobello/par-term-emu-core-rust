//! All three protocols advance the cursor past an image the same way
//! (R3-002, 027, 065).

use base64::Engine;

use crate::terminal::Terminal;

/// 20x6 with 10x20 pixel cells.
fn term() -> Terminal {
    let mut term = Terminal::with_scrollback(20, 6, 100);
    term.set_cell_dimensions(10, 20);
    term
}

fn sixel(height: usize) -> Vec<u8> {
    // Draws exactly the declared height: drawn pixels beyond it would count.
    let mut bands = "#0!10~-".repeat(height / 6);
    if height % 6 != 0 {
        let rest = char::from(0x3F + (1u8 << (height % 6)) - 1);
        bands.push_str(&format!("#0!10{rest}"));
    }
    format!("\x1bPq\"1;1;10;{height}#0;2;0;100;0{bands}\x1b\\").into_bytes()
}

fn iterm(height: u32) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(10, height, image::Rgba([0, 255, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    format!("\x1b]1337;File=inline=1:{data}\x07").into_bytes()
}

fn kitty(height: u32) -> Vec<u8> {
    let data = base64::engine::general_purpose::STANDARD
        .encode([0u8, 255, 0, 255].repeat(10 * height as usize));
    format!("\x1b_Ga=T,i=5,q=2,f=32,s=10,v={height};{data}\x1b\\").into_bytes()
}

fn text(term: &Terminal) -> Vec<String> {
    let grid = term.active_grid();
    (0..grid.rows())
        .map(|y| {
            let line: String = grid.row(y).unwrap().iter().map(|c| c.c).collect();
            line.trim().to_string()
        })
        .collect()
}

#[test]
fn a_sixel_near_the_bottom_scrolls_the_screen_until_it_fits() {
    let mut term = term();
    term.process(b"L0\r\nL1\r\nL2\r\nL3\r\nL4\r\n");
    term.process(&sixel(80));
    let image = &term.all_graphics()[0];
    assert_eq!((image.position.1, image.scroll_offset_rows), (2, 0));
    assert_eq!(term.grid().scrollback_len(), 3);
    // The cursor rests on the image's last row (PM-006).
    assert_eq!((term.cursor.col, term.cursor.row), (0, 5));
}

#[test]
fn a_sixel_that_fits_rests_on_its_last_row() {
    let mut term = term();
    term.process(b"ab");
    term.process(&sixel(60));
    assert_eq!((term.cursor.col, term.cursor.row), (0, 2));
    assert_eq!(term.grid().scrollback_len(), 0);
}

#[test]
fn an_image_after_a_full_line_ends_the_pending_wrap() {
    for (name, image) in [
        ("sixel", sixel(2)),
        ("iterm", iterm(1)),
        ("kitty", kitty(1)),
    ] {
        let mut term = term();
        term.process(b"01234567890123456789");
        term.process(&image);
        let at = (term.cursor.col, term.cursor.row);
        term.process(b"X");
        assert_eq!(text(&term)[at.1].find('X'), Some(at.0), "{name}");
        assert!(!term.grid().is_line_wrapped(0), "{name}");
    }
}

#[test]
fn an_image_below_the_scroll_region_leaves_it_alone() {
    for (name, image) in [
        ("sixel", sixel(60)),
        ("iterm", iterm(40)),
        ("kitty", kitty(40)),
    ] {
        let mut term = term();
        term.process(b"A\r\nB\r\nC\r\nD\r\nE\x1b[2;3r\x1b[6;1H");
        term.process(&image);
        assert_eq!(text(&term), ["A", "B", "C", "D", "E", ""], "{name}");
        assert_eq!(term.all_graphics()[0].position.1, 5, "{name}");
    }
}

/// Cursor, both histories with their wrap flags, and every placement.
fn state(term: &Terminal) -> String {
    let grid = term.grid();
    let line = |cells: &[crate::cell::Cell]| cells.iter().map(|c| c.c).collect::<String>();
    let history: Vec<_> = (0..grid.scrollback_len())
        .map(|i| {
            (
                line(grid.scrollback_line(i).unwrap()),
                grid.is_scrollback_wrapped(i),
            )
        })
        .collect();
    let screen: Vec<_> = (0..grid.rows())
        .map(|y| (line(grid.row(y).unwrap()), grid.is_line_wrapped(y)))
        .collect();
    let image = |g: &crate::graphics::TerminalGraphic| {
        (
            g.kitty_placement_id,
            g.position,
            g.scroll_offset_rows,
            g.scrollback_row,
        )
    };
    let placed: Vec<_> = term.all_graphics().iter().map(image).collect();
    let gone: Vec<_> = term.all_scrollback_graphics().iter().map(image).collect();
    format!(
        "cursor {:?}\nhistory {history:?}\nscreen {screen:?}\nplaced {placed:?}\ngone {gone:?}\nbookmarks {:?}",
        (term.cursor.col, term.cursor.row),
        term.get_bookmarks()
            .iter()
            .map(|b| b.row)
            .collect::<Vec<_>>(),
    )
}

/// Placements of one to eight rows on several lines, one of them already cut,
/// with a child beside one and another child far below its parent.
fn crowded(margins: &str) -> Terminal {
    let mut term = Terminal::with_scrollback(20, 12, 15);
    term.set_cell_dimensions(10, 20);
    for i in 0..30 {
        term.process(format!("line {i} {}\r\n", "w".repeat(i % 3 * 9)).as_bytes());
    }
    term.process(b"\x1b_Ga=t,i=1,f=32,s=1,v=1,q=2;/wAA/w==\x1b\\");
    let put = |term: &mut Terminal, control: &str| {
        term.process(format!("\x1b_Ga=p,i=1,C=1,q=2,{control}\x1b\\").as_bytes());
    };
    for (p, (row, rows)) in [(5, 3), (1, 8), (2, 1), (3, 2), (6, 6), (12, 2)]
        .into_iter()
        .enumerate()
    {
        term.process(format!("\x1b[{row};1H").as_bytes());
        put(&mut term, &format!("p={},r={rows}", p + 1));
    }
    put(&mut term, "p=20,P=1,Q=3,H=1");
    put(&mut term, "p=21,P=1,Q=4,H=2,V=8");
    term.process(margins.as_bytes());
    term.add_bookmark(2, None);
    term.add_bookmark(-3, None);
    term
}

#[test]
fn feeding_past_an_image_matches_feeding_line_by_line() {
    // A full screen, a region at the top, one below it, the cursor under the
    // region, and left/right margins.
    for margins in [
        "\x1b[4;1H",
        "\x1b[1;5r\x1b[2;1H",
        "\x1b[1;8r\x1b[8;1H",
        "\x1b[4;9r\x1b[5;1H",
        "\x1b[2;4r\x1b[11;1H",
        "\x1b[?69h\x1b[3;15s\x1b[4;5H",
        "\x1b[20h\x1b[1;6r\x1b[3;7H",
    ] {
        for feeds in [1, 2, 5, 9, 13, 40, 1024, 5000] {
            let mut fed = crowded(margins);
            let mut batched = crowded(margins);
            for _ in 0..feeds.min(crate::graphics::MAX_PLACEMENT_LINE_FEEDS) {
                fed.write_char('\n');
            }
            fed.write_char('\r');
            batched.advance_past_image(feeds);
            assert_eq!(state(&batched), state(&fed), "{margins:?} {feeds}");
        }
    }
}

#[test]
fn a_tall_image_adjusts_the_other_placements_once() {
    let feed = |others: usize| {
        let mut term = Terminal::with_scrollback(80, 24, 1000);
        term.process(b"\x1b_Ga=t,i=1,f=32,s=1,v=1,q=2;/wAA/w==\x1b\\\x1b[24;1H");
        for p in 1..=others {
            term.process(format!("\x1b_Ga=p,i=1,p={p},C=1,q=2\x1b\\").as_bytes());
        }
        term.process(b"\x1b[1;5r");
        let tall = b"\x1b[H\x1b_Ga=p,i=1,p=9999,r=9999,q=2\x1b\\".repeat(40);
        let start = std::time::Instant::now();
        term.process(&tall);
        start.elapsed()
    };
    // The two are sampled in turn, so that host load reaches both.
    let (mut alone, mut crowded) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..3 {
        alone = alone.min(feed(0));
        crowded = crowded.min(feed(990));
    }
    let limit = alone * 5 + std::time::Duration::from_millis(500);
    assert!(
        crowded < limit,
        "{crowded:?} with 990 others, {alone:?} alone"
    );
}

/// The cells an iTerm2 image of `px` pixels takes on a 100x40 screen with
/// cells of 1x2 pixels, asked for with `size`.
fn requested_cells(px: (u32, u32), size: &str) -> (Option<u32>, Option<u32>) {
    let mut term = Terminal::with_scrollback(100, 40, 100);
    term.set_cell_dimensions(1, 2);
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(px.0, px.1, image::Rgba([0, 255, 0, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    term.process(format!("\x1b]1337;File=inline=1;{size}:{data}\x07").as_bytes());
    let placement = &term.all_graphics()[0].placement;
    (placement.columns, placement.rows)
}

/// r7-graphics-04: rounding up means the exact size, not one a float error
/// has pushed past a cell.
#[test]
fn a_fitted_box_rounds_up_the_exact_size() {
    let fit = |px, size: &str| requested_cells(px, size);
    assert_eq!(fit((105, 315), "width=2;height=30"), (Some(2), Some(3)));
    assert_eq!(fit((150, 300), "width=21;height=30"), (Some(21), Some(21)));
    // The height binds.
    assert_eq!(fit((315, 210), "width=90;height=1"), (Some(3), Some(1)));
    assert_eq!(
        fit((300, 150), "width=90;height=21px"),
        (Some(42), Some(11))
    );
    assert_eq!(fit((20, 20), "width=7%").0, Some(7));
    assert_eq!(
        fit((105, 315), "width=2;height=30;preserveAspectRatio=0"),
        (Some(2), Some(30))
    );
}
