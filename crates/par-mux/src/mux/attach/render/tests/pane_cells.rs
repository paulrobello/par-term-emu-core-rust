//! How a pane's cells reach the host: the colours its program set (OSC 4,
//! 10, 11), its underlines, and the two halves of a wide character.

use super::super::popup::PopupView;
use super::*;
use crate::mux::popup::CellRect;
use ratatui::buffer::{CellDiffOption, CellWidth};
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
    assert_eq!(
        colors(&renderer, 2, 0).0,
        RtColor::Rgb(1, 2, 3),
        "entry 200"
    );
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
    let mut renderer =
        popup_with(b"d\x1b[31mr\x1b[0m\x1b]4;1;#0000ff\x07\x1b]10;#00ff00\x07\x1b]11;#300000\x07");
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

fn encoded(renderer: &mut PaneRenderer) -> String {
    let diff = renderer.render_frame();
    let borders = renderer.frame_borders(&diff);
    let links = renderer.frame_links(&diff);
    let underlines = renderer.frame_underlines(&diff);
    super::super::cell_borders::encode_underlined_frame(&diff, &borders, &links, &underlines)
}

const UNDERLINES: [(&str, &str); 7] = [
    ("\x1b[4:2m", "\x1b[4m\x1b[4:2m"),
    ("\x1b[4:3m", "\x1b[4m\x1b[4:3m"),
    ("\x1b[4:4m", "\x1b[4m\x1b[4:4m"),
    ("\x1b[4:5m", "\x1b[4m\x1b[4:5m"),
    ("\x1b[4;58;2;255;0;0m", "\x1b[4m\x1b[58:2::255:0:0m"),
    ("\x1b[4;58;5;9m", "\x1b[4m\x1b[58:5:9m"),
    ("\x1b[4:3;58;2;1;2;3m", "\x1b[4m\x1b[4:3m\x1b[58:2::1:2:3m"),
];

/// r4-attach-01: each style and colour reaches the host, and the plain cell
/// after it starts from SGR 0.
#[test]
fn underline_styles_and_colours_reach_the_host() {
    for (sgr, want) in UNDERLINES {
        let mut renderer = one_pane();
        renderer.feed_output(1, format!("{sgr}u\x1b[0mp").as_bytes());
        let out = encoded(&mut renderer);
        assert!(
            out.contains(&format!("{want}u\x1b[0m\x1b[38;5;7mp")),
            "{sgr:?}: {out:?}"
        );
        let mut popup = popup_with(format!("{sgr}u\x1b[0mp").as_bytes());
        let out = encoded(&mut popup);
        assert!(
            out.contains(&format!("{want}u\x1b[0m\x1b[38;5;7mp")),
            "popup {sgr:?}: {out:?}"
        );
    }
}

/// A plain underline is written as before; a change of only the style or
/// the colour re-emits the cell; chrome over it carries none.
#[test]
fn a_change_of_underline_alone_re_emits_the_cell() {
    let mut renderer = one_pane();
    renderer.feed_output(1, b"\x1b[4mu");
    let out = encoded(&mut renderer);
    assert!(out.contains("\x1b[4mu"), "{out:?}");
    assert!(!out.contains("4:") && !out.contains("58:"), "{out:?}");
    for (sgr, want) in [
        ("\x1b[4:3m", "\x1b[4:3mu"),
        ("\x1b[4:3;58;5;9m", "\x1b[58:5:9mu"),
        ("\x1b[4m", "\x1b[4mu"),
    ] {
        renderer.feed_output(1, format!("\x1b[0m\r{sgr}u").as_bytes());
        let out = encoded(&mut renderer);
        assert!(out.contains(want), "{sgr:?}: {out:?}");
    }
    let mut popup = popup_with(b"");
    popup.feed_output(1, b"\x1b[3;1H\x1b[4:3mcurly-under-the-popup");
    let out = encoded(&mut popup);
    assert_eq!(
        out.matches("\x1b[4:3m").count(),
        2,
        "left and right of the box: {out:?}"
    );
}

