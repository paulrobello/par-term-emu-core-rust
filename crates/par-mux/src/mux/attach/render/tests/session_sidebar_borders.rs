//! WindowSession suites: sidebar clicks, help modal, and pane borders.

use super::*;

/// Side-panel click geometry under the separated layout: the lookup
/// takes the HOST row (row 0 is the tab strip's — its lead segment
/// carries the panel title), shifted one row so a click lands on the
/// row as painted — the FIRST workspace row at host row 1 (the panel
/// opens with its rows; no in-panel header), the footer chips at the
/// panel's last row, each chip only its own cell.
#[test]
fn sidebar_clicks_land_on_the_painted_row() {
    let mut session = WindowSession::new(80, 24);
    show_sidebar(&mut session);
    session
        .renderer
        .set_sidebar_sections(Some(vec![super::super::super::SidebarSection {
            title: "workspaces",
            rows: vec![
                srow(SidebarRowId::Workspace("+0".into()), "alpha", true),
                srow(SidebarRowId::Workspace("+1".into()), "beta", false),
            ],
        }]));
    session.draw_tab_strip();
    let strip = session.chrome.tab_strip.diff();
    let lead: String = strip
        .iter()
        .filter(|(x, _, _)| *x < 20)
        .map(|(_, _, cell)| cell.symbol())
        .collect();
    assert_eq!(
        lead.trim(),
        "workspaces",
        "the tab strip's lead segment carries the panel title"
    );
    session.renderer.paint_sidebar();
    let first: String = (0..19)
        .map(|x| session.renderer.frames.buffer[(x, 0)].symbol())
        .collect();
    assert!(
        first.contains("alpha"),
        "the panel opens with the first workspace row"
    );
    let panel_text: String = (0..22)
        .flat_map(|y| (0..19).map(move |x| (x, y)))
        .map(|(x, y)| session.renderer.frames.buffer[(x, y)].symbol())
        .collect();
    assert!(
        !panel_text.contains("workspaces"),
        "the panel itself paints no workspaces heading"
    );
    // Host row 0 (the tab strip row): nothing.
    assert_eq!(session.renderer.sidebar_row_at(2, 0), None);
    // Host row 1: the first workspace row, as painted.
    assert_eq!(
        session.renderer.sidebar_row_at(2, 1),
        Some(SidebarRowId::Workspace("+0".into())),
        "the click lands on the row as painted"
    );
    // Host row 2: the second workspace row.
    assert_eq!(
        session.renderer.sidebar_row_at(2, 2),
        Some(SidebarRowId::Workspace("+1".into()))
    );
    // The workspace area's last row (the 22-row frame splits 11/11:
    // composed row 10 = host row 11): the chips answer only within
    // their own cells — ` new ` spans cols 0..5, ` menu ` the
    // content's right edge.
    assert_eq!(
        session.renderer.sidebar_row_at(2, 11),
        Some(SidebarRowId::New),
        "the new chip's cell"
    );
    assert_eq!(
        session.renderer.sidebar_row_at(16, 11),
        Some(SidebarRowId::Menu),
        "the menu chip's cell"
    );
    assert_eq!(
        session.renderer.sidebar_row_at(10, 11),
        None,
        "the gap between the chips hits nothing"
    );
    // The panel's last row (host row 22) carries the chevron beside
    // the divider column, and only there.
    assert_eq!(
        session.renderer.sidebar_row_at(18, 22),
        Some(SidebarRowId::Collapse)
    );
    assert_eq!(session.renderer.sidebar_row_at(2, 22), None);
    // A body row answers across its full content width (the active
    // row's inverted block is clickable anywhere on it).
    assert_eq!(
        session.renderer.sidebar_row_at(17, 1),
        Some(SidebarRowId::Workspace("+0".into()))
    );
    // Past the strip's width: nothing.
    assert_eq!(session.renderer.sidebar_row_at(20, 2), None);
}

/// The probe FAILED (`bg: None`): the frame fill paints NO color -
/// every cell stays terminal-default, so a failed probe can never
/// mismatch the theme. Default-to-black only appears when the probe
/// SUCCEEDS with black.
#[test]
fn probe_failure_fill_leaves_terminal_default_cells() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    let diff = renderer.render_frame();
    assert!(!diff.is_empty());
    assert_eq!(
        renderer.cell(0, 0).expect("cell").bg,
        RtColor::Reset,
        "the fill paints no color"
    );
    let mid = renderer.cell(70, 10).expect("in-window cell");
    assert_eq!(mid.bg, RtColor::Reset);

    // A probe that SUCCEEDS with black still paints black.
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_background(Some(RtColor::Rgb(0, 0, 0)));
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.render_frame();
    let cell = renderer.cell(70, 10).expect("in-window cell");
    assert_eq!(cell.bg, RtColor::Rgb(0, 0, 0));
}

