//! The Phase B render-mode input router: parse the host's raw stdin byte
//! stream, then re-encode and route every token through the focused pane's
//! tracked input state.
//!
//! Why a hand-rolled parser: crossterm's event parser is `pub(crate)`, and
//! its blocking reader thread would race the client's own [`super::Stdin`]
//! pump (two readers on one tty). This parser consumes the same byte
//! stream the [`super::Stdin`] thread already delivers, incrementally — a
//! sequence split across two reads is held pending until complete.
//!
//! Tokens:
//!
//! - plain byte runs (typed text, control bytes) — forwarded verbatim,
//!   after the prefix scan, because the host already encoded them;
//! - escape-sequence keys — decoded to a [`TermKeyEvent`] and RE-ENCODED
//!   against the focused pane's terminal (`par_term_emu_core::keyboard::encode_key`
//!   honors the pane's DECCKM application-cursor mode and kitty keyboard
//!   flags tracked from the replay + `%output` stream), so a pane running
//!   vim gets `ESC O A` while a plain shell gets `ESC [ A`;
//! - SGR mouse reports — routed by the render session ([`super::render`]):
//!   clicks focus the pane under the pointer, and events are forwarded
//!   pane-relative when that pane owns mouse tracking.
//!
//! Kitty keyboard protocol forwarding is out of scope for this card: the
//! re-encoder emits the legacy/kitty-level-1 forms `encode_key` produces
//! and never negotiates flags on the pane's behalf. Full forwarding is a
//! later Phase B card (documented in docs/MUX.md).
//!
//! Bracketed paste (`ESC[200~` … `ESC[201~`, which a host left in DECSET
//! 2004 mode by an earlier app sends around every paste) is emitted as one
//! [`Token::Paste`]: the body passes through verbatim — embedded prefix
//! bytes and partial escape fragments included — because it is text the
//! user meant to insert, not keystrokes to decode. The markers are
//! consumed here; the router re-frames the body for a pane that asked for
//! bracketed paste.

use par_term_emu_core::keyboard::{modifiers, TermKey, TermKeyEvent};
use par_term_emu_core::terminal::Terminal;

/// One parsed unit of host stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// A run of plain bytes (no escape sequences): text and control bytes
    /// the host terminal already encoded. Forwarded verbatim behind the
    /// prefix scan.
    Bytes(Vec<u8>),
    /// A decoded escape-sequence key press — re-encoded against the
    /// focused pane's input modes before forwarding.
    Key(TermKeyEvent),
    /// An SGR mouse report from the host (`CSI < cb ; col ; row M/m`),
    /// coordinates 1-based exactly as on the wire, `cb` the raw SGR button
    /// code (motion bit 32, wheel 64/65, modifiers above bit 2).
    Mouse(SgrMouse),
    /// A bracketed-paste body: forwarded to the focused pane opaque, never
    /// scanned for chords. The `ESC[200~`/`ESC[201~` markers are not part
    /// of it. A paste longer than the hold cap arrives as several of these,
    /// cut at any byte: `first` opens it, `last` closes it (and may then be
    /// empty).
    Paste {
        body: Vec<u8>,
        first: bool,
        last: bool,
    },
    /// A drop-target report from the host (`CSI ? 2032 ; col ; row n`,
    /// the DECSET 2032 the render client enables on entry): a file
    /// dropped onto the window at the 1-based pane-grid cell. A state
    /// change like [`Token::Mouse`], not detached host telemetry: it
    /// stays in token order, so the path the host types right after it
    /// forwards to the focus THIS report set.
    Drop { col: u16, row: u16 },
    /// The host's focus report (`CSI I`, `CSI O`), asked for with DECSET
    /// 1004: `true` when its window gained focus. No key, so it disarms
    /// nothing.
    Focus(bool),
}

/// An SGR mouse report as the host terminal sent it (1-based coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SgrMouse {
    /// The raw SGR button code.
    pub cb: u8,
    /// 1-based column.
    pub col: u16,
    /// 1-based row.
    pub row: u16,
    /// `true` for a release report (`m`), `false` for press/motion (`M`).
    pub release: bool,
}

impl SgrMouse {
    /// Wheel-up report (button code 64)?
    pub fn is_wheel_up(&self) -> bool {
        self.cb & !0x3 & 0x40 != 0 && self.cb & 0x3 == 0
    }

    /// Wheel-down report (button code 65)?
    pub fn is_wheel_down(&self) -> bool {
        self.cb & !0x3 & 0x40 != 0 && self.cb & 0x3 == 1
    }

    /// A motion/drag report (motion bit set, not a wheel report)?
    pub fn is_motion(&self) -> bool {
        self.cb & 32 != 0 && !self.is_wheel_up() && !self.is_wheel_down()
    }

    /// For a motion report, the button held during the motion (0 left,
    /// 1 middle, 2 right); `None` for a no-button hover report (the low
    /// bits read 3) and for every non-motion report.
    pub fn motion_button(&self) -> Option<u8> {
        if !self.is_motion() {
            return None;
        }
        match self.cb & 0x3 {
            3 => None,
            button => Some(button),
        }
    }

    /// A button PRESS — not release, motion, or wheel: the one report
    /// every tracking mode (X10 included) accepts.
    pub fn is_press(&self) -> bool {
        !self.release && !self.is_motion() && !self.is_wheel_up() && !self.is_wheel_down()
    }

    /// The pressed-button index (0 left, 1 middle, 2 right); the low two
    /// bits of the button code.
    #[cfg(test)]
    pub fn button(&self) -> u8 {
        self.cb & 0x3
    }

    /// A right-button PRESS (not release/motion/wheel): the context
    /// menus' trigger. Ghostty spells it `ESC[<2;col;rowM` — button 2,
    /// no motion bit, `M` terminator.
    pub fn is_right_press(&self) -> bool {
        !self.release && !self.is_motion() && self.cb & !0x3 & 0x40 == 0 && self.cb & 0x3 == 2
    }

    /// A left-button PRESS (not release/motion/wheel): the text
    /// selection's trigger, the same button every terminal selects with.
    pub fn is_left_press(&self) -> bool {
        !self.release && !self.is_motion() && self.cb & !0x3 & 0x40 == 0 && self.cb & 0x3 == 0
    }

    /// The shift modifier rode the report (cb bit 2): the terminal's
    /// "bypass the application" escape hatch, the one tmux's own mouse
    /// selection is gated behind.
    pub fn shift(&self) -> bool {
        self.cb & 0x4 != 0
    }

    /// Re-encode as a pane-relative report in the dialect the pane
    /// negotiated: coordinates rebased to the pane's own 0-based origin,
    /// then emitted SGR (1006) or classic `ESC[M`/urxvt per the pane
    /// terminal's tracked encoding. A pane that enabled only 1000 — its
    /// terminfo lacked the SGR caps; htop under iTerm.app's bundled
    /// terminfo is the manual-pass case — must be answered in classic:
    /// an SGR report it never asked for is misparsed as keystrokes (the
    /// htop header click that opened the sort dialog instead of
    /// sorting). The core's encoder owns the dialects; classic clamps
    /// coordinates at 223 the way a real terminal does.
    pub fn reencode(
        &self,
        encoding: par_term_emu_core::mouse::MouseEncoding,
        rel_col: u16,
        rel_row: u16,
    ) -> Vec<u8> {
        let event = par_term_emu_core::mouse::MouseEvent::new(
            self.cb,
            rel_col as usize,
            rel_row as usize,
            !self.release,
            0,
        );
        event.encode(par_term_emu_core::mouse::MouseMode::AnyEvent, encoding)
    }
}

/// The bracketed-paste terminator the opaque body scan hunts for.
const PASTE_END: &[u8] = b"\x1b[201~";
/// A paste opened by `ESC[200~` stops holding its body after this many
/// bytes: the held bytes stream out as a `Token::Paste` chunk and the
/// parser stays in paste mode until the terminator, so memory stays bounded
/// and no byte of a huge clipboard reaches the chord scanner.
const PASTE_HELD_CAP: usize = 1 << 20;

/// The longest CSI held while its final byte is still to come.
const CSI_HELD_CAP: usize = 64;

/// Incremental stdin tokenizer: feed raw bytes, take complete tokens. A
/// partial escape sequence at the end of a burst stays pending until the
/// next feed completes it; a lone ESC (no following byte this burst) is
/// emitted as the Escape key at once — the classic interactivity trade,
/// and what xterm does with no timeout configured. The same trade applies
/// to a paste whose `ESC[200~` opener arrives as its own lone-ESC burst.
#[derive(Default)]
pub struct InputParser {
    pending: Vec<u8>,
    /// Inside a bracketed paste: everything until `PASTE_END` is opaque.
    paste: bool,
    /// Part of the open paste was already emitted.
    paste_flushed: bool,
    /// Host terminal reports consumed from the stream (never forwarded to
    /// a pane), drained by [`Self::take_host_reports`].
    host_reports: Vec<HostReport>,
    /// Set while replies to the client's queries are due.
    replies_due: Option<std::time::Instant>,
}

/// A host terminal report the parser consumed instead of forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostReport {
    /// An OSC 11 background color reply (`ESC ] 11 ; rgb:… ST|BEL`) that
    /// arrived after the launch probe: a slow host, or the re-query a
    /// mode-2031 report triggers.
    Background((u8, u8, u8)),
    /// A mode-2031 color-scheme report (`CSI ? 997 ; 1|2 n`).
    Appearance(crate::mux::theme::Appearance),
    /// The kitty graphics support query's answer arriving after the
    /// launch probe (`true` = the host answered `OK`).
    KittyGraphics(bool),
    /// The cell border capability query's answer arriving after the
    /// launch probe: the replied feature list (`None` for an `ok` with
    /// no feature, which draws nothing).
    CellBorders(Option<par_term_emu_core::cell_borders::CellBorderFeatures>),
}

impl InputParser {
    /// Take the host reports consumed since the last call, in stream
    /// order.
    pub(crate) fn take_host_reports(&mut self) -> Vec<HostReport> {
        std::mem::take(&mut self.host_reports)
    }

    /// Replies to the client's own queries are due, ending with DA1. Until
    /// that arrives, or `until`, the opener of a reply is held and not read
    /// as the Alt chord it spells.
    pub(crate) fn expect_replies(&mut self, until: std::time::Instant) {
        self.replies_due = Some(until);
    }

    /// Give up on the replies at `now`; true when what is held must be read
    /// again.
    pub(crate) fn replies_overdue(&mut self, now: std::time::Instant) -> bool {
        let overdue = self.replies_due.is_some_and(|until| now >= until);
        if overdue {
            self.replies_due = None;
        }
        overdue
    }

    #[cfg(test)]
    pub(crate) fn expire(&mut self, now: std::time::Instant) -> Vec<Token> {
        if self.replies_overdue(now) {
            self.feed(&[])
        } else {
            Vec::new()
        }
    }