fn reversed(renderer: &PaneRenderer, x: u16) -> bool {
    renderer.frames.buffer[(x, 0)]
        .modifier
        .contains(RtModifier::REVERSED)
}

/// r4-attach-07: copy mode's cursor on either half of a wide character
/// reverses it.
#[test]
fn the_copy_cursor_shows_on_both_halves_of_a_wide_character() {
    for col in [1, 2] {
        let mut renderer = one_pane();
        renderer.feed_output(1, "a漢b".as_bytes());
        renderer.set_copy_cursor(Some((1, 0, col)));
        renderer.render_frame();
        let got: Vec<bool> = [0, 1, 3].iter().map(|x| reversed(&renderer, *x)).collect();
        assert_eq!(got, [false, true, false], "cursor on column {col}");
    }
}

/// r4-attach-07: a selection that starts or ends on a right half highlights
/// the characters it copies.
#[test]
fn a_selection_on_a_right_half_highlights_what_it_copies() {
    for (anchor, head, want) in [
        (2, 3, [false, true, true]),
        (0, 2, [true, true, false]),
        (2, 2, [false, true, false]),
    ] {
        let mut renderer = one_pane();
        renderer.feed_output(1, "a漢b".as_bytes());
        renderer.set_selection(Some(Selection::Chars {
            pane: 1,
            anchor: (0, anchor),
            head: (0, head),
        }));
        renderer.render_frame();
        let got: Vec<bool> = [0, 1, 3].iter().map(|x| reversed(&renderer, *x)).collect();
        assert_eq!(got, want, "{anchor}..{head}");
    }
}

/// The `send-keys` lines the fake daemon got, after the replies arrived.
#[cfg(unix)]
fn keys_sent(
    rx: &std::sync::mpsc::Receiver<(String, String)>,
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
) -> Vec<String> {
    session.report_focus(conn);
    // A request with a reply: every line before it has been read.
    conn.send_checked("list-sessions").expect("reply");
    drained(rx)
        .into_iter()
        .filter(|line| line.starts_with("send-keys"))
        .collect()
}

/// r4-attach-11: the host's focus and the shown pane reach a program that
/// set mode 1004, and a focus report is not input.
#[cfg(unix)]
#[test]
fn focus_reports_follow_the_host_and_the_focused_pane() {
    let (rx, mut conn, mut session) = two_pane_session("focus", FakeScript::default());
    session.renderer.focus(1);
    session.feed_pane("%1", b"\x1b[?1004h", None);
    let out = ["send-keys -t %1 -H 1b 5b 4f"];
    let into = ["send-keys -t %1 -H 1b 5b 49"];
    let none: [&str; 0] = [];
    assert_eq!(keys_sent(&rx, &mut session, &mut conn), none, "attach");

    session.route_stdin_bytes(&mut conn, b"\x1b[O");
    assert_eq!(keys_sent(&rx, &mut session, &mut conn), out);
    session.route_stdin_bytes(&mut conn, b"\x1b[I");
    assert_eq!(keys_sent(&rx, &mut session, &mut conn), into);

    session.renderer.focus(2);
    assert_eq!(
        keys_sent(&rx, &mut session, &mut conn),
        out,
        "no mode in %2"
    );
    session.renderer.focus(1);
    assert_eq!(keys_sent(&rx, &mut session, &mut conn), into);

    session.route_stdin_bytes(&mut conn, &[crate::mux::attach::C_B]);
    session.route_stdin_bytes(&mut conn, b"\x1b[I");
    assert!(session.chords.input_route.prefix_pending);
}

/// A popup stream that says nothing.
#[cfg(unix)]
fn silent_popup(
    _socket: Option<&std::path::Path>,
    _pane: &str,
) -> std::io::Result<super::super::popup::PopupLink> {
    struct Silent;
    impl super::super::popup::PopupControl for Silent {
        fn resize(&mut self, _cols: u16, _rows: u16) -> std::io::Result<()> {
            Ok(())
        }
    }
    Ok(super::super::popup::PopupLink {
        events: std::sync::mpsc::channel().1,
        control: Box::new(Silent),
    })
}

