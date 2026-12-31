//! Popup command windows over the attach TUI (herdr's `type = "popup"`
//! custom commands, Apache-2.0, herdr `src/app/popup.rs`): prefix + a
//! configured key runs a command in a floating, bordered box over the
//! panes; the tiled layout underneath never changes.
//!
//! The command runs on the DAEMON: `new-window` creates a scratch window
//! next to the shown one (par-mux's `new-window` never selects it), and a
//! `control-pane` stream on a second connection mirrors its one pane into
//! a client-side emulator painted in the box. The stream's seed and its
//! narrowing are atomic daemon-side, so no output is lost or doubled
//! between them, and the stream's size report makes the scratch window
//! exactly the box's inner grid. The popup closes when its command exits
//! (the stream ends) or on prefix + the popup's key again; closing kills
//! the scratch window.

use super::cell_borders::BorderRef;
use super::hyperlinks::LinkRef;
use super::paint::{map_flags, pane_bg, pane_fg};
use super::underline::Underline;
use super::{PaneEmulator, PaneRenderer, WindowSession};
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::settings_write::{edit_popups, PopupEdit, PopupError};
use crate::mux::pane_stream::{ReplayFlags, StreamEvent};
use crate::mux::popup::{resolve_geometry, CellRect, Popup};
use ratatui::buffer::CellDiffOption;
use ratatui::style::Style as RtStyle;
use std::sync::mpsc::{Receiver, TryRecvError};

/// The scratch window's name (other clients see it in their tab lists
/// while the popup is up).
const POPUP_WINDOW_NAME: &str = "popup";

/// The size-report half of a popup's pane stream.
pub(super) trait PopupControl {
    /// Report the box's inner grid as the scratch window's size.
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()>;
}

impl PopupControl for crate::mux::pane_stream::StreamWriter {
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()> {
        crate::mux::pane_stream::StreamWriter::resize(self, cols, rows)?;
        // The mirror reflowed on its own: take the pane's screen again.
        self.replay()
    }
}

/// One stream event, with what its reply said if it replays the pane.
pub(super) struct PopupEvent {
    pub(super) event: StreamEvent,
    pub(super) replay: Option<ReplayFlags>,
}

impl From<StreamEvent> for PopupEvent {
    fn from(event: StreamEvent) -> Self {
        Self {
            event,
            replay: None,
        }
    }
}

/// An open popup pane stream: its events in wire order and its size
/// reports.
pub(super) struct PopupLink {
    pub(super) events: Receiver<PopupEvent>,
    pub(super) control: Box<dyn PopupControl>,
}

/// Opens the `control-pane` stream on `pane` (`%N`) at the daemon's
/// socket; tests swap it for a channel-backed fake.
pub(super) type PopupOpener = fn(Option<&std::path::Path>, &str) -> std::io::Result<PopupLink>;

/// The real opener: a second connection, its reader on a thread feeding
/// the event channel (the thread ends with the stream).
pub(super) fn open_stream(
    socket: Option<&std::path::Path>,
    pane: &str,
) -> std::io::Result<PopupLink> {
    let socket = socket.ok_or_else(|| std::io::Error::other("no daemon socket known"))?;
    // The view's thread waits here, so the budget is the interactive one.
    let (mut reader, writer) = crate::mux::pane_stream::open_within(
        socket,
        pane,
        true,
        crate::mux::attach::conn::INTERACTIVE_TIMEOUT,
    )?;
    let mut writer = writer.ok_or_else(|| std::io::Error::other("no control writer"))?;
    writer.set_pane(pane);
    let (tx, events) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(Some(mut event)) = reader.next_event() {
            // The popup's mirror encodes its keys and paints its colours,
            // and the seed bytes carry neither the keyboard reporting the
            // pane asked for nor the colours its program set.
            if let StreamEvent::Seed { seed, .. } = &mut event {
                // Ahead of the body: its switch to the alternate screen
                // takes them along as the main screen's.
                if let Some((stack, flags)) = reader.hidden_keyboard() {
                    let push = par_term_emu_core::terminal::keyboard_push_sequences(stack, flags);
                    seed.splice(0..0, push.into_bytes());
                }
                if let Some((flags, level)) = reader.keyboard() {
                    seed.extend(crate::mux::attach::reporting::pushed_flags(flags));
                    if level != 0 {
                        seed.extend(format!("\x1b[>4;{level}m").into_bytes());
                    }
                }
                if let Some(colors) = reader.colors() {
                    seed.extend_from_slice(colors.as_bytes());
                }
            }
            let replay = match event {
                StreamEvent::Reply { .. } => reader.replay_flags(),
                _ => None,
            };
            if tx.send(PopupEvent { event, replay }).is_err() {
                return;
            }
        }
    });
    Ok(PopupLink {
        events,
        control: Box::new(writer),
    })
}