    /// Feed one stdin burst, returning every complete token in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Token> {
        self.pending.extend_from_slice(bytes);
        let mut tokens = Vec::new();
        let mut plain = Vec::new();
        let mut data = std::mem::take(&mut self.pending);
        // A host may answer with C1 controls.
        if self.replies_due.is_some() && !self.paste {
            let (seven_bit, cut) = seven_bit(&data);
            self.pending = data[data.len() - cut..].to_vec();
            data = seven_bit;
        }
        let cut = std::mem::take(&mut self.pending);
        let mut i = 0;
        while i < data.len() {
            if self.paste {
                // Opaque scan for the terminator; the body is emitted
                // verbatim as one Paste token. Held-byte accounting: the
                // tail either stays pending (terminator may still arrive)
                // or flushes as output at the cap — never both.
                match find_subslice(&data[i..], PASTE_END) {
                    Some(rel) => {
                        // A flushed paste needs its closing token even
                        // with nothing left to carry.
                        if rel > 0 || self.paste_flushed {
                            tokens.push(Token::Paste {
                                body: data[i..i + rel].to_vec(),
                                first: !self.paste_flushed,
                                last: true,
                            });
                        }
                        self.paste_flushed = false;
                        i += rel + PASTE_END.len();
                        self.paste = false;
                    }
                    None => {
                        if data.len() - i > PASTE_HELD_CAP {
                            // Stop holding, but stay in paste mode: the rest
                            // of a huge clipboard must never reach the chord
                            // scanner. Keep a terminator-sized tail pending
                            // so a terminator split across this flush is
                            // still recognized.
                            let flush_end = data.len() - (PASTE_END.len() - 1);
                            tokens.push(Token::Paste {
                                body: data[i..flush_end].to_vec(),
                                first: !self.paste_flushed,
                                last: false,
                            });
                            self.paste_flushed = true;
                            self.pending = data[flush_end..].to_vec();
                        } else {
                            self.pending = data[i..].to_vec();
                        }
                        i = data.len();
                    }
                }
                continue;
            }
            if data[i] != 0x1b {
                plain.push(data[i]);
                i += 1;
                continue;
            }
            // An escape sequence: flush the plain run first so token order
            // matches the wire order.
            if !plain.is_empty() {
                tokens.push(Token::Bytes(std::mem::take(&mut plain)));
            }
            match self.scan_escape(&data[i..]) {
                EscapeScan::Token(token, consumed) => {
                    tokens.push(token);
                    i += consumed;
                }
                EscapeScan::Incomplete(consumed) => {
                    // Hold the partial sequence for the next feed. A lone
                    // trailing ESC (nothing after it at all) is delivered
                    // as the Escape key now, and the ESC byte is consumed
                    // (the loop advances past it).
                    if consumed == 1 && self.replies_due.is_none() {
                        tokens.push(Token::Key(TermKeyEvent::functional(TermKey::Escape, 0)));
                        i += 1;
                    } else {
                        self.pending = data[i..].to_vec();
                        self.pending.extend_from_slice(&cut);
                        return tokens;
                    }
                }
            }
        }
        if !plain.is_empty() {
            tokens.push(Token::Bytes(plain));
        }
        self.pending.extend_from_slice(&cut);
        tokens
    }

    /// Scan one escape sequence at `data[0] == ESC`. `Incomplete(n)` means
    /// the sequence needs more bytes; `n` is 1 for a lone trailing ESC,
    /// else the byte count already visible.
    fn scan_escape(&mut self, data: &[u8]) -> EscapeScan {
        if data.len() < 2 {
            return EscapeScan::Incomplete(1);
        }
        // Too short to tell a reply's opener from an Alt chord.
        let openers: [&[u8]; 3] = [b"\x1b]11;", b"\x1b_G", b"\x1bP1+b"];
        if self.replies_due.is_some()
            && openers
                .iter()
                .any(|opener| data.len() < opener.len() && opener.starts_with(data))
        {
            return EscapeScan::Incomplete(data.len());
        }
        match data[1] {
            b'[' => self.scan_csi(data),
            b'O' => {
                if data.len() < 3 {
                    return EscapeScan::Incomplete(data.len());
                }
                match ss3_key(data[2], 0) {
                    Some(key) => EscapeScan::Token(Token::Key(TermKeyEvent::functional(key, 0)), 3),
                    None => EscapeScan::Token(Token::Bytes(vec![0x1b, b'O', data[2]]), 3),
                }
            }
            // ESC ESC: a standalone Escape key press followed by another
            // sequence (the Alt-self-insert spelling some terminals send).
            0x1b => EscapeScan::Token(Token::Key(TermKeyEvent::functional(TermKey::Escape, 0)), 1),
            // An OSC 11 color-report reply the probe's 150 ms window
            // missed: a host slower than the deadline answers while the
            // pump owns stdin. Drop the report whole (BEL or ST
            // terminator, bounded so a malformed report cannot hold the
            // input stream) — fragments of it must never forward to a
            // pane. A human Alt+] followed by the literal "11;" is not a
            // real input shape.
            b']' if data.len() >= 5 && &data[2..5] == b"11;" => {
                let mut i = 5;
                while i < data.len() {
                    match data[i] {
                        0x07 => {
                            self.note_background(&data[5..i]);
                            return EscapeScan::Token(Token::Bytes(Vec::new()), i + 1);
                        }
                        0x1b if i + 1 < data.len() && data[i + 1] == b'\\' => {
                            self.note_background(&data[5..i]);
                            return EscapeScan::Token(Token::Bytes(Vec::new()), i + 2);
                        }
                        // The ST's other half is still to come.
                        0x1b if i + 1 == data.len() => break,
                        // A stray ESC without the ST partner ends the
                        // malformed report; consume through it.
                        0x1b => return EscapeScan::Token(Token::Bytes(Vec::new()), i + 1),
                        _ => i += 1,
                    }
                }
                if data.len() > 64 {
                    // Give up on a report that never terminates; drop the
                    // prefix so the stream keeps flowing.
                    return EscapeScan::Token(Token::Bytes(Vec::new()), data.len());
                }
                EscapeScan::Incomplete(data.len())
            }
            // A kitty graphics reply (`ESC _ G … ST`) the probe's window
            // missed: the support query's late answer, reported to the
            // session; any other is dropped whole. Without this arm the
            // reply would forward to the pane as Alt+_ and typed text.
            b'_' if data.len() >= 3 && data[2] == b'G' => {
                match data[3..].windows(2).position(|w| w == b"\x1b\\") {
                    Some(end) => {
                        if let Some(ok) =
                            crate::mux::attach::conn::kitty_query_reply(&data[3..3 + end])
                        {
                            self.host_reports.push(HostReport::KittyGraphics(ok));
                        }
                        EscapeScan::Token(Token::Bytes(Vec::new()), 3 + end + 2)
                    }
                    None if data.len() > 512 => {
                        EscapeScan::Token(Token::Bytes(Vec::new()), data.len())
                    }
                    None => EscapeScan::Incomplete(data.len()),
                }
            }
            // A cell border capability reply (`ESC P 1 + b … ST`) the
            // probe's window missed: the support query's late answer,
            // reported to the session; any other DCS is dropped whole.
            // Without this arm the reply would forward to the pane as
            // Alt+P and typed text. The DA1 behind it needs no arm: an
            // unknown CSI final is already consumed and dropped.
            b'P' if data.len() >= 5 && &data[2..5] == b"1+b" => {
                match data[5..].windows(2).position(|w| w == b"\x1b\\") {
                    Some(end) => {
                        let reply = &data[..5 + end + 2];
                        if let Some((features, _)) =
                            crate::mux::attach::conn::find_border_reply(reply)
                        {
                            self.host_reports.push(HostReport::CellBorders(
                                (!features.is_empty()).then_some(features),
                            ));
                        }
                        EscapeScan::Token(Token::Bytes(Vec::new()), reply.len())
                    }
                    None if data.len() > 512 => {
                        EscapeScan::Token(Token::Bytes(Vec::new()), data.len())
                    }
                    None => EscapeScan::Incomplete(data.len()),
                }
            }
            // ESC + a UTF-8 lead byte: Alt on a non-ASCII character (an
            // ESC-prefix Option key over a CJK layout). The whole
            // character is the key; a malformed tail drops the ESC and
            // lets the bytes flow as plain input.
            lead @ 0xC2..=0xF4 => {
                let len = match lead {
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    _ => 4,
                };
                if data.len() < 1 + len {
                    return EscapeScan::Incomplete(data.len());
                }
                match std::str::from_utf8(&data[1..1 + len])
                    .ok()
                    .and_then(|s| s.chars().next())
                {
                    Some(ch) => EscapeScan::Token(
                        Token::Key(TermKeyEvent::char_(ch, modifiers::ALT)),
                        1 + len,
                    ),
                    None => EscapeScan::Token(Token::Bytes(Vec::new()), 1),
                }
            }
            // ESC + a printable/other byte: Alt+byte. Re-encode through the
            // key encoder so the pane's option/meta mode applies — an Alt
            // chord is a Key event on the char.
            other => EscapeScan::Token(
                Token::Key(TermKeyEvent::char_(other as char, modifiers::ALT)),
                2,
            ),
        }
    }

    /// Scan `ESC [ …`: either an SGR mouse report or a decoded key
    /// sequence (arrows, tilde keys, modified chords). Unknown sequences are
    /// consumed whole and dropped — they are reports or private modes this
    /// client has no reason to forward (a render-mode client answers its
    /// panes' queries through the emulators, never through the host).
    fn scan_csi(&mut self, data: &[u8]) -> EscapeScan {
        // SGR mouse: ESC [ < cb ; col ; row M/m.
        if data.len() > 2 && data[2] == b'<' {
            let mut i = 3;
            let mut fields: [u32; 3] = [0; 3];
            let mut field = 0usize;
            let release;
            let mut malformed = false;
            while i < data.len() {
                match data[i] {
                    b';' => field = (field + 1).min(2),
                    b'0'..=b'9' => {
                        fields[field] = fields[field]
                            .saturating_mul(10)
                            .saturating_add(u32::from(data[i] - b'0'))
                    }
                    b'M' | b'm' => {
                        release = data[i] == b'm';
                        i += 1;
                        let mouse = SgrMouse {
                            cb: u8::try_from(fields[0]).unwrap_or(u8::MAX),
                            col: u16::try_from(fields[1]).unwrap_or(u16::MAX),
                            row: u16::try_from(fields[2]).unwrap_or(u16::MAX),
                            release,
                        };
                        return EscapeScan::Token(Token::Mouse(mouse), i);
                    }
                    // Not a mouse report: the general scan below drops it
                    // whole.
                    _ => {
                        malformed = true;
                        break;
                    }
                }
                i += 1;
            }
            if !malformed {
                return EscapeScan::Incomplete(data.len());
            }
        }

        // A private-mode host report (`CSI ? params final`): no key uses
        // the `?` marker, so the whole sequence is consumed. The mode-2031
        // color-scheme report `CSI ? 997 ; 1|2 n` is queued for the
        // theme, the mode-2032 drop-target report
        // `CSI ? 2032 ; col ; row n` for the input router; any other is
        // dropped (it must never reach a pane).
        if data.len() > 2 && data[2] == b'?' {
            let mut i = 3;
            while i < data.len() && (0x20..=0x3F).contains(&data[i]) {
                i += 1;
            }
            if i >= data.len() {
                if data.len() > 32 {
                    return EscapeScan::Token(Token::Bytes(Vec::new()), data.len());
                }
                return EscapeScan::Incomplete(data.len());
            }
            // A malformed report (no final byte) ends before the stray
            // byte, so a following ESC still starts its own sequence.
            if !(0x40..=0x7E).contains(&data[i]) {
                return EscapeScan::Token(Token::Bytes(Vec::new()), i);
            }
            // DA1 comes last of the replies.
            if data[i] == b'c' {
                self.replies_due = None;
            }
            match &data[3..=i] {
                b"997;1n" => self
                    .host_reports
                    .push(HostReport::Appearance(crate::mux::theme::Appearance::Dark)),
                b"997;2n" => self
                    .host_reports
                    .push(HostReport::Appearance(crate::mux::theme::Appearance::Light)),
                _ if data[i] == b'n' => {
                    // `i` is the final byte's index: the params are
                    // everything before it. A well-formed report is a
                    // TOKEN (a state change that stays in stream order);
                    // a malformed one is consumed and dropped.
                    if let Some((col, row)) = parse_drop_target(&data[3..i]) {
                        return EscapeScan::Token(Token::Drop { col, row }, i + 1);
                    }
                }
                _ => {}
            }
            return EscapeScan::Token(Token::Bytes(Vec::new()), i + 1);
        }

        // The Linux console spells F1..F5 `ESC [ [ A..E`.
        if data.get(2) == Some(&b'[') {
            let Some(&last) = data.get(3) else {
                return EscapeScan::Incomplete(data.len());
            };
            let consumed = if (0x20..=0x7E).contains(&last) { 4 } else { 3 };
            return match lookup(LINUX_CONSOLE, last) {
                Some(key) => {
                    EscapeScan::Token(Token::Key(TermKeyEvent::functional(key, 0)), consumed)
                }
                None => EscapeScan::Token(Token::Bytes(Vec::new()), consumed),
            };
        }

        // The CSI grammar: parameter bytes 0x30..=0x3F, intermediates
        // 0x20..=0x2F, one final byte 0x40..=0x7E.
        let mut i = 2;
        while i < data.len() && (0x30..=0x3F).contains(&data[i]) {
            i += 1;
        }
        let params_end = i;
        while i < data.len() && (0x20..=0x2F).contains(&data[i]) {
            i += 1;
        }
        if i >= data.len() {
            if data.len() > CSI_HELD_CAP {
                return EscapeScan::Token(Token::Bytes(Vec::new()), data.len());
            }
            return EscapeScan::Incomplete(data.len());
        }
        let final_byte = data[i];
        if !(0x40..=0x7E).contains(&final_byte) {
            // No final byte: end before the stray byte, so a following ESC
            // still starts its own sequence.
            return EscapeScan::Token(Token::Bytes(Vec::new()), i);
        }
        let consumed = i + 1;
        let dropped = EscapeScan::Token(Token::Bytes(Vec::new()), consumed);
        let mut param_text = &data[2..params_end];
        // No key uses an intermediate or a `<`, `=`, `>`, `?` marker.
        if i != params_end || param_text.iter().any(|b| (0x3C..=0x3F).contains(b)) {
            return dropped;
        }
        while let Some(rest) = param_text.strip_suffix(b";") {
            param_text = rest;
        }
        // Bracketed paste start (the host is in DECSET 2004 mode left by
        // an earlier app): switch the parser into the opaque-body scan.
        // The markers themselves are consumed — the pane gets the pasted
        // text, not the framing.
        if final_byte == b'~' && param_text == b"200" {
            self.paste = true;
            return dropped;
        }
        if data[2..params_end].is_empty() && matches!(final_byte, b'I' | b'O') {
            return EscapeScan::Token(Token::Focus(final_byte == b'I'), consumed);
        }
        match decode_key(final_byte, param_text) {
            Some(key) => EscapeScan::Token(Token::Key(key), consumed),
            None => dropped,
        }
    }
}

