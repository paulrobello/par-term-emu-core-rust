//! Session plumbing: seeding a window, feeding pane bytes, the frame
//! cadence, host resize, the status row, the tab strip, and the
//! config-driven display setters.

use super::{
    trace_input, DragState, FlushSink, Glyphs, PaneRect, RenderOptions, SessionStripMode,
    SnapshotFlight, WindowSession, RESTART_TOAST_WINDOW_SECS,
};
use crate::mux::attach::status::{Segment, StatusRow};
use crate::mux::attach::tabs::TabStrip;
use crate::mux::attach::targets::{
    active_window_row, cascade_landing, initial_attach_session, window_named, wire_target,
};
use crate::mux::attach::{layout, status};
use crate::mux::theme::Palette;
use par_term_emu_core::cursor::CursorStyle;
use par_term_emu_core::tmux_control::TmuxNotification;
use ratatui::buffer::Cell as RtCell;
use ratatui::style::Color as RtColor;

/// Resolve a render target to `(window, one-of-its-panes)`. Pane targets
/// go through pane-info (its second field is the window); window/session
/// targets through the targeted list queries, a window NAME through the
/// name lookup to its id; none = the target-less
/// attach rule ([`initial_attach_session`]: create-or-single-session,
/// refuse-on-many) resolved to its active window's marked pane.
pub(super) fn resolve_window_and_pane(
    conn: &mut crate::mux::attach::conn::AttachConn,
    target: Option<&str>,
) -> Result<(String, String), String> {
    match target {
        None => {
            let session = initial_attach_session(conn)?;
            let windows = conn
                .send_checked(&format!("list-windows -t {session}"))
                .map_err(|err| format!("list-windows failed: {err}"))?;
            let window = active_window_row(&windows.body).ok_or("the session has no windows")?;
            let pane = marked_pane_of(conn, &window)?;
            Ok((window, pane))
        }
        Some(target) => {
            let wire = wire_target(target)?;
            // A pane: pane-info's second field names the window. A
            // transport failure (a reply past the bound) says nothing
            // about the target's kind: falling through let the window
            // probe below adopt a live `%N` as a window id, which no
            // `%layout-change` can ever name.
            let reply = conn
                .send_checked(&format!("pane-info -t {wire}"))
                .map_err(|err| format!("pane-info failed: {err}"))?;
            if reply.ok {
                if let Some(row) = reply
                    .body
                    .first()
                    .and_then(|l| crate::mux::ipc::PaneInfoRow::parse(l))
                {
                    return Ok((row.window, row.pane));
                }
            }
            // A session: its active window. Probed BEFORE the window
            // branch — `list-panes -t` accepts session targets too (the
            // one-rule grammar), so it can no longer prove windowness.
            if let Ok(reply) = conn.send_checked(&format!("list-windows -t {wire}")) {
                if reply.ok {
                    let window =
                        active_window_row(&reply.body).ok_or("the session has no windows")?;
                    let pane = marked_pane_of(conn, &window)?;
                    return Ok((window, pane));
                }
            }
            // A window: its marked pane. A NAME resolves to its window id
            // first — the seed matches `%layout-change` lines against
            // ids, so a name kept as the window token can never match one
            // — and a name two windows hold is refused naming both. An
            // id is its own token.
            let window = if target.starts_with('@') {
                target.to_string()
            } else {
                window_named(conn, target)?.unwrap_or(wire)
            };
            if let Ok(reply) = conn.send_checked(&format!("list-panes -t {window}")) {
                if reply.ok {
                    let pane = marked_pane_of(conn, &window)?;
                    return Ok((window, pane));
                }
            }
            Err(format!("no such target: {target}"))
        }
    }
}

/// How many times the seed re-runs the landing decision (a landing that
/// vanished in turn, or a decision past the interactive bound) before it
/// gives up.
const SEED_LANDINGS: u32 = 8;

/// The `*`-marked pane of `window`, else its first; `Ok(None)` when the
/// daemon refuses the listing (the window is gone). A transport failure
/// is an error: it proves nothing about the window.
fn landing_pane(
    conn: &mut crate::mux::attach::conn::AttachConn,
    window: &str,
) -> Result<Option<String>, String> {
    let reply = conn
        .send_checked(&format!("list-panes -t {window}"))
        .map_err(|err| format!("list-panes failed: {err}"))?;
    if !reply.ok {
        return Ok(None);
    }
    Ok(reply
        .body
        .iter()
        .find(|l| l.split_whitespace().nth(2) == Some("*"))
        .or_else(|| reply.body.iter().find(|l| l.starts_with('%')))
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string))
}

/// The `*`-marked pane of a window (its active pane), else the first row.
pub(super) fn marked_pane_of(
    conn: &mut crate::mux::attach::conn::AttachConn,
    window: &str,
) -> Result<String, String> {
    let reply = conn
        .send_checked(&format!("list-panes -t {window}"))
        .map_err(|err| format!("list-panes failed: {err}"))?;
    reply
        .body
        .iter()
        .find(|l| l.split_whitespace().nth(2) == Some("*"))
        .or_else(|| reply.body.iter().find(|l| l.starts_with('%')))
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_string)
        .ok_or_else(|| format!("no panes under {window}"))
}

/// Where a render client's background can come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Backgrounds {
    /// Config `background-color`.
    pub(super) setting: Option<(u8, u8, u8)>,
    /// The host's last OSC 11 reply, kept while something overrides it.
    pub(super) host: Option<(u8, u8, u8)>,
}

impl WindowSession {
    /// The display options a renderer built NOW paints with: the
    /// configured [`RenderOptions`], the side-panel width zeroed while
    /// the panel is hidden and the rail's while it is collapsed.
    pub(super) fn effective_render_opts(&self) -> RenderOptions {
        RenderOptions {
            sidebar_width: match (self.sidebar.is_on(), self.sidebar.is_collapsed()) {
                (false, _) => 0,
                (true, true) => crate::mux::attach::panels::SIDEBAR_RAIL_WIDTH,
                (true, false) => self.render_opts.sidebar_width,
            },
            ..self.render_opts.clone()
        }
    }

    /// Recompute the frame geometry from the live host grid, the status
    /// bar's visibility, and the side panel's EFFECTIVE width. The pump
    /// calls this once per tick (and before a parked refit); the toggles
    /// that move the chrome call it too, so their same-tick paint reads
    /// the new layout.
    pub(super) fn refresh_geometry(&mut self) {
        let (cols, rows) = crate::mux::attach::conn::terminal_grid();
        self.set_geometry_host(cols, rows);
    }

    /// Recompute the frame geometry over a known `cols` x `rows` host
    /// grid (a chrome toggle keeps the current snapshot's host size;
    /// the pump's per-tick refresh reads the tty).
    pub(super) fn set_geometry_host(&mut self, cols: u16, rows: u16) {
        self.geometry = super::geometry::FrameGeometry::new(
            cols,
            rows,
            self.chrome.status_bar_on,
            self.chrome.session_strip_on,
            self.effective_render_opts().sidebar_width,
        );
    }

    /// Re-derive the chrome fields of the geometry (status bar, side
    /// panel) after a toggle, keeping the snapshot's host size.
    pub(super) fn chrome_geometry_changed(&mut self) {
        let (cols, rows) = (self.geometry.host_cols, self.geometry.host_rows);
        self.set_geometry_host(cols, rows);
    }

    /// Re-fit the renderer's frame to `cols` x `rows` in place (ENH-044)
    /// and push the session's geometry with the side panel's effective
    /// width. Emulators, titles, sections, the overlay, and every display
    /// option stay on the live renderer, so a refit can drop none of them
    /// (the ARC-122 class of regression).
    ///
    /// The frame's diff baseline is dropped even when the size is
    /// unchanged: a refit is followed by a full repaint (`resize_to`'s
    /// `repaint_all` clears the host; a re-seed shows another view), and a
    /// diff against the stale frame would skip every unchanged cell and
    /// leave the cleared host blank there.
    pub(super) fn refit_renderer(&mut self, cols: u16, rows: u16) {
        self.renderer.resize(cols, rows);
        self.renderer.invalidate_frame();
        let mut geometry = self.geometry;
        geometry.sidebar_w = self.effective_render_opts().sidebar_width;
        self.renderer.set_geometry(geometry);
    }