/// The help modal's paint: every cell carries the resolved theme bg,
/// the border ring draws the rounded box-drawing glyphs in the accent
/// color, and the title/badge sit in the top border.
#[test]
fn help_modal_paints_theme_bg_accent_ring_and_title() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    let bg = RtColor::Rgb(30, 30, 30);
    renderer.set_background(Some(bg));
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    let rows = crate::mux::attach::compose_help_panel(
        &crate::mux::attach::help_rows(0x02, 0x12, Default::default(), 1),
        "",
        false,
        6,
        0,
    );
    renderer.set_overlay(Some((crate::mux::attach::HELP_OVERLAY_TITLE, rows, None)));
    renderer.render_frame();
    // Locate the modal's top-left corner.
    let mut origin = None;
    for y in 0..24u16 {
        for x in 0..80u16 {
            if renderer.cell(x, y).expect("cell").symbol() == "\u{256d}" {
                origin = Some((x, y));
            }
        }
    }
    let (x0, y0) = origin.expect("the modal's rounded corner draws");
    // The title rides the top border (" keybinds " from x0+1).
    assert_eq!(renderer.cell(x0 + 2, y0).expect("cell").symbol(), "k");
    // The top edge between title and badge runs in the accent color.
    let edge = renderer.cell(x0 + 20, y0).expect("cell");
    assert_eq!(edge.symbol(), "\u{2500}");
    assert_eq!(edge.fg, RtColor::Indexed(14), "the ring is accent");
    // Interior cells carry the theme bg (no default/light cells).
    let inside = renderer.cell(x0 + 5, y0 + 2).expect("cell");
    assert_eq!(inside.bg, bg, "modal cells carry the theme bg");
    // The modal's height: rows.len() clamped to the window; with the
    // composed panel (filter + 6 window rows + footer) the box is 10
    // rows tall - find the bottom corner on this column.
    let bottom = (y0..24u16)
        .map(|y| (y, renderer.cell(x0, y).expect("cell").symbol().to_string()))
        .find(|(_, sym)| sym == "\u{2570}");
    assert!(bottom.is_some(), "bottom-left rounded corner draws");
}

/// With the help panel open, wheels scroll the PANEL and reach
/// nothing else: the pane's client scrollback does not move and no
/// wheel falls through to forwarding.
#[test]
fn help_open_consumes_wheel_events() {
    let (_, mut conn) = recording_conn("help-wheel");
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE).expect("parses"));
    for i in 0..30 {
        session
            .renderer
            .feed_output(1, format!("h{i}\r\n").as_bytes());
    }
    session.enter_help();
    // Wheel down (cb 65) scrolls the panel down three rows; wheel up
    // (cb 64) back. The events never reach the pane paths.
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 65,
            col: 10,
            row: 10,
            release: false,
        },
    );
    assert_eq!(session.help().scroll, 3, "the wheel scrolls the panel");
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 64,
            col: 10,
            row: 10,
            release: false,
        },
    );
    assert_eq!(session.help().scroll, 0, "wheel up scrolls back");
    assert_eq!(
        session.renderer.scroll_offset_of(1),
        0,
        "the pane scrollback never moved"
    );
}

/// A drag survives MOTION WHILE ACTIVE: every additional motion
/// extends the delta and the frame-cadence application sends one
/// resize per unapplied cell. (The round-3 defect: the second motion
/// destroyed the active drag, so only one resize ever fired while the
/// highlight stayed up.)
#[test]
fn drag_survives_active_motion_and_resizes_per_cell() {
    let (rx, mut conn) = recording_conn("drag-move");
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE).expect("parses"));
    while rx
        .recv_timeout(std::time::Duration::from_millis(120))
        .is_ok()
    {}
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 0,
            col: 40,
            row: 6,
            release: false,
        },
    );
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 32,
            col: 41,
            row: 6,
            release: false,
        },
    );
    session.apply_drag(&mut conn);
    assert_eq!(
        wait_recorded(&rx, "resize-pane"),
        "resize-pane -t %1 -R 1",
        "the first motion resizes one cell"
    );
    // A SECOND motion while active must extend the drag, not kill it —
    // but its step is THROTTLED: nothing sends inside the interval…
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 32,
            col: 43,
            row: 6,
            release: false,
        },
    );
    session.apply_drag(&mut conn);
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(200))
            .is_err(),
        "a step inside the throttle interval sends nothing"
    );
    // …and once the interval has passed the accumulated delta sends.
    std::thread::sleep(std::time::Duration::from_millis(90));
    session.apply_drag(&mut conn);
    assert_eq!(
        wait_recorded(&rx, "resize-pane"),
        "resize-pane -t %1 -R 2",
        "the held delta sends once the interval passes"
    );
}

