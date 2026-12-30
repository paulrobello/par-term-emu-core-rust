//! The modal switch itself plus the modes without a sibling file: resize
//! mode and copy mode's keys. Help, the pickers, the prompt, the context
//! menus, and the settings/layouts dialogs live in their modal_* siblings.

use super::emulator::Reflow;
use super::renderer::{cols_overlap, rows_overlap};
use super::row_text::RowText;
use super::selection::shift_line;
use super::{copy_mode, Modal, Selection, TextDrag, WindowSession};
use par_term_emu_core::keyboard::TermKey;
use par_term_emu_core::keyboard::TermKeyEvent;

use crate::mux::attach::input::lookup;
use copy_mode::{CopyModeState, SearchDirection, VisualMode};

/// A plain cursor motion: mutates copy mode's state, no line text.
type CopyMotion = fn(&mut CopyModeState);

/// A line-text motion: also receives the cursor line's text.
type CopyLineMotion = fn(&mut CopyModeState, &str);

/// Single-character plain cursor motions (`h j k l $`) → state mutators.
/// `0` is deliberately absent: bare `0` moves only when no count is
/// pending, which `copy_mode_count` decides.
const COPY_MOTIONS: &[(char, CopyMotion)] = &[
    ('h', CopyModeState::move_left),
    ('j', CopyModeState::move_down),
    ('k', CopyModeState::move_up),
    ('l', CopyModeState::move_right),
    ('$', CopyModeState::move_to_line_end),
];

/// Line-text motions (`^` and the word family) → state mutators; each
/// receives the cursor line's text.
const COPY_LINE_MOTIONS: &[(char, CopyLineMotion)] = &[
    ('^', CopyModeState::move_to_first_non_blank),
    ('w', CopyModeState::move_word_forward),
    ('b', CopyModeState::move_word_backward),
    ('e', CopyModeState::move_word_end),
    ('W', CopyModeState::move_big_word_forward),
    ('B', CopyModeState::move_big_word_backward),
    ('E', CopyModeState::move_big_word_end),
];

impl WindowSession {
    /// Make `modal` the one that owns input, replacing any other. A
    /// replaced copy mode releases its hold on its pane
    /// (snapping it to live), since nothing would be left to exit it.
    pub(super) fn open_modal(&mut self, modal: Modal) {
        let replaces_copy =
            matches!(self.modals.current, Modal::Copy(_)) && !matches!(modal, Modal::Copy(_));
        if replaces_copy {
            self.exit_copy_state();
        }
        self.modals.open(modal);
        self.apply_theme();
        if replaces_copy {
            self.draw_status_row();
        }
    }

    /// Enter the sticky resize mode (the `resize` chord): arrows adjust
    /// the focused pane's edges until Enter/Escape/`q` — tmux's resize
    /// step with an explicit mode instead of repeat-time. The flash cue
    /// rides the frame cadence on the status row.
    pub(super) fn enter_resize(&mut self) {
        self.open_modal(Modal::Resize);
        self.chrome.flash(format!(
            "resize — arrows move the edge by {}, Enter/q exits",
            self.chords.resize_step
        ));
    }

    /// One key while resize mode is up: arrows send one resize step for
    /// the focused pane (`resize-pane -t <pane> -L|-R|-U|-D <step>`, the
    /// wire's relative form); Escape and `q` exit; every other key exits
    /// the mode and is consumed (keys must not leak into the pane during
    /// a modal chord).
    pub(super) fn resize_key(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        ev: &TermKeyEvent,
    ) {
        match ev.key() {
            TermKey::Up if ev.modifiers == 0 => self.send_resize(conn, "-U"),
            TermKey::Down if ev.modifiers == 0 => self.send_resize(conn, "-D"),
            TermKey::Right if ev.modifiers == 0 => self.send_resize(conn, "-R"),
            TermKey::Left if ev.modifiers == 0 => self.send_resize(conn, "-L"),
            // Escape, q, Enter (as bytes via route_plain), or anything
            // else: the mode exits and the key is consumed.
            _ => self.modals.close(),
        }
    }

