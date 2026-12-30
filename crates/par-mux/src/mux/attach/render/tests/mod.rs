//! Render-mode unit tests: the renderer, emulator, and frame-flush suites,
//! plus the scripted-daemon helpers the session and chord suites share.

use super::input_route::keyboard::*;
use super::input_route::mouse::*;
use super::modal_menu::*;
use super::renderer::{
    collect_boundaries, group_boundaries, map_color, pane_in_direction, BoundaryCell, PaneDir,
};
use super::session::*;
use super::*;
use crate::mux::attach::input::SgrMouse;
use crate::mux::attach::layout::{parse_layout, parse_layout_triple};
use crate::mux::attach::panels::{SidebarRow, SidebarRowId};
use crate::mux::attach::ManagementKey;
use par_term_emu_core::color::{Color as CoreColor, NamedColor};
use par_term_emu_core::keyboard::TermKey;
use par_term_emu_core::keyboard::TermKeyEvent;
use par_term_emu_core::terminal::Terminal;
use ratatui::buffer::CellDiffOption;
use ratatui::style::Modifier as RtModifier;
use std::io::BufRead as _;
use std::io::Write as _;

mod border_colors;
mod cell_borders;
mod chords;
mod copy_mode_tests;
mod hyperlinks;
mod kitty;
mod pane_cells;
mod popup;
mod replay_retry;
mod scrollback_edit;
mod session_background;
mod session_display_options;
mod session_dividers;
mod session_focus_pane;
mod session_frame_tabs;
mod session_layouts;
mod session_menus;
mod session_notifications;
mod session_paste_options;
mod session_refit_replay;
mod session_reflow;
mod session_resize_replay;
mod session_roster_sidebar;
mod session_seed_push;
mod session_seed_teardown;
mod session_settings;
mod session_sidebar_borders;
mod session_small_sizes;
mod session_stalled_daemon;
mod session_status_snapshot;
mod session_strip;
mod session_themes;

/// The daemon's actual render output for a 50/50 vertical split of an
/// 80x24 window (LayoutTree::render's collapsed N-ary form), matching
/// src/mux/layout.rs's own test expectations.
const TWO_PANE_LAYOUT: &str = "0000,80x24,0,0{40x24,0,0,1,40x24,40,0,2}";

/// Card 01a11c5b's invariant: for every chrome combination and pane size,
/// the painted content view's area equals the emulator grid AND the PTY
/// grid the daemon sizes (`PaneChrome::pty_size` in `sync_pane_sizes`) —
/// paint, mouse/cursor mapping, and the program's own idea of its size
/// are one interior. The single exception is a pane whose gutter eats its
/// only column: the view is 0 wide while a PTY floors at 1.
#[test]
fn content_view_area_equals_the_pty_grid_in_every_combination() {
    for border in [false, true] {
        for gutter in [false, true] {
            for gap in [0u16, 1, 2, 5] {
                for (width, height) in [(80, 22), (40, 11), (3, 3), (2, 9), (9, 2), (1, 1), (5, 4)]
                {
                    let mut renderer = PaneRenderer::new(100, 30, Glyphs::Boxes);
                    renderer.set_pane_borders(border);
                    renderer.set_scrollbar_gutter(gutter);
                    renderer.set_pane_gaps(gap);
                    renderer.set_reserved_chrome(true);
                    let rect = PaneRect {
                        pane: 1,
                        x: 0,
                        y: 0,
                        width,
                        height,
                    };
                    renderer.apply_layout(vec![rect]);
                    let (_, _, view_w, view_h) = renderer.content_view(&rect);
                    let pty = renderer.chrome().pty_size(width, height);
                    let emulator = renderer.emulators[&1].terminal().size();
                    let case =
                        format!("border={border} gutter={gutter} gap={gap} {width}x{height}");
                    assert_eq!(
                        emulator,
                        (usize::from(pty.0), usize::from(pty.1)),
                        "{case}: emulator mirrors the PTY"
                    );
                    if view_w == 0 {
                        assert!(gutter && pty.0 == 1, "{case}: only the gutter edge case");
                        continue;
                    }
                    assert_eq!((view_w, view_h), pty, "{case}: painted view == PTY grid");
                }
            }
        }
    }
}

/// Without a reserving daemon (no `chrome` feature) the emulators keep
/// mirroring the full rect, exactly the pre-declaration behavior.
#[test]
fn unreserved_chrome_keeps_full_rect_emulators() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Boxes);
    renderer.set_pane_borders(true);
    let rect = PaneRect {
        pane: 1,
        x: 0,
        y: 0,
        width: 80,
        height: 22,
    };
    renderer.apply_layout(vec![rect]);
    assert_eq!(renderer.emulators[&1].terminal().size(), (80, 22));
    // A reserving daemon re-fits the live emulator to the interior.
    renderer.set_reserved_chrome(true);
    assert_eq!(renderer.emulators[&1].terminal().size(), (78, 20));
    // A runtime border toggle re-fits again.
    renderer.set_pane_borders(false);
    assert_eq!(renderer.emulators[&1].terminal().size(), (80, 22));
}

/// A window smaller than the client's frame (the daemon sized it to a
/// smaller attached client) pads the rest of the content area with dim
/// `.` cells, as tmux does; a window that fills the frame paints none.
#[test]
fn a_window_smaller_than_the_frame_pads_with_dots() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(vec![PaneRect {
        pane: 1,
        x: 0,
        y: 0,
        width: 50,
        height: 10,
    }]);
    renderer.feed_output(1, b"HELLO");
    renderer.render_frame();
    let symbol = |x: u16, y: u16| renderer.frames.buffer[(x, y)].symbol().to_string();
    assert_eq!(symbol(0, 0), "H", "the window keeps its cells");
    assert_eq!(symbol(49, 9), " ", "the window's last cell is not padding");
    assert_eq!(symbol(50, 0), ".", "right of the window");
    assert_eq!(symbol(0, 10), ".", "below the window");
    assert_eq!(symbol(79, 23), ".", "the far corner");
    assert!(renderer.frames.buffer[(50, 0)]
        .modifier
        .contains(ratatui::style::Modifier::DIM));

    renderer.apply_layout(vec![PaneRect {
        pane: 1,
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    }]);
    renderer.render_frame();
    let dots = (0..24u16)
        .flat_map(|y| (0..80u16).map(move |x| (x, y)))
        .filter(|&(x, y)| renderer.frames.buffer[(x, y)].symbol() == ".")
        .count();
    assert_eq!(dots, 0, "a full-size window pads nothing");
}

/// Criterion 2: two panes fed distinct content render at the rects
/// the daemon's layout names — pane 1's bytes land in cols 0..40,
/// pane 2's in cols 40..80, same rows.
#[test]
fn two_pane_split_renders_at_daemon_rects() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);

    // Pane 1: "LEFT", pane 2: "RIGHT" — through their real emulators,
    // the same bytes a replay/%output carries.
    renderer.feed_output(1, b"LEFT\r\n");
    renderer.feed_output(2, b"RIGHT\r\n");
    assert!(renderer.needs_frame());
    let diff = renderer.render_frame();
    assert!(!diff.is_empty());
    assert!(!renderer.needs_frame(), "frame cleared the dirty flag");

    let buffer_text = |x: u16, y: u16, n: u16| -> String {
        (x..x + n)
            .map(|col| renderer.frames.buffer[(col, y)].symbol())
            .collect()
    };
    assert_eq!(buffer_text(0, 0, 4), "LEFT");
    assert_eq!(buffer_text(40, 0, 5), "RIGHT");

    // The dividers: one vertical boundary at col 39 across the row
    // overlap, drawn as UTF-8 box drawing.
    assert_eq!(renderer.frames.buffer[(39, 0)].symbol(), "│");
    assert_eq!(renderer.frames.buffer[(39, 23)].symbol(), "│");
    // No horizontal dividers in this layout.
    assert_eq!(renderer.frames.buffer[(10, 11)].symbol(), " ");
}

#[test]
fn repeated_dirty_frames_keep_each_pane_at_its_layout_rect() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);

    renderer.feed_output(1, b"left-1\r\n");
    renderer.feed_output(2, b"right-1\r\n");
    renderer.render_frame();
    renderer.feed_output(1, "le\u{301}Xo\u{302}\r\n".as_bytes());
    renderer.feed_output(2, b"right-2\r\n");
    assert!(!renderer.render_frame().is_empty());

    assert_eq!(renderer.cell(0, 1).expect("left cell").symbol(), "l");
    assert_eq!(renderer.cell(1, 1).unwrap().symbol(), "e\u{301}");
    assert_eq!(renderer.cell(2, 1).unwrap().symbol(), "X");
    assert_eq!(renderer.cell(3, 1).unwrap().symbol(), "o\u{302}");
    assert_eq!(renderer.cell(40, 1).expect("right cell").symbol(), "r");
    assert_eq!(renderer.cell(39, 0).expect("divider").symbol(), "│");
}

/// Cell mapping: styled bytes (`capture-pane -e` equivalent — the
/// emulator saw the same SGR the -e capture encodes) map to the
/// ratatui cell with fg/bg/attrs intact, truecolor passing through.
#[test]
fn styled_cells_map_fg_bg_and_attrs() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    // Bold truecolor text on SGR-44 blue — exactly what capture-pane
    // -e would carry back as escape bytes.
    renderer.feed_output(1, b"\x1b[1;38;2;10;20;30;44mAB\x1b[0m normal \r\n");
    renderer.render_frame();

    let a = &renderer.frames.buffer[(0, 0)];
    assert_eq!(a.symbol(), "A");
    assert_eq!(a.fg, RtColor::Rgb(10, 20, 30), "truecolor fg passthrough");
    assert_eq!(a.bg, RtColor::Indexed(4), "SGR 44 -> indexed blue bg");
    assert!(a.modifier.contains(RtModifier::BOLD));

    let n = &renderer.frames.buffer[(3, 0)];
    assert_eq!(n.symbol(), "n");
    assert_eq!(n.fg, RtColor::Indexed(7), "post-reset default fg");
}

/// Criterion 3: an output flood between two frames coalesces into one
/// frame — the dirty flag is set-once, the first render consumes it,
/// and the second render diffs empty.
#[test]
fn output_flood_coalesces_at_frame_cadence() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.render_frame(); // settle the layout frame

    // 1000 floods of one line each — a realistic `cat bigfile` burst.
    for i in 0..1000 {
        renderer.feed_output(1, format!("line {i}\r\n").as_bytes());
    }
    renderer.feed_output(2, b"tail\r\n");
    assert!(renderer.needs_frame());

    let diff = renderer.render_frame();
    assert!(
        !diff.is_empty(),
        "the flood's final state reaches the frame"
    );
    assert!(!renderer.needs_frame(), "one frame consumed the flood");
    assert_eq!(
        renderer.render_frame(),
        Vec::new(),
        "the second frame is a no-op — no unbounded redraws"
    );
    // The flood scrolled 1000 lines through 24 rows: the last line
    // written ("line 999" at row 23) moved up one row when its \r\n
    // scrolled the grid, leaving row 22 as the final text row.
    let last = (0..6)
        .map(|c| renderer.frames.buffer[(c, 22)].symbol())
        .collect::<String>();
    assert_eq!(last, "line 9");
}

