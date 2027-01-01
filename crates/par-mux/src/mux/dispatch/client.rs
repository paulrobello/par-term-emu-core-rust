//! Client-facing query and sizing handlers: refresh-client, list-agents,
//! and client-snapshot.

use super::*;
use crate::mux::layout::PaneChrome;

/// The client group's router; `route_command` sends only this group's
/// variants here.
pub(super) fn route_client_command(ctx: &Ctx<'_>, command: MuxCommand) -> Outcome {
    match command {
        MuxCommand::RefreshClient {
            pane,
            size,
            cell_pixels,
            chrome,
            history,
            graphics,
            tui,
        } => cmd_refresh_client(
            ctx,
            pane,
            size,
            cell_pixels,
            chrome.unwrap_or_default(),
            history,
            graphics,
            tui,
        ),
        MuxCommand::ListAgents => cmd_list_agents(ctx),
        MuxCommand::Events { since } => cmd_events(ctx, since),
        MuxCommand::ClientSnapshot { window } => cmd_client_snapshot(ctx, window),
        // The socket's connection loop serves pane streams before dispatch
        // (it owns the queue the stream narrows); a dispatch with no
        // connection behind it has nothing to stream into.
        MuxCommand::PaneStream { control, .. } => Outcome::err(
            ctx,
            if control {
                "control-pane: needs a socket connection"
            } else {
                "observe-pane: needs a socket connection"
            },
        ),
        other => unreachable!("route_command sent a non-client command: {other:?}"),
    }
}

#[allow(clippy::too_many_arguments)] // one per command flag
pub(super) fn cmd_refresh_client(
    ctx: &Ctx<'_>,
    pane: Option<Target<PaneId>>,
    size: Option<(u16, u16)>,
    cell_pixels: Option<(u16, u16)>,
    chrome: PaneChrome,
    history: Option<usize>,
    graphics: bool,
    tui: bool,
) -> Outcome {
    // `-T`: the connection is the attach TUI until it disconnects. A
    // dispatch with no connection identity (embedder/test) declares nothing.
    if tui {
        if let Some(client_id) = ctx.client_id {
            ctx.tree.lock().declare_attach_tui(client_id);
        }
    }
    // `-p` is applied first and independently of `-C` and of the target:
    // the cell size is daemon-wide state every later re-fit reads
    // (sync_pane_sizes), so a report lands the pixels even when the grid
    // resize below fails, and a pixels-only report re-fits at the current
    // grid through the same sync path. This runs before pane resolution so
    // the attach handshake's target-less report takes effect.
    let mut resized_cells = None;
    if let Some((cell_w, cell_h)) = cell_pixels {
        let mut tree = ctx.tree.lock();
        if tree.client_cell_pixels != Some((cell_w, cell_h)) {
            resized_cells = Some(TmuxNotification::CellSize {
                width: cell_w,
                height: cell_h,
            });
        }
        tree.set_client_cell_pixels(cell_w, cell_h);
    }
    let outcome = match (pane, size) {
        (None, Some(size)) => refresh_newest_window(ctx, size, chrome),
        // A targetless, sizeless refresh is a no-op. The one-shot
        // prelude relies on this reply even on older daemons.
        (None, None) => Outcome::ok(ctx, ""),
        (Some(pane), size) => {
            let resolved = ctx.tree.lock().resolve_pane_target(pane);
            match (resolved, size) {
                (Ok(pane), Some(size)) => refresh_pane_window(ctx, pane, size, chrome),
                (Ok(pane), None) => replay_pane_screen(ctx, pane, history, graphics),
                (Err(err), _) => Outcome::err(ctx, &err.to_string()),
            }
        }
    };
    // Also when the rest of the report failed: the size has changed.
    match resized_cells {
        Some(notification) => outcome.notifying(notification),
        None => outcome,
    }
}

/// The target-less size-report form (the attach handshake's shape):
/// never a replay — replay is what the -t form exists for, and resyncing
/// a pane the client never named would push it screen bytes of the wrong
/// pane. `-C` records the report as the connection's sizing contribution
/// against the window it displays (the bare form's documented stand-in:
/// the newest session's active window) and re-fits that window to the
/// smallest-attached-client minimum.
fn refresh_newest_window(ctx: &Ctx<'_>, size: (u16, u16), chrome: PaneChrome) -> Outcome {
    let outcome: Result<(WindowId, Vec<WindowId>), String> = {
        let mut guard = ctx.tree.lock();
        // Newest = highest id (ids are monotonic). The map has no
        // insertion order, so this is the deterministic spelling of bare
        // new-window's documented stand-in.
        match guard.sessions().into_iter().max() {
            Some(session) => {
                let window = guard
                    .session(session)
                    .and_then(|s| s.windows.get(s.active).copied());
                match window {
                    Some(window_id) => apply_size_report(
                        ctx,
                        &mut guard,
                        window_id,
                        size,
                        chrome,
                        crate::mux::tree::FocusSource::Fallback,
                    )
                    .map(|resized| (window_id, resized))
                    .map_err(|err| err.to_string()),
                    None => Err(format!("no such session: {session}")),
                }
            }
            None => Err("no sessions exist to size".to_string()),
        }
    };
    match outcome {
        Ok((window_id, resized)) => size_report_outcome(ctx, window_id, resized),
        Err(err) => Outcome::err(ctx, &err),
    }
}

/// The window-size policy's input: a client's renderer reports its grid
/// against one of the window's panes; the report is recorded as that
/// connection's sizing contribution and the window re-fits to the
/// smallest-attached-client minimum. Every pane terminal re-fits to the
/// re-divided geometry (less the declared `-I` chrome) — followed by a
/// %layout-change so clients re-render (the seed path requires one even
/// when the minimum did not move the grid).
fn refresh_pane_window(
    ctx: &Ctx<'_>,
    pane: PaneId,
    size: (u16, u16),
    chrome: PaneChrome,
) -> Outcome {
    let outcome = {
        let mut guard = ctx.tree.lock();
        match guard.window_of_pane(pane) {
            Some(window_id) => apply_size_report(
                ctx,
                &mut guard,
                window_id,
                size,
                chrome,
                crate::mux::tree::FocusSource::Report,
            )
            .map(|resized| (window_id, resized)),
            None => Err(MuxError::NoSuchPane(pane)),
        }
    };
    match outcome {
        Ok((window_id, resized)) => size_report_outcome(ctx, window_id, resized),
        Err(err) => Outcome::err(ctx, &err.to_string()),
    }
}

