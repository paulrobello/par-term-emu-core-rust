//! Border colors at runtime (card 01a2583bde9f): the color palette on the
//! settings dialog's border color rows and on the focused pane, the
//! border-color chord, and a pane's own border color as the daemon
//! reports it.

use super::super::modal_palette::PaletteTarget;
use super::*;

fn rgb(r: u8, g: u8, b: u8) -> RtColor {
    RtColor::Rgb(r, g, b)
}

/// The palette's first two named colors, and the first one dimmed (the
/// chord pairs each named color with 55 percent of it).
fn blue() -> RtColor {
    rgb(0x89, 0xb4, 0xfa)
}
fn dim_blue() -> RtColor {
    rgb(0x4b, 0x63, 0x89)
}
fn indigo() -> RtColor {
    rgb(0xb4, 0xbe, 0xfe)
}
fn red() -> RtColor {
    rgb(0xff, 0x5c, 0x57)
}

/// A config file for the session to write to.
fn config_file(session: &mut WindowSession, tag: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(format!("{tag}.toml"));
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path);
    dir
}

fn written(session: &WindowSession) -> String {
    std::fs::read_to_string(session.settings_path.as_ref().expect("a config path"))
        .expect("the config file is readable")
}

// ---- The settings dialog's border color rows ----

/// Enter on `focus color` opens the palette, not the typed-hex prompt.
/// Moving previews on the focused border at once and writes nothing;
/// Escape puts the color in force back and returns to the dialog on the
/// same row.
#[test]
fn settings_focus_color_row_opens_the_palette_and_previews() {
    let (_rx, mut conn, mut session) = command_menu_session("palette-focus");
    let _dir = config_file(&mut session, "palette-focus");
    session.enter_settings();
    // Borders tab (one Tab); `focus color` is row 4.
    session.route_stdin_bytes(&mut conn, b"\tjjjj\r");
    let Modal::Palette(state) = &session.modals.current else {
        panic!("the palette opened: {:?}", session.modals.current)
    };
    assert!(
        matches!(
            state.target,
            PaletteTarget::Setting {
                key: "border-active-color",
                ..
            }
        ),
        "it colors the focused border: {:?}",
        state.target
    );
    assert_eq!(state.selected, 0, "the built-in colors start on `default`");
    let rows = overlay_text(&session);
    assert!(rows[0].contains("focus color"), "{rows:?}");
    assert!(
        rows[1].contains("default") && rows[1].contains("blue"),
        "the grid starts with the built-in and the first named color: {rows:?}"
    );
    assert!(
        rows[4].contains("custom…"),
        "the typed-hex prompt is the palette's last cell: {rows:?}"
    );
    assert_eq!(
        session.render_opts.border_active, None,
        "opening changes nothing"
    );

    // Right: blue is previewed on the focused border; the other border
    // and the config file are untouched.
    session.route_stdin_bytes(&mut conn, b"l");
    assert_eq!(session.render_opts.border_active, Some(blue()));
    assert_eq!(session.render_opts.border_plain, None);
    assert!(!written(&session).contains("border-active-color"));
    // Down lands on rose, one row below blue in the four-wide grid,
    // and left stops at the row's first column.
    session.route_stdin_bytes(&mut conn, b"j");
    assert_eq!(
        session.render_opts.border_active,
        Some(rgb(0xeb, 0xa0, 0xac)),
        "rose: one row down from blue, same column"
    );
    session.route_stdin_bytes(&mut conn, b"h");
    assert_eq!(
        session.render_opts.border_active,
        Some(rgb(0xf5, 0xc2, 0xe7)),
        "magenta, one column left of rose"
    );
    session.route_stdin_bytes(&mut conn, b"hh");
    assert_eq!(
        session.render_opts.border_active,
        Some(rgb(0xf5, 0xc2, 0xe7)),
        "left stops at the grid's first column"
    );

    // Escape: the color in force goes back, the dialog returns on its row.
    session.route_stdin_bytes(&mut conn, b"\x1b");
    assert_eq!(session.render_opts.border_active, None, "Escape restores");
    assert!(!written(&session).contains("border-active-color"));
    let Modal::Settings(state) = &session.modals.current else {
        panic!("back to the dialog: {:?}", session.modals.current)
    };
    assert_eq!(state.selected, 4, "on the row it left");
}