/// Zoomed windows: the Z-flag triple's visible layout is the zoomed
/// pane alone, full-window; unzooming restores the split and keeps
/// surviving emulators' grids.
#[test]
fn zoomed_triple_renders_one_full_window_pane() {
    let layout =
        crate::mux::attach::layout::parse_layout_triple(TWO_PANE_LAYOUT, "0000,80x24,0,0,2", "Z")
            .expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.feed_output(2, b"ZOOMED\r\n");
    renderer.render_frame();

    let zoomed = (0..6)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(zoomed, "ZOOMED");
    assert_eq!(renderer.layout().len(), 1, "one visible pane while zoomed");

    // Unzoom: the split layout returns and pane 2's grid survives
    // (its emulator was kept, not dropped).
    let split = parse_layout_triple(TWO_PANE_LAYOUT, TWO_PANE_LAYOUT, "").expect("parses");
    renderer.apply_layout(split);
    renderer.feed_output(1, b"LEFT\r\n");
    renderer.render_frame();
    let left = (0..6)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(left, "LEFT  ", "pane 1 on the left half");
    let right = (40..46)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(right, "ZOOMED", "pane 2 kept its grid through the zoom");
}

/// The ` Z ` cue follows the daemon's per-window zoom truth: another
/// client's `resize-pane -Z` reaches this one only as a `Z`-flagged
/// `%layout-change`, so the event (not the local chord alone) sets and
/// clears the cue — even when the geometry is unchanged (a one-pane
/// window zooms to the same rect) — and another window's zoom never
/// touches it.
#[test]
fn layout_change_flags_drive_the_zoom_cue_for_the_shown_window_only() {
    let mut session = WindowSession::new(80, 25);
    session.window = "@0".to_string();
    let change = |window: &str, flags: &str| TmuxNotification::LayoutChange {
        window_id: window.to_string(),
        window_layout: TWO_PANE_LAYOUT.to_string(),
        window_visible_layout: if flags == "Z" {
            "0000,80x24,0,0,2".to_string()
        } else {
            TWO_PANE_LAYOUT.to_string()
        },
        window_raw_flags: flags.to_string(),
    };

    session.handle_event(change("@0", "Z"));
    assert!(
        session.zoomed,
        "a Z-flagged layout for the shown window sets the cue"
    );

    session.handle_event(change("@1", ""));
    assert!(
        session.zoomed,
        "another window's layout leaves the cue alone"
    );

    session.handle_event(change("@0", ""));
    assert!(!session.zoomed, "an unflagged layout clears the cue");

    session.handle_event(change("@1", "Z"));
    assert!(!session.zoomed, "another window's zoom never sets the cue");

    // Unchanged geometry (the layout already applied) still flips it.
    let single = "0000,80x24,0,0,1";
    let one_pane = |flags: &str| TmuxNotification::LayoutChange {
        window_id: "@0".to_string(),
        window_layout: single.to_string(),
        window_visible_layout: single.to_string(),
        window_raw_flags: flags.to_string(),
    };
    session
        .renderer
        .apply_layout(parse_layout(single).expect("parses"));
    session.handle_event(one_pane("Z"));
    assert!(session.zoomed, "a same-geometry zoom still sets the cue");
    session.handle_event(one_pane(""));
    assert!(
        !session.zoomed,
        "a same-geometry unzoom still clears the cue"
    );
}

/// Pane membership changes drop only the gone panes' emulators.
#[test]
fn layout_change_drops_departed_panes() {
    let two = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(two);
    renderer.feed_output(1, b"keep\r\n");
    renderer.render_frame();

    // Pane 1 closes: the layout collapses to pane 2 alone.
    let one = parse_layout("0000,80x24,0,0,2").expect("parses");
    renderer.apply_layout(one);
    renderer.render_frame();
    let solo = (0..4)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(solo, "    ", "pane 2's grid is empty here");
    assert!(renderer.focused().is_some());

    // Back to two panes: pane 1's emulator was dropped with its
    // membership, so its old content does not return.
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).unwrap());
    renderer.render_frame();
    let back = (0..4)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(back, "    ");
}

/// Ascii glyphs: the ACS fallback spells dividers with | - +.
#[test]
fn ascii_glyphs_fallback() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Ascii);
    renderer.apply_layout(layout);
    renderer.render_frame();
    assert_eq!(renderer.frames.buffer[(39, 0)].symbol(), "|");
}

/// Focus: the focused pane's boundary dividers are bold, the others
/// dim; focusing an absent pane changes nothing. The 3-pane N-ary
/// layout has two boundaries — at cols 29 and 59 — so the unfocused
/// one is observable.
/// The stacked-split regression: a horizontal boundary paints the
/// horizontal glyph along the overlap (the halves wave grouped
/// horizontal cells by the along-axis and the bounds check then
/// skipped them — the manual-pass report).
#[test]
fn horizontal_dividers_paint_on_stacked_splits() {
    const STACKED: &str = "0000,80x24,0,0[80x12,0,0,1,80x12,0,12,2]";
    let layout = parse_layout(STACKED).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.render_frame();
    let y = 11u16; // the top pane's last row — the boundary cell
    for x in (0..80u16).step_by(7) {
        assert_eq!(
            renderer.frames.buffer[(x, y)].symbol(),
            "─",
            "the stacked split's horizontal divider paints at column {x}"
        );
    }
    // And nothing transposed: a mid-pane column keeps its content.
    assert_ne!(
        renderer.frames.buffer[(11, 3)].symbol(),
        "─",
        "no transposed vertical streak at the boundary row's coordinate"
    );
}

/// The prefix+arrow navigation: the nearest pane strictly in the
/// direction wins; an edge is `None`.
#[test]
fn pane_in_direction_picks_the_nearest_pane_in_the_direction() {
    const MIXED: &str = "0000,90x24,0,0{30x24,0,0,1,60x24,30,0[60x12,30,0,2,60x12,30,12,3]}";
    let rects = parse_layout(MIXED).expect("parses");
    assert_eq!(pane_in_direction(&rects, 1, PaneDir::Right), Some(2));
    assert_eq!(pane_in_direction(&rects, 3, PaneDir::Up), Some(2));
    assert_eq!(pane_in_direction(&rects, 2, PaneDir::Down), Some(3));
    assert_eq!(pane_in_direction(&rects, 2, PaneDir::Left), Some(1));
    assert_eq!(pane_in_direction(&rects, 1, PaneDir::Left), None);
}

/// The tmux half rule across a three-pane side-by-side row: the
/// shared divider's half nearer the focus highlights, the other
/// stays dim.
#[test]
fn focus_highlights_adjacent_dividers() {
    const THREE_PANE: &str = "0000,90x24,0,0{30x24,0,0,1,30x24,30,0,2,30x24,60,0,3}";
    let layout = parse_layout(THREE_PANE).expect("parses");
    let mut renderer = PaneRenderer::new(90, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.focus(1);
    renderer.render_frame();
    assert!(
        renderer.frames.buffer[(29, 0)]
            .modifier
            .contains(RtModifier::BOLD),
        "focused pane 1's right divider is bold"
    );
    assert!(
        renderer.frames.buffer[(59, 0)]
            .modifier
            .contains(RtModifier::DIM),
        "the pane2|pane3 divider (no focused neighbor) is dim"
    );

    renderer.focus(2);
    renderer.mark_all_dirty();
    renderer.render_frame();
    // The middle pane is the RIGHT side of the 1|2 boundary (bottom
    // half highlights) and the LEFT side of the 2|3 boundary (top
    // half highlights).
    assert!(
        renderer.frames.buffer[(29, 23)]
            .modifier
            .contains(RtModifier::BOLD),
        "moving focus to pane 2: the 1|2 divider's bottom half highlights"
    );
    assert!(
        renderer.frames.buffer[(29, 0)]
            .modifier
            .contains(RtModifier::DIM),
        "moving focus to pane 2: the 1|2 divider's top half stays dim"
    );
    assert!(
        renderer.frames.buffer[(59, 0)]
            .modifier
            .contains(RtModifier::BOLD),
        "moving focus to pane 2: the 2|3 divider's top half highlights"
    );

    // An absent pane is ignored.
    renderer.focus(99);
    assert_eq!(renderer.focused(), Some(2));
}

/// SEC-209: the render chrome's border label strips control characters
/// from both sources — the daemon's title reply and the mirror's own OSC
/// 0/2 title.
#[test]
fn border_label_strips_control_characters() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    renderer.feed_output(1, b"\x1b]2;osc\x7ftitle\x07");
    assert_eq!(renderer.border_label(1), "osctitle");
    renderer.set_user_title(2, "u\x1b[2Jt");
    assert_eq!(renderer.border_label(2), "u[2Jt");
}

/// Wide characters: a CJK cell occupies its rect cell and marks the
/// right spacer skip, and the neighbor's content still lands.
#[test]
fn wide_chars_mark_their_spacer() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.feed_output(1, "世X\r\n".as_bytes());
    renderer.render_frame();
    assert_eq!(renderer.frames.buffer[(0, 0)].symbol(), "世");
    assert_eq!(
        renderer.frames.buffer[(1, 0)].diff_option,
        CellDiffOption::Skip,
        "wide-char spacer is skip"
    );
    assert_eq!(renderer.frames.buffer[(2, 0)].symbol(), "X");
}

/// An empty layout list is a caller contract violation and asserts.
#[test]
#[should_panic(expected = "at least one pane")]
fn empty_layout_asserts() {
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(Vec::new());
}

/// Combining marks ride the symbol: e + U+0301 lands as ONE cell carrying
/// the decomposed grapheme verbatim (PM-026: storage never composes).
#[test]
fn combining_marks_join_the_symbol() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.feed_output(1, "e\u{0301}x\r\n".as_bytes());
    renderer.render_frame();
    assert_eq!(renderer.frames.buffer[(0, 0)].symbol(), "e\u{0301}");
    assert_eq!(renderer.frames.buffer[(1, 0)].symbol(), "x");
}

/// Criterion 3 (client side): a wheel-up over a pane that does NOT own
/// the mouse scrolls the pane's client view into its scrollback — the
/// rect's top rows show the newest history lines, and the live screen
/// shifts down. A pane that DOES own the mouse leaves the scroll at 0
/// (its wheel is forwarded instead).
#[test]
fn wheel_scrolls_client_scrollback_when_pane_has_no_mouse_mode() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.render_frame(); // settle

    // Pane 1 floods 30 lines through its 24-row pane: the overflow
    // lands in scrollback, the rest stays on screen.
    for i in 0..30 {
        renderer.feed_output(1, format!("hist-{i:02}\r\n").as_bytes());
    }
    renderer.render_frame();

    // The view's authority BEFORE scrolling: a snapshot of the grid.
    let grid = renderer.pane_terminal(1).unwrap().active_grid().clone();
    let len = grid.scrollback_len();
    let offset = 3usize;
    let line_text = |cells: &[par_term_emu_core::cell::Cell]| -> String {
        cells
            .iter()
            .take(8)
            .map(|c| c.c().to_string())
            .collect::<String>()
    };
    let expected_top = line_text(grid.scrollback_line(len - offset).expect("history"));

    // Wheel up 3 over pane 1 (any point of its rect): offset 3.
    assert!(renderer.wheel_scroll(10, 5, 3));
    renderer.render_frame();
    // View row 0 now shows the newest unscrolled-back history line.
    let top: String = (0..8)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(top, expected_top, "the top row scrolled into history");

    // Wheel down returns to the live view: row 0 shows live row 0.
    assert!(renderer.wheel_scroll(10, 5, -3));
    renderer.render_frame();
    let painted: String = (0..8)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    let live = line_text(grid.row(0).expect("live row"));
    assert_eq!(painted, live, "back at the live view");
}