/// Resync (D5.4): replay the pane's state as the screen-restore
/// encoder's byte stream so a reattached client's emulator reproduces it
/// exactly — the main screen's scrollback first (a reattached pane can
/// scroll back), alt-screen selection (a TUI replays its TUI screen),
/// then the styled content with absolute row addressing (`\x1b[R;1H`; a
/// `\n`-joined reply staircases: LF preserves the column), attributes via
/// SGR (a plain reply loses every color), trailing background-styled
/// cells (plain text trims them), and finally the cursor
/// position/visibility/style and the input modes a full-screen app's next
/// %output deltas assume.
fn replay_pane_screen(
    ctx: &Ctx<'_>,
    pane: PaneId,
    history: Option<usize>,
    graphics: bool,
) -> Outcome {
    let guard = ctx.tree.lock();
    match guard.pane(pane) {
        Some(target) => {
            let terminal = target.terminal();
            let terminal = terminal.read();
            // The export-time apply stamp rides the closing line's flags,
            // not the body: the body is the seed byte stream (card
            // 01a205ba). Sample it under the same read guard as the seed:
            // an unapplied `%output` chunk's stamp will be higher.
            Outcome::ok_flags(
                ctx,
                &replay_reply_body_with_history(&terminal, history, graphics),
                &pane_replay_flags(&terminal, target.apply_generation(), target.dead()),
            )
        }
        None => Outcome::err(ctx, &format!("no such pane: {pane}")),
    }
}

/// [`replay_reply_flags`], with no keyboard state or colours for a finished
/// process: it asked for nothing.
fn pane_replay_flags(
    terminal: &par_term_emu_core::terminal::Terminal,
    generation: u64,
    dead: bool,
) -> String {
    let (hidden, colors, stack, keyboard, modify_other_keys) = if dead {
        (String::new(), String::new(), String::new(), 0, 0)
    } else {
        (
            hidden_keyboard_token(terminal),
            program_colors(terminal),
            keyboard_stack_token(terminal),
            terminal.keyboard_flags(),
            terminal.modify_other_keys_mode(),
        )
    };
    closing_line_flags(
        terminal,
        generation,
        &hidden,
        &colors,
        &stack,
        keyboard,
        modify_other_keys,
    )
}

/// The closing line's flag space of a pane replay reply: the export-time
/// apply stamp `gen=<N>`, the client's replay fence (card 01a205ba);
/// `reflow=1` when the pane's terminal resizes the xterm.js way (ENH-045);
/// the colours the program set, which the body leaves out (`colors=<base64>`,
/// see [`program_colors`]); and the keyboard state the body does not carry, the
/// pane's Kitty keyboard
/// flag stack (`kbdstack=`, see [`keyboard_stack_token`]),
/// flags (`kbd=<flags>`) and modifyOtherKeys level (`mok=<level>`). A client
/// that mirrors the pane's bytes reads `reflow=1` to resize its own terminal
/// the same way (card 01a22d75): a refit replays no pane that is already on
/// screen, so a mirror left on the default reflow sits one row off this grid
/// after every change to the pane's row count. A client that rebuilds its
/// mirror from the replay has no other source for the keyboard state; both
/// tokens are written when zero, so that a missing token means a daemon that
/// does not say. `kbdmain=` is the main screen's keyboard state while the
/// alternate screen is shown (see [`hidden_keyboard_token`]). `cell=<width>x<height>` is the pane terminal's cell size in
/// pixels, which a mirror's image spans follow, written once a client has
/// reported one. Read under the same guard as the body.
pub(crate) fn replay_reply_flags(
    terminal: &par_term_emu_core::terminal::Terminal,
    generation: u64,
) -> String {
    closing_line_flags(
        terminal,
        generation,
        &hidden_keyboard_token(terminal),
        &program_colors(terminal),
        &keyboard_stack_token(terminal),
        terminal.keyboard_flags(),
        terminal.modify_other_keys_mode(),
    )
}

/// The `colors=` value of a replay: the base64 of
/// [`Terminal::program_color_sequences`](par_term_emu_core::terminal::Terminal::program_color_sequences),
/// empty when the program set no colour.
pub(crate) fn program_colors(terminal: &par_term_emu_core::terminal::Terminal) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(terminal.program_color_sequences())
}

/// ` kbdstack=<n,n,...>`: the newest entries of the pane's keyboard flag
/// stack, oldest first. Empty when the stack is empty or holds one 0, which
/// `kbd=` alone rebuilds.
fn keyboard_stack_token(terminal: &par_term_emu_core::terminal::Terminal) -> String {
    let stack = terminal.keyboard_stack();
    let newest = &stack[stack.len().saturating_sub(MAX_SEEDED_KEYBOARD_ENTRIES)..];
    if matches!(newest, [] | [0]) {
        return String::new();
    }
    let entries: Vec<String> = newest.iter().map(u16::to_string).collect();
    format!(" kbdstack={}", entries.join(","))
}

/// ` kbdmain=<n,n,...>`: the main screen's keyboard state while the alternate
/// screen is shown, the newest entries of its stack (oldest first) and then
/// its flags. Empty when there is none, see
/// [`Terminal::hidden_keyboard_state`](par_term_emu_core::terminal::Terminal::hidden_keyboard_state).
pub(crate) fn hidden_keyboard_token(terminal: &par_term_emu_core::terminal::Terminal) -> String {
    let Some((stack, flags)) = terminal.hidden_keyboard_state() else {
        return String::new();
    };
    let newest = &stack[stack.len().saturating_sub(MAX_SEEDED_KEYBOARD_ENTRIES)..];
    let entries: Vec<String> = newest
        .iter()
        .chain(std::iter::once(&flags))
        .map(u16::to_string)
        .collect();
    format!(" kbdmain={}", entries.join(","))
}

/// The most keyboard stack entries a replay names.
/// cap: Kitty keyboard stack entries a pane replay names.
const MAX_SEEDED_KEYBOARD_ENTRIES: usize = 16;

fn closing_line_flags(
    terminal: &par_term_emu_core::terminal::Terminal,
    generation: u64,
    hidden: &str,
    colors: &str,
    stack: &str,
    keyboard: u16,
    modify_other_keys: u8,
) -> String {
    let mut flags = format!("1 gen={generation}");
    if terminal.xterm_resize() {
        flags.push_str(" reflow=1");
    }
    flags.push_str(&format!(
        "{hidden} colors={colors}{stack} kbd={keyboard} mok={modify_other_keys}"
    ));
    // 1x2 is the placeholder of a terminal no client has told a size: a
    // mirror keeps its own then.
    let (width, height) = terminal.cell_dimensions();
    if (width, height) != (1, 2) {
        flags.push_str(&format!(" cell={width}x{height}"));
    }
    flags
}

/// The streaming `Connected.graphics` replay caps the seed section
/// mirrors (src/streaming/session.rs): the mirror re-applies its own
/// authoritative caps at ingest, these bound the transfer.
const SEED_GRAPHICS_MAX_FRAMES: usize = 24;
const SEED_GRAPHICS_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Marker lines framing the seed's graphics section. Reply-block bodies
/// are inert on the wire (only `%begin`/`%end` frame them), but a pane
/// can print any text, so the mirror splits on the LAST begin marker.
const GRAPHICS_SEED_BEGIN: &str = "%graphics-begin";
const GRAPHICS_SEED_END: &str = "%graphics-end";

/// The longest user variable names and values one seed carries together.
/// cap: Bytes of user variable names and values a pane replay sends for the badge.
const SEED_USER_VAR_MAX_BYTES: usize = 64 * 1024;