/// Enter on the palette keeps the color: written to the config file,
/// reloaded, applied, and the dialog is back on its row.
#[test]
fn settings_palette_enter_writes_the_color_and_returns_to_the_dialog() {
    let (rx, mut conn, mut session) = command_menu_session("palette-keep");
    let _dir = config_file(&mut session, "palette-keep");
    session.enter_settings();
    // Borders tab; `border color` is row 5.
    session.route_stdin_bytes(&mut conn, b"\tjjjjj\r");
    let Modal::Palette(state) = &session.modals.current else {
        panic!("the palette opened: {:?}", session.modals.current)
    };
    assert!(
        matches!(
            state.target,
            PaletteTarget::Setting {
                key: "border-color",
                ..
            }
        ),
        "it colors the unfocused borders: {:?}",
        state.target
    );
    // Right twice is indigo; Enter keeps it.
    session.route_stdin_bytes(&mut conn, b"ll\r");
    settle(&mut session, &mut conn);
    let written = written(&session);
    assert!(
        written.contains("border-color = \"#b4befe\""),
        "kept means written: {written}"
    );
    assert_eq!(wait_recorded(&rx, "reload-config"), "reload-config");
    assert_eq!(session.render_opts.border_plain, Some(indigo()), "applied");
    assert_eq!(
        session.render_opts.border_active, None,
        "the other border is untouched"
    );
    let Modal::Settings(state) = &session.modals.current else {
        panic!("back to the dialog: {:?}", session.modals.current)
    };
    assert_eq!(state.selected, 5);
    assert!(
        session
            .chrome
            .flash_text()
            .is_some_and(|text| text == "border color: indigo"),
        "the status row names the kept color"
    );
}

/// `default` keeps the built-in colors: the config key is written empty
/// and the color in force clears.
#[test]
fn settings_palette_default_clears_the_color_in_force() {
    let (rx, mut conn, mut session) = command_menu_session("palette-default");
    let _dir = config_file(&mut session, "palette-default");
    session.set_border_colors(Some(rgb(1, 2, 3)), None);
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\tjjjj\r");
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    assert_eq!(wait_recorded(&rx, "reload-config"), "reload-config");
    assert!(
        written(&session).contains("border-active-color = \"\""),
        "default writes the empty override: {}",
        written(&session)
    );
    assert_eq!(session.render_opts.border_active, None);
    assert!(matches!(session.modals.current, Modal::Settings(_)));
}

/// The palette's `custom…` cell opens the typed-hex prompt seeded with
/// the color in force; leaving the prompt returns to the dialog.
#[test]
fn settings_palette_custom_opens_the_hex_prompt() {
    let (_rx, mut conn, mut session) = command_menu_session("palette-custom");
    let _dir = config_file(&mut session, "palette-custom");
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\tjjjj\r");
    // The grid's last cell of the last row: three rights, three downs.
    session.route_stdin_bytes(&mut conn, b"llljjj\r");
    let Modal::Prompt(prompt) = &session.modals.current else {
        panic!("the hex prompt opened: {:?}", session.modals.current)
    };
    assert_eq!(prompt.text, "", "an unset color seeds empty");
    session.route_stdin_bytes(&mut conn, b"\x1b");
    let Modal::Settings(state) = &session.modals.current else {
        panic!("back to the dialog: {:?}", session.modals.current)
    };
    assert_eq!(state.selected, 4);
}