/// The defect behind "omp under par-mux: wheel scrolls up and instantly
/// snaps back": a wheel-scrolled view must ARM the scroll hold, so a
/// pane that keeps writing (omp's streaming chat, a log tail) cannot
/// swallow the scroll within one output tick. The hold pins the view to
/// its content — the offset grows by the lines the pane pushes — and
/// scrolling back to the bottom releases it.
#[test]
fn wheel_scrolled_view_holds_against_pane_output() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    for i in 0..30 {
        renderer.feed_output(1, format!("hist-{i:02}\r\n").as_bytes());
    }
    renderer.render_frame();

    // Wheel up 3: the view is off live and held.
    assert!(renderer.wheel_scroll(10, 5, 3));
    assert_eq!(renderer.scroll_offset_of(1), 3);
    // The pinned content: the newest 3-from-bottom history line.
    let grid = renderer.pane_terminal(1).unwrap().active_grid().clone();
    let len = grid.scrollback_len();
    let line_text = |cells: &[par_term_emu_core::cell::Cell]| -> String {
        cells
            .iter()
            .take(8)
            .map(|c| c.c().to_string())
            .collect::<String>()
    };
    let pinned_top = line_text(grid.scrollback_line(len - 3).expect("history"));

    // Pane output while the wheel holds the view: the offset follows
    // the pushed lines, the view shows the SAME content.
    renderer.feed_output(1, b"stream-1\r\nstream-2\r\n");
    assert_eq!(
        renderer.scroll_offset_of(1),
        5,
        "the wheel-held view survives output, pinned to content"
    );
    renderer.render_frame();
    let top: String = (0..8)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect::<String>();
    assert_eq!(top, pinned_top, "the pinned content did not move");

    // Wheel back down to live releases the hold: the next output tick
    // keeps the view live instead of pushing it up again.
    assert!(renderer.wheel_scroll(10, 5, -5));
    assert_eq!(renderer.scroll_offset_of(1), 0);
    renderer.feed_output(1, b"stream-3\r\n");
    assert_eq!(
        renderer.scroll_offset_of(1),
        0,
        "a live view stays live under output once the wheel released it"
    );

    // Typing still snaps a held view back to live AND drops the hold.
    assert!(renderer.wheel_scroll(10, 5, 2));
    renderer.snap_to_live(1);
    renderer.feed_output(1, b"stream-4\r\n");
    assert_eq!(
        renderer.scroll_offset_of(1),
        0,
        "typing returns the view to live and the hold is gone"
    );
}

/// A pane that owns mouse tracking never scrolls client-side: the
/// wheel is the pane's.
#[test]
fn wheel_does_not_scroll_a_pane_that_owns_the_mouse() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.render_frame();
    for i in 0..30 {
        renderer.feed_output(1, format!("hist-{i:02}\r\n").as_bytes());
    }
    // Pane 1 enables normal mouse tracking (DECSET 1000) through the
    // same %output path the app would use.
    renderer.feed_output(1, b"\x1b[?1000h");
    renderer.render_frame();

    assert!(!renderer.wheel_scroll(10, 5, 3), "owning pane consumes");
}

/// pane_at: the rect containing a window-relative point. The daemon's
/// gap-free tiling means a divider OVERLAYS a content column of one
/// pane's rect, so a point on the divider resolves to the pane whose
/// column it is (pane 1 owns cols 0..40 here, divider included);
/// outside-the-window points find nothing.
#[test]
fn pane_at_maps_points_to_their_rects() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    assert_eq!(renderer.pane_at(0, 0).map(|r| r.pane), Some(1));
    assert_eq!(renderer.pane_at(39, 12).map(|r| r.pane), Some(1));
    assert_eq!(renderer.pane_at(40, 12).map(|r| r.pane), Some(2));
    assert_eq!(renderer.pane_at(79, 23).map(|r| r.pane), Some(2));
    assert_eq!(renderer.pane_at(80, 0), None, "outside the window");
    assert_eq!(renderer.pane_at(0, 24), None, "below the window");
}

/// ENH-044 reflow equivalence: an emulator resized in place equals,
/// cell for cell and cursor included, a fresh emulator seeded from the
/// daemon's post-resize replay (`export_screen_restore_sequence`, what
/// `refresh-client -t` sends) — so a surviving pane needs no replay.
#[test]
fn in_place_resize_matches_fresh_replay() {
    let mut stream = Vec::new();
    for i in 0..30 {
        let color = 31 + (i % 6);
        let tail = if i % 3 == 0 {
            " and a tail long enough to wrap past forty columns"
        } else {
            ""
        };
        stream.extend_from_slice(format!("\x1b[{color}mline {i:02}\x1b[0m{tail}\r\n").as_bytes());
    }
    stream.extend_from_slice(b"\x1b[1;32m$ \x1b[0mprompt");

    let mut a = PaneEmulator::new(40, 10);
    a.feed(&stream);
    a.resize(60, 8);

    let mut daemon = Terminal::new(40, 10);
    daemon.process(&stream);
    daemon.resize(60, 8);
    let replay = daemon.export_screen_restore_sequence();
    let mut b = PaneEmulator::new(60, 8);
    b.feed(replay.as_bytes());

    let (ta, tb) = (a.terminal(), b.terminal());
    assert_eq!(ta.size(), tb.size());
    for row in 0..8 {
        for col in 0..60 {
            let ca = ta.active_grid().get(col, row).expect("a cell");
            let cb = tb.active_grid().get(col, row).expect("b cell");
            assert_eq!(ca.c(), cb.c(), "char at ({col},{row})");
            assert_eq!(ca.fg(), cb.fg(), "fg at ({col},{row})");
            assert_eq!(ca.bg(), cb.bg(), "bg at ({col},{row})");
        }
    }
    let (ka, kb) = (ta.cursor(), tb.cursor());
    assert_eq!((ka.col, ka.row), (kb.col, kb.row), "cursor position");
    assert_eq!(ka.visible, kb.visible, "cursor visibility");
}

/// Emulator input-mode tracking: DECCKM and mouse mode arrive through
/// the pane's own output bytes (replay or %output — same stream), and
/// feed resets the client scroll to live.
#[test]
fn emulator_tracks_input_modes_and_feed_resets_scroll() {
    let mut emulator = PaneEmulator::new(80, 24);
    assert!(!emulator.application_cursor());
    assert!(!emulator.owns_mouse());
    emulator.feed(b"\x1b[?1h\x1b[?1000h");
    assert!(emulator.application_cursor());
    assert!(emulator.owns_mouse());
    assert_eq!(
        emulator.mouse_encoding(),
        par_term_emu_core::mouse::MouseEncoding::Default
    );
    emulator.feed(b"\x1b[?1006h");
    assert_eq!(
        emulator.mouse_encoding(),
        par_term_emu_core::mouse::MouseEncoding::Sgr
    );
    // Scroll needs actual history to move into (the offset clamps to
    // the scrollback extent), so overflow the 24-row pane first;
    // feed output afterwards — the output snaps the view back to
    // live.
    for i in 0..30 {
        emulator.feed(format!("line-{i}\r\n").as_bytes());
    }
    assert_eq!(emulator.scroll_by(2), 2);
    emulator.feed(b"x");
    assert_eq!(emulator.scroll_offset(), 0);
}

/// SEC-207: a mirror emulator never queues answers or bells on the
/// pane's behalf — the daemon's PTY session owns both — so the pane's
/// query and BEL output cannot grow the attach client's memory.
#[test]
fn emulator_feed_discards_responses_and_bells() {
    let mut emulator = PaneEmulator::new(80, 24);
    emulator.feed(b"\x07\x1b[6n");
    assert!(!emulator.term.has_pending_responses());
    assert!(emulator.term.drain_bell_events().is_empty());
}

/// The mode-aware key re-encode through the renderer's pane terminal:
/// the pane's DECCKM state decides the arrow spelling (criterion 1's
/// unit-level pin; the parser-level one is in `attach::input`).
#[test]
fn key_reencode_reads_the_panes_tracked_decckm() {
    use par_term_emu_core::keyboard::{encode_key, TermKey, TermKeyEvent};
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.feed_output(1, b"\x1b[?1h"); // DECCKM on
    let term = renderer.pane_terminal(1).expect("pane 1");
    assert!(term.application_cursor());
    assert_eq!(
        encode_key(&TermKeyEvent::functional(TermKey::Up, 0), term),
        b"\x1bOA"
    );
}

/// Criterion 2: entering scroll mode holds the view one viewport up
/// from live and holds it against pane output; arrows move the
/// viewport; exiting snaps to live. q/Enter are the session's
/// business (routed in `route_plain`); the renderer only models the
/// offset.
#[test]
fn scroll_mode_holds_view_against_output_and_snaps_on_exit() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    // 30 numbered lines through the 24-row pane: 6+ in scrollback.
    for i in 0..30 {
        renderer.feed_output(1, format!("hist-{i:02}\r\n").as_bytes());
    }
    renderer.render_frame();

    // The hold/offset machinery copy mode shares with the wheel path.
    assert!(renderer.enter_scroll_mode(1), "pane 1 has history");
    let history = renderer
        .pane_terminal(1)
        .map(|t| t.active_grid().scrollback_len())
        .unwrap_or(0);
    let viewport = renderer.scroll_offset_of(1);
    assert_eq!(
        viewport,
        24usize.min(history),
        "one viewport up, clamped to the history extent"
    );
    assert!(renderer.scroll_mode_active(1));

    // Pane output while held does NOT snap to live — the view stays on
    // its content, so the offset GROWS by the lines the pane pushed
    // into scrollback (one here), not stays numerically fixed.
    renderer.feed_output(1, b"NEW-LINE\r\n");
    assert_eq!(
        renderer.scroll_offset_of(1),
        viewport + 1,
        "the hold survives pane output, pinned to content"
    );
    // The grown offset now sits AT the history extent (this pane's
    // history is only one viewport deep); scrolling further up clamps
    // at the extent instead of moving.
    renderer.scroll_viewport(1, 1);
    assert_eq!(
        renderer.scroll_offset_of(1),
        viewport + 1,
        "clamped at the history extent"
    );

    // Arrows-equivalent: viewport down past live clamps to the max
    // (live is reached at offset 0 only via exit).
    renderer.scroll_viewport(1, -(viewport as isize + 10));
    assert_eq!(renderer.scroll_offset_of(1), 0, "clamped at live");

    // Exit: the hold clears and the view is live; fresh output is
    // the pane's business again.
    renderer.exit_scroll_mode(1);
    assert!(!renderer.scroll_mode_active(1));
    renderer.feed_output(1, b"x");
    assert_eq!(renderer.scroll_offset_of(1), 0);
}

/// Scroll mode on an unknown pane is a no-op.
#[test]
fn scroll_mode_ignores_unknown_panes() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    assert!(!renderer.enter_scroll_mode(99));
    assert!(!renderer.scroll_mode_active(99));
    renderer.exit_scroll_mode(99);
    renderer.scroll_viewport(99, 5);
    assert_eq!(renderer.scroll_offset_of(99), 0);
}

/// While the scroll viewport is up, painted rows come from history:
/// the rect's top row shows a scrollback line, not live row 0.
#[test]
fn scroll_viewport_paints_history_rows() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    for i in 0..30 {
        renderer.feed_output(1, format!("hist-{i:02}\r\n").as_bytes());
    }
    renderer.render_frame();
    let grid = renderer.pane_terminal(1).unwrap().active_grid().clone();

    assert!(renderer.enter_scroll_mode(1));
    renderer.render_frame();
    let offset = renderer.scroll_offset_of(1);
    let expected = grid
        .scrollback_line(grid.scrollback_len() - offset)
        .expect("history line");
    let expected: String = expected.iter().take(8).map(|c| c.c().to_string()).collect();
    let top: String = (0..8)
        .map(|c| renderer.frames.buffer[(c, 0)].symbol())
        .collect();
    assert_eq!(top, expected, "the viewport paints from history");
}

