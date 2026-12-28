//! Passthrough's stdin router: finds the prefix chords in the pane's input,
//! whether the host types them as bytes, as `CSI u` (kitty keyboard
//! protocol) or as `CSI 27;m;c~` (modifyOtherKeys). Everything that is not
//! part of a chord reaches the pane unchanged and in order.

use super::*;
use std::time::Instant;

/// How long a lone ESC waits for the rest of a sequence.
const ESC_HOLD: Duration = Duration::from_millis(30);
/// How long a started sequence waits for its end.
const SEQUENCE_HOLD: Duration = Duration::from_millis(150);
/// Longest CSI sequence read as one unit.
const CSI_MAX: usize = 64;
/// Longest string sequence (OSC, DCS, APC) kept whole past a pending prefix.
const STRING_MAX: usize = 4096;

/// Modifier bits of a key report, lock states excluded.
const SHIFT: u32 = 1;
const ALT: u32 = 2;
const CTRL: u32 = 4;
/// Caps lock and num lock: state, not chord.
const LOCKS: u32 = 64 | 128;
/// Key event types.
const RELEASE: u32 = 3;
const REPEAT: u32 = 2;

/// What the router carries between reads.
#[derive(Debug, Default)]
pub(super) struct KeyState {
    /// The start of a sequence whose end has not arrived.
    held: Vec<u8>,
    held_since: Option<Instant>,
    /// Keys whose press the client took: their release is taken too.
    consumed: Vec<u32>,
}

impl KeyState {
    #[cfg(test)]
    pub(super) fn holding(&self) -> bool {
        !self.held.is_empty()
    }
}

/// How a key report spelled its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `CSI code u`
    Unicode,
    /// `CSI 27;m;code~`
    Other,
    /// `CSI 1;m A` and the like.
    Letter(u8),
    /// `CSI n;m~`
    Tilde,
}

#[derive(Debug, Clone, Copy)]
struct Key {
    form: Form,
    code: u32,
    mods: u32,
    event: u32,
    /// The character the key produced with its modifiers, when reported.
    typed: Option<u32>,
}

impl Key {
    /// Identity shared by a key's press and release.
    fn id(&self) -> u32 {
        match self.form {
            Form::Unicode | Form::Other => key_id(self.code),
            Form::Letter(byte) => 0x8000_0000 | u32::from(byte),
            Form::Tilde => 0x4000_0000 | self.code,
        }
    }

    /// The lock and modifier keys themselves.
    fn is_modifier(&self) -> bool {
        self.form == Form::Unicode && matches!(self.code, 57358..=57363 | 57441..=57454)
    }

    /// The chord this key types: its legacy byte, and whether Alt is held.
    fn chord(&self) -> Option<ChordKey> {
        if !matches!(self.form, Form::Unicode | Form::Other) {
            return None;
        }
        let alt = self.mods & ALT != 0;
        let rest = self.mods & !ALT;
        let code = match rest {
            CTRL => match u8::try_from(self.code).ok()? {
                letter if letter.is_ascii_alphabetic() => letter.to_ascii_lowercase() - b'a' + 1,
                b' ' | b'@' => 0,
                punct @ b'['..=b'_' => punct - b'@',
                _ => return None,
            },
            0 => u8::try_from(self.code).ok().filter(u8::is_ascii)?,
            SHIFT => {
                // modifyOtherKeys reports the shifted character itself.
                let code = match (self.typed, self.form) {
                    (Some(typed), _) => typed,
                    (None, Form::Unicode) => {
                        // `CSI u` names the unshifted key, whose shifted
                        // character depends on the layout; a code that is
                        // already a shifted character stands for itself.
                        let code = u8::try_from(self.code).ok()?;
                        if code.is_ascii_digit() || b"`-=[]\\;',./".contains(&code) {
                            return None;
                        }
                        u32::from(code.to_ascii_uppercase())
                    }
                    (None, _) => self.code,
                };
                u8::try_from(code).ok().filter(u8::is_ascii)?
            }
            _ => return None,
        };
        Some(ChordKey { key: code, alt })
    }
}