/// `data` with each C1 introducer and ST outside a UTF-8 character written as
/// ESC and its 7-bit byte, and the count of bytes left at the end for the rest
/// of a character.
fn seven_bit(data: &[u8]) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let byte = data[i];
        let len = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        let tail = &data[i + 1..data.len().min(i + len)];
        if len > 1 && tail.iter().all(|b| b & 0xC0 == 0x80) {
            if i + len > data.len() {
                return (out, data.len() - i);
            }
            out.extend_from_slice(&data[i..i + len]);
            i += len;
            continue;
        }
        match byte {
            0x90 | 0x9B | 0x9C | 0x9D | 0x9F => out.extend_from_slice(&[0x1b, byte - 0x40]),
            _ => out.push(byte),
        }
        i += 1;
    }
    (out, 0)
}

enum EscapeScan {
    Token(Token, usize),
    Incomplete(usize),
}

impl InputParser {
    /// Queue a late OSC 11 reply's color (`body` is the text between
    /// `11;` and the terminator); a malformed body is dropped silently.
    fn note_background(&mut self, body: &[u8]) {
        let color = std::str::from_utf8(body)
            .ok()
            .and_then(|text| text.strip_prefix("rgb:"))
            .and_then(crate::mux::attach::conn::parse_rgb_spec);
        if let Some(color) = color {
            self.host_reports.push(HostReport::Background(color));
        }
    }
}

/// The key a CSI with these parameters spells, `None` for a release report
/// or a sequence that is no key. Parameters are `;` fields of `:` sub-fields
/// (kitty: `code:shifted:base ; modifiers:event`).
fn decode_key(final_byte: u8, params: &[u8]) -> Option<TermKeyEvent> {
    let mut fields = params.split(|b| *b == b';');
    let mut first = sub_fields(fields.next());
    // `CSI 27 ; modifiers ; code ~`: xterm's modifyOtherKeys spelling of
    // the CSI u key.
    let mut other = params.split(|b| *b == b';');
    if final_byte == b'~' && sub_fields(other.next()).next() == Some(Some(27)) {
        if let (Some(modifier), Some(code), None) = (other.next(), other.next(), other.next()) {
            let number = |field| sub_fields(Some(field)).next().flatten();
            return csi_key(b'u', number(code)?, number(modifier).unwrap_or(1));
        }
    }
    let mut second = sub_fields(fields.next());
    let code = first.next().flatten().unwrap_or(1);
    let shifted = first.next().flatten();
    let modifier = second.next().flatten().unwrap_or(1);
    // Event 3 is a key release; 1 (press) and 2 (repeat) type the key.
    if second.next().flatten() == Some(3) {
        return None;
    }
    // The encoder sends the code as it is, so Shift+a needs the shifted one.
    // A Ctrl or Alt chord names the unshifted key.
    let code = match shifted {
        Some(shifted)
            if final_byte == b'u'
                && xterm_mods(modifier) & (modifiers::CTRL | modifiers::ALT) == 0 =>
        {
            shifted
        }
        _ => code,
    };
    csi_key(final_byte, code, modifier)
}

/// The `:` sub-fields of one CSI parameter as numbers, `None` where empty.
fn sub_fields(field: Option<&[u8]>) -> impl Iterator<Item = Option<u32>> + '_ {
    field
        .unwrap_or_default()
        .split(|b| *b == b':')
        .map(|part| std::str::from_utf8(part).ok()?.parse().ok())
}

/// A drop-target report's params (`2032;col;row`, the bytes between the
/// `?` and the final `n`): `Some((col, row))` when the mode is 2032 and
/// both coordinates are decimal fields, `None` for every other
/// private-mode report — those are dropped silently, like the branch's
/// unrecognized sequences. Coordinates saturate at `u16::MAX` like the
/// SGR mouse parser's; a cell beyond the grid resolves to no pane.
fn parse_drop_target(params: &[u8]) -> Option<(u16, u16)> {
    let mut fields = params.split(|b| *b == b';');
    if fields.next() != Some(&b"2032"[..]) {
        return None;
    }
    let col = parse_grid_coord(fields.next()?)?;
    let row = parse_grid_coord(fields.next()?)?;
    if fields.next().is_some() {
        return None;
    }
    Some((col, row))
}

/// One decimal grid-coordinate field; empty or non-digit fields are
/// malformed (`None`).
fn parse_grid_coord(field: &[u8]) -> Option<u16> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value: u32 = 0;
    for digit in field {
        value = value
            .saturating_mul(10)
            .saturating_add(u32::from(digit - b'0'));
    }
    Some(value.min(u32::from(u16::MAX)) as u16)
}

/// First entry in `table` whose key equals `key` — the lookup shared by
/// the attach input dispatch tables.
pub(crate) fn lookup<K: PartialEq, V: Copy>(table: &[(K, V)], key: K) -> Option<V> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// CSI-u codepoints (`ESC [ <code> u`) that name a key: the control
/// characters, and the keypad's Enter and navigation keys in the kitty
/// keyboard protocol's functional-key table. [`TermKey`]'s own values are
/// not wire codes.
const CSI_U_FUNCTIONAL: &[(u32, TermKey)] = &[
    (9, TermKey::Tab),
    (13, TermKey::Enter),
    (27, TermKey::Escape),
    (127, TermKey::Backspace),
    (57414, TermKey::Enter),
    (57417, TermKey::Left),
    (57418, TermKey::Right),
    (57419, TermKey::Up),
    (57420, TermKey::Down),
    (57421, TermKey::PageUp),
    (57422, TermKey::PageDown),
    (57423, TermKey::Home),
    (57424, TermKey::End),
    (57425, TermKey::Insert),
    (57426, TermKey::Delete),
];

/// The keypad's text keys in the same table.
const CSI_U_KEYPAD_TEXT: &[(u32, char)] = &[
    (57399, '0'),
    (57400, '1'),
    (57401, '2'),
    (57402, '3'),
    (57403, '4'),
    (57404, '5'),
    (57405, '6'),
    (57406, '7'),
    (57407, '8'),
    (57408, '9'),
    (57409, '.'),
    (57410, '/'),
    (57411, '*'),
    (57412, '-'),
    (57413, '+'),
    (57415, '='),
    (57416, ','),
];

/// The codepoints the kitty protocol reserves for functional keys: one
/// without a name above is a key panes cannot be given, never text.
const CSI_U_RESERVED: std::ops::RangeInclusive<u32> = 57344..=63743;

/// Legacy `CSI n ~` first parameter → key. 1 and 7 are both Home, 4 and
/// 8 are both End; 16 and 22 are absent (xterm spells no key with them),
/// and an unlisted parameter decodes to nothing.
const CSI_TILDE: &[(u32, TermKey)] = &[
    (1, TermKey::Home),
    (2, TermKey::Insert),
    (3, TermKey::Delete),
    (4, TermKey::End),
    (5, TermKey::PageUp),
    (6, TermKey::PageDown),
    (7, TermKey::Home),
    (8, TermKey::End),
    (11, TermKey::F1),
    (12, TermKey::F2),
    (13, TermKey::F3),
    (14, TermKey::F4),
    (15, TermKey::F5),
    (17, TermKey::F6),
    (18, TermKey::F7),
    (19, TermKey::F8),
    (20, TermKey::F9),
    (21, TermKey::F10),
    (23, TermKey::F11),
    (24, TermKey::F12),
];

/// Legacy single-letter CSI final bytes → keys (arrows, Home/End, F1..F4).
const CSI_LETTER: &[(u8, TermKey)] = &[
    (b'A', TermKey::Up),
    (b'B', TermKey::Down),
    (b'C', TermKey::Right),
    (b'D', TermKey::Left),
    (b'H', TermKey::Home),
    (b'F', TermKey::End),
    (b'E', TermKey::End), // xterm's numpad-5-as-End spelling
    (b'P', TermKey::F1),
    (b'Q', TermKey::F2),
    (b'R', TermKey::F3),
    (b'S', TermKey::F4),
];

/// The Linux console's `ESC [ [ <byte>` function keys.
const LINUX_CONSOLE: &[(u8, TermKey)] = &[
    (b'A', TermKey::F1),
    (b'B', TermKey::F2),
    (b'C', TermKey::F3),
    (b'D', TermKey::F4),
    (b'E', TermKey::F5),
];

