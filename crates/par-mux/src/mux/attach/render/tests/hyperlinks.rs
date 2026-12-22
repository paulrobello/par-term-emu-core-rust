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

/// A session on a two-pane layout, its frames fed to one host terminal.
fn relay_session() -> (WindowSession, Terminal) {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    (session, Terminal::new(80, 24))
}

fn paint_onto(session: &mut WindowSession, host: &mut Terminal) {
    host.process(encoded(&mut session.renderer).as_bytes());
}

fn reload(session: &mut WindowSession, client: &str) {
    let file = toml::from_str(&format!("[client]\n{client}")).expect("config parses");
    session.apply_client_file(&file, "reloaded");
}

/// `pane-hyperlinks = false` on reload takes the links already on the host
/// off it, spaces inside a label included, and `true` brings them back.
#[test]
fn hyperlinks_off_clears_the_links_on_the_host() {
    let (mut session, mut host) = relay_session();
    session.renderer.feed_output(
        1,
        b"\x1b[1;1H\x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\",
    );
    paint_onto(&mut session, &mut host);
    assert!(link_at(&host, 0, 0).is_some(), "linked by default");

    reload(&mut session, "pane-hyperlinks = false\n");
    paint_onto(&mut session, &mut host);
    for col in 0..8 {
        assert_eq!(link_at(&host, col, 0), None, "col {col}");
    }

    reload(&mut session, "pane-hyperlinks = true\n");
    paint_onto(&mut session, &mut host);
    assert!(link_at(&host, 0, 0).is_some(), "linked again");
}

/// `pane-clipboard = false` keeps a pane's OSC 52 write off the host, and
/// turning it back on does not replay the write made while it was off.
#[test]
fn pane_clipboard_off_keeps_pane_writes_off_the_host() {
    let (mut session, _host) = relay_session();
    let relayed =
        |session: &WindowSession| session.notify.outbox.windows(7).any(|w| w == b"\x1b]52;c;");
    reload(&mut session, "pane-clipboard = false\n");
    session.renderer.focus(1);
    session.renderer.feed_output(1, b"\x1b]52;c;aGVsbG8=\x07");
    session.bridge_pane_clipboard();
    assert!(!relayed(&session), "off");

    reload(&mut session, "pane-clipboard = true\n");
    session.bridge_pane_clipboard();
    assert!(!relayed(&session), "the held write stays held");
    session.renderer.feed_output(1, b"\x1b]52;c;d29ybGQ=\x07");
    session.bridge_pane_clipboard();
    assert!(relayed(&session), "a later write goes through");
}

/// Both relays have a settings-dialog row on the general tab that writes
/// the key and applies it live.
#[test]
fn both_relays_toggle_from_the_settings_dialog() {
    let (_rx, mut conn, mut session) = two_pane_session("relay-rows", FakeScript::default());
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    for (key, label) in [
        ("pane-clipboard", "pane clipboard"),
        ("pane-hyperlinks", "pane hyperlinks"),
    ] {
        session.enter_settings();
        session.route_stdin_bytes(&mut conn, b"\t\t");
        let mut shown = false;
        for _ in 0..30 {
            let Modal::Settings(state) = &session.modals.current else {
                panic!("dialog open");
            };
            let row = state.selected;
            if overlay_text(&session)
                .iter()
                .any(|r| r.contains(label) && r.contains('▸'))
            {
                shown = true;
            }
            if shown {
                break;
            }
            session.route_stdin_bytes(&mut conn, b"j");
            let Modal::Settings(state) = &session.modals.current else {
                panic!("dialog open");
            };
            assert_ne!(state.selected, row, "no {label} row");
        }
        assert!(shown, "no {label} row");
        session.route_stdin_bytes(&mut conn, b"\r");
        settle(&mut session, &mut conn);
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains(&format!("{key} = false")), "{written}");
        session.modals.close();
    }
    assert!(!session.relay_clipboard);
    assert!(!session.renderer.relays_links());
}

/// A replay builds a fresh terminal whose link ids start over, so an equal
/// id on an unchanged glyph can name another link: the cells re-emit.
#[test]
fn a_replay_that_changes_only_a_link_target_re_emits_the_cells() {
    let link = |uri: &str| format!("\x1b[1;1H\x1b]8;;{uri}\x1b\\go\x1b]8;;\x1b\\").into_bytes();
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(1, &link("https://one.example"));
    let first = encoded(&mut renderer);
    assert!(first.contains("https://one.example"));
    renderer.feed_replay(1, &link("https://two.example"));
    let second = encoded(&mut renderer);
    assert!(second.contains("https://two.example"), "{second:?}");
}