/// Card 01a11d5e (the rich demo's gradient missing a column + a stray
/// cyan cell): with the side panel up, a scrolled pane's gutter/indicator
/// column must sit beside the content, offset by the panel's width like
/// every content cell. Painted at the un-offset column it reset one
/// interior column full-height (the gradient's gap) and drew the bright-
/// cyan `▐` indicator inside the text (the cyan cell mid-word).
#[test]
fn scrolled_gutter_stays_outside_the_content_with_the_side_panel_up() {
    for (borders, gutter) in [(true, false), (false, false), (true, true), (false, true)] {
        let side = 20u16;
        let (w, h) = (40u16, 12u16);
        let mut renderer = PaneRenderer::new(w + side, h, Glyphs::Unicode);
        renderer.set_pane_borders(borders);
        renderer.set_scrollbar_gutter(gutter);
        renderer.set_reserved_chrome(true);
        renderer.set_sidebar_width(side);
        renderer.apply_layout(vec![PaneRect {
            pane: 1,
            x: 0,
            y: 0,
            width: w,
            height: h,
        }]);
        let (cols, _) = renderer.pane_terminal(1).unwrap().size();
        // Full-width rows of a distinct letter per row: every content cell
        // carries a non-blank symbol in red.
        for i in 0..40u8 {
            let ch = (b'a' + i % 26) as char;
            let line: String = std::iter::repeat_n(ch, cols).collect();
            renderer.feed_output(1, format!("\x1b[31m{line}\x1b[0m").as_bytes());
        }
        renderer.scroll_viewport(1, 5);
        renderer.render_frame();

        let rect = renderer.layout()[0];
        let (inset_x, inset_y, view_w, view_h) = renderer.content_view(&rect);
        let case = format!("borders={borders} gutter={gutter}");
        for row in 0..view_h {
            for col in 0..view_w {
                let cell = &renderer.frames.buffer[(side + inset_x + col, inset_y + row)];
                assert!(
                    cell.symbol().chars().all(|c| c.is_ascii_lowercase())
                        && cell.fg == RtColor::Indexed(1),
                    "{case}: content cell ({col},{row}) was overpainted: {cell:?}"
                );
            }
        }
        // A reserved gutter carries the indicator in the column right of
        // the content (without one, that column is the ring or off-frame).
        if gutter {
            let gx = side + inset_x + view_w;
            assert!(
                (0..view_h)
                    .any(|row| renderer.frames.buffer[(gx, inset_y + row)].symbol() == "\u{2590}"),
                "{case}: the scroll indicator paints beside the content"
            );
        }
    }
}

/// The shared-divider look's gutter yield must compare against the
/// panel-offset boundary column too: with the side panel up and the left
/// pane scrolled, the divider leaves the left pane's last column (the
/// gutter) to the scroll indicator.
#[test]
fn divider_yields_the_gutter_column_with_the_side_panel_up() {
    let side = 20u16;
    let mut renderer = PaneRenderer::new(80 + side, 24, Glyphs::Unicode);
    renderer.set_sidebar_width(side);
    renderer.set_scrollbar_gutter(true);
    renderer.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    for i in 0..60 {
        renderer.feed_output(1, format!("line-{i:02}\r\n").as_bytes());
    }
    renderer.scroll_viewport(1, 10);
    renderer.render_frame();
    // Pane 1 is 40 wide at x 0: its last column (39) is the boundary.
    let gx = side + 39;
    assert!(
        (0..24).any(|row| renderer.frames.buffer[(gx, row)].symbol() == "\u{2590}"),
        "the scrolled left pane's indicator survives the divider paint"
    );
}

/// Regression (render-mode target-less resolution): a `list-sessions`
/// line is `$N: name`, so a whitespace split keeps the colon and the
/// daemon's id parser rejects `$0:` — the client exited with "the
/// session has no windows". The target-less rule (R: create-or-single-
/// or-refuse) must strip the colon, attach the ONLY session, and land
/// on its active window's active pane.
#[test]
fn target_less_resolution_takes_the_only_session_without_colon() {
    use crate::mux::attach::conn;
    // The Listener trait supplies `.accept()` on unix only; the Windows
    // named-pipe listener accepts inherently.
    #[cfg(unix)]
    use interprocess::local_socket::traits::Listener as _;
    use std::io::{BufRead as _, BufReader, Write as _};

    // Scripted daemon: ONE session ($3, non-zero to prove no newest-id
    // heuristic is at work) with windows, its @9 marked active.
    let mut path = std::env::temp_dir();
    path.push(format!(
        "par-mux-attach-render-resolve-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let mut number = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            number += 1;
            let reply = match trimmed {
                "version" => "9.9.9+deadbeef".to_string(),
                "list-commands" => String::new(),
                "list-sessions" => "$3: new\n".to_string(),
                "list-windows -t $3" => "@7 - mid\n@9 * new-win\n".to_string(),
                "list-panes -t @9" => "%5 0 -\n%8 1 *".to_string(),
                _ => String::new(),
            };
            tx.send(trimmed.to_owned()).ok();
            writer
                .write_all(crate::mux::emit_block(number, &reply, true).as_bytes())
                .ok();
            writer.flush().ok();
        }
    });

    let mut conn = conn::AttachConn::connect(&path).expect("connect");
    drop(rx);
    let (window, pane) = resolve_window_and_pane(&mut conn, None).expect("resolve");
    assert_eq!(window, "@9", "the only session's active window");
    assert_eq!(pane, "%8", "the active pane of that window");
}

/// Fix 1 (cursor mapping): the focused pane's tracked cursor cell +
/// rect origin maps to the window-relative cell the host cursor is
/// placed at. Hidden while the view is scrolled off live, when the
/// pane hid its cursor (DECTCEM), and for an absent focus.
#[test]
fn focused_cursor_maps_cell_plus_origin_and_hides_when_scrolled() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.focus(2);

    // Pane 2's emulator sits at rect (40, 0); move its tracked cursor
    // to (5, 3) through the same %output path the pane writes.
    renderer.feed_output(2, b"\r\n\r\n\r\n     ");
    let tracked = renderer.pane_terminal(2).expect("pane 2").cursor();
    assert_eq!((tracked.col, tracked.row), (5, 3), "precondition");
    let origin_x = renderer
        .layout()
        .iter()
        .find(|r| r.pane == 2)
        .map(|r| r.x)
        .unwrap_or(0);
    assert_eq!(
        renderer.focused_cursor(),
        Some((origin_x + 5, 3, tracked.style)),
        "tracked cell + rect origin"
    );

    // Scroll pane 2's client view off live: the live cell is not on
    // screen, so the cursor hides. Pane 2 needs scrollback first (the
    // offset clamps to the history extent); 30 lines through its
    // 24-row pane leaves 6+ in history and parks the tracked cursor
    // at the bottom-left of its grid.
    for i in 0..30 {
        renderer.feed_output(2, format!("hist-{i:02}\r\n").as_bytes());
    }
    assert!(
        renderer.wheel_scroll(45, 0, 3),
        "pane 2 scrolls client-side"
    );
    assert_eq!(renderer.scroll_offset_of(2), 3, "view off live");
    assert_eq!(renderer.focused_cursor(), None, "scrolled view hides");

    // Back to live: the cursor reappears at the tracked cell —
    // bottom-left of pane 2's grid after the history flood.
    assert!(renderer.wheel_scroll(45, 0, -3));
    let tracked = renderer.pane_terminal(2).expect("pane 2").cursor();
    assert_eq!(
        (tracked.col, tracked.row),
        (0, 23),
        "precondition: flood parked it"
    );
    assert_eq!(
        renderer.focused_cursor(),
        Some((40, 23, tracked.style)),
        "live again: tracked cell + origin"
    );

    // DECTCEM hide/show through the pane's own bytes.
    renderer.feed_output(2, b"\x1b[?25l");
    assert_eq!(renderer.focused_cursor(), None, "pane hid its cursor");
    renderer.feed_output(2, b"\x1b[?25h");
    assert!(renderer.focused_cursor().is_some(), "pane re-showed");

    // A fresh renderer still maps — its emulators' cursors are
    // visible at the rect origin, which is exactly right for a pane
    // whose shell sits at home.
    let mut fresh = PaneRenderer::new(80, 24, Glyphs::Unicode);
    fresh.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    assert_eq!(
        fresh.focused_cursor(),
        Some((0, 0, CursorStyle::default())),
        "fresh emulator: tracked cell + origin"
    );
}

/// The DECSCUSR shape rides `focused_cursor` for the sink to re-emit:
/// the pane's `CSI 4 SP q` (steady underline) is tracked and mapped.
#[test]
fn focused_cursor_carries_the_tracked_decscusr_shape() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.focus(1);
    renderer.feed_output(1, b"\x1b[4 q");
    let (x, _y, style) = renderer.focused_cursor().expect("cursor");
    assert_eq!(x, 0, "pane 1's origin col");
    assert_eq!(style, CursorStyle::SteadyUnderline, "DECSCUSR 4 tracked");
}

