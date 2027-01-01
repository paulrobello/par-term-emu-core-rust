//! One pane's local emulator: the core terminal fed the pane's wire bytes, plus
//! the client-side scroll view.

use super::row_text::RowText;
use super::selection::shift_line;
use par_term_emu_core::cell::Cell;
use par_term_emu_core::grid::Grid;
use par_term_emu_core::mouse::MouseMode;
use par_term_emu_core::terminal::{Terminal, TerminalEvent};

/// The screen copy mode froze at entry: what lines from `base` on read and
/// paint, whatever the pane prints meanwhile.
struct Frozen {
    /// The absolute line of the first frozen row: the history's length at
    /// entry, moved down as the history evicts.
    base: usize,
    /// The absolute line of the view's top row. Absolute, so that output
    /// does not move the view.
    top: usize,
    /// Taken on the alternate screen, which has no history.
    alt: bool,
    rows: Vec<(Vec<Cell>, RowText)>,
}

/// The non-blank characters of a grid's rows, each with its row and column.
/// A rewrap, soft or hard, moves them and changes none.
#[derive(Default)]
struct Text {
    chars: Vec<char>,
    at: Vec<(usize, usize)>,
}

/// The text of the first `upto` absolute lines of `grid`.
fn text_of(grid: &Grid, upto: usize) -> Text {
    let history = grid.scrollback_len();
    let mut text = Text::default();
    for line in 0..upto.min(history + grid.rows()) {
        let cells = if line < history {
            grid.scrollback_line(line)
        } else {
            grid.row(line - history)
        };
        for (col, cell) in cells.unwrap_or_default().iter().enumerate() {
            if !cell.flags().wide_char_spacer() && !matches!(cell.c(), ' ' | '\0') {
                text.chars.push(cell.c());
                text.at.push((line, col));
            }
        }
    }
    text
}

/// How many characters at the end of `old` start `new` (Knuth-Morris-Pratt):
/// all of them unless the history dropped its front.
fn overlap(old: &[char], new: &[char]) -> usize {
    if new.starts_with(old) {
        return old.len();
    }
    let mut fail = vec![0; new.len()];
    let mut k = 0;
    for i in 1..new.len() {
        while k > 0 && new[i] != new[k] {
            k = fail[k - 1];
        }
        k += usize::from(new[i] == new[k]);
        fail[i] = k;
    }
    let mut k = 0;
    for &c in old {
        while k > 0 && (k == new.len() || new[k] != c) {
            k = fail[k - 1];
        }
        k += usize::from(new.get(k) == Some(&c));
    }
    k
}

/// The history as it was before a width change, kept for the next replay
/// to find its lines again.
struct Rewrap {
    /// The first frozen line, or the history's length without a frozen screen.
    boundary: usize,
    /// The view's top line.
    top: usize,
    text: Text,
    /// Lines the history evicted since.
    evicted: usize,
}

/// Fewer matching characters than this is chance, not the same history.
const MATCH_CHARS: usize = 16;

/// Where the lines from before a width change are in the replayed history.
pub(crate) struct Reflow {
    old: Rewrap,
    new: Text,
    /// Characters of `old` that are gone from the front of `new`.
    dropped: usize,
    /// The first frozen line's new number.
    pub(crate) boundary: usize,
    cols: usize,
}

impl Reflow {
    fn new(old: Rewrap, grid: &Grid) -> Self {
        let new = text_of(grid, usize::MAX);
        let kept = overlap(&old.text.chars, &new.chars);
        let boundary = match (old.text.at.last(), kept.checked_sub(1)) {
            // As many lines below the last character as before.
            (Some(&(row, _)), Some(last)) => new.at[last].0 + old.boundary.saturating_sub(row),
            _ => grid.scrollback_len().min(old.boundary),
        };
        let mut reflow = Self {
            dropped: old.text.chars.len() - kept,
            old,
            new,
            boundary,
            cols: grid.cols(),
        };
        // Another history: the old one is gone, as after a clear that
        // arrives alone, and the frozen screen counts from line 0.
        if !reflow.same_history() {
            reflow.boundary = 0;
        }
        reflow
    }

