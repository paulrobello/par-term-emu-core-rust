//! Color-related OSC sequence handling

use crate::color::Color;
use crate::terminal::{ColorThemeState, Terminal, FOLDED_SEMICOLON};

impl Terminal {
    /// Parse X11/xterm color specification to RGB tuple
    pub(crate) fn parse_color_spec(spec: &str) -> Option<(u8, u8, u8)> {
        let spec = spec.trim();

        // Both forms are ASCII; the byte slicing below depends on it.
        if spec.is_empty() || !spec.is_ascii() {
            return None;
        }

        // Format: rgb:RR/GG/BB (case-insensitive)
        if spec.to_lowercase().starts_with("rgb:") {
            let parts: Vec<&str> = spec[4..].split('/').collect();
            if parts.len() != 3 {
                return None;
            }

            let r = parse_color_part(parts[0])?;
            let g = parse_color_part(parts[1])?;
            let b = parse_color_part(parts[2])?;
            return Some((r, g, b));
        }

        // Format: #RRGGBB (case-insensitive)
        if spec.starts_with('#') && spec.len() == 7 {
            let r = parse_color_part(&spec[1..3])?;
            let g = parse_color_part(&spec[3..5])?;
            let b = parse_color_part(&spec[5..7])?;
            return Some((r, g, b));
        }

        None
    }
}

/// One colour component of 1 to 4 hex digits as 8 bits. A single digit is
/// scaled (`f` is full intensity), longer ones give their first two.
fn parse_color_part(part: &str) -> Option<u8> {
    // `from_str_radix` alone would accept a sign.
    if !(1..=4).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u8::from_str_radix(&part[..part.len().min(2)], 16).ok()?;
    Some(if part.len() == 1 { value * 17 } else { value })
}

/// The answer to an OSC 10/11/12 query, `None` for any other command.
fn color_query_reply(theme: &ColorThemeState, command: &str) -> Option<String> {
    let color = match command {
        "10" => theme.default_fg,
        "11" => theme.default_bg,
        "12" => theme.cursor_color,
        _ => return None,
    };
    // A named colour means the palette entry it is painted with.
    let (r, g, b) = match color {
        Color::Named(named) => theme.ansi_palette[named as usize].to_rgb(),
        color => color.to_rgb(),
    };
    Some(format!(
        "\x1b]{};rgb:{:04x}/{:04x}/{:04x}\x1b\\",
        command,
        u16::from(r) * 257,
        u16::from(g) * 257,
        u16::from(b) * 257
    ))
}

impl Terminal {
    /// What the program is answered when it queries a dynamic colour with
    /// OSC `command` ("10" foreground, "11" background, "12" cursor), for a
    /// host that asks without feeding the parser. `None` for other commands.
    pub fn dynamic_color_reply(&self, command: &str) -> Option<String> {
        color_query_reply(&self.theme, command)
    }
}

/// Parse an OSC 4/104 palette index operand, 0-255. Only the entries below
/// 16 change the rendered palette.
fn parse_palette_index(param: &[u8]) -> Option<u8> {
    std::str::from_utf8(param).ok()?.trim().parse().ok()
}

/// The theme slot an OSC 10/11/12 dynamic-color command addresses.
/// Unknown commands map to `None`, so the compiler-visible mapping here is
/// the only place a new dynamic-color command needs to be registered.
fn dynamic_color_slot<'a>(theme: &'a mut ColorThemeState, command: &str) -> Option<&'a mut Color> {
    match command {
        "10" => Some(&mut theme.default_fg),
        "11" => Some(&mut theme.default_bg),
        "12" => Some(&mut theme.cursor_color),
        _ => None,
    }
}