/// Map a CSI final byte (plus params) to a key event. The xterm modifier
/// parameter (`1;{m}`) uses the same numeric order as the crate's
/// [`modifiers`] (shift 1, alt 2, ctrl 4), and 1 (or absent) means none.
fn csi_key(final_byte: u8, first: u32, modifier: u32) -> Option<TermKeyEvent> {
    let mods = xterm_mods(modifier);
    // CSI-u (kitty keyboard protocol level 1): `ESC [ codepoint [; mods] u`.
    // The codepoint is a Unicode scalar for text keys or a code from the
    // protocol's functional-key table. Kitty omits the modifier field when
    // none is held (`ESC [ 13 u` is plain Enter); decode_key already
    // defaults an absent modifier to 1, which xterm_mods maps to none. The
    // event re-encodes against the pane's tracked input state, so a legacy
    // pane gets the form it speaks instead of a sequence it never asked for.
    if final_byte == b'u' {
        if let Some(key) = lookup(CSI_U_FUNCTIONAL, first) {
            return Some(TermKeyEvent::functional(key, mods));
        }
        let text = lookup(CSI_U_KEYPAD_TEXT, first).or_else(|| {
            char::from_u32(first).filter(|_| !CSI_U_RESERVED.contains(&first))
        });
        return text.map(|c| TermKeyEvent::char_(c, mods));
    }
    // Back-tab is Shift+Tab, on top of any modifier parameter (CSI 1;5 Z).
    if final_byte == b'Z' {
        return Some(TermKeyEvent::functional(
            TermKey::Tab,
            mods | modifiers::SHIFT,
        ));
    }
    let key = if final_byte == b'~' {
        lookup(CSI_TILDE, first)?
    } else {
        lookup(CSI_LETTER, final_byte)?
    };
    Some(TermKeyEvent::functional(key, mods))
}

/// SS3 (`ESC O <byte>`) final byte → key, unmodified.
fn ss3_key(byte: u8, _mods: u8) -> Option<TermKey> {
    let key = match byte {
        b'A' => TermKey::Up,
        b'B' => TermKey::Down,
        b'C' => TermKey::Right,
        b'D' => TermKey::Left,
        b'H' => TermKey::Home,
        b'F' => TermKey::End,
        b'P' => TermKey::F1,
        b'Q' => TermKey::F2,
        b'R' => TermKey::F3,
        b'S' => TermKey::F4,
        _ => return None,
    };
    Some(key)
}

/// xterm modifier parameter → crate modifier bits. Identical values; a
/// parameter of 1 (or absent) means none.
fn xterm_mods(modifier: u32) -> u8 {
    let m = modifier.saturating_sub(1) & 0x7;
    m as u8
}

/// First index of `needle` in `haystack`, or `None`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// [`Terminal::strip_paste_end`], so pasted text cannot close the pane's
/// bracketed paste early.
pub(crate) fn strip_paste_end(body: &[u8]) -> Vec<u8> {
    Terminal::strip_paste_end(body)
}