/// The key code a legacy byte is typed with.
fn byte_code(byte: u8) -> u32 {
    match byte {
        0 => u32::from(b' '),
        1..=26 => u32::from(byte + b'a' - 1),
        _ => key_id(u32::from(byte)),
    }
}

fn key_id(code: u32) -> u32 {
    u8::try_from(code).map_or(code, |byte| u32::from(byte.to_ascii_lowercase()))
}

/// One unit of the input.
#[derive(Debug, Clone, Copy)]
enum Unit {
    Byte,
    Key(Key, usize),
    /// A report or sequence that is no key.
    Report(usize),
    PasteStart(usize),
    /// ESC and a printable after a pending prefix.
    Alt(u8),
    /// More bytes are needed.
    Partial,
}

/// The unit `data` starts with. After a pending prefix every sequence is
/// kept whole; otherwise only one that may still be a key waits for more.
fn scan(data: &[u8], prefix_pending: bool) -> Unit {
    if data[0] != 0x1b {
        return Unit::Byte;
    }
    let Some(&second) = data.get(1) else {
        return Unit::Partial;
    };
    match second {
        b'[' => scan_csi(data, prefix_pending),
        b'O' if prefix_pending => match data.get(2) {
            Some(_) => Unit::Report(3),
            None => Unit::Partial,
        },
        b']' | b'P' | b'_' if prefix_pending => scan_string(data, second),
        b'<' => Unit::Byte,
        _ if prefix_pending && second.is_ascii_graphic() => Unit::Alt(second),
        _ => Unit::Byte,
    }
}

fn scan_string(data: &[u8], kind: u8) -> Unit {
    let Some(&first) = data.get(2) else {
        return Unit::Partial;
    };
    let opens = match kind {
        b']' => first.is_ascii_digit(),
        b'_' => first == b'G',
        _ => first.is_ascii_digit() || b">!$+".contains(&first),
    };
    if !opens {
        return Unit::Alt(kind);
    }
    for at in 2..data.len() {
        if data[at] == 0x07 && kind == b']' {
            return Unit::Report(at + 1);
        }
        if data[at] == 0x1b && data.get(at + 1) == Some(&b'\\') {
            return Unit::Report(at + 2);
        }
    }
    if data.len() < STRING_MAX {
        Unit::Partial
    } else {
        Unit::Report(data.len())
    }
}

fn scan_csi(data: &[u8], prefix_pending: bool) -> Unit {
    let body = &data[2..];
    let private = matches!(body.first(), Some(b'?' | b'<' | b'>' | b'='));
    // X10 mouse: three raw bytes follow.
    if body.first() == Some(&b'M') {
        return match data.len() {
            6.. => Unit::Report(6),
            _ if prefix_pending => Unit::Partial,
            len => Unit::Report(len),
        };
    }
    let Some(at) = body.iter().position(|b| !(0x20..=0x3f).contains(b)) else {
        return if data.len() >= CSI_MAX || (private && !prefix_pending) {
            Unit::Report(data.len())
        } else {
            Unit::Partial
        };
    };
    let last = body[at];
    let len = at + 3;
    if !(0x40..=0x7e).contains(&last) {
        // Not a CSI after all: what preceded this byte goes as it is.
        return Unit::Report(len - 1);
    }
    if private || len > CSI_MAX {
        return Unit::Report(len);
    }
    let params = &body[..at];
    if last == b'~' && params == b"200" {
        return Unit::PasteStart(len);
    }
    key_of(params, last).map_or(Unit::Report(len), |key| Unit::Key(key, len))
}

