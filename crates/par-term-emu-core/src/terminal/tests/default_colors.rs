//! A pen or cell that means "default" follows a later change of the default.

use crate::color::{Color, NamedColor};
use crate::terminal::Terminal;

const OLD: (u8, u8, u8) = (0, 0, 0);
const NEW: (u8, u8, u8) = (0x14, 0x19, 0x1e);
const DEFAULT_BG: Color = Color::Named(NamedColor::Black);
const DEFAULT_FG: Color = Color::Named(NamedColor::White);

fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

/// A terminal whose host configured `OLD` as both defaults' starting point.
fn hosted() -> Terminal {
    let mut term = Terminal::new(10, 4);
    term.set_default_bg(rgb(OLD));
    term.set_default_fg(rgb((0xff, 0xff, 0xff)));
    term
}

fn raw_bg(term: &Terminal, col: usize, row: usize) -> Color {
    term.active_grid().get(col, row).unwrap().bg()
}

fn shown_bg(term: &Terminal, col: usize, row: usize) -> (u8, u8, u8) {
    term.resolve_cell_colors(term.active_grid().get(col, row).unwrap())
        .bg
}

fn assert_all_default(term: &Terminal, label: &str) {
    for row in 0..4 {
        for col in 0..10 {
            assert_eq!(raw_bg(term, col, row), DEFAULT_BG, "{label} {col},{row}");
            assert_eq!(shown_bg(term, col, row), NEW, "{label} {col},{row}");
        }
    }
}

#[test]
fn a_pen_reset_before_the_change_erases_and_scrolls_with_the_new_default() {
    for (label, op) in [
        ("EL", "\x1b[1;1H\x1b[2K"),
        ("ED", "\x1b[2J"),
        ("scroll up", "\x1b[4;1H\n\n\n\n"),
        ("scroll down", "\x1b[4T"),
        ("IL", "\x1b[1;1H\x1b[4L"),
        ("DL", "\x1b[1;1H\x1b[4M"),
        ("ICH", "\x1b[1;1H\x1b[10@"),
        ("DCH", "\x1b[1;1H\x1b[10P"),
        ("ECH", "\x1b[1;1H\x1b[10X"),
    ] {
        for reset in ["\x1b[0m", "\x1b[39;49m", "\x1b#8"] {
            let mut term = hosted();
            term.process(reset.as_bytes());
            term.set_default_bg(rgb(NEW));
            term.process(op.as_bytes());
            // The operation blanks at least this cell of the first or last row.
            let row = if label == "scroll up" { 3 } else { 0 };
            assert_eq!(raw_bg(&term, 0, row), DEFAULT_BG, "{label} {reset:?}");
            assert_eq!(shown_bg(&term, 0, row), NEW, "{label} {reset:?}");
        }
    }
}

#[test]
fn cells_written_and_erased_before_the_change_follow_it() {
    let mut term = hosted();
    term.process(b"\x1b[0m\x1b[2Jtext\r\n\x1b[49mmore\x1b[K");
    term.set_default_bg(rgb(NEW));
    assert_all_default(&term, "screen");
}

#[test]
fn saved_pens_on_both_screens_follow_the_change() {
    let mut term = hosted();
    term.process(b"\x1b[0m\x1b7\x1b[?47h\x1b[0m\x1b7\x1b[?47l");
    term.set_default_bg(rgb(NEW));
    term.process(b"\x1b[41m\x1b8\x1b[2J");
    assert_all_default(&term, "primary");
    term.process(b"\x1b[?47h\x1b[41m\x1b8\x1b[2J");
    assert_all_default(&term, "alternate");
}

#[test]
fn an_explicit_rgb_background_stays_across_a_default_change() {
    let mut term = hosted();
    term.process(b"\x1b[48;2;0;0;0mx");
    term.set_default_bg(rgb(NEW));
    term.process(b"y\x1b[K");
    for col in 0..10 {
        assert_eq!(raw_bg(&term, col, 0), rgb(OLD), "{col}");
        assert_eq!(shown_bg(&term, col, 0), OLD, "{col}");
    }
}