/// The popup on screen (or opening).
pub(super) struct OpenPopup {
    /// The popup's config entry (its key closes it again).
    pub(super) popup: Popup,
    /// The scratch window, once `new-window` answered.
    pub(super) window: Option<String>,
    /// The scratch window's pane, once `list-panes` answered.
    pub(super) pane: Option<u32>,
    /// The pane stream, once opened.
    pub(super) link: Option<PopupLink>,
    /// What was typed before the pane was known, at most [`HELD_MAX`].
    pub(super) held: Vec<u8>,
    /// Something did not fit; nothing later is held either.
    pub(super) held_full: bool,
}

/// The input a popup keeps while it opens.
const HELD_MAX: usize = 64 * 1024;

/// What the renderer paints for a popup: the box, its title, and the
/// mirrored pane.
pub(in crate::mux::attach) struct PopupView {
    /// The outer box in frame cells.
    pub(super) outer: CellRect,
    pub(super) title: String,
    /// `None` until the stream's seed arrives (the box paints empty).
    pub(super) emulator: Option<PaneEmulator>,
    /// The mirrored pane's id, once the scratch window answered: the
    /// key its cells' borders resolve under.
    pub(super) pane: Option<u32>,
}

impl PopupView {
    /// The terminal grid inside the border.
    pub(super) fn inner(&self) -> CellRect {
        CellRect {
            x: self.outer.x + 1,
            y: self.outer.y + 1,
            width: self.outer.width.saturating_sub(2),
            height: self.outer.height.saturating_sub(2),
        }
    }
}

impl PaneRenderer {
    /// The pane content area in frame cells: right of the side panel,
    /// the frame's full height.
    pub(super) fn popup_area(&self) -> CellRect {
        let x = self.geometry.sidebar_w.min(self.frames.width);
        CellRect {
            x,
            y: 0,
            width: self.frames.width - x,
            height: self.frames.height,
        }
    }

    /// Show, re-place, or clear the popup box.
    pub(super) fn set_popup(&mut self, popup: Option<PopupView>) {
        self.popup = popup;
        self.frames.dirty = true;
    }

    /// The popup box, if one is up.
    pub(super) fn popup_mut(&mut self) -> Option<&mut PopupView> {
        self.frames.dirty = true;
        self.popup.as_mut()
    }

    /// The popup's terminal (input modes for key re-encoding).
    pub(super) fn popup_terminal(&self) -> Option<&par_term_emu_core::terminal::Terminal> {
        self.popup
            .as_ref()
            .and_then(|p| p.emulator.as_ref())
            .map(PaneEmulator::terminal)
    }