/// The key a `CSI params final` report names, if it is one.
fn key_of(params: &[u8], last: u8) -> Option<Key> {
    let text = std::str::from_utf8(params).ok()?;
    let fields: Vec<Vec<Option<u32>>> = text
        .split(';')
        .map(|field| {
            field
                .split(':')
                .map(|part| match part {
                    "" => Ok(None),
                    part => part.parse().map(Some),
                })
                .collect::<Result<_, _>>()
        })
        .collect::<Result<_, std::num::ParseIntError>>()
        .ok()?;
    let part = |field: usize, sub: usize| fields.get(field)?.get(sub).copied().flatten();
    let mods = part(1, 0).unwrap_or(1).saturating_sub(1) & !LOCKS;
    let event = part(1, 1).unwrap_or(1);
    let (form, code, typed) = match last {
        b'u' if fields.len() <= 3 => (
            Form::Unicode,
            part(0, 0)?,
            part(2, 0).or_else(|| part(0, 1).filter(|_| mods & SHIFT != 0)),
        ),
        b'~' if part(0, 0) == Some(27) && fields.len() == 3 => (Form::Other, part(2, 0)?, None),
        b'~' if fields.len() <= 2 => (Form::Tilde, part(0, 0)?, None),
        b'A'..=b'F' | b'H' | b'P' | b'Q' | b'S' | b'Z'
            if matches!(part(0, 0), None | Some(1)) && fields.len() <= 2 =>
        {
            (Form::Letter(last), 1, None)
        }
        _ => return None,
    };
    Some(Key {
        form,
        code,
        mods,
        event,
        typed,
    })
}

/// Whether `bytes` type the detach chord, for a client with no daemon to
/// route them to. `pending` is a prefix already typed.
pub(super) fn types_detach(bytes: &[u8], prefix: u8, mut pending: bool) -> bool {
    let mut at = 0;
    while at < bytes.len() {
        let (typed, len) = match scan(&bytes[at..], pending) {
            Unit::Byte => (Some(Some(ChordKey::plain(bytes[at]))), 1),
            Unit::Key(key, len) if key.event != RELEASE && !key.is_modifier() => {
                (Some(key.chord()), len)
            }
            Unit::Key(_, len) | Unit::Report(len) => (None, len),
            Unit::Alt(_) => (Some(None), 2),
            // A paste body is text, never a chord.
            Unit::PasteStart(len) => {
                let body = &bytes[at + len..];
                let end = body.windows(PASTE_END.len()).position(|w| w == PASTE_END);
                (
                    None,
                    len + end.map_or(body.len(), |end| end + PASTE_END.len()),
                )
            }
            Unit::Partial => return false,
        };
        at += len;
        let Some(chord) = typed else { continue };
        let key = chord.filter(|chord| !chord.alt).map(|chord| chord.key);
        if pending && key == Some(b'd') {
            return true;
        }
        pending = !pending && key == Some(prefix);
    }
    false
}

impl Session {
    /// Route one stdin burst through the prefix scanner and the chunked
    /// forwarder. Returns true if the burst detached.
    pub(super) fn route_bytes(&mut self, bytes: &[u8]) -> bool {
        let mut data = std::mem::take(&mut self.keys.held);
        data.extend_from_slice(bytes);
        self.keys.held_since = None;
        let mut to_send: Vec<u8> = Vec::with_capacity(data.len());
        let mut at = 0;
        let mut detached = false;
        while at < data.len() && !detached {
            // A paste body is text, never a chord, and is never held.
            let unit = if self.paste.in_paste {
                self.paste.observe(data[at]);
                to_send.push(data[at]);
                at += 1;
                continue;
            } else {
                scan(&data[at..], self.prefix_pending)
            };
            let len = match unit {
                Unit::Partial => {
                    self.keys.held = data[at..].to_vec();
                    self.keys.held_since = Some(Instant::now());
                    break;
                }
                Unit::Byte => 1,
                Unit::Alt(_) => 2,
                Unit::Key(_, len) | Unit::Report(len) | Unit::PasteStart(len) => len,
            };
            let raw = &data[at..at + len];
            at += len;
            raw.iter().for_each(|&byte| self.paste.observe(byte));
            detached = self.route_unit(unit, raw, &mut to_send);
        }
        self.send_input(&mut to_send);
        detached
    }