    /// One resize step for the focused pane, the wire's relative form.
    /// Best-effort — the %layout-change broadcast the resize queues
    /// re-seeds the window through the pump's parked-layout path (PendingWork).
    pub(super) fn send_resize(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        flag: &str,
    ) {
        let focused = self.focused_pane();
        if focused.is_empty() {
            return;
        }
        // Divider-direction semantics: the arrows move the SHARED divider
        // in the pressed direction regardless of which side is focused
        // (the manual-pass report — the right pane used to invert). The
        // wire's resize-pane GROWS the focused pane, so when the focused
        // pane sits on the far side of its boundary (a neighbor to its
        // left, or above), the wire direction inverts.
        let focused_id: u32 = focused[1..].parse().unwrap_or(u32::MAX);
        let layout = self.renderer.layout();
        let invert = match layout.iter().find(|r| r.pane == focused_id) {
            Some(f) => match flag {
                "-L" | "-R" => layout
                    .iter()
                    .any(|r| r.pane != f.pane && r.x + r.width == f.x && rows_overlap(r, f)),
                "-U" | "-D" => layout
                    .iter()
                    .any(|r| r.pane != f.pane && r.y + r.height == f.y && cols_overlap(r, f)),
                _ => false,
            },
            None => false,
        };
        let flag = match (flag, invert) {
            ("-L", true) => "-R",
            ("-R", true) => "-L",
            ("-U", true) => "-D",
            ("-D", true) => "-U",
            (other, _) => other,
        };
        let command = format!(
            "resize-pane -t {focused} {flag} {}",
            self.chords.resize_step
        );
        let _ = conn.send_forget(&command);
    }

    /// Release copy mode's pane plumbing without touching `self.modals.current`:
    /// clear the selection and painted cursor, drop the match list, and
    /// show the pane's live screen again. Without copy mode up there is
    /// nothing to release.
    pub(super) fn exit_copy_state(&mut self) {
        let Some(pane) = self.modals.copy_pane() else {
            return;
        };
        self.renderer.set_selection(None);
        self.renderer.set_copy_cursor(None);
        self.modals.scroll_matches.clear();
        self.modals.scroll_match_ix = 0;
        self.renderer.exit_scroll_mode(pane);
    }

    /// The pane's full history evicted `evicted` lines: move everything that
    /// holds a line number of it. `base` is the pane's first frozen line
    /// before the eviction, `usize::MAX` without one.
    pub(super) fn shift_copy_state(&mut self, pane: u32, base: usize, evicted: usize) {
        if let Some(TextDrag::Pending { pane: p, anchor }) = &mut self.text_drag {
            if *p == pane {
                anchor.0 = shift_line(anchor.0, base, evicted);
            }
        }
        if self.modals.copy_pane() == Some(pane) {
            self.modals.with_copy_state(|s| s.shift(evicted));
            // A match on an evicted line is gone with it.
            self.drop_copy_matches_before(evicted.min(base));
            for (line, _) in &mut self.modals.scroll_matches {
                *line = shift_line(*line, base, evicted);
            }
        }
    }

    /// The pane's history was cleared: copy mode drops what pointed into it
    /// and counts the rest from line 0, and a scrolled view returns to live.
    pub(super) fn drop_copy_history(&mut self, pane: u32) {
        // A press not yet dragged holds a line of that history too.
        if matches!(&self.text_drag, Some(TextDrag::Pending { pane: p, .. }) if *p == pane) {
            self.text_drag = None;
        }
        if self.modals.copy_pane() == Some(pane) {
            let dropped = self.modals.with_copy_state(|s| {
                let dropped = s.scrollback_len;
                s.drop_history();
                dropped
            });
            let dropped = dropped.unwrap_or(0);
            self.drop_copy_matches_before(dropped);
            for (line, _) in &mut self.modals.scroll_matches {
                *line -= dropped;
            }
            self.renderer.drop_frozen_history(pane);
        } else {
            // A wheel-scrolled view has nothing left to hold.
            self.renderer.exit_scroll_mode(pane);
        }
    }

    /// A replay rewrapped the pane's history: copy mode's positions follow
    /// their text. The selection, marks and matches are dropped when the
    /// replayed history is another one.
    pub(super) fn remap_copy_state(&mut self, pane: u32, reflow: &Reflow) {
        if self.modals.copy_pane() != Some(pane) {
            return;
        }
        let kept = self.modals.with_copy_state(|s| s.remap(reflow)) == Some(true);
        let current = self.modals.scroll_match_ix;
        let (mut ix, mut gone) = (0, 0);
        self.modals.scroll_matches.retain_mut(|at| {
            let new = reflow.position(at.0, at.1).filter(|_| kept);
            match new {
                Some(new) => *at = new,
                None if ix < current => gone += 1,
                None => {}
            }
            ix += 1;
            new.is_some()
        });
        let last = self.modals.scroll_matches.len().saturating_sub(1);
        self.modals.scroll_match_ix = (current - gone).min(last);
    }

