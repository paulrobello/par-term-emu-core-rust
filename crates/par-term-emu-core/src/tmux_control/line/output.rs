//! Pane output, damage, and flow-control notifications.

use crate::tmux_control::TmuxNotification;

pub(super) fn parse_output(args: &[u8]) -> Option<TmuxNotification> {
    let mut parts = args.splitn(2, |&b| b == b' ');
    let pane_id = String::from_utf8_lossy(parts.next()?).into_owned();
    // The optional `gen=<u64>` second token (card 01a205ba): the chunk's
    // damage generation, stamped by a same-vintage daemon for the attach
    // client's replay fence. Recognized only when the token after the
    // pane id is exactly `gen=` + digits; output data that itself begins
    // with such text misparses (accepted — the same-binary pairing is
    // the deployment model, docs/MUX.md).
    let (generation, data) = match parts.next() {
        None => (None, Vec::new()),
        Some(rest) => {
            let (token, data) = match rest.iter().position(|&b| b == b' ') {
                Some(at) => (&rest[..at], &rest[at + 1..]),
                None => (rest, &rest[rest.len()..]),
            };
            match token.strip_prefix(b"gen=").and_then(number::<u64>) {
                Some(generation) => (Some(generation), unescape_output(data)),
                None => (None, unescape_output(rest)),
            }
        }
    };

    Some(TmuxNotification::Output {
        pane_id,
        generation,
        data,
    })
}

/// An ASCII number token.
fn number<T: std::str::FromStr>(token: &[u8]) -> Option<T> {
    std::str::from_utf8(token).ok()?.parse().ok()
}

/// `%pane-damage <pane_id> <generation> [<start>-<end>…]` — the damage
/// report for the `%output` line immediately before it (0-based,
/// inclusive, viewport-relative rows; ascending). A line with no range
/// tokens parses as an empty set: the generation advanced, no viewport
/// row changed. `None` on any malformed token — an unparseable damage
/// line degrades to no notification, and its `%output` still applied
/// (a consumer without damage info full-scans).
pub(super) fn parse_output_damage(args: &str) -> Option<TmuxNotification> {
    let mut parts = args.split_whitespace();
    let pane_id = parts.next()?.to_string();
    let generation = parts.next()?.parse().ok()?;
    let mut ranges = Vec::new();
    for token in parts {
        let (start, end) = token.split_once('-')?;
        let start = start.parse().ok()?;
        let end = end.parse().ok()?;
        if start > end {
            return None;
        }
        ranges.push((start, end));
    }
    Some(TmuxNotification::OutputDamage {
        pane_id,
        generation,
        ranges,
    })
}

/// Unescape tmux output data (octal escape sequences)
pub(in crate::tmux_control) fn unescape_output(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            // Check for octal escape sequence (\nnn)
            if i + 3 < bytes.len()
                && bytes[i + 1].is_ascii_digit()
                && bytes[i + 2].is_ascii_digit()
                && bytes[i + 3].is_ascii_digit()
            {
                // Parse three octal digits
                let octal_str = String::from_utf8_lossy(&bytes[i + 1..i + 4]);
                if let Ok(byte_val) = u8::from_str_radix(&octal_str, 8) {
                    result.push(byte_val);
                    i += 4;
                    continue;
                }
            }
            // Not a valid octal sequence, treat as literal backslash
            result.push(b'\\');
            i += 1;
        } else {
            result.push(bytes[i]);
            i += 1;
        }
    }

    result
}

pub(super) fn parse_extended_output(args: &[u8]) -> Option<TmuxNotification> {
    let mut parts = args.splitn(3, |&b| b == b' ');
    let pane_id = String::from_utf8_lossy(parts.next()?).into_owned();
    let delay_ms = number(parts.next()?)?;
    // tmux(1): `pane-id age ... : value` — arguments up to the first
    // lone `:` are for future use and ignored; the value follows the
    // `: ` separator. A line with no lone colon keeps the legacy
    // leading-`:`-stripped reading.
    let rest = parts.next()?;
    let data_part = if let Some(value) = rest.strip_prefix(b": ") {
        value
    } else if let Some(pos) = rest.windows(3).position(|w| w == b" : ") {
        &rest[pos + 3..]
    } else {
        rest.strip_prefix(b":").unwrap_or(rest)
    };

    Some(TmuxNotification::ExtendedOutput {
        pane_id,
        delay_ms,
        data: unescape_output(data_part),
    })
}

pub(super) fn parse_pause(args: &str) -> Option<TmuxNotification> {
    Some(TmuxNotification::Pause {
        pane_id: args.trim().to_string(),
    })
}

pub(super) fn parse_continue(args: &str) -> Option<TmuxNotification> {
    Some(TmuxNotification::Continue {
        pane_id: args.trim().to_string(),
    })
}