    /// Where `(line, col)` is now; `None` when its line is gone. `line` is
    /// numbered as before the width change, less what was evicted since.
    pub(crate) fn position(&self, line: usize, col: usize) -> Option<(usize, usize)> {
        let base = self.old.boundary.saturating_sub(self.old.evicted);
        if line >= base {
            return Some((self.boundary + (line - base), col));
        }
        let line = line + self.old.evicted;
        let at = &self.old.text.at;
        let new = |i: usize| self.new.at.get(i.checked_sub(self.dropped)?).copied();
        let clamp = |col: usize| col.min(self.cols.saturating_sub(1));
        let after = at.partition_point(|&place| place <= (line, col));
        // By the character at or before it on its row, else by the first
        // one after it there, else by the rows since the last one.
        match (after.checked_sub(1).map(|i| (i, at[i])), at.get(after)) {
            (Some((i, (row, was))), _) if row == line => {
                let (now, moved) = new(i)?;
                Some((now, clamp(moved + (col - was))))
            }
            (_, Some(&(row, was))) if row == line => {
                let (now, moved) = new(after)?;
                Some((now, clamp(moved.saturating_sub(was - col))))
            }
            (Some((i, (row, _))), _) => Some((new(i)?.0 + (line - row), clamp(col))),
            (None, _) => (self.dropped == 0).then_some((line, clamp(col))),
        }
    }