/// `pane-borders = on`: each pane renders a complete ring (corners on
/// every rect), the focused pane's border in the accent, the other
/// dim - and the option OFF renders no corner glyphs (today's
/// shared-divider look, byte for byte the default).
#[test]
fn pane_borders_option_replaces_dividers_with_full_boxes() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_background(Some(RtColor::Rgb(0, 0, 0)));
    renderer.set_pane_borders(true);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.focus(2);
    renderer.render_frame();
    assert_eq!(renderer.cell(0, 0).expect("c").symbol(), "\u{256d}");
    assert_eq!(renderer.cell(39, 0).expect("c").symbol(), "\u{256e}");
    assert_eq!(renderer.cell(40, 0).expect("c").symbol(), "\u{256d}");
    assert_eq!(renderer.cell(79, 23).expect("c").symbol(), "\u{256f}");
    // Focused pane 2's right border carries the accent; pane 1's is
    // dim.
    let focused = renderer.cell(79, 10).expect("c");
    assert_eq!(focused.fg, RtColor::Indexed(14));
    let unfocused = renderer.cell(39, 10).expect("c");
    assert!(
        unfocused.modifier.contains(RtModifier::DIM) && unfocused.fg != RtColor::Indexed(14),
        "the unfocused border is dim"
    );

    // Option OFF: no corner glyphs anywhere (the default look).
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.render_frame();
    assert_ne!(renderer.cell(0, 0).expect("c").symbol(), "\u{256d}");
}

/// `border-active-color` / `border-color` drive the per-pane ring too:
/// the focused ring takes the active color (still bold), the unfocused
/// ring the plain color, and the border label follows its pane's ring.
#[test]
fn pane_border_ring_and_label_honor_border_colors() {
    let active = RtColor::Rgb(255, 136, 0);
    let plain = RtColor::Rgb(80, 80, 120);
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_background(Some(RtColor::Rgb(0, 0, 0)));
    renderer.set_pane_borders(true);
    renderer.set_border_colors(Some(active), Some(plain));
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.focus(2);
    renderer.render_frame();
    let focused = renderer.cell(79, 10).expect("c");
    assert_eq!(
        focused.fg, active,
        "the focused ring takes border-active-color"
    );
    assert!(
        focused.modifier.contains(RtModifier::BOLD),
        "and stays bold"
    );
    let unfocused = renderer.cell(39, 10).expect("c");
    assert_eq!(unfocused.fg, plain, "the unfocused ring takes border-color");
    assert!(
        !unfocused.modifier.contains(RtModifier::DIM),
        "a configured plain color replaces the dim fallback"
    );

    // Labels follow their pane's ring colors.
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_pane_borders(true);
    renderer.set_show_label_in_border(true);
    renderer.set_border_colors(Some(active), Some(plain));
    renderer.apply_layout(parse_layout(STACKED).expect("parses"));
    renderer.feed_output(1, b"\x1b]2;top\x1b\\");
    renderer.feed_output(2, b"\x1b]2;dbug\x1b\\");
    renderer.focus(2);
    renderer.render_frame();
    let label = renderer.cell(2, 12).expect("c");
    assert_eq!(label.symbol(), "d");
    assert_eq!(
        label.fg, active,
        "the focused label takes border-active-color"
    );
    assert!(label.modifier.contains(RtModifier::BOLD));
    let other = renderer.cell(2, 0).expect("c");
    assert_eq!(other.symbol(), "t");
    assert_eq!(other.fg, plain, "the unfocused label takes border-color");
}

/// Unset colors keep the ring's historical look exactly: focused
/// bright cyan + bold, unfocused dim with no fg.
#[test]
fn pane_border_ring_unset_colors_keep_cyan_and_dim() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_pane_borders(true);
    renderer.set_border_colors(None, None);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.focus(2);
    renderer.render_frame();
    let focused = renderer.cell(79, 10).expect("c");
    assert_eq!(focused.fg, RtColor::Indexed(14));
    assert!(focused.modifier.contains(RtModifier::BOLD));
    let unfocused = renderer.cell(39, 10).expect("c");
    assert_eq!(unfocused.fg, RtColor::Reset);
    assert!(unfocused.modifier.contains(RtModifier::DIM));
}

