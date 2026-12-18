//! Cell borders on the host (config `cell-borders`): the frame's pen
//! emission through a capturing sink, the host-support and setting gates,
//! border-only changes, the pen never reaching a chrome cell, and the
//! settings row.

use super::*;
use par_term_emu_core::cell_borders::{
    encode_paint, encode_pen_transition, BorderChange, BorderSegments, BorderSet, BorderStroke,
    CellBorderFeatures,
};

/// A sink capturing the ENCODED frame bytes (the host's view), so the
/// pen commands can be read and replayed.
#[derive(Default)]
struct EncodingSink {
    out: String,
    frames: usize,
}

impl FlushSink for EncodingSink {
    fn flush(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        borders: &[(u32, CellBorder)],
        links: &[(u32, super::super::hyperlinks::CellLink)],
    ) {
        self.out.push_str(&super::super::cell_borders::encode_frame(
            diff, borders, links,
        ));
        self.frames += 1;
    }
    fn repaint_all(&mut self) {}
    fn place_cursor(&mut self, _cursor: Option<(u16, u16, CursorStyle)>) {}
    fn write_raw(&mut self, bytes: &[u8]) {
        self.out.push_str(&String::from_utf8_lossy(bytes));
    }
}

/// A top-edge stroke of the teal the reference gallery uses, width 16.
fn top_stroke() -> BorderStroke {
    BorderStroke {
        width: 16,
        color: par_term_emu_core::cell_borders::BorderColor::Rgb(0x0080_c5b7),
        ..BorderStroke::EMPTY
    }
}

/// `segment` painted as a centred outline over the `cols` cells from the
/// cursor: the pane bytes an application draws a line with.
fn paint(mask: BorderSegments, rows: u16, cols: u16) -> Vec<u8> {
    encode_paint(
        BorderChange::Segments {
            mask,
            stroke: top_stroke(),
        },
        rows,
        cols,
    )
    .into_bytes()
}