    fn route_unit(&mut self, unit: Unit, raw: &[u8], to_send: &mut Vec<u8>) -> bool {
        match unit {
            Unit::Byte => self.route_byte(raw[0], to_send),
            Unit::Key(key, _) => self.route_key(key, raw, to_send),
            // A paste opener cancels the pending prefix (tmux's rule);
            // the marker forwards as the pane's framing.
            Unit::PasteStart(_) => {
                self.prefix_pending = false;
                self.prefix_utf8 = None;
                self.resize_mode = false;
                to_send.extend_from_slice(raw);
                false
            }
            // An Alt chord: bound runs, unbound is consumed.
            Unit::Alt(key) => {
                self.prefix_pending = false;
                self.consume(u32::from(key));
                self.send_input(to_send);
                self.run_chord(ChordKey { key, alt: true }, raw, to_send)
            }
            // Reports are not keys: they pass a pending chord whole.
            Unit::Report(_) => {
                // An SS3 key after the prefix is consumed, unbound.
                if self.prefix_pending && raw.starts_with(b"\x1bO") {
                    self.prefix_pending = false;
                } else {
                    to_send.extend_from_slice(raw);
                }
                false
            }
            Unit::Partial => false,
        }
    }

    fn route_byte(&mut self, byte: u8, to_send: &mut Vec<u8>) -> bool {
        if self.resize_mode {
            self.resize_mode = false;
            if matches!(byte, b'q' | b'\r') {
                return false;
            }
        }
        let Some(byte) = self.prefix_chord_byte(byte) else {
            return false;
        };
        if self.prefix_pending {
            self.prefix_pending = false;
            if byte == self.prefix {
                // prefix prefix: forward the prefix byte itself
                // (tmux's rule for typing a literal C-b).
                self.release_to_pane(byte_code(byte));
                to_send.push(byte);
                return false;
            }
            self.consume(byte_code(byte));
            self.send_input(to_send);
            // A lone ESC is no chord.
            byte != 0x1b && self.run_chord(ChordKey::plain(byte), &[], to_send)
        } else if byte == self.prefix {
            self.prefix_pending = true;
            self.consume(byte_code(byte));
            false
        } else {
            self.release_to_pane(byte_code(byte));
            to_send.push(byte);
            false
        }
    }

    fn route_key(&mut self, key: Key, raw: &[u8], to_send: &mut Vec<u8>) -> bool {
        let taken = self.keys.consumed.contains(&key.id());
        if key.event == RELEASE {
            if taken {
                self.keys.consumed.retain(|&id| id != key.id());
            } else {
                to_send.extend_from_slice(raw);
            }
            return false;
        }
        if key.is_modifier() {
            to_send.extend_from_slice(raw);
            return false;
        }
        let arrow = matches!(key.form, Form::Letter(b'A'..=b'D')) && key.mods == 0;
        if self.resize_mode {
            if let (true, Form::Letter(direction)) = (arrow, key.form) {
                self.consume(key.id());
                self.send_input(to_send);
                self.resize_step_cmd(direction);
                return false;
            }
            self.resize_mode = false;
            if key.chord().is_some_and(|chord| {
                !chord.alt && matches!(chord.key, b'q' | b'\r') && key.mods == 0
            }) {
                self.consume(key.id());
                return false;
            }
        }
        // A held key repeating is still the press the client took.
        if key.event == REPEAT && taken {
            return false;
        }
        let chord = key.chord();
        let is_prefix = chord.is_some_and(|c| !c.alt && c.key == self.prefix);
        if self.prefix_pending {
            self.prefix_pending = false;
            if is_prefix {
                self.release_to_pane(key.id());
                to_send.extend_from_slice(raw);
                return false;
            }
            self.consume(key.id());
            self.send_input(to_send);
            if arrow {
                self.cycle_pane();
                return false;
            }
            chord.is_some_and(|chord| self.run_chord(chord, raw, to_send))
        } else if is_prefix {
            self.prefix_pending = true;
            self.consume(key.id());
            false
        } else {
            self.release_to_pane(key.id());
            to_send.extend_from_slice(raw);
            false
        }
    }

    /// The pane got this key's press, so its release is the pane's too.
    fn release_to_pane(&mut self, id: u32) {
        self.keys.consumed.retain(|&taken| taken != id);
    }

