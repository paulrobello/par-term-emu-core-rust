//! Plain-byte and key-event routing: the prefix scanner and its chord
//! table, the modal byte owners, and the forwarding path to the focused
//! pane.

use super::super::renderer::{pane_in_direction, PaneDir};
use super::super::{Modal, WindowSession};
use crate::mux::attach::input::InputParser;
use crate::mux::attach::text_input::{fold_fullwidth_ascii, Utf8Assembler, Utf8Step};
use crate::mux::attach::ManagementKey;
use crate::mux::config::{ChordKey, Chords};
use par_term_emu_core::keyboard::{modifiers, TermKey, TermKeyEvent};

/// Input routing's live state: the prefix chord machinery and the stdin
/// tokenizer. Session-level (not per pump call) because a paste or escape
/// sequence can span two stdin bursts, and the pump returns between them
/// every frame tick.
pub(in crate::mux::attach::render) struct InputRouteState {
    /// The reload chord: the key byte matched after the prefix, and the
    /// detach prefix itself — both live-rebindable by the reload.
    pub(in crate::mux::attach::render) prefix: u8,
    pub(in crate::mux::attach::render) reload_key: u8,
    /// The prefix chord is armed — sent, awaiting its second key. The
    /// status row shows the cue while it is up ([`WindowSession::arm_prefix`]
    /// repaints on every flip).
    pub(in crate::mux::attach::render) prefix_pending: bool,
    /// A non-ASCII character is arriving as the prefix chord's key (IME
    /// / CJK input): its remaining bytes are swallowed whole, never
    /// forwarded as a torn UTF-8 tail.
    pub(in crate::mux::attach::render) prefix_utf8: Option<Utf8Assembler>,
    /// The literal prefix byte to forward when the user types prefix
    /// prefix (rebindable, so it is state, not the C_B constant).
    pub(in crate::mux::attach::render) literal: u8,
    /// The stdin tokenizer.
    pub(in crate::mux::attach::render) parser: InputParser,
    /// The paste whose first chunk reached a pane and whose last has not.
    pub(in crate::mux::attach::render) open_paste: Option<OpenPaste>,
}

/// Where the rest of a chunked paste goes and what closes it, fixed by its
/// first chunk so a focus, popup or mode change cannot move either.
pub(in crate::mux::attach::render) struct OpenPaste {
    pane: String,
    end: Vec<u8>,
}

impl InputRouteState {
    /// The chords start at the canonical defaults (ARC-131: one source,
    /// `Chords::with_defaults`); the launch config overrides them.
    pub(in crate::mux::attach::render) fn from_chords(chords: &Chords) -> Self {
        Self {
            prefix: chords.prefix,
            reload_key: chords.reload,
            prefix_pending: false,
            prefix_utf8: None,
            literal: chords.prefix,
            parser: InputParser::default(),
            open_paste: None,
        }
    }
}

/// The status flash for a prefix chord typed as a non-ASCII character:
/// chords are ASCII bytes, so an IME left in a non-Latin mode can only
/// ever miss them.
pub(in crate::mux::attach::render) fn non_ascii_chord_hint(ch: char) -> String {
    format!("prefix {ch}: chords are ASCII keys (switch the input method to ASCII)")
}

/// What the byte after the prefix means — the pure result of
/// [`ChordRouter::prefix_chord`](super::super::chord_router::ChordRouter),
/// which `route_plain` applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::mux::attach::render) enum PrefixChord {
    /// The configurable reload chord.
    Reload,
    /// A configurable management chord.
    Management(ManagementKey),
    /// The sticky resize mode's entry key.
    Resize,
    /// The bindings overlay.
    Help,
    /// The window picker.
    Picker,
    /// `d`: detach.
    Detach,
    /// `[`: vi copy mode on the focused pane.
    CopyMode,
    /// `e`: the scrollback in $VISUAL/$EDITOR (copy mode's old `e`;
    /// the vi table owns that letter now).
    EditScrollback,
    /// `n`/`p`/`(`/`)`/`o`: the window, session, and pane switches.
    Switch,
    /// The literal prefix key: send it through.
    Literal,
    /// Anything else: consumed.
    Unbound,
}