/// Fix 2 (focus accent): the focused pane's boundary dividers carry
/// the bright-cyan accent fg (indexed 14) plus bold, clearly
/// distinguishable from the unfocused dividers (dim, default fg) —
/// the shipped bold/dim-only highlight read as identical dividers.
#[test]
fn focused_divider_carries_accent_vs_dim_unfocused() {
    const THREE_PANE: &str = "0000,90x24,0,0{30x24,0,0,1,30x24,30,0,2,30x24,60,0,3}";
    let layout = parse_layout(THREE_PANE).expect("parses");
    let mut renderer = PaneRenderer::new(90, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.focus(1);
    renderer.render_frame();

    let focused_div = &renderer.frames.buffer[(29, 0)];
    assert_eq!(
        focused_div.fg,
        RtColor::Indexed(14),
        "accent fg on the focused divider"
    );
    assert!(focused_div.modifier.contains(RtModifier::BOLD));

    let unfocused_div = &renderer.frames.buffer[(59, 0)];
    assert_eq!(
        unfocused_div.fg,
        RtColor::Reset,
        "no accent on the unfocused divider"
    );
    assert!(unfocused_div.modifier.contains(RtModifier::DIM));
}

/// Fix 3 (background fill): after a frame, NO cell carries the
/// ratatui default (`Reset`) background — every cell the pane grids
/// do not cover (and the skipped cells inside them: short history
/// lines, wide-char spacers) is filled with the renderer's
/// configured background, which `set_background` can point at the
/// host's resolved value.
#[test]
fn frame_fills_every_cell_with_the_configured_background() {
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    let mut renderer = PaneRenderer::new(80, 24, Glyphs::Unicode);
    renderer.set_background(Some(RtColor::Rgb(16, 24, 40)));
    renderer.apply_layout(layout);
    // A short history line leaves the rest of its row unpainted, and
    // a wide char marks a spacer that painting skips.
    renderer.feed_output(1, "世\r\n".as_bytes());
    renderer.render_frame();

    let default_bg_cells = (0..80u16)
        .flat_map(|x| (0..24u16).map(move |y| (x, y)))
        .filter(|(x, y)| renderer.cell(*x, *y).map(|c| c.bg == RtColor::Reset) == Some(true))
        .count();
    assert_eq!(default_bg_cells, 0, "no Reset-style cell survives a frame");

    // The skipped cells specifically: the wide-char spacer (painting
    // skipped it, so the fill's bg stands) and an unpainted tail cell.
    // Painted BLANK cells also carry the probed bg (the round-3
    // contract: the resolved background fills every cell, so a pane
    // area never shows palette black where the theme bg belongs);
    // only cells the core painted with a real color keep it.
    assert_eq!(
        renderer.cell(1, 0).expect("spacer").bg,
        RtColor::Rgb(16, 24, 40)
    );
    assert_eq!(
        renderer.cell(0, 0).expect("painted").bg,
        RtColor::Rgb(16, 24, 40),
        "blank painted cells carry the probed bg"
    );

    // The grey-band case: rows BELOW the tiled layout (a renderer
    // taller than the layout rects) are painted by nothing — they
    // must still carry the fill, not the ratatui default.
    let mut banded = PaneRenderer::new(80, 30, Glyphs::Unicode);
    banded.set_background(Some(RtColor::Rgb(16, 24, 40)));
    banded.apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    banded.render_frame();
    for y in 24..30u16 {
        assert_eq!(
            banded.cell(10, y).expect("band").bg,
            RtColor::Rgb(16, 24, 40),
            "row {y} below the layout carries the fill"
        );
    }

    // Changing the background dirties and repaints with the new fill.
    renderer.set_background(Some(RtColor::Rgb(1, 2, 3)));
    let diff = renderer.render_frame();
    assert!(!diff.is_empty(), "a bg change repaints");
    assert_eq!(
        renderer.cell(1, 0).expect("spacer").bg,
        RtColor::Rgb(1, 2, 3)
    );
}

/// The status row's cells carry the frame background too — the
/// `REVERSED` style the painter uses means fg/bg swap, so the row's
/// recorded bg must be the host bg for the reversed band to read as
/// the host's foreground on the host's background.
#[test]
fn status_row_cells_carry_no_reset_bg_after_paint() {
    // The status painter sets only a REVERSED modifier, leaving bg at
    // the buffer default; the sink's write_styled skips a Reset bg, so
    // the host's own bg shows through the reversed cells' unswapped
    // half. This is the documented v1 behavior; the assertion pins it
    // so a future bg-aware status painter updates both sides.
    let segments = vec![status::Segment {
        text: "x".to_string(),
        bold: false,
        dim: false,
        shaded: false,
    }];
    let mut row = status::StatusRow::new(4);
    row.paint(&segments, None);
    let diff = row.diff();
    assert!(diff.iter().all(|(_, _, cell)| cell.bg == RtColor::Reset));
}

/// The cursor-emitting sink: the recorded place_cursor calls.
struct CursorSink {
    placements: Vec<Option<(u16, u16, CursorStyle)>>,
}

impl FlushSink for CursorSink {
    fn flush(
        &mut self,
        _diff: &[(u16, u16, RtCell)],
        _borders: &[(u32, crate::mux::attach::render::CellBorder)],
        _links: &[(u32, crate::mux::attach::render::CellLink)],
    ) {
    }
    fn repaint_all(&mut self) {}
    fn place_cursor(&mut self, cursor: Option<(u16, u16, CursorStyle)>) {
        self.placements.push(cursor);
    }
}

/// A modal overlay (help, picker) covers the focused pane: the frame
/// hides the host cursor instead of placing the pane's cell through
/// the panel; dismissal restores placement (the manual-pass report —
/// the block cursor drew through the help panel).
#[test]
fn modal_overlay_hides_the_pane_cursor() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    session.renderer.feed_output(1, b"hello\r\n");

    let mut sink = CursorSink {
        placements: Vec::new(),
    };
    session
        .renderer
        .set_overlay(Some(("keybinds", vec![], None)));
    session.frame(&mut sink);
    assert_eq!(
        sink.placements.last(),
        Some(&None),
        "an open modal hides the host cursor: {:?}",
        sink.placements
    );

    session.renderer.set_overlay(None);
    session.frame(&mut sink);
    let expected = session
        .renderer
        .focused_cursor()
        .map(|(x, y, style)| (x, y + 1, style)); // +1: the strip row
    assert_eq!(
        sink.placements.last(),
        Some(&expected),
        "dismissal restores the pane cursor placement"
    );
}

/// The heartbeat: once the last placement write ages past
/// CURSOR_HEARTBEAT, a quiet pump re-emits it anyway — the guard that
/// heals a host terminal that lost the cursor state outside the
/// guarded writers (the joe invisible-cursor report).
#[ignore = "load-sensitive: timing assertions; run via make test-rust-sensitive"]
#[test]
fn heartbeat_re_emits_the_placement_when_quiet() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    session.renderer.feed_output(1, b"hello\r\n");
    let mut sink = CursorSink {
        placements: Vec::new(),
    };
    session.frame(&mut sink);
    let placed = *sink.placements.last().expect("the first frame places");
    let quiet_len = sink.placements.len();
    session.frame(&mut sink);
    assert_eq!(
        sink.placements.len(),
        quiet_len,
        "a quiet frame emits nothing: {:?}",
        sink.placements
    );

    session
        .cursor
        .backdate(crate::mux::attach::CURSOR_HEARTBEAT);
    session.frame(&mut sink);
    assert_eq!(
        sink.placements.len(),
        quiet_len + 1,
        "the heartbeat re-emits: {:?}",
        sink.placements
    );
    assert_eq!(
        *sink.placements.last().expect("re-emitted"),
        placed,
        "the re-emitted placement matches"
    );
}

/// End-to-end through the session's real frame path: a flushed frame
/// always re-places the cursor (the diff's per-cell CUPs moved the
/// host cursor), and a quiet pump emits nothing new. The session is
/// constructed headless — `WindowSession::new` touches no daemon —
/// and its renderer seeded directly.
#[test]
fn frame_replaces_cursor_after_flush_and_quiets_when_idle() {
    let mut session = WindowSession::new(80, 25);
    let layout = parse_layout(TWO_PANE_LAYOUT).expect("parses");
    session.renderer.apply_layout(layout);
    session.renderer.feed_output(1, b"hello\r\n");

    let mut sink = CursorSink {
        placements: Vec::new(),
    };
    // First frame: the flush must place the cursor (repaint_all's
    // hide is simulated by the initial cursor_placed = Some(None)
    // state — a placement must appear regardless, because flushed).
    session.frame(&mut sink);
    let expected = session
        .renderer
        .focused_cursor()
        .map(|(x, y, style)| (x, y + 1, style)); // +1: the strip row
    assert_eq!(sink.placements.len(), 1, "flushed frame places once");
    assert_eq!(sink.placements[0], expected);

    // A quiet pump: no flush, unchanged cursor state — no emission.
    session.frame(&mut sink);
    assert_eq!(sink.placements.len(), 1, "quiet pump emits nothing");

    // Pane output: a flush — the cursor re-places even though the
    // mapped cell did not move (the diff's CUPs moved the host one).
    // The "x" feed moved the tracked cursor to (1, 1); recompute.
    session.renderer.feed_output(1, b"x");
    let moved = session
        .renderer
        .focused_cursor()
        .map(|(x, y, style)| (x, y + 1, style)); // +1: the strip row
    session.frame(&mut sink);
    assert_eq!(sink.placements.len(), 2, "flush re-places");
    assert_eq!(sink.placements[1], moved);

    // Scroll the focused pane off live: state change to hidden even
    // without a flush. Pane 1 needs scrollback to scroll into first.
    for i in 0..30 {
        session
            .renderer
            .feed_output(1, format!("h{i}\r\n").as_bytes());
    }
    assert!(session.renderer.wheel_scroll(10, 5, 3));
    session.frame(&mut sink);
    assert_eq!(sink.placements.len(), 3, "hide emits");
    assert_eq!(sink.placements[2], None);
}

/// Records hide placements and hidden-cursor IME anchors in order.
#[derive(Default)]
struct AnchorSink {
    events: Vec<String>,
}

impl FlushSink for AnchorSink {
    fn flush(
        &mut self,
        _diff: &[(u16, u16, RtCell)],
        _borders: &[(u32, crate::mux::attach::render::CellBorder)],
        _links: &[(u32, crate::mux::attach::render::CellLink)],
    ) {
    }
    fn repaint_all(&mut self) {}
    fn place_cursor(&mut self, cursor: Option<(u16, u16, CursorStyle)>) {
        self.events.push(match cursor {
            Some((x, y, _)) => format!("show {x},{y}"),
            None => "hide".to_string(),
        });
    }
    fn anchor_hidden_cursor(&mut self, x: u16, y: u16) {
        self.events.push(format!("anchor {x},{y}"));
    }
}

/// IME anchor: a pane that hides its cursor (DECTCEM, as agent CLIs
/// that paint their own do) still gets the hidden host cursor parked
/// on its tracked cell after the hide — where the host terminal opens
/// IME preedit and the candidate window. A moving anchor re-parks; a
/// quiet frame emits nothing; a modal or a scrolled view parks nothing.
#[test]
fn hidden_pane_cursor_parks_the_host_cursor_as_the_ime_anchor() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    session.renderer.feed_output(1, b"\x1b[?25l> input");
    let mut sink = AnchorSink::default();
    session.frame(&mut sink);
    let (x, y) = session.renderer.focused_ime_anchor().expect("anchor");
    assert_eq!(session.renderer.focused_cursor(), None, "DECTCEM hides");
    let parked = format!("anchor {x},{}", y + 1); // +1: the strip row
    assert_eq!(sink.events, vec!["hide".to_string(), parked.clone()]);

    session.frame(&mut sink);
    assert_eq!(sink.events.len(), 2, "a quiet frame emits nothing");

    session.renderer.feed_output(1, b"!");
    session.frame(&mut sink);
    assert_eq!(
        sink.events.last(),
        Some(&format!("anchor {},{}", x + 1, y + 1)),
        "typing moves the anchor: {:?}",
        sink.events
    );

    let before = sink.events.len();
    session
        .renderer
        .set_overlay(Some(("keybinds", vec![], None)));
    session.frame(&mut sink);
    assert!(
        !sink.events[before..]
            .iter()
            .any(|e| e.starts_with("anchor")),
        "a modal parks nothing: {:?}",
        sink.events
    );
    session.renderer.set_overlay(None);

    for i in 0..30 {
        session
            .renderer
            .feed_output(1, format!("h{i}\r\n").as_bytes());
    }
    assert!(session.renderer.wheel_scroll(10, 5, 3));
    assert_eq!(
        session.renderer.focused_ime_anchor(),
        None,
        "a scrolled view has no anchor"
    );
}

/// Test-side reads of the open modal's state (ARC-127): each panics
/// when a different modal is up, so an assertion on the state also
/// asserts which modal owns input.
impl WindowSession {
    fn is_prompt(&self) -> bool {
        matches!(self.modals.current, Modal::Prompt(_))
    }
    fn is_help(&self) -> bool {
        matches!(self.modals.current, Modal::Help(_))
    }
    fn is_picker(&self) -> bool {
        matches!(self.modals.current, Modal::Picker(_))
    }
    fn is_resize(&self) -> bool {
        matches!(self.modals.current, Modal::Resize)
    }
    fn is_copy(&self) -> bool {
        matches!(self.modals.current, Modal::Copy(_))
    }
    /// Copy mode's state, for assertions.
    fn copy_state(&self) -> &copy_mode::CopyModeState {
        match &self.modals.current {
            Modal::Copy(state) => state,
            other => panic!("no copy mode up: {other:?}"),
        }
    }
    fn menu(&self) -> Option<&MenuState> {
        match &self.modals.current {
            Modal::Menu(menu) => Some(menu),
            _ => None,
        }
    }
    fn prompt(&self) -> &PromptState {
        match &self.modals.current {
            Modal::Prompt(prompt) => prompt,
            other => panic!("no prompt up: {other:?}"),
        }
    }
    fn prompt_mut(&mut self) -> &mut PromptState {
        match &mut self.modals.current {
            Modal::Prompt(prompt) => prompt,
            other => panic!("no prompt up: {other:?}"),
        }
    }
    fn help(&self) -> &HelpState {
        match &self.modals.current {
            Modal::Help(help) => help,
            other => panic!("no help panel up: {other:?}"),
        }
    }
    fn picker(&self) -> &PickerState {
        match &self.modals.current {
            Modal::Picker(picker) => picker,
            other => panic!("no picker up: {other:?}"),
        }
    }
    fn picker_mut(&mut self) -> &mut PickerState {
        match &mut self.modals.current {
            Modal::Picker(picker) => picker,
            other => panic!("no picker up: {other:?}"),
        }
    }
}

