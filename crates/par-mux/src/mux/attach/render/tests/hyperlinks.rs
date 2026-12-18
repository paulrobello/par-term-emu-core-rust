//! OSC 8 hyperlinks through the attach composite: a pane's labeled link
//! survives the frame encoding, so a downstream terminal can resolve it.

use super::*;
use par_term_emu_core::terminal::Terminal;

/// Feed `frame` bytes to a fresh host terminal of the renderer's size.
fn host_of(frame: &str, cols: usize, rows: usize) -> Terminal {
    let mut host = Terminal::new(cols, rows);
    host.process(frame.as_bytes());
    host
}

/// The URI the host holds at `(col, row)`, if any.
fn link_at(host: &Terminal, col: usize, row: usize) -> Option<String> {
    let id = host
        .active_grid()
        .get(col, row)?
        .flags()
        .hyperlink_id?
        .get();
    host.get_hyperlink_url(id)
}

fn encoded(renderer: &mut PaneRenderer) -> String {
    let diff = renderer.render_frame();
    let borders = renderer.frame_borders(&diff);
    let links = renderer.frame_links(&diff);
    super::super::cell_borders::encode_frame(&diff, &borders, &links)
}

/// A labeled link (text differs from the URI) reaches the host terminal
/// with its URI on exactly the label's cells.
#[test]
fn labeled_link_reaches_the_host_on_its_label_cells() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(
        1,
        b"\x1b[1;1Hgo \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ now",
    );
    let frame = encoded(&mut renderer);
    let host = host_of(&frame, 80, 24);
    let uri = "https://example.com/docs";
    assert_eq!(link_at(&host, 2, 0), None, "text before the label");
    for col in 3..11 {
        assert_eq!(link_at(&host, col, 0).as_deref(), Some(uri), "col {col}");
    }
    assert_eq!(link_at(&host, 11, 0), None, "text after the label");
    assert_eq!(frame.matches("\x1b]8;id=").count(), 1, "one open");
    assert_eq!(frame.matches("\x1b]8;;\x1b\\").count(), 1, "one close");
}

/// Two panes carrying different links never share an id: each cell's
/// URI is its own pane's.
#[test]
fn links_of_two_panes_stay_distinct() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(
        1,
        b"\x1b[1;1H\x1b]8;;https://one.example\x1b\\AA\x1b]8;;\x1b\\",
    );
    renderer.feed_output(
        2,
        b"\x1b[1;1H\x1b]8;;https://two.example\x1b\\BB\x1b]8;;\x1b\\",
    );
    let host = host_of(&encoded(&mut renderer), 80, 24);
    assert_eq!(link_at(&host, 0, 0).as_deref(), Some("https://one.example"));
    let right = (0..80)
        .find(|col| link_at(&host, *col, 0).as_deref() == Some("https://two.example"))
        .expect("pane 2's link is on the host");
    assert!(right >= 40, "pane 2 paints in the right half: {right}");
}

/// A link-only change (same glyphs, link added) is a diff change, and
/// removing it again re-emits the cells unlinked.
#[test]
fn a_link_only_change_re_emits_the_cells() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(1, b"\x1b[1;1Hlabel");
    let first = renderer.render_frame();
    assert!(!first.is_empty());
    renderer.feed_output(
        1,
        b"\x1b[1;1H\x1b]8;;https://x.example\x1b\\label\x1b]8;;\x1b\\",
    );
    let linked = renderer.render_frame();
    assert_eq!(linked.len(), 5, "the five linked cells re-emit");
    assert_eq!(renderer.frame_links(&linked).len(), 5);
    renderer.feed_output(1, b"\x1b[1;1Hlabel");
    let unlinked = renderer.render_frame();
    assert_eq!(unlinked.len(), 5, "unlinking re-emits too");
    assert!(renderer.frame_links(&unlinked).is_empty());
    assert!(renderer.render_frame().is_empty(), "quiet afterwards");
}

/// A URI carrying a C1 control character is painted unlinked: nothing in it
/// can end the OSC early.
#[test]
fn a_uri_with_a_control_character_is_not_emitted() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(
        1,
        "\x1b[1;1H\x1b]8;;https://x.example/\u{9c}y\x1b\\label\x1b]8;;\x1b\\".as_bytes(),
    );
    let frame = encoded(&mut renderer);
    assert!(!frame.contains("\x1b]8;id="), "{frame:?}");
    assert!(frame.contains("label"));
}

/// A link already on screen when the client attaches (a replay seed, not
/// live `%output`) reaches the host terminal clickable: the seed is the
/// daemon pane's `export_screen_restore_sequence`, the body a
/// `refresh-client` reply carries.
#[test]
fn a_link_in_the_replay_seed_reaches_the_host() {
    let mut pane = Terminal::new(40, 24);
    pane.process(b"\x1b[1;1Hgo \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ now");
    let seed = pane.export_screen_restore_sequence();
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(1, seed.as_bytes());
    let host = host_of(&encoded(&mut renderer), 80, 24);
    for col in 3..11 {
        assert_eq!(
            link_at(&host, col, 0).as_deref(),
            Some("https://example.com/docs"),
            "col {col}"
        );
    }
    assert_eq!(link_at(&host, 2, 0), None);
    assert_eq!(link_at(&host, 11, 0), None);
}