/// The bytes a key sends without any keyboard protocol, for the keys a
/// dialog takes as bytes. An empty run is a key a dialog consumes (an Alt
/// chord, a Ctrl chord with no control byte); `None` is a functional key
/// that keeps its key handler.
fn plain_key_bytes(ev: &TermKeyEvent) -> Option<Vec<u8>> {
    let plain = matches!(ev.modifiers, 0 | modifiers::SHIFT);
    Some(match ev.key() {
        TermKey::Char => match super::super::legacy_byte(ev) {
            Some(byte) => vec![byte],
            None => char::from_u32(ev.codepoint)
                .filter(|ch| plain && !ch.is_ascii())
                .map(|ch| ch.to_string().into_bytes())
                .unwrap_or_default(),
        },
        TermKey::Escape => vec![0x1b],
        TermKey::Backspace => vec![0x7f],
        TermKey::Enter if plain => vec![b'\r'],
        TermKey::Tab if ev.modifiers == 0 => vec![b'\t'],
        TermKey::Enter | TermKey::Tab => Vec::new(),
        _ => return None,
    })
}

impl WindowSession {
    /// A run of plain bytes through the prefix scanner; non-prefix bytes
    /// forward to the focused pane verbatim (the host already encoded
    /// them). Returns true on detach.
    pub(in crate::mux::attach::render) fn route_plain(
        &mut self,
        bytes: &[u8],
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> bool {
        // A dropped sequence arrives as an empty run, which must not close
        // resize mode.
        if bytes.is_empty() {
            return false;
        }
        // The copy-mode search line owns the bytes while it is up —
        // before every other router (the pane must see nothing of the
        // query).
        if self.modals.copy_search_line_up() {
            for (at, &byte) in bytes.iter().enumerate() {
                self.copy_search_byte(byte);
                if !self.modals.copy_search_line_up() {
                    return self.route_rest(&bytes[at..], conn);
                }
            }
            return false;
        }
        if let Some(used) = self.feed_modal_run(bytes, conn) {
            return self.route_rest(&bytes[used - 1..], conn);
        }
        let mut to_send: Vec<u8> = Vec::with_capacity(bytes.len());
        for (at, &raw) in bytes.iter().enumerate() {
            let mut byte = raw;
            // A non-ASCII chord key (IME / CJK input): the prefix stays
            // armed while the character's bytes arrive, then a fullwidth
            // form folds to its ASCII chord byte and anything else is
            // consumed with a hint. No byte of it reaches the pane.
            if let Some(mut utf8) = self.chords.input_route.prefix_utf8.take() {
                match utf8.push(raw) {
                    Utf8Step::Pending => {
                        self.chords.input_route.prefix_utf8 = Some(utf8);
                        continue;
                    }
                    Utf8Step::Char(ch) => match fold_fullwidth_ascii(ch) {
                        Some(folded) => byte = folded,
                        None => {
                            self.arm_prefix(false);
                            self.chrome.flash(non_ascii_chord_hint(ch));
                            self.draw_status_row();
                            continue;
                        }
                    },
                    Utf8Step::Invalid => {
                        self.arm_prefix(false);
                        if raw >= 0x80 {
                            continue;
                        }
                    }
                }
            } else if self.chords.input_route.prefix_pending && raw >= 0x80 {
                let mut utf8 = Utf8Assembler::default();
                if utf8.push(raw) == Utf8Step::Pending {
                    self.chords.input_route.prefix_utf8 = Some(utf8);
                } else {
                    self.arm_prefix(false);
                }
                continue;
            }
            if self.chords.input_route.prefix_pending {
                self.arm_prefix(false);
                // What was typed before the chord goes out before it acts.
                self.forward_run(conn, &to_send);
                to_send.clear();
                match self.chords.prefix_chord(byte) {
                    PrefixChord::Reload => self.reload_config(conn),
                    PrefixChord::Management(key) => {
                        if matches!(
                            key,
                            ManagementKey::SplitRight
                                | ManagementKey::SplitDown
                                | ManagementKey::KillPane
                                | ManagementKey::BreakPane
                                | ManagementKey::JoinPane
                                | ManagementKey::NewWindow
                                | ManagementKey::WorkspaceNext
                                | ManagementKey::WorkspacePrev
                                | ManagementKey::NotifyJump
                        ) {
                            self.leave_copy_mode_for(None);
                        }
                        self.navigation(|s| s.management_chord(key, conn));
                    }
                    PrefixChord::Resize => self.enter_resize(),
                    PrefixChord::Help => self.enter_help(),
                    PrefixChord::Picker => self.enter_picker(conn),
                    PrefixChord::Detach => return true,
                    PrefixChord::CopyMode => {
                        // prefix [ — vi copy mode on the focused pane:
                        // every pane enters (an empty-scrollback or
                        // alt-screen pane roams its visible screen);
                        // the key is consumed either way.
                        self.enter_copy_mode();
                    }
                    PrefixChord::EditScrollback => {
                        // prefix e — the scrollback in $VISUAL/$EDITOR
                        // (formerly copy mode's `e`; the motion table
                        // owns that letter now).
                        self.edit_scrollback(conn);
                    }
                    PrefixChord::Switch => self.navigation(|s| s.prefix_switch(byte, conn)),
                    PrefixChord::Literal => to_send.push(byte),
                    PrefixChord::Unbound => {
                        if self.modals.popup_for_key(byte).is_some() {
                            self.open_popup(conn, byte);
                            // The popup owns the rest of the run.
                            let rest = &bytes[at + 1..];
                            return !rest.is_empty() && self.popup_route_plain(conn, rest);
                        }
                    }
                }
                // The rest of the run waits for where the chord lands.
                if self.input_held() {
                    self.hold_rest(&bytes[at + 1..]);
                    return false;
                }
                // A dialog the chord opened takes the rest of the run.
                if !matches!(self.modals.current, Modal::None | Modal::Copy(_)) {
                    self.forward_run(conn, &to_send);
                    return self.route_plain(&bytes[at + 1..], conn);
                }
            } else if byte == self.chords.input_route.prefix {
                self.arm_prefix(true);
            } else if matches!(self.modals.current, Modal::Copy(_)) {
                // Copy mode's plain keys: q exits, everything graphic
                // reaches the vi table (the mode owns the keys — nothing
                // leaks into the pane).
                self.copy_mode_byte(byte);
            } else {
                to_send.push(byte);
            }
        }
        self.forward_run(conn, &to_send);
        false
    }

    /// Route what a run holds after the byte that closed a modal or a
    /// popup (`from[0]`) by the state now in force, or hold it behind the
    /// navigation that byte started. The LF of a CR LF belongs to its CR.
    /// Returns true on detach.
    pub(in crate::mux::attach::render) fn route_rest(
        &mut self,
        from: &[u8],
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> bool {
        let rest = match from {
            [b'\r', b'\n', rest @ ..] => rest,
            [_, rest @ ..] => rest,
            [] => return false,
        };
        // A detach chosen in a menu or the palette ends it here.
        if self.detach_requested {
            return false;
        }
        if self.input_held() {
            self.hold_rest(rest);
            return false;
        }
        if rest.is_empty() {
            false
        } else if self.modals.popup_active() {
            self.popup_route_plain(conn, rest)
        } else {
            self.route_plain(rest, conn)
        }
    }

    /// Forward a routed run to the focused pane. Typing snaps the pane's
    /// client scroll back to live.
    fn forward_run(&mut self, conn: &mut crate::mux::attach::conn::AttachConn, to_send: &[u8]) {
        if !to_send.is_empty() {
            if let Some(id) = self.renderer.focused() {
                self.renderer.snap_to_live(id);
            }
            self.forward_keys(conn, self.focused_pane(), to_send);
            self.note_typed_input();
        }
    }

    /// Typed input reached the focused pane: if its cached roster state
    /// reads `question`, this is the operator answering it in the pane —
    /// record the display-only answered badge (the agent's next report
    /// ends it) and repaint the panel and the strip dots so the "you are
    /// wanted" signal drops at once.
    fn note_typed_input(&mut self) {
        let Some(pane) = self.renderer.focused() else {
            return;
        };
        if self.status.mark_answered(pane) {
            self.rebuild_agent_section();
            self.draw_strips();
            self.draw_status_row();
        }
    }

    /// Flip the prefix-armed state and repaint the status row on a
    /// change: the row's `prefix` cue is the indication the chord is
    /// up (tmux's status-line prefix indication).
    pub(in crate::mux::attach::render) fn arm_prefix(&mut self, on: bool) {
        if !on {
            self.chords.input_route.prefix_utf8 = None;
        }
        if self.chords.input_route.prefix_pending == on {
            return;
        }
        self.chords.input_route.prefix_pending = on;
        self.draw_status_row();
    }

    /// Forward input bytes to `pane` without waiting for the daemon. Bytes
    /// the backpressure bound refused wait in `stdin_backlog`; while any
    /// are parked, new bytes queue behind them so the pane sees the typed
    /// order.
    pub(in crate::mux::attach::render) fn forward_keys(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        pane: String,
        bytes: &[u8],
    ) {
        if self.stdin_backlog.is_empty() {
            let tail = crate::mux::attach::forward_keys(conn, &pane, bytes);
            if !tail.is_empty() {
                self.stdin_backlog.push_back((pane, tail.to_vec()));
            }
        } else {
            self.stdin_backlog.push_back((pane, bytes.to_vec()));
        }
    }

    /// Pump step 3's head: retry the parked bytes in order, stopping at the
    /// first entry the bound refuses again.
    pub(in crate::mux::attach::render) fn flush_stdin_backlog(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) {
        while let Some((pane, bytes)) = self.stdin_backlog.pop_front() {
            let tail = crate::mux::attach::forward_keys(conn, &pane, &bytes);
            if !tail.is_empty() {
                let tail = tail.to_vec();
                self.stdin_backlog.push_front((pane, tail));
                return;
            }
        }
    }

    /// A bracketed-paste body. It never meets the prefix scan or the
    /// chord table: a pending prefix is cancelled (tmux's rule), and the
    /// body forwards to the focused pane — re-framed with the pane's own
    /// `ESC[200~`/`ESC[201~` when its emulator tracks DECSET 2004, after
    /// stripping any embedded terminator. A modal that owns the keyboard
    /// (the rename prompt, a menu, help, the picker) receives the body as
    /// typed text instead; the scroll viewport consumes it. `last` closes
    /// the frame.
    pub(in crate::mux::attach::render) fn route_paste(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        body: &[u8],
        last: bool,
    ) {
        self.arm_prefix(false);
        // The search line is a text line. Its ASCII controls are dropped, so
        // a line end in the paste neither commits nor cancels.
        if self.modals.copy_search_line_up() {
            for &byte in body.iter().filter(|byte| !byte.is_ascii_control()) {
                self.copy_search_byte(byte);
            }
            return;
        }
        if body.is_empty()
            || self.feed_modal_run(body, conn).is_some()
            || matches!(self.modals.current, Modal::Copy(_))
        {
            return;
        }
        let Some(id) = self.renderer.focused() else {
            return;
        };
        let (start, end) = self
            .renderer
            .pane_terminal(id)
            .map(|term| {
                (
                    term.bracketed_paste_start().to_vec(),
                    term.bracketed_paste_end().to_vec(),
                )
            })
            .unwrap_or_default();
        self.renderer.snap_to_live(id);
        self.open_paste(conn, self.focused_pane(), &start, end, body, last);
        self.note_typed_input();
    }

    /// The first chunk of a paste bound for `pane`.
    pub(in crate::mux::attach::render) fn open_paste(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        pane: String,
        start: &[u8],
        end: Vec<u8>,
        body: &[u8],
        last: bool,
    ) {
        let mut bytes = start.to_vec();
        bytes.extend(crate::mux::attach::input::strip_paste_end(body));
        self.chords.input_route.open_paste = Some(OpenPaste { pane, end });
        self.send_paste_chunk(conn, bytes, last);
    }

    /// A later chunk of the open paste. False when none is open.
    pub(in crate::mux::attach::render) fn continue_paste(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        body: &[u8],
        last: bool,
    ) -> bool {
        if self.chords.input_route.open_paste.is_none() {
            return false;
        }
        self.arm_prefix(false);
        let bytes = crate::mux::attach::input::strip_paste_end(body);
        self.send_paste_chunk(conn, bytes, last);
        true
    }

    fn send_paste_chunk(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        mut bytes: Vec<u8>,
        last: bool,
    ) {
        let Some(open) = self.chords.input_route.open_paste.take() else {
            return;
        };
        if last {
            bytes.extend_from_slice(&open.end);
        }
        let pane = open.pane.clone();
        if !last {
            self.chords.input_route.open_paste = Some(open);
        }
        if !bytes.is_empty() {
            self.forward_keys(conn, pane, &bytes);
        }
    }

    /// Hand a plain run to the modal that owns the keyboard, if one is
    /// up: the prompt, the menu, help, and the picker each eat bytes
    /// until one closes them; resize mode exits on the first character and
    /// consumes it (its arrows arrive as Key tokens, not bytes). The scroll viewport is
    /// not a run owner (see [`Modal`]'s precedence note). Returns how many
    /// bytes the owner read, or `None` when no modal owns the run.
    fn feed_modal_run(
        &mut self,
        bytes: &[u8],
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) -> Option<usize> {
        // The handler is fixed for the run: a byte that closes this modal
        // ends the run.
        let byte_handler: fn(&mut Self, &mut crate::mux::attach::conn::AttachConn, u8) -> bool =
            match &self.modals.current {
                Modal::None | Modal::Copy(_) => return None,
                // The key that leaves the mode is a whole character.
                Modal::Resize => {
                    self.modals.close();
                    let tail = bytes[1..]
                        .iter()
                        .take_while(|&&b| bytes[0] >= 0xc0 && b & 0xc0 == 0x80)
                        .count();
                    return Some(1 + tail);
                }
                Modal::Prompt(_) => |s, conn, byte| s.prompt_byte(conn, byte),
                Modal::Menu(_) => |s, conn, byte| s.menu_byte(conn, byte),
                Modal::Help(_) => |s, _, byte| s.help_byte(byte),
                Modal::Settings(_) => |s, conn, byte| s.settings_byte(conn, byte),
                Modal::Layouts(_) => |s, conn, byte| s.layouts_byte(conn, byte),
                Modal::Palette(_) => |s, conn, byte| s.palette_byte(conn, byte),
                Modal::Picker(_) => |s, conn, byte| s.picker_byte(conn, byte),
            };
        for (at, &byte) in bytes.iter().enumerate() {
            // A commit that navigates ends the run too.
            if !byte_handler(self, conn, byte) || self.input_held() {
                return Some(at + 1);
            }
        }
        Some(bytes.len())
    }

    /// One functional key (arrows, function keys, modified keys). The
    /// precedence differs from `route_plain`'s: a pending prefix comes
    /// first (the arrows navigate panes directionally, shift+arrows swap
    /// with the neighbor; anything else is unbound — consumed either
    /// way). Under a dialog a key with a plain spelling takes the byte
    /// path ([`plain_key_bytes`]) and a functional key the dialog's key
    /// handler; otherwise the key is re-encoded against the focused
    /// pane's input modes and forwarded.
    pub(in crate::mux::attach::render) fn route_key(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        ev: &TermKeyEvent,
    ) {
        if self.chords.input_route.prefix_pending {
            self.arm_prefix(false);
            // An Alt+printable-ASCII key is an Alt chord: bound runs, unbound
            // is consumed (tmux drops it too) rather than reaching the arrows.
            if ev.modifiers & par_term_emu_core::keyboard::modifiers::ALT != 0
                && ev.key() == par_term_emu_core::keyboard::TermKey::Char
            {
                if let Some(byte) = u8::try_from(ev.codepoint).ok().filter(u8::is_ascii_graphic) {
                    if let Some(key) = self.chords.management_key(ChordKey {
                        key: byte,
                        alt: true,
                    }) {
                        self.navigation(|s| s.management_chord(key, conn));
                    }
                    return;
                }
                if let Some(ch) = char::from_u32(ev.codepoint) {
                    self.chrome.flash(non_ascii_chord_hint(ch));
                    self.draw_status_row();
                }
                return;
            }
            self.navigation(|s| s.prefix_pane_arrow(conn, ev));
            return;
        }
        // A dialog has one table per key, the byte handlers': a key a host
        // sends in CSI u or CSI 27 form takes the plain key's path. Resize
        // mode leaves on any key, and copy mode knows Escape as a key.
        if !matches!(self.modals.current, Modal::None | Modal::Resize)
            && !(matches!(self.modals.current, Modal::Copy(_)) && ev.key() == TermKey::Escape)
        {
            if let Some(bytes) = plain_key_bytes(ev) {
                // Never the prefix (`route_stdin_bytes` took that), so
                // there is no detach to hand on.
                self.route_plain(&bytes, conn);
                return;
            }
        }
        match &self.modals.current {
            Modal::Copy(_) => return self.copy_mode_input(conn, ev),
            // Every key the prompt knows has a plain spelling.
            Modal::Prompt(_) => return,
            Modal::Menu(_) => return self.menu_key(ev),
            Modal::Help(_) => return self.help_key(ev),
            Modal::Settings(_) => return self.settings_key(ev, conn),
            Modal::Layouts(_) => return self.layouts_key(ev),
            Modal::Palette(_) => return self.palette_key(ev),
            Modal::Picker(_) => return self.picker_key(ev),
            Modal::Resize => return self.resize_key(conn, ev),
            Modal::None => {}
        }
        let focused = self.focused_pane();
        let bytes = self
            .renderer
            .focused()
            .and_then(|id| self.renderer.pane_terminal(id))
            .map(|term| par_term_emu_core::keyboard::encode_key(ev, term))
            .unwrap_or_default();
        if !bytes.is_empty() && !focused.is_empty() {
            self.forward_keys(conn, focused, &bytes);
            self.note_typed_input();
        }
    }

    /// The prefix commands that move the view through the daemon's tree:
    /// `o` cycles panes of the window, `n`/`p` next/prev window, `(`/`)`
    /// prev/next session — every switch is select-then-refresh, the
    /// daemon-side select + resync passthrough dispatches, with the
    /// renderer re-laid in place and new panes seeded from replays.
    pub(in crate::mux::attach::render) fn prefix_switch(
        &mut self,
        key: u8,
        conn: &mut crate::mux::attach::conn::AttachConn,
    ) {
        if matches!(key, b'o' | b'n' | b'p' | b'(' | b')') {
            self.leave_copy_mode_for(None);
        }
        match key {
            b'o' => self.cycle_pane(conn),
            b'n' => self.switch_window(conn, 1),
            b'p' => self.switch_window(conn, -1),
            b'(' => self.switch_session(conn, -1),
            b')' => self.switch_session(conn, 1),
            _ => {}
        }
    }

    /// prefix + arrow: select the nearest pane in the arrow's direction
    /// (tmux's directional pane navigation). While zoomed the geometry
    /// is the cached daemon layout, so the arrow can leave the zoom the
    /// way tmux's does — unzoom, then land on the neighbor. A fixed
    /// binding (no config key): the management chords are byte-matched,
    /// and arrows arrive as key events.
    pub(in crate::mux::attach::render) fn prefix_pane_arrow(
        &mut self,
        conn: &mut crate::mux::attach::conn::AttachConn,
        ev: &TermKeyEvent,
    ) {
        use par_term_emu_core::keyboard::TermKey;
        // Shift+arrow: swap with the pane in that direction. tmux's
        // swap-pane keeps focus following the pane's content, so no
        // re-select is needed — the %layout-change broadcast re-seeds the
        // view with the focused pane in the new cell. The shift bit is
        // matched loosely (a terminal may co-report other modifiers), and
        // both outcomes flash on the status row so a no-op at an edge is
        // never silent (the manual-pass report: the chord felt dead).
        if ev.modifiers & par_term_emu_core::keyboard::modifiers::SHIFT != 0 {
            let dir = match ev.key() {
                TermKey::Up => PaneDir::Up,
                TermKey::Down => PaneDir::Down,
                TermKey::Left => PaneDir::Left,
                TermKey::Right => PaneDir::Right,
                _ => return,
            };
            let Some(focused_id) = self.renderer.focused() else {
                return;
            };
            let tree = self.tree_layout();
            let Some(next) = pane_in_direction(&tree, focused_id, dir) else {
                self.chrome.flash("no pane in that direction".to_string());
                self.draw_status_row();
                return;
            };
            // Owed, so a second press is computed from the order this leaves.
            if self
                .send_then_tracking(
                    conn,
                    &format!("swap-pane -s %{focused_id} -t %{next}"),
                    |_, _, _| {},
                )
                .is_none()
            {
                return;
            }
            self.chrome
                .flash(format!("swapped %{focused_id} with %{next}"));
            self.draw_status_row();
            return;
        }
        if ev.modifiers != 0 {
            return;
        }
        let dir = match ev.key() {
            TermKey::Up => PaneDir::Up,
            TermKey::Down => PaneDir::Down,
            TermKey::Left => PaneDir::Left,
            TermKey::Right => PaneDir::Right,
            _ => return,
        };
        let Some(focused) = self.renderer.focused() else {
            return;
        };
        // The full tree geometry: while zoomed, the renderer only holds
        // the zoomed pane's expanded rect.
        let tree = self.tree_layout();
        let Some(next) = pane_in_direction(&tree, focused, dir) else {
            return;
        };
        // The daemon unzooms on the select of a different pane; the
        // broadcast re-seeds the view.
        self.leave_copy_mode_for(Some(next));
        self.select_neighbor(conn, next);
    }
}
