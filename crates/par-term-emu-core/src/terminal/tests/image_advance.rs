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