    /// Where the host cursor goes while the popup is up: its tracked
    /// cell inside the box (frame cells), `None` when the popup hid it.
    pub(super) fn popup_cursor(
        &self,
    ) -> Option<(u16, u16, par_term_emu_core::cursor::CursorStyle)> {
        let popup = self.popup.as_ref()?;
        let cursor = popup.emulator.as_ref()?.terminal().cursor();
        let inner = popup.inner();
        if !cursor.visible
            || cursor.col >= usize::from(inner.width)
            || cursor.row >= usize::from(inner.height)
        {
            return None;
        }
        Some((
            inner.x + cursor.col as u16,
            inner.y + cursor.row as u16,
            cursor.style,
        ))
    }

    /// Paint the popup box over the frame: a cleared, accent-bordered
    /// box with the title in its top edge and the mirrored grid inside.
    pub(super) fn paint_popup(&mut self) {
        let Some(popup) = self.popup.as_ref() else {
            return;
        };
        let outer = popup.outer;
        let inner = popup.inner();
        let title = popup.title.clone();
        let (width, height) = (self.frames.width, self.frames.height);
        let accent = RtStyle::default().fg(self.accent());
        let glyphs = self.glyphs;
        let bg = self.bg;
        for y in outer.y..(outer.y + outer.height).min(height) {
            for x in outer.x..(outer.x + outer.width).min(width) {
                let cell = self.frames.chrome_cell(x, y);
                cell.reset();
                if let Some(bg) = bg {
                    cell.set_bg(bg);
                }
                let (left, right) = (x == outer.x, x + 1 == outer.x + outer.width);
                let (top, bottom) = (y == outer.y, y + 1 == outer.y + outer.height);
                let symbol = match (left, right, top, bottom) {
                    (true, _, true, _) => glyphs.corner_top_left(),
                    (_, true, true, _) => glyphs.corner_top_right(),
                    (true, _, _, true) => glyphs.corner_bottom_left(),
                    (_, true, _, true) => glyphs.corner_bottom_right(),
                    (true, ..) | (_, true, ..) => glyphs.vertical(),
                    (_, _, true, _) | (_, _, _, true) => glyphs.horizontal(),
                    _ => continue,
                };
                cell.set_symbol(symbol);
                cell.set_style(accent);
            }
        }
        let label = format!(" {} ", crate::mux::attach::chrome_safe(&title));
        let room = usize::from(outer.width.saturating_sub(4));
        let x = outer.x + 2;
        self.frames.chrome_text(
            x,
            outer.y,
            x.saturating_add(room as u16),
            &label,
            |cell, _, symbol| {
                cell.set_symbol(symbol);
                cell.set_style(accent);
            },
        );
        let Some(emulator) = self.popup.as_ref().and_then(|p| p.emulator.as_ref()) else {
            return;
        };
        let grid = emulator.terminal().active_grid();
        let rows = inner.height.min(grid.rows() as u16);
        let cols = inner.width.min(grid.cols() as u16);
        for row in 0..rows {
            for col in 0..cols {
                let (x, y) = (inner.x + col, inner.y + row);
                if x >= width || y >= height {
                    continue;
                }
                let Some(core) = grid.get(col as usize, row as usize) else {
                    continue;
                };
                let popup_pane = self.popup.as_ref().and_then(|view| view.pane);
                if core.flags().wide_char_spacer() {
                    // The spacer never paints, but the base's pen reads it.
                    if let Some(pane) = popup_pane {
                        self.frames.set_border(
                            x,
                            y,
                            BorderRef {
                                pane,
                                id: core.border_id(),
                            },
                        );
                    }
                    continue;
                }
                let cell = self.frames.chrome_cell(x, y);
                let mut symbol = String::from(core.c());
                for comb in core.combining() {
                    symbol.push(*comb);
                }
                cell.set_symbol(&symbol);
                let term = emulator.terminal();
                cell.set_fg(pane_fg(core.fg(), term, self.text));
                // The box fill under it already carries the theme.
                if let Some(bg) = pane_bg(core.bg(), term, None) {
                    cell.set_bg(bg);
                }
                cell.set_style(map_flags(core.flags()));
                // After the paint, which drops the cell's border: the
                // popup's pane content carries its own.
                if let Some(pane) = popup_pane {
                    self.frames.set_border(
                        x,
                        y,
                        BorderRef {
                            pane,
                            id: core.border_id(),
                        },
                    );
                }
                self.frames
                    .set_underline(x, y, Underline::of(core, emulator.terminal()));
                if let (Some(pane), Some(id)) = (popup_pane, core.flags().hyperlink_id) {
                    self.frames.set_link(x, y, LinkRef { pane, id: id.get() });
                }
                if core.width() == 2 && col + 1 < cols && x + 1 < width {
                    self.frames.buffer[(x + 1, y)].set_diff_option(CellDiffOption::Skip);
                }
            }
        }
    }
}

