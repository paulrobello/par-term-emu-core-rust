//! One pane's local emulator: the core terminal fed the pane's wire bytes, plus
//! the client-side scroll view.

use par_term_emu_core::mouse::MouseMode;
use par_term_emu_core::terminal::{Terminal, TerminalEvent};

/// One pane's local emulator: the core [`Terminal`] fed the pane's wire
/// bytes, at the pane's layout geometry.
pub struct PaneEmulator {
    pub(super) term: Terminal,
    /// Client-side scroll offset into the pane's scrollback (0 = live).
    /// Driven by the wheel when the pane does not own mouse mode; every
    /// keystroke forwarded to the pane snaps it back to live.
    pub(super) scroll: usize,
    /// Scroll hold: pane output does not snap the view back to live
    /// while held (the copy-mode viewport, or a wheel-scrolled
    /// view — the wheel arms the hold so a pane that keeps writing,
    /// like omp's streaming chat, cannot instantly swallow the scroll).
    /// The offset grows by the lines the pane pushes into scrollback so
    /// the view stays on its content, clamped to the extent.
    pub(super) hold_scroll: bool,
    /// Resized since its last replay. A resize and the output around it
    /// reach a client in either order, so only the daemon's screen says
    /// where the lines went.
    resized: bool,
    /// History rows the resizes pushed under the scroll hold, for the next
    /// replay to report with its own.
    resize_pushed: usize,
    /// A feed cleared the history, for copy mode and the selection.
    history_dropped: bool,
    /// The keyboard state the next replay's reply names, over the one this
    /// mirror tracked.
    replay_keyboard: Option<(u16, u8)>,
    /// Read a `t=t` image file and leave it: another terminal draws it.
    retain_temp_files: bool,
}

impl PaneEmulator {
    /// A fresh emulator at `cols` x `rows`, storing the cell borders the
    /// pane paints and never advertising the protocol: a pane's
    /// capability query is the daemon's pane terminal's to answer, and
    /// a mirror must stay silent.
    pub fn new(cols: u16, rows: u16) -> Self {
        let mut term = Terminal::new(cols as usize, rows as usize);
        term.set_cell_borders(true);
        Self {
            term,
            scroll: 0,
            hold_scroll: false,
            resized: false,
            resize_pushed: 0,
            history_dropped: false,
            replay_keyboard: None,
            retain_temp_files: false,
        }
    }

    /// Passthrough's shadow of a pane. The host terminal gets the pane's
    /// bytes itself and reads a temp-file image from them, so the shadow
    /// reads it too, to move its cursor as the host does, and leaves the
    /// file in place.
    pub(crate) fn shadow(cols: u16, rows: u16) -> Self {
        let mut emulator = Self::new(cols, rows);
        emulator.retain_temp_files = true;
        emulator.term.set_retain_kitty_temp_files(true);
        emulator
    }

    /// A fresh emulator whose image math uses `cell_px` pixels per cell.
    pub(crate) fn with_cell_px(cols: u16, rows: u16, cell_px: (u32, u32)) -> Self {
        let mut emulator = Self::new(cols, rows);
        emulator.term.set_cell_dimensions(cell_px.0, cell_px.1);
        emulator
    }

    /// Re-derive image cell spans from `cell_px` pixels per cell.
    pub(crate) fn set_cell_px(&mut self, cell_px: (u32, u32)) {
        self.term.set_cell_dimensions(cell_px.0, cell_px.1);
    }

    /// Drop every graphic the emulator holds.
    pub(crate) fn clear_graphics(&mut self) {
        self.term.clear_graphics();
    }

    /// The emulator's grid state.
    pub fn terminal(&self) -> &Terminal {
        &self.term
    }

    pub(crate) fn terminal_mut(&mut self) -> &mut Terminal {
        &mut self.term
    }

    /// The client-side scroll offset (0 = live bottom).
    pub fn scroll_offset(&self) -> usize {
        self.scroll
    }