/// One `%uservar <base64 name> <base64 value>` line for each user variable: a
/// mirror evaluates the badge formats it is told later itself, so any of them
/// may be named. Those the current format names come first, the rest by name;
/// one that does not fit in [`SEED_USER_VAR_MAX_BYTES`] is left out.
fn badge_user_vars(terminal: &par_term_emu_core::terminal::Terminal) -> Vec<String> {
    use base64::Engine as _;
    let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
    let named = terminal
        .badge_format()
        .map(par_term_emu_core::badge::badge_format_variables)
        .unwrap_or_default();
    let mut rest: Vec<&String> = terminal.get_user_vars().keys().collect();
    rest.sort_unstable();
    let mut seen = std::collections::HashSet::new();
    let mut total = 0usize;
    let mut lines = Vec::new();
    for name in named.iter().chain(rest) {
        let Some(value) = terminal.get_user_var(name) else {
            continue;
        };
        let size = name.len() + value.len();
        if total + size > SEED_USER_VAR_MAX_BYTES || !seen.insert(name) {
            continue;
        }
        total += size;
        lines.push(format!("%uservar {} {}", encode(name), encode(value)));
    }
    lines
}

/// `%modes` for the set modes that change what later output does to a mirror
/// and that the replay body leaves out: Sixel display mode (`sdm=1`) and the
/// stream extent of DECSACE (`sace=1`).
fn modes_line(terminal: &par_term_emu_core::terminal::Terminal) -> Option<String> {
    let modes: String = [
        (terminal.sixel_display_mode(), " sdm=1"),
        (terminal.attribute_change_extent_is_stream(), " sace=1"),
    ]
    .iter()
    .filter_map(|&(set, token)| set.then_some(token))
    .collect();
    (!modes.is_empty()).then(|| format!("%modes{modes}"))
}

/// The seed's `%graphics` section: `%modes` (see [`modes_line`]),
/// `%badge <base64>` after its user variables (`%uservar`), with an
/// empty value when the badge is unset, and `%pointer <base64>` when set.
/// Graphics placements follow, newest first, bounded like the streaming
/// connect replay (frame count, aggregate bytes, per-frame payload).
/// One line per placement: `%gfx <id> <col> <row> <width> <height>
/// <base64-rgba>` — the shape `apply_inline_image` ingests, so a mirror
/// reconstructs every placement without re-decoding an image format. A
/// placement with a display size is followed by `%gfxcells <id> <cols>
/// <rows>`, the cells it still shows. It is a line of its own because a
/// streamer takes a `%gfx` line only with exactly those seven fields.
/// A Kitty placement is also followed by `%gfxkitty <id> <image-id>
/// <placement-id or -> <z>`, and after all placements each stored Kitty
/// image is one `%gfximage <image-id> <width> <height> <base64-rgba>`,
/// newest first, inside the same caps. A placement relative to another one of
/// the section has `%gfxchild <id> <image-id> <placement-id or -> <z>
/// <parent-image> <parent-placement or -> <dx> <dy>` in place of `%gfxkitty`.
/// Older streamers skip all three.
pub(crate) fn replay_reply_body_with_history(
    terminal: &par_term_emu_core::terminal::Terminal,
    history: Option<usize>,
    graphics: bool,
) -> String {
    let mut seed = terminal.export_screen_restore_sequence_with_history(history);
    if graphics {
        seed.push('\n');
        seed.push_str(&graphics_seed_section(terminal));
    }
    seed
}

/// [`replay_reply_body_with_history`] with the whole history.
#[cfg(test)]
pub(crate) fn replay_reply_body(
    terminal: &par_term_emu_core::terminal::Terminal,
    graphics: bool,
) -> String {
    replay_reply_body_with_history(terminal, None, graphics)
}

fn graphics_seed_section(terminal: &par_term_emu_core::terminal::Terminal) -> String {
    use base64::Engine as _;
    use par_term_emu_core::graphics::GraphicProtocol;
    let store = terminal.all_graphics();
    let mut lines: Vec<String> = modes_line(terminal).into_iter().collect();
    lines.extend(badge_user_vars(terminal));
    // Values a program chooses, so encoded: a line break would end the line.
    let encode = |value: &str| base64::engine::general_purpose::STANDARD.encode(value);
    lines.push(format!(
        "%badge {}",
        encode(terminal.badge_format().unwrap_or_default())
    ));
    if let Some(value) = terminal.pointer_shape() {
        lines.push(format!("%pointer {}", encode(value)));
    }
    let mut images = 0usize;
    let mut aggregate = 0usize;
    // The relative placements sent, each with the line its own goes after.
    let mut children = Vec::new();
    // The sent placements a child can follow: the mirror knows them by id.
    let mut named = std::collections::HashSet::new();
    for graphic in store.iter().rev() {
        // The line has no field for a source crop or for rows above the
        // screen: send only the pixels the pane shows.
        let Some((width, height, pixels)) = graphic.visible_rgba(terminal.cell_dimensions()) else {
            continue;
        };
        if images >= SEED_GRAPHICS_MAX_FRAMES || aggregate + pixels.len() > SEED_GRAPHICS_MAX_BYTES
        {
            break;
        }
        images += 1;
        aggregate += pixels.len();
        lines.push(format!(
            "%gfx {} {} {} {} {} {}",
            graphic.id,
            graphic.position.0,
            graphic.position.1,
            width,
            height,
            base64::engine::general_purpose::STANDARD.encode(pixels),
        ));
        if let Some((cols, rows)) = sized_span(graphic, terminal.cell_dimensions()) {
            lines.push(format!("%gfxcells {} {cols} {rows}", graphic.id));
        }
        if let (GraphicProtocol::Kitty, Some(image)) = (graphic.protocol, graphic.kitty_image_id) {
            if graphic.parent_image_id.is_some() {
                children.push((lines.len(), graphic));
            } else {
                named.insert(graphic.id);
                lines.push(format!(
                    "%gfxkitty {} {image} {} {}",
                    graphic.id,
                    id_or_dash(graphic.kitty_placement_id),
                    graphic.placement.z_index
                ));
            }
        }
    }
    // A child is sent as one only when the placement it follows is sent with
    // its ids: a mirror deletes a child without a parent. Whole passes, since
    // a parent can itself be a child.
    let mut child_lines = Vec::new();
    let mut found = true;
    while std::mem::take(&mut found) {
        children.retain(|&(at, child)| {
            let Some(parent) = parent_of(store, child).filter(|p| named.contains(&p.id)) else {
                return true;
            };
            // Between the positions sent: rows scrolled off are cut already.
            let offset = |from: usize, to: usize| to as i64 - from as i64;
            child_lines.push((
                at,
                format!(
                    "%gfxchild {} {} {} {} {} {} {} {}",
                    child.id,
                    child.kitty_image_id.unwrap_or_default(),
                    id_or_dash(child.kitty_placement_id),
                    child.placement.z_index,
                    child.parent_image_id.unwrap_or_default(),
                    id_or_dash(child.parent_placement_id.filter(|&p| p != 0)),
                    offset(parent.position.0, child.position.0),
                    offset(parent.position.1, child.position.1),
                ),
            ));
            named.insert(child.id);
            found = true;
            false
        });
    }
    // From the back, so that the earlier places stay right.
    child_lines.sort_by_key(|&(at, _)| std::cmp::Reverse(at));
    for (at, line) in child_lines {
        lines.insert(at, line);
    }
    for (id, width, height, pixels) in terminal.graphics_store().kitty_images() {
        if images >= SEED_GRAPHICS_MAX_FRAMES || aggregate + pixels.len() > SEED_GRAPHICS_MAX_BYTES
        {
            break;
        }
        images += 1;
        aggregate += pixels.len();
        lines.push(format!(
            "%gfximage {id} {width} {height} {}",
            base64::engine::general_purpose::STANDARD.encode(pixels.as_slice()),
        ));
    }
    let mut section = String::from(GRAPHICS_SEED_BEGIN);
    for line in lines {
        section.push('\n');
        section.push_str(&line);
    }
    section.push('\n');
    section.push_str(GRAPHICS_SEED_END);
    section
}