/// Every modal that paints an overlay or owns the keys hides the host
/// cursor; no modal and the scroll viewport keep it.
#[test]
fn modal_hides_cursor_per_variant() {
    let prompt = Modal::Prompt(PromptState {
        text: String::new(),
        target: PromptTarget::Pane(1),
    });
    let menu = Modal::Menu(MenuState {
        target: MenuTarget::Commands,
        actions: Vec::new(),
        selected: 0,
    });
    assert!(!Modal::None.hides_cursor());
    assert!(Modal::Copy(Default::default()).hides_cursor());
    assert!(prompt.hides_cursor());
    assert!(menu.hides_cursor());
    assert!(Modal::Help(HelpState::default()).hides_cursor());
    assert!(Modal::Picker(PickerState::default()).hides_cursor());
    assert!(Modal::Resize.hides_cursor());
}

/// Opening a modal replaces the one that was up: two open modals are
/// unrepresentable, and a replaced scroll viewport releases its hold.
#[test]
fn opening_a_modal_replaces_the_open_one() {
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    for i in 0..40 {
        session
            .renderer
            .feed_output(1, format!("line{i}\r\n").as_bytes());
    }
    assert!(session.renderer.enter_copy_mode(1));
    let mut state = copy_mode::CopyModeState::new();
    state.pane = 1;
    session.open_modal(Modal::Copy(state));
    session.enter_help();
    assert!(session.is_help());
    assert!(
        !session.renderer.scroll_mode_active(1),
        "the replaced mode released its hold"
    );
    session.enter_prompt(PromptTarget::Pane(1));
    assert!(session.is_prompt() && !session.is_help());
}

/// `recording_conn` with per-command canned replies: the fake daemon
/// answers the exact command line with the body, everything else
/// with an ok empty reply.
fn scripted_conn(
    tag: &str,
    replies: std::collections::HashMap<String, String>,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
) {
    fake_daemon(
        tag,
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    )
}

/// The fake daemon's script: canned reply bodies per exact command
/// line, the lines answered with an error block (`ok == false`), and
/// notification lines pushed just BEFORE a line's reply block (the
/// daemon's `%layout-change` riding a size report).
#[derive(Default)]
struct FakeScript {
    replies: std::collections::HashMap<String, String>,
    failing: std::collections::HashSet<String>,
    notify: std::collections::HashMap<String, String>,
    /// Per-line delays: the fake sleeps this long before the line's
    /// pushes and reply block (a wedged daemon, for the status bound).
    delays: std::collections::HashMap<String, std::time::Duration>,
    /// Card 01a205ba: replies whose closing line carries the `gen=<N>`
    /// fence flag, as a real daemon's replay reply does.
    gen_replies: std::collections::HashMap<String, (String, u64)>,
    /// Replies whose closing line carries the given flag space verbatim
    /// (`gen=` plus what rides beside it, such as `reflow=1`).
    flag_replies: std::collections::HashMap<String, (String, String)>,
    /// A line that makes the fake hang up instead of answering (the
    /// daemon dying underneath an attached client).
    close_on: Option<String>,
}

/// Windows pipe names cannot be rebound while a prior instance's handles
/// survive, and the daemon's bind contract is first-instance-only, so every
/// fake daemon in one test process gets its own name.
static FAKE_DAEMON_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn fake_daemon(
    tag: &str,
    script: FakeScript,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
) {
    let FakeScript {
        replies,
        failing,
        notify,
        delays,
        gen_replies,
        flag_replies,
        close_on,
    } = script;
    // The same 103-byte macOS limit as the attach tests' `test_socket`: 49
    // for the temp dir, 19 for "pr-", the pid, the sequence and ".sock".
    assert!(tag.len() <= 103 - 49 - 19, "socket tag too long: {tag}");
    let mut path = std::env::temp_dir();
    path.push(format!(
        "pr-{tag}-{}-{}.sock",
        std::process::id(),
        FAKE_DAEMON_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Listener as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        use interprocess::TryClone as _;
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = std::io::BufReader::new(stream);
        let mut number = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            if close_on.as_deref() == Some(trimmed) {
                break;
            }
            let name = trimmed.split_whitespace().next().unwrap_or("").to_owned();
            let wildcard = format!("{name} *");
            let reply = match name.as_str() {
                "version" => "9.9.9+deadbeef".to_string(),
                // A script may override the feature roster (the `chrome`
                // size-report tests advertise `refresh-client chrome`).
                "list-commands" => replies
                    .get("list-commands")
                    .cloned()
                    .unwrap_or_else(|| "list-commands\nfeatures replay-held-state\n".to_string()),
                // `"<name> *"` answers any line of that command whose
                // exact text the test cannot know (a temp path in it).
                _ => replies
                    .get(trimmed)
                    .or_else(|| replies.get(&wildcard))
                    .cloned()
                    .unwrap_or_default(),
            };
            number += 1;
            tx.send((name, trimmed.to_owned())).ok();
            if let Some(delay) = delays.get(trimmed) {
                std::thread::sleep(*delay);
            }
            if let Some(note) = notify.get(trimmed).or_else(|| notify.get(&wildcard)) {
                writer.write_all(format!("{note}\n").as_bytes()).ok();
            }
            let ok = !failing.contains(trimmed) && !failing.contains(&wildcard);
            // A scripted flag reply always answers ok with its closing
            // line's flag space verbatim; a scripted fence reply carries
            // the `gen=<N>` flag exactly as the daemon's replay reply
            // does (card 01a205ba).
            let block = if let Some((body, flags)) = flag_replies
                .get(trimmed)
                .or_else(|| flag_replies.get(&wildcard))
                .cloned()
            {
                crate::mux::emit_block_flags(number, &body, true, &flags)
            } else {
                match gen_replies
                    .get(trimmed)
                    .or_else(|| gen_replies.get(&wildcard))
                    .cloned()
                {
                    Some((body, generation)) => crate::mux::emit_block_flags(
                        number,
                        &body,
                        true,
                        &format!("1 gen={generation}"),
                    ),
                    None => crate::mux::emit_block(number, &reply, ok),
                }
            };
            writer.write_all(block.as_bytes()).ok();
            writer.flush().ok();
        }
    });
    let conn = crate::mux::attach::conn::AttachConn::connect(&path).expect("connect");
    (rx, conn)
}

/// A live `AttachConn` over a recording listener: every command rides
/// the wire and gets an ok empty reply, and the recorded (name, line)
/// pairs land on the returned receiver. The resize/swap affordance
/// tests read the exact wire spellings off it.
fn recording_conn(
    tag: &str,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
) {
    scripted_conn(tag, std::collections::HashMap::new())
}

/// The next recorded line named `name`, bounding the wait.
fn wait_recorded(rx: &std::sync::mpsc::Receiver<(String, String)>, name: &str) -> String {
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    loop {
        if std::time::Instant::now() > deadline {
            panic!("no {name} line arrived within the bound");
        }
        match rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok((n, line)) if n == name => return line,
            Ok(_) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("no {name} line: the fake daemon is gone");
            }
        }
    }
}

/// A sink recording every flushed cell and cursor placement — the
/// frame-path read for the strip and height assertions.
#[derive(Default)]
struct RecordingSink {
    cells: Vec<(u16, u16, RtCell)>,
    placements: Vec<Option<(u16, u16, CursorStyle)>>,
    raw: Vec<u8>,
}

impl FlushSink for RecordingSink {
    fn flush(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        _borders: &[(u32, crate::mux::attach::render::CellBorder)],
        _links: &[(u32, crate::mux::attach::render::CellLink)],
    ) {
        self.cells.extend_from_slice(diff);
    }
    fn repaint_all(&mut self) {}
    fn place_cursor(&mut self, cursor: Option<(u16, u16, CursorStyle)>) {
        self.placements.push(cursor);
    }
    fn write_raw(&mut self, bytes: &[u8]) {
        self.raw.extend_from_slice(bytes);
    }
}

/// The overlay's rows joined (the test-side read of the modal's
/// content).
fn overlay_text(session: &WindowSession) -> Vec<String> {
    session
        .renderer
        .overlay
        .as_ref()
        .expect("the overlay is up")
        .1
        .iter()
        .map(|r| r.text.clone())
        .collect()
}

/// Two side-by-side panes (a vertical divider at x=39).
const TWO_PANE: &str = "0000,80x24,0,0{40x24,0,0,1,40x24,40,0,2}";

/// The same window re-divided for a 20-col side panel: the 60-col
/// extent split in two 30-col panes.
const TWO_PANE_SIDEBAR: &str = "0000,60x24,0,0{30x24,0,0,1,30x24,30,0,2}";

/// Two stacked panes (a horizontal divider at y=11).
const STACKED: &str = "0000,80x24,0,0{80x12,0,0,1,80x12,0,12,2}";

/// A sink that records flushed cells (the flush-gate test's probe).
struct CellSink {
    cells: Vec<(u16, u16, RtCell)>,
}

impl FlushSink for CellSink {
    fn flush(
        &mut self,
        diff: &[(u16, u16, RtCell)],
        _borders: &[(u32, crate::mux::attach::render::CellBorder)],
        _links: &[(u32, crate::mux::attach::render::CellLink)],
    ) {
        self.cells.extend(diff.iter().cloned());
    }
    fn repaint_all(&mut self) {}
    fn place_cursor(&mut self, _cursor: Option<(u16, u16, CursorStyle)>) {}
}

/// A panel-up session (strip 20 on an 80x24 host) with the command
/// menu opened through the ` menu ` chip's own cell: the footer row
/// is the 22-row renderer's last row, host row 22 (SGR row 23), the
/// chip spanning cols 13..19 (SGR col 17 is inside it). No workspace
/// roster is loaded — the chip must not depend on one.
fn command_menu_session(
    tag: &str,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
    WindowSession,
) {
    use crate::mux::attach::input::SgrMouse;
    let (rx, mut conn) = recording_conn(tag);
    let mut session = WindowSession::new(80, 24);
    show_sidebar(&mut session);
    session
        .renderer
        .set_sidebar_sections(Some(vec![super::super::SidebarSection {
            title: "workspaces",
            rows: vec![],
        }]));
    session.route_mouse(
        &mut conn,
        SgrMouse {
            cb: 0,
            // The workspace area's last row (11 of a 22-row frame = host
            // row 11, SGR 12): the ` menu ` chip's cells.
            col: 17,
            row: 12,
            release: false,
        },
    );
    (rx, conn, session)
}

/// Click panel row `r` of the open menu at its raw host cell (panel
/// row r paints at host y0+2+r; SGR is 1-based).
fn click_menu_row(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    r: usize,
) {
    use crate::mux::attach::input::SgrMouse;
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("menu up");
    session.route_mouse(
        conn,
        SgrMouse {
            cb: 0,
            col: (x0 + 4) as u16,
            row: (y0 + 3 + r) as u16,
            release: false,
        },
    );
}

/// No-button motion over open-menu panel row `r` at its raw host cell
/// (the same cell `click_menu_row` presses): the hover-selection write.
fn hover_menu_row(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    r: usize,
) {
    use crate::mux::attach::input::SgrMouse;
    let (x0, y0, _, _) = session.renderer.overlay_geometry().expect("menu up");
    session.route_mouse(
        conn,
        SgrMouse {
            cb: 35,
            col: (x0 + 4) as u16,
            row: (y0 + 3 + r) as u16,
            release: false,
        },
    );
}

/// Show the side panel at its default 20 columns the way the toggle
/// does: the session flag, the frame geometry, and the renderer's strip.
fn show_sidebar(session: &mut WindowSession) {
    session.sidebar.set(true);
    session.chrome_geometry_changed();
    session
        .renderer
        .set_sidebar_width(session.geometry.sidebar_w);
}