    /// Drain the events a size report queued, IN ORDER, discarding none
    /// (ENH-044). Returns the shown window's last `%layout-change`
    /// triple, if any, and the "race" panes: those whose `%output`
    /// arrived after the first.
    ///
    /// Before the layout change every event goes through
    /// [`Self::handle_event`] (output feeds at the old size, which is the
    /// size the daemon produced it at). After it, `%output` is NOT fed:
    /// the daemon's reader applies bytes to the pane terminal before it
    /// pushes them, so a dispatch resize can land between the two and
    /// those bytes were applied at the OLD size — the caller replays the
    /// pane instead. Every other event still goes to `handle_event`; an
    /// `End` outcome parks in `pending_end` for the pump.
    pub(super) fn drain_around_layout(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> (Option<(String, String, String)>, Vec<u32>) {
        let mut layout_event = None;
        let mut race: Vec<u32> = Vec::new();
        for event in conn.drain_pending_events() {
            match event {
                TmuxNotification::LayoutChange {
                    window_id,
                    window_layout,
                    window_visible_layout,
                    window_raw_flags,
                } if window_id == self.window => {
                    // The last one is the daemon's current geometry.
                    let next = (window_layout, window_visible_layout, window_raw_flags);
                    let parked = self.pending.layout.take();
                    let replaced = layout_event
                        .replace(next)
                        .and_then(|(l, v, f)| layout::parse_layout_triple(&l, &v, &f).ok());
                    for skipped in parked.into_iter().chain(replaced) {
                        self.renderer.mark_skipped_layout(&skipped);
                    }
                }
                TmuxNotification::Output { pane_id, .. }
                | TmuxNotification::ExtendedOutput { pane_id, .. }
                    if layout_event.is_some() =>
                {
                    if let Some(n) = pane_id.strip_prefix('%').and_then(|n| n.parse().ok()) {
                        if !race.contains(&n) {
                            race.push(n);
                        }
                    }
                }
                other => {
                    if self.handle_event(other) == super::EventOutcome::End {
                        self.end_reason
                            .get_or_insert(super::EndReason::SessionEnded);
                        self.pending_end = true;
                    }
                }
            }
        }
        (layout_event, race)
    }

    /// Install `layout` and return the panes to replay: those new to the
    /// renderer (no emulator state yet), the `race` panes
    /// ([`Self::drain_around_layout`]), and those whose emulator was
    /// resized. A resize moves lines, and the daemon's pane may have moved
    /// them around output this client had yet to apply, so reflowing the
    /// emulator in place cannot be trusted to match.
    pub(super) fn install_layout(&mut self, layout: Vec<PaneRect>, race: &[u32]) -> Vec<u32> {
        let before: std::collections::HashSet<u32> =
            self.renderer.layout().iter().map(|r| r.pane).collect();
        self.renderer.apply_layout(layout);
        // Copy mode goes with its pane.
        if let Some(pane) = self.modals.copy_pane() {
            if self.renderer.pane_terminal(pane).is_none() {
                self.leave_copy_mode();
            }
        }
        let resized = self.renderer.resized_panes();
        self.renderer
            .layout()
            .iter()
            .map(|r| r.pane)
            .filter(|p| !before.contains(p) || race.contains(p) || resized.contains(p))
            .collect()
    }

    /// Record the session's resolved background (the renderer paints
    /// it; the session's options are the configured record). `None` = the
    /// probe failed; the fill stays terminal-default.
    pub(super) fn set_background(&mut self, bg: Option<RtColor>) {
        self.render_opts.bg = bg;
        self.renderer.set_background(bg);
    }

    /// Set the divider/border glyph set (the `border-lines` config and
    /// the border-cycle chord).
    pub(super) fn set_glyphs(&mut self, glyphs: Glyphs) {
        self.render_opts.glyphs = glyphs;
        self.renderer.set_glyphs(glyphs);
    }

    /// Apply the config `border-lines` spelling to the session's glyph
    /// set; reports whether the spelling was recognized (an unknown
    /// value keeps the current set — the caller warns).
    /// Apply a resolved chord set and its file to the live session: the
    /// keys, then the display options. The one application path for the
    /// launch config and every reload, so a default decided in
    /// `Chords::with_defaults` reaches the session the same way either
    /// time (ARC-131). The side panel's width and launch visibility are
    /// the launch path's own. Returns false when `border-lines` names no
    /// known style (the glyphs are left as they were).
    pub(super) fn apply_chords(
        &mut self,
        chords: &crate::mux::config::Chords,
        file: &crate::mux::config::ConfigFile,
    ) -> bool {
        self.chords.apply_chords(chords);
        if self.agent_rows != chords.agent_rows {
            self.agent_rows = chords.agent_rows.clone();
            self.rebuild_agent_section();
        }
        // The roster's ordering word is resolve-normalized (`grouped` |
        // `priority`); an unknown file value kept the default there.
        self.renderer
            .set_agents_sort(match chords.agents_sort.as_str() {
                "priority" => crate::mux::attach::panels::AgentSortMode::Priority,
                _ => crate::mux::attach::panels::AgentSortMode::Grouped,
            });
        // The session strip's mode and the agent dots: a change re-paints
        // both strips (the texts gain/lose the dot column; the mode may
        // add or remove the row, which draw_strips turns into a refit).
        let mode = SessionStripMode::from_config(&chords.session_strip);
        if self.session_strip_mode != mode {
            self.session_strip_mode = mode;
            self.chrome.session_strip.invalidate();
            self.chrome.tab_strip.invalidate();
            self.draw_strips();
        }
        let dots = chords.agent_state_dots == "on";
        if self.agent_state_dots != dots {
            self.agent_state_dots = dots;
            self.chrome.session_strip.invalidate();
            self.chrome.tab_strip.invalidate();
            self.draw_strips();
        }
        // An unknown delivery keeps the default (its warning rides
        // `display_option_warnings`).
        self.notify.delivery = super::notify::NotifyDelivery::parse(&chords.notify_delivery)
            .unwrap_or(super::notify::NotifyDelivery::Terminal);
        self.notify.states = chords.notify_states.clone();
        self.notify.sound = chords.sound.clone();
        self.sidebar_on_launch = chords.sidebar_on_launch;
        self.session_picker = chords.session_picker;
        self.prefer_default_workspace = chords.prefer_default_workspace;
        self.git_status = chords.git_status;
        self.git_poll_secs = chords.git_poll_secs;
        self.modals.popups = chords.popups.clone();
        // The border style first, the explicit `pane-borders` flag after
        // it — the style implies a paint mode (`boxes` = per-pane boxes),
        // and the explicit config key still overrides for any glyph set.
        let known_style = self.set_border_lines(&chords.border_lines);
        // An explicit `pane-borders` key survives every reload; an absent
        // key follows the (possibly reloaded) border style. The chords'
        // own bool cannot tell explicit from absent, so the raw file key
        // decides.
        match file.client.pane_borders {
            Some(on) => self.set_pane_borders(on),
            None => self.set_pane_borders(matches!(self.render_opts.glyphs, Glyphs::Boxes)),
        }
        self.set_show_label_in_border(chords.show_label_in_border);
        self.set_pane_gaps(chords.pane_gaps);
        self.set_scrollbar_gutter(chords.scrollbar_gutter);
        self.modals.copy_mode_auto_exit = chords.copy_mode_auto_exit;
        self.cursor.change_cursor_shape = chords.change_cursor_shape;
        self.set_kitty_enabled(chords.kitty_graphics);
        if chords.pane_clipboard && !self.relay_clipboard {
            // Writes made while the relay was off stay off the host.
            self.renderer.forget_clipboards();
        }
        self.relay_clipboard = chords.pane_clipboard;
        self.renderer.set_relay_links(chords.pane_hyperlinks);
        self.set_cell_borders(&chords.cell_borders);
        let eff = crate::mux::config::resolve(file, &crate::mux::config::Overrides::default());
        self.set_border_colors(
            crate::mux::config::parse_hex_color(&eff.border_active_color)
                .map(|(r, g, b)| RtColor::Rgb(r, g, b)),
            crate::mux::config::parse_hex_color(&eff.border_color)
                .map(|(r, g, b)| RtColor::Rgb(r, g, b)),
        );
        self.set_scrollbar_thumb_color(
            crate::mux::config::parse_hex_color(&eff.scrollbar_thumb_color)
                .map(|(r, g, b)| RtColor::Rgb(r, g, b)),
        );
        self.background.setting = crate::mux::config::parse_hex_color(&chords.background_color);
        self.theme.configured = self
            .background
            .setting
            .map(crate::mux::theme::appearance_of);
        self.theme.custom = chords.themes.clone();
        self.theme.theme = chords.theme.clone();
        self.theme.dark = chords.theme_dark.clone();
        self.theme.light = chords.theme_light.clone();
        self.apply_theme();
        self.apply_colors();
        // The tab strip's width bounds: a change re-lays-out per frame,
        // but only a fresh paint flushes it — invalidate alone waits for
        // the next periodic status repaint before the change shows.
        let bounds = crate::mux::attach::tabs::TabBounds {
            min: chords.tab_width_min,
            max: chords.tab_width_max,
        };
        if self.chrome.tab_strip.bounds != bounds {
            self.chrome.tab_strip.bounds = bounds;
            self.chrome.tab_strip.invalidate();
            self.draw_tab_strip();
        }
        known_style
    }

    /// Push the effective theme's palette to every painter — the panes'
    /// renderer, the tab strip, the status row. A change dirties the
    /// frame and repaints both chrome rows whole.
    pub(super) fn apply_theme(&mut self) {
        let palette = self.theme_preview().or_else(|| self.theme.palette());
        if self.renderer.palette() == palette && self.chrome.tab_strip.palette == palette {
            return;
        }
        self.renderer.set_palette(palette);
        self.chrome.tab_strip.palette = palette;
        self.chrome.status_row.palette = palette;
        self.chrome.status_row.invalidate();
        self.draw_status_row();
        self.chrome.session_strip.invalidate();
        self.chrome.tab_strip.invalidate();
        self.draw_strips();
        self.apply_colors();
    }

    /// The background in force: `background-color`, then the theme's, then
    /// the host's answer. `None` leaves the terminal's own.
    fn background_in_force(&self, palette: Option<Palette>) -> Option<(u8, u8, u8)> {
        self.background
            .setting
            .or_else(|| palette.map(|p| p.bg))
            .or(self.background.host)
    }

    /// The default text colour in force: the theme's while its background,
    /// or one of the same brightness, is painted; black or white on any
    /// other `background-color`. `None` leaves the terminal's own.
    fn text_in_force(&self, palette: Option<Palette>) -> Option<(u8, u8, u8)> {
        use crate::mux::theme::{appearance_of, Appearance};
        let Some(bg) = self.background.setting else {
            return palette.map(|p| p.text);
        };
        Some(match palette {
            Some(p) if appearance_of(p.bg) == appearance_of(bg) => p.text,
            _ if appearance_of(bg) == Appearance::Light => (0, 0, 0),
            _ => (255, 255, 255),
        })
    }

    /// Paint the colours in force.
    fn apply_colors(&mut self) {
        let rt = |(r, g, b)| RtColor::Rgb(r, g, b);
        let painted = self.renderer.palette();
        let bg = self.background_in_force(painted);
        self.set_background(bg.map(rt));
        let text = self.text_in_force(painted);
        self.renderer.set_text(text.map(rt));
    }

    /// Whether the config, not the host, decides a colour: a reload then
    /// reports it again, since another client's report may have replaced it.
    pub(super) fn overrides_colors(&self) -> bool {
        self.background.setting.is_some() || self.theme.palette().is_some()
    }

    /// Tell the daemon the colours in force, when they differ from what this
    /// connection was told, or whatever it was told with `again`.
    pub(super) fn report_colors(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        again: bool,
    ) {
        // The saved theme's colours, never an editor's preview.
        let saved = self.theme.palette();
        let (fg, bg) = (self.text_in_force(saved), self.background_in_force(saved));
        if let Some(report) = conn.color_report(fg, bg, again) {
            let _ = conn.send_forget(&report);
        }
    }

    /// A host background report (the launch probe, or a later OSC 11
    /// reply): remembered whatever overrides it, and an `auto` theme
    /// re-picks.
    pub(super) fn observe_host_background(&mut self, bg: (u8, u8, u8)) {
        self.background.host = Some(bg);
        if self.theme.observe_background(bg) {
            self.apply_theme();
        }
        self.apply_colors();
    }

    /// A host report the stdin parser consumed. A late background reply
    /// updates the fill, the `auto` pick, and the daemon's theme record
    /// (as the launch probe does); an appearance report re-picks and
    /// re-queries OSC 11 so the fill follows the host's switch too.
    pub(super) fn on_host_report(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        report: crate::mux::attach::input::HostReport,
    ) {
        use crate::mux::attach::input::HostReport;
        match report {
            HostReport::Background((r, g, b)) => {
                self.observe_host_background((r, g, b));
                self.report_colors(conn, false);
            }
            HostReport::Appearance(appearance) => {
                self.observe_host_appearance(appearance);
                self.report_colors(conn, false);
                // DA1 after it says when the reply is in.
                self.notify
                    .outbox
                    .extend_from_slice(b"\x1b]11;?\x1b\\\x1b[c");
                self.expect_host_replies();
            }
            HostReport::KittyGraphics(ok) => self.set_kitty_supported(ok),
            HostReport::CellBorders(features) => self.observe_host_borders(conn, features),
        }
    }

    /// An explicit host appearance report (mode 2031 `CSI ? 997 ; 1|2 n`):
    /// it beats background inference for the `auto` pick.
    pub(super) fn observe_host_appearance(&mut self, appearance: crate::mux::theme::Appearance) {
        if self.theme.observe_report(appearance) {
            self.apply_theme();
        }
    }

    pub(super) fn set_border_lines(&mut self, spec: &str) -> bool {
        let glyphs = match spec {
            "" | "unicode" => Glyphs::Unicode,
            "double" => Glyphs::Double,
            "heavy" => Glyphs::Heavy,
            "ascii" => Glyphs::Ascii,
            // `herdr` is the spelling configs written before the style was
            // named `boxes`; it still loads.
            "boxes" | "herdr" => Glyphs::Boxes,
            _ => return false,
        };
        self.set_glyphs(glyphs);
        // The style owns the paint mode: `boxes` draws every pane its own
        // complete box, the rest the shared dividers. Applied before the
        // config's explicit `pane-borders` at the init/reload sites, so
        // that key still overrides for any glyph set.
        self.set_pane_borders(matches!(glyphs, Glyphs::Boxes));
        true
    }

    /// The session's pane-border mode (config `pane-borders`): each pane
    /// renders its own complete box with the content inset by the border
    /// cells, replacing the shared-divider look.
    pub(super) fn set_pane_borders(&mut self, on: bool) {
        if self.render_opts.pane_borders != on {
            self.chrome_changed();
        }
        self.render_opts.pane_borders = on;
        self.renderer.set_pane_borders(on);
    }

    /// A per-pane chrome option changed at runtime (the border-cycle
    /// chord, a config reload): the declared chrome rides the size
    /// report, so park a grid refit — the report re-declares and the
    /// daemon re-sizes every pane's PTY to the new interior. Before the
    /// seed there is nothing to refit (the seed's report declares).
    fn chrome_changed(&mut self) {
        if !self.window.is_empty() {
            self.pending.grid_refit = true;
        }
    }

    /// The window size report (`refresh-client -t <pane> -C WxH`) for the
    /// current renderer, carrying the per-pane chrome declaration (`-I`)
    /// when the daemon reserves it and the attach TUI declaration (`-T`)
    /// when the daemon knows the flag. Also arms the renderer's reserved
    /// mode, so its emulators mirror the PTY grids the daemon is about
    /// to size — the rect less the declared chrome.
    pub(super) fn size_report(
        &mut self,
        conn: &crate::mux::attach::conn::AttachConn,
        pane: &str,
    ) -> String {
        self.renderer
            .set_reserved_chrome(conn.has_command_feature("refresh-client", "chrome"));
        self.renderer
            .set_reserved_dividers(conn.has_command_feature("refresh-client", "divider"));
        // A host no wider than the side panel leaves no columns; the daemon
        // refuses a zero size.
        let (cols, rows) = self.renderer.window_size();
        let (cols, rows) = (cols.max(1), rows.max(1));
        super::trace_input(format_args!("size report {cols}x{rows} (pane {pane})"));
        let id = pane.strip_prefix('%').and_then(|id| id.parse().ok());
        format!(
            "refresh-client -t {pane} -C {cols}x{rows}{}{}{}",
            conn.chrome_declaration(self.renderer.chrome()),
            conn.tui_declaration(),
            self.history_limit(conn, id)
        )
    }

    /// The `refresh-client` suffix asking a replay for no more history than
    /// `pane`'s emulator keeps (` -H <lines>`); empty for a daemon without
    /// the `history` feature.
    fn history_limit(
        &self,
        conn: &crate::mux::attach::conn::AttachConn,
        pane: Option<u32>,
    ) -> String {
        if !conn.has_command_feature("refresh-client", "history") {
            return String::new();
        }
        let lines = match pane.and_then(|id| self.renderer.pane_terminal(id)) {
            Some(term) => term.grid().max_scrollback(),
            // No emulator yet: the one it gets has the default limit.
            None => super::PaneEmulator::new(1, 1)
                .terminal()
                .grid()
                .max_scrollback(),
        };
        format!(" -H {lines}")
    }

    /// Card 01a24c8b: the session strip's row belongs in a seed's size
    /// report. The strip's visibility is decided from the TARGET
    /// workspace's membership — facts the status commits only at its own
    /// refresh later in the seed — so prime exactly those facts
    /// (best-effort: a failed query keeps the two-report behavior rather
    /// than failing the seed), flip the strip chrome and frame to the
    /// target geometry BEFORE the report, and let the report carry the
    /// final grid. The seed's tail `draw_strips` then sees no flip, so
    /// the parked grid_refit never fires and the daemon pane takes one
    /// resize per seed instead of two.
    pub(super) fn arm_strip_for_seed(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        window: &str,
    ) {
        // The flip needs the target's workspace KNOWN: legacy rows carry
        // no workspace, and deciding from that bucket would flip the
        // strip from ambiguous facts (the follow-session mock's shape).
        let primed_known = self
            .status
            .prime_workspace_facts(conn, window)
            .unwrap_or(false);
        let strip_visible = primed_known && self.session_strip_visible();
        super::trace_input(format_args!(
            "pre-report strip flip: primed_known={primed_known} visible={strip_visible} was={} sessions={:?}",
            self.chrome.session_strip_on,
            self.status.workspace_sessions(),
        ));
        if primed_known && strip_visible != self.chrome.session_strip_on {
            self.chrome.session_strip_on = strip_visible;
            self.chrome.session_strip.invalidate();
            self.chrome.tab_strip.invalidate();
            self.set_geometry_host(self.geometry.host_cols, self.geometry.host_rows);
            let content = self.geometry.frame_size();
            self.refit_renderer(content.0, content.1);
        }
    }

    /// The session's border colors (config `border-active-color` /
    /// `border-color`, `#rrggbb` hex; `None` keeps the built-ins).
    pub(super) fn set_border_colors(&mut self, active: Option<RtColor>, plain: Option<RtColor>) {
        self.render_opts.border_active = active;
        self.render_opts.border_plain = plain;
        self.renderer.set_border_colors(active, plain);
    }

    /// The session's scrollbar thumb color (config `scrollbar-thumb-color`,
    /// `#rrggbb` hex; `None` keeps the default shade).
    pub(super) fn set_scrollbar_thumb_color(&mut self, color: Option<RtColor>) {
        self.render_opts.scrollbar_thumb = color;
        self.renderer.set_scrollbar_thumb_color(color);
    }

    /// The session's label-in-border mode (config `show-label-in-border`):
    /// each pane's user title renders embedded in its top border edge.
    pub(super) fn set_show_label_in_border(&mut self, on: bool) {
        self.render_opts.show_label_in_border = on;
        self.renderer.set_show_label_in_border(on);
    }

    /// The session's gap-band mode (config `pane-gaps`): theme-bg gap
    /// bands between panes, the renderer insetting each pane's rect.
    pub(super) fn set_pane_gaps(&mut self, gaps: u16) {
        if self.render_opts.pane_gaps != gaps {
            self.chrome_changed();
        }
        self.render_opts.pane_gaps = gaps;
        self.renderer.set_pane_gaps(gaps);
    }

    /// The session's scrollbar-gutter mode (config `scrollbar-gutter`):
    /// a right-edge gutter column reserved in every pane rect.
    pub(super) fn set_scrollbar_gutter(&mut self, on: bool) {
        if self.render_opts.scrollbar_gutter != on {
            self.chrome_changed();
        }
        self.render_opts.scrollbar_gutter = on;
        self.renderer.set_scrollbar_gutter(on);
    }

    /// Seed the window: resolve it from the target (a pane/window/session
    /// target narrows as in passthrough; none = the newest session's
    /// active window), report the renderer size against one of its panes
    /// (the `%layout-change` reply carries the layout triple), parse the
    /// layout, then replay every pane's screen into its emulator.
    ///
    /// A target that resolved but is torn down before the seed completes
    /// (a `kill-workspace` cascading through it) lands on a survivor the
    /// way the pump's gone view does ([`cascade_landing`]): the daemon
    /// already moved its pointers, so its lists decide. `Ok(false)` when
    /// nothing is left to show (the caller ends cleanly). A target that
    /// does not exist when first asked stays an error.
    pub(super) fn seed(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        target: Option<&str>,
        sink: &mut dyn FlushSink,
    ) -> Result<bool, String> {
        // Registration replay (held panes, zoomed windows) is drained
        // ahead of the queries like passthrough does; the held panes'
        // `%pane-exited` lines seed the exit cue.
        let replay = conn.drain_pending_events();
        self.defer_seed_events(replay);

        let mut shown = Some(resolve_window_and_pane(conn, target)?);
        let mut landings = 0;
        loop {
            if let Some((window, pane)) = shown.take() {
                if self.seed_window(conn, window, &pane)? {
                    break;
                }
            }
            landings += 1;
            if landings > SEED_LANDINGS {
                return Err(format!(
                    "every landing vanished before it could be shown ({SEED_LANDINGS} tries)"
                ));
            }
            let session = self.status.session_id.clone();
            let workspace = self.status.session_workspace.clone();
            match cascade_landing(conn, session.as_deref(), workspace.as_deref()) {
                Ok(Some(window)) => {
                    shown = landing_pane(conn, &window)?.map(|pane| (window, pane));
                }
                Ok(None) => return Ok(false),
                // Past the interactive bound: decide again.
                Err(_) => {}
            }
        }

        self.chrome.status_row.invalidate();
        self.draw_status_row();
        self.chrome.session_strip.invalidate();
        self.chrome.tab_strip.invalidate();
        self.draw_strips();
        // First frame: clear + full paint. repaint_all hides the host
        // cursor, so the frame's place_cursor must fire even if the
        // mapped state matches the hidden default.
        self.cursor.invalidate();
        let stale = self.kitty.invalidate();
        if !stale.is_empty() {
            sink.write_raw(&stale);
        }
        sink.repaint_all();
        self.frame(sink);
        Ok(true)
    }

    /// One seed attempt on `window` through `pane`: the size report, its
    /// layout, the pane replays, the status. `Ok(false)` when the window
    /// is gone by the daemon's list (its report refused, its layout never
    /// came, or no session owns it any more).
    fn seed_window(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        window: String,
        pane: &str,
    ) -> Result<bool, String> {
        self.window = window;
        self.report_host_borders(conn, pane);

        // Card 01a24c8b: the session strip's row belongs in the seed's
        // size report (see `arm_strip_for_seed`).
        let window = self.window.clone();
        self.arm_strip_for_seed(conn, &window);

        // Size report against the window: the daemon resizes the window
        // to the renderer's grid (the T4.C window-size policy) and the
        // queued `%layout-change` carries the current layout triple —
        // including the Z flag and visible layout when zoomed.
        let report = self.size_report(conn, pane);
        let reply = conn
            .send_checked(&report)
            .map_err(|err| format!("refresh-client failed: {err}"))?;
        let mut layout_event = None;
        let mut rest = Vec::new();
        for event in conn.drain_pending_events() {
            match event {
                TmuxNotification::LayoutChange {
                    window_id,
                    window_layout,
                    window_visible_layout,
                    window_raw_flags,
                } if layout_event.is_none() && window_id == self.window => {
                    layout_event = Some((window_layout, window_visible_layout, window_raw_flags));
                }
                other => rest.push(other),
            }
        }
        self.defer_seed_events(rest);
        let layout_event = match layout_event {
            Some(event) if reply.ok => event,
            _ => {
                if landing_pane(conn, &self.window)?.is_none() {
                    return Ok(false);
                }
                return Err(if reply.ok {
                    format!(
                        "no %layout-change for {window} — the daemon predates layout broadcast",
                        window = self.window
                    )
                } else {
                    format!("refresh-client failed: {}", reply.body.join(" "))
                });
            }
        };
        let layout = layout::parse_layout_triple(&layout_event.0, &layout_event.1, &layout_event.2)
            .map_err(|err| err.to_string())?;
        self.zoomed = layout_event.2.contains('Z');
        self.record_tree(&layout_event.0);
        self.renderer.apply_layout(layout);
        // `pane` is the resolver's choice: the targeted pane, or the
        // daemon's `*`-marked one for a window or session target. Without
        // this the renderer falls back to the first pane in layout order.
        if let Some(id) = pane.strip_prefix('%').and_then(|n| n.parse::<u32>().ok()) {
            self.renderer.focus(id);
        }
        // A panel up at launch (`sidebar-on-launch`) needs its sections
        // for the first frame.
        if self.sidebar.is_on() {
            self.refresh_sidebar(conn);
        }

        // Replay every visible pane's state into its emulator: grid,
        // scrollback, cursor, and input modes ride the screen-restore
        // byte stream, the same stream passthrough writes to the host.
        // A pane whose replay failed even after its retry would sit
        // stale behind an otherwise-complete seed. A persistent refusal
        // or transport failure is not survivable at this point (a
        // broken transport ends the session anyway; a daemon refusing
        // refresh-client for a live pane is abnormal), so the seed
        // fails loudly rather than showing a silently stale window.
        if !self.replay_all_panes(conn) {
            return Err("seed replay failed for one or more panes after retry".to_string());
        }
        // The status bar seeds with the view. On a client-snapshot
        // daemon the seed rides the pump's continuation machinery (the
        // async status path): the snapshot is written without waiting —
        // the last synchronous snapshot call site on snapshot daemons —
        // and the reply applies as a pump-tick continuation.
        if conn.has_command_feature("client-snapshot", "v1") {
            // Everything queued by the seed's round trips waits for the
            // pump, output included (the replay above already covers
            // what came before it); the agent panes among them stay out
            // of the continuation's baseline (the snapshot may already
            // show the state those pushes announce).
            let queued = conn.drain_pending_events();
            self.deferred.extend(queued);
            let pending = self.deferred_agent_panes();
            self.seed_status_snapshot(conn, pending);
        } else {
            let focused = self.renderer.focused().unwrap_or(0);
            match self.status.refresh(conn, &self.window, focused) {
                Ok(_) => {
                    // Everything queued by now waits for the pump, output
                    // included (the replay above already covers what came
                    // before it). A pane with a queued state push is left out
                    // of the baseline: the snapshot may already show the
                    // state that push announces.
                    let queued = conn.drain_pending_events();
                    self.deferred.extend(queued);
                    self.seed_transitions();
                    let pending = self.deferred_agent_panes();
                    if let Some(baseline) = self.notify.transitions.as_mut() {
                        for pane in pending {
                            baseline.remove(&pane);
                        }
                    }
                    // The panel installed before this refresh — against an
                    // empty roster (its pre-refresh install only marks the
                    // status stale). Re-install from the committed cache, or
                    // a re-attach with QUIET agents stays agents-empty until
                    // an unrelated event marks the status stale: quiet
                    // agents send no pushes to patch the panel later.
                    self.rebuild_agent_section();
                }
                Err(status::StatusError::SessionGone) => {
                    // The session died mid-seed: re-land on a survivor.
                    return Ok(false);
                }
                Err(_) => {}
            }
        }
        self.chrome.status_row.invalidate();
        self.draw_status_row();
        self.chrome.session_strip.invalidate();
        self.chrome.tab_strip.invalidate();
        self.draw_strips();
        Ok(true)
    }

    /// The agent panes a deferred push announces a state for — the
    /// baseline-exclusion candidates both seed arms collect.
    fn deferred_agent_panes(&self) -> Vec<u32> {
        self.deferred
            .iter()
            .filter_map(|event| match event {
                TmuxNotification::AgentStateChanged { pane_id, .. }
                | TmuxNotification::AgentReleased { pane_id, .. } => {
                    pane_id.strip_prefix('%').and_then(|p| p.parse().ok())
                }
                _ => None,
            })
            .collect()
    }

    /// The seed's issue half on a client-snapshot daemon: write the
    /// status snapshot through the pump's continuation machinery
    /// ([`Self::send_then`]) and return — the seed never blocks on the
    /// bar. One snapshot in flight at a time (the pump's rule): while
    /// one is owed the seed leaves the bar to the machinery and marks
    /// the state dirty, so the reply's application re-issues on a later
    /// tick.
    pub(super) fn seed_status_snapshot(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        pending: Vec<u32>,
    ) {
        if self.status_inflight.flight.is_some() {
            self.status_inflight.dirty = true;
            return;
        }
        self.status_inflight.begin(SnapshotFlight::Seed {
            since: std::time::Instant::now(),
        });
        let window = self.window.clone();
        self.send_then(
            conn,
            &format!("client-snapshot -t {window}"),
            move |s, c, reply| {
                s.apply_seed_snapshot(c, reply, window, pending);
            },
        );
    }

    /// The seed snapshot's reply continuation (runs on the pump tick the
    /// reply arrives, [`Self::dispatch_replies`]): the seed's
    /// post-refresh steps — the baseline adoption from the committed
    /// roster, the pushes queued before it left out of the baseline —
    /// around the same facts commit, landing contract, and repaints the
    /// pump's continuation ([`Self::apply_status_snapshot`]) runs.
    fn apply_seed_snapshot(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        reply: crate::mux::client::Reply,
        window: String,
        pending: Vec<u32>,
    ) {
        let seed_raced = self.status_inflight.complete();
        // A reply for a window the view already left is stale: the
        // switch's reseed re-queries (the nav_current rule).
        if self.window != window {
            return;
        }
        let focused = self.renderer.focused().unwrap_or(0);
        match self.status.apply_snapshot_reply(&reply, focused) {
            Ok(workspaces) => {
                // Pushes that queued while the reply was in flight take
                // their place beside the seed-time ones.
                let queued = conn.drain_pending_events();
                self.deferred.extend(queued);
                self.seed_transitions();
                let mut raced = pending;
                raced.extend(self.deferred_agent_panes());
                // Pushes handled while the flight was owed join them:
                // the adoption leaves the raced panes out.
                raced.extend(seed_raced);
                if let Some(baseline) = self.notify.transitions.as_mut() {
                    for pane in raced {
                        baseline.remove(&pane);
                    }
                }
                if self.sidebar.is_on() {
                    self.install_panel_sections(&workspaces);
                }
                // The snapshot carried every pane title: query-free.
                let _ = self.refresh_pane_titles(conn);
                self.maybe_restart_toast();
            }
            Err(status::StatusError::SessionGone) => {
                // The session died mid-seed: the landing contract runs on
                // the pump tick, where `status_inflight.end` ends the view the
                // way the sync path's `Ok(false)` did.
                self.land_gone_view(conn);
            }
            // Stale state survives; the next mark retries.
            Err(status::StatusError::Query) => {}
            Err(status::StatusError::TimedOut) => {} // not produced by the reply half
        }
        self.draw_status_row();
        self.draw_strips();
    }

    /// The restart toast: once per attach, when the seed's status
    /// snapshot proves the daemon rebuilt its tree from persisted state
    /// at boot (the `restored` row) within the toast window. A plain
    /// re-attach — to a long-running daemon, or long after the restart —
    /// fires nothing: the age has left the window, or the row is absent.
    pub(super) fn maybe_restart_toast(&mut self) {
        if self.restart_toast_shown {
            return;
        }
        let Some(age) = self.status.restored_age else {
            return;
        };
        // Seen once, decided once: a later refresh cannot make the
        // restore fresher, so the window is applied to the first fact.
        self.restart_toast_shown = true;
        if age > RESTART_TOAST_WINDOW_SECS {
            return;
        }
        let now = std::time::Instant::now();
        let status = crate::mux::attach::panels::AgentStatus::None;
        self.notify.toast_until = Some(now + super::toast::toast_lifetime(status));
        self.renderer.set_toast(Some(super::toast::Toast {
            title: "server was restarted".to_string(),
            body: String::new(),
            message: None,
            status,
            pane: None,
        }));
    }

    /// The re-seed's issue half on a client-snapshot daemon: the same
    /// one-in-flight machinery the seed and pump use
    /// ([`Self::seed_status_snapshot`] / [`Self::refresh_status_async`]).
    /// While a snapshot is owed the re-seed leaves the bar to the
    /// machinery and marks the state dirty, so the owed reply's
    /// application re-issues for the new window on a later tick.
    /// `landing` says the re-seed is the gone-view landing's: its
    /// reply's `SessionGone` walks the interactive ladder directly.
    pub(super) fn reseed_status_snapshot(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        window: &str,
        landing: bool,
    ) {
        if self.status_inflight.flight.is_some() {
            self.status_inflight.dirty = true;
            return;
        }
        self.status_inflight.begin(SnapshotFlight::Reseed {
            landing,
            since: std::time::Instant::now(),
        });
        let window = window.to_string();
        self.send_then(
            conn,
            &format!("client-snapshot -t {window}"),
            move |s, c, reply| {
                s.apply_reseed_snapshot(c, reply, window, landing);
            },
        );
    }

    /// The re-seed snapshot's reply continuation (runs on the pump tick
    /// the reply arrives, [`Self::dispatch_replies`]): the re-seed's own
    /// post-refresh step — the transition baseline seed — around the
    /// facts commit and the same bar/strip repaints the sync path ran
    /// inline after its refresh. A session gone mid-switch lands through
    /// the shared gone-view contract — the async form of the sync
    /// path's `return false` — except on a landing re-seed itself, whose
    /// `SessionGone` walks the interactive ladder directly: re-landing
    /// from the same stale cache would ping-pong between dead windows
    /// forever, where the sync path's `false` fall-through reached the
    /// ladder in one step.
    fn apply_reseed_snapshot(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        reply: crate::mux::client::Reply,
        window: String,
        landing: bool,
    ) {
        self.status_inflight.complete();
        // A reply for a window the view already left is stale: the
        // next mark re-queries (the nav_current rule).
        if self.window != window {
            return;
        }
        let focused = self.renderer.focused().unwrap_or(0);
        match self.status.apply_snapshot_reply(&reply, focused) {
            Ok(_) => self.seed_transitions(),
            Err(status::StatusError::SessionGone) => {
                if landing {
                    self.land_gone_ladder(conn);
                } else {
                    self.land_gone_view(conn);
                }
            }
            // Stale state survives; the next mark retries.
            Err(status::StatusError::Query) => {}
            Err(status::StatusError::TimedOut) => {} // not produced by the reply half
        }
        self.chrome.status_row.invalidate();
        self.draw_status_row();
        self.chrome.session_strip.invalidate();
        self.chrome.tab_strip.invalidate();
        self.chrome.tab_strip.reset_scroll();
        self.draw_strips();
        // A landing (or any reseed) can move the focus onto the freshly
        // seeded layout's marked pane: repaint the side panel's highlight
        // from the cache with it.
        self.rebuild_agent_section();
    }

    /// Keep the events a seed drain consumed for the pump. A
    /// `%pane-exited` only seeds the exit cue (the registration replay
    /// re-announces held panes, which must not flash), pane output is
    /// covered by the seed's replay, and a `%layout-change` drained ahead
    /// of the size report predates it — those three are not deferred.
    ///
    /// The output-coverage claim is a daemon contract, not a hope: the
    /// PTY reader invokes the output sink while holding the terminal
    /// write lock (`MuxPane::detach_output`'s no-in-flight contract,
    /// mux/pane/output.rs), so a chunk in the client's queue is already in the
    /// grid any later `refresh-client` replay captures. Traced so the
    /// discarded byte counts stay observable.
    fn defer_seed_events(&mut self, events: Vec<TmuxNotification>) {
        for event in events {
            match event {
                TmuxNotification::Output { pane_id, data, .. }
                | TmuxNotification::ExtendedOutput { pane_id, data, .. } => {
                    // Card 01a19947: the daemon enqueues the seed reply
                    // under the clients lock with the output-epoch
                    // re-check, so every %output enqueued before the reply
                    // is reflected in the replay — discarding pre-reply
                    // output for the seeded panes loses nothing.
                    super::trace_input(format_args!(
                        "seed discards {} output bytes for pane {pane_id} (replay-covered: the daemon orders the reply after every %output it subsumes)",
                        data.len()
                    ));
                }
                TmuxNotification::LayoutChange { .. } => {}
                TmuxNotification::PaneExited { pane_id, exit_code } => {
                    if let Some(pane) = pane_id.strip_prefix('%').and_then(|p| p.parse().ok()) {
                        self.held.insert(pane, exit_code);
                    }
                }
                other => self.deferred.push_back(other),
            }
        }
    }

    pub(super) fn feed_pane(&mut self, pane_id: &str, data: &[u8], generation: Option<u64>) {
        if let Some(n) = pane_id.strip_prefix('%').and_then(|n| n.parse().ok()) {
            // The replay fence (card 01a205ba): the daemon's sink dispatch
            // can lag its grid apply, so a chunk stamped at or before the
            // replay's export generation arrives after the reply while its
            // bytes already sit on the replayed screen — re-applying it
            // holes the grid with mixed-era content. `None` (a pre-fence
            // daemon) feeds as always.
            if let (Some(g), Some(&fence)) = (generation, self.output_fences.get(&n)) {
                if g <= fence {
                    super::trace_input(format_args!(
                        "drop pane %{n} {} bytes (gen {g} <= replay fence {fence})",
                        data.len()
                    ));
                    return;
                }
            }
            super::trace_input(format_args!("feed pane %{n} {} bytes", data.len()));
            let base = self.renderer.frozen_base(n).unwrap_or(usize::MAX);
            let evicted = self.renderer.feed_output(n, data);
            let dropped = self.renderer.take_history_dropped(n);
            if dropped {
                self.drop_copy_history(n);
            }
            if evicted > 0 {
                self.shift_copy_state(n, base, evicted);
            }
            if dropped || evicted > 0 {
                self.sync_copy_view(n);
            }
            // The badge named a selection the history took with it.
            if dropped && self.modals.copy_pane() == Some(n) {
                self.draw_status_row();
            }
        }
    }

    /// Replay every visible pane's state into its emulator (the seed).
    /// False when any pane's replay failed even after its retry — the
    /// seed escalates that to its landing ladder instead of showing a
    /// silently stale window.
    pub(super) fn replay_all_panes(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> bool {
        let all: Vec<u32> = self.renderer.layout().iter().map(|r| r.pane).collect();
        self.replay_panes(conn, &all)
    }

    /// Replay `panes`' state into their emulators (the seed, and the
    /// panes an in-place refit or re-seed cannot reconcile from the
    /// `%output` stream). The reply body's lines join back EXACTLY: the
    /// wire's body lines split on `\n` (BufRead::lines) and joining
    /// restores the byte stream — appending another `\n` would add a
    /// line feed the pane's restore stream never contained, driving the
    /// freshly positioned cursor one row below the tracked cell (the
    /// round-3 cursor off-by-one) or scrolling the grid when the cursor
    /// sat on the bottom row.
    pub(super) fn replay_panes(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        panes: &[u32],
    ) -> bool {
        super::trace_input(format_args!("replay panes {panes:?}"));
        let mut all_ok = true;
        for &id in panes {
            let mut replayed = false;
            let request = format!(
                "refresh-client -t %{id}{}",
                self.history_limit(conn, Some(id))
            );
            for attempt in 0..2 {
                match conn.send_checked(&request) {
                    Ok(reply) if reply.ok => {
                        // The reply says which resize reflow the daemon's
                        // pane runs: from here on the emulator re-fits the
                        // same way, so a refit that replays nothing leaves
                        // it on the daemon's base (card 01a22d75).
                        self.renderer.set_pane_resize_reflow(id, reply.reflow);
                        self.renderer.set_pane_replay_keyboard(
                            id,
                            reply.keyboard,
                            reply.keyboard_stack,
                        );
                        self.renderer
                            .set_pane_replay_hidden_keyboard(id, reply.hidden_keyboard);
                        self.renderer.set_pane_replay_colors(id, reply.colors);
                        let bytes = reply.body.join("\n").into_bytes();
                        self.renderer.feed_replay(id, &bytes);
                        if let Some(reflow) = self.renderer.take_reflow(id) {
                            self.remap_copy_state(id, &reflow);
                        }
                        // The reply's export-time generation fences this
                        // pane's feed (card 01a205ba); a reply without one
                        // (a pre-fence daemon) proves no coverage, so the
                        // feed stays unfenced rather than trusting a stale
                        // fence.
                        match reply.generation {
                            Some(generation) => {
                                self.output_fences.insert(id, generation);
                            }
                            None => {
                                self.output_fences.remove(&id);
                            }
                        }
                        replayed = true;
                        break;
                    }
                    Ok(reply) => {
                        super::trace_input(format_args!(
                            "replay pane %{id}: refused ({}), attempt {attempt}",
                            reply.body.join(" ")
                        ));
                    }
                    Err(err) => {
                        super::trace_input(format_args!(
                            "replay pane %{id}: failed ({err}), attempt {attempt}"
                        ));
                    }
                }
            }
            if !replayed {
                all_ok = false;
                super::trace_input(format_args!(
                    "replay pane %{id}: still stale after retry — the pane shows its pre-replay state until its next full repaint"
                ));
            }
        }
        // A resized or rebuilt pane may show another part of the frozen
        // screen: bring the copy cursor back into view.
        if self.modals.copy_pane().is_some_and(|p| panes.contains(&p)) {
            self.after_copy_motion();
        }
        all_ok
    }

    /// Remember the window's tree geometry from a `%layout-change`: its
    /// layout string, which a zoom leaves whole, not the visible one.
    pub(super) fn record_tree(&mut self, layout: &str) {
        if let Ok(tree) = layout::parse_layout_triple(layout, "", "") {
            self.daemon_layout = tree;
        }
    }

    /// The zoom state's effective layout — the daemon's zoom re-lays the
    /// window itself, so the client applies what the broadcast carries;
    /// the cache of the unzoomed tree geometry exists only so the
    /// prefix+arrow navigation can leave a zoom (the daemon unzooms on
    /// the select it issues).
    pub(super) fn tree_layout(&self) -> Vec<PaneRect> {
        if self.zoomed && !self.daemon_layout.is_empty() {
            self.daemon_layout.clone()
        } else {
            self.renderer.layout().to_vec()
        }
    }

    /// Size-report target and, on a window change, focus from the daemon's
    /// active marker. Keep the local focus on same-window reseeds and the
    /// focused-or-first fallback for listings without an active marker.
    pub(super) fn reseed_pane(
        &self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        window: &str,
    ) -> (String, Option<u32>) {
        let focused = self.focused_pane();
        if let Ok(reply) = conn.send_checked(&format!("list-panes -t {window}")) {
            if reply.ok {
                if window != self.window {
                    for line in &reply.body {
                        let mut fields = line.split_whitespace();
                        if let (Some(pane), Some("*")) = (fields.next(), fields.nth(1)) {
                            if let Some(id) = pane.strip_prefix('%').and_then(|id| id.parse().ok())
                            {
                                return (pane.to_string(), Some(id));
                            }
                        }
                    }
                }
                let panes: Vec<String> = reply
                    .body
                    .iter()
                    .filter_map(|l| l.split_whitespace().next())
                    .filter(|p| p.starts_with('%'))
                    .map(str::to_string)
                    .collect();
                if panes.contains(&focused) {
                    return (focused, None);
                }
                if let Some(first) = panes.first() {
                    return (first.clone(), None);
                }
            }
        }
        (focused, None)
    }

    /// Draw the status row: fresh state composed and painted into the row
    /// buffer (the pump flushes the diff with the next frame). Hidden,
    /// nothing paints: the row belongs to the pane grid, and the refit's
    /// full repaint is what erased the bar exactly once.
    pub(super) fn draw_status_row(&mut self) {
        let cols = self.geometry.host_cols;
        if self.chrome.status_row.cols() != cols {
            let palette = self.chrome.status_row.palette;
            self.chrome.status_row = StatusRow::new(cols);
            self.chrome.status_row.palette = palette;
        }
        if !self.chrome.status_bar_on {
            return;
        }
        let scroll = self
            .modals
            .copy_pane()
            .map(|id| self.renderer.scroll_offset_of(id));
        let copy_badge = self.modals.copy_mode_badge();
        // The flash cue, the prefix-armed cue, and the zoom marker lead
        // the line and the Help chip RIGHT-ALIGNS at the row's end: all
        // four reserve their widths up front so the composed state
        // truncates into what remains, and the paint clips the content
        // at the chip's left column — the chip can never be pushed off
        // the row (round 6: the chip used to ride at the end of the
        // composed segments, and a full line pushed it off).
        let mut head: Vec<Segment> = Vec::new();
        if self.zoomed {
            head.push(Segment {
                text: " Z |".to_string(),
                bold: true,
                dim: false,
                shaded: false,
            });
        }
        if self.chords.input_route.prefix_pending {
            head.push(Segment {
                text: " prefix |".to_string(),
                bold: true,
                dim: false,
                shaded: false,
            });
        }
        if let Some(cue) = self.exit_cue() {
            head.push(Segment {
                text: format!(" {cue} |"),
                bold: true,
                dim: false,
                shaded: false,
            });
        }
        if let Some(flash) = self.chrome.flash_text().map(str::to_owned) {
            head.push(Segment {
                text: format!(" {flash} |"),
                bold: true,
                dim: false,
                shaded: false,
            });
        }
        let chip = status::help_chip(self.chords.input_route.prefix, self.chords.management.help);
        let reserved: usize = head
            .iter()
            .chain(std::iter::once(&chip))
            .map(|s| s.text.chars().count())
            .sum();
        let segments = self.status.compose(
            cols.saturating_sub(reserved as u16),
            scroll,
            copy_badge,
            self.sidebar.is_on(),
        );
        let mut with_head = head;
        with_head.extend(segments);
        self.chrome.status_row.paint(&with_head, Some(&chip));
    }

    /// Flush the status row's changed cells to the host's bottom row.
    /// Returns whether anything flushed (its per-cell CUPs move the host
    /// cursor, so the caller must re-place it). While the bar is hidden
    /// nothing flushes at all: the bottom row is pane real estate, and a
    /// blank-cell flush would erase the pane's freshly painted bottom
    /// row after the pane frame.
    pub(super) fn flush_status_row(&mut self, sink: &mut dyn FlushSink) -> bool {
        let Some(bottom) = self.geometry.status_row() else {
            return false;
        };
        let diff = self.chrome.status_row.diff();
        if diff.is_empty() {
            return false;
        }
        // Rebase the row-relative cells to the host's bottom row and
        // reuse the sink's per-cell spelling.
        let rebased: Vec<(u16, u16, RtCell)> = diff
            .into_iter()
            .map(|(x, _y, cell)| (x, bottom, cell))
            .collect();
        sink.flush(&rebased, &[], &[]);
        true
    }

    pub(super) fn focused_pane(&self) -> String {
        self.renderer
            .focused()
            .map(|n| format!("%{n}"))
            .unwrap_or_default()
    }

    /// Host resize: report the new grid against the window (the daemon
    /// re-divides and re-broadcasts the layout), re-fit in place, replay
    /// only the panes the `%output` stream cannot reconcile, repaint all.
    /// An `%exit` drained here parks in `pending_end` for the pump.
    pub(super) fn resize_to(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        cols: u16,
        rows: u16,
        sink: &mut dyn FlushSink,
    ) -> Result<(), String> {
        let pane = self.focused_pane();
        if pane.is_empty() {
            return Ok(());
        }
        // Re-fit FIRST: the report below reads the renderer's window_size
        // (the new host grid less the side panel), and the refit carries
        // the panel width it depends on.
        self.refit_renderer(cols, rows);
        let report = self.size_report(conn, &pane);
        if let Err(err) = conn.send_checked(&report) {
            use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
            // The daemon closed the connection (an eviction): the pump's
            // drain sees that next and reconnects, which reports the size.
            if matches!(err.kind(), BrokenPipe | ConnectionAborted | ConnectionReset) {
                return Ok(());
            }
            return Err(format!("resize report failed: {err}"));
        }
        // Drain the layout broadcast the report queued here directly so
        // the repaint is synchronous.
        let (layout_event, race) = self.drain_around_layout(conn);
        let mut installed = None;
        if let Some((l, v, f)) = layout_event {
            self.zoomed = f.contains('Z');
            self.record_tree(&l);
            if let Ok(layout) = layout::parse_layout_triple(&l, &v, &f) {
                installed = Some(self.install_layout(layout, &race));
            }
        }
        // A chrome change re-fits the emulators ahead of the report, which
        // may leave the layout as it was.
        let replay = installed.unwrap_or_else(|| self.renderer.resized_panes());
        self.replay_panes(conn, &replay);
        // Same as the seed: repaint_all hid the cursor, so force the
        // next place_cursor.
        self.cursor.invalidate();
        // repaint_all clears the WHOLE screen — the strip rows too — and
        // the frame below flushes diff-based, so both strips forget
        // their previous frames here (the sidebar-toggle path parks the
        // refit into the pump, which repaints nothing else on those
        // rows).
        self.chrome.status_row.invalidate();
        self.draw_status_row();
        self.chrome.session_strip.invalidate();
        self.chrome.tab_strip.invalidate();
        self.draw_strips();
        let stale = self.kitty.invalidate();
        if !stale.is_empty() {
            sink.write_raw(&stale);
        }
        sink.repaint_all();
        self.frame(sink);
        Ok(())
    }

    /// Frame the pending output at cadence: panes, the tab strip, the
    /// status row, then the cursor — positioned at the focused pane's
    /// tracked cell (mapped through rect origin + scroll offset; hidden
    /// when the view is scrolled off live or the pane hid its cursor via
    /// DECTCEM). A flushed frame always repositions (the diff's last
    /// per-cell CUP left the terminal cursor wherever the last diff cell
    /// sits), while a quiet pump re-emits only on a state change.
    ///
    /// Coordinate spaces: the renderer's frame covers the rows BETWEEN
    /// the strip and the status row, so its diff and cursor rebase +1
    /// host row; the strip flushes at host row 0 and the status row at
    /// the host's bottom row.
    pub(super) fn frame(&mut self, sink: &mut dyn FlushSink) {
        if !self.notify.outbox.is_empty() {
            sink.write_raw(&std::mem::take(&mut self.notify.outbox));
        }
        // The pointer's shape change rides the same raw path (OSC 22).
        self.pointer.emit(sink);
        let geometry = self.geometry;
        let mut flushed = false;
        if self.renderer.needs_frame() {
            let mut diff = self.renderer.render_frame();
            if !diff.is_empty() {
                // Resolved before the rebase: the borders read the frame
                // buffers' own coordinates.
                let borders = self.renderer.frame_borders(&diff);
                let links = self.renderer.frame_links(&diff);
                let underlines = self.renderer.frame_underlines(&diff);
                // Rebase the owned diff in place: no second vector, no
                // cell clones (ARC-132).
                for (x, y, _) in &mut diff {
                    (*x, *y) = geometry.frame_to_host(*x, *y);
                }
                sink.flush_frame(&diff, &borders, &links, &underlines);
                trace_input(format_args!(
                    "frame painted cells={} borders={}",
                    diff.len(),
                    borders.len()
                ));
                flushed = true;
            }
        }
        if self.flush_session_strip(sink) {
            flushed = true;
        }
        if self.flush_tab_strip(sink) {
            flushed = true;
        }
        if self.flush_status_row(sink) {
            flushed = true;
        }
        let covered = self.renderer.overlay.is_some()
            || self.modals.current.covers_panes()
            || self.modals.popup_active();
        if self.frame_graphics(sink, covered) {
            flushed = true;
        }
        // An open popup owns the cursor: its tracked cell inside the box
        // (hidden while it opens or hides its own cursor).
        let mut cursor = if self.modals.popup_active() {
            self.renderer.popup_cursor()
        } else {
            self.renderer.focused_cursor()
        }
        .map(|(x, y, style)| {
            let (hx, hy) = geometry.frame_to_host(x, y);
            (hx, hy, style)
        });
        // The cursor shaping (config `change-cursor-shape`): while a
        // divider drag is live the host cursor carries the resize shape
        // (best-effort DECSCUSR steady block — DECSCUSR has no
        // column-resize value; every drag-end path clears `drag`, so the
        // next frame restores the pane's own shape). The POINTER carries
        // the axis-correct resize shape via OSC 22 (see `update_pointer`)
        // — this text-cursor swap is the fallback cue for terminals
        // without OSC 22.
        if self.cursor.change_cursor_shape && matches!(&self.drag, Some(DragState::Active { .. })) {
            cursor = cursor.map(|(x, y, _)| (x, y, CursorStyle::SteadyBlock));
        }
        // A modal overlay (help, picker) covers the focused pane: placing
        // the pane's cursor would draw it through the panel (the
        // manual-pass report). Hide the host cursor while a modal is up;
        // the next unmodaled frame restores placement.
        let modal_up = self.renderer.overlay.is_some() || self.modals.current.hides_cursor();
        if modal_up {
            cursor = None;
        }
        // A pane that hides its cursor (DECTCEM) still gets the hidden
        // host cursor parked on its tracked cell: the host terminal
        // anchors IME preedit and the candidate window there (herdr
        // parks the same way). Not under a modal: the panel owns the
        // screen there.
        let anchor = if cursor.is_none() && !modal_up && !self.modals.popup_active() {
            self.renderer
                .focused_ime_anchor()
                .map(|(x, y)| geometry.frame_to_host(x, y))
        } else {
            None
        };
        let emitted = self
            .cursor
            .decide(cursor, flushed, std::time::Instant::now());
        if emitted {
            sink.place_cursor(cursor);
        }
        if let (true, Some((x, y))) = (self.cursor.decide_anchor(anchor, emitted), anchor) {
            sink.anchor_hidden_cursor(x, y);
        }
    }

    /// Paint both top strips from the queried state: the session strip
    /// (the workspace's sessions) above the tab strip (the shown
    /// session's windows). A visibility flip re-derives the geometry and
    /// parks a refit — the row count moved — and both strips invalidate
    /// (the host rows are not known to match), the toggle_status_bar
    /// contract.
    pub(super) fn draw_strips(&mut self) {
        let visible = self.session_strip_visible();
        if visible != self.chrome.session_strip_on {
            self.chrome.session_strip_on = visible;
            self.chrome_geometry_changed();
            self.pending.grid_refit = true;
            // Both rows move: the tab strip row becomes/exits host row 1.
            self.chrome.session_strip.invalidate();
            self.chrome.tab_strip.invalidate();
        }
        if self.chrome.session_strip_on {
            self.draw_session_strip();
        }
        self.draw_tab_strip();
    }

    /// Whether the session strip row shows: the `session-strip` setting
    /// (`auto` = while the workspace holds two or more sessions;
    /// `always` = regardless; `off` = never). A workspace of unknown
    /// membership counts as one (hidden in `auto`): nothing to list
    /// before the first status facts land.
    fn session_strip_visible(&self) -> bool {
        match self.session_strip_mode {
            SessionStripMode::Off => false,
            SessionStripMode::Always => true,
            SessionStripMode::Auto => self.status.workspace_sessions().len() >= 2,
        }
    }

    /// Repaint the session strip alone (the wheel's visible-run move;
    /// the diff flushes on the next frame).
    pub(super) fn draw_session_strip_only(&mut self) {
        if self.chrome.session_strip_on {
            self.draw_session_strip();
        }
    }

    /// Paint the session strip: one entry per session of the shown
    /// session's workspace, the shown one accented, each prefixed with
    /// the entry's agent dot when `agent-state-dots` is on.
    fn draw_session_strip(&mut self) {
        let cols = self.geometry.host_cols;
        if self.chrome.session_strip.cols() != cols {
            let palette = self.chrome.session_strip.palette;
            self.chrome.session_strip = TabStrip::new(cols);
            self.chrome.session_strip.palette = palette;
            self.chrome.session_strip.plus = false;
        }
        let dots = self.agent_state_dots;
        // The design adds no new-session button on this row: the tab
        // strip's ` + ` stays off it even on the constructor's instance.
        self.chrome.session_strip.plus = false;
        let shown = self.status.session_id.clone();
        let entries: Vec<(String, String)> = self
            .status
            .workspace_sessions()
            .into_iter()
            .map(|(id, name)| {
                let text = if dots {
                    format!("{} {name}", self.status.session_agent_status(&id).glyph())
                } else {
                    name
                };
                (id, text)
            })
            .collect();
        self.chrome
            .session_strip
            .paint(&entries, shown.as_deref(), None);
    }

    /// Paint the tab strip from the queried window state (the same
    /// state the status row composes from): the shown session's windows
    /// in order, the active one accented. With the side panel up the
    /// strip leads with the panel's title (the lead segment the hit-test
    /// offsets through) — the panel itself opens directly with its rows.
    /// Each tab carries its agent dot when `agent-state-dots` is on.
    pub(super) fn draw_tab_strip(&mut self) {
        let cols = self.geometry.host_cols;
        if self.chrome.tab_strip.cols() != cols {
            let palette = self.chrome.tab_strip.palette;
            let bounds = self.chrome.tab_strip.bounds;
            self.chrome.tab_strip = TabStrip::new(cols);
            self.chrome.tab_strip.palette = palette;
            self.chrome.tab_strip.bounds = bounds;
        }
        // The rail is too narrow for the title; its columns stay blank.
        let strip = self.renderer.sidebar_width();
        let title = if self.sidebar.is_collapsed() {
            ""
        } else {
            "workspaces"
        };
        let lead = (strip > 0).then_some((title, strip));
        // An open popup's scratch window is not a tab of this view.
        let dots = self.agent_state_dots;
        let windows: Vec<(String, String)> = self
            .status
            .windows()
            .iter()
            .filter(|(id, _)| Some(id.as_str()) != self.modals.popup_window())
            .map(|(id, name)| {
                let text = if dots {
                    format!("{} {name}", self.status.window_agent_status(id).glyph())
                } else {
                    name.clone()
                };
                (id.clone(), text)
            })
            .collect();
        self.chrome
            .tab_strip
            .paint(&windows, self.status.active_window.as_deref(), lead);
    }

    /// Flush the session strip's changed cells to host row 0. Returns
    /// whether anything flushed (its per-cell CUPs move the host cursor,
    /// so the caller must re-place it).
    pub(super) fn flush_session_strip(&mut self, sink: &mut dyn FlushSink) -> bool {
        if !self.chrome.session_strip_on {
            return false;
        }
        let diff = self.chrome.session_strip.diff();
        if diff.is_empty() {
            return false;
        }
        sink.flush(&diff, &[], &[]);
        true
    }

    /// Flush the tab strip's changed cells to its host row — host row 0
    /// alone, one row down while the session strip shows. Returns
    /// whether anything flushed (its per-cell CUPs move the host cursor,
    /// so the caller must re-place it).
    pub(super) fn flush_tab_strip(&mut self, sink: &mut dyn FlushSink) -> bool {
        let diff = self.chrome.tab_strip.diff();
        if diff.is_empty() {
            return false;
        }
        let session_rows = self.geometry.session_strip_rows;
        let diff = diff
            .into_iter()
            .map(|(x, y, cell)| (x, y + session_rows, cell))
            .collect::<Vec<_>>();
        sink.flush(&diff, &[], &[]);
        true
    }
}