/// Re-encode one key event against the focused pane's tracked input state
/// (DECCKM application cursor, kitty keyboard flags, modifyOtherKeys) and
/// return the bytes to forward. Empty output means no encoding.
#[cfg(test)]
pub fn reencode_key(ev: &TermKeyEvent, pane: &Terminal) -> Vec<u8> {
    par_term_emu_core::keyboard::encode_key(ev, pane)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_str(parser: &mut InputParser, s: &str) -> Vec<Token> {
        parser.feed(s.as_bytes())
    }

    fn key_of(tokens: &[Token]) -> TermKey {
        match &tokens[0] {
            Token::Key(ev) => ev.key(),
            other => panic!("expected a Key token, got {other:?}"),
        }
    }

    #[test]
    fn plain_bytes_arrive_as_one_run() {
        let mut p = InputParser::default();
        assert_eq!(
            p.feed(b"hello \x03world"),
            vec![Token::Bytes(b"hello \x03world".to_vec())]
        );
    }

    #[test]
    fn csi_arrows_decode_unmodified() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[A\x1b[B\x1b[C\x1b[D");
        let keys: Vec<TermKey> = tokens
            .iter()
            .map(|t| match t {
                Token::Key(ev) => ev.key(),
                other => panic!("key expected, got {other:?}"),
            })
            .collect();
        assert_eq!(
            keys,
            vec![TermKey::Up, TermKey::Down, TermKey::Right, TermKey::Left]
        );
        for t in &tokens {
            if let Token::Key(ev) = t {
                assert_eq!(ev.modifiers, 0);
            }
        }
    }

    #[test]
    fn csi_modifier_params_decode() {
        // Ctrl+Right: ESC[1;5C — xterm modifier 5 = 1 + ctrl(4).
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[1;5C");
        assert_eq!(key_of(&tokens), TermKey::Right);
        if let Token::Key(ev) = &tokens[0] {
            assert_eq!(ev.modifiers, modifiers::CTRL);
        }
    }

    #[test]
    fn back_tab_decodes_to_shift_tab() {
        let legacy = Terminal::new(80, 24);
        let mut kitty = Terminal::new(80, 24);
        kitty.process(b"\x1b[=1u");
        for (host, mods) in [
            ("\x1b[Z", modifiers::SHIFT),
            ("\x1b[1;5Z", modifiers::SHIFT | modifiers::CTRL),
        ] {
            for split in 2..=host.len() {
                let mut p = InputParser::default();
                let mut tokens = feed_str(&mut p, &host[..split]);
                tokens.extend(feed_str(&mut p, &host[split..]));
                let [Token::Key(ev)] = tokens.as_slice() else {
                    panic!("{host:?} at {split}: {tokens:?}")
                };
                assert_eq!((ev.key(), ev.modifiers), (TermKey::Tab, mods), "{host:?}");
            }
        }
        let tokens = InputParser::default().feed(b"\x1b[Z");
        let [Token::Key(ev)] = tokens.as_slice() else {
            panic!("{tokens:?}")
        };
        assert_eq!(reencode_key(ev, &legacy), b"\x1b[Z");
        assert_eq!(reencode_key(ev, &kitty), b"\x1b[9;2u");
    }

    /// What `host` puts into a legacy pane when it arrives in two reads, the
    /// first of `split` bytes.
    fn typed(host: &[u8], split: usize) -> Vec<u8> {
        let pane = Terminal::new(80, 24);
        let mut p = InputParser::default();
        let mut tokens = p.feed(&host[..split]);
        tokens.extend(p.feed(&host[split..]));
        tokens.extend(p.feed(b"~"));
        let mut out = Vec::new();
        for token in &tokens {
            match token {
                Token::Bytes(b) => out.extend_from_slice(b),
                Token::Key(ev) => out.extend(reencode_key(ev, &pane)),
                _ => {}
            }
        }
        assert_eq!(
            out.pop(),
            Some(b'~'),
            "{host:?}: the next key was swallowed"
        );
        out
    }

    #[test]
    fn a_csi_never_types_its_own_tail() {
        let cases: &[(&[u8], &[u8])] = &[
            (b"\x1b[[A", b"\x1bOP"),
            (b"\x1b[[B", b"\x1bOQ"),
            (b"\x1b[[C", b"\x1bOR"),
            (b"\x1b[[D", b"\x1bOS"),
            (b"\x1b[[E", b"\x1b[15~"),
            (b"\x1b[[Z", b""),
            (b"\x1b[97:65;2:1u", b"A"),
            (b"\x1b[97:65;2:2u", b"A"),
            (b"\x1b[97;1:3u", b""),
            (b"\x1b[1;1:3A", b""),
            (b"\x1b[3;1:3~", b""),
            (b"\x1b[1;1:1A", b"\x1b[A"),
            (b"\x1b[97:65;5u", b"\x01"),
            (b"\x1b[>1;2;3c", b""),
            (b"\x1b[=1;2c", b""),
            (b"\x1b[4$y", b""),
            (b"\x1b[<0:1;2;3M", b""),
            (b"\x1b[?1;2:3c", b""),
        ];
        for &(host, want) in cases {
            for split in 2..=host.len() {
                assert_eq!(typed(host, split), want, "{host:?} split at {split}");
            }
        }
        // A stray ESC starts its own sequence.
        assert_eq!(typed(b"\x1b[12\x1b[A", 4), b"\x1b[A");
    }

    /// CSI-u (kitty keyboard protocol level 1) — the form hosts send for
    /// modifier-only chords when the hosted TUI owns the alternate screen:
    /// par-term's Shift+Enter is `ESC [ 13 ; 2 u`, and claude 2.1.269+
    /// keys its multi-line input on exactly this form. Dropped here, the
    /// pane never sees the key at all (measured 2026-10-23).
    #[test]
    fn csi_u_shift_enter_decodes_to_enter_with_shift() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[13;2u");
        match &tokens[0] {
            Token::Key(ev) => {
                assert_eq!(ev.key(), TermKey::Enter);
                assert_eq!(ev.modifiers, modifiers::SHIFT);
            }
            other => panic!("expected a Key token, got {other:?}"),
        }
    }

    /// Kitty omits the modifier field when none is held: `ESC [ 13 u` is
    /// plain Enter, not a decode failure.
    #[test]
    fn csi_u_without_modifier_param_is_the_plain_key() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[13u");
        match &tokens[0] {
            Token::Key(ev) => {
                assert_eq!(ev.key(), TermKey::Enter);
                assert_eq!(ev.modifiers, 0);
            }
            other => panic!("expected a Key token, got {other:?}"),
        }
    }

    /// Keypad codes of the kitty functional-key table: 57421 = PageUp,
    /// 57419 = Up.
    #[test]
    fn csi_u_functional_codes_decode() {
        let mut p = InputParser::default();
        for (params, key, mods) in [
            ("57421;3", TermKey::PageUp, modifiers::ALT),
            ("57419;5", TermKey::Up, modifiers::CTRL),
        ] {
            let tokens = feed_str(&mut p, &format!("\x1b[{params}u"));
            match &tokens[0] {
                Token::Key(ev) => {
                    assert_eq!(ev.key(), key, "code {params}");
                    assert_eq!(ev.modifiers, mods, "code {params}");
                }
                other => panic!("code {params}: expected a Key token, got {other:?}"),
            }
        }
    }

    /// Every code of the kitty functional-key range gives the key it
    /// names, its keypad character, or nothing: never a private-use
    /// character.
    #[test]
    fn csi_u_functional_range_never_types_private_use_text() {
        let mut p = InputParser::default();
        let (mut keys, mut text) = (Vec::new(), String::new());
        for code in 57344..=63743u32 {
            for token in feed_str(&mut p, &format!("\x1b[{code}u")) {
                match token {
                    Token::Key(ev) if ev.key() == TermKey::Char => {
                        text.push(char::from_u32(ev.codepoint).expect("a scalar"));
                    }
                    Token::Key(ev) => keys.push((code, ev.key())),
                    // A dropped sequence arrives as an empty run.
                    Token::Bytes(bytes) if bytes.is_empty() => {}
                    other => panic!("code {code}: {other:?}"),
                }
            }
        }
        assert_eq!(text, "0123456789./*-+=,");
        assert_eq!(
            keys,
            [
                (57414, TermKey::Enter),
                (57417, TermKey::Left),
                (57418, TermKey::Right),
                (57419, TermKey::Up),
                (57420, TermKey::Down),
                (57421, TermKey::PageUp),
                (57422, TermKey::PageDown),
                (57423, TermKey::Home),
                (57424, TermKey::End),
                (57425, TermKey::Insert),
                (57426, TermKey::Delete),
            ]
        );
    }

    /// A text codepoint with Ctrl decodes as a Char key so the re-encoder
    /// picks the chord form the pane's own input state speaks.
    #[test]
    fn csi_u_text_codepoints_decode_as_char_keys() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[120;5u"); // Ctrl+X
        match &tokens[0] {
            Token::Key(ev) => {
                assert_eq!(ev.key(), TermKey::Char);
                assert_eq!(ev.codepoint, u32::from('x'));
                assert_eq!(ev.modifiers, modifiers::CTRL);
            }
            other => panic!("expected a Key token, got {other:?}"),
        }
    }

    /// A shifted text codepoint — `ESC [ 64 ; 2 u` is '@' with the shift
    /// bit — decodes as a Char key carrying SHIFT, the form the prompts'
    /// text fields must accept rather than drop (card 01a18127).
    #[test]
    fn csi_u_shifted_text_codepoint_decodes_as_char_with_shift() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[64;2u");
        match &tokens[0] {
            Token::Key(ev) => {
                assert_eq!(ev.key(), TermKey::Char);
                assert_eq!(ev.codepoint, u32::from('@'));
                assert_eq!(ev.modifiers, modifiers::SHIFT);
            }
            other => panic!("expected a Key token, got {other:?}"),
        }
    }

    /// The point of the decode: a pane that never negotiated kitty still
    /// receives a form its input state speaks — LF, the convention claude
    /// accepts for Shift+Enter.
    #[test]
    fn csi_u_shift_enter_reencodes_to_lf_for_a_legacy_pane() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1b[13;2u");
        let pane = Terminal::new(80, 24);
        let Token::Key(ev) = &tokens[0] else {
            panic!("expected a Key token, got {:?}", tokens[0])
        };
        assert_eq!(reencode_key(ev, &pane), b"\n");
    }

    #[test]
    fn tilde_keys_decode() {
        let mut p = InputParser::default();
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[3~")), TermKey::Delete);
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[5~")), TermKey::PageUp);
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[6~")), TermKey::PageDown);
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[7~")), TermKey::Home);
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[15~")), TermKey::F5);
        assert_eq!(key_of(&feed_str(&mut p, "\x1b[24~")), TermKey::F12);
    }

    #[test]
    fn ss3_sequences_decode() {
        let mut p = InputParser::default();
        let tokens = feed_str(&mut p, "\x1bOP\x1bOA");
        assert_eq!(key_of(&tokens), TermKey::F1);
        assert_eq!(key_of(&tokens[1..]), TermKey::Up);
    }

    #[test]
    fn lone_escape_is_the_escape_key() {
        let mut p = InputParser::default();
        assert_eq!(key_of(&feed_str(&mut p, "\x1b")), TermKey::Escape);
        // ESC ESC: one Escape key then a fresh sequence position.
        let tokens = feed_str(&mut p, "\x1b\x1b[A");
        assert_eq!(key_of(&tokens), TermKey::Escape);
        assert_eq!(key_of(&tokens[1..]), TermKey::Up);
    }

    #[test]
    fn sequence_split_across_feeds_completes() {
        let mut p = InputParser::default();
        assert!(p.feed(b"\x1b[1;").is_empty(), "partial holds");
        let tokens = p.feed(b"5D");
        assert_eq!(key_of(&tokens), TermKey::Left);
        if let Token::Key(ev) = &tokens[0] {
            assert_eq!(ev.modifiers, modifiers::CTRL);
        }
    }

    /// ESC + a multi-byte character is Alt on the whole character, even
    /// split across feeds; no continuation byte leaks as plain input.
    /// A malformed tail drops the ESC and the bytes stay plain.
    #[test]
    fn alt_on_a_non_ascii_character_decodes_whole() {
        let mut p = InputParser::default();
        let alt_kanji = Token::Key(TermKeyEvent::char_('中', modifiers::ALT));
        assert_eq!(p.feed("\x1b中".as_bytes()), vec![alt_kanji.clone()]);
        let bytes = "\x1b中".as_bytes();
        assert!(p.feed(&bytes[..2]).is_empty(), "partial holds");
        assert_eq!(p.feed(&bytes[2..]), vec![alt_kanji]);
        let tokens = p.feed(&[0x1b, 0xE4, b'a', b'b']);
        assert_eq!(bytes_of(&tokens), vec![0xE4, b'a', b'b']);
    }

    #[test]
    fn sgr_mouse_huge_fields_saturate_instead_of_overflowing() {
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"\x1b[<99999999999;99999999999;99999999999M");
        assert_eq!(
            tokens,
            vec![Token::Mouse(SgrMouse {
                cb: u8::MAX,
                col: u16::MAX,
                row: u16::MAX,
                release: false
            })]
        );
    }

    #[test]
    fn sgr_mouse_reports_decode() {
        let mut p = InputParser::default();
        // Left press at col 11 row 6 (1-based).
        let tokens = feed_str(&mut p, "\x1b[<0;11;6M");
        match &tokens[0] {
            Token::Mouse(m) => {
                assert_eq!(m.cb, 0);
                assert_eq!(m.col, 11);
                assert_eq!(m.row, 6);
                assert!(!m.release);
                assert!(!m.is_motion());
            }
            other => panic!("mouse expected, got {other:?}"),
        }
        // Release.
        let tokens = feed_str(&mut p, "\x1b[<0;11;6m");
        match &tokens[0] {
            Token::Mouse(m) => assert!(m.release),
            other => panic!("mouse expected, got {other:?}"),
        }
        // Wheel up (cb 64) and drag (motion bit 32).
        let tokens = feed_str(&mut p, "\x1b[<64;3;4M");
        match &tokens[0] {
            Token::Mouse(m) => {
                assert!(m.is_wheel_up());
                assert!(!m.is_wheel_down());
            }
            other => panic!("mouse expected, got {other:?}"),
        }
        let tokens = feed_str(&mut p, "\x1b[<32;3;4M");
        match &tokens[0] {
            Token::Mouse(m) => {
                assert!(m.is_motion());
                assert_eq!(m.button(), 0);
            }
            other => panic!("mouse expected, got {other:?}"),
        }
    }

    /// The right-button press decodes: button 2, press terminator `M`,
    /// no motion bit; release, motion, wheels, and other buttons are
    /// not right presses — the context menus' trigger predicate.
    #[test]
    fn right_press_decodes_and_rejects_its_lookalikes() {
        let press = |cb: u8, release: bool| SgrMouse {
            cb,
            col: 7,
            row: 1,
            release,
        };
        // Ghostty's `ESC[<2;col;rowM` right-press spelling.
        assert!(press(2, false).is_right_press());
        assert!(!press(0, false).is_right_press(), "left button");
        assert!(!press(1, false).is_right_press(), "middle button");
        assert!(!press(2, true).is_right_press(), "release report");
        // Right DRAG: the motion bit rides button 2 (cb 34) — not a press.
        assert!(!press(34, false).is_right_press(), "right drag");
        // Wheel lookalike: wheel codes carry bit 6 (right wheel = 66).
        assert!(!press(66, false).is_right_press(), "right wheel");
    }

    #[test]
    fn mouse_reencode_rebases_coordinates() {
        // Host click at (11, 6) 1-based, pane origin (10, 0): pane-relative
        // (1, 6) 0-based → wire `ESC[<0;2;7M`.
        let m = SgrMouse {
            cb: 0,
            col: 11,
            row: 6,
            release: false,
        };
        assert_eq!(
            m.reencode(par_term_emu_core::mouse::MouseEncoding::Sgr, 1, 6),
            b"\x1b[<0;2;7M"
        );
        // The classic dialect a 1000-only pane negotiated: press cb 0 ->
        // byte 32, coordinates 1-based then +32.
        assert_eq!(
            m.reencode(par_term_emu_core::mouse::MouseEncoding::Default, 1, 6),
            b"\x1b[M\x20\x22\x27"
        );
        let m = SgrMouse {
            cb: 0,
            col: 11,
            row: 6,
            release: true,
        };
        assert_eq!(
            m.reencode(par_term_emu_core::mouse::MouseEncoding::Sgr, 1, 6),
            b"\x1b[<0;2;7m"
        );
        // Release in classic: the button bits read 3 -> byte 35.
        assert_eq!(
            m.reencode(par_term_emu_core::mouse::MouseEncoding::Default, 1, 6),
            b"\x1b[M\x23\x22\x27"
        );
    }

    #[test]
    fn reencode_follows_the_panes_decckm_mode() {
        // A plain terminal: Up is CSI A.
        let mut term = Terminal::new(80, 24);
        assert_eq!(
            reencode_key(&TermKeyEvent::functional(TermKey::Up, 0), &term),
            b"\x1b[A"
        );
        // The pane enables DECCKM (what a replay or %output carries).
        term.process(b"\x1b[?1h");
        assert!(term.application_cursor());
        assert_eq!(
            reencode_key(&TermKeyEvent::functional(TermKey::Up, 0), &term),
            b"\x1bOA"
        );
        // …and Home likewise.
        assert_eq!(
            reencode_key(&TermKeyEvent::functional(TermKey::Home, 0), &term),
            b"\x1bOH"
        );
    }

    /// An OSC 11 color-report reply that arrived AFTER the probe's 150 ms
    /// window (the stdin reader owns the stream now) is dropped WHOLE -
    /// no fragment of it forwards to a pane. The graceful half of the
    /// probe-race contract. Its color still reaches the theme as a host
    /// report (16-bit and BEL-terminated spellings alike).
    #[test]
    fn late_osc11_reply_is_dropped_not_forwarded() {
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\");
        assert_eq!(tokens.len(), 1);
        assert!(matches!(tokens[0], Token::Bytes(ref b) if b.is_empty()));
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::Background((0x1e, 0x1e, 0x1e))]
        );
        assert!(parser.take_host_reports().is_empty(), "drained");
        // The parser stays healthy for the next keystroke.
        let tokens = parser.feed(b"x");
        resync_health_check(&tokens);
        let tokens = parser.feed(b"\x1b]11;rgb:ff/ff/ff\x07");
        assert!(tokens
            .iter()
            .all(|t| matches!(t, Token::Bytes(b) if b.is_empty())));
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::Background((0xff, 0xff, 0xff))]
        );
    }

    /// A kitty graphics reply that missed the probe window is consumed
    /// whole (split reads included), never forwarded as Alt+_ and text:
    /// the support query's answer queues as a host report, a reply for
    /// another id is dropped silently, and typing around it survives.
    #[test]
    fn late_kitty_reply_reports_and_never_reaches_the_pane() {
        let forwarded = |tokens: &[Token]| -> Vec<u8> {
            tokens
                .iter()
                .flat_map(|t| match t {
                    Token::Bytes(b) => b.clone(),
                    _ => b"<key>".to_vec(),
                })
                .collect()
        };
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"a\x1b_Gi=31;OK\x1b\\b");
        assert_eq!(forwarded(&tokens), b"ab");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::KittyGraphics(true)]
        );
        assert!(parser.feed(b"\x1b_Gi=31;ENOT").is_empty(), "split held");
        let tokens = parser.feed(b"SUP:no\x1b\\");
        assert_eq!(forwarded(&tokens), b"");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::KittyGraphics(false)]
        );
        let tokens = parser.feed(b"\x1b_Gi=7;OK\x1b\\x");
        assert_eq!(forwarded(&tokens), b"x");
        assert!(parser.take_host_reports().is_empty());
    }

    /// A cell border capability reply (`ESC P 1 + b cell-border;ok;… ST`)
    /// the probe's window missed is consumed whole (split reads
    /// included) and queued as the host's answer; the DA1 that follows it
    /// is dropped like any unknown CSI, and another DCS is dropped
    /// whole. Without the arm the reply would forward to the pane as
    /// Alt+P and typed text.
    #[test]
    fn late_cell_border_reply_reports_and_never_reaches_the_pane() {
        use par_term_emu_core::cell_borders::CellBorderFeatures;
        let forwarded = |tokens: &[Token]| -> Vec<u8> {
            tokens
                .iter()
                .flat_map(|t| match t {
                    Token::Bytes(b) => b.clone(),
                    _ => b"<key>".to_vec(),
                })
                .collect()
        };
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"a\x1bP1+bcell-border;ok;1;pen,rect\x1b\\\x1b[?62;4;22cb");
        assert_eq!(forwarded(&tokens), b"ab");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::CellBorders(Some(
                CellBorderFeatures::PEN | CellBorderFeatures::RECT
            ))]
        );
        assert!(
            parser.feed(b"\x1bP1+bcell-border;ok;1;pe").is_empty(),
            "split held"
        );
        let tokens = parser.feed(b"n\x1b\\c");
        assert_eq!(forwarded(&tokens), b"c");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::CellBorders(Some(CellBorderFeatures::PEN))]
        );
        let tokens = parser.feed(b"\x1bP1+bcell-border;ok;1;\x1b\\x");
        assert_eq!(forwarded(&tokens), b"x");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::CellBorders(None)]
        );
        // The query echoed, a foreign namespace, and an `ok` with no
        // FEATURES field: dropped whole, nothing reported.
        let tokens = parser.feed(
            b"\x1bP1+bcell-border;q\x1b\\y\x1bP1+bother;1\x1b\\z\x1bP1+bcell-border;ok;1\x1b\\w",
        );
        assert_eq!(forwarded(&tokens), b"yzw");
        assert!(parser.take_host_reports().is_empty());
    }

    /// The mode-2031 color-scheme report (`CSI ? 997 ; 1|2 n`) is
    /// consumed whole (split reads included) and queued as the host
    /// appearance; another private report is dropped, never forwarded.
    #[test]
    fn color_scheme_reports_reach_the_theme_not_the_pane() {
        use crate::mux::theme::Appearance;
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"a\x1b[?997;2nb");
        let forwarded: Vec<u8> = tokens
            .iter()
            .flat_map(|t| match t {
                Token::Bytes(b) => b.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(forwarded, b"ab");
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::Appearance(Appearance::Light)]
        );
        assert!(parser.feed(b"\x1b[?99").is_empty(), "split report held");
        let tokens = parser.feed(b"7;1n");
        assert!(tokens
            .iter()
            .all(|t| matches!(t, Token::Bytes(b) if b.is_empty())));
        assert_eq!(
            parser.take_host_reports(),
            vec![HostReport::Appearance(Appearance::Dark)]
        );
        let tokens = parser.feed(b"\x1b[?2031;1$y");
        assert!(
            tokens
                .iter()
                .all(|t| matches!(t, Token::Bytes(b) if b.is_empty())),
            "{tokens:?}"
        );
        assert!(parser.take_host_reports().is_empty());
        resync_health_check(&parser.feed(b"x"));
        // A malformed report running into the next key keeps that key.
        let tokens = parser.feed(b"\x1b[?99\x1b[A");
        assert!(
            tokens.iter().any(|t| matches!(t, Token::Key(_))),
            "{tokens:?}"
        );
        assert!(parser.take_host_reports().is_empty());
    }

    /// The drop-target report (`CSI ? 2032 ; col ; row n`, card 01a25159)
    /// is its own TOKEN: forwarded to no pane, never mistaken for keys,
    /// kept in stream order between byte runs (so the path the host types
    /// right after it routes to the focus it set), held across a split
    /// feed, and silently dropped in its malformed shapes (missing row,
    /// extra field, non-digit coordinate, another mode's number).
    #[test]
    fn drop_target_reports_reach_the_router_not_the_pane() {
        let mut parser = InputParser::default();
        let tokens = parser.feed(b"a\x1b[?2032;61;6nb");
        assert_eq!(
            tokens,
            vec![
                Token::Bytes(b"a".to_vec()),
                Token::Drop { col: 61, row: 6 },
                Token::Bytes(b"b".to_vec()),
            ],
            "the report is a token in stream order, forwarded to no pane"
        );
        // A report split across two stdin reads is held until complete.
        assert!(parser.feed(b"\x1b[?2032;7").is_empty(), "split report held");
        let tokens = parser.feed(b";9n");
        assert_eq!(
            tokens,
            vec![Token::Drop { col: 7, row: 9 }],
            "the split report completes as one token"
        );
        // Two reports in one read stay in order (par-term writes one CSI
        // per dropped file).
        let tokens = parser.feed(b"\x1b[?2032;3;4n\x1b[?2032;5;6n");
        assert_eq!(
            tokens,
            vec![
                Token::Drop { col: 3, row: 4 },
                Token::Drop { col: 5, row: 6 },
            ]
        );
        // Malformed shapes drop silently: missing row, extra field,
        // non-digit coordinate (an intermediate byte the scan skips),
        // another mode's number with the same final byte. A stray final
        // byte like `x` ends the sequence at itself (a valid CSI final),
        // so it cannot reach this parser.
        for stream in [
            &b"\x1b[?2032;6n"[..],
            b"\x1b[?2032;1;2;3n",
            b"\x1b[?2032;$;9n",
            b"\x1b[?2031;1;2n",
        ] {
            let tokens = parser.feed(stream);
            assert!(
                tokens
                    .iter()
                    .all(|t| matches!(t, Token::Bytes(b) if b.is_empty())),
                "{stream:?}"
            );
        }
    }

    /// Hostile-input helpers shared by the adversarial suite below.
    ///
    /// The parser's one documented divergence between incremental and
    /// whole-stream decoding: a burst that ends on a bare ESC emits the
    /// Escape key immediately (xterm's no-timeout trade). Every other split
    /// of a stream must decode exactly like the whole-stream feed.
    const PASTE_START: &[u8] = b"\x1b[200~";

    /// A paste body carrying exactly what decode-as-keystrokes would mangle:
    /// the prefix byte (C-b, 0x02), a complete CSI key sequence, a partial
    /// CSI fragment, and a bare ESC.
    fn hostile_paste_body() -> Vec<u8> {
        let mut body = b"echo hi".to_vec();
        body.extend_from_slice(&[0x02]);
        body.extend_from_slice(b"\x1b[3~");
        body.extend_from_slice(b"\x1b[1;5");
        body.push(0x1b);
        body.extend_from_slice(b" tail");
        body
    }

    /// The designed lone-ESC semantics of one-byte bursts: a single-byte feed
    /// can never complete a sequence, so ESC alone is the Escape key and any
    /// other byte is its own plain run.
    fn expected_byte_at_a_time(stream: &[u8]) -> Vec<Token> {
        stream
            .iter()
            .map(|&b| {
                if b == 0x1b {
                    Token::Key(TermKeyEvent::functional(TermKey::Escape, 0))
                } else {
                    Token::Bytes(vec![b])
                }
            })
            .collect()
    }

    /// Feed `stream` one byte per burst.
    fn feed_byte_at_a_time(stream: &[u8]) -> Vec<Token> {
        let mut parser = InputParser::default();
        let mut tokens = Vec::new();
        for b in stream {
            tokens.extend(parser.feed(std::slice::from_ref(b)));
        }
        tokens
    }

    /// Merge adjacent Bytes tokens so decodes that differ only in where feed
    /// boundaries flushed plain runs compare equal.
    fn merge_adjacent_bytes(tokens: Vec<Token>) -> Vec<Token> {
        let mut out: Vec<Token> = Vec::new();
        for token in tokens {
            match (out.last_mut(), token) {
                (Some(Token::Bytes(last)), Token::Bytes(b)) => last.extend_from_slice(&b),
                (_, other) => out.push(other),
            }
        }
        out
    }

    /// Concatenate every Bytes and Paste token: the byte-accounting view of
    /// a decode.
    fn bytes_of(tokens: &[Token]) -> Vec<u8> {
        let mut out = Vec::new();
        for token in tokens {
            if let Token::Bytes(b) | Token::Paste { body: b, .. } = token {
                out.extend_from_slice(b);
            }
        }
        out
    }

    /// The stream decodes byte-at-a-time exactly per the lone-ESC design, and
    /// — when it carries no ESC at all — exactly like the whole-stream feed.
    fn assert_byte_at_a_time_contract(stream: &[u8]) {
        assert_eq!(
            feed_byte_at_a_time(stream),
            expected_byte_at_a_time(stream),
            "byte-at-a-time decode diverged from the lone-ESC design for {stream:?}"
        );
        if !stream.contains(&0x1b) {
            assert_eq!(
                bytes_of(&feed_byte_at_a_time(stream)),
                bytes_of(&InputParser::default().feed(stream)),
                "a no-ESC stream must decode to identical bytes byte-at-a-time: {stream:?}"
            );
        }
    }

    /// Assert a decode is exactly one Paste token equal to `body` and no
    /// non-empty plain run (empty Bytes tokens are the established drop
    /// shape).
    fn assert_single_paste(tokens: &[Token], body: &[u8]) {
        let pastes: Vec<&Vec<u8>> = tokens
            .iter()
            .filter_map(|t| match t {
                Token::Paste { body: b, .. } => Some(b),
                _ => None,
            })
            .collect();
        assert_eq!(pastes.len(), 1, "expected one paste token, got {tokens:?}");
        assert_eq!(pastes[0], &body, "paste body must pass through untouched");
        assert!(
            !tokens
                .iter()
                .any(|t| matches!(t, Token::Bytes(b) if !b.is_empty())),
            "no paste byte may leak as a plain run: {tokens:?}"
        );
    }

    /// After any hostile input the parser must still decode a fresh plain
    /// keystroke normally — no wedged state.
    fn resync_health_check(tokens: &[Token]) {
        assert!(matches!(
            tokens[0],
            Token::Bytes(ref b) if b == b"x"
        ));
    }

    #[test]
    fn strip_paste_end_removes_nested_and_c1_markers() {
        let body = "a\x1b[20\x1b[201~1~b\u{9b}20\u{9b}201~1~c";
        assert_eq!(strip_paste_end(body.as_bytes()), b"abc".to_vec());
    }

    #[test]
    fn paste_pair_decodes_to_one_opaque_run() {
        let body = hostile_paste_body();
        let mut stream = PASTE_START.to_vec();
        stream.extend_from_slice(&body);
        stream.extend_from_slice(PASTE_END);
        let mut parser = InputParser::default();
        let tokens = parser.feed(&stream);
        assert_single_paste(&tokens, &body);
        // Trailing input after the paste decodes normally.
        let tokens = parser.feed(b"x");
        resync_health_check(&tokens);
    }

    #[test]
    fn paste_body_split_across_feeds_reassembles_untouched() {
        let body = hostile_paste_body();
        let mut stream = PASTE_START.to_vec();
        stream.extend_from_slice(&body);
        stream.extend_from_slice(PASTE_END);

        // Burst every 3 bytes: the marker completes in the first burst, the
        // terminator may split anywhere. Concatenated Bytes output must equal
        // the body byte-for-byte (no loss, no mangling).
        let mut parser = InputParser::default();
        let mut reassembled = Vec::new();
        for chunk in stream.chunks(3) {
            for token in parser.feed(chunk) {
                match token {
                    Token::Paste { body: b, .. } => reassembled.extend_from_slice(&b),
                    Token::Bytes(b) => assert!(b.is_empty(), "paste byte leaked as plain"),
                    other => panic!("unexpected token inside a paste: {other:?}"),
                }
            }
        }
        assert_eq!(reassembled, body, "byte loss or mangling across feeds");
    }

    /// (a) One byte per burst: the decode follows the lone-ESC design
    /// exactly, and streams without any ESC match the whole-stream feed.
    #[test]
    fn byte_at_a_time_decode_follows_the_design() {
        assert_byte_at_a_time_contract(b"hello \x03world");
        assert_byte_at_a_time_contract(&[0x02]); // the prefix chord byte
        assert_byte_at_a_time_contract(b"\x1b[1;5C");
        let mut stream = PASTE_START.to_vec();
        stream.extend_from_slice(&hostile_paste_body());
        stream.extend_from_slice(PASTE_END);
        assert_byte_at_a_time_contract(&stream);
    }

    /// (b) Split reads at every byte boundary of the paste marker. Every
    /// split except a burst ending on the bare ESC completes the marker and
    /// decodes the body opaquely; the bare-ESC split is the documented
    /// lone-ESC divergence and its exact shape is pinned here.
    #[test]
    fn paste_marker_splits_at_every_byte_boundary() {
        let body = b"payload".to_vec();
        for k in 1..=PASTE_START.len() {
            let mut parser = InputParser::default();
            let first = parser.feed(&PASTE_START[..k]);
            let mut rest = PASTE_START[k..].to_vec();
            rest.extend_from_slice(&body);
            rest.extend_from_slice(PASTE_END);
            let second = parser.feed(&rest);
            if k == 1 {
                // Lone ESC: the Escape key fires, the rest of the marker is
                // plain, and the stream still flows (terminator CSI dropped,
                // body unbracketed but intact).
                assert_eq!(
                    first,
                    vec![Token::Key(TermKeyEvent::functional(TermKey::Escape, 0))]
                );
                assert_eq!(bytes_of(&second), b"[200~payload");
            } else if k == PASTE_START.len() {
                // The complete opener as its own burst: the empty
                // drop-shape token, paste mode armed.
                assert_eq!(first, vec![Token::Bytes(Vec::new())], "split {k}");
                assert_single_paste(&second, &body);
            } else {
                assert!(first.is_empty(), "split {k} held: {first:?}");
                assert_single_paste(&second, &body);
            }
        }
    }

    /// (d) Bursts interleaving a paste, a CSI chord key, and plain runs in
    /// one feed — the decoded token order matches the wire order.
    #[test]
    fn burst_interleaves_paste_chord_and_plain_runs() {
        let mut stream = b"before ".to_vec();
        stream.extend_from_slice(PASTE_START);
        let body = hostile_paste_body();
        stream.extend_from_slice(&body);
        stream.extend_from_slice(PASTE_END);
        stream.extend_from_slice(b"\x1b[1;5C");
        stream.extend_from_slice(&[0x02]);
        stream.extend_from_slice(b" after");
        let mut parser = InputParser::default();
        let tokens = parser.feed(&stream);
        // The marker contributes an empty Bytes token (the established drop
        // shape), so: [Bytes("before "), Bytes(empty), Paste(body),
        // Key(Right, ctrl), Bytes(0x02 + " after")].
        assert_eq!(tokens.len(), 5, "{tokens:?}");
        assert!(matches!(tokens[0], Token::Bytes(ref b) if b == b"before "));
        assert!(matches!(tokens[1], Token::Bytes(ref b) if b.is_empty()));
        assert_single_paste(&tokens[1..3], &body);
        assert!(
            matches!(tokens[3], Token::Key(ref ev) if ev.key() == TermKey::Right && ev.modifiers == modifiers::CTRL)
        );
        assert!(
            matches!(tokens[4], Token::Bytes(ref b) if b.len() == 7 && b[0] == 0x02 && &b[1..] == b" after")
        );

        // The same stream in three bursts decodes to the same tokens.
        let mut parser = InputParser::default();
        let mut bursted = Vec::new();
        for chunk in [
            &stream[..7],
            &stream[7..stream.len() - 6],
            &stream[stream.len() - 6..],
        ] {
            bursted.extend(parser.feed(chunk));
        }
        assert_eq!(merge_adjacent_bytes(bursted), merge_adjacent_bytes(tokens));
    }

    /// A paste larger than the hold cap streams out as successive Paste
    /// chunks and STAYS in paste mode: a chord byte and an escape sequence
    /// past the cap are still paste text, every byte arrives as Paste, and
    /// the terminator (even split across the flush) ends the paste.
    #[test]
    fn paste_past_the_cap_streams_and_stays_opaque() {
        let mut parser = InputParser::default();
        let mut tokens = parser.feed(PASTE_START);
        let mut body = vec![b'x'; PASTE_HELD_CAP + 10];
        body.extend_from_slice(&[0x02, b'x']); // prefix + kill-pane chord
        body.extend_from_slice(b"\x1b[3~"); // a key sequence
        body.extend_from_slice(&vec![b'y'; PASTE_HELD_CAP]);
        let mut stream = body.clone();
        stream.extend_from_slice(PASTE_END);
        for chunk in stream.chunks(PASTE_HELD_CAP / 3) {
            tokens.extend(parser.feed(chunk));
        }
        let mut pasted = Vec::new();
        for token in &tokens {
            match token {
                Token::Paste { body: b, .. } => pasted.extend_from_slice(b),
                Token::Bytes(b) => assert!(b.is_empty(), "paste bytes leaked as plain"),
                other => panic!("non-paste token inside a paste: {other:?}"),
            }
        }
        assert_eq!(pasted, body, "every body byte arrives as Paste, in order");
        // The terminator ended the paste: the parser is healthy.
        resync_health_check(&parser.feed(b"x"));
    }

    /// Wherever the terminator is split around the flush, the paste opens
    /// once, closes once and keeps its bytes.
    #[test]
    fn a_flushed_paste_closes_once_however_its_terminator_splits() {
        let body = vec![b'x'; PASTE_HELD_CAP + 7];
        for split in 0..=PASTE_END.len() {
            let mut parser = InputParser::default();
            let mut head = PASTE_START.to_vec();
            head.extend_from_slice(&body);
            head.extend_from_slice(&PASTE_END[..split]);
            let mut tokens = parser.feed(&head);
            tokens.extend(parser.feed(&PASTE_END[split..]));
            let mut got = Vec::new();
            let mut marks = Vec::new();
            for token in &tokens {
                if let Token::Paste { body, first, last } = token {
                    got.extend_from_slice(body);
                    marks.push((*first, *last));
                }
            }
            assert_eq!(got, body, "split {split}");
            assert!(
                marks[0].0 && marks.last().unwrap().1,
                "split {split}: {marks:?}"
            );
            assert_eq!(marks.iter().filter(|m| m.0).count(), 1, "split {split}");
            assert_eq!(marks.iter().filter(|m| m.1).count(), 1, "split {split}");
        }
        let mut parser = InputParser::default();
        let empty = [PASTE_START, PASTE_END].concat();
        assert_eq!(parser.feed(&empty), vec![Token::Bytes(Vec::new())]);
    }

    /// An unterminated paste stops holding at the cap — the held body
    /// streams out as Paste — but stays in paste mode until its terminator.
    #[test]
    fn unterminated_paste_flushes_at_the_cap() {
        let mut parser = InputParser::default();
        // The opener alone: consumed, paste mode on, empty drop-shape token.
        assert_eq!(parser.feed(PASTE_START), vec![Token::Bytes(Vec::new())]);
        // Under the cap: held pending, nothing decoded.
        let chunk = vec![b'x'; PASTE_HELD_CAP / 2];
        assert!(parser.feed(&chunk).is_empty());
        assert!(parser.feed(&chunk).is_empty());
        // Crossing the cap flushes the held body (less a terminator-sized
        // tail) as Paste and stays in paste mode.
        let tokens = parser.feed(&chunk);
        assert!(
            matches!(tokens.as_slice(), [Token::Paste { last: false, .. }]),
            "{}",
            tokens.len()
        );
        assert_eq!(
            bytes_of(&tokens).len(),
            PASTE_HELD_CAP + PASTE_HELD_CAP / 2 - (PASTE_END.len() - 1),
            "the held body flushed"
        );
        // Still pasting: a chord byte is held as body, not decoded.
        assert!(parser.feed(&[0x02]).is_empty());
        // The terminator ends it; the tail arrives as Paste.
        let tokens = parser.feed(PASTE_END);
        assert_eq!(bytes_of(&tokens), b"xxxxx\x02");
        assert!(tokens.iter().all(|t| matches!(t, Token::Paste { .. })));
        resync_health_check(&parser.feed(b"x"));
    }
}

