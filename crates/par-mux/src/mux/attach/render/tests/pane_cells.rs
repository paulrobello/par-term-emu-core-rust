//! How a pane's cells reach the host: the colours its program set (OSC 4,
//! 10, 11), its underlines, and the two halves of a wide character.

use crate::mux::popup::CellRect;
use super::super::popup::PopupView;
use super::*;
use ratatui::style::Color as RtColor;

const TEXT: RtColor = RtColor::Rgb(200, 200, 200);
const BG: RtColor = RtColor::Rgb(10, 10, 10);

fn one_pane() -> PaneRenderer {
    let mut renderer = PaneRenderer::new(20, 8, Glyphs::Unicode);
    renderer.apply_layout(vec![PaneRect {
        pane: 1,
        x: 0,
        y: 0,
        width: 20,
        height: 6,
    }]);
    renderer
}

/// A renderer whose popup mirrors `bytes`; cell (0, 0) of the mirror is
/// frame cell (3, 2).
fn popup_with(bytes: &[u8]) -> PaneRenderer {
    let mut renderer = one_pane();
    let mut emulator = PaneEmulator::new(8, 2);
    emulator.feed(bytes);
    renderer.set_popup(Some(PopupView {
        outer: CellRect {
            x: 2,
            y: 1,
            width: 10,
            height: 4,
        },
        title: "p".to_string(),
        emulator: Some(emulator),
        pane: Some(9),
    }));
    renderer
}

fn colors(renderer: &PaneRenderer, x: u16, y: u16) -> (RtColor, RtColor) {
    let cell = &renderer.frames.buffer[(x, y)];
    (cell.fg, cell.bg)
}

/// r4-attach-05: a pane's program colours are painted; OSC 104, 110 and
/// 111 give the theme back.
#[test]
fn program_colours_paint_and_reset_to_the_theme() {
    let mut renderer = one_pane();
    renderer.set_text(Some(TEXT));
    renderer.set_background(Some(BG));
    renderer.feed_output(1, b"d\x1b[31mr\x1b[38;5;200mx\x1b[0;37;40mw\x1b[0m");
    renderer.feed_output(
        1,
        b"\x1b]4;1;#0000ff\x07\x1b]4;200;#010203\x07\x1b]4;0;#111111\x07\x1b]4;7;#222222\x07\x1b]10;#00ff00\x07\x1b]11;#300000\x07",
    );
    renderer.render_frame();
    let (fg, bg) = (RtColor::Rgb(0, 255, 0), RtColor::Rgb(48, 0, 0));
    assert_eq!(colors(&renderer, 0, 0), (fg, bg), "default cell");
    assert_eq!(colors(&renderer, 1, 0).0, RtColor::Rgb(0, 0, 255), "SGR 31");
    assert_eq!(colors(&renderer, 2, 0).0, RtColor::Rgb(1, 2, 3), "entry 200");
    assert_eq!(colors(&renderer, 3, 0), (fg, bg), "a marker is no entry");
    assert_eq!(colors(&renderer, 10, 3), (fg, bg), "a blank cell");

    renderer.feed_output(1, b"\x1b]104\x07\x1b]110\x07\x1b]111\x07");
    renderer.render_frame();
    assert_eq!(colors(&renderer, 0, 0), (TEXT, BG));
    assert_eq!(colors(&renderer, 1, 0).0, RtColor::Indexed(1));
    assert_eq!(colors(&renderer, 2, 0).0, RtColor::Indexed(200));
}

/// r4-attach-05: the popup paints its mirror's colours the same way.
#[test]
fn the_popup_paints_program_colours() {
    let mut renderer = popup_with(
        b"d\x1b[31mr\x1b[0m\x1b]4;1;#0000ff\x07\x1b]10;#00ff00\x07\x1b]11;#300000\x07",
    );
    renderer.set_text(Some(TEXT));
    renderer.set_background(Some(BG));
    renderer.render_frame();
    let (fg, bg) = (RtColor::Rgb(0, 255, 0), RtColor::Rgb(48, 0, 0));
    assert_eq!(colors(&renderer, 3, 2), (fg, bg));
    assert_eq!(colors(&renderer, 4, 2).0, RtColor::Rgb(0, 0, 255));
    assert_eq!(colors(&renderer, 2, 1).1, BG, "the box keeps the theme");
}

/// r4-attach-05: a replay's colours reach the mirror, an empty token
/// clears them, and a reply without one (an older daemon) keeps them.
#[test]
fn a_replay_applies_the_named_colours_or_keeps_the_old() {
    let mut emulator = PaneEmulator::new(20, 4);
    emulator.feed(b"\x1b]11;#300000\x07");
    let red = emulator.terminal().default_bg();
    emulator.replay(b"text");
    assert_eq!(emulator.terminal().default_bg(), red, "no token");
    emulator.set_replay_colors(Some("\x1b]4;200;#010203\x07".to_string()));
    emulator.replay(b"text");
    let entry = emulator.terminal().program_palette().get(&200).copied();
    assert_eq!(entry, Some((1, 2, 3)));
    assert_ne!(emulator.terminal().default_bg(), red);
    emulator.set_replay_colors(Some(String::new()));
    emulator.replay(b"text");
    assert!(emulator.terminal().program_palette().is_empty());
}