/// The other half of that rule: the row a scroll blanks while the explicit
/// colour equals the current default is default cells. An erase keeps the pen
/// as it is.
#[test]
fn an_explicit_background_equal_to_the_default_scrolls_in_default_rows() {
    let mut term = hosted();
    term.process(b"\x1b[48;2;0;0;0mx\x1b[K\x1b[4;1H\n");
    term.set_default_bg(rgb(NEW));
    assert_eq!(raw_bg(&term, 0, 3), DEFAULT_BG, "scrolled in");
    term.process(b"\x1b[2K");
    term.set_default_bg(rgb((9, 9, 9)));
    assert_eq!(raw_bg(&term, 0, 3), rgb(OLD), "erased");
}

#[test]
fn a_default_foreground_follows_a_change() {
    let mut term = hosted();
    term.process(b"\x1b[0ma\x1b7\x1b[39mb");
    term.set_default_fg(rgb((1, 2, 3)));
    term.process(b"c\x1b[31m\x1b8d");
    for col in 0..3 {
        let cell = term.active_grid().get(col, 0).unwrap();
        assert_eq!(cell.fg(), DEFAULT_FG, "{col}");
        assert_eq!(term.resolve_cell_colors(cell).fg, (1, 2, 3), "{col}");
    }
}

/// A program's OSC 11 is a change of the default too. A default cell follows
/// it, and a pen reset under it holds its value and follows the next change.
/// Cells already written with that value keep it.
#[test]
fn a_programs_own_default_moves_the_pens_and_leaves_its_cells() {
    for (label, change) in [
        ("OSC 11", "\x1b]11;#202020\x07"),
        ("OSC 111", "\x1b]111\x07"),
        ("XTPOPCOLORS", "\x1b[#Q"),
    ] {
        let mut term = hosted();
        term.process(b"a\x1b[#P\x1b]11;#101010\x07\x1b[0mb\x1b7");
        term.process(change.as_bytes());
        let now = term.default_bg().to_rgb();
        assert_eq!(shown_bg(&term, 0, 0), now, "{label}: the default cell");
        assert_eq!(raw_bg(&term, 1, 0), rgb((0x10, 0x10, 0x10)), "{label}");
        term.process(b"\x1b[2;1H\x1b[2K\x1b[41m\x1b8\x1b[3;1H\x1b[2K");
        assert_eq!(shown_bg(&term, 0, 1), now, "{label}: the live pen");
        assert_eq!(shown_bg(&term, 0, 2), now, "{label}: the saved pen");
    }
    // The host's change replaces the program's, pens included.
    let mut term = hosted();
    term.process(b"\x1b]11;#101010\x07\x1b[0m");
    term.set_default_bg(rgb(NEW));
    term.process(b"\x1b[2J");
    assert_all_default(&term, "host over program");
}

/// An embedder that configures no default reads a program's colour as the
/// cell's own value.
#[test]
fn an_unconfigured_terminal_stores_a_programs_default_by_value() {
    let mut term = Terminal::new(10, 4);
    term.process(b"\x1b]11;#101010\x07\x1b[0ma\x1b[49mb");
    assert_eq!(raw_bg(&term, 0, 0), rgb((0x10, 0x10, 0x10)));
    assert_eq!(raw_bg(&term, 1, 0), rgb((0x10, 0x10, 0x10)));
}

/// r5-new-code-08: a program's colour stays the program's, also when it
/// equals the host's.
#[test]
fn a_programs_default_equal_to_the_hosts_survives_a_host_change() {
    let mut term = hosted();
    term.process(b"\x1b]10;#ffffff\x07\x1b]11;#000000\x07");
    let set = "\x1b]10;#ffffff\x07\x1b]11;#000000\x07";
    assert_eq!(term.program_color_sequences(), set, "equal to the host's");
    term.set_host_default_colors(Some(rgb((1, 2, 3))), Some(rgb(NEW)));
    assert_eq!(term.default_fg(), rgb((0xff, 0xff, 0xff)));
    assert_eq!(term.default_bg(), rgb(OLD));
    assert_eq!(term.program_color_sequences(), set);
    term.process(b"\x1b]110\x07\x1b]111\x07");
    assert_eq!(term.default_fg(), rgb((1, 2, 3)));
    assert_eq!(term.default_bg(), rgb(NEW));
    assert_eq!(term.program_color_sequences(), "");
    // Back under the host, a change applies again.
    term.set_host_default_colors(None, Some(rgb((9, 9, 9))));
    assert_eq!(term.default_bg(), rgb((9, 9, 9)));
}