/// r4-attach-09: the prefix and its chords work in CSI u and CSI 27
/// (modifyOtherKeys) form, with and without a popup.
#[cfg(unix)]
#[test]
fn the_prefix_arrives_as_a_key_sequence() {
    const PREFIX: [&[u8]; 2] = [b"\x1b[98;5u", b"\x1b[27;5;98~"];
    const PERCENT: [&[u8]; 2] = [b"\x1b[37;2u", b"\x1b[27;2;37~"];
    for form in 0..2 {
        let (rx, mut conn, mut session) = two_pane_session("csi27", FakeScript::default());
        session.renderer.focus(1);
        assert!(!session.route_stdin_bytes(&mut conn, PREFIX[form]));
        assert!(session.chords.input_route.prefix_pending, "form {form}");
        assert!(session.route_stdin_bytes(&mut conn, b"d"), "detach {form}");

        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        session.route_stdin_bytes(&mut conn, PERCENT[form]);
        wait_recorded(&rx, "split-window");
        settle(&mut session, &mut conn);
        drained(&rx);

        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        assert_eq!(wait_recorded(&rx, "send-keys"), "send-keys -t %1 -H 02");

        let replies = std::collections::HashMap::from([
            ("new-window *".to_string(), "@7".to_string()),
            ("list-panes -t @7".to_string(), "%9 0 *".to_string()),
        ]);
        let (rx, mut conn, mut session) = two_pane_session(
            "csi27pop",
            FakeScript {
                replies,
                ..FakeScript::default()
            },
        );
        session.modals.popups = crate::mux::popup::validate(&[crate::mux::popup::PopupEntry {
            key: "t".to_string(),
            command: "top".to_string(),
            width: None,
            height: None,
            description: None,
        }])
        .expect("valid");
        session.modals.popup_opener = silent_popup;
        chord(&mut session, &mut conn, b't');
        drained(&rx);
        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        settle(&mut session, &mut conn);
        assert_eq!(wait_recorded(&rx, "send-keys"), "send-keys -t %9 -H 02");
        session.route_stdin_bytes(&mut conn, PREFIX[form]);
        assert!(session.route_stdin_bytes(&mut conn, b"d"), "popup {form}");
    }
}

/// r4-attach-09: CSI 27 reads as the CSI u key, and other keys keep their
/// encoding for the pane.
#[test]
fn a_modify_other_keys_report_is_the_csi_u_key() {
    let mut parser = crate::mux::attach::input::InputParser::default();
    let enter = parser.feed(b"\x1b[13;2u");
    assert_eq!(enter.len(), 1);
    assert_eq!(parser.feed(b"\x1b[27;2;13~"), enter);
    assert_eq!(parser.feed(b"\x1b[27;5;105~"), parser.feed(b"\x1b[105;5u"));
}

/// r4-attach-11: a pane a window or session switch takes out of the layout
/// still gets its focus-out, though its emulator is gone by then.
#[cfg(unix)]
#[test]
fn a_pane_left_by_a_layout_switch_gets_its_focus_out() {
    let out: &[&str] = &["send-keys -t %1 -H 1b 5b 4f"];
    for (reset, want) in [(false, out), (true, &[])] {
        let (rx, mut conn, mut session) = two_pane_session("focusgone", FakeScript::default());
        session.renderer.focus(1);
        session.feed_pane("%1", b"\x1b[?1004h", None);
        assert!(keys_sent(&rx, &mut session, &mut conn).is_empty(), "attach");
        if reset {
            session.feed_pane("%1", b"\x1b[?1004l", None);
            assert!(keys_sent(&rx, &mut session, &mut conn).is_empty());
        }
        session.renderer.apply_layout(vec![rect(3, 0, 0, 80, 24)]);
        assert_eq!(
            keys_sent(&rx, &mut session, &mut conn),
            want,
            "reset {reset}"
        );
    }
}