    /// Remove the search matches above line `first`; the current match's
    /// index follows the list.
    fn drop_copy_matches_before(&mut self, first: usize) {
        let matches = &mut self.modals.scroll_matches;
        let gone = matches.partition_point(|&(line, _)| line < first);
        matches.drain(..gone);
        let last = matches.len().saturating_sub(1);
        self.modals.scroll_match_ix = self.modals.scroll_match_ix.saturating_sub(gone).min(last);
    }

    /// Repaint copy mode's cursor and selection after its lines moved. The
    /// view stays where it is.
    pub(super) fn sync_copy_view(&mut self, pane: u32) {
        if self.modals.copy_pane() != Some(pane) {
            return;
        }
        if let Some((line, col)) = self
            .modals
            .with_copy_state(|s| (s.cursor_absolute_line, s.cursor_col))
        {
            self.renderer.set_copy_cursor(Some((pane, line, col)));
        }
        let selection = self.modals.with_copy_state(|s| s.selection(pane));
        self.renderer.set_selection(selection.flatten());
    }

    /// Leave copy mode: show its pane's live screen.
    pub(super) fn leave_copy_mode(&mut self) {
        let open = matches!(self.modals.current, Modal::Copy(_));
        self.exit_copy_state();
        if open {
            self.modals.close();
            self.draw_status_row();
        }
    }

    /// The user's own action is about to focus `pane` (`None`: a pane not
    /// yet known): copy mode on any other pane ends first.
    pub(super) fn leave_copy_mode_for(&mut self, pane: Option<u32>) {
        if self.modals.copy_pane().is_some_and(|on| Some(on) != pane) {
            self.leave_copy_mode();
        }
    }

    /// prefix-[: enter copy mode on the focused pane. Every pane has
    /// something to roam — an empty-scrollback or alt-screen pane roams
    /// its visible screen — so there is no refusal anymore; the view
    /// stays at live and the cursor starts at the pane's host cursor.
    pub(super) fn enter_copy_mode(&mut self) {
        let Some(pane) = self.renderer.focused() else {
            return;
        };
        // Re-entering replaces the state; drop the previous mode's
        // pane plumbing first, and a wheel-scrolled view of this pane.
        self.leave_copy_mode();
        self.renderer.set_selection(None);
        self.renderer.exit_scroll_mode(pane);
        if !self.renderer.enter_copy_mode(pane) {
            return;
        }
        let Some(term) = self.renderer.pane_terminal(pane) else {
            return;
        };
        let grid = term.active_grid();
        let (cols, rows) = (grid.cols(), grid.rows());
        let mut state = CopyModeState::new();
        state.pane = pane;
        state.enter(
            term.cursor().col,
            term.cursor().row,
            cols,
            rows,
            grid.scrollback_len(),
        );
        state.live_rows = self.renderer.frozen_text(pane);
        self.open_modal(Modal::Copy(state));
        self.draw_status_row();
    }

    /// The text of absolute line `line` under copy mode.
    #[cfg(test)]
    pub(super) fn copy_line_text(&self, line: usize) -> String {
        self.copy_line_row(line).text()
    }

    /// Absolute line `line` under copy mode: scrollback lines read the
    /// grid (immutable history), screen lines the frozen entry snapshot.
    fn copy_line_row(&self, line: usize) -> RowText {
        let Modal::Copy(state) = &self.modals.current else {
            return RowText::default();
        };
        let grid_row = |grid_line: usize| Some(self.renderer.line_text(state.pane, grid_line));
        state.line_row(grid_row, line)
    }

    /// The search line's live prompt on the status row.
    fn flash_search_line(&mut self, query: &str) {
        self.chrome.flash(format!("search: {query}"));
        self.draw_status_row();
    }