/// `show-label-in-border = on`: the pane's user title embeds in the
/// top edge space-padded, the label cells are not drag handles, and
/// the option OFF leaves plain borders.
#[test]
fn label_in_border_embeds_title_and_blocks_drag_on_label_cells() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_background(Some(RtColor::Rgb(0, 0, 0)));
    renderer.set_pane_borders(true);
    renderer.set_show_label_in_border(true);
    renderer.apply_layout(parse_layout(STACKED).expect("parses"));
    renderer.feed_output(2, b"\x1b]2;dbug\x1b\\");
    renderer.render_frame();
    // The label " dbug " starts one cell in from the rect corner.
    assert_eq!(renderer.cell(2, 12).expect("c").symbol(), "d");
    assert_eq!(renderer.cell(1, 12).expect("c").symbol(), " ");
    assert!(renderer.label_cell_at(2, 12), "a label cell knows itself");
    assert!(
        !renderer.label_cell_at(70, 12),
        "plain border cells stay drag handles"
    );
    assert!(
        !renderer.label_cell_at(2, 13),
        "interior cells are not label cells"
    );

    // A press ON the label cell does not start a drag even though the
    // top border row sits within the divider tolerance.
    let (_, mut conn) = recording_conn("label-drag");
    let mut session = WindowSession::new(80, 25);
    session.renderer.set_pane_borders(true);
    session.renderer.set_show_label_in_border(true);
    session
        .renderer
        .apply_layout(parse_layout(STACKED).expect("parses"));
    session.renderer.feed_output(2, b"\x1b]2;dbug\x1b\\");
    session.route_mouse(
        &mut conn,
        SgrMouse {
            // Host row 14 = content row 12 (the strip row shifts the
            // content down one).
            cb: 0,
            col: 3,
            row: 14,
            release: false,
        },
    );
    assert!(
        session.drag.is_none(),
        "a label press focuses, it never drags"
    );

    // Option OFF (the default): the title does not render.
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_pane_borders(true);
    renderer.apply_layout(parse_layout(STACKED).expect("parses"));
    renderer.feed_output(2, b"\x1b]2;dbug\x1b\\");
    renderer.render_frame();
    assert_ne!(renderer.cell(2, 12).expect("c").symbol(), "d");
}

/// The cursor placement path shares the border inset: with the
/// per-pane-border option on, the tracked cell maps inside the ring
/// (hidden when it falls in the cropped perimeter band); with the
/// option off the mapping is the plain rect origin - the round-3
/// pin for the cell-to-screen cursor math.
#[test]
fn focused_cursor_maps_through_the_rect_and_the_border_inset() {
    // Off: plain rect-origin mapping.
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.feed_output(1, b"hi");
    assert_eq!(
        renderer.focused_cursor(),
        Some((2, 0, CursorStyle::BlinkingBlock)),
        "plain mapping: rect origin plus the tracked cell"
    );

    // On: inset by the ring.
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_pane_borders(true);
    renderer.apply_layout(parse_layout(TWO_PANE).expect("parses"));
    renderer.feed_output(1, b"hi");
    assert_eq!(
        renderer.focused_cursor(),
        Some((3, 1, CursorStyle::BlinkingBlock)),
        "inset mapping: ring offset plus the tracked cell"
    );
}

type AttachConn = crate::mux::attach::conn::AttachConn;

use crate::mux::attach::panels::SidebarSection;

/// The frame row of the rule splitting the panel's two areas; the
/// agents area's rows start two rows below it (the header sits between).
const RULE: u16 = 11;
const AGENTS_TOP: u16 = RULE + 2;
/// The host column of the panel's divider column (frame x 19).
const DIVIDER_COL: u16 = 20;

/// A 24-row window with the side panel up and both of its lists
/// overflowing: twenty single-line workspace rows and twenty agent rows.
/// The 22-row frame halves 11/11 — workspace rows fill frame rows 0..10
/// above the chips on row 10, the rule sits on row 11, the header on 12,
/// and agent rows fill 13..21 under the chevron's row 21 — so a panel row
/// `y` is host row `y + 1`.
fn overflowing_sidebar(
    tag: &str,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    AttachConn,
    WindowSession,
    Vec<SidebarSection>,
) {
    let (rx, conn) = recording_conn(tag);
    let mut session = WindowSession::new(80, 24);
    show_sidebar(&mut session);
    let sections = vec![
        SidebarSection {
            title: "workspaces",
            rows: (0..20)
                .map(|n| srow(SidebarRowId::Workspace(format!("+{n}")), "ws", false))
                .collect(),
        },
        SidebarSection {
            title: "agents",
            rows: (0..20)
                .map(|n| srow(SidebarRowId::Pane(n), "agent", false))
                .collect(),
        },
    ];
    session
        .renderer
        .set_sidebar_sections(Some(sections.clone()));
    session.renderer.paint_sidebar();
    (rx, conn, session, sections)
}

/// The panel rows whose divider cell carries the scrollbar thumb.
fn thumb_rows(session: &WindowSession) -> Vec<u16> {
    (0..22)
        .filter(|y| session.renderer.cell(19, *y).expect("cell").symbol() == "┃")
        .collect()
}