/// r4-attach-09: a C-Space prefix arms from either key sequence form.
#[cfg(unix)]
#[test]
fn a_c_space_prefix_arrives_as_a_key_sequence() {
    for prefix in [&b"\x1b[32;5u"[..], b"\x1b[27;5;32~"] {
        let (_rx, mut conn, mut session) = two_pane_session("cspace", FakeScript::default());
        session.chords.input_route.prefix = 0;
        assert!(!session.route_stdin_bytes(&mut conn, prefix));
        assert!(session.chords.input_route.prefix_pending, "{prefix:?}");
        assert!(session.route_stdin_bytes(&mut conn, b"d"), "{prefix:?}");
    }
}

/// Chrome that takes the right half of a wide character blanks the left
/// half, which would otherwise be drawn over it; a wide title over wide
/// pane text keeps both of its own halves. Both parities of the text.
#[test]
fn chrome_over_wide_pane_text_is_drawn_whole() {
    for lead in ["", "x"] {
        let mut renderer = one_pane();
        let row = format!("{lead}{}", "漢".repeat(9));
        let text = [row.as_str(); 6].join("\r\n");
        renderer.feed_output(1, text.as_bytes());
        renderer.set_popup(Some(PopupView {
            outer: CellRect {
                x: 2,
                y: 1,
                width: 10,
                height: 4,
            },
            title: "字字".to_string(),
            emulator: None,
            pane: None,
        }));
        renderer.render_frame();
        let buffer = &renderer.frames.buffer;
        for y in 1..5 {
            assert_ne!(buffer[(1, y)].symbol(), "漢", "lead {lead:?} row {y}");
            assert_ne!(
                buffer[(2, y)].diff_option,
                CellDiffOption::Skip,
                "lead {lead:?} row {y}: the left edge is emitted"
            );
        }
        // The title " 字字 " starts two columns into the box.
        for x in [5, 7] {
            assert_eq!(buffer[(x, 1)].symbol(), "字", "lead {lead:?} column {x}");
            assert_eq!(buffer[(x + 1, 1)].diff_option, CellDiffOption::Skip);
        }
    }
}

/// Clusters the core and ratatui measure differently: keycaps, skin tones,
/// joined emoji with and without U+FE0F, halfwidth sound marks.
const CLUSTERS: [&str; 11] = [
    "1\u{fe0f}\u{20e3}",
    "#\u{fe0f}\u{20e3}",
    "1\u{1f3fd}",
    "\u{a9}\u{1f3fd}",
    "\u{2764}\u{fe0f}",
    "\u{2764}\u{fe0f}\u{200d}\u{1f525}",
    "\u{2764}\u{200d}\u{1f525}",
    "\u{1f9d4}\u{200d}\u{2642}",
    "\u{1f3f3}\u{200d}\u{1f308}",
    "\u{26d3}\u{200d}\u{1f4a5}",
    "\u{ff76}\u{ff9e}",
];

/// One 20x6 pane filling the frame, so its last cell is the buffer's last.
fn full_frame(cols: u16) -> PaneRenderer {
    let mut renderer = PaneRenderer::new(cols, 6, Glyphs::Unicode);
    renderer.set_background(Some(BG));
    renderer.apply_layout(vec![PaneRect {
        pane: 1,
        x: 0,
        y: 0,
        width: 20,
        height: 6,
    }]);
    renderer
}

/// The text of `term`'s row `row`, without trailing blanks.
fn row_of(term: &par_term_emu_core::terminal::Terminal, row: usize) -> String {
    let mut text = String::new();
    for cell in term.active_grid().row(row).expect("row") {
        if !cell.flags().wide_char_spacer() {
            cell.push_grapheme(&mut text);
        }
    }
    text.trim_end().to_string()
}