    /// One key while copy mode is up, from either input path (a Key
    /// token or a plain byte): the functional keys land here, the
    /// character keys in [`Self::copy_mode_char`].
    pub(super) fn copy_mode_input(
        &mut self,
        _conn: &mut crate::mux::attach::conn::AttachConn,
        ev: &TermKeyEvent,
    ) {
        use par_term_emu_core::keyboard::modifiers::CTRL;
        if self.copy_search_key(ev) {
            return;
        }
        match (ev.key(), ev.modifiers) {
            (TermKey::Up, 0) => self.copy_motion(|s| s.move_up()),
            (TermKey::Down, 0) => self.copy_motion(|s| s.move_down()),
            (TermKey::Left, 0) => self.copy_motion(|s| s.move_left()),
            (TermKey::Right, 0) => self.copy_motion(|s| s.move_right()),
            (TermKey::PageUp, 0) => self.copy_motion(CopyModeState::page_up),
            (TermKey::PageDown, 0) => self.copy_motion(CopyModeState::page_down),
            (TermKey::Home, 0) => self.copy_motion(CopyModeState::move_to_line_start),
            (TermKey::End, 0) => self.copy_motion(CopyModeState::move_to_line_end),
            (TermKey::Escape, _) => self.copy_escape(),
            (TermKey::Char, m) if m & CTRL != 0 => match ev.codepoint {
                c if c == u32::from(b'd') => self.copy_motion(CopyModeState::half_page_down),
                c if c == u32::from(b'u') => self.copy_motion(CopyModeState::half_page_up),
                c if c == u32::from(b'f') => self.copy_motion(CopyModeState::page_down),
                c if c == u32::from(b'b') => self.copy_motion(CopyModeState::page_up),
                c if c == u32::from(b'v') => self.copy_visual(VisualMode::Block),
                _ => {}
            },
            (TermKey::Char, 0) => {
                if let Some(ch) = char::from_u32(ev.codepoint) {
                    self.copy_mode_char(ch);
                }
                return;
            }
            _ => {}
        }
        self.end_copy_count();
    }

    /// A count belongs to the command typed after it: once that command has
    /// run, whether or not it takes one, the count is gone.
    fn end_copy_count(&mut self) {
        self.modals.with_copy_state(|s| s.count = None);
    }

    /// The search line's Key-token path: Enter commits, Escape cancels,
    /// Backspace deletes, printable chars append. Returns whether the
    /// search line consumed the key.
    fn copy_search_key(&mut self, ev: &TermKeyEvent) -> bool {
        if !self
            .modals
            .with_copy_state(|s| s.is_searching)
            .unwrap_or(false)
        {
            return false;
        }
        match ev.key() {
            TermKey::Escape => {
                self.modals.with_copy_state(|s| s.cancel_search());
                self.chrome.flash("search cancelled".to_string());
                self.draw_status_row();
            }
            TermKey::Enter => self.commit_copy_search(),
            TermKey::Backspace => {
                self.modals.with_copy_state(|s| {
                    s.search_query.pop();
                });
                self.flash_search_line("");
            }
            TermKey::Char if ev.modifiers == 0 => {
                if let Some(ch) = char::from_u32(ev.codepoint) {
                    self.modals.with_copy_state(|s| s.search_query.push(ch));
                    let query = self
                        .modals
                        .with_copy_state(|s| s.search_query.clone())
                        .unwrap_or_default();
                    self.flash_search_line(&query);
                    self.draw_status_row();
                }
            }
            _ => {}
        }
        true
    }

    /// One plain byte while copy mode is up (the route_plain path).
    /// Every byte is consumed: nothing leaks into the pane.
    pub(super) fn copy_mode_byte(&mut self, byte: u8) {
        if matches!(self.modals.current, Modal::Copy(_)) {
            if self.copy_search_byte(byte) {
                return;
            }
            match byte {
                b'q' => self.leave_copy_mode(),
                // Ctrl+B/D/F/U/V as a host without the kitty keyboard
                // protocol sends them.
                0x02 => self.copy_motion(CopyModeState::page_up),
                0x04 => self.copy_motion(CopyModeState::half_page_down),
                0x06 => self.copy_motion(CopyModeState::page_down),
                0x15 => self.copy_motion(CopyModeState::half_page_up),
                0x16 => self.copy_visual(VisualMode::Block),
                b if b.is_ascii_graphic() => return self.copy_mode_char(b as char),
                _ => {}
            }
            self.end_copy_count();
        }
    }