/// OSC 10/11/12 with at least one operand: `?` queries the slot, anything
/// else sets it (unless insecure sequences are disabled).
fn handle_dynamic_color(
    theme: &mut ColorThemeState,
    response: &mut Vec<u8>,
    disable_insecure_sequences: bool,
    command: &str,
    params: &[&[u8]],
) {
    let palette = theme.ansi_palette;
    let Some(slot) = dynamic_color_slot(theme, command) else {
        return;
    };
    let Some(data) = params.get(1).and_then(|p| std::str::from_utf8(p).ok()) else {
        return;
    };
    let data = data.trim();
    if data == "?" {
        // A named colour means the palette entry it is painted with.
        let (r, g, b) = match *slot {
            Color::Named(named) => palette[named as usize].to_rgb(),
            color => color.to_rgb(),
        };
        let r16 = (r as u16) * 257;
        let g16 = (g as u16) * 257;
        let b16 = (b as u16) * 257;
        let reply = format!(
            "\x1b]{};rgb:{:04x}/{:04x}/{:04x}\x1b\\",
            command, r16, g16, b16
        );
        response.extend_from_slice(reply.as_bytes());
        return;
    }
    if disable_insecure_sequences {
        return;
    }
    if let Some((r, g, b)) = Terminal::parse_color_spec(data) {
        *slot = Color::Rgb(r, g, b);
        // `dynamic_color_slot` accepts only 10, 11 and 12.
        if let Ok(code) = command.parse::<usize>() {
            theme.program_dynamic[code - 10] = true;
        }
    }
}

/// The operands of an OSC 4 or 104. vte keeps 16 parameters, so the OSC
/// guard folds the `;` past them into the last one as [`FOLDED_SEMICOLON`].
fn palette_operands<'a>(params: &'a [&'a [u8]]) -> impl Iterator<Item = &'a [u8]> {
    params
        .iter()
        .skip(1)
        .flat_map(|p| p.split(|&b| b == FOLDED_SEMICOLON))
}

/// OSC 4 (set ANSI palette entries): `4;index;colorspec`, any number of
/// pairs. A pair with a bad index or colour is skipped.
fn handle_palette_set(theme: &mut ColorThemeState, params: &[&[u8]]) {
    let mut operands = palette_operands(params);
    while let (Some(index), Some(colorspec)) = (operands.next(), operands.next()) {
        let Some(index) = parse_palette_index(index) else {
            continue;
        };
        let Some((r, g, b)) = std::str::from_utf8(colorspec)
            .ok()
            .and_then(Terminal::parse_color_spec)
        else {
            continue;
        };
        theme.program_palette.insert(index, (r, g, b));
        if let Some(entry) = theme.ansi_palette.get_mut(usize::from(index)) {
            *entry = Color::Rgb(r, g, b);
        }
    }
}

/// OSC 104 (reset ANSI palette): no operand or an empty first one resets all
/// entries, otherwise each named index. Each goes back to the host's
/// configured colour.
fn handle_palette_reset(theme: &mut ColorThemeState, params: &[&[u8]]) {
    if params.get(1).is_none_or(|p| p.is_empty()) {
        theme.ansi_palette = theme.configured_palette;
        theme.program_palette.clear();
        return;
    }
    for index in palette_operands(params).filter_map(parse_palette_index) {
        theme.program_palette.remove(&index);
        let index = usize::from(index);
        if let Some(entry) = theme.ansi_palette.get_mut(index) {
            *entry = theme.configured_palette[index];
        }
    }
}

/// OSC 4/104 (palette), OSC 10/11/12 (dynamic colors, query or set),
/// OSC 110/111/112 (reset dynamic colors to the host's, else a new
/// terminal's).
///
/// Capability boundary (ARC-002): takes the color theme, the reply buffer,
/// and the insecure-sequence policy flag rather than `&mut Terminal`.
pub(crate) fn handle_osc_color(
    theme: &mut ColorThemeState,
    response: &mut Vec<u8>,
    disable_insecure_sequences: bool,
    command: &str,
    params: &[&[u8]],
) {
    match command {
        "4" if !disable_insecure_sequences && params.len() >= 3 => {
            handle_palette_set(theme, params);
        }
        "104" if !disable_insecure_sequences => handle_palette_reset(theme, params),
        "10" | "11" | "12" if params.len() >= 2 => {
            handle_dynamic_color(theme, response, disable_insecure_sequences, command, params);
        }
        "110" if !disable_insecure_sequences => {
            theme.program_dynamic[0] = false;
            theme.default_fg = theme
                .configured_fg
                .unwrap_or_else(|| ColorThemeState::default().default_fg);
        }
        "111" if !disable_insecure_sequences => {
            theme.program_dynamic[1] = false;
            theme.default_bg = theme
                .configured_bg
                .unwrap_or_else(|| ColorThemeState::default().default_bg);
        }
        "112" if !disable_insecure_sequences => {
            theme.program_dynamic[2] = false;
            theme.cursor_color = theme
                .configured_cursor
                .unwrap_or_else(|| ColorThemeState::default().cursor_color);
        }
        _ => {}
    }
}