/// The selected cell is the reversed band, wherever it sits in the grid:
/// under the heading, on the selected cell's ten columns, and nowhere else.
#[test]
fn the_palette_highlights_the_selected_cell() {
    const CELL: usize = 10;
    let (_rx, mut conn, mut session) = command_menu_session("palette-highlight");
    let _dir = config_file(&mut session, "palette-highlight");
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\tjjjj\r");
    session.renderer.render_frame();
    let (x0, y0, _inner, _height) = session
        .renderer
        .overlay_geometry()
        .expect("the palette's overlay");
    let reversed = |session: &WindowSession, x: usize, y: usize| {
        session.renderer.frames.buffer[(x as u16, y as u16)]
            .modifier
            .contains(RtModifier::REVERSED)
    };
    // The overlay's row 1 (under the heading) is the grid's first row;
    // its inner column 2 is inside `default`, and 10 further is `blue`.
    let (default_cell, blue_cell) = (x0 + 1 + 2, x0 + 1 + CELL + 2);
    let grid_row = y0 + 1 + 1;
    assert!(
        reversed(&session, default_cell, grid_row),
        "`default` is the reversed band"
    );
    assert!(
        !reversed(&session, blue_cell, grid_row),
        "`blue` is not while `default` is selected"
    );

    session.route_stdin_bytes(&mut conn, b"l");
    session.renderer.render_frame();
    assert!(
        reversed(&session, blue_cell, grid_row),
        "`blue` is the band once selected"
    );
    assert!(
        !reversed(&session, default_cell, grid_row),
        "`default` no longer is"
    );
    assert!(
        !reversed(&session, default_cell, y0 + 1),
        "the heading is not part of the band"
    );
}

// ---- The border-color chord ----

/// `prefix b` steps the border colors to the next named preset — the
/// focused and the unfocused border together — shows it at once and
/// writes the pair to the config file.
#[test]
fn border_color_chord_shows_and_writes_the_next_preset() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("reload-config".to_string(), String::new());
    let (_rx, mut conn, mut session) = two_pane_session(
        "bordercolors",
        FakeScript {
            replies,
            ..Default::default()
        },
    );
    let _dir = config_file(&mut session, "bordercolors");
    assert_eq!(
        (
            session.render_opts.border_active,
            session.render_opts.border_plain
        ),
        (None, None),
        "the built-in colors to start"
    );

    chord(&mut session, &mut conn, b'b');

    assert_eq!(session.render_opts.border_active, Some(blue()));
    assert_eq!(session.render_opts.border_plain, Some(dim_blue()));
    let written = written(&session);
    assert!(
        written.contains("border-active-color = \"#89b4fa\"")
            && written.contains("border-color = \"#4b6389\""),
        "the pair is written: {written}"
    );
    assert_eq!(
        session.chrome.flash_text(),
        Some("border colors: blue"),
        "the status row names the preset"
    );
}

/// The chord walks every named color and wraps to the built-in colors,
/// which it writes as empty overrides; colors that are no preset (typed
/// by hand) step to the first named one.
#[test]
fn border_color_chord_wraps_and_steps_from_hand_typed_colors() {
    let mut replies = std::collections::HashMap::new();
    replies.insert("reload-config".to_string(), String::new());
    let (_rx, mut conn, mut session) = two_pane_session(
        "borderwrap",
        FakeScript {
            replies,
            ..Default::default()
        },
    );
    let _dir = config_file(&mut session, "borderwrap");

    // Hand-typed colors: the first press lands on the first named color.
    session.set_border_colors(Some(rgb(1, 2, 3)), Some(rgb(4, 5, 6)));
    chord(&mut session, &mut conn, b'b');
    assert_eq!(
        session.chrome.flash_text(),
        Some("border colors: blue"),
        "a hand-typed pair steps to the first named color"
    );

    // Every named color, then the wrap.
    let names = super::super::colors::NAMED_COLORS
        .iter()
        .map(|named| named.name)
        .collect::<Vec<_>>();
    for name in names.iter().skip(1) {
        chord(&mut session, &mut conn, b'b');
        assert_eq!(
            session.chrome.flash_text(),
            Some(format!("border colors: {name}").as_str()),
            "the next preset in order"
        );
    }
    chord(&mut session, &mut conn, b'b');
    assert_eq!(session.chrome.flash_text(), Some("border colors: default"));
    assert_eq!(
        (
            session.render_opts.border_active,
            session.render_opts.border_plain
        ),
        (None, None),
        "the wrap lands on the built-in colors"
    );
    let written = written(&session);
    assert!(
        written.contains("border-active-color = \"\"") && written.contains("border-color = \"\""),
        "the built-in colors are written as empty overrides: {written}"
    );
    chord(&mut session, &mut conn, b'b');
    assert_eq!(session.chrome.flash_text(), Some("border colors: blue"));
}