impl WindowSession {
    /// prefix + a popup's key: open it — or, when that popup is the one
    /// up, close it. The box is herdr's geometry over the pane area; an
    /// area under the 6x4 minimum refuses on the flash.
    pub(super) fn open_popup(&mut self, conn: &mut AttachConn, byte: u8) {
        if self
            .modals
            .popup
            .as_ref()
            .is_some_and(|open| open.popup.key == byte)
        {
            self.close_popup(conn);
            return;
        }
        let Some(popup) = self.modals.popup_for_key(byte).cloned() else {
            return;
        };
        if self.modals.popup.is_some() {
            return;
        }
        let Some(geometry) = resolve_geometry(
            popup.entry.width(),
            popup.entry.height(),
            self.renderer.popup_area(),
        ) else {
            self.chrome
                .flash("popup: the pane area is too small".to_string());
            self.draw_status_row();
            return;
        };
        let start = match popup_start_command(&popup.entry.command) {
            Ok(start) => start,
            Err(err) => {
                self.chrome.flash(format!("popup failed: {err}"));
                self.draw_status_row();
                return;
            }
        };
        if matches!(self.modals.current, super::Modal::Copy(_)) {
            self.leave_copy_mode();
        }
        self.renderer.set_popup(Some(PopupView {
            outer: geometry.outer,
            title: popup.title().to_string(),
            emulator: None,
            pane: None,
        }));
        self.modals.popup = Some(OpenPopup {
            popup,
            window: None,
            pane: None,
            link: None,
            held: Vec::new(),
            held_full: false,
        });
        // A transient window is left out of the daemon's saved state; an
        // older daemon refuses the flag it does not know.
        let transient = if conn.has_command_feature("new-window", "transient") {
            " --transient"
        } else {
            ""
        };
        let command = format!(
            "new-window -t {} -n {POPUP_WINDOW_NAME}{transient} -- {start}",
            self.window
        );
        self.send_then(conn, &command, |s, c, reply| {
            let window = reply.body.first().map(|w| w.trim().to_string());
            match window.filter(|w| reply.ok && w.starts_with('@')) {
                Some(window) => {
                    if let Some(open) = s.modals.popup.as_mut() {
                        open.window = Some(window.clone());
                    } else {
                        // Closed while opening: the window is unwanted.
                        let _ = c.send_forget(&format!("kill-window -t {window}"));
                        return;
                    }
                    s.draw_tab_strip();
                    s.popup_find_pane(c, &window);
                }
                None => {
                    let why = reply.body.first().cloned().unwrap_or_default();
                    s.drop_popup(c, &format!("popup failed: {why}"));
                }
            }
        });
    }