/// One wheel notch over the panel at host `(col, row)`.
fn wheel(session: &mut WindowSession, conn: &mut AttachConn, col: u16, row: u16, down: bool) {
    let cb = if down { 65 } else { 64 };
    session.route_mouse(conn, sgr(cb, col, row, false));
}

/// Each list scrolls on its own: a wheel over the agents list moves that
/// list three lines a notch and leaves the workspaces where they were, a
/// list stops at its last full page, and each thumb travels its own
/// area's track with its list.
#[test]
fn sidebar_lists_scroll_independently_under_the_wheel() {
    let (_, mut conn, mut session, _) = overflowing_sidebar("sidebar-wheel");
    assert_eq!(
        thumb_rows(&session),
        vec![0, 1, 2, 3, 4, AGENTS_TOP, AGENTS_TOP + 1, AGENTS_TOP + 2],
        "a five-row workspace thumb and a three-row agents thumb, each at the top of its track"
    );
    wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, true);
    assert_eq!(
        session.renderer.sidebar_row_at(2, AGENTS_TOP + 1),
        Some(SidebarRowId::Pane(3)),
        "the agents list scrolled three lines"
    );
    assert_eq!(
        session.renderer.sidebar_row_at(2, 1),
        Some(SidebarRowId::Workspace("+0".into())),
        "the workspace list did not"
    );
    for _ in 0..20 {
        wheel(&mut session, &mut conn, 3, 2, true);
    }
    session.renderer.paint_sidebar();
    assert_eq!(
        session.renderer.sidebar_row_at(2, RULE - 1),
        Some(SidebarRowId::Workspace("+19".into())),
        "the list's last row shows at the bottom"
    );
    assert_eq!(
        thumb_rows(&session),
        vec![
            5,
            6,
            7,
            8,
            9,
            AGENTS_TOP + 1,
            AGENTS_TOP + 2,
            AGENTS_TOP + 3
        ],
        "each thumb sits where its own list is scrolled"
    );
    wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, false);
    assert_eq!(
        session.renderer.sidebar_row_at(2, AGENTS_TOP + 1),
        Some(SidebarRowId::Pane(0)),
        "a wheel up scrolls back to the top"
    );
}

/// A list that fits shows no thumb, and one that shrank under a scrolled
/// offset returns to its top.
#[test]
fn sidebar_scrollbars_disappear_once_the_lists_fit() {
    let (_, mut conn, mut session, mut sections) = overflowing_sidebar("sidebar-fit");
    for _ in 0..20 {
        wheel(&mut session, &mut conn, 3, 2, true);
    }
    for section in &mut sections {
        section.rows.truncate(4);
    }
    session.renderer.set_sidebar_sections(Some(sections));
    session.renderer.paint_sidebar();
    assert!(
        thumb_rows(&session).is_empty(),
        "fitting lists have no thumbs"
    );
    assert_eq!(
        session.renderer.sidebar_row_at(2, 1),
        Some(SidebarRowId::Workspace("+0".into())),
        "the workspace list is back at its top"
    );
    assert_eq!(
        session.renderer.sidebar_row_at(2, AGENTS_TOP + 4),
        Some(SidebarRowId::Pane(3)),
        "the agents list shows its last row"
    );
}

/// The thumb is its list's drag handle: a press on it, a drag, and the
/// release scroll the list with the pointer and end the drag there — the
/// panel keeps its width — while the divider beside the thumb stays the
/// width handle.
#[test]
fn sidebar_thumb_drags_its_list_and_leaves_the_width_handle_alone() {
    use super::super::sidebar::SidebarDrag;
    let (rx, mut conn, mut session, _) = overflowing_sidebar("sidebar-thumb");
    // The connect-time handshake; from here on nothing should be sent.
    drained(&rx);
    session.route_mouse(&mut conn, sgr(0, DIVIDER_COL, 2, false));
    assert!(
        matches!(session.sidebar_drag, Some(SidebarDrag::Thumb { .. })),
        "a thumb press starts a thumb drag, not a width drag"
    );
    // Three rows down, then the release off the panel.
    session.route_mouse(&mut conn, sgr(32, DIVIDER_COL, 5, false));
    assert_eq!(
        session.renderer.sidebar_row_at(2, 1),
        Some(SidebarRowId::Workspace("+6".into())),
        "three thumb rows stand for six list lines"
    );
    session.route_mouse(&mut conn, sgr(0, 60, 5, true));
    assert!(session.sidebar_drag.is_none(), "the release ends the drag");
    session.route_mouse(&mut conn, sgr(32, 60, 9, false));
    assert_eq!(
        session.renderer.sidebar_row_at(2, 1),
        Some(SidebarRowId::Workspace("+6".into())),
        "a later hover does not keep scrolling"
    );
    assert_eq!(
        session.renderer.sidebar_width(),
        20,
        "the panel was not resized"
    );
    let sent = drained(&rx);
    assert!(
        sent.is_empty(),
        "a thumb drag is a local recompose: nothing goes to the daemon: {sent:?}"
    );
    // The thumb now holds panel rows 5..10: above it the divider resizes.
    session.route_mouse(&mut conn, sgr(0, DIVIDER_COL, 3, false));
    assert!(
        matches!(session.sidebar_drag, Some(SidebarDrag::Width { .. })),
        "the divider outside the thumb is still the width handle"
    );
}