// ---- The pane-color chord ----

/// `prefix m` opens the palette on the focused pane's own border color.
/// Moving previews on that pane only and sends nothing; Enter keeps it by
/// telling the daemon; the preview stays until the daemon's word arrives.
#[test]
fn pane_color_chord_previews_and_keeps_the_focused_pane_color() {
    let (rx, mut conn, mut session) = two_pane_session("panecolor", FakeScript::default());
    session.renderer.focus(2);

    chord(&mut session, &mut conn, b'm');

    let Modal::Palette(state) = &session.modals.current else {
        panic!("the palette opened: {:?}", session.modals.current)
    };
    assert_eq!(state.target, PaletteTarget::Pane(2));
    let rows = overlay_text(&session);
    assert!(rows[0].contains("pane %2"), "{rows:?}");
    assert!(
        !rows.iter().any(|row| row.contains("custom…")),
        "a pane has no typed-hex cell: {rows:?}"
    );

    // Two columns right and a row down from `default` is red (the grid
    // is four wide: default, blue, indigo, violet / magenta, rose, red,
    // orange).
    session.route_stdin_bytes(&mut conn, b"llj");
    assert_eq!(session.renderer.pane_color(2), Some(red()));
    assert_eq!(
        session.renderer.pane_color(1),
        None,
        "the other pane is untouched"
    );
    assert_eq!(
        (
            session.render_opts.border_active,
            session.render_opts.border_plain
        ),
        (None, None),
        "the client's border colors are untouched"
    );
    assert!(
        received_within_300ms(&rx).is_empty(),
        "a preview sends nothing"
    );

    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    assert!(
        matches!(session.modals.current, Modal::None),
        "the palette closed: {:?}",
        session.modals.current
    );
    assert_eq!(
        wait_recorded(&rx, "select-pane"),
        "select-pane -t %2 -b '#ff5c57'",
        "the daemon is told in the stored spelling"
    );
    assert_eq!(
        session.renderer.pane_color(2),
        Some(red()),
        "the preview stays until the daemon confirms it"
    );
}

/// Escape from the pane palette puts the pane's color back and tells the
/// daemon nothing; `default` asks the daemon to clear it.
#[test]
fn pane_color_chord_escape_restores_and_default_clears() {
    let (rx, mut conn, mut session) = two_pane_session("panecancel", FakeScript::default());
    session.renderer.focus(1);
    session.renderer.set_pane_color(1, Some(blue()));

    chord(&mut session, &mut conn, b'm');
    session.route_stdin_bytes(&mut conn, b"l");
    assert_eq!(session.renderer.pane_color(1), Some(indigo()), "previewed");
    session.route_stdin_bytes(&mut conn, b"\x1b");
    assert_eq!(
        session.renderer.pane_color(1),
        Some(blue()),
        "Escape restores"
    );
    assert!(matches!(session.modals.current, Modal::None));
    assert!(received_within_300ms(&rx).is_empty(), "nothing was sent");

    // The palette opens on the pane's current color: blue is selected.
    chord(&mut session, &mut conn, b'm');
    let Modal::Palette(state) = &session.modals.current else {
        panic!("the palette opened")
    };
    assert_eq!(state.selected, 1, "blue, the color in force, is selected");
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    assert_eq!(
        wait_recorded(&rx, "select-pane"),
        "select-pane -t %1 -b '#89b4fa'",
        "keeping the color in force sends it"
    );

    // From `default` (the first cell) Enter clears the pane's color.
    session.renderer.set_pane_color(1, None);
    chord(&mut session, &mut conn, b'm');
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    assert_eq!(
        wait_recorded(&rx, "select-pane"),
        "select-pane -t %1 -b ''",
        "default asks the daemon to clear the color"
    );
    assert!(
        session
            .chrome
            .flash_text()
            .is_some_and(|text| text == "pane color: default"),
        "the status row names it"
    );
}