    /// The search line's plain-byte path. Returns whether consumed.
    pub(super) fn copy_search_byte(&mut self, byte: u8) -> bool {
        if !self
            .modals
            .with_copy_state(|s| s.is_searching)
            .unwrap_or(false)
        {
            return false;
        }
        match byte {
            0x1b => {
                self.modals.with_copy_state(|s| s.cancel_search());
                self.chrome.flash("search cancelled".to_string());
                self.draw_status_row();
            }
            b'\r' | b'\n' => self.commit_copy_search(),
            0x7f => {
                self.modals.with_copy_state(|s| {
                    s.search_query.pop();
                });
                let query = self
                    .modals
                    .with_copy_state(|s| s.search_query.clone())
                    .unwrap_or_default();
                self.flash_search_line(&query);
                self.draw_status_row();
            }
            b if b.is_ascii_graphic() || b == b' ' => {
                self.modals
                    .with_copy_state(|s| s.search_query.push(b as char));
                let query = self
                    .modals
                    .with_copy_state(|s| s.search_query.clone())
                    .unwrap_or_default();
                self.flash_search_line(&query);
                self.draw_status_row();
            }
            b if b >= 0x80 => {
                if let Some(ch) = self.modals.text_utf8.push_printable(b) {
                    self.modals.with_copy_state(|s| s.search_query.push(ch));
                    let query = self
                        .modals
                        .with_copy_state(|s| s.search_query.clone())
                        .unwrap_or_default();
                    self.flash_search_line(&query);
                    self.draw_status_row();
                }
            }
            _ => {}
        }
        true
    }

    /// The pending two-key sequences first (`gg`, `m{a-z}`, `'{a-z}`),
    /// then the motion tables, the count prefix, and the remaining
    /// commands. Mirrors par-term's handler.
    fn copy_mode_char(&mut self, ch: char) {
        if !self.copy_mode_run(ch) {
            self.end_copy_count();
        }
    }

    /// Run `ch`; true while the count still waits for its command: after a
    /// digit, and after `g`, `m` or `'` until their second key.
    fn copy_mode_run(&mut self, ch: char) -> bool {
        if self.copy_mode_pending(ch) {
            return false;
        }
        if let Some(motion) = lookup(COPY_MOTIONS, ch) {
            self.copy_motion(motion);
            return false;
        }
        if let Some(motion) = lookup(COPY_LINE_MOTIONS, ch) {
            self.copy_line_motion(motion);
            return false;
        }
        if self.copy_mode_count(ch) {
            return ch.is_ascii_digit();
        }
        self.copy_mode_command(ch);
        self.modals
            .with_copy_state(|s| s.pending_g || s.pending_mark_set || s.pending_mark_goto)
            .unwrap_or(false)
    }

    /// The pending two-key sequences (`gg`, `m{a-z}`, `'{a-z}`): true
    /// when `ch` was consumed by one. Each pending flag clears whether
    /// or not `ch` completes its sequence.
    fn copy_mode_pending(&mut self, ch: char) -> bool {
        if self.modals.with_copy_state(|s| s.pending_mark_set) == Some(true) {
            self.modals.with_copy_state(|s| {
                s.pending_mark_set = false;
                if ch.is_ascii_lowercase() {
                    s.set_mark(ch);
                }
            });
            return true;
        }
        if self.modals.with_copy_state(|s| s.pending_mark_goto) == Some(true) {
            self.modals.with_copy_state(|s| s.pending_mark_goto = false);
            if ch.is_ascii_lowercase() {
                let jumped = self.modals.with_copy_state(|s| s.goto_mark(ch));
                if jumped == Some(true) {
                    self.after_copy_motion();
                }
            }
            return true;
        }
        if self.modals.with_copy_state(|s| s.pending_g) == Some(true) {
            self.modals.with_copy_state(|s| {
                s.pending_g = false;
            });
            if ch == 'g' {
                self.copy_motion(CopyModeState::goto_top);
            }
            return true;
        }
        false
    }