    /// Resolve the scratch window's pane, then open its stream.
    fn popup_find_pane(&mut self, conn: &mut AttachConn, window: &str) {
        let expected = window.to_string();
        self.send_then(
            conn,
            &format!("list-panes -t {window}"),
            move |s, c, reply| {
                if s.modals.popup.as_ref().and_then(|o| o.window.as_deref())
                    != Some(expected.as_str())
                {
                    return;
                }
                let pane = reply
                    .body
                    .first()
                    .and_then(|line| line.split_whitespace().next())
                    .and_then(|id| id.strip_prefix('%'))
                    .and_then(|n| n.parse::<u32>().ok());
                let Some(pane) = pane.filter(|_| reply.ok) else {
                    s.drop_popup(c, "popup: the command exited");
                    return;
                };
                match (s.modals.popup_opener)(s.modals.socket.as_deref(), &format!("%{pane}")) {
                    Ok(link) => {
                        if let Some(open) = s.modals.popup.as_mut() {
                            open.pane = Some(pane);
                            open.link = Some(link);
                        }
                        if let Some(view) = s.renderer.popup.as_mut() {
                            view.pane = Some(pane);
                        }
                        let held = s.modals.popup.as_mut().map(|o| std::mem::take(&mut o.held));
                        s.popup_send(c, &held.unwrap_or_default());
                    }
                    Err(err) => s.drop_popup(c, &format!("popup failed: {err}")),
                }
            },
        );
    }