    /// Whether the pane owns mouse tracking (its emulator has a mouse mode
    /// other than off — tracked from the pane's own DECSET 1000/1002/1003
    /// and replay bytes).
    pub fn owns_mouse(&self) -> bool {
        self.term.mouse_mode() != MouseMode::Off
    }

    /// The pane's mouse encoding (its negotiated 1005/1006/1015), for the
    /// router's forward decision.
    #[cfg(test)]
    pub fn mouse_encoding(&self) -> par_term_emu_core::mouse::MouseEncoding {
        self.term.mouse_encoding()
    }

    /// The pane's DECCKM application-cursor mode, for the key re-encoder.
    #[cfg(test)]
    pub fn application_cursor(&self) -> bool {
        self.term.application_cursor()
    }

    /// Feed the pane's byte stream — a `refresh-client` replay body or a
    /// `%output` chunk — through the emulator. Any fed byte resets the
    /// pane's client scroll to live: the pane wrote, so the view snaps
    /// to the bottom. While scroll hold is set ([`Self::set_scroll_hold`],
    /// the prefix-[ viewport or a wheel-scrolled view), the offset
    /// survives instead and tracks the lines the pane pushes into
    /// scrollback, so the view stays put relative to its CONTENT (tmux's
    /// copy-mode behavior), clamped to the scrollback extent. Returns
    /// the lines pushed into scrollback while held (0 otherwise) — the
    /// copy-mode state's rebase delta.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        let mut sb_before = if self.hold_scroll {
            Some(self.term.active_grid().scrollback_len())
        } else {
            None
        };
        self.term.process(bytes);
        // The daemon's PTY session already answers the pane's queries and
        // owns its bells; a mirror must never answer on its behalf, and
        // undrained queues would grow with the pane's output (SEC-207).
        let _ = self.term.drain_responses();
        let _ = self.term.drain_bell_events();
        // ED 3 or RIS: every line of history there is now came after it.
        // ED 3 on the alternate screen leaves the primary's alone.
        // Draining every event also keeps the unread queue empty.
        let cleared = self.term.poll_events().iter().any(|event| {
            matches!(
                event,
                TerminalEvent::ScreenCleared {
                    include_scrollback: true
                }
            )
        }) && !self.term.is_alt_screen_active();
        if cleared {
            sb_before = sb_before.map(|_| 0);
            self.history_dropped = true;
        }
        let pushed = if self.hold_scroll {
            let max = self.term.active_grid().scrollback_len();
            let pushed = max.saturating_sub(sb_before.unwrap_or(max));
            self.scroll = (self.scroll + pushed).min(max);
            pushed
        } else {
            self.scroll = 0;
            0
        };
        pushed
    }

    /// Whether a feed cleared the history.
    pub(crate) fn take_history_dropped(&mut self) -> bool {
        std::mem::take(&mut self.history_dropped)
    }

    /// Rebuild the pane's screen from a `refresh-client` replay. The replay
    /// describes a fresh terminal, so it goes to one: fed to the old one,
    /// modes the pane has since turned off would stay on and the history
    /// would double. The geometry, the client's own setup, the title,
    /// clipboard and keyboard reporting (which a replay does not carry) and
    /// the scroll hold stay.
    /// Returns the lines the history grew by while held, the copy-mode
    /// state's rebase delta.
    pub(crate) fn replay(&mut self, bytes: &[u8]) -> usize {
        let (cols, rows) = self.term.size();
        let mut term = Terminal::new(cols, rows);
        term.set_cell_borders(true);
        let (cell_width, cell_height) = self.term.cell_dimensions();
        term.set_cell_dimensions(cell_width, cell_height);
        term.set_xterm_resize(self.term.xterm_resize());
        term.set_title(self.term.title().to_string());
        term.set_clipboard(self.term.get_clipboard());
        term.set_retain_kitty_temp_files(self.retain_temp_files);

        let history = self.term.active_grid().scrollback_len();
        let was_alt = self.term.is_alt_screen_active();
        let (scroll, hold) = (self.scroll, self.hold_scroll);
        let keys = (
            self.term.keyboard_flags(),
            self.term.modify_other_keys_mode(),
        );
        let mut old = std::mem::replace(&mut self.term, term);
        self.hold_scroll = false;
        self.feed(bytes);
        // A replay rebuilds the history, so it drops none of it.
        self.history_dropped = false;
        // A replay carries no keyboard reporting: the reply's flags name it.
        // Without them, leaving the alternate screen drops it, as in the
        // pane's own terminal. The flags go back as a push, so that the
        // application's pop still ends at none.
        let named = self.replay_keyboard.take();
        if named.is_some() || !was_alt || self.term.is_alt_screen_active() {
            let (flags, modify_other_keys) = named.unwrap_or(keys);
            self.term
                .process(&crate::mux::attach::reporting::pushed_flags(flags));
            self.term.set_modify_other_keys_mode(modify_other_keys);
        }
        self.hold_scroll = hold;
        // A replay carries no images, and a resize must not cost the pane
        // the ones it shows. Moved after the feed, which would scroll them.
        if std::mem::take(&mut self.resized) {
            std::mem::swap(old.graphics_store_mut(), self.term.graphics_store_mut());
        }
        let resize_pushed = std::mem::take(&mut self.resize_pushed);
        if !hold {
            return 0;
        }
        // The alternate screen keeps no history, so a flip says nothing
        // about how far the content moved.
        let now = self.term.active_grid().scrollback_len();
        let (grew, shrank) = if was_alt == self.term.is_alt_screen_active() {
            (now.saturating_sub(history), history.saturating_sub(now))
        } else {
            (0, 0)
        };
        self.scroll = (scroll + grew).saturating_sub(shrank).min(now);
        grew + resize_pushed
    }

    /// The keyboard state the replay about to be fed came with.
    pub(crate) fn set_replay_keyboard(&mut self, keyboard: Option<(u16, u8)>) {
        self.replay_keyboard = keyboard;
    }

    /// Scroll this pane's client-side view by `delta` lines (positive =
    /// up into history). Clamped to the scrollback extent; returns the
    /// resulting offset. Pane output ([`Self::feed`]) resets to live.
    pub fn scroll_by(&mut self, delta: isize) -> usize {
        let max = self.term.active_grid().scrollback_len();
        let current = self.scroll as isize;
        self.scroll = (current + delta).clamp(0, max as isize) as usize;
        self.scroll
    }

    /// Set the scroll-mode hold. Entering the prefix-[ viewport holds;
    /// leaving clears it (clearing does NOT snap — the caller snaps
    /// explicitly with [`Self::scroll_to_live`]).
    pub fn set_scroll_hold(&mut self, hold: bool) {
        self.hold_scroll = hold;
    }

    /// Snap the client view back to the live bottom.
    pub fn scroll_to_live(&mut self) {
        self.scroll = 0;
    }

    /// Re-fit to a new geometry (`refresh-client -C` re-division).
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let history = self.term.active_grid().scrollback_len();
        self.term.resize(cols as usize, rows as usize);
        if self.hold_scroll {
            let now = self.term.active_grid().scrollback_len();
            let pushed = now.saturating_sub(history);
            self.scroll = (self.scroll + pushed).min(now);
            self.resize_pushed += pushed;
        }
        self.resized = true;
    }

    /// Whether this emulator owes a replay for a resize.
    pub(crate) fn resized(&self) -> bool {
        self.resized
    }

    /// Owe a replay: the daemon's pane had another size for a while.
    pub(crate) fn mark_resized(&mut self) {
        self.resized = true;
    }

    /// Resize the way the daemon's pane terminal does (ENH-045): on, a
    /// resize reflows grid and scrollback the way xterm.js does; off (the
    /// default), the visible screen alone reflows, and a height-only
    /// change keeps the cursor's line (`Grid::resize_with_cursor`) without
    /// pulling history back on a grow. The pane's replay reply
    /// says which (`reflow=1`, card 01a22d75).
    pub fn set_xterm_resize(&mut self, on: bool) {
        self.term.set_xterm_resize(on);
    }
}