fn id_or_dash(id: Option<u32>) -> String {
    id.map_or_else(|| "-".to_string(), |id| id.to_string())
}

/// The placement `child` follows: the first of its screen that the `P=`/`Q=`
/// pair names, `Q=0` naming any placement of the image.
fn parent_of<'a>(
    store: &'a [par_term_emu_core::graphics::TerminalGraphic],
    child: &par_term_emu_core::graphics::TerminalGraphic,
) -> Option<&'a par_term_emu_core::graphics::TerminalGraphic> {
    let placement = child.parent_placement_id.unwrap_or(0);
    store.iter().find(|g| {
        g.placement.buffer == child.placement.buffer
            && g.kitty_image_id == child.parent_image_id
            && (placement == 0 || g.kitty_placement_id == Some(placement))
    })
}

/// The cells a placement with a display size still shows, as `(cols, rows)`.
/// `None` for one drawn at its pixel size: a span would change how a mirror
/// cuts the rows that scroll off it.
fn sized_span(
    graphic: &par_term_emu_core::graphics::TerminalGraphic,
    cell: (u32, u32),
) -> Option<(usize, usize)> {
    let sized = |axis: Option<u32>| axis.is_some_and(|cells| cells > 0);
    if !sized(graphic.placement.columns) && !sized(graphic.placement.rows) {
        return None;
    }
    let (cols, rows) = graphic.cell_span(cell.0, cell.1);
    let rows = rows.saturating_sub(graphic.scroll_offset_rows);
    (cols > 0 && rows > 0).then_some((cols, rows))
}

/// The issuing connection selected `window` for itself (`select-window`,
/// `switch-client -t`, `select-workspace`): its seen focus lands there
/// and holds against size reports still in flight for the window it
/// left. Embedder/test dispatch has no connection and pins nothing.
pub(super) fn pin_issuer_focus(ctx: &Ctx<'_>, guard: &mut MuxTree, window: WindowId) {
    if let Some(client_id) = ctx.client_id {
        guard.set_client_focus(client_id, window, crate::mux::tree::FocusSource::Selection);
    }
}

/// Record a `-C` size report against `window_id` — the connection's
/// sizing contribution, or the legacy direct resize when dispatch has no
/// connection identity (embedder/test dispatch) — and return every
/// window the re-fit moved.
fn apply_size_report(
    ctx: &Ctx<'_>,
    guard: &mut MuxTree,
    window_id: WindowId,
    (cols, rows): (u16, u16),
    chrome: PaneChrome,
    focus: crate::mux::tree::FocusSource,
) -> Result<Vec<WindowId>, MuxError> {
    match ctx.client_id {
        Some(client_id) => {
            guard.set_client_focus(client_id, window_id, focus);
            Ok(guard.set_client_view(client_id, window_id, cols, rows, chrome))
        }
        None => guard
            .resize_window_with_chrome(window_id, cols, rows, chrome)
            .map(|()| vec![window_id]),
    }
}

/// The ok reply for a size report: the reported window's
/// `%layout-change` first, then every other window the re-fit moved.
/// A report that did not move its window (a viewer larger than the
/// window's minimum, or a repeat) broadcasts nothing for it — but the
/// reporter still needs the geometry: a client that just switched windows
/// learns the layout from its own re-seed report, so the window's
/// `%layout-change` goes to the issuer alone. Broadcasting it woke every
/// other client into a re-seed and re-report, and two differently-sized
/// clients flip-flopped (the manual-pass htop sort-panel oscillation).
fn size_report_outcome(ctx: &Ctx<'_>, window_id: WindowId, resized: Vec<WindowId>) -> Outcome {
    if !resized.contains(&window_id) {
        let notification = {
            let guard = ctx.tree.lock();
            layout_change_notification(&guard, window_id)
        };
        let outcome = match notification {
            Some(notification) => Outcome::ok(ctx, "").telling_issuer(notification),
            None => Outcome::ok(ctx, ""),
        };
        return resized
            .into_iter()
            .fold(outcome, |outcome, extra| outcome.with_layout(extra));
    }
    resized
        .into_iter()
        .filter(|extra| *extra != window_id)
        .fold(
            Outcome::ok(ctx, "").with_layout(window_id),
            |outcome, extra| outcome.with_layout(extra),
        )
}

/// How long a `working` agent's silence — no pane output, no accepted hook
/// report, and no progress of its transcript or process tree
/// ([`crate::mux::progress`]) — before the roster derives `stalled=1` for
/// it. The card bound: a hung tool call is distinguishable from active
/// work within five minutes.
/// cap: Milliseconds of no output, report, or agent progress before a working agent reads stalled.
const STALLED_AFTER_MS: u64 = 5 * 60 * 1000;

/// Build one roster row: pane, agent, state, source, then zero or more
/// whitespace-free `key=value` tokens — `reason=<base64>` (blocked
/// reason), `telemetry=<base64>`, `host_telemetry=<base64>`, and
/// `ws=<id>` (the owning workspace, `+N` — the side panel's grouping
/// key), then the activity tokens: `last_activity_at=<epoch-ms>` (the
/// latest of the last processed pane output, the last accepted hook
/// report, and the last agent progress; absent when the pane never showed
/// any), `last_report_at=<epoch-ms>` (absent until a hook report),
/// `last_input_at=<epoch-ms>` (absent until a client sends a keystroke
/// or paste — the send-keys/paste-buffer stamp, separate from the hook
/// clock), `last_progress_at=<epoch-ms>` with `progress=<source>`
/// (`transcript` or `process` — absent until the agent showed one),
/// `print=1` when the agent runs headless (`claude -p`),
/// `superseded=1` when the pane's claim was displaced by another pane of
/// the same agent (card 01a25c88 — the pane stays listed with its state;
/// only the conversation's ownership moved), and `stalled=1` when the
/// state is `working` with no activity for five
/// minutes. Every token
/// after `source` is key=value, so a consumer parses positions 1-4 then
/// splits each remaining token on its first `=` (ARC-060: a free-text
/// reason column was ambiguous).
pub(super) struct RosterTokens<'a> {
    pub reason: Option<&'a str>,
    pub telemetry: Option<&'a str>,
    pub host_telemetry: Option<&'a str>,
    /// The pane's `last_activity_at` epoch ms (0 = none observed).
    pub activity_at: u64,
    /// The pane's `last_report_at` epoch ms (0 = no accepted report yet).
    pub report_at: u64,
    /// The pane's `last_input_at` epoch ms (0 = no client-sent input yet).
    pub input_at: u64,
    /// The pane's `last_progress_at` epoch ms (0 = no progress observed).
    pub progress_at: u64,
    /// Which signal last advanced: `transcript` or `process` (absent
    /// until one did).
    pub progress: Option<&'static str>,
    /// The pane's agent runs headless, as the daemon has observed.
    pub print: bool,
    /// The pane's claim was displaced (card 01a25c88): another pane of the
    /// same agent holds the session this claim still names. Rides the row
    /// as `superseded=1`.
    pub superseded: bool,
}

