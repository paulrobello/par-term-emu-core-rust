//! `send-keys` payload grammar: key names, `-l` literals, `-H` hex bytes.

use super::*;

/// Map one send-keys token to its payload part (tmux key names,
/// `key-string.c`).
///
/// Two classes, on purpose:
/// - The control-byte names par-term's `escape_keys_for_tmux` emits for
///   bytes it has ALREADY encoded (`C-x`, `C-Space`, `Escape`, `BSpace`,
///   `Space`), plus `Enter` and `Tab`, stay raw bytes. Re-encoding them
///   against the pane's modes would double-encode par-term input (`C-c`
///   under modifyOtherKeys 2 would become `CSI 27;5;99~`).
/// - Navigation and function keys, which par-term never emits by name,
///   resolve to a key event that dispatch encodes against the pane's
///   DECCKM/kitty state, as tmux does (`input-keys.c`).
///
/// Unknown tokens are written literally, so passthrough text works without
/// quoting every word — except tokens carrying key-name grammar
/// ([`key_name_shaped`]), which are refused: a typo'd key name typed into
/// the pane is how agents send garbage. Ordinary words stay literal;
/// arbitrary text belongs in a quoted run or behind `-l`.
///
/// `C-`, `M-` and `S-` prefixes combine in any order, as in tmux. A key
/// carrying Alt or Shift, or Ctrl on a named key, is a key event too: the
/// shared encoder picks its bytes from the pane's modes.
pub(super) fn key_part(name: &str) -> Option<SendKeysPart> {
    let byte = |b: u8| Some(SendKeysPart::Bytes(vec![b]));
    let (mods, base) = split_modifiers(name)?;
    match (mods, base) {
        (0, "Enter") => return byte(0x0d),
        (0, "Tab") => return byte(0x09),
        (0, "Escape" | "Esc") => return byte(0x1b),
        (0, "BSpace") => return byte(0x7f),
        (0, "Space") => return byte(b' '),
        (modifiers::CTRL, "Space") => return byte(0x00),
        (modifiers::CTRL, _) => {
            if let Some(control) = control_byte(base) {
                return byte(control);
            }
        }
        _ => {}
    }
    if base == "BTab" {
        return Some(SendKeysPart::Key(TermKeyEvent::functional(
            TermKey::Tab,
            mods | modifiers::SHIFT,
        )));
    }
    if let Some(key) = named_key(base) {
        return Some(SendKeysPart::Key(TermKeyEvent::functional(key, mods)));
    }
    // A character key: Alt, with or without Ctrl. Ctrl alone was handled
    // above, and Shift is spelled by the character itself (`M-X`).
    if mods & modifiers::ALT == 0 || mods & modifiers::SHIFT != 0 {
        return None;
    }
    let mut chars = if base == "Space" { " " } else { base }.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if mods & modifiers::CTRL != 0 {
        if c == '?' {
            return Some(SendKeysPart::Key(TermKeyEvent::functional(
                TermKey::Backspace,
                modifiers::ALT,
            )));
        }
        if c != ' ' && control_byte(base).is_none() {
            return None;
        }
    }
    let shift = if c.is_ascii_uppercase() && mods & modifiers::CTRL == 0 {
        modifiers::SHIFT
    } else {
        0
    };
    Some(SendKeysPart::Key(TermKeyEvent::char_(c, mods | shift)))
}

/// Split `C-`/`M-`/`S-` prefixes off a key name. `None` for a repeated
/// prefix or one with nothing after it.
fn split_modifiers(name: &str) -> Option<(u8, &str)> {
    let mut mods = 0;
    let mut rest = name;
    loop {
        let (bit, tail) = match rest.as_bytes() {
            [b'C', b'-', ..] => (modifiers::CTRL, &rest[2..]),
            [b'M', b'-', ..] => (modifiers::ALT, &rest[2..]),
            [b'S', b'-', ..] => (modifiers::SHIFT, &rest[2..]),
            _ => return Some((mods, rest)),
        };
        if tail.is_empty() || mods & bit != 0 {
            return None;
        }
        mods |= bit;
        rest = tail;
    }
}

/// The control byte of `C-<base>`: a letter, one of `@ [ \ ] ^ _ ?`, a digit
/// `2`..`8`, or `/`.
fn control_byte(base: &str) -> Option<u8> {
    match *base.as_bytes() {
        [b'?' | b'8'] => Some(0x7f),
        [b'2'] => Some(0x00),
        [c @ b'3'..=b'7'] => Some(c - b'3' + 0x1b),
        [b'/'] => Some(0x1f),
        [c] if matches!(c.to_ascii_uppercase(), b'@'..=b'_') => Some(c & 0x1f),
        _ => None,
    }
}