    /// Pump step 1c: apply the popup stream's events in order — the seed
    /// builds the mirror and sizes the scratch window to the box, output
    /// feeds it, and the command's exit (or the stream ending) closes the
    /// popup.
    pub(super) fn drain_popup(&mut self, conn: &mut AttachConn) {
        loop {
            let PopupEvent { event, replay } = match self
                .modals
                .popup
                .as_ref()
                .and_then(|o| o.link.as_ref())
                .map(|link| link.events.try_recv())
            {
                None | Some(Err(TryRecvError::Empty)) => return,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.close_popup(conn);
                    return;
                }
                Some(Ok(event)) => event,
            };
            match event {
                StreamEvent::Seed {
                    size, exited, seed, ..
                } => {
                    if exited.is_some() {
                        self.close_popup(conn);
                        return;
                    }
                    let (cols, rows) = (size.0.max(1), size.1.max(1));
                    // An image without a stated cell size moves the cursor by
                    // the cells its pixels cover.
                    let cell_px = self.renderer.image_cell_px();
                    let mut emulator = PaneEmulator::with_cell_px(cols, rows, cell_px);
                    emulator.feed(&seed);
                    if let Some(view) = self.renderer.popup_mut() {
                        view.emulator = Some(emulator);
                    }
                    self.fit_popup(conn);
                }
                StreamEvent::Output(bytes) => {
                    if let Some(emulator) =
                        self.renderer.popup_mut().and_then(|v| v.emulator.as_mut())
                    {
                        emulator.feed(&bytes);
                    }
                }
                StreamEvent::Exited(_) | StreamEvent::Closed => {
                    self.close_popup(conn);
                    return;
                }
                StreamEvent::Reply { body, .. } => {
                    let emulator = self.renderer.popup_mut().and_then(|v| v.emulator.as_mut());
                    if let (Some(emulator), Some(flags)) = (emulator, replay) {
                        emulator.set_xterm_resize(flags.reflow);
                        emulator.set_replay_keyboard(flags.keyboard);
                        emulator.set_replay_hidden_keyboard(flags.hidden_keyboard);
                        emulator.set_replay_colors(flags.colors);
                        // The lines join back exactly, as for a tiled pane.
                        emulator.replay(body.join("\n").as_bytes());
                    }
                }
                StreamEvent::Respawned => {}
            }
        }
    }

    /// Re-place the box over the current pane area (a host resize, a
    /// side-panel toggle), re-fit the mirror, and report the inner grid
    /// as the scratch window's size. An area under the minimum closes
    /// the popup.
    pub(super) fn fit_popup(&mut self, conn: &mut AttachConn) {
        // Both resize paths end here: an open settings dialog re-fits too.
        if matches!(self.modals.current, super::Modal::Settings(_)) {
            self.refresh_settings();
        }
        let Some(open) = self.modals.popup.as_ref() else {
            return;
        };
        let (width, height) = (open.popup.entry.width(), open.popup.entry.height());
        let Some(geometry) = resolve_geometry(width, height, self.renderer.popup_area()) else {
            self.close_popup(conn);
            return;
        };
        let inner = geometry.inner;
        if let Some(view) = self.renderer.popup_mut() {
            view.outer = geometry.outer;
            if let Some(emulator) = view.emulator.as_mut() {
                emulator.resize(inner.width, inner.height);
            }
        }
        if let Some(link) = self.modals.popup.as_mut().and_then(|o| o.link.as_mut()) {
            let _ = link.control.resize(inner.width, inner.height);
        }
    }

    /// Close the popup: kill its scratch window (the stream ends with
    /// it), clear the box, and hand input back to the panes.
    pub(super) fn close_popup(&mut self, conn: &mut AttachConn) {
        // A tool often copies and exits at once: last chance before the drop.
        self.bridge_popup_clipboard();
        let Some(open) = self.modals.popup.take() else {
            return;
        };
        if let Some(window) = &open.window {
            let _ = conn.send_forget(&format!("kill-window -t {window}"));
        }
        self.renderer.set_popup(None);
        self.arm_prefix(false);
        self.status_inflight.dirty = true;
        self.draw_tab_strip();
    }

    /// [`Self::close_popup`] with a reason on the flash.
    fn drop_popup(&mut self, conn: &mut AttachConn, why: &str) {
        self.close_popup(conn);
        self.chrome.flash(why.to_string());
        self.draw_status_row();
    }

    /// The session is ending (detach, `%exit`, EOF): kill a popup's
    /// scratch window, waiting briefly for the daemon to take it. The pump
    /// has framed for the last time, so a pending clipboard write (and the
    /// one `prefix d` bridged as it closed the popup) goes out here.
    pub(super) fn popup_teardown(
        &mut self,
        conn: &mut AttachConn,
        sink: &mut dyn super::FlushSink,
    ) {
        self.bridge_popup_clipboard();
        if !self.notify.outbox.is_empty() && !crate::mux::attach::lifecycle::suspended() {
            sink.write_raw(&std::mem::take(&mut self.notify.outbox));
        }
        if let Some(window) = self.modals.popup.take().and_then(|o| o.window) {
            let _ = conn.send_checked_timeout(
                &format!("kill-window -t {window}"),
                std::time::Duration::from_millis(500),
            );
        }
    }

    /// [`Self::bridge_pane_clipboard`] for the popup's own emulator.
    pub(super) fn bridge_popup_clipboard(&mut self) {
        if !self.relay_clipboard {
            return;
        }
        if let Some(text) = self
            .renderer
            .popup_terminal()
            .and_then(|term| term.get_clipboard())
        {
            self.send_osc52(&text);
        }
    }

    /// A plain run while a popup owns the input: prefix + the popup's key
    /// closes it, prefix prefix sends the literal prefix, prefix `d`
    /// closes it and detaches, and every other chord is consumed (the
    /// panes and the window switches stay out of reach). Everything else
    /// goes to the popup's pane. Returns true on detach.
    pub(super) fn popup_route_plain(&mut self, conn: &mut AttachConn, bytes: &[u8]) -> bool {
        let mut to_send = Vec::with_capacity(bytes.len());
        for (at, &byte) in bytes.iter().enumerate() {
            if self.chords.input_route.prefix_pending {
                self.arm_prefix(false);
                let key = self.modals.popup.as_ref().map(|o| o.popup.key);
                if Some(byte) == key {
                    self.popup_send(conn, &to_send);
                    self.close_popup(conn);
                    return self.route_rest(&bytes[at..], conn);
                }
                if byte == b'd' {
                    self.close_popup(conn);
                    return true;
                }
                if byte == self.chords.input_route.literal {
                    to_send.push(byte);
                }
            } else if byte == self.chords.input_route.prefix {
                self.arm_prefix(true);
            } else {
                to_send.push(byte);
            }
        }
        self.popup_send(conn, &to_send);
        false
    }

    /// A functional key while a popup owns the input: re-encoded against
    /// the popup's own input modes (DECCKM arrows in a TUI popup). A
    /// pending prefix consumes it.
    pub(super) fn popup_route_key(
        &mut self,
        conn: &mut AttachConn,
        ev: &par_term_emu_core::keyboard::TermKeyEvent,
    ) {
        if self.chords.input_route.prefix_pending {
            self.arm_prefix(false);
            return;
        }
        let bytes = match self.renderer.popup_terminal() {
            Some(term) => par_term_emu_core::keyboard::encode_key(ev, term),
            // Still opening: the pane has asked for no mode yet.
            None => par_term_emu_core::keyboard::encode_key(
                ev,
                &par_term_emu_core::terminal::Terminal::new(80, 24),
            ),
        };
        self.popup_send(conn, &bytes);
    }

    /// A bracketed paste while a popup owns the input: framed by the
    /// popup's own DECSET 2004 state.
    pub(super) fn popup_route_paste(&mut self, conn: &mut AttachConn, body: &[u8], last: bool) {
        self.arm_prefix(false);
        if body.is_empty() {
            return;
        }
        let Some(pane) = self.modals.popup.as_ref().and_then(|o| o.pane) else {
            self.popup_send(conn, &crate::mux::attach::input::strip_paste_end(body));
            return;
        };
        let (start, end) = self
            .renderer
            .popup_terminal()
            .map(|term| {
                (
                    term.bracketed_paste_start().to_vec(),
                    term.bracketed_paste_end().to_vec(),
                )
            })
            .unwrap_or_default();
        self.open_paste(conn, format!("%{pane}"), &start, end, body, last);
    }

    /// Forward input to the popup's pane, or keep it until the pane is
    /// known (the box is still opening). It goes with a popup that closes.
    fn popup_send(&mut self, conn: &mut AttachConn, bytes: &[u8]) {
        let Some(open) = self.modals.popup.as_mut() else {
            return;
        };
        let Some(pane) = open.pane else {
            open.held_full |= open.held.len() + bytes.len() > HELD_MAX;
            if !open.held_full {
                open.held.extend_from_slice(bytes);
            }
            return;
        };
        if !bytes.is_empty() {
            self.forward_keys(conn, format!("%{pane}"), bytes);
        }
    }
}

