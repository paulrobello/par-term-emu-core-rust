//! A client must survive any terminal size: every chrome painter clips to
//! the frame instead of indexing past it.

use super::*;

/// The states a frame is painted in, each after the step that enters it.
const STEPS: [&str; 7] = [
    "fresh", "labels", "borders", "zoom", "sidebar", "toast", "flash",
];

fn paint(session: &mut WindowSession) {
    let mut sink = CellSink { cells: Vec::new() };
    session.draw_status_row();
    session.frame(&mut sink);
}

/// One state of the small-terminal run, entered through the real chord
/// or toast path, then painted.
fn enter_and_paint(
    step: usize,
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
) {
    match step {
        0 => {}
        1..=4 => {
            let key = b"lBzs"[step - 1];
            session.route_plain(&[crate::mux::attach::C_B, key], conn);
            settle(session, conn);
        }
        5 => session.notify_adhoc("a long toast title", "a long toast body"),
        _ => session.chrome.flash("borders cycled".to_string()),
    }
    paint(session);
}

/// Every terminal from 1 column by 1 row up to 40 columns by 24 rows
/// paints and flushes in every chrome state without panicking. A status
/// flash in a terminal narrower than the help chip used to abort the
/// client: the chip's width underflowed the status row's content limit
/// and the row indexed past its own buffer. A side panel wider than the
/// terminal did the same from its fill.
#[test]
fn a_frame_paints_at_every_small_terminal_size() {
    // One row short of the status bar, one with it, and a full screen:
    // the panics depended on the column count, not the row count.
    let rows_to_try = [2u16, 3, 24];
    let mut panics = Vec::new();
    for cols in 1..=40u16 {
        for rows in rows_to_try {
            // One session carries every state in order, as a real client
            // would.
            let (rx, mut conn) = fake_daemon("tiny", FakeScript::default());
            let mut session = WindowSession::new(cols, rows);
            // A daemon-sized window, larger than most of these frames.
            session.renderer.apply_layout(vec![rect(1, 0, 0, 80, 24)]);
            session.window = "@0".to_string();
            session.status.session_id = Some("$0".to_string());
            drained(&rx);
            for (step, state) in STEPS.iter().enumerate() {
                let enter = std::panic::AssertUnwindSafe(|| {
                    enter_and_paint(step, &mut session, &mut conn);
                });
                if std::panic::catch_unwind(enter).is_err() {
                    panics.push((cols, rows, *state));
                }
            }
        }
    }
    assert!(
        panics.is_empty(),
        "frames panicked at (cols, rows, state): {panics:?}"
    );
}

/// Every modal the prefix or the command menu opens, over a titled pane,
/// survives a host shrunk to a sliver: the boxes clip to the frame.
#[test]
fn every_modal_and_a_titled_pane_paint_at_sliver_sizes() {
    use super::super::MenuTarget;
    // Content rows 0..5 under the status row, and the mirror case.
    let sizes = (1..=5u16)
        .flat_map(|cols| [(cols, 30u16), (cols, 3)])
        // These are frame extents: 0 rows is a host of two or one.
        .chain((0..=5u16).map(|rows| (100u16, rows)))
        .chain([(20, 30), (18, 30), (10, 30)]);
    let mut panics = Vec::new();
    for (cols, rows) in sizes {
        for modal in [
            "none", "?", "w", ",", "menu", "settings", "layouts", "palette",
        ] {
            // The window picker opens only over a listed session.
            let mut script = FakeScript::default();
            script
                .replies
                .insert("list-sessions".to_string(), "$0: work".to_string());
            script
                .replies
                .insert("list-windows -t $0".to_string(), "@0 * main".to_string());
            let (rx, mut conn, mut session) = two_pane_session("sliver", script);
            session
                .renderer
                .set_user_title(1, "my shell \u{6f22}\u{5b57}");
            session.renderer.show_label_in_border = true;
            session.renderer.pane_borders = true;
            match modal {
                "none" => {}
                "menu" => session.open_menu(MenuTarget::Commands),
                "settings" => session.enter_settings(),
                "layouts" => session.enter_layouts(),
                "palette" => {
                    session.enter_color_palette(super::modal_palette::PaletteTarget::Pane(1))
                }
                key => {
                    session.route_plain(&[crate::mux::attach::C_B, key.as_bytes()[0]], &mut conn);
                }
            }
            settle(&mut session, &mut conn);
            drained(&rx);
            assert_eq!(
                matches!(session.modals.current, super::super::Modal::None),
                modal == "none",
                "{modal} opened"
            );
            let shrunk = std::panic::AssertUnwindSafe(|| {
                session.renderer.resize(cols, rows);
                paint(&mut session);
            });
            if std::panic::catch_unwind(shrunk).is_err() {
                panics.push((cols, rows, modal));
            }
        }
    }
    assert!(
        panics.is_empty(),
        "frames panicked at (cols, rows, modal): {panics:?}"
    );
}