    fn consume(&mut self, id: u32) {
        if !self.keys.consumed.contains(&id) {
            self.keys.consumed.push(id);
        }
    }

    /// Send what was typed so far, before a chord that acts on the pane.
    fn send_input(&mut self, to_send: &mut Vec<u8>) {
        // A held-dead focused pane takes no bytes: the daemon answers every
        // send-keys to it with the NotStartedError %error, and the pane's
        // own PTY write would echo the bytes into its frozen screen either
        // way. Drop the run (the user sees the (exited N) status cue and a
        // respawn hint instead of their typing polluting the frozen view);
        // prefix chords route before this, so detach/respawn still work.
        if self.exited.is_none() {
            self.send_chunked(to_send);
        }
        to_send.clear();
    }

    /// Release a held partial sequence once its wait is over.
    pub(super) fn flush_expired_keys(&mut self, now: Instant) {
        let bound = if self.keys.held.len() > 1 {
            SEQUENCE_HOLD
        } else {
            ESC_HOLD
        };
        if self
            .keys
            .held_since
            .is_some_and(|since| now.duration_since(since) >= bound)
        {
            self.flush_keys();
        }
    }

    /// Release a held partial sequence as it stands.
    pub(super) fn flush_keys(&mut self) {
        let held = std::mem::take(&mut self.keys.held);
        self.keys.held_since = None;
        if held.is_empty() {
            return;
        }
        held.iter().for_each(|&byte| self.paste.observe(byte));
        let mut to_send = Vec::new();
        match held[..] {
            // ESC, or a key sequence's opener, after the prefix is consumed.
            [0x1b] | [0x1b, b'[' | b'O'] if self.prefix_pending => self.prefix_pending = false,
            [0x1b, key] if self.prefix_pending => {
                self.prefix_pending = false;
                self.run_chord(ChordKey { key, alt: true }, &[], &mut to_send);
            }
            _ => {
                self.resize_mode = false;
                to_send.extend_from_slice(&held);
            }
        }
        self.send_input(&mut to_send);
    }

    /// The command a chord key runs after the prefix. Returns true when it
    /// detaches.
    fn run_chord(&mut self, chord: ChordKey, raw: &[u8], to_send: &mut Vec<u8>) -> bool {
        if chord.alt {
            if let Some(key) = self.management_command(chord) {
                self.passthrough_management(key);
            }
            return false;
        }
        let byte = chord.key;
        if byte == self.prefix {
            to_send.extend_from_slice(raw);
            return false;
        }
        // The reload chord matches by byte BEFORE the fixed
        // command table: it is configurable, so it cannot be a
        // static table arm, and the default (C-r, 0x12) does not
        // collide with respawn (`r`, 0x72).
        if byte == self.reload_key && byte != b'd' {
            self.reload_config();
            return false;
        }
        // The management chords match by byte BEFORE the fixed
        // command table: they are configurable, so they cannot be
        // static arms, and the defaults (`%`, `"`, `x`, `c`) are
        // consumed unbound by the table today.
        if let Some(key) = self.management_command(ChordKey::plain(byte)) {
            self.passthrough_management(key);
            return false;
        }
        // The resize chord: a sticky mode — arrows adjust
        // the focused pane's edges until Enter/Escape/q.
        if ChordKey::plain(byte) == self.management.resize {
            self.enter_resize_mode();
            return false;
        }
        // The help chord: the bindings panel, printed as
        // plain text (passthrough has no overlay surface;
        // the pane's next output redraws over it).
        if ChordKey::plain(byte) == self.management.help {
            self.show_help();
            return false;
        }
        match prefix_command(byte) {
            PrefixKey::Detach => return true,
            PrefixKey::CyclePane => self.cycle_pane(),
            PrefixKey::NextWindow => self.switch_window(1),
            PrefixKey::PrevWindow => self.switch_window(-1),
            PrefixKey::NextSession => self.switch_session(1),
            PrefixKey::PrevSession => self.switch_session(-1),
            PrefixKey::None => {}
        }
        false
    }
}