/// Passthrough keeps bytes verbatim except for the outstanding launch probe.
#[derive(Default)]
pub(super) struct BorderProbeInput {
    pub(super) pending: Vec<u8>,
    pub(super) report: Option<par_term_emu_core::cell_borders::CellBorderFeatures>,
    pub(super) awaiting_da1: bool,
    /// When to stop waiting for it.
    pub(super) until: Option<std::time::Instant>,
    /// Past that, an opener that could be typing is no longer held; a reply
    /// is still dropped whenever it comes.
    pub(super) late: bool,
    /// The host's background and cell size, from replies read here.
    pub(super) background: Option<(u8, u8, u8)>,
    pub(super) cell_pixels: Option<(u16, u16)>,
    /// A graphics reply in progress, and since when.
    pub(super) graphics: Vec<u8>,
    pub(super) graphics_since: Option<std::time::Instant>,
    pub(super) paste: super::PasteTracker,
}

/// cap: Bytes of an unfinished kitty graphics reply held back from the pane.
/// A longer one is passed on as input.
const MAX_GRAPHICS_REPLY: usize = 512;

/// A reply's opener that is also a key: Esc, Alt+P, Alt+[ or a lone C1 byte.
fn could_be_typed(held: &[u8]) -> bool {
    matches!(held, [0x1b] | [0x1b, b'P' | b'[' | b']'] | [0x90 | 0x9b])
}