/// Pane labels, sidebar rows and toasts keep every wide character and
/// cluster, two cells each.
#[test]
fn wide_labels_keep_every_character() {
    let (_rx, _conn, mut session) = two_pane_session("wide-label", FakeScript::default());
    session.renderer.show_label_in_border = true;
    session.renderer.pane_borders = true;
    session.renderer.set_user_title(
        1,
        "\u{6f22}\u{5b57}\u{30c6} \u{1f469}\u{200d}\u{1f4bb}e\u{301}",
    );
    session.renderer.set_toast(Some(super::toast::Toast {
        title: "\u{6f22}\u{5b57}".to_string(),
        body: "body".to_string(),
        message: None,
        status: crate::mux::attach::panels::AgentStatus::None,
        pane: None,
    }));
    paint(&mut session);
    let (w, h) = session.renderer.frame_size();
    let screen: Vec<String> = (0..h)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < w {
                let symbol = session.renderer.cell(x, y).expect("cell").symbol();
                row.push_str(symbol);
                x += crate::mux::attach::text_input::display_width(symbol).max(1) as u16;
            }
            row
        })
        .collect();
    let has = |text: &str| screen.iter().any(|row| row.contains(text));
    assert!(
        has(" \u{6f22}\u{5b57}\u{30c6} \u{1f469}\u{200d}\u{1f4bb}e\u{301} "),
        "{screen:#?}"
    );
    assert!(has("\u{25cf} \u{6f22}\u{5b57}"), "toast: {screen:#?}");
}

/// A host no wider than the side panel, or too short for a pane row, still
/// reports a grid the daemon accepts.
#[test]
fn the_size_report_never_drops_below_one_cell() {
    for (cols, rows, want) in [
        (20u16, 30u16, "-C 1x28"),
        (10, 30, "-C 1x28"),
        (80, 2, "x1"),
    ] {
        let (_rx, conn) = fake_daemon("narrow-report", FakeScript::default());
        let mut session = WindowSession::new(cols, rows);
        session.sidebar.set(true);
        session.chrome_geometry_changed();
        session.renderer.set_geometry(session.geometry);
        let report = session.size_report(&conn, "%1");
        assert!(report.contains(want), "{cols}x{rows}: {report}");
    }
}

/// The right half of a wide chrome glyph carries the skip mark pane paint
/// uses, so a link or border change there is redrawn through the glyph's
/// own cell instead of over its right half.
#[test]
fn wide_chrome_glyphs_mark_their_right_half_skipped() {
    let (_rx, _conn, mut session) = two_pane_session("wide-diff", FakeScript::default());
    session.renderer.show_label_in_border = true;
    session.renderer.pane_borders = true;
    session.renderer.set_user_title(1, "\u{6f22}\u{5b57}");
    session.renderer.invalidate_frame();
    let diff = session.renderer.render_frame();
    let (x, y) = diff
        .iter()
        .find(|(_, _, cell)| cell.symbol() == "\u{6f22}")
        .map(|&(x, y, _)| (x, y))
        .expect("label painted");
    let spacer = session.renderer.cell(x + 1, y).expect("in frame");
    assert_eq!(spacer.diff_option, ratatui::buffer::CellDiffOption::Skip);
}

/// cannot overwrite the glyph.
#[test]
fn wide_chrome_glyphs_emit_no_right_half() {
    let (_rx, _conn, mut session) = two_pane_session("wide-diff", FakeScript::default());
    session.renderer.show_label_in_border = true;
    session.renderer.pane_borders = true;
    session.renderer.set_user_title(1, "\u{6f22}\u{5b57}");
    session.renderer.invalidate_frame();
    let diff = session.renderer.render_frame();
    let (x, y) = diff
        .iter()
        .find(|(_, _, cell)| cell.symbol() == "\u{6f22}")
        .map(|&(x, y, _)| (x, y))
        .expect("label painted");
    assert!(!diff.iter().any(|&(dx, dy, _)| (dx, dy) == (x + 1, y)));
}
