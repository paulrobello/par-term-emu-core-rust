//! What an embedder that sets its own default colours reads, through the
//! public API alone.

use par_term_emu_core::color::{Color, NamedColor};
use par_term_emu_core::terminal::Terminal;

type Rgb = (u8, u8, u8);

// None of these is palette entry 7 or 0, or a built-in default.
const FG_1: Rgb = (10, 20, 30);
const BG_1: Rgb = (40, 50, 60);
const FG_2: Rgb = (70, 80, 90);
const BG_2: Rgb = (100, 110, 120);

fn configure(term: &mut Terminal, fg: Rgb, bg: Rgb) {
    term.set_default_fg(Color::Rgb(fg.0, fg.1, fg.2));
    term.set_default_bg(Color::Rgb(bg.0, bg.1, bg.2));
}

fn embedder() -> Terminal {
    let mut term = Terminal::new(10, 3);
    configure(&mut term, FG_1, BG_1);
    term
}

fn osc_colors(term: &mut Terminal) -> String {
    term.process(b"\x1b]10;?\x07\x1b]11;?\x07");
    String::from_utf8(term.drain_responses()).unwrap()
}

fn reply(command: u8, (r, g, b): Rgb) -> String {
    let wide = |v: u8| u16::from(v) * 257;
    format!(
        "\x1b]{command};rgb:{:04x}/{:04x}/{:04x}\x1b\\",
        wide(r),
        wide(g),
        wide(b)
    )
}

fn assert_reads(term: &Terminal, col: usize, fg: Rgb, bg: Rgb) {
    let cell = term.active_grid().get(col, 0).unwrap();
    assert_eq!(cell.fg(), Color::Named(NamedColor::White), "{col}");
    assert_eq!(cell.bg(), Color::Named(NamedColor::Black), "{col}");
    let shown = term.resolve_cell_colors(cell);
    assert_eq!((shown.fg, shown.bg), (fg, bg), "{col}");
    assert!(shown.default_fg && shown.default_bg, "{col}");
}

#[test]
fn queries_answer_the_embedders_colors_exactly() {
    let mut term = embedder();
    assert_eq!(osc_colors(&mut term), reply(10, FG_1) + &reply(11, BG_1));
    configure(&mut term, FG_2, BG_2);
    assert_eq!(osc_colors(&mut term), reply(10, FG_2) + &reply(11, BG_2));
}

/// Unstyled, SGR 0, SGR 39/49 and erased cells alike.
#[test]
fn default_cells_follow_a_second_setting() {
    let mut term = embedder();
    term.process(b"a\x1b[0mb\x1b[39;49mc\x1b[K");
    for col in [0, 1, 2, 5] {
        assert_reads(&term, col, FG_1, BG_1);
    }
    let css = |(r, g, b): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let spelled = |html: &str, c: Rgb| {
        let rgb = format!("rgb({}, {}, {})", c.0, c.1, c.2);
        html.contains(&css(c)) || html.contains(&rgb)
    };
    let before = term.export_html(true);
    assert!(spelled(&before, FG_1) && spelled(&before, BG_1), "{before}");
    configure(&mut term, FG_2, BG_2);
    for col in [0, 1, 2, 5] {
        assert_reads(&term, col, FG_2, BG_2);
    }
    let after = term.export_html(true);
    assert!(spelled(&after, FG_2) && spelled(&after, BG_2), "{after}");
    assert!(!spelled(&after, FG_1) && !spelled(&after, BG_1), "{after}");
}

/// The default colours render exactly as the same colours spelled out.
#[cfg(feature = "screenshot")]
#[test]
fn a_screenshot_follows_a_second_setting() {
    use par_term_emu_core::screenshot::{render_terminal, ScreenshotConfig};
    let render = |term: &Terminal| {
        let config = ScreenshotConfig {
            render_cursor: false,
            ..Default::default()
        };
        render_terminal(term, config, 0).unwrap()
    };
    let mut term = embedder();
    term.process("\x1b[0mA\u{2588}".as_bytes());
    for (fg, bg) in [(FG_1, BG_1), (FG_2, BG_2)] {
        configure(&mut term, fg, bg);
        let mut spelled = Terminal::new(10, 3);
        configure(&mut spelled, fg, bg);
        let (r, g, b) = fg;
        spelled.process(format!("\x1b[38;2;{r};{g};{b}mA\u{2588}").as_bytes());
        let png = render(&term);
        assert_eq!(png, render(&spelled), "{fg:?}");
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        let blank = image.get_pixel(image.width() / 2, image.height() - 2);
        assert_eq!((blank[0], blank[1], blank[2]), bg);
    }
}

/// A program's OSC 10/11 is stored by value, and OSC 110/111 bring the
/// embedder's colours back for the reply, the pen and new cells.
#[test]
fn a_reset_restores_the_embedders_colors() {
    let mut term = embedder();
    term.process(b"\x1b]10;#010203\x07\x1b]11;#040506\x07\x1b[0ma");
    let cell = term.active_grid().get(0, 0).unwrap();
    assert_eq!(cell.fg(), Color::Rgb(1, 2, 3));
    assert_eq!(cell.bg(), Color::Rgb(4, 5, 6));
    assert_eq!(
        osc_colors(&mut term),
        reply(10, (1, 2, 3)) + &reply(11, (4, 5, 6))
    );
    term.process(b"\x1b]110\x07\x1b]111\x07");
    assert_eq!(osc_colors(&mut term), reply(10, FG_1) + &reply(11, BG_1));
    term.process(b"b\x1b[K");
    assert_reads(&term, 1, FG_1, BG_1);
    assert_reads(&term, 4, FG_1, BG_1);
    // The cell the program wrote keeps its own colours.
    let cell = term.active_grid().get(0, 0).unwrap();
    assert_eq!(cell.bg(), Color::Rgb(4, 5, 6));
}

#[test]
fn sgr_37_and_40_share_the_default_marker() {
    let mut term = embedder();
    term.process(b"\x1b[37;40ma");
    assert_reads(&term, 0, FG_1, BG_1);
}