/// A wheel over the panel is a scroll, never a click: it switches no
/// workspace and focuses no pane. On the status rail — no room for a
/// bar — it does nothing at all.
#[test]
fn a_wheel_over_the_sidebar_never_activates_a_row() {
    let (rx, mut conn, mut session, sections) = overflowing_sidebar("sidebar-wheel-rows");
    wheel(&mut session, &mut conn, 3, 2, true);
    wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, true);
    for line in drained(&rx) {
        assert!(
            !line.contains("select"),
            "a wheel sent a row action: {line}"
        );
    }
    session.toggle_sidebar_collapse(&mut conn);
    // The rail is a new width, so the panel dropped its sections; put
    // them back the way the roster reply would.
    session.renderer.set_sidebar_sections(Some(sections));
    let before = session.renderer.sidebar_row_at(1, 2);
    assert!(before.is_some(), "the rail shows the workspace rows");
    wheel(&mut session, &mut conn, 1, 2, true);
    assert_eq!(
        session.renderer.sidebar_row_at(1, 2),
        before,
        "the rail does not scroll"
    );
    assert!(session.sidebar_drag.is_none());
}

/// To the pointer the thumb is an up/down handle: hovering it wants the
/// row-resize shape, the divider below it the column-resize one.
#[test]
fn sidebar_thumb_hover_takes_the_row_resize_pointer() {
    let (_, mut conn, mut session, _) = overflowing_sidebar("sidebar-thumb-pointer");
    session.cursor.change_cursor_shape = true;
    let shape = |session: &mut WindowSession, conn: &mut AttachConn, row: u16| {
        session.route_mouse(conn, sgr(35, DIVIDER_COL, row, false));
        let mut sink = RecordingSink::default();
        session.frame(&mut sink);
        String::from_utf8_lossy(&sink.raw).to_string()
    };
    assert!(
        shape(&mut session, &mut conn, 3).contains("]22;ns-resize"),
        "the thumb drags up/down"
    );
    assert!(
        shape(&mut session, &mut conn, 9).contains("]22;ew-resize"),
        "the divider below it drags left/right"
    );
}

/// The thumb's weight is its own, never the divider's: with a configured
/// color it paints bold and not dim over the dim divider it covers, on the
/// theme background. (Unset, the thumb is the accent dim — the default
/// shade's own suite is below.)
#[test]
fn sidebar_thumb_paints_in_the_accent_over_the_dim_divider() {
    let (_, _conn, mut session, _) = overflowing_sidebar("sidebar-thumb-paint");
    let orange = RtColor::Rgb(255, 127, 0);
    session
        .renderer
        .set_background(Some(RtColor::Rgb(10, 10, 10)));
    session.renderer.set_scrollbar_thumb_color(Some(orange));
    session.renderer.paint_sidebar();
    let thumb = session.renderer.cell(19, 2).expect("cell");
    let divider = session.renderer.cell(19, 7).expect("cell");
    assert_eq!(
        (thumb.symbol(), thumb.fg, thumb.bg),
        ("┃", orange, RtColor::Rgb(10, 10, 10))
    );
    assert!(
        thumb.modifier.contains(RtModifier::BOLD) && !thumb.modifier.contains(RtModifier::DIM),
        "a configured color paints bold, not dim: {:?}",
        thumb.modifier
    );
    assert!(
        divider.modifier.contains(RtModifier::DIM),
        "the divider outside the thumb stays dim"
    );
}