    /// Whether the two histories are the same one.
    pub(crate) fn same_history(&self) -> bool {
        let len = self.old.text.chars.len();
        len - self.dropped >= len.min(MATCH_CHARS)
    }
}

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
    /// Set while copy mode is open on this pane.
    frozen: Option<Frozen>,
    /// Set by a width change under a held view or a frozen screen.
    rewrap: Option<Rewrap>,
    /// What the last replay made of `rewrap`, for copy mode's positions.
    reflow: Option<Reflow>,
    /// A feed cleared the history, for copy mode and the selection.
    history_dropped: bool,
    /// The keyboard state the next replay's reply names, over the one this
    /// mirror tracked.
    replay_keyboard: Option<(u16, u8)>,
    /// The flag stack under `replay_keyboard`'s flags.
    replay_keyboard_stack: Vec<u16>,
    /// The main screen's keyboard stack and flags the next replay's reply
    /// names, for a pane on its alternate screen.
    replay_hidden_keyboard: Option<(Vec<u16>, u16)>,
    /// The program colours the next replay's reply names, as OSC sequences.
    replay_colors: Option<String>,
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
            frozen: None,
            rewrap: None,
            reflow: None,
            history_dropped: false,
            replay_keyboard: None,
            replay_keyboard_stack: Vec::new(),
            replay_colors: None,
            replay_hidden_keyboard: None,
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

    /// The client-side scroll offset (0 = live bottom). The alternate screen
    /// is painted live: the stored offset counts the main screen's history
    /// and is kept for the return to it.
    pub fn scroll_offset(&self) -> usize {
        match &self.frozen {
            Some(frozen) => self.history_len().saturating_sub(frozen.top),
            None if self.term.is_alt_screen_active() => 0,
            None => self.scroll,
        }
    }

    /// The history lines the view counts from: the absolute line of the view's
    /// top row is this less [`Self::scroll_offset`]. While a screen is
    /// frozen it is the furthest the top goes: in a pane shorter than that
    /// screen, down to where its last row is the view's last.
    pub(super) fn history_len(&self) -> usize {
        match &self.frozen {
            Some(frozen) => frozen.base + frozen.rows.len().saturating_sub(self.term.size().1),
            None => self.term.active_grid().scrollback_len(),
        }
    }

    /// The rows the live screen's images move down by to stay on their lines
    /// in the view: images are not frozen. Negative when the view's top is
    /// below the live screen's.
    pub(super) fn image_offset(&self) -> isize {
        match &self.frozen {
            Some(frozen) if frozen.alt => -(frozen.top as isize),
            Some(frozen) => self.term.grid().scrollback_len() as isize - frozen.top as isize,
            None => self.scroll_offset() as isize,
        }
    }

    /// Freeze the screen for copy mode and hold the view against output.
    pub(super) fn freeze(&mut self) {
        let grid = self.term.active_grid();
        let base = grid.scrollback_len();
        self.frozen = Some(Frozen {
            base,
            top: base.saturating_sub(self.scroll_offset()),
            alt: self.term.is_alt_screen_active(),
            rows: (0..grid.rows())
                .map(|row| {
                    let cells = grid.row(row).map(<[Cell]>::to_vec).unwrap_or_default();
                    (cells, RowText::screen(grid, row))
                })
                .collect(),
        });
        self.hold_scroll = true;
        self.rewrap = None;
    }

    /// Show the live screen again.
    pub(super) fn thaw(&mut self) {
        self.frozen = None;
        self.rewrap = None;
        self.reflow = None;
    }

    /// The first frozen line, while a screen is frozen.
    pub(super) fn frozen_base(&self) -> Option<usize> {
        self.frozen.as_ref().map(|f| f.base)
    }

    /// The frozen rows' text, for copy mode's motions, search and yank.
    pub(super) fn frozen_text(&self) -> Vec<RowText> {
        self.frozen
            .as_ref()
            .map(|f| f.rows.iter().map(|(_, text)| text.clone()).collect())
            .unwrap_or_default()
    }

    /// The history before the frozen screen was cleared: the frozen rows now
    /// start the buffer, and the view goes to them.
    pub(super) fn drop_frozen_history(&mut self) {
        if let Some(frozen) = &mut self.frozen {
            frozen.base = 0;
            frozen.top = 0;
        }
    }

    /// The cells to paint on absolute line `line`, and whether their link and
    /// border ids still name this terminal's: a frozen cell the pane has
    /// since replaced may hold an id that means something else now.
    pub(super) fn view_line(&self, line: usize) -> Option<(&[Cell], bool)> {
        let grid = match &self.frozen {
            Some(frozen) if !frozen.alt => self.term.grid(),
            _ => self.term.active_grid(),
        };
        let len = grid.scrollback_len();
        let current = if line < len {
            grid.scrollback_line(line)
        } else {
            grid.row(line - len)
        };
        match &self.frozen {
            Some(frozen) if line >= frozen.base => {
                let cells = frozen
                    .rows
                    .get(line - frozen.base)
                    .map_or(&[][..], |(cells, _)| cells.as_slice());
                Some((cells, current == Some(cells)))
            }
            _ => current.map(|cells| (cells, true)),
        }
    }

    /// The text of absolute line `line` as [`Self::view_line`] paints it.
    pub(super) fn line_text(&self, line: usize) -> RowText {
        let grid = match &self.frozen {
            Some(frozen) if line >= frozen.base => {
                return frozen
                    .rows
                    .get(line - frozen.base)
                    .map(|(_, text)| text.clone())
                    .unwrap_or_default();
            }
            Some(_) => self.term.grid(),
            None => self.term.active_grid(),
        };
        let len = grid.scrollback_len();
        if line < len {
            RowText::scrollback(grid, line).unwrap_or_default()
        } else {
            RowText::screen(grid, line - len)
        }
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
    /// survives instead and grows by the lines the pane pushes into the
    /// main screen's history, so the view stays put relative to its CONTENT
    /// (tmux's copy-mode behavior), clamped to the scrollback extent.
    /// Returns the lines the full history evicted: what absolute line
    /// numbers move down by.
    pub fn feed(&mut self, bytes: &[u8]) -> usize {
        // The main grid, also while the alternate screen is up.
        let mut len_before = self.term.grid().scrollback_len();
        let mut total_before = self.term.grid().total_lines_scrolled();
        self.term.process(bytes);
        // The daemon's PTY session already answers the pane's queries and
        // owns its bells; a mirror must never answer on its behalf, and
        // undrained queues would grow with the pane's output (SEC-207).
        let _ = self.term.drain_responses();
        let _ = self.term.drain_bell_events();
        // ED 3 or RIS: every line of history there is now came after it.
        // Draining every event also keeps the unread queue empty.
        let cleared = self.term.poll_events().iter().any(|event| {
            matches!(
                event,
                TerminalEvent::ScreenCleared {
                    include_scrollback: true,
                    ..
                }
            )
        });
        if cleared {
            (len_before, total_before) = (0, 0);
            self.history_dropped = true;
            self.rewrap = None;
        }
        let len = self.term.grid().scrollback_len();
        // The length stops growing once the history is full; the scroll
        // counter does not.
        let pushed = self
            .term
            .grid()
            .total_lines_scrolled()
            .saturating_sub(total_before);
        let evicted = (len_before + pushed).saturating_sub(len);
        if self.hold_scroll {
            self.scroll = (self.scroll + pushed).min(len);
        } else {
            self.scroll = 0;
        }
        if let Some(rewrap) = &mut self.rewrap {
            rewrap.evicted += evicted;
        }
        match &mut self.frozen {
            Some(frozen) if frozen.alt => 0,
            Some(frozen) => {
                frozen.top = shift_line(frozen.top, frozen.base, evicted);
                frozen.base = frozen.base.saturating_sub(evicted);
                evicted
            }
            None => evicted,
        }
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
    /// Returns the lines the history grew by while held.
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

        let history = self.term.grid().scrollback_len();
        let was_alt = self.term.is_alt_screen_active();
        let (scroll, hold) = (self.scroll, self.hold_scroll);
        let keys = (
            self.term.keyboard_flags(),
            self.term.modify_other_keys_mode(),
        );
        let hidden_keys = self
            .term
            .hidden_keyboard_state()
            .map(|(stack, flags)| (stack.to_vec(), flags));
        // A daemon that names no colours leaves the ones tracked here.
        let colors = self
            .replay_colors
            .take()
            .unwrap_or_else(|| self.term.program_color_sequences());
        let mut old = std::mem::replace(&mut self.term, term);
        self.hold_scroll = false;
        let frozen = self.frozen.take();
        let rewrap = self.rewrap.take();
        self.feed(bytes);
        // After the screen: cells with the default colour must keep
        // following it.
        self.term.process(colors.as_bytes());
        self.frozen = frozen;
        // A replay rebuilds the history, so it drops none of it.
        self.history_dropped = false;
        // A replay carries no keyboard reporting: the reply's flags name it.
        // Without them, leaving the alternate screen drops it, as in the
        // pane's own terminal. The flags go back as a push, so that the
        // application's pop still ends at none.
        let named = self.replay_keyboard.take();
        let stack = std::mem::take(&mut self.replay_keyboard_stack);
        if named.is_some() || !was_alt || self.term.is_alt_screen_active() {
            let (flags, modify_other_keys) = named.unwrap_or(keys);
            self.term
                .process(&crate::mux::attach::reporting::pushed_keys(&stack, flags));
            self.term.set_modify_other_keys_mode(modify_other_keys);
        }
        // The main screen's pair, which leaving the alternate screen brings
        // back. Without a name, the one tracked here still holds. The core
        // ignores it on the main screen.
        if let Some((stack, flags)) = self.replay_hidden_keyboard.take().or(hidden_keys) {
            self.term.set_hidden_keyboard_state(&stack, flags);
        }
        self.hold_scroll = hold;
        // A replay carries no images, and a resize must not cost the pane
        // the ones it shows. Moved after the feed, which would scroll them.
        if std::mem::take(&mut self.resized) {
            std::mem::swap(old.graphics_store_mut(), self.term.graphics_store_mut());
        }
        let reflow = rewrap.map(|old| Reflow::new(old, self.term.grid()));
        if !hold {
            return 0;
        }
        let now = self.term.grid().scrollback_len();
        let (grew, shrank) = (now.saturating_sub(history), history.saturating_sub(now));
        self.scroll = (scroll + grew).saturating_sub(shrank).min(now);
        if let Some(reflow) = reflow {
            // A frozen view may have moved since the resize; its line is
            // still numbered as before.
            let top = match &self.frozen {
                Some(frozen) => frozen.top,
                None => reflow.old.top.saturating_sub(reflow.old.evicted),
            };
            let top = reflow.position(top, 0).map_or(0, |(line, _)| line);
            self.scroll = now.saturating_sub(top);
            // How far below the first frozen line the view can go.
            let rows = self.term.size().1;
            if let Some(frozen) = &mut self.frozen {
                frozen.base = reflow.boundary;
                frozen.top = top.min(frozen.base + frozen.rows.len().saturating_sub(rows));
                self.reflow = Some(reflow);
            }
        }
        grew
    }

    /// What the last replay did to the line numbers, for copy mode.
    pub(crate) fn take_reflow(&mut self) -> Option<Reflow> {
        self.reflow.take()
    }

    /// Before a resize to `cols`: keep what finds the held lines again.
    fn note_rewrap(&mut self, cols: usize) {
        let held = match &self.frozen {
            Some(frozen) => !frozen.alt,
            None => self.hold_scroll && self.scroll > 0,
        };
        if !held || self.rewrap.is_some() || self.term.size().0 == cols {
            return;
        }
        let grid = self.term.grid();
        let history = grid.scrollback_len();
        let (boundary, top) = match &self.frozen {
            Some(frozen) => (frozen.base, frozen.top),
            None => (history, history.saturating_sub(self.scroll)),
        };
        self.rewrap = Some(Rewrap {
            boundary,
            top,
            text: text_of(grid, boundary),
            evicted: 0,
        });
    }

    /// The keyboard state the replay about to be fed came with.
    pub(crate) fn set_replay_keyboard(&mut self, keyboard: Option<(u16, u8)>, stack: Vec<u16>) {
        self.replay_keyboard = keyboard;
        self.replay_keyboard_stack = stack;
    }

    /// The main screen's keyboard state the replay about to be fed came with.
    pub(crate) fn set_replay_hidden_keyboard(&mut self, hidden: Option<(Vec<u16>, u16)>) {
        self.replay_hidden_keyboard = hidden;
    }

    /// The program colours the replay about to be fed came with.
    pub(crate) fn set_replay_colors(&mut self, colors: Option<String>) {
        self.replay_colors = colors;
    }

    /// Scroll this pane's client-side view by `delta` lines (positive =
    /// up into history). Clamped to the scrollback extent; returns the
    /// resulting offset. Pane output ([`Self::feed`]) resets to live.
    pub fn scroll_by(&mut self, delta: isize) -> usize {
        // The alternate screen scrolls nothing, and keeps the offset.
        if self.frozen.is_none() && self.term.is_alt_screen_active() {
            return 0;
        }
        // A view moved by hand has another top line to keep.
        if self.frozen.is_none() {
            self.rewrap = None;
        }
        let max = self.history_len();
        let current = self.scroll_offset() as isize;
        let offset = (current + delta).clamp(0, max as isize) as usize;
        match &mut self.frozen {
            Some(frozen) => frozen.top = max - offset,
            None => self.scroll = offset,
        }
        self.scroll_offset()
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
        if self.frozen.is_none() {
            self.rewrap = None;
        }
    }

    /// Re-fit to a new geometry (`refresh-client -C` re-division).
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.note_rewrap(usize::from(cols));
        let history = self.term.grid().scrollback_len();
        self.term.resize(cols as usize, rows as usize);
        if self.hold_scroll {
            let now = self.term.grid().scrollback_len();
            let pushed = now.saturating_sub(history);
            self.scroll = (self.scroll + pushed).min(now);
        }
        // A taller pane has less to scroll.
        let max = self.history_len();
        if let Some(frozen) = &mut self.frozen {
            frozen.top = frozen.top.min(max);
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

#[cfg(test)]
mod tests {
    use super::PaneEmulator;

    /// A replay of a pane whose program runs on the alternate screen.
    const ALT_REPLAY: &[u8] = b"\x1b[H\x1b[?1049h\x1b[Hfull screen";

    /// The flags the pane has after the program leaves the alternate screen.
    fn flags_after_leaving(emulator: &mut PaneEmulator) -> u16 {
        emulator.feed(b"\x1b[?1049l");
        emulator.terminal().keyboard_flags()
    }

    fn replayed(hidden: Option<(Vec<u16>, u16)>) -> PaneEmulator {
        let mut emulator = PaneEmulator::new(20, 4);
        emulator.set_replay_keyboard(Some((0, 0)), Vec::new());
        emulator.set_replay_hidden_keyboard(hidden);
        emulator.replay(ALT_REPLAY);
        emulator
    }

    /// r5-new-code-02: the reply's `kbdmain=` gives the main screen's pair
    /// back, and a second replay keeps it, named or not. A malformed token
    /// reads as none.
    #[test]
    fn a_replay_on_the_alternate_screen_keeps_the_main_screens_keyboard_state() {
        let named = |token| crate::mux::client::hidden_keyboard_token([token].into_iter());
        let mut emulator = replayed(named("kbdmain=0,5"));
        assert_eq!(flags_after_leaving(&mut emulator), 5);
        emulator.feed(b"\x1b[<u");
        assert_eq!(emulator.terminal().keyboard_flags(), 0, "the program's pop");

        for again in [named("kbdmain=0,5"), None, named("kbdmain=x")] {
            let mut emulator = replayed(named("kbdmain=0,5"));
            emulator.set_replay_keyboard(Some((0, 0)), Vec::new());
            emulator.set_replay_hidden_keyboard(again);
            emulator.replay(ALT_REPLAY);
            assert_eq!(flags_after_leaving(&mut emulator), 5);
            assert_eq!(emulator.terminal().keyboard_stack(), [0]);
        }

        for absent in [None, named("kbdmain=x")] {
            assert_eq!(flags_after_leaving(&mut replayed(absent)), 0);
        }
    }

    /// A program's pop after a replay leaves the entry the closing line's
    /// `kbdstack=` names beneath its flags; without one, none.
    #[test]
    fn a_replayed_keyboard_stack_is_what_the_programs_pop_returns_to() {
        for (stack, beneath) in [(vec![3, 1], 1), (vec![], 0)] {
            let mut emulator = PaneEmulator::new(20, 4);
            emulator.set_replay_keyboard(Some((5, 0)), stack.clone());
            emulator.replay(b"screen");
            assert_eq!(emulator.terminal().keyboard_flags(), 5, "{stack:?}");
            emulator.feed(b"\x1b[<u");
            assert_eq!(emulator.terminal().keyboard_flags(), beneath, "{stack:?}");
        }
    }

    /// r6-attach-09: a full history drops its oldest lines when it rewraps,
    /// so lines are found back from the frozen screen.
    #[test]
    fn a_full_history_rewrapped_keeps_its_lines_by_their_text() {
        let lines: Vec<String> = (0..11_000)
            .map(|i| format!("L{i:05} {}", "x".repeat(30)))
            .collect();
        let seed = lines.join("\r\n");
        let mut daemon = par_term_emu_core::terminal::Terminal::new(40, 4);
        daemon.process(seed.as_bytes());
        let mut emulator = PaneEmulator::new(40, 4);
        emulator.feed(seed.as_bytes());
        emulator.freeze();
        let line = emulator.history_len() - 100;
        let (text, len) = (emulator.line_text(line).text(), emulator.history_len());
        let gone = emulator.line_text(0).text();

        daemon.resize(20, 4);
        emulator.resize(20, 4);
        emulator.replay(daemon.export_screen_restore_sequence().as_bytes());
        let reflow = emulator.take_reflow().expect("a width change");

        assert!(reflow.same_history());
        let (now, col) = reflow.position(line, 0).expect("kept");
        assert_eq!(col, 0);
        assert!(text.starts_with(&emulator.line_text(now).text()), "{text}");
        assert!(reflow.boundary <= len, "lines were dropped: {gone}");
        assert_eq!(reflow.position(0, 0), None, "{gone} is gone");
    }
}