/// A side-panel row. An agent row's status is its label's `(state)`
/// suffix, the way the section builder derives it; a workspace row
/// carries none.
fn srow(id: SidebarRowId, label: &str, active: bool) -> SidebarRow {
    use crate::mux::attach::panels::AgentStatus;
    let status = match id {
        SidebarRowId::Pane(_) => label
            .rsplit_once('(')
            .and_then(|(_, state)| state.strip_suffix(')'))
            .map_or(AgentStatus::None, AgentStatus::from_state),
        _ => AgentStatus::None,
    };
    SidebarRow {
        id,
        label: label.to_string(),
        active,
        status,
        continuation: Vec::new(),
        badge: false,
    }
}

/// An agent entry in the default `agent-rows` shape: the state icon and
/// workspace name (absent when unknown) on the first line, the agent on
/// the second.
fn arow(pane: u32, ws: Option<&str>, agent: &str, state: &str, active: bool) -> SidebarRow {
    use crate::mux::attach::panels::{AgentStatus, STATE_ICON};
    SidebarRow {
        id: SidebarRowId::Pane(pane),
        label: match ws {
            Some(ws) => format!("{STATE_ICON} {ws}"),
            None => STATE_ICON.to_string(),
        },
        active,
        status: AgentStatus::from_state(state),
        continuation: vec![agent.to_string()],
        badge: false,
    }
}

/// Every line the fake daemon recorded so far, in wire order. A
/// `send_checked` returns only after its reply, and the fake records
/// a line BEFORE replying, so after an action returns its lines are
/// all queued: the exact-sequence read the wire assertions use.
fn drained(rx: &std::sync::mpsc::Receiver<(String, String)>) -> Vec<String> {
    rx.try_iter().map(|(_, line)| line).collect()
}

/// The canned replies a full re-seed onto `window` (session `$0`,
/// panes `panes`) needs to COMPLETE: the size-report pane lookup, the
/// status refresh's owner scan (`list-sessions` names `$0`, whose
/// windows list `window`), and the window list the strip paints.
/// Without them the reseed still sets `window` but bails at the
/// owner scan, so tests that care about completion use this.
fn reseed_replies(
    replies: &mut std::collections::HashMap<String, String>,
    windows: &str,
    window: &str,
    panes: &str,
) {
    replies.insert("list-sessions".to_string(), "$0: work".to_string());
    replies.insert("list-windows -t $0".to_string(), windows.to_string());
    replies.insert(format!("list-panes -t {window}"), panes.to_string());
}

/// Wait until every command the session wrote without waiting has been
/// answered, so the fake daemon's recorded lines are all queued. Asserts
/// that follow a routing call read the wire only after this.
fn settle(session: &mut WindowSession, conn: &mut crate::mux::attach::conn::AttachConn) {
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    session.dispatch_replies(conn);
    session.release_held_input(conn);
    while conn.outstanding() > 0
        || !session.pending_cmds.is_empty()
        || !session.pending_cmds.input.is_empty()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "settle: {} replies outstanding, {} continuations parked",
            conn.outstanding(),
            !session.pending_cmds.is_empty()
        );
        session.dispatch_replies(conn);
        session.release_held_input(conn);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A two-pane session showing `@0` of `$0`, the fake daemon scripted.
fn two_pane_session(
    tag: &str,
    script: FakeScript,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
    WindowSession,
) {
    let (rx, conn) = fake_daemon(tag, script);
    let mut session = WindowSession::new(80, 25);
    session
        .renderer
        .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
    session.window = "@0".to_string();
    session.status.session_id = Some("$0".to_string());
    session.pending_cmds.limit = Some(crate::mux::test_wait::CEILING);
    drained(&rx);
    (rx, conn, session)
}

/// One prefix chord through the plain-byte router (prefix + `key`).
fn chord(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    key: u8,
) -> bool {
    let detached = session.route_plain(&[crate::mux::attach::C_B, key], conn);
    settle(session, conn);
    detached
}

/// Type `text` into the open prompt as plain bytes, then Enter.
fn type_and_commit(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    text: &str,
) {
    session.prompt_mut().text.clear();
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(b'\r');
    session.route_plain(&bytes, conn);
    settle(session, conn);
}

/// A 1-based SGR press/release/wheel at host `(col, row)`.
fn sgr(cb: u8, col: u16, row: u16, release: bool) -> SgrMouse {
    SgrMouse {
        cb,
        col,
        row,
        release,
    }
}

/// The status row's painted text — the row buffer's diff cells joined
/// in column order. Consumes the pending diff (the row-cue assertions
/// never flush afterwards).
fn status_row_text(session: &mut WindowSession) -> String {
    let mut cells: Vec<(u16, String)> = session
        .chrome
        .status_row
        .diff()
        .into_iter()
        .map(|(x, _, cell)| (x, cell.symbol().to_string()))
        .collect();
    cells.sort_by_key(|(x, _)| *x);
    cells.into_iter().map(|(_, symbol)| symbol).collect()
}

fn rect(pane: u32, x: u16, y: u16, width: u16, height: u16) -> PaneRect {
    PaneRect {
        pane,
        x,
        y,
        width,
        height,
    }
}

/// `collect_boundaries` (QA-236), table-driven: each layout's
/// `(vertical, horizontal)` boundary cells, `(boundary, along, a, b)`.
#[test]
fn collect_boundaries_finds_every_divider_cell() {
    let vertical_split = vec![rect(0, 0, 0, 5, 3), rect(1, 5, 0, 5, 3)];
    let horizontal_split = vec![rect(0, 0, 0, 4, 2), rect(1, 0, 2, 4, 2)];
    // Left pane beside a right column split top/bottom.
    let nested = vec![
        rect(0, 0, 0, 4, 4),
        rect(1, 4, 0, 4, 2),
        rect(2, 4, 2, 4, 2),
    ];
    let v = |b, along: std::ops::Range<u16>, a, c| -> Vec<BoundaryCell> {
        along.map(|i| (b, i, a, c)).collect()
    };
    /// (name, layout, sidebar_w, want vertical, want horizontal)
    type Case = (
        &'static str,
        Vec<PaneRect>,
        u16,
        Vec<BoundaryCell>,
        Vec<BoundaryCell>,
    );
    let cases: Vec<Case> = vec![
        (
            "single vertical split",
            vertical_split.clone(),
            0,
            v(4, 0..3, 0, 1),
            vec![],
        ),
        (
            "single horizontal split",
            horizontal_split,
            0,
            vec![],
            v(1, 0..4, 0, 1),
        ),
        (
            "nested splits",
            nested,
            0,
            [v(3, 0..2, 0, 1), v(3, 2..4, 0, 2)].concat(),
            v(1, 4..8, 1, 2),
        ),
        (
            "sidebar offset shifts columns, not rows",
            vertical_split.clone(),
            20,
            v(24, 0..3, 0, 1),
            vec![],
        ),
        (
            "listed right-to-left still orders left/top first",
            vec![rect(1, 5, 0, 5, 3), rect(0, 0, 0, 5, 3)],
            0,
            v(4, 0..3, 0, 1),
            vec![],
        ),
        (
            "a single pane has none",
            vec![rect(0, 0, 0, 10, 3)],
            0,
            vec![],
            vec![],
        ),
    ];
    for (name, layout, sidebar_w, want_v, want_h) in cases {
        let (got_v, got_h) = collect_boundaries(&layout, sidebar_w);
        assert_eq!(got_v, want_v, "{name}: vertical");
        assert_eq!(got_h, want_h, "{name}: horizontal");
    }
}

/// Dividers never read `pane-gaps` (the gap band insets the pane's
/// paint, not the boundary): the same layout yields the same cells.
#[test]
fn collect_boundaries_ignores_pane_gaps() {
    let layout = vec![rect(0, 0, 0, 5, 3), rect(1, 5, 0, 5, 3)];
    let mut renderer = PaneRenderer::new(10, 3, Glyphs::Unicode);
    renderer.apply_layout(layout.clone());
    let before = collect_boundaries(renderer.layout(), 0);
    renderer.set_pane_gaps(1);
    assert_eq!(collect_boundaries(renderer.layout(), 0), before);
}

/// `group_boundaries` keys per divider in first-seen order and sorts
/// each divider's cells along its length.
#[test]
fn group_boundaries_groups_and_sorts_along() {
    let cells: Vec<BoundaryCell> = vec![(4, 2, 0, 1), (9, 0, 1, 2), (4, 0, 0, 1), (4, 1, 0, 3)];
    assert_eq!(
        group_boundaries(&cells),
        vec![
            (4, vec![(0, 0, 1), (1, 0, 3), (2, 0, 1)]),
            (9, vec![(0, 1, 2)]),
        ]
    );
}

/// ARC-131: client defaults come from one place. A fresh session's keys
/// are `Chords::with_defaults()`'s, and applying that chord set (what an
/// absent config file resolves to) yields its display defaults: the
/// `boxes` glyphs and the label on.
#[test]
fn session_defaults_come_from_chords_with_defaults() {
    let defaults = crate::mux::config::Chords::with_defaults();
    let mut session = WindowSession::new(80, 25);
    assert_eq!(session.chords.input_route.prefix, defaults.prefix);
    assert_eq!(session.chords.input_route.literal, defaults.prefix);
    assert_eq!(session.chords.input_route.reload_key, defaults.reload);
    assert_eq!(session.chords.management, defaults.management);
    assert_eq!(session.chords.resize_step, defaults.resize_step);

    let file = crate::mux::config::ConfigFile::default();
    assert!(session.apply_chords(&defaults, &file));
    assert_eq!(session.render_opts.glyphs.name(), defaults.border_lines);
    // Per-pane boxes are the default border style: the default glyph set
    // is the one that draws a box around every pane (Paul, 2026-12-08).
    assert_eq!(defaults.border_lines, "boxes");
    assert!(
        session.render_opts.pane_borders && session.renderer.pane_borders,
        "per-pane boxes are the default border style"
    );
    assert_eq!(
        session.render_opts.show_label_in_border,
        defaults.show_label_in_border
    );
    assert_eq!(session.render_opts.pane_gaps, defaults.pane_gaps);
    assert_eq!(
        session.render_opts.scrollbar_gutter,
        defaults.scrollbar_gutter
    );
    assert_eq!(
        session.cursor.change_cursor_shape,
        defaults.change_cursor_shape
    );
    // No theme key: the built-in look, no palette anywhere.
    assert_eq!(defaults.theme, "default");
    assert!(session.renderer.palette().is_none());
    assert!(session.chrome.tab_strip.palette.is_none());
    assert!(session.chrome.status_row.palette.is_none());
}