pub(super) fn roster_row(
    pane: PaneId,
    agent: &str,
    state: &str,
    source: &str,
    tokens: RosterTokens<'_>,
    ws: String,
) -> crate::mux::ipc::AgentRow {
    let mut extras = Vec::new();
    if let Some(reason) = tokens.reason {
        let encoded = base64::engine::general_purpose::STANDARD.encode(reason.as_bytes());
        extras.push(("reason".to_string(), encoded));
    }
    if let Some(telemetry) = tokens.telemetry {
        extras.push(("telemetry".to_string(), telemetry.to_string()));
    }
    if let Some(host) = tokens.host_telemetry {
        extras.push(("host_telemetry".to_string(), host.to_string()));
    }
    if !ws.is_empty() {
        extras.push(("ws".to_string(), ws));
    }
    if tokens.activity_at > 0 {
        extras.push((
            "last_activity_at".to_string(),
            tokens.activity_at.to_string(),
        ));
    }
    if tokens.report_at > 0 {
        extras.push(("last_report_at".to_string(), tokens.report_at.to_string()));
    }
    if tokens.input_at > 0 {
        extras.push(("last_input_at".to_string(), tokens.input_at.to_string()));
    }
    if tokens.print {
        extras.push(("print".to_string(), "1".to_string()));
    }
    if tokens.superseded {
        extras.push(("superseded".to_string(), "1".to_string()));
    }
    if tokens.progress_at > 0 {
        extras.push((
            "last_progress_at".to_string(),
            tokens.progress_at.to_string(),
        ));
    }
    if let Some(source) = tokens.progress {
        extras.push(("progress".to_string(), source.to_string()));
    }
    if state == "working" && tokens.activity_at > 0 {
        let now = crate::mux::pane::now_epoch_ms();
        if now.saturating_sub(tokens.activity_at) >= STALLED_AFTER_MS {
            extras.push(("stalled".to_string(), "1".to_string()));
        }
    }
    crate::mux::ipc::AgentRow {
        pane: pane.to_string(),
        agent: agent.to_string(),
        state: state.to_string(),
        source: source.to_string(),
        extras,
    }
}

/// `events [--since <seq>]`: the replayable lifecycle ring read. One reply
/// block, first line `head <seq>` (the highest recorded sequence number, 0
/// before the first event), then one line per retained event with a
/// sequence number strictly greater than `since`, in sequence order:
/// `<seq> <epoch-ms> <wire-line>` — the wire line exactly as a live client
/// would have received it on the push stream. Eviction past the ring
/// capacity shows up as holes in the sequence numbers, never renumbering.
pub(super) fn cmd_events(ctx: &Ctx<'_>, since: Option<u64>) -> Outcome {
    let guard = ctx.tree.lock();
    let mut body = format!("head {}", guard.events.head());
    for event in guard.events.since(since.unwrap_or(0)) {
        body.push_str(&format!("\n{} {} {}", event.seq, event.at_ms, event.line));
    }
    Outcome::ok(ctx, &body)
}

pub(super) fn cmd_list_agents(ctx: &Ctx<'_>) -> Outcome {
    // Wire contract: list-agents is the roster — one line per pane a
    // hook has CLAIMED or a pattern has MATCHED, `%N <agent> <state>
    // <source>` with source `hook` or `scrape` (T5.4 + the scrape
    // tier's provenance rule: a consumer must tell a claim from a
    // guess), then zero or more whitespace-free `key=value` tokens:
    // `reason=<base64>` (the blocked reason, standard base64 of the
    // whitespace-collapsed message), `telemetry=<base64>` /
    // `host_telemetry=<base64>` (fresh samples only), and the
    // activity/presence timestamps (`last_activity_at`, `last_report_at`,
    // `last_input_at` — the client-keystroke stamp, separate from the
    // hook clock). Every token
    // after `source` is key=value, so a consumer parses positions 1-4
    // then splits each remaining token on its first `=` — a free-text
    // reason column after `source` was ambiguous (ARC-060: a reason
    // reading `hook` or containing `telemetry=` defeated positional
    // parsers). Panes without state are absent outright: `unknown`
    // means no hook ever reported and no rule ever matched, never
    // "idle" (the Phase 5 ruling). Fixed shape, no -F — the T4.E
    // decision.
    let guard = ctx.tree.lock();
    Outcome::ok(ctx, &roster_rows(&guard).join("\n"))
}

/// The roster rows `list-agents` replies with, `%N <entry>` each, sorted
/// by pane id. Shared with `client-snapshot`'s `agent` rows (ENH-043).
pub(super) fn roster_rows(guard: &MuxTree) -> Vec<String> {
    let mut roster: Vec<(PaneId, crate::mux::ipc::AgentRow)> = guard
        .sessions()
        .iter()
        .filter_map(|sid| {
            let session = guard.session(*sid)?;
            // The pane's owning workspace (`ws=` extra on every row):
            // the side panel's grouping key.
            let ws = guard
                .session_workspace
                .get(sid)
                .map(ToString::to_string)
                .unwrap_or_default();
            let inner: Vec<(PaneId, crate::mux::ipc::AgentRow)> = session
                .windows
                .iter()
                .filter_map(|w| guard.window(*w).map(|win| (*w, win)))
                .flat_map(|(w, win)| win.panes().into_iter().map(move |p| (p, w)))
                .filter_map(|(p, w)| {
                    let pane = guard.pane(p)?;
                    let state = pane.metadata().get("agent_state")?;
                    let agent = pane.metadata().get("agent")?;
                    let source = pane
                        .metadata()
                        .get("agent_state_source")
                        .map(String::as_str)
                        .unwrap_or("hook");
                    // The blocked reason rides as one whitespace-free
                    // `reason=<base64>` token (same standard engine as the
                    // telemetry tokens). Absent message, no token.
                    let reason = pane.metadata().get("agent_message").map(String::as_str);
                    // Fresh telemetry rides as one final whitespace-free token
                    // (base64 of the canonical JSON — string values carry
                    // spaces). Stale or absent telemetry adds nothing, so a
                    // pane without it keeps the exact pre-telemetry row. The
                    // host probe's sibling token follows the same rule, aged
                    // per field — and neither ever triggers a probe: the roster
                    // reads only what the cadence thread already wrote.
                    let telemetry = crate::mux::hooks::fresh_telemetry_b64(pane.telemetry.as_ref());
                    let host = crate::mux::host_probe::fresh_host_telemetry_b64(
                        pane.host_telemetry.as_ref(),
                    );
                    let mut row = roster_row(
                        p,
                        agent,
                        state,
                        source,
                        RosterTokens {
                            reason,
                            telemetry,
                            host_telemetry: host.as_deref(),
                            activity_at: pane.last_activity_at(),
                            report_at: pane.last_report_at(),
                            input_at: pane.last_client_input_at(),
                            progress_at: pane.progress.last_progress_at,
                            progress: pane.progress.source,
                            print: pane.progress.print_mode(),
                            superseded: pane.metadata().get("agent_superseded").map(String::as_str)
                                == Some("1"),
                        },
                        ws.clone(),
                    );
                    // The owning session and window (`session=`/`win=`
                    // extras): the session strip's and the tabs' agent dots
                    // scope a roster row to its entry. Additive tokens — a
                    // client that never reads them parses the row fine.
                    row.extras.push(("session".to_string(), sid.to_string()));
                    row.extras.push(("win".to_string(), w.to_string()));
                    Some((p, row))
                })
                .collect::<Vec<_>>();
            Some(inner)
        })
        .flatten()
        .collect();
    roster.sort_by_key(|(pane, _)| *pane);
    roster.iter().map(|(_, row)| row.to_string()).collect()
}