/// The named keys that encode as key events.
fn named_key(name: &str) -> Option<TermKey> {
    Some(match name {
        "Enter" => TermKey::Enter,
        "Tab" => TermKey::Tab,
        "Escape" | "Esc" => TermKey::Escape,
        "BSpace" => TermKey::Backspace,
        "Up" => TermKey::Up,
        "Down" => TermKey::Down,
        "Right" => TermKey::Right,
        "Left" => TermKey::Left,
        "Home" => TermKey::Home,
        "End" => TermKey::End,
        "PageUp" | "PgUp" | "PPage" => TermKey::PageUp,
        "PageDown" | "PgDn" | "NPage" => TermKey::PageDown,
        "IC" | "Insert" => TermKey::Insert,
        "DC" | "Delete" => TermKey::Delete,
        "F1" => TermKey::F1,
        "F2" => TermKey::F2,
        "F3" => TermKey::F3,
        "F4" => TermKey::F4,
        "F5" => TermKey::F5,
        "F6" => TermKey::F6,
        "F7" => TermKey::F7,
        "F8" => TermKey::F8,
        "F9" => TermKey::F9,
        "F10" => TermKey::F10,
        "F11" => TermKey::F11,
        "F12" => TermKey::F12,
        _ => return None,
    })
}

/// A bare `0xNN` token: one raw byte, the form `escape_keys_for_tmux` uses
/// for high bytes.
pub(super) fn hex_byte_token(token: &str) -> Option<u8> {
    let digits = token.strip_prefix("0x")?;
    if digits.len() != 2 {
        return None;
    }
    u8::from_str_radix(digits, 16).ok()
}

/// Parse a send-keys payload into its parts (see [`key_part`]).
///
/// Three modes, mirroring tmux's contract:
/// - default: tokens are keys — quoted or bare words resolve through the key
///   table, `0xNN` tokens are raw bytes, anything else is literal text.
///   Tokens join with NOTHING between them; a space must be an explicit
///   `Space` key or live inside a quoted run (exactly how
///   `escape_keys_for_tmux` encodes spaces).
/// - `-l`: everything is literal text (quotes still resolved, no key
///   interpretation). Tokens also join with NOTHING between them — measured
///   on tmux 3.7c, `send-keys -l echo LEFT` types `echoLEFT`, so a space
///   must live inside a quoted run here too.
/// - `-H`: tokens are hex byte pairs, `0x` prefix optional.
/// - `--enter` (the exact leading or trailing word): append the Enter
///   byte (`\r`) after the payload — the one-shot "type a line and run
///   it" form (`send-keys -t %0 -l 'make check' --enter`). A `--enter`
///   anywhere else is payload text, not the flag.
///
/// IMP-007: a token that names no key but carries key-name grammar — a
/// `C-`/`M-`/`S-` prefix or an `F` number — is refused instead of typed
/// literally: it is a typo'd key name, and typing it into the pane is how
/// agents send garbage (`NoSuchKey`, `F99`, `C-xyz`, lone `C-`). Ordinary
/// words stay literal; text belongs in a quoted run or behind `-l`.
pub(super) fn key_name_shaped(token: &str) -> bool {
    if token.starts_with("C-") || token.starts_with("M-") || token.starts_with("S-") {
        return true;
    }
    let digits = token.strip_prefix('F').unwrap_or("");
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// No terminator is appended in any mode (beyond an explicit `--enter`).
pub(super) fn parse_send_keys_payload(raw: &str) -> Result<SendKeysPayload, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("send-keys requires a payload".to_string());
    }
    // Strip the `--enter` flag from either end before the mode split so
    // it never becomes payload text; a strip that fired sets `enter`,
    // which drives the append below.
    let mut enter = raw == "--enter";
    let raw = if enter {
        ""
    } else {
        match raw
            .strip_prefix("--enter ")
            .or_else(|| raw.strip_suffix(" --enter"))
        {
            Some(stripped) => {
                enter = true;
                stripped
            }
            None => raw,
        }
    };
    if raw.is_empty() {
        if enter {
            return Err("send-keys requires a payload alongside --enter".to_string());
        }
        return Err("send-keys requires a payload".to_string());
    }
    let (literal, hex, body) = match raw {
        "-l" | "-H" => return Err("send-keys requires a payload".to_string()),
        _ if let Some(rest) = raw.strip_prefix("-l ") => (true, false, rest),
        _ if let Some(rest) = raw.strip_prefix("-H ") => (false, true, rest),
        _ => (false, false, raw),
    };
    // One unquoted `--` ends the flags, as in tmux; alone it is text.
    let mut body = body.trim_start();
    let mut flags_ended = false;
    if let Some(rest) = body.strip_prefix("--") {
        if rest.starts_with(char::is_whitespace) && !rest.trim().is_empty() {
            body = rest.trim_start();
            flags_ended = true;
        }
    }
    // tmux flags this grammar does not read would be typed into the pane.
    if !literal && !hex && !flags_ended {
        if let Some(word @ ("-N" | "-X" | "-R" | "-K" | "-F" | "-M" | "-c")) =
            body.split_whitespace().next()
        {
            return Err(format!(
                "send-keys does not support {word}; use -l to type it as text"
            ));
        }
    }
    let tokens = shell_split(body);
    if tokens.is_empty() {
        return Err("send-keys requires a payload".to_string());
    }
    let mut out = SendKeysPayload::default();
    if hex {
        for token in &tokens {
            let digits = token.strip_prefix("0x").unwrap_or(token);
            let byte =
                u8::from_str_radix(digits, 16).map_err(|_| format!("invalid hex byte: {token}"))?;
            out.push_bytes(&[byte]);
        }
    } else if literal {
        for token in tokens {
            out.push_bytes(token.as_bytes());
        }
    } else {
        for token in tokens {
            if let Some(part) = key_part(&token) {
                out.push(part);
            } else if key_name_shaped(&token) {
                return Err(format!("unknown key: {token}"));
            } else if let Some(byte) = hex_byte_token(&token) {
                out.push_bytes(&[byte]);
            } else {
                out.push_bytes(token.as_bytes());
            }
        }
    }
    if enter {
        out.push_bytes(b"\r");
    }
    Ok(out)
}