/// r7-attach-08: a cluster in the last cell, then cleared, ends no client.
#[test]
fn a_cluster_in_the_last_cell_can_be_replaced() {
    for cluster in CLUSTERS {
        let mut renderer = full_frame(20);
        renderer.feed_output(1, format!("\x1b[6;20H{cluster}").as_bytes());
        renderer.render_frame();
        renderer.feed_output(1, b"\x1b[2J");
        renderer.render_frame();

        let mut popup = popup_with(format!("\x1b[2;8H{cluster}").as_bytes());
        popup.set_background(Some(BG));
        popup.render_frame();
        let cell = &popup.frames.buffer[(10, 3)];
        assert_eq!(cell.cell_width(), 1, "popup {cluster:?}");
        popup.set_popup(None);
        popup.render_frame();
    }
}

/// r7-attach-07: a wide character the frame cuts is painted blank.
#[test]
fn a_wide_character_cut_at_the_edge_is_blank() {
    let mut renderer = full_frame(19);
    renderer.feed_output(1, "\x1b[6;19H\x1b[41m字".as_bytes());
    renderer.render_frame();
    let cell = &renderer.frames.buffer[(18, 5)];
    assert_eq!((cell.symbol(), cell.bg), (" ", RtColor::Indexed(1)));
    renderer.feed_output(1, b"\x1b[2J");
    renderer.render_frame();
}

/// r7-attach-10: the text behind a cluster reaches the host in its column.
#[test]
fn the_text_after_a_cluster_is_written() {
    for cluster in CLUSTERS {
        let mut renderer = one_pane();
        let text = format!("A{cluster}BCDEF");
        renderer.feed_output(1, text.as_bytes());
        let mut popup = popup_with(text.as_bytes());
        for (renderer, x, y) in [(&mut renderer, 0, 0), (&mut popup, 3, 2)] {
            let mut host = par_term_emu_core::terminal::Terminal::new(20, 8);
            host.process(encoded(renderer).as_bytes());
            let mut want = par_term_emu_core::terminal::Terminal::new(20, 8);
            want.process(text.as_bytes());
            let shown: String = row_of(&host, y).chars().skip(x).collect();
            assert!(
                shown.starts_with(&row_of(&want, 0)),
                "{cluster:?} at {x}: {shown:?}"
            );
        }
    }
}

/// r7-attach-10: the same in a tab name.
#[test]
fn a_tab_name_keeps_the_text_after_a_cluster() {
    for cluster in CLUSTERS {
        let name = format!("{cluster}BCDEF");
        let mut strip = crate::mux::attach::tabs::TabStrip::new(30);
        strip.paint(&[("@0".to_string(), name.clone())], Some("@0"), None);
        let out = super::super::cell_borders::encode_underlined_frame(&strip.diff(), &[], &[], &[]);
        let mut host = par_term_emu_core::terminal::Terminal::new(30, 2);
        host.process(out.as_bytes());
        assert!(row_of(&host, 0).contains("BCDEF"), "{cluster:?}");
    }
}

/// r7-attach-10: chrome over either half of a cluster blanks its left half.
#[test]
fn chrome_over_a_cluster_is_drawn_whole() {
    for cluster in CLUSTERS {
        for lead in ["", "x"] {
            let mut renderer = one_pane();
            let row = format!("{lead}{}", cluster.repeat(6));
            renderer.feed_output(1, [row.as_str(); 6].join("\r\n").as_bytes());
            renderer.set_popup(Some(PopupView {
                outer: CellRect {
                    x: 2,
                    y: 1,
                    width: 10,
                    height: 4,
                },
                title: "p".to_string(),
                emulator: None,
                pane: None,
            }));
            renderer.render_frame();
            for y in 1..5 {
                let left = &renderer.frames.buffer[(1, y)];
                assert!(left.cell_width() <= 1, "{cluster:?} {lead:?} row {y}");
                assert_ne!(
                    renderer.frames.buffer[(2, y)].diff_option,
                    CellDiffOption::Skip
                );
            }
        }
    }
}