/// `client-snapshot -t <window>` (ENH-043): the attach client's whole
/// status read in one reply, taken under one tree lock so it is
/// consistent. Wire contract, one row per line, first word the kind:
///
/// ```text
/// snapshot 1
/// workspace +W <*|-> <name>
/// session $N <*|-> +W <name>
/// restored <secs-since-boot-restore>
/// window @N <*|-> <name>
/// pane %N [<title>]
/// panecolor %N <#rrggbb>
/// agent %N <agent> <state> <source> [key=value…]
/// worktree +W <repo|worktree> <+P|-> <branch|-> <checkout>
/// git +W <branch> <ahead|-> <behind|->
/// ```
///
/// `workspace` rows in id order (`*` = the daemon's active workspace);
/// `session` rows in `list-sessions` order (`*` = the session owning the
/// window); a `restored` row names the boot restore's age in seconds and
/// is present only on a daemon whose tree came from a restart's restore;
/// `window` rows are the owner's windows (`*` = its active
/// window); `pane` rows follow `Window::panes()` with every `\r`/`\n` in
/// the title turned into a space; `agent` rows are exactly the
/// `list-agents` rows; `worktree` rows are exactly the `list-worktrees`
/// rows (the side panel's grouping); the `git` row is the displayed
/// session's workspace's git badge — the active pane's live cwd, else
/// the workspace's launch folder, served from the refresher thread's
/// cache alone (a reply path never spawns git); absent until the
/// refresher's first tick on the workspace, for a detached HEAD, a
/// non-repo, or when `[client] git-status` is off. Additive rule: clients ignore unknown row kinds and
/// trailing `key=value` tokens; a positional change bumps the version.
pub(super) fn cmd_client_snapshot(ctx: &Ctx<'_>, window: Target<WindowId>) -> Outcome {
    let guard = ctx.tree.lock();
    let window_id = match guard.resolve_window_target(window) {
        Ok(id) => id,
        Err(err) => return Outcome::err(ctx, &err.to_string()),
    };
    let Some(shown) = guard.window(window_id) else {
        return Outcome::err(ctx, &MuxError::NoSuchWindow(window_id).to_string());
    };
    let Some(owner) = guard.session_of_window(window_id) else {
        return Outcome::err(ctx, &format!("no session owns {window_id}"));
    };
    let mut lines = vec!["snapshot 1".to_string()];
    let active_workspace = guard.active_workspace();
    let mut workspaces = guard.workspaces();
    workspaces.sort();
    // Per-workspace git sources, resolved under the lock: each
    // workspace's active session's active pane's live cwd, else its
    // worktree checkout (the shared chain the refresher tick runs).
    let git_sources = crate::mux::git_status::badge_sources(&guard);
    for ws in workspaces.iter().filter_map(|id| guard.workspace(*id)) {
        let marker = if Some(ws.id) == active_workspace {
            '*'
        } else {
            '-'
        };
        lines.push(format!("workspace {} {marker} {}", ws.id, ws.name));
    }
    for ws in workspaces.iter().filter_map(|id| guard.workspace(*id)) {
        for session in ws.sessions.iter().filter_map(|id| guard.session(*id)) {
            let marker = if session.id == owner { '*' } else { '-' };
            lines.push(format!(
                "session {} {marker} {} {}",
                session.id, ws.id, session.name
            ));
        }
    }
    // The boot-restore marker: present only on a daemon whose tree came
    // from a restart's restore, carrying its age in seconds. The client
    // decides freshness; the additive rule keeps older clients parsing.
    if let Some(age) = guard.restored_age_secs() {
        lines.push(format!("restored {age}"));
    }
    if let Some(session) = guard.session(owner) {
        lines.extend(
            super::windows::session_window_rows(&guard, session)
                .into_iter()
                .map(|row| format!("window {row}")),
        );
    }
    for pane_id in shown.panes() {
        let title = guard
            .pane(pane_id)
            .map(|pane| pane.effective_title().replace(['\r', '\n'], " "))
            .unwrap_or_default();
        if title.is_empty() {
            lines.push(format!("pane {pane_id}"));
        } else {
            lines.push(format!("pane {pane_id} {title}"));
        }
    }
    // A pane's own border color (`select-pane -b`) is its own row kind:
    // the `pane` row's remainder is the title, so a trailing token there
    // would be read as part of it. Only panes with a color get a row.
    for pane_id in shown.panes() {
        if let Some(color) = guard.pane(pane_id).and_then(|pane| pane.border_color()) {
            lines.push(format!("panecolor {pane_id} {color}"));
        }
    }
    lines.extend(
        roster_rows(&guard)
            .into_iter()
            .map(|row| format!("agent {row}")),
    );
    lines.extend(
        super::worktrees::worktree_rows(&guard)
            .into_iter()
            .map(|row| format!("worktree {row}")),
    );
    drop(guard);
    // The git rows serve from the badge cache ALONE — the refresher
    // thread runs the bounded `git status` reads off every reply path
    // (the freeze contract), so a snapshot costs a map read per
    // workspace. The chain is per workspace, id order: the workspace's
    // active pane's live cwd, else its launch folder (its worktree
    // checkout). A workspace the refresher has not ticked on yet serves
    // no row until the next one.
    let git_enabled = ctx
        .config
        .map(|config| config.lock().git_status)
        .unwrap_or(true);
    if git_enabled {
        for (ws, cwd, launch) in &git_sources {
            if let Some(badge) = crate::mux::git_status::cached(crate::mux::git_status::badge_dir(
                cwd.as_deref(),
                launch.as_deref(),
            )) {
                lines.push(format!(
                    "git {}",
                    crate::mux::ipc::GitStatusRow {
                        id: ws.to_string(),
                        branch: badge.branch,
                        ahead: badge.ahead,
                        behind: badge.behind,
                    }
                ));
            }
        }
    }
    Outcome::ok(ctx, &lines.join("\n"))
}

#[cfg(test)]
mod graphics_seed_tests {
    use super::*;