#[cfg(test)]
mod control_byte_tests {
    use super::*;

    /// `C-2`…`C-8` and `C-/` name the bytes the shared key encoder sends.
    #[test]
    fn control_digit_and_slash_names_send_control_bytes() {
        let raw = "C-2 C-3 C-4 C-5 C-6 C-7 C-8 C-/";
        let payload = parse_send_keys_payload(raw).expect(raw);
        assert_eq!(
            payload.0,
            [SendKeysPart::Bytes(vec![
                0x00, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f, 0x7f, 0x1f
            ])]
        );
        let term = Terminal::new(80, 24);
        let alt = parse_send_keys_payload("C-M-/").expect("C-M-/");
        assert_eq!(alt.encode(|| &term), [0x1b, 0x1f]);
        for raw in ["C-0", "C-1", "C-9", "C-S-2", "C-S-/", "C-M-1"] {
            assert!(parse_send_keys_payload(raw).is_err(), "{raw}");
        }
    }
}

#[cfg(test)]
mod flag_word_tests {
    use super::*;

    fn bytes(raw: &str) -> Vec<u8> {
        let payload = parse_send_keys_payload(raw).expect(raw);
        payload
            .0
            .into_iter()
            .flat_map(|part| match part {
                SendKeysPart::Bytes(bytes) => bytes,
                SendKeysPart::Key(key) => panic!("{raw}: a key {key:?}"),
            })
            .collect()
    }

    /// R3-IMP-02: one unquoted leading `--` ends the flags, and a tmux flag
    /// this grammar does not read is refused rather than typed.
    #[test]
    fn tmux_flag_words_are_not_typed_into_the_pane() {
        assert_eq!(bytes("-l -- '-x y'"), b"-x y");
        assert_eq!(bytes("-- word"), b"word");
        assert_eq!(bytes("-- -N"), b"-N");
        assert_eq!(bytes("-l -- -- a"), b"--a");
        assert_eq!(bytes("-l --"), b"--");
        assert_eq!(bytes("--"), b"--");
        assert_eq!(bytes("-l '--' a"), b"--a");
        assert_eq!(bytes("-l -N 3"), b"-N3");
        assert_eq!(bytes("'-N' 3"), b"-N3");
        for raw in ["-N 3 z", "-X cancel", "-R", "-K x", "-F x", "-M", "-c x"] {
            let err = parse_send_keys_payload(raw).expect_err(raw);
            assert!(err.contains("-l"), "{raw}: {err}");
        }
    }
}