/// `[client] theme`: a preset reaches every painter (renderer, tab
/// strip, status row) through the launch/reload path; `auto` re-picks
/// when the host background answers AFTER the chords applied (the launch
/// order: config first, then the OSC 11 probe) and when a mode-2031
/// report arrives; explicit border colors beat the theme's.
#[test]
fn theme_presets_and_auto_follow_the_host() {
    use crate::mux::theme::{palette, Appearance};
    let resolve = |text: &str| {
        let file: crate::mux::config::ConfigFile = toml::from_str(text).expect("parses");
        let chords = crate::mux::config::reload_client_chords(
            &file,
            &crate::mux::config::Chords::with_defaults(),
        )
        .expect("resolves");
        (file, chords)
    };
    let mut session = WindowSession::new(80, 25);

    let (file, chords) = resolve("[client]\ntheme = \"nord\"\n");
    session.apply_chords(&chords, &file);
    let nord = palette("nord");
    assert!(nord.is_some());
    assert_eq!(session.renderer.palette(), nord);
    assert_eq!(session.chrome.tab_strip.palette, nord);
    assert_eq!(session.chrome.status_row.palette, nord);
    let accent = crate::mux::theme::rt(nord.unwrap().accent);
    let overlay = crate::mux::theme::rt(nord.unwrap().overlay0);
    assert_eq!(
        session.renderer.border_colors(),
        (Some(accent), Some(overlay))
    );

    // Explicit border colors win over the theme.
    let (file, chords) = resolve("[client]\ntheme = \"nord\"\nborder-active-color = \"#010203\"\n");
    session.apply_chords(&chords, &file);
    assert_eq!(
        session.renderer.border_colors(),
        (Some(RtColor::Rgb(1, 2, 3)), Some(overlay))
    );

    // auto: no probe answer yet = the dark pick (`default`).
    let (file, chords) = resolve("[client]\ntheme = \"auto\"\ntheme-light = \"one-light\"\n");
    session.apply_chords(&chords, &file);
    assert!(session.renderer.palette().is_none(), "dark host = default");
    // The probe answers light afterwards: the fill and the pick follow.
    session.observe_host_background((0xfa, 0xfa, 0xfa));
    assert_eq!(
        session.renderer.background(),
        Some(RtColor::Rgb(250, 250, 250))
    );
    assert_eq!(session.renderer.palette(), palette("one-light"));
    assert_eq!(session.chrome.status_row.palette, palette("one-light"));
    // A mode-2031 dark report flips it back and outranks inference.
    session.observe_host_appearance(Appearance::Dark);
    assert!(session.renderer.palette().is_none());
    session.observe_host_background((0xff, 0xff, 0xff));
    assert!(session.renderer.palette().is_none(), "the report wins");
    // A reload to a fixed preset ignores the host.
    let (file, chords) = resolve("[client]\ntheme = \"dracula\"\n");
    session.apply_chords(&chords, &file);
    assert_eq!(session.renderer.palette(), palette("dracula"));
}

/// The render screen guard enables bracketed paste (DECSET 2004) on the
/// host for the TUI's lifetime and disables it on drop: a host (par-term)
/// that tracks child 2004 then delivers every paste as one framed
/// `ESC[200~…ESC[201~` run the scanner can route (a multi-line paste
/// reaching panes as raw newlines made pane apps like claude code submit
/// line-by-line). Mirrors tmux's own outer-terminal 2004 handling.
#[test]
fn screen_guard_sequences_enable_and_disable_bracketed_paste() {
    let enter = super::RenderScreenGuard::enter_sequence().as_bytes();
    assert!(
        enter.windows(8).any(|w| w == b"\x1b[?2004h"),
        "enter must enable DECSET 2004 so hosts bracket pastes: {enter:?}"
    );
    assert!(
        enter.windows(8).any(|w| w == b"\x1b[?2031h"),
        "the existing theme-report cue stays: {enter:?}"
    );
    assert!(
        enter.windows(8).any(|w| w == b"\x1b[?2032h"),
        "enter must enable drop-target reporting (DECSET 2032): {enter:?}"
    );
    assert!(
        enter.windows(8).any(|w| w == b"\x1b[?1004h"),
        "enter must ask for focus reports: {enter:?}"
    );
    let exit = super::RenderScreenGuard::exit_sequence().as_bytes();
    assert!(
        exit.windows(8).any(|w| w == b"\x1b[?1004l"),
        "exit must stop focus reports: {exit:?}"
    );
    assert!(
        exit.windows(8).any(|w| w == b"\x1b[?2004l"),
        "exit must disable DECSET 2004: {exit:?}"
    );
    assert!(
        exit.windows(8).any(|w| w == b"\x1b[?2032l"),
        "exit must disable drop-target reporting: {exit:?}"
    );
    assert!(
        exit.windows(11).any(|w| w == b"\x1b]22;text\x1b\\"),
        "the pointer-restore cue stays: {exit:?}"
    );
    assert!(
        exit.windows(5).any(|w| w == b"\x1b[0 q"),
        "exit must give the host its own cursor shape back: {exit:?}"
    );
}

/// ARC-129: the render screen guard restores on an early `?` return —
/// the path the old trailing manual restore skipped (a config or seed
/// error used to leave the host in the alternate screen with mouse
/// capture on). Headless (`tty: false`) it emits nothing but still drops.
#[test]
fn render_screen_guard_drops_on_early_error() {
    fn guarded(fail: bool) -> Result<(), String> {
        let _screen_guard = RenderScreenGuard::enter(false);
        if fail {
            Err("seed failed".to_string())?;
        }
        Ok(())
    }
    let before = super::screen_guard_drops::count();
    assert!(guarded(true).is_err());
    assert_eq!(
        super::screen_guard_drops::count(),
        before + 1,
        "dropped on Err"
    );
    assert!(guarded(false).is_ok());
    assert_eq!(
        super::screen_guard_drops::count(),
        before + 2,
        "dropped on Ok"
    );
}

/// ARC-122: the ring colors read off the focused pane's right ring
/// edge (`active`) and the unfocused pane's (`plain`) after the session
/// re-laid a `{cols/2 | cols/2}` split; `x0` is the panes' left offset
/// (the side panel's width).
fn assert_ring_colors(
    session: &mut WindowSession,
    x0: u16,
    cols: u16,
    active: RtColor,
    plain: RtColor,
) {
    session.renderer.focus(1);
    session.renderer.render_frame();
    let half = cols / 2;
    assert_eq!(
        session.renderer.cell(x0 + half - 1, 5).expect("c").fg,
        active,
        "the focused ring keeps border-active-color"
    );
    assert_eq!(
        session.renderer.cell(x0 + cols - 1, 5).expect("c").fg,
        plain,
        "the unfocused ring keeps border-color"
    );
}

/// The `%layout-change` a size report of `cols`x`rows` against `%1`
/// queues: an even two-pane split of `@0`.
fn two_pane_notify(cols: u16, rows: u16) -> std::collections::HashMap<String, String> {
    let half = cols / 2;
    let layout = format!("0000,{cols}x{rows},0,0{{{half}x{rows},0,0,1,{half}x{rows},{half},0,2}}");
    let mut notify = std::collections::HashMap::new();
    notify.insert(
        format!("refresh-client -t %1 -C {cols}x{rows}"),
        format!("%layout-change @0 {layout} {layout} *"),
    );
    notify
}

/// The pane replays (`refresh-client -t %N` WITHOUT a `-C` size report)
/// among recorded wire lines.
fn replay_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|l| l.starts_with("refresh-client -t %") && !l.contains(" -C "))
        .cloned()
        .collect()
}

/// A `%layout-change @0` line splitting `cols`x`rows` evenly between
/// `%1` and `%2`.
fn two_pane_layout_line(cols: u16, rows: u16) -> String {
    let half = cols / 2;
    let layout = format!("0000,{cols}x{rows},0,0{{{half}x{rows},0,0,1,{half}x{rows},{half},0,2}}");
    format!("%layout-change @0 {layout} {layout} *")
}

/// Four side-by-side panes (%1..%4) over an 80-col window.
const FOUR_PANE: &str = "0000,80x24,0,0{20x24,0,0,1,20x24,20,0,2,20x24,40,0,3,20x24,60,0,4}";

/// A fake daemon advertising `list-windows all`, scripted with five
/// sessions whose `-a` rows put `@0` in `$4`.
fn five_session_script() -> FakeScript {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-commands".to_string(),
        "list-windows targeted all\nfeatures replay-held-state".to_string(),
    );
    replies.insert(
        "list-sessions".to_string(),
        (0..5)
            .map(|n| format!("+0: main: ${n}: s{n}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    replies.insert("list-workspaces".to_string(), "+0: main active".to_string());
    replies.insert(
        "list-windows -a".to_string(),
        (0..5)
            .map(|n| format!("${n} @{} * w{n}", (n + 1) % 5))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    replies.insert("pane-title -t %1".to_string(), "one".to_string());
    FakeScript {
        replies,
        ..FakeScript::default()
    }
}

const THREE_PANE: &str = "0000,90x24,0,0{30x24,0,0,1,30x24,30,0,2,30x24,60,0,3}";

/// A fake daemon advertising `client-snapshot v1` (ENH-043), scripted
/// with one snapshot of `@0`: 2 workspaces, 3 sessions, 2 windows, 3
/// panes, 2 agents.
fn snapshot_script() -> FakeScript {
    let mut replies = std::collections::HashMap::new();
    replies.insert(
        "list-commands".to_string(),
        "client-snapshot v1\nlist-commands\nfeatures replay-held-state\n".to_string(),
    );
    replies.insert(
        "client-snapshot -t @0".to_string(),
        [
            "snapshot 1",
            "workspace +0 * main",
            "workspace +1 - side",
            "session $0 - +0 one",
            "session $1 * +0 two",
            "session $2 - +1 three",
            "window @0 * edit",
            "window @1 - logs",
            "pane %1 build output",
            "pane %2 tests",
            "pane %3",
            "agent %1 claude working hook",
            "agent %3 kimi blocked hook",
        ]
        .join("\n"),
    );
    FakeScript {
        replies,
        ..FakeScript::default()
    }
}

fn snapshot_session() -> WindowSession {
    let mut session = WindowSession::new(90, 26);
    session
        .renderer
        .apply_layout(parse_layout(THREE_PANE).expect("parses"));
    session.window = "@0".to_string();
    session.sidebar.set(true);
    session.renderer.focus(1);
    session
}

/// Every line the fake daemon receives within 300 ms.
fn received_within_300ms(rx: &std::sync::mpsc::Receiver<(String, String)>) -> Vec<String> {
    let mut lines = Vec::new();
    while let Ok((_, line)) = rx.recv_timeout(std::time::Duration::from_millis(300)) {
        lines.push(line);
    }
    lines
}

/// Feed `payload` as one bracketed paste in 1000-byte host reads, the
/// terminator split `split` bytes in, and return the bytes `pane` was sent.
fn paste_in_reads(
    session: &mut WindowSession,
    conn: &mut crate::mux::attach::conn::AttachConn,
    rx: &std::sync::mpsc::Receiver<(String, String)>,
    pane: &str,
    payload: &[u8],
    split: usize,
) -> Vec<u8> {
    let head = [&b"\x1b[200~"[..], payload, &b"\x1b[201~"[..split]].concat();
    for read in head.chunks(1000) {
        session.route_stdin_bytes(conn, read);
    }
    session.route_stdin_bytes(conn, &b"\x1b[201~"[split..]);
    drain_backlog(session, conn);
    let prefix = format!("send-keys -t {pane} -H ");
    drained(rx)
        .iter()
        .filter_map(|line| line.strip_prefix(&prefix))
        .flat_map(|hex| hex.split(' '))
        .map(|byte| u8::from_str_radix(byte, 16).expect("hex"))
        .collect()
}

/// A 3 MiB payload of three-byte characters, past several 1 MiB holds, and
/// the one framed paste it must arrive as.
fn big_paste() -> (Vec<u8>, Vec<u8>) {
    let payload = "\u{6f22}".repeat(1_050_000).into_bytes();
    let framed = [&b"\x1b[200~"[..], &payload[..], &b"\x1b[201~"[..]].concat();
    (payload, framed)
}

fn assert_same_bytes(got: &[u8], want: &[u8]) {
    let ends = |b: &[u8]| {
        b.windows(6)
            .filter(|w| *w == b"\x1b[200~" || *w == b"\x1b[201~")
            .count()
    };
    assert_eq!(
        (got.len(), ends(got)),
        (want.len(), ends(want)),
        "length and paste markers"
    );
    assert!(got == want, "the pasted bytes changed");
}

/// Send every parked input byte and wait for the daemon to answer.
fn drain_backlog(session: &mut WindowSession, conn: &mut crate::mux::attach::conn::AttachConn) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        settle(session, conn);
        if session.stdin_backlog.is_empty() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the backlog never drained"
        );
        session.flush_stdin_backlog(conn);
    }
}