    /// R3-038: a partly scrolled image seeds a mirror with its visible rows.
    #[test]
    fn a_scrolled_image_is_seeded_without_the_rows_above_the_screen() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 4);
        terminal.set_cell_dimensions(10, 20);
        // 10x60 RGBA, three rows: each row of cells has its own shade.
        let pixels: Vec<u8> = (0..60u8).flat_map(|y| [y / 20; 40]).collect();
        let data = base64::engine::general_purpose::STANDARD.encode(&pixels);
        terminal.process(format!("\x1b_Ga=T,f=32,s=10,v=60;{data}\x1b\\").as_bytes());
        terminal.process(b"\x1b[4;1H\n");

        let section = graphics_seed_section(&terminal);
        let line: Vec<&str> = section
            .lines()
            .find(|line| line.starts_with("%gfx "))
            .expect("%gfx")
            .split(' ')
            .collect();
        assert_eq!(&line[3..6], ["0", "10", "40"], "row, width, height");
        let sent = base64::engine::general_purpose::STANDARD
            .decode(line[6])
            .expect("base64");
        assert_eq!(sent, &pixels[20 * 40..]);
    }

    /// r4-mirror-11: a relative placement names its parent and the offset
    /// between the positions sent, unless the frame cap left the parent out.
    #[test]
    fn a_relative_placement_is_seeded_with_its_parent() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 8);
        terminal.process(
            b"\x1b_Ga=T,f=24,s=1,v=1,i=5,p=1,C=1;AAAA\x1b\\\
              \x1b_Ga=t,f=24,s=1,v=1,i=6;AAAA\x1b\\\
              \x1b_Ga=p,i=6,p=2,P=5,Q=1,H=4,V=1\x1b\\\
              \x1b_Ga=p,i=6,p=3,P=6,Q=2,H=-1,V=2\x1b\\",
        );
        let children = |section: &str| -> Vec<String> {
            let lines = section.lines().filter(|l| l.starts_with("%gfxchild "));
            lines
                .map(|l| l.splitn(3, ' ').nth(2).unwrap().to_string())
                .collect()
        };
        let section = graphics_seed_section(&terminal);
        assert_eq!(
            children(&section),
            ["6 3 0 6 2 -1 2", "6 2 0 5 1 4 1"],
            "{section}"
        );
        for _ in 0..SEED_GRAPHICS_MAX_FRAMES - 1 {
            terminal.process(b"\x1b_Ga=T,f=24,s=1,v=1,C=1;AAAA\x1b\\");
        }
        // The newest frames fill the cap: one child is in, its parent is not.
        let section = graphics_seed_section(&terminal);
        assert_eq!(children(&section), Vec::<String>::new(), "{section}");
    }

    /// The `(name, value)` of each `%uservar` line of `section`, in order.
    fn user_vars(section: &str) -> Vec<(String, String)> {
        use base64::Engine as _;
        let decode = |text: &str| {
            let bytes = base64::engine::general_purpose::STANDARD.decode(text);
            String::from_utf8(bytes.expect("base64")).expect("utf-8")
        };
        section
            .lines()
            .filter_map(|line| line.strip_prefix("%uservar "))
            .map(|line| {
                let (name, value) = line.split_once(' ').expect("name and value");
                (decode(name), decode(value))
            })
            .collect()
    }

    fn names(section: &str) -> Vec<String> {
        user_vars(section)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    }

    /// r4-mirror-04: the user variables a badge format names are seeded ahead
    /// of it and of the others, each once, within the byte cap.
    #[test]
    fn a_seed_names_the_user_variables_of_the_badge() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 4);
        for name in ["zed", "other", "branch", "abc"] {
            terminal.set_user_var(name.into(), "main".into());
        }
        terminal.set_badge_format(Some(
            "on \\(session.zed) \\(branch) \\(branch) \\(unset)".into(),
        ));
        let section = graphics_seed_section(&terminal);
        assert_eq!(names(&section), ["zed", "branch", "abc", "other"]);
        assert!(section.lines().any(|line| line.starts_with("%badge ")));

        // One that does not fit is left out, and the next ones still go.
        terminal.set_user_var("zed".into(), "v".repeat(SEED_USER_VAR_MAX_BYTES));
        terminal.set_user_var("abc".into(), "v".repeat(SEED_USER_VAR_MAX_BYTES - 20));
        let section = graphics_seed_section(&terminal);
        assert_eq!(names(&section), ["branch", "abc"]);
    }

    /// r5-new-code-09: a mirror opened before the program sets its badge has
    /// the variables the badge will name.
    #[test]
    fn a_mirror_given_the_badge_after_its_seed_fills_it_in() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 4);
        terminal.set_user_var("branch".into(), "main".into());
        let section = graphics_seed_section(&terminal);
        let mut mirror = par_term_emu_core::terminal::Terminal::new(20, 4);
        for (name, value) in user_vars(&section) {
            mirror.set_user_var(name, value);
        }
        mirror.set_badge_format(Some("on \\(branch)".into()));
        assert_eq!(mirror.evaluate_badge().as_deref(), Some("on main"));
    }

    /// r4-mirror-06: the modes a mirror's later output depends on are named
    /// while set.
    #[test]
    fn a_seed_names_sixel_display_and_attribute_extent() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 4);
        assert_eq!(
            graphics_seed_section(&terminal),
            "%graphics-begin\n%badge \n%graphics-end"
        );
        for (keys, want) in [
            (&b"\x1b[?80h"[..], "%modes sdm=1"),
            (b"\x1b[1*x", "%modes sdm=1 sace=1"),
            (b"\x1b[?80l", "%modes sace=1"),
        ] {
            terminal.process(keys);
            let section = graphics_seed_section(&terminal);
            assert_eq!(section.lines().nth(1), Some(want), "{section}");
        }
    }

    /// R3-038: a placement's source crop is what the pane shows.
    #[test]
    fn a_seed_holds_the_placements_source_crop() {
        use base64::Engine as _;
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 4);
        terminal.set_cell_dimensions(10, 20);
        // 4x2 RGBA, every byte distinct.
        let pixels: Vec<u8> = (0..32).collect();
        let data = base64::engine::general_purpose::STANDARD.encode(&pixels);
        terminal.process(format!("\x1b_Ga=T,f=32,s=4,v=2,x=1,y=1,w=2,h=1;{data}\x1b\\").as_bytes());

        let section = graphics_seed_section(&terminal);
        let line: Vec<&str> = section
            .lines()
            .find(|line| line.starts_with("%gfx "))
            .expect("%gfx")
            .split(' ')
            .collect();
        assert_eq!(&line[4..6], ["2", "1"], "width, height");
        let sent = base64::engine::general_purpose::STANDARD
            .decode(line[6])
            .expect("base64");
        assert_eq!(sent, &pixels[20..28]);
    }
}

#[cfg(test)]
mod seed_cell_tests {
    use super::*;