impl BorderProbeInput {
    /// Past the deadline, hand back what was held for the probe's replies.
    pub(super) fn expire(&mut self, now: std::time::Instant) -> Vec<u8> {
        let overdue = |since| now.saturating_duration_since(since) >= super::REPLY_WAIT;
        if self.graphics_since.is_some_and(overdue) {
            self.graphics_since = None;
            return std::mem::take(&mut self.graphics);
        }
        if !self.until.is_some_and(|until| now >= until) {
            return Vec::new();
        }
        self.until = None;
        self.late = true;
        if could_be_typed(&self.pending) {
            std::mem::take(&mut self.pending)
        } else {
            Vec::new()
        }
    }

    /// Take out the host's kitty graphics replies, `ESC _ G ... ST`: the
    /// daemon answers the pane's commands itself. A lone ESC or `ESC _` is
    /// typing and is never held, and a paste is left alone.
    fn drop_graphics_replies(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut data = std::mem::take(&mut self.graphics);
        let held = data.len();
        data.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            let rest = &data[i..];
            if !self.paste.in_paste && rest.starts_with(b"\x1b_G") {
                match rest.windows(2).skip(3).position(|w| w == b"\x1b\\") {
                    Some(at) => {
                        i += at + 5;
                        continue;
                    }
                    None if rest.len() <= MAX_GRAPHICS_REPLY => {
                        self.graphics.extend_from_slice(rest);
                        break;
                    }
                    None => {}
                }
            }
            self.paste.observe(data[i]);
            out.push(data[i]);
            i += 1;
        }
        self.graphics_since = if self.graphics.is_empty() {
            None
        } else if held > 0 && i == 0 {
            self.graphics_since
        } else {
            Some(std::time::Instant::now())
        };
        out
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        let bytes = self.drop_graphics_replies(bytes);
        if !self.awaiting_da1 {
            return bytes;
        }
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(&bytes);
        let mut out = Vec::new();
        let mut i = 0;
        while i < data.len() {
            let rest = &data[i..];
            if !self.awaiting_da1 {
                out.extend_from_slice(rest);
                break;
            }
            // A character's continuation bytes are not C1 controls.
            let len = match rest[0] {
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => 1,
            };
            if len > 1 && rest.iter().take(len).skip(1).all(|b| b & 0xC0 == 0x80) {
                if rest.len() < len {
                    self.pending.extend_from_slice(rest);
                    break;
                }
                out.extend_from_slice(&rest[..len]);
                i += len;
                continue;
            }
            const BORDER: &[u8] = b"\x1bP1+bcell-border;ok;";
            const DA1: &[u8] = b"\x1b[?";
            const BORDER_C1: &[u8] = b"\x901+bcell-border;ok;";
            const DA1_C1: &[u8] = b"\x9b?";
            const BACKGROUND: &[u8] = b"\x1b]11;rgb:";
            const CELLS: &[u8] = b"\x1b[6;";
            let border = [BORDER, BORDER_C1]
                .into_iter()
                .find(|p| rest.starts_with(p));
            let da1 = [DA1, DA1_C1].into_iter().find(|p| rest.starts_with(p));
            if border.is_some() {
                let st = rest
                    .windows(2)
                    .position(|w| w == b"\x1b\\")
                    .map(|at| (at, 2));
                let st_c1 = rest.iter().position(|&b| b == 0x9c).map(|at| (at, 1));
                if let Some((end, len)) = [st, st_c1].into_iter().flatten().min() {
                    let body = &rest[border.map_or(0, <[u8]>::len)..end];
                    let reply = [BORDER, body, b"\x1b\\"].concat();
                    if let Some((features, _)) = super::conn::find_border_reply(&reply) {
                        self.report = (!features.is_empty()).then_some(features);
                    }
                    i += end + len;
                    continue;
                }
                if rest.len() <= 256 {
                    self.pending.extend_from_slice(rest);
                    break;
                }
            } else if rest.starts_with(BACKGROUND) {
                let value = &rest[BACKGROUND.len()..];
                match value.iter().position(|&b| matches!(b, 0x07 | 0x1b)) {
                    Some(end) if value[end] == 0x07 || value.get(end + 1) == Some(&b'\\') => {
                        self.background = std::str::from_utf8(&value[..end])
                            .ok()
                            .and_then(super::conn::parse_rgb_spec);
                        i += BACKGROUND.len() + end + if value[end] == 0x07 { 1 } else { 2 };
                        continue;
                    }
                    end if rest.len() <= 64 && end.is_none_or(|end| end + 1 == value.len()) => {
                        self.pending.extend_from_slice(rest);
                        break;
                    }
                    _ => {}
                }
            } else if rest.starts_with(CELLS) {
                let value = &rest[CELLS.len()..];
                match value.iter().position(|b| !b.is_ascii_digit() && *b != b';') {
                    Some(end) if value[end] == b't' => {
                        let mut parts = std::str::from_utf8(&value[..end])
                            .unwrap_or_default()
                            .split(';')
                            .map(|part| part.parse::<u16>().ok().filter(|&n| n > 0));
                        if let (Some(Some(height)), Some(Some(width))) =
                            (parts.next(), parts.next())
                        {
                            self.cell_pixels = Some((width, height));
                        }
                        i += CELLS.len() + end + 1;
                        continue;
                    }
                    None if rest.len() <= 32 => {
                        self.pending.extend_from_slice(rest);
                        break;
                    }
                    _ => {}
                }
            } else if let Some(da1) = da1 {
                match rest[da1.len()..]
                    .iter()
                    .position(|b| !b.is_ascii_digit() && *b != b';')
                {
                    Some(end) if rest[da1.len() + end] == b'c' => {
                        self.awaiting_da1 = false;
                        i += da1.len() + end + 1;
                        continue;
                    }
                    None if rest.len() <= 64 => {
                        self.pending.extend_from_slice(rest);
                        break;
                    }
                    _ => {}
                }
            } else if [BORDER, DA1, BORDER_C1, DA1_C1, BACKGROUND, CELLS]
                .iter()
                .any(|p| p.starts_with(rest))
                && !(self.late && could_be_typed(rest))
            {
                self.pending.extend_from_slice(rest);
                break;
            }
            out.push(data[i]);
            i += 1;
        }
        out
    }
}