    /// The count prefix: digits push onto the count (`0` only when a
    /// count is already pending — bare `0` is move-to-line-start), and
    /// `G` consumes the count as a line number (no count: bottom).
    fn copy_mode_count(&mut self, ch: char) -> bool {
        match ch {
            '0' => {
                let counted = self.modals.with_copy_state(|s| s.count.is_some()) == Some(true);
                if counted {
                    self.modals.with_copy_state(|s| s.push_count_digit(0));
                } else {
                    self.copy_motion(CopyModeState::move_to_line_start);
                }
            }
            '1'..='9' => {
                if let Some(d) = ch.to_digit(10) {
                    self.modals.with_copy_state(|s| s.push_count_digit(d as u8));
                }
            }
            'G' => {
                let count = self.modals.with_copy_state(|s| s.count.take()).flatten();
                match count {
                    Some(n) => self.copy_motion(move |s: &mut CopyModeState| {
                        s.goto_line(n.saturating_sub(1));
                    }),
                    None => self.copy_motion(CopyModeState::goto_bottom),
                }
            }
            _ => return false,
        }
        true
    }

    /// Everything else the mode understands: visual toggles, yank,
    /// search, the mark sequences' entry points, the viewport jumps,
    /// and quit. Unrecognized characters are ignored.
    fn copy_mode_command(&mut self, ch: char) {
        match ch {
            'g' => {
                self.modals.with_copy_state(|s| s.pending_g = true);
            }
            'v' => self.copy_visual(VisualMode::Char),
            'V' => self.copy_visual(VisualMode::Line),
            'y' => self.yank_copy_selection(),
            '/' => self.begin_copy_search(true),
            '?' => self.begin_copy_search(false),
            'n' => self.copy_search_walk(false),
            'N' => self.copy_search_walk(true),
            'm' => {
                self.modals.with_copy_state(|s| s.pending_mark_set = true);
            }
            '\'' => {
                self.modals.with_copy_state(|s| s.pending_mark_goto = true);
            }
            'H' => self.copy_viewport_jump(0),
            'M' => self.copy_viewport_jump_mid(),
            'L' => self.copy_viewport_jump_bottom(),
            'q' => self.leave_copy_mode(),
            _ => {}
        }
    }

    /// H/M/L: jump to the viewport's top/middle/bottom line — vi's
    /// screen-relative jumps, the viewport follows.
    fn copy_viewport_jump(&mut self, offset_rows: usize) {
        let Some(pane) = self.modals.copy_pane() else {
            return;
        };
        let Some(top) = self.renderer.viewport_top_line(pane) else {
            return;
        };
        self.modals.with_copy_state(|s| {
            s.cursor_absolute_line = (top + offset_rows).min(s.max_line());
        });
        self.after_copy_motion();
    }

    /// M: the viewport's middle line.
    fn copy_viewport_jump_mid(&mut self) {
        let rows = self.modals.with_copy_state(|s| s.rows).unwrap_or(0);
        self.copy_viewport_jump(rows / 2);
    }

    /// L: the viewport's bottom line.
    fn copy_viewport_jump_bottom(&mut self) {
        let rows = self.modals.with_copy_state(|s| s.rows).unwrap_or(0);
        self.copy_viewport_jump(rows.saturating_sub(1));
    }

    /// One cursor-or-selection change that needs no line text.
    fn copy_motion(&mut self, motion: impl FnOnce(&mut CopyModeState)) {
        self.modals.with_copy_state(motion);
        self.after_copy_motion();
    }

    /// A motion over the cursor line's text (`^`, the word motions).
    fn copy_line_motion(&mut self, motion: impl FnOnce(&mut CopyModeState, &str)) {
        let line = self.modals.with_copy_state(|s| s.cursor_absolute_line);
        let text = self.copy_line_row(line.unwrap_or(0)).cell_string();
        self.modals.with_copy_state(|s| motion(s, &text));
        self.after_copy_motion();
    }

    /// Enter or leave a visual mode; the selection syncs in
    /// [`Self::after_copy_motion`].
    fn copy_visual(&mut self, mode: VisualMode) {
        self.modals.with_copy_state(|s| s.toggle_visual(mode));
        self.after_copy_motion();
    }

    /// Escape exits visual mode first, then copy mode (par-term's rule).
    fn copy_escape(&mut self) {
        let visual = self
            .modals
            .with_copy_state(|s| s.visual_mode != VisualMode::None)
            .unwrap_or(false);
        if visual {
            self.modals.with_copy_state(CopyModeState::clear_visual);
            self.after_copy_motion();
        } else {
            self.leave_copy_mode();
        }
    }