/// The start command `new-window` runs, as written: since the parser's
/// start-command cut (f567569f) stops the flag scan at the `--`, an
/// inline `lazygit -c x` is no longer misread and no launcher script is
/// needed.
fn popup_start_command(command: &str) -> std::io::Result<String> {
    Ok(command.to_string())
}

/// The settings dialog's popup row label, and the add row's.
const POPUP_ROW_LABEL: &str = "popup";
const ADD_POPUP_LABEL: &str = "+ add popup";

impl super::modal_settings::SettingsState {
    /// The general section's popup rows: one per popup plus the add row
    /// (0 elsewhere).
    pub(super) fn popup_rows(&self) -> usize {
        if self.section == super::modal_settings::SettingsSection::General {
            self.popups.len() + 1
        } else {
            0
        }
    }

    /// The popup rows' texts, laid out like the fixed rows (`first` is
    /// the first popup row's body index, for the selection pointer).
    pub(super) fn popup_row_texts(
        &self,
        first: usize,
        label_w: usize,
        panel_w: usize,
    ) -> Vec<String> {
        let value_w = panel_w - 4 - label_w;
        let pointer = |at: usize| {
            if self.selected == first + at {
                "\u{25B8}"
            } else {
                " "
            }
        };
        let mut rows: Vec<String> = self
            .popups
            .iter()
            .enumerate()
            .map(|(at, entry)| {
                let spelled = crate::mux::popup::spell_entry(entry);
                let len = spelled.chars().count();
                let value = if len > value_w {
                    let tail: String = spelled.chars().skip(len - (value_w - 1)).collect();
                    format!("\u{2026}{tail}")
                } else {
                    spelled
                };
                format!(
                    " {} {POPUP_ROW_LABEL:<label_w$} {value:>value_w$}",
                    pointer(at)
                )
            })
            .collect();
        rows.push(format!(
            " {} {ADD_POPUP_LABEL:<label_w$} {:>value_w$}",
            pointer(self.popups.len()),
            "KEY [WxH] COMMAND"
        ));
        rows
    }
}