// ---- Painting ----

/// A pane with its own border color paints its box in that color whether
/// it is focused (bold) or not (plain); the other panes keep the client's
/// colors.
#[test]
fn a_pane_with_its_own_color_paints_its_box_in_it() {
    let layout = parse_layout(THREE_PANE).expect("parses");
    let mut renderer = PaneRenderer::new(90, 24, Glyphs::Boxes);
    renderer.apply_layout(layout);
    renderer.set_pane_borders(true);
    renderer.set_pane_color(2, Some(red()));

    renderer.focus(1);
    renderer.render_frame();
    let own = &renderer.frames.buffer[(30, 0)];
    assert_eq!(own.fg, red(), "the marked pane's ring is its own color");
    assert!(
        !own.modifier.contains(RtModifier::BOLD),
        "plain while unfocused"
    );
    let focused = &renderer.frames.buffer[(0, 0)];
    assert_eq!(
        focused.fg,
        RtColor::Indexed(14),
        "the focused pane keeps the accent"
    );
    assert!(focused.modifier.contains(RtModifier::BOLD));
    let other = &renderer.frames.buffer[(60, 0)];
    assert_eq!(
        other.fg,
        RtColor::Reset,
        "an unmarked pane keeps the plain look"
    );
    assert!(other.modifier.contains(RtModifier::DIM));

    renderer.focus(2);
    renderer.render_frame();
    let own = &renderer.frames.buffer[(30, 0)];
    assert_eq!(own.fg, red(), "still its own color while focused");
    assert!(
        own.modifier.contains(RtModifier::BOLD),
        "bold while focused"
    );

    // Clearing hands the pane back to the client's colors.
    renderer.set_pane_color(2, None);
    renderer.render_frame();
    let cleared = &renderer.frames.buffer[(30, 0)];
    assert_eq!(cleared.fg, RtColor::Indexed(14));
    assert!(cleared.modifier.contains(RtModifier::BOLD));
}

/// With shared dividers, a marked pane's color takes the half of the
/// divider nearer it, on the tmux half rule.
#[test]
fn a_marked_pane_tints_its_half_of_a_shared_divider() {
    let layout = parse_layout(THREE_PANE).expect("parses");
    let mut renderer = PaneRenderer::new(90, 24, Glyphs::Unicode);
    renderer.apply_layout(layout);
    renderer.set_pane_color(3, Some(red()));

    // The divider at x=59 is shared by panes 2 (top half) and 3 (bottom
    // half); pane 1 is focused.
    renderer.focus(1);
    renderer.render_frame();
    let top = &renderer.frames.buffer[(59, 0)];
    assert_eq!(
        top.fg,
        RtColor::Reset,
        "the unmarked pane's half is the plain look"
    );
    assert!(top.modifier.contains(RtModifier::DIM));
    let bottom = &renderer.frames.buffer[(59, 23)];
    assert_eq!(bottom.fg, red(), "the marked pane's half is its own color");
    assert!(!bottom.modifier.contains(RtModifier::BOLD));

    renderer.focus(3);
    renderer.render_frame();
    let bottom = &renderer.frames.buffer[(59, 23)];
    assert_eq!(bottom.fg, red());
    assert!(
        bottom.modifier.contains(RtModifier::BOLD),
        "bold while focused"
    );
    let top = &renderer.frames.buffer[(59, 0)];
    assert!(
        top.modifier.contains(RtModifier::DIM),
        "the other half stays plain"
    );
}

// ---- What the daemon reports ----

/// A fake daemon advertising `client-snapshot v1` whose shown window
/// carries one pane's own border color.
fn color_snapshot_script() -> FakeScript {
    let mut script = snapshot_script();
    let body = script
        .replies
        .get_mut("client-snapshot -t @0")
        .expect("the snapshot reply");
    body.push_str("\npanecolor %2 #ff8800");
    script
}

