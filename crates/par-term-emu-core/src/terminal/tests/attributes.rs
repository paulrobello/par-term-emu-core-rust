// Character attributes and SGR tests
use crate::color::{Color, NamedColor};
use crate::terminal::*;

#[test]
fn test_256_color() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[38;5;196mRed");

    let cell = term.grid().get(0, 0).unwrap();
    assert_eq!(cell.fg(), Color::from_ansi_code(196));
}

#[test]
fn test_sgr_reset() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[1;31;42mTest");
    term.process(b"\x1b[0m");

    assert_eq!(term.attrs.fg, Color::Named(NamedColor::White));
    assert_eq!(term.attrs.bg, Color::Named(NamedColor::Black));
    assert!(!term.attrs.flags.bold());
}

#[test]
fn test_multiple_sgr_attributes() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[1;3;4;9mTest");

    assert!(term.attrs.flags.bold());
    assert!(term.attrs.flags.italic());
    assert!(term.attrs.flags.underline());
    assert!(term.attrs.flags.strikethrough());
}

#[test]
fn test_underline_style_straight() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4mTest");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Straight);
}

#[test]
fn test_underline_style_double() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4:2mDouble");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Double);
}

#[test]
fn test_sgr_21_is_a_double_underline() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[21mA\x1b[24mB");
    let grid = term.active_grid();
    let cell = grid.get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Double);
    let cell = grid.get(1, 0).unwrap();
    assert!(!cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::None);
}

#[test]
fn test_underline_color_semicolon_form() {
    let mut term = Terminal::new(80, 24);
    // `58;5;7` and `58;2;r;g;b`: the arguments belong to 58, they are not
    // SGR 5 (blink), 7 (reverse), 2 (dim) or 0 (reset).
    term.process(b"\x1b[4;58;5;7mA\x1b[0;4;58;2;255;0;0mB\x1b[0;4;58:5:1mC");
    let grid = term.active_grid();

    let cell = grid.get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.underline_color(), Some(Color::from_ansi_code(7)));
    assert!(!cell.flags.blink() && !cell.flags.reverse());

    let cell = grid.get(1, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.underline_color(), Some(Color::Rgb(255, 0, 0)));
    assert!(!cell.flags.dim());

    // The colon form still works.
    let cell = grid.get(2, 0).unwrap();
    assert_eq!(cell.underline_color(), Some(Color::from_ansi_code(1)));
}

#[test]
fn test_colon_truecolor_with_and_without_the_color_space() {
    let mut term = Terminal::new(80, 24);
    // ITU T.416: `38:2:<color space>:r:g:b`, the color space usually empty.
    term.process(b"\x1b[38:2::10:20:30;48:2::40:50:60;4;58:2::70:80:90mA");
    // Without the color-space slot the components follow the 2 directly.
    term.process(b"\x1b[0;38:2:11:21:31;4;58:2:71:81:91mB");
    let grid = term.active_grid();

    let cell = grid.get(0, 0).unwrap();
    assert_eq!(cell.fg(), Color::Rgb(10, 20, 30));
    assert_eq!(cell.bg(), Color::Rgb(40, 50, 60));
    assert_eq!(cell.underline_color(), Some(Color::Rgb(70, 80, 90)));

    let cell = grid.get(1, 0).unwrap();
    assert_eq!(cell.fg(), Color::Rgb(11, 21, 31));
    assert_eq!(cell.underline_color(), Some(Color::Rgb(71, 81, 91)));
}

#[test]
fn test_underline_style_curly() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4:3mError");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Curly);
}

#[test]
fn test_underline_style_dotted() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4:4mDotted");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Dotted);
}

#[test]
fn test_underline_style_dashed() {
    use crate::cell::UnderlineStyle;
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[4:5mDashed");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert!(cell.flags.underline());
    assert_eq!(cell.flags.underline_style, UnderlineStyle::Dashed);
}

fn first_row(input: &str) -> Vec<String> {
    let mut term = Terminal::new(8, 3);
    term.process(input.as_bytes());
    (0..8)
        .map(|col| term.active_grid().get(col, 0).unwrap().get_grapheme())
        .collect()
}

#[test]
fn a_mark_joins_the_character_in_the_last_column_without_autowrap() {
    for between in ["", "\x1b[31m", "\x1b]0;t\x07"] {
        let row = first_row(&format!("\x1b[?7labcdefge{between}\u{301}"));
        assert_eq!(row[6..], ["g", "e\u{301}"], "{between:?}");
    }
    // A wide character that ends in the last column.
    let row = first_row("\x1b[?7labcdef\u{4e00}\u{301}");
    assert_eq!(row[6], "\u{4e00}\u{301}");
    // After cursor movement the mark joins the cell before the cursor.
    let row = first_row("\x1b[?7labcdefgh\x1b[8G\u{301}");
    assert_eq!(row[6..], ["g\u{301}", "h"]);
}

#[test]
fn dec_special_graphics_covers_the_vt100_set() {
    let plain: String = ('`'..='~').collect();
    let row = |designate: &str| -> String {
        let mut term = Terminal::new(40, 1);
        term.process(format!("{designate}{plain}").as_bytes());
        (0..plain.len())
            .map(|col| term.active_grid().get(col, 0).unwrap().c)
            .collect()
    };
    assert_eq!(row("\x1b(0"), "◆▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥π≠£·");
    assert_eq!(row("\x1b(B"), plain);
}

#[test]
fn a_mark_after_an_image_does_not_join_the_new_line() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut png = Vec::new();
    ::image::RgbaImage::from_pixel(2, 2, ::image::Rgba([255, 0, 0, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut png),
            ::image::ImageFormat::Png,
        )
        .unwrap();
    let images = [
        "\x1bPq\"1;1;1;6#0;2;100;0;0#0~\x1b\\".to_string(),
        format!("\x1b]1337;File=inline=1:{}\x07", STANDARD.encode(&png)),
    ];
    for image in images {
        let mut term = Terminal::new(8, 4);
        term.process(format!("\x1b[?7labcdefgh{image}").as_bytes());
        let row = term.cursor().row;
        assert_eq!(term.cursor().col, 0, "{image:?}");
        assert!(row > 0, "the image moved the cursor: {image:?}");
        term.process("\u{301}".as_bytes());
        let cell = term.active_grid().get(0, row).unwrap();
        assert_eq!(cell.get_grapheme(), " ", "{image:?}");
    }
}