/// `[client] scrollbar-thumb-color`: the side panel's area thumbs take
/// the configured color through the launch/reload path (`apply_chords`)
/// — still bold, still on the theme background, the divider outside the
/// thumb still dim — and a reload that drops the key returns them to the
/// accent.
#[test]
fn sidebar_thumb_color_follows_the_config_file() {
    let (_, _conn, mut session, _) = overflowing_sidebar("sidebar-thumb-color");
    let orange = RtColor::Rgb(255, 127, 0);
    session
        .renderer
        .set_background(Some(RtColor::Rgb(10, 10, 10)));
    let apply = |session: &mut WindowSession, text: &str| {
        let file: crate::mux::config::ConfigFile = toml::from_str(text).expect("parses");
        let chords = crate::mux::config::reload_client_chords(
            &file,
            &crate::mux::config::Chords::with_defaults(),
        )
        .expect("resolves");
        session.apply_chords(&chords, &file);
    };
    let thumb = |session: &WindowSession| {
        let cell = session.renderer.cell(19, 2).expect("thumb cell");
        (cell.symbol().to_string(), cell.fg, cell.bg)
    };
    session.renderer.paint_sidebar();
    assert_eq!(
        thumb(&session).1,
        RtColor::Indexed(14),
        "no key: the built-in accent"
    );

    apply(
        &mut session,
        "[client]\nscrollbar-thumb-color = \"#ff7f00\"\n",
    );
    session.renderer.paint_sidebar();
    let (symbol, fg, bg) = thumb(&session);
    assert_eq!(
        (symbol.as_str(), fg, bg),
        ("┃", orange, RtColor::Rgb(10, 10, 10)),
        "the configured color on the theme background"
    );
    assert!(session
        .renderer
        .cell(19, 2)
        .expect("cell")
        .modifier
        .contains(RtModifier::BOLD));
    assert!(
        session
            .renderer
            .cell(19, 7)
            .expect("cell")
            .modifier
            .contains(RtModifier::DIM),
        "the divider outside the thumb stays dim"
    );

    apply(&mut session, "[client]\n");
    session.renderer.paint_sidebar();
    assert_eq!(
        thumb(&session).1,
        RtColor::Indexed(14),
        "a reload without the key returns to the built-in"
    );
}

/// With no `scrollbar-thumb-color` the side panel's area thumbs are a
/// shade apart from the border by default: the accent in force, dim and
/// not bold, where the border is the same accent bold. A configured color
/// keeps the bold weight (the suite above).
#[test]
fn default_sidebar_thumb_is_a_dimmer_shade_than_the_border() {
    let (_, _conn, mut session, _) = overflowing_sidebar("sidebar-thumb-shade");
    session.renderer.paint_sidebar();
    let cell = session.renderer.cell(19, 2).expect("thumb cell");
    assert_eq!(cell.symbol(), "┃");
    assert_eq!(cell.fg, RtColor::Indexed(14), "the accent in force");
    assert!(
        cell.modifier.contains(RtModifier::DIM),
        "the default thumb is dim: {:?}",
        cell.modifier
    );
    assert!(
        !cell.modifier.contains(RtModifier::BOLD),
        "the default thumb is not the border's bold: {:?}",
        cell.modifier
    );
    let border = super::super::pane_chrome::active_border_style(None);
    assert!(
        border.add_modifier.contains(RtModifier::BOLD)
            && !border.add_modifier.contains(RtModifier::DIM),
        "the focused border stays the bold accent: {border:?}"
    );
}

/// The click targets an area shows, top to bottom: `count` panel rows
/// from host row `first`.
fn area_rows(session: &WindowSession, first: u16, count: u16) -> Vec<Option<SidebarRowId>> {
    (0..count)
        .map(|n| session.renderer.sidebar_row_at(2, first + n))
        .collect()
}

/// `count` agent rows from pane `first`.
fn pane_rows(first: u32, count: u32) -> Vec<Option<SidebarRowId>> {
    (first..first + count)
        .map(|pane| Some(SidebarRowId::Pane(pane)))
        .collect()
}

/// `count` workspace rows from `+first`.
fn workspace_rows(first: u32, count: u32) -> Vec<Option<SidebarRowId>> {
    (first..first + count)
        .map(|n| Some(SidebarRowId::Workspace(format!("+{n}"))))
        .collect()
}

/// Make `id` the sections' one active row — what the rebuilt sections
/// carry after a focus change or a workspace switch.
fn set_active(sections: &mut [SidebarSection], id: &SidebarRowId) {
    for row in sections
        .iter_mut()
        .flat_map(|section| section.rows.iter_mut())
    {
        row.active = &row.id == id;
    }
}

/// The panel keeps its active row in view: focusing a pane whose agent
/// row is scrolled out of view scrolls the agents list the least that
/// shows the row — it lands on the list's last row — and moves nothing
/// else.
#[test]
fn focusing_an_agent_row_scrolled_out_of_view_scrolls_the_list_to_it() {
    let (_, _conn, mut session, mut sections) = overflowing_sidebar("sidebar-follow-agent");
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(0, 8),
        "the list opens at its top"
    );
    set_active(&mut sections, &SidebarRowId::Pane(19));
    session.renderer.set_sidebar_sections(Some(sections));
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(12, 8),
        "the list scrolled until the focused agent's row shows, on its last row"
    );
    assert_eq!(
        area_rows(&session, 1, 10),
        workspace_rows(0, 10),
        "the other list did not move"
    );
}