/// The client snapshot seeds each pane's own border color: a pane with a
/// `panecolor` row paints in it, a pane without one has none.
#[test]
fn the_client_snapshot_seeds_each_pane_own_border_color() {
    let (rx, mut conn) = fake_daemon("snapcolor", color_snapshot_script());
    let mut session = snapshot_session();
    session.refresh_status_facts(&mut conn).expect("seed");
    session.refresh_pane_titles(&mut conn).expect("pane facts");
    drained(&rx);
    assert_eq!(
        session.status.pane_colors(),
        [(2, "#ff8800".to_string())].as_slice()
    );
    assert_eq!(session.renderer.pane_color(2), Some(rgb(0xff, 0x88, 0x00)));
    assert_eq!(session.renderer.pane_color(1), None);
    assert_eq!(session.renderer.pane_color(3), None);
}

/// A later snapshot is authoritative: a color the daemon no longer
/// reports is dropped, and a new one is painted.
#[test]
fn a_later_snapshot_replaces_the_pane_colors() {
    let (rx, mut conn) = fake_daemon("snapcolor2", color_snapshot_script());
    let mut session = snapshot_session();
    session.renderer.set_pane_color(3, Some(blue()));
    session.refresh_status_facts(&mut conn).expect("seed");
    session.refresh_pane_titles(&mut conn).expect("pane facts");
    drained(&rx);
    assert_eq!(
        session.renderer.pane_color(3),
        None,
        "not in the snapshot: dropped"
    );
    assert_eq!(session.renderer.pane_color(2), Some(rgb(0xff, 0x88, 0x00)));
}

/// `%pane-border-color` patches the shown pane's color without a query —
/// set, cleared, and ignored for a pane the view is not showing — and the
/// cached snapshot rows follow.
#[test]
fn pane_border_color_events_patch_without_a_query() {
    let (rx, mut conn) = fake_daemon("snapcolor3", color_snapshot_script());
    let mut session = snapshot_session();
    session.refresh_status_facts(&mut conn).expect("seed");
    session.refresh_pane_titles(&mut conn).expect("pane facts");
    session.status_inflight.dirty = false;
    drained(&rx);

    session.handle_event(TmuxNotification::PaneBorderColor {
        pane_id: "%1".to_string(),
        color: "#00ff00".to_string(),
    });
    assert_eq!(session.renderer.pane_color(1), Some(rgb(0x00, 0xff, 0x00)));
    assert_eq!(
        session.status.pane_colors(),
        [(2, "#ff8800".to_string()), (1, "#00ff00".to_string())].as_slice()
    );

    session.handle_event(TmuxNotification::PaneBorderColor {
        pane_id: "%2".to_string(),
        color: String::new(),
    });
    assert_eq!(
        session.renderer.pane_color(2),
        None,
        "an empty color clears it"
    );
    assert_eq!(
        session.status.pane_colors(),
        [(1, "#00ff00".to_string())].as_slice()
    );

    session.handle_event(TmuxNotification::PaneBorderColor {
        pane_id: "%9".to_string(),
        color: "#ff0000".to_string(),
    });
    assert_eq!(
        session.renderer.pane_color(9),
        None,
        "another window's pane"
    );
    assert_eq!(
        session.status.pane_colors(),
        [(1, "#00ff00".to_string())].as_slice()
    );
    assert!(!session.status_inflight.dirty, "the payload is the fact");
    assert!(received_within_300ms(&rx).is_empty(), "no round trip");
}

/// While the palette previews a pane, the daemon's word for that pane
/// does not overwrite the preview; once it closes, the next word does.
#[test]
fn a_previewing_palette_keeps_its_color_against_the_daemon() {
    let (rx, mut conn, mut session) = two_pane_session("panepreview", FakeScript::default());
    session.renderer.focus(1);
    chord(&mut session, &mut conn, b'm');
    session.route_stdin_bytes(&mut conn, b"l");
    assert_eq!(session.renderer.pane_color(1), Some(blue()));

    session.handle_event(TmuxNotification::PaneBorderColor {
        pane_id: "%1".to_string(),
        color: "#00ff00".to_string(),
    });
    assert_eq!(
        session.renderer.pane_color(1),
        Some(blue()),
        "the preview holds"
    );
    assert_eq!(
        session.status.pane_colors(),
        [(1, "#00ff00".to_string())].as_slice(),
        "the cached fact still follows the daemon"
    );

    session.route_stdin_bytes(&mut conn, b"\x1b");
    assert!(matches!(session.modals.current, Modal::None));
    assert!(
        received_within_300ms(&rx).is_empty(),
        "a preview and its cancel send nothing"
    );
    session.handle_event(TmuxNotification::PaneBorderColor {
        pane_id: "%1".to_string(),
        color: "#00ff00".to_string(),
    });
    assert_eq!(session.renderer.pane_color(1), Some(rgb(0x00, 0xff, 0x00)));
}