#[test]
fn passthrough_probe_filter_preserves_application_replies_after_sentinel() {
    let mut filter = BorderProbeInput {
        awaiting_da1: true,
        ..Default::default()
    };
    assert_eq!(filter.feed(b"key\x1bP1+bcell-border;ok;1;pen"), b"key");
    let application_reply = b"\x1bP1+bcell-border;ok;1;pen,rect\x1b\\";
    let mut next = b",rect\x1b\\\x1b[?1;2c".to_vec();
    next.extend_from_slice(application_reply);
    assert_eq!(filter.feed(&next), application_reply);
    assert_eq!(filter.report.take().unwrap().to_string(), "pen,rect");
}

#[cfg(test)]
mod split_reply_tests {
    use super::*;

    /// Everything a host that supports it all answers, in query order, with
    /// 8-bit and 16-bit colour components, and the same with C1 controls.
    fn replies() -> Vec<Vec<u8>> {
        let tail: &[u8] =
            b"\x1b[6;16;8t\x1b_Gi=31;OK\x1b\\\x1bP1+bcell-border;ok;1;pen,rect\x1b\\\x1b[?62;4c";
        let mut all = Vec::new();
        for color in ["14/19/1e", "1414/1919/1e1e"] {
            let seven = [format!("\x1b]11;rgb:{color}\x1b\\").as_bytes(), tail].concat();
            let mut eight = Vec::new();
            let mut bytes = seven.iter().copied();
            while let Some(byte) = bytes.next() {
                eight.push(match byte {
                    0x1b => bytes.next().expect("an introducer") + 0x40,
                    other => other,
                });
            }
            all.push(seven);
            all.push(eight);
        }
        all
    }

    fn typed(tokens: &[Token]) -> Vec<u8> {
        let mut out = Vec::new();
        for token in tokens {
            match token {
                Token::Bytes(run) => out.extend_from_slice(run),
                other => panic!("not plain input: {other:?}"),
            }
        }
        out
    }

    #[test]
    fn no_split_of_the_probe_replies_reaches_a_pane() {
        for stream in replies() {
            for cut in 0..=stream.len() {
                let mut parser = InputParser::default();
                parser
                    .expect_replies(std::time::Instant::now() + std::time::Duration::from_secs(9));
                let mut tokens = parser.feed(&stream[..cut]);
                tokens.extend(parser.feed(&stream[cut..]));
                tokens.extend(parser.feed(b"hello"));
                assert_eq!(typed(&tokens), b"hello", "cut {cut} of {stream:x?}");
            }
        }
    }

    /// An Alt chord that looks like a reply's opener is delivered when the
    /// replies end, or at the deadline, and at once after that.
    #[test]
    fn an_alt_chord_typed_while_replies_are_due_still_arrives() {
        let now = std::time::Instant::now();
        let later = now + std::time::Duration::from_secs(2);
        for chord in [b"\x1b_", b"\x1bP", b"\x1b]"] {
            let key = Token::Key(TermKeyEvent::char_(char::from(chord[1]), modifiers::ALT));
            let mut parser = InputParser::default();
            parser.expect_replies(later);
            assert!(parser.feed(chord).is_empty(), "{chord:?} is held");
            assert!(parser.expire(now).is_empty());
            assert_eq!(parser.expire(later), vec![key.clone()]);
            assert_eq!(parser.feed(chord), vec![key.clone()], "and at once after");

            parser.expect_replies(later);
            assert!(parser.feed(chord).is_empty());
            assert!(parser.feed(b"\x1b[?62;4c").contains(&key), "{chord:?}");
            assert_eq!(parser.feed(chord), vec![key]);
        }
    }

    /// Non-ASCII typing is not read as C1 controls.
    #[test]
    fn utf8_typed_while_replies_are_due_is_untouched() {
        let text = "ス❛П".as_bytes();
        for cut in 0..=text.len() {
            let mut parser = InputParser::default();
            parser.expect_replies(std::time::Instant::now() + std::time::Duration::from_secs(9));
            let mut tokens = parser.feed(&text[..cut]);
            tokens.extend(parser.feed(&text[cut..]));
            assert_eq!(typed(&tokens), text, "cut {cut}");
        }
    }

    /// A host slower than the deadline still has its replies dropped.
    #[test]
    fn passthrough_drops_replies_that_come_after_the_deadline() {
        let now = std::time::Instant::now();
        let seven: &[u8] = b"\x1bP1+bcell-border;ok;1;pen\x1b\\\x1b[?62;4c";
        let eight: &[u8] = b"\x901+bcell-border;ok;1;pen\x9c\x9b?62;4c";
        for reply in [seven, eight] {
            let mut filter = BorderProbeInput {
                awaiting_da1: true,
                until: Some(now),
                ..Default::default()
            };
            assert!(filter.expire(now).is_empty());
            for typed in [&b"\x1b"[..], b"\x1bP", b"\x1b["] {
                assert_eq!(filter.feed(typed), typed, "{typed:x?}");
            }
            let mut out = filter.feed(reply);
            out.extend(filter.feed(b"hello"));
            assert_eq!(out, b"hello", "{reply:x?}");
        }
    }

    #[test]
    fn passthrough_drops_the_border_replies_at_every_split() {
        let seven: &[u8] = b"\x1bP1+bcell-border;ok;1;pen,rect\x1b\\\x1b[?62;4c";
        let eight: &[u8] = b"\x901+bcell-border;ok;1;pen,rect\x9c\x9b?62;4c";
        for (reply, cut) in [seven, eight]
            .iter()
            .flat_map(|reply| (0..=reply.len()).map(move |cut| (*reply, cut)))
        {
            let mut filter = BorderProbeInput {
                awaiting_da1: true,
                ..Default::default()
            };
            let mut out = filter.feed(&reply[..cut]);
            out.extend(filter.feed(&reply[cut..]));
            out.extend(filter.feed(b"hello"));
            assert_eq!(out, b"hello", "cut {cut} of {reply:x?}");
        }
    }

    /// Non-ASCII typing passes the passthrough filter at any split, and a
    /// lone ESC is handed back at the deadline.
    #[test]
    fn passthrough_passes_typing_while_replies_are_due() {
        let now = std::time::Instant::now();
        let text = "ЛАス".as_bytes();
        for cut in 0..=text.len() {
            let mut filter = BorderProbeInput {
                awaiting_da1: true,
                until: Some(now),
                ..Default::default()
            };
            let mut out = filter.feed(&text[..cut]);
            out.extend(filter.feed(&text[cut..]));
            assert_eq!(out, text, "cut {cut}");
            assert!(filter.feed(b"\x1b").is_empty());
            assert_eq!(filter.expire(now), b"\x1b");
            assert_eq!(filter.feed(b"\x1b"), b"\x1b");
        }
    }
}