/// A workspace switch on a scrolled workspace list does the same: the
/// new workspace's row — here above the page the reader had scrolled to
/// — comes back into view on the list's first row.
#[test]
fn a_workspace_switch_on_a_scrolled_list_scrolls_the_new_workspace_into_view() {
    let (_, mut conn, mut session, mut sections) = overflowing_sidebar("sidebar-follow-workspace");
    for _ in 0..20 {
        wheel(&mut session, &mut conn, 3, 2, true);
    }
    assert_eq!(
        area_rows(&session, 1, 10),
        workspace_rows(10, 10),
        "the reader scrolled the list to its last page"
    );
    set_active(&mut sections, &SidebarRowId::Workspace("+0".into()));
    session.renderer.set_sidebar_sections(Some(sections));
    assert_eq!(
        area_rows(&session, 1, 10),
        workspace_rows(0, 10),
        "the switch scrolled the list back to the new workspace's row"
    );
}

/// An active row that already shows moves nothing: the list is not
/// re-centered on it, nor is the row walked to an edge.
#[test]
fn an_active_row_already_in_view_leaves_the_list_alone() {
    let (_, mut conn, mut session, mut sections) = overflowing_sidebar("sidebar-follow-inview");
    wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, true);
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(3, 8),
        "the reader scrolled the list one notch"
    );
    // The fifth agent sits on the page's second row — in view, off-center.
    set_active(&mut sections, &SidebarRowId::Pane(4));
    session.renderer.set_sidebar_sections(Some(sections));
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(3, 8),
        "the row was already showing: the list did not move"
    );
}

/// A multi-line entry comes into view whole, on the panel's first
/// install too: both of its lines show, the entry's last line on the
/// list's last row.
#[test]
fn a_multi_line_active_entry_scrolls_fully_into_view() {
    let (_rx, _conn) = recording_conn("sidebar-follow-multiline");
    let mut session = WindowSession::new(80, 24);
    show_sidebar(&mut session);
    let mut sections = vec![SidebarSection {
        title: "agents",
        rows: (0..20)
            .map(|n| arow(n, None, "agent", "working", false))
            .collect(),
    }];
    set_active(&mut sections, &SidebarRowId::Pane(9));
    session.renderer.set_sidebar_sections(Some(sections));
    let expected: Vec<Option<SidebarRowId>> = pane_rows(6, 4)
        .into_iter()
        .flat_map(|id| [id.clone(), id])
        .collect();
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        expected,
        "twenty two-line entries, the tenth active: its two lines fill the list's last two rows"
    );
}

/// Following rides the active row's identity, not the rebuild: a roster
/// refresh that keeps the same focused agent — even one that moves its
/// row — leaves the list exactly where the reader scrolled it.
#[test]
fn a_rebuild_that_keeps_the_active_row_leaves_a_scrolled_list_where_it_is() {
    let (_, mut conn, mut session, mut sections) = overflowing_sidebar("sidebar-follow-keep");
    set_active(&mut sections, &SidebarRowId::Pane(19));
    session
        .renderer
        .set_sidebar_sections(Some(sections.clone()));
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(12, 8),
        "the focused agent's row was followed into view"
    );
    // The reader scrolls back to the top to read another agent.
    for _ in 0..10 {
        wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, false);
    }
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(0, 8),
        "the reader's position: the top of the list"
    );
    // The roster refresh: the first agent left (every row moves up one)
    // and another was renamed — the focused agent is still the active row.
    sections[1].rows.remove(0);
    sections[1].rows[3].label = "renamed".into();
    session.renderer.set_sidebar_sections(Some(sections));
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(1, 8),
        "the offset stayed where the reader left it: the row that took the first slot shows first"
    );
}

/// Collapsing to the rail drops the sections (the strip's width changed)
/// and the roster reply reinstalls them: that is no change of active row,
/// so a list the reader scrolled stays where it was, there and back.
#[test]
fn collapsing_to_the_rail_and_back_keeps_a_scrolled_list_where_it_was() {
    let (_, mut conn, mut session, mut sections) = overflowing_sidebar("sidebar-follow-rail");
    set_active(&mut sections, &SidebarRowId::Pane(19));
    session
        .renderer
        .set_sidebar_sections(Some(sections.clone()));
    for _ in 0..10 {
        wheel(&mut session, &mut conn, 3, AGENTS_TOP + 4, false);
    }
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(0, 8),
        "the reader's position: the top of the list"
    );
    for _ in 0..2 {
        session.toggle_sidebar_collapse(&mut conn);
        session
            .renderer
            .set_sidebar_sections(Some(sections.clone()));
    }
    assert_eq!(
        area_rows(&session, AGENTS_TOP + 1, 8),
        pane_rows(0, 8),
        "the list is where the reader left it after the round trip"
    );
}