    /// Post-motion housekeeping: track a resize, sync the painted
    /// selection and cursor, follow the cursor with the viewport, and
    /// redraw the status row (the mode badge's position moved).
    pub(super) fn after_copy_motion(&mut self) {
        let Some(pane) = self.modals.copy_pane() else {
            return;
        };
        // A concurrent refit may have resized the pane; keep the state's
        // dimensions current so clamps stay exact.
        let history = self.renderer.history_len(pane);
        if let Some(term) = self.renderer.pane_terminal(pane) {
            let (cols, rows) = term.size();
            self.modals
                .with_copy_state(|s| s.update_dimensions(cols, rows, history));
        }
        let Some((line, col)) = self
            .modals
            .with_copy_state(|s| (s.cursor_absolute_line, s.cursor_col))
        else {
            return;
        };
        self.renderer.set_copy_cursor(Some((pane, line, col)));
        let selection = self.modals.with_copy_state(|s| s.selection(pane));
        let offset = self.renderer.scroll_offset_of(pane);
        let follow = self
            .modals
            .with_copy_state(|s| s.required_scroll_offset(offset, history));
        self.renderer.set_selection(selection.flatten());
        if let Some(new_offset) = follow.flatten() {
            let current = self.renderer.scroll_offset_of(pane) as isize;
            let delta = new_offset as isize - current;
            self.renderer.scroll_viewport(pane, delta);
        }
        self.draw_status_row();
    }

    /// y: yank the visual selection (or the cursor line when none is
    /// up) as an OSC 52 clipboard write; with `copy-mode-auto-exit` on,
    /// leave copy mode and flash the size; without, stay up with the
    /// visual cleared.
    fn yank_copy_selection(&mut self) {
        let Some((text, whole_lines)) = self.copy_yank_text() else {
            return;
        };
        // An empty OSC 52 payload clears the clipboard on some hosts.
        if !text.is_empty() {
            self.send_osc52(&text);
        }
        let lines = copied_lines(&text, whole_lines);
        let chars = text.chars().count();
        let auto_exit = self.modals.copy_mode_auto_exit;
        if auto_exit {
            self.leave_copy_mode();
        } else {
            self.modals.with_copy_state(CopyModeState::clear_visual);
            self.renderer.set_selection(None);
        }
        let msg = if lines > 1 {
            format!("{} lines yanked", lines)
        } else {
            format!("{} chars yanked", chars)
        };
        self.chrome.flash(msg);
        self.draw_status_row();
    }

    /// The yank payload: the highlighted selection, or the cursor line
    /// without one, read through the frozen-aware line accessor.
    fn copy_yank_text(&mut self) -> Option<(String, bool)> {
        let pane = self.modals.copy_pane()?;
        let selection = self.modals.with_copy_state(|s| {
            let line = s.cursor_absolute_line;
            s.selection(pane).unwrap_or(Selection::Lines {
                pane,
                a: line,
                b: line,
            })
        })?;
        Some((
            selection.text(|line| self.copy_line_row(line)),
            matches!(selection, Selection::Lines { .. }),
        ))
    }

    /// `/` and `?`: the search line rides the status row's flash; typed
    /// bytes append to the state's query until Enter or Escape.
    fn begin_copy_search(&mut self, forward: bool) {
        self.modals.with_copy_state(|s| {
            s.start_search(if forward {
                SearchDirection::Forward
            } else {
                SearchDirection::Backward
            })
        });
        let dir = self
            .modals
            .with_copy_state(|s| s.search_direction)
            .unwrap_or(SearchDirection::Forward);
        let prompt = match dir {
            SearchDirection::Backward => "? ",
            SearchDirection::Forward => ": ",
        };
        self.chrome.flash(format!("search{prompt}"));
        self.draw_status_row();
    }

    /// Enter on the search line: commit the query, collect the pane's
    /// matches once, and land the cursor on the first at-or-after the
    /// copy cursor.
    fn commit_copy_search(&mut self) {
        self.modals.with_copy_state(|s| s.is_searching = false);
        let query = self
            .modals
            .with_copy_state(|s| s.search_query.clone())
            .unwrap_or_default();
        if query.is_empty() {
            self.modals.with_copy_state(|s| s.cancel_search());
            self.chrome.flash("search cancelled".to_string());
            self.draw_status_row();
            return;
        }
        let matches = self.collect_copy_matches(&query);
        if matches.is_empty() {
            self.modals.scroll_matches.clear();
            self.modals.scroll_match_ix = 0;
            self.chrome.flash(format!("no matches: {query}"));
            self.draw_status_row();
            return;
        }
        self.modals.scroll_matches = matches;
        self.modals.scroll_match_ix = 0;
        self.copy_search_walk(false);
    }