/// A daemon that refuses `select-pane -b` (one without the flag) gets the
/// preview taken back: the pane keeps the color it had and the status row
/// carries the refusal, not the kept color.
#[test]
fn a_refused_pane_color_puts_the_old_one_back() {
    let (rx, mut conn, mut session) = two_pane_session(
        "panerefused",
        FakeScript {
            failing: ["select-pane *"].into_iter().map(str::to_string).collect(),
            ..FakeScript::default()
        },
    );
    session.renderer.focus(1);
    session.renderer.set_pane_color(1, Some(blue()));

    chord(&mut session, &mut conn, b'm');
    session.route_stdin_bytes(&mut conn, b"l");
    assert_eq!(session.renderer.pane_color(1), Some(indigo()), "previewed");
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);

    assert_eq!(
        wait_recorded(&rx, "select-pane"),
        "select-pane -t %1 -b '#b4befe'"
    );
    assert_eq!(
        session.renderer.pane_color(1),
        Some(blue()),
        "the refusal puts the pane's color back"
    );
    assert!(
        session
            .chrome
            .flash_text()
            .is_some_and(|text| text.starts_with("pane color: ") && !text.ends_with("indigo")),
        "the status row carries the refusal: {:?}",
        session.chrome.flash_text()
    );
}

/// A colour changed elsewhere while the palette previews the pane leaves
/// the preview alone, and Escape then shows that colour.
#[test]
fn escape_shows_the_color_pushed_while_the_palette_was_open() {
    let (_rx, mut conn, mut session) = two_pane_session("panepush", FakeScript::default());
    session.renderer.focus(1);
    session.renderer.set_pane_color(1, Some(blue()));
    for (pushed, after) in [("#00ff00", Some(rgb(0x00, 0xff, 0x00))), ("", None)] {
        chord(&mut session, &mut conn, b'm');
        session.route_stdin_bytes(&mut conn, b"l");
        let previewed = session.renderer.pane_color(1);
        session.handle_event(TmuxNotification::PaneBorderColor {
            pane_id: "%1".to_string(),
            color: pushed.to_string(),
        });
        assert_eq!(session.renderer.pane_color(1), previewed, "preview stays");
        session.route_stdin_bytes(&mut conn, b"\x1b");
        assert_eq!(session.renderer.pane_color(1), after, "pushed {pushed:?}");
    }
}

/// The same through a client snapshot, which also still paints the panes
/// the palette does not preview.
#[test]
fn escape_shows_the_color_a_snapshot_brought_while_the_palette_was_open() {
    let (rx, mut conn) = fake_daemon("snapcolor-palette", color_snapshot_script());
    let mut session = snapshot_session();
    session.refresh_status_facts(&mut conn).expect("seed");
    session.refresh_pane_titles(&mut conn).expect("pane facts");
    session.renderer.focus(2);
    session.renderer.set_pane_color(2, Some(blue()));
    chord(&mut session, &mut conn, b'm');
    let previewed = session.renderer.pane_color(2);
    session.renderer.set_pane_color(1, Some(blue()));
    session.refresh_pane_titles(&mut conn).expect("pane facts");
    drained(&rx);
    assert_eq!(session.renderer.pane_color(2), previewed, "preview stays");
    assert_eq!(session.renderer.pane_color(1), None, "other panes follow");
    session.route_stdin_bytes(&mut conn, b"\x1b");
    assert_eq!(session.renderer.pane_color(2), Some(rgb(0xff, 0x88, 0x00)));
}