impl WindowSession {
    /// The popups as the config file spells them (the dialog's rows).
    pub(super) fn popup_entries(&self) -> Vec<crate::mux::popup::PopupEntry> {
        self.modals.popups.iter().map(|p| p.entry.clone()).collect()
    }

    /// Enter on a popup row (`index` past the end = the add row): the
    /// prompt opens seeded with the entry's `KEY [WxH] COMMAND` spelling.
    pub(super) fn edit_popup_row(
        &mut self,
        index: usize,
        back: super::modal_settings::SettingsState,
    ) {
        let (seed, slot, label) = match back.popups.get(index) {
            Some(entry) => (
                crate::mux::popup::spell_entry(entry),
                index,
                POPUP_ROW_LABEL,
            ),
            None => (String::new(), usize::MAX, ADD_POPUP_LABEL),
        };
        let spec = super::modal_settings::SettingSpec::prompt_only(
            "popup",
            label,
            super::modal_settings::SettingKind::Popup(slot),
        );
        self.enter_setting_prompt(&spec, spec.kind, seed, back);
    }

    /// Commit a popup row's prompt: an empty text deletes the popup (on
    /// the add row it cancels), anything else must parse as `KEY [WxH]
    /// COMMAND` with a key no other popup in the file holds (a bad one
    /// flashes and the prompt stays up). Only that entry of the file's
    /// list changes, then the reload applies it. Returns whether the
    /// prompt closed.
    pub(super) fn popup_setting_commit(
        &mut self,
        conn: &mut AttachConn,
        edit: &super::modal_settings::SettingEdit,
        index: usize,
        text: &str,
    ) -> bool {
        let previous = edit.back.popups.get(index);
        let entry = match (!text.is_empty())
            .then(|| crate::mux::popup::parse_spelling(text, previous))
            .transpose()
        {
            Ok(entry) => entry,
            Err(err) => {
                self.chrome.flash(format!("popup: {err}"));
                self.draw_status_row();
                return false;
            }
        };
        let change = match (previous, &entry) {
            (Some(old), Some(new)) => Some(PopupEdit::Replace(&old.key, new)),
            (Some(old), None) => Some(PopupEdit::Remove(&old.key)),
            (None, Some(new)) => Some(PopupEdit::Add(new)),
            (None, None) => None,
        };
        let written = change.map(|change| match &self.settings_path {
            Some(path) => edit_popups(path, change),
            None => Err(PopupError::Write(
                "no config file location known".to_string(),
            )),
        });
        match written {
            None => {}
            Some(Ok(())) => self.reload_config(conn),
            Some(Err(PopupError::Refused(why))) => {
                self.chrome.flash(why);
                self.draw_status_row();
                return false;
            }
            Some(Err(PopupError::Gone)) => {
                let key = previous.map_or("", |old| old.key.as_str());
                let gone = format!("popup {key}: no longer in config.toml");
                // After the reload, whose own warning would hide it.
                self.reload_config(conn);
                self.chrome.flash(gone);
                self.draw_status_row();
            }
            Some(Err(PopupError::Write(why))) => {
                self.chrome.flash(format!("settings not saved: {why}"));
                self.draw_status_row();
            }
        }
        self.open_modal(super::Modal::Settings(edit.back.clone()));
        self.refresh_settings();
        true
    }
}