    /// Every `(line, column)` where the query occurs (case-insensitive)
    /// across scrollback + the frozen screen.
    fn collect_copy_matches(&mut self, query: &str) -> Vec<(usize, usize)> {
        let total = self
            .modals
            .with_copy_state(|s| s.total_lines())
            .unwrap_or(0);
        let mut matches = Vec::new();
        for line in 0..total {
            let cols = self.copy_line_row(line).find_all(query);
            matches.extend(cols.into_iter().map(|col| (line, col)));
        }
        matches
    }

    /// n/N: walk the committed matches from the copy cursor.
    fn copy_search_walk(&mut self, reverse: bool) {
        let count = self.modals.scroll_matches.len();
        if count == 0 {
            let query = self
                .modals
                .with_copy_state(|s| s.search_query.clone())
                .unwrap_or_default();
            self.chrome.flash(if query.is_empty() {
                "no search".to_string()
            } else {
                format!("no matches: {query}")
            });
            self.draw_status_row();
            return;
        }
        let cursor = self
            .modals
            .with_copy_state(|s| (s.cursor_absolute_line, s.cursor_col))
            .unwrap_or((0, 0));
        let backward = self
            .modals
            .with_copy_state(|s| {
                let back = s.search_direction == SearchDirection::Backward;
                back != reverse
            })
            .unwrap_or(false);
        // The first match strictly after (or before) the cursor,
        // wrapping. partition_point counts the prefix the predicate
        // holds over — matches at-or-before (forward) / strictly-before
        // (backward) the cursor.
        let rank = self
            .modals
            .scroll_matches
            .partition_point(|&(line, col)| match backward {
                false => (line, col) <= cursor,
                true => (line, col) < cursor,
            });
        let next = if backward {
            if rank == 0 {
                count - 1
            } else {
                rank - 1
            }
        } else {
            if rank >= count {
                0
            } else {
                rank
            }
        };
        self.copy_search_jump(next);
    }

    /// Land the copy cursor on match `ix` and flash the position.
    fn copy_search_jump(&mut self, ix: usize) {
        let Some(&(line, col)) = self.modals.scroll_matches.get(ix) else {
            self.chrome.flash("no search".to_string());
            self.draw_status_row();
            return;
        };
        self.modals.with_copy_state(|s| {
            s.cursor_absolute_line = line;
            s.cursor_col = col.min(s.cols.saturating_sub(1));
        });
        self.modals.scroll_match_ix = ix;
        let count = self.modals.scroll_matches.len();
        let msg = format!("match {} of {}", ix + 1, count);
        self.chrome.flash(msg);
        self.after_copy_motion();
    }

    /// The mouse drag's release copy: the dragged span as an OSC 52
    /// write plus a "copied N lines" flash. Copy mode's y is
    /// [`Self::yank_copy_selection`]'s.
    pub(super) fn copy_selection(&mut self) {
        let Some(text) = self.renderer.selection_text() else {
            return;
        };
        // Never a line selection: that shape is copy mode's alone.
        let lines = copied_lines(&text, false);
        if !text.is_empty() {
            self.send_osc52(&text);
        }
        self.renderer.set_selection(None);
        self.chrome.flash(format!("copied {lines} lines"));
        self.draw_status_row();
    }

    /// `text` as an OSC 52 clipboard write — the host terminal's
    /// clipboard policy applies. The escape rides the frame's outbox
    /// with the notifications. What the panes still hold is older than this
    /// and must not replace it when the focus reaches them.
    pub(super) fn send_osc52(&mut self, text: &str) {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
        self.notify
            .outbox
            .extend_from_slice(format!("\x1b]52;c;{encoded}\x1b\\").as_bytes());
        self.renderer.forget_clipboards();
    }
}

/// How many lines a copied `text` holds: only a line selection ends its last
/// one with a newline.
fn copied_lines(text: &str, whole_lines: bool) -> usize {
    text.matches('\n').count() + usize::from(!whole_lines)
}