/// The pane bytes `pen;…` then `text`: an application underlining a
/// word with the pen.
fn pen_then(mask: BorderSegments, text: &str) -> Vec<u8> {
    let mut set = BorderSet::EMPTY;
    set.set_stroke(mask, top_stroke());
    let mut bytes = encode_pen_transition(BorderSet::EMPTY, set).into_bytes();
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

/// Every frame cell of `bytes` replayed into a border-aware terminal that
/// carries a border, as `(x, y, set)`, plus the terminal's pen at the end.
fn bordered_cells(
    bytes: &str,
    width: usize,
    height: usize,
) -> (Vec<(u16, u16, BorderSet)>, BorderSet) {
    let mut term = Terminal::new(width, height);
    term.set_cell_borders(true);
    term.process(bytes.as_bytes());
    let store = term.border_store();
    let mut cells = Vec::new();
    for row in 0..height {
        for col in 0..width {
            let id = term.active_grid().get(col, row).unwrap().border_id();
            let set = store.get(id);
            if !set.is_empty() {
                cells.push((col as u16, row as u16, set));
            }
        }
    }
    (cells, term.border_pen())
}

/// Pane 1's content view in a two-pane 80x24 session: the left 40 columns
/// under the tab strip, above the status row.
fn in_left_pane(x: u16, y: u16) -> bool {
    x < 40 && (1..23).contains(&y)
}

/// The frame emits pen commands only once the host answered support and
/// the setting allows: an unsupported host (or `off`) gets the plain
/// frame; a supporting one gets the pen after the SGR and before the
/// symbol, a pen-clear before an unbordered cell, and a reset at the
/// end; a border-only change re-emits its cell; no chrome cell ever
/// carries a border; the setting turns it off live and the panes repaint
/// bare.
#[test]
fn frame_pens_borders_only_with_host_support_and_the_setting() {
    let (_rx, mut conn) = recording_conn("cellborders");
    let mut session = WindowSession::new(80, 24);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    session
        .renderer
        .feed_output(1, &pen_then(BorderSegments::BOTTOM, "ab"));
    let mut sink = EncodingSink::default();

    session.frame(&mut sink);
    assert!(
        !sink.out.contains("cell-border"),
        "no host answer: the plain frame: {:?}",
        sink.out
    );
    let (cells, _) = bordered_cells(&sink.out, 80, 24);
    assert!(cells.is_empty(), "nothing bordered: {cells:?}");
    sink.out.clear();

    // The probe's answer: the next frame pens what the pane already holds.
    session.observe_host_borders(&mut conn, Some(CellBorderFeatures::REQUIRED));
    assert!(session.borders.emits());
    session.frame(&mut sink);
    let sgr = sink.out.find("\x1b[0m").expect("the style run");
    let pen = sink.out.find("cell-border;pen;").expect("the pen");
    let a = sink.out.find('a').expect("the symbol");
    assert!(sgr < pen && pen < a, "SGR, pen, symbol: {:?}", sink.out);
    let underlined = bordered_cells(&sink.out, 80, 24).0[0].2;
    assert!(
        sink.out.contains(&format!(
            "ab{}",
            encode_pen_transition(underlined, BorderSet::EMPTY)
        )),
        "the pen clears ahead of the first unbordered cell: {:?}",
        sink.out
    );
    let (cells, pen_after) = bordered_cells(&sink.out, 80, 24);
    assert_eq!(
        pen_after,
        BorderSet::EMPTY,
        "the pen is empty after the frame"
    );
    let underlined: Vec<(u16, u16)> = cells.iter().map(|(x, y, _)| (*x, *y)).collect();
    assert_eq!(
        underlined,
        vec![(0, 1), (1, 1)],
        "ab underlined at pane row 0"
    );

    // A border-only change: a top edge painted over the same text. The
    // cells did not change; the frame must still re-emit them.
    sink.out.clear();
    session.renderer.feed_output(
        1,
        &format!(
            "\x1b[1;1H{}",
            String::from_utf8_lossy(&paint(BorderSegments::TOP, 1, 2))
        )
        .into_bytes(),
    );
    session.frame(&mut sink);
    assert!(
        sink.out.contains("cell-border;pen;"),
        "{}",
        sink.out.escape_debug()
    );
    let (cells, _) = bordered_cells(&sink.out, 80, 24);
    assert_eq!(cells.len(), 2, "both cells re-emitted: {cells:?}");
    assert!(cells
        .iter()
        .all(|(_, _, set)| set.stroke(BorderSegments::TOP) == top_stroke()));
    assert!(cells
        .iter()
        .all(|(_, _, set)| set.stroke(BorderSegments::BOTTOM) == top_stroke()));
    // Chrome cells never carry a border: everything bordered lies in
    // pane 1's content view.
    assert!(
        cells.iter().all(|(x, y, _)| in_left_pane(*x, *y)),
        "{cells:?}"
    );

    // A quiet frame writes nothing.
    sink.out.clear();
    session.frame(&mut sink);
    assert!(sink.out.is_empty(), "{}", sink.out.escape_debug());

    // `off` live: the panes repaint bare and nothing is pens anything.
    session.set_cell_borders("off");
    session.frame(&mut sink);
    let (cells, _) = bordered_cells(&sink.out, 80, 24);
    assert!(
        !sink.out.contains("cell-border"),
        "{}",
        sink.out.escape_debug()
    );
    assert!(cells.is_empty(), "repainted bare: {cells:?}");
    assert!(!session.borders.emits());

    // `auto` again with the host's answer still on record: back on.
    session.set_cell_borders("auto");
    session.frame(&mut sink);
    assert!(
        sink.out.contains("cell-border;pen;"),
        "{}",
        sink.out.escape_debug()
    );
    assert!(session.borders.emits());
}

/// The settings dialog's general tab carries `cell borders` (the
/// CLAUDE.md rule: every TUI `[client]` key is editable there): Enter
/// cycles the choice, writes the key, and the reload applies it live.
#[test]
fn settings_row_cycles_cell_borders_live() {
    let (_rx, mut conn, mut session) = command_menu_session("cellborderssettings");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t");
    // The general tab scrolls — reach the row before asserting.
    session.route_stdin_bytes(&mut conn, b"jjjjjjjjjj");
    let rows = overlay_text(&session);
    assert!(
        rows.iter()
            .any(|r| r.contains("cell borders") && r.contains("auto")),
        "the row shows the default in force: {rows:#?}"
    );
    // `on` is saved, but still requires a host answer.
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("cell-borders = \"on\""), "{written}");
    assert_eq!(session.borders.setting, "on");
    assert!(!session.borders.emits());
}

/// The renderer's own gate: the diff includes border-only changes only
/// while emission is on, and a wide glyph's pen comes from both cells.
#[test]
fn renderer_diffs_border_only_changes_only_while_emitting() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(1, &pen_then(BorderSegments::BOTTOM, "ab"));
    let first = renderer.render_frame();
    assert!(first.iter().any(|(_, _, c)| c.symbol() == "a"));
    let borders = renderer.frame_borders(&first);
    assert!(borders.is_empty(), "off: nothing resolves");
    renderer.feed_output(
        1,
        &format!(
            "\x1b[1;1H{}",
            String::from_utf8_lossy(&paint(BorderSegments::TOP, 1, 1))
        )
        .into_bytes(),
    );
    assert!(
        renderer.render_frame().is_empty(),
        "a border-only change is invisible while off"
    );

    renderer.set_cell_borders(true);
    let all = renderer.render_frame();
    let borders = renderer.frame_borders(&all);
    assert_eq!(borders.len(), 2, "both bordered cells resolve");
    let a = all.iter().position(|(_, _, c)| c.symbol() == "a").unwrap();
    assert_eq!(borders[0].0 as usize, a);
    renderer.feed_output(
        1,
        &format!(
            "\x1b[1;1H{}",
            String::from_utf8_lossy(&paint(BorderSegments::LEFT, 1, 1))
        )
        .into_bytes(),
    );
    let changed = renderer.render_frame();
    assert_eq!(changed.len(), 1, "only the cell whose border changed");
    assert_eq!(changed[0].2.symbol(), "a");
    assert!(renderer.render_frame().is_empty(), "quiet afterwards");
}