#[test]
fn colours_only_the_host_set_are_not_the_programs() {
    let mut term = hosted();
    term.set_cursor_color(rgb((4, 5, 6)));
    term.set_host_default_colors(Some(rgb((1, 2, 3))), Some(rgb(NEW)));
    assert_eq!(term.program_color_sequences(), "");
    // An embedder's setter takes the colour back from the program.
    term.process(b"\x1b]10;#101010\x07\x1b]11;#202020\x07\x1b]12;#303030\x07");
    term.set_default_fg(rgb((1, 1, 1)));
    term.set_default_bg(rgb((2, 2, 2)));
    term.set_cursor_color(rgb((3, 3, 3)));
    assert_eq!(term.program_color_sequences(), "");
    term.process(b"\x1b]12;#030303\x07");
    assert_eq!(term.program_color_sequences(), "\x1b]12;#030303\x07");
    term.process(b"\x1b]112\x07");
    assert_eq!(term.program_color_sequences(), "");
}

#[test]
fn a_reset_keeps_a_programs_default_as_the_programs() {
    let mut term = hosted();
    term.process(b"\x1b]11;#000000\x07\x1bc");
    assert_eq!(term.program_color_sequences(), "\x1b]11;#000000\x07");
}

#[test]
fn xtpopcolors_restores_which_defaults_are_the_programs() {
    let mut term = hosted();
    term.process(b"\x1b]11;#000000\x07\x1b[#P\x1b]111\x07\x1b]10;#101010\x07\x1b[#Q");
    assert_eq!(term.program_color_sequences(), "\x1b]11;#000000\x07");
    term.set_host_default_colors(Some(rgb((1, 2, 3))), Some(rgb(NEW)));
    assert_eq!(term.default_fg(), rgb((1, 2, 3)), "popped to the host's");
    assert_eq!(term.default_bg(), rgb(OLD), "popped to the program's");
}

#[test]
fn the_saved_titles_and_palettes_are_built_again_on_a_reset_terminal() {
    let mut source = hosted();
    assert_eq!(source.saved_state_sequences(), "");
    source.process(b"\x1b]2;one\x07\x1b[22t\x1b]2;two\x07\x1b[22t\x1b]2;now\x07");
    source.process(b"\x1b]4;1;#010101\x07\x1b]11;#000000\x07\x1b[#P");
    source.process(b"\x1b]104\x07\x1b]111\x07\x1b]10;#020202\x07\x1b]4;200;#030303\x07\x1b[#P");
    source.process(b"\x1b]110\x07\x1b]12;#040404\x07");
    let mut copy = hosted();
    copy.process(source.saved_state_sequences().as_bytes());
    assert_eq!(copy.program_color_sequences(), "", "the current colours");
    copy.process(format!("\x1b]2;now\x07{}", source.program_color_sequences()).as_bytes());
    assert_eq!(copy.saved_state_sequences(), source.saved_state_sequences());
    for pop in ["", "\x1b[#Q\x1b[23t", "\x1b[#Q\x1b[23t"] {
        source.process(pop.as_bytes());
        copy.process(pop.as_bytes());
        assert_eq!(copy.title(), source.title(), "{pop:?}");
        assert_eq!(
            copy.program_color_sequences(),
            source.program_color_sequences(),
            "{pop:?}"
        );
    }
    assert_eq!(copy.title(), "one");
    assert_eq!(copy.saved_state_sequences(), "");
}

#[test]
fn the_configured_colors_are_the_hosts_alone() {
    let mut term = Terminal::new(10, 4);
    term.process(b"\x1b]10;#111111\x07\x1b]11;#222222\x07\x1b]4;3;#333333\x07");
    assert_eq!(term.configured_colors(), None);

    term.set_ansi_palette_color(3, rgb(NEW)).expect("index");
    let (fg, bg, palette) = term.configured_colors().expect("a palette entry");
    assert_eq!((fg, bg), (DEFAULT_FG.to_rgb(), DEFAULT_BG.to_rgb()));
    assert_eq!(palette[3], NEW);

    let term = hosted();
    let (fg, bg, _) = term.configured_colors().expect("defaults");
    assert_eq!((fg, bg), ((0xff, 0xff, 0xff), OLD));
}