    fn pane(keys: &str) -> par_term_emu_core::terminal::Terminal {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(20, 12);
        terminal.set_cell_dimensions(10, 20);
        let data = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 30 * 30 * 4]);
        terminal.process(format!("\x1b_Ga=T,f=32,s=30,v=30{keys};{data}\x1b\\").as_bytes());
        terminal
    }

    fn cell_lines(section: &str) -> Vec<Vec<&str>> {
        section
            .lines()
            .filter(|line| line.starts_with("%gfxcells "))
            .map(|line| line.split(' ').skip(2).collect())
            .collect()
    }

    /// s3-03: a placement with a display size is seeded with its visible cell
    /// span on a line of its own; the `%gfx` line keeps its seven fields.
    #[test]
    fn a_sized_image_is_seeded_with_its_visible_cells() {
        for (keys, cells) in [(",c=10,r=8", ["10", "8"]), (",c=10", ["10", "5"])] {
            let terminal = pane(keys);
            let section = graphics_seed_section(&terminal);
            assert_eq!(cell_lines(&section), [cells], "{keys}: {section}");
            let lines: Vec<&str> = section.lines().collect();
            let cells_at = lines
                .iter()
                .position(|line| line.starts_with("%gfxcells "))
                .expect("a %gfxcells line");
            let gfx = lines[cells_at - 1];
            let cells_line = lines[cells_at];
            assert!(gfx.starts_with("%gfx "), "{keys}");
            assert_eq!(gfx.split(' ').count(), 7, "{keys}");
            assert_eq!(
                gfx.split(' ').nth(1),
                cells_line.split(' ').nth(1),
                "{keys}: the span names its placement"
            );
        }
        let mut scrolled = pane(",c=10,r=8");
        scrolled.process(b"\x1b[12;1H\n\n\n");
        let section = graphics_seed_section(&scrolled);
        assert_eq!(cell_lines(&section), [["10", "5"]], "{section}");
    }

    #[test]
    fn an_image_without_a_display_size_is_seeded_as_before() {
        let section = graphics_seed_section(&pane(""));
        assert!(cell_lines(&section).is_empty());
    }

    /// r3-mirror-04: the seed names a Kitty placement's ids and carries the
    /// stored images, placed or not.
    #[test]
    fn a_kitty_image_is_seeded_with_its_ids_and_its_stored_data() {
        let mut terminal = pane(",i=5,p=3,z=-2");
        let data = base64::engine::general_purpose::STANDARD.encode([9u8; 4]);
        terminal.process(format!("\x1b_Ga=t,f=32,s=1,v=1,i=6;{data}\x1b\\").as_bytes());
        let section = graphics_seed_section(&terminal);
        // The state records come first; the placement lines keep their order.
        let lines: Vec<Vec<&str>> = section
            .lines()
            .skip_while(|line| !line.starts_with("%gfx "))
            .map(|l| l.split(' ').collect())
            .collect();
        let id = lines[0][1];
        assert_eq!(lines[1], ["%gfxkitty", id, "5", "3", "-2"]);
        assert_eq!(lines[2], ["%gfximage", "6", "1", "1", data.as_str()]);
        assert_eq!(&lines[3][..4], ["%gfximage", "5", "30", "30"]);
        assert_eq!(lines.len(), 5, "{section}");
    }

    /// The span lines do not count towards the frame cap.
    #[test]
    fn the_frame_cap_counts_images() {
        let mut terminal = pane(",c=2,r=1,C=1");
        for _ in 0..SEED_GRAPHICS_MAX_FRAMES + 3 {
            terminal.process(b"\x1b_Ga=T,f=24,s=1,v=1,c=2,r=1,C=1;AAAA\x1b\\");
        }
        let section = graphics_seed_section(&terminal);
        assert_eq!(cell_lines(&section).len(), SEED_GRAPHICS_MAX_FRAMES);
    }
}

#[cfg(test)]
mod replay_flag_tests {
    use super::*;

    /// Both tokens are always there, so that a client tells "none" from a
    /// daemon that does not say. A dead process asks for nothing.
    #[test]
    fn replay_flags_carry_the_panes_keyboard_state() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(10, 3);
        assert_eq!(
            pane_replay_flags(&terminal, 4, false),
            "1 gen=4 colors= kbd=0 mok=0"
        );
        terminal.process(b"\x1b[>5u\x1b[>4;2m");
        assert_eq!(
            pane_replay_flags(&terminal, 4, false),
            "1 gen=4 colors= kbd=5 mok=2"
        );
        assert_eq!(
            pane_replay_flags(&terminal, 4, true),
            "1 gen=4 colors= kbd=0 mok=0"
        );
    }

    /// r4-mirror-05: a stack that says more than one push over nothing is
    /// named, its newest entries only.
    #[test]
    fn replay_flags_name_a_deeper_keyboard_stack() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(10, 3);
        terminal.process(b"\x1b[=1u\x1b[>5u");
        assert_eq!(
            pane_replay_flags(&terminal, 4, false),
            "1 gen=4 colors= kbdstack=1 kbd=5 mok=0"
        );
        assert_eq!(
            pane_replay_flags(&terminal, 4, true),
            "1 gen=4 colors= kbd=0 mok=0"
        );
        for flags in 2..20 {
            terminal.process(format!("\x1b[>{flags}u").as_bytes());
        }
        let flags = pane_replay_flags(&terminal, 4, false);
        let want = " kbdstack=3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18 kbd=19 ";
        assert!(flags.contains(want), "{flags}");
    }

    /// r5-new-code-02: on the alternate screen the main screen's pair is
    /// named ahead of the visible screen's, and never for a dead pane.
    #[test]
    fn replay_flags_name_the_hidden_screens_keyboard_state() {
        let mut terminal = par_term_emu_core::terminal::Terminal::new(10, 3);
        terminal.process(b"\x1b[>5u\x1b[?1049h");
        assert_eq!(
            pane_replay_flags(&terminal, 4, false),
            "1 gen=4 kbdmain=0,5 colors= kbd=0 mok=0"
        );
        assert_eq!(
            pane_replay_flags(&terminal, 4, true),
            "1 gen=4 colors= kbd=0 mok=0"
        );
        terminal.set_hidden_keyboard_state(&[], 5);
        assert_eq!(hidden_keyboard_token(&terminal), " kbdmain=5");
        let long: Vec<u16> = (1..20).collect();
        terminal.set_hidden_keyboard_state(&long, 20);
        assert_eq!(
            hidden_keyboard_token(&terminal),
            " kbdmain=4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20"
        );
        terminal.process(b"\x1b[?1049l");
        assert_eq!(hidden_keyboard_token(&terminal), "");
    }

    /// The replay body leaves program colours out, so the closing line names
    /// them, and names none for a finished process.
    #[test]
    fn replay_flags_carry_the_programs_colors() {
        use base64::Engine as _;
        let mut terminal = par_term_emu_core::terminal::Terminal::new(10, 3);
        terminal.process(b"\x1b]11;#102030\x07");
        let named = base64::engine::general_purpose::STANDARD.encode("\x1b]11;#102030\x07");
        assert_eq!(
            pane_replay_flags(&terminal, 4, false),
            format!("1 gen=4 colors={named} kbd=0 mok=0")
        );
        assert_eq!(
            pane_replay_flags(&terminal, 4, true),
            "1 gen=4 colors= kbd=0 mok=0"
        );
    }
}
