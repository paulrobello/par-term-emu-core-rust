//! Buffer, capture, color, and daemon-info command parsers.

use super::*;
use unicode_segmentation::UnicodeSegmentation as _;

pub(super) fn parse_capture_pane(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-t", "-S", "-E"]);
    // `-p` (print) is what the reply always does.
    reject_leftovers(&a, &["-e", "-p"])?;
    let pane = a.pane("-t")?;
    // tmux's `-S`/`-E` select a start/end line; the raw offsets are
    // kept as-is (negative counts back from the screen top into
    // history) and the server-side adapter resolves them against
    // the combined scrollback+screen buffer.
    let start_line = capture_offset(&a, "-S")?;
    let end_line = capture_offset(&a, "-E")?;
    check_range_order(a.name, start_line, end_line)?;
    // `-e` is valueless (tmux's "include escape sequences").
    let escape = a.has_flag("-e");
    Ok(MuxCommand::CapturePane {
        pane,
        start_line,
        end_line,
        escape,
    })
}

/// A `-S`/`-E` line offset: an integer, or `-` for tmux's "start of history"
/// (`-S`) and "end of screen" (`-E`), which resolve against the buffer by
/// clamping. Anything else is a usage error naming the raw value.
fn capture_offset(a: &Args<'_>, flag: &str) -> Result<Option<i64>, String> {
    a.valued_flag(flag)?
        .map(|raw| {
            parse_capture_offset(&raw, flag)
                .ok_or_else(|| format!("{}: invalid {flag}: {raw}", a.name))
        })
        .transpose()
}

/// The grammar `capture-pane` and `wait-output` share for one offset.
fn parse_capture_offset(raw: &str, flag: &str) -> Option<i64> {
    match raw {
        "-" if flag == "-S" => Some(i64::MIN),
        "-" => Some(i64::MAX),
        _ => raw.parse::<i64>().ok(),
    }
}

/// A range whose start lies past its end selects nothing; refuse it rather
/// than return one blank line.
fn check_range_order(name: &str, start: Option<i64>, end: Option<i64>) -> Result<(), String> {
    match (start, end) {
        (Some(start), Some(end)) if start > end => {
            Err(format!("{name}: -S {start} is after -E {end}"))
        }
        _ => Ok(()),
    }
}

/// `wait-output -t <pane> (-m TEXT | -r REGEX) [-T ms] [-S start] [-E end]`.
/// Read through [`split_leading_flags`] so a quoted pattern containing
/// spaces or flag-like words stays one value.
pub(super) fn parse_wait_output(a: &Args<'_>) -> Result<MuxCommand, String> {
    use LeadingFlag::Valued;
    let lead = split_leading_flags(
        a.line,
        a.name,
        &[
            Valued("-t"),
            Valued("-m"),
            Valued("-r"),
            Valued("-T"),
            Valued("-S"),
            Valued("-E"),
        ],
    )?;
    if !lead.tail.is_empty() {
        return Err(format!("{}: unexpected argument {:?}", a.name, lead.tail));
    }
    let raw = match lead.value("-t") {
        None => return Err(format!("{} requires -t", a.name)),
        Some("") => return Err(format!("{}: -t requires a non-empty name", a.name)),
        Some(raw) => raw,
    };
    let pane = Target::parse(raw).map_err(|_| format!("invalid pane target: {raw}"))?;
    let pattern = match (lead.value("-m"), lead.value("-r")) {
        (Some(_), Some(_)) => return Err(format!("{}: -m and -r are exclusive", a.name)),
        (None, None) => return Err(format!("{} requires -m TEXT or -r REGEX", a.name)),
        (Some(""), None) | (None, Some("")) => {
            return Err(format!("{}: the pattern must be non-empty", a.name))
        }
        (Some(text), None) => OutputPattern::Substring(text.to_string()),
        (None, Some(re)) => {
            regex::Regex::new(re).map_err(|err| format!("{}: invalid -r: {err}", a.name))?;
            OutputPattern::Regex(re.to_string())
        }
    };
    let line_offset = |flag: &str| -> Result<Option<i64>, String> {
        lead.value(flag)
            .map(|raw| {
                parse_capture_offset(raw, flag)
                    .ok_or_else(|| format!("{}: invalid {flag}: {raw}", a.name))
            })
            .transpose()
    };
    let timeout_ms = lead
        .value("-T")
        .map(|raw| {
            raw.parse::<u64>()
                .map_err(|_| format!("{}: invalid -T milliseconds: {raw}", a.name))
        })
        .transpose()?;
    let (start_line, end_line) = (line_offset("-S")?, line_offset("-E")?);
    check_range_order(a.name, start_line, end_line)?;
    Ok(MuxCommand::WaitOutput {
        pane,
        pattern,
        timeout_ms,
        start_line,
        end_line,
    })
}

pub(super) fn parse_set_buffer(a: &Args<'_>) -> Result<MuxCommand, String> {
    // `-H` carries the payload as hex bytes, one byte per token — the same
    // form `send-keys -H` uses. The control wire is line-delimited, so
    // content containing a newline cannot ride the positional form in ANY
    // quoting; hex is the byte-exact escape hatch (clipboard sync).
    // Only a LEADING `-H` selects hex: a positional payload may contain the
    // word (`set-buffer 'grep -H x'`).
    if let Some(("-H", tokens)) = a.args.split_first().map(|(f, t)| (*f, t)) {
        if tokens.is_empty() {
            return Err("set-buffer -H requires a payload".to_string());
        }
        let mut bytes = Vec::with_capacity(tokens.len());
        for token in tokens {
            let digits = token.strip_prefix("0x").unwrap_or(token);
            let byte =
                u8::from_str_radix(digits, 16).map_err(|_| format!("invalid hex byte: {token}"))?;
            bytes.push(byte);
        }
        let content = String::from_utf8(bytes)
            .map_err(|_| "set-buffer -H payload is not UTF-8".to_string())?;
        if content.is_empty() {
            return Err("set-buffer requires content".to_string());
        }
        return Ok(MuxCommand::SetBuffer { content });
    }
    // Positional form: the payload is the rest of the line read through
    // the quoting grammar (the same bounded `shell_split` send-keys
    // payloads use), so `'a b'` and `a b` both store `a b` and an embedded
    // quote rides the close-escape-reopen idiom. Previously the raw
    // whitespace-split tokens were joined, which kept the quotes and could
    // never carry a newline.
    let words = shell_split(a.line);
    let content = words[1..].join(" ");
    if content.is_empty() {
        return Err("set-buffer requires content".to_string());
    }
    Ok(MuxCommand::SetBuffer { content })
}

/// `rrggbb` (exactly six hex digits, case-insensitive) — the color form
/// `set-client-colors` accepts. No leading `#`: the control wire is
/// whitespace-split, and a `#` would read as a comment in some shells'
/// history expansions clients paste from.
pub(super) fn parse_hex_color(raw: &str, flag: &str) -> Result<(u8, u8, u8), String> {
    if raw.len() != 6 || !raw.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "set-client-colors: {flag} expects rrggbb, got: {raw}"
        ));
    }
    let byte = |i: usize| u8::from_str_radix(&raw[i..i + 2], 16).expect("validated hex pair");
    Ok((byte(0), byte(2), byte(4)))
}

pub(super) fn parse_set_client_cell_borders(a: &Args<'_>) -> Result<MuxCommand, String> {
    let report = match a.args {
        ["-c"] => None,
        ["-t", pane, "-f", list] if !list.starts_with('-') => {
            let features = list
                .parse::<par_term_emu_core::cell_borders::CellBorderFeatures>()
                .unwrap();
            if features.is_empty() {
                return Err("set-client-cell-borders: no recognized features".into());
            }
            let id = pane
                .strip_prefix('%')
                .and_then(|id| id.parse().ok())
                .map(PaneId)
                .ok_or("expected %PANE")?;
            Some((id, features))
        }
        _ => return Err("usage: set-client-cell-borders -t %PANE -f FEATURES or -c".into()),
    };
    Ok(MuxCommand::SetClientCellBorders { report })
}

pub(super) fn parse_set_client_graphics(a: &Args<'_>) -> Result<MuxCommand, String> {
    let report = match a.args {
        ["-c"] => None,
        ["-t", pane, state @ ("on" | "off")] => {
            let id = pane
                .strip_prefix('%')
                .and_then(|id| id.parse().ok())
                .map(PaneId)
                .ok_or("expected %PANE")?;
            Some((id, *state == "on"))
        }
        _ => return Err("usage: set-client-graphics -t %PANE on|off or -c".into()),
    };
    Ok(MuxCommand::SetClientGraphics { report })
}

pub(super) fn parse_set_client_colors(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-f", "-b"]);
    reject_leftovers(&a, &[])?;
    let fg = match a.valued_flag("-f")? {
        Some(raw) => Some(parse_hex_color(&raw, "-f")?),
        None => None,
    };
    let bg = match a.valued_flag("-b")? {
        Some(raw) => Some(parse_hex_color(&raw, "-b")?),
        None => None,
    };
    if fg.is_none() && bg.is_none() {
        return Err("set-client-colors requires -f and/or -b rrggbb".to_string());
    }
    Ok(MuxCommand::SetClientColors { fg, bg })
}

pub(super) fn parse_show_buffer(a: &Args<'_>) -> Result<MuxCommand, String> {
    reject_leftovers(a, &[])?;
    Ok(MuxCommand::ShowBuffer)
}

pub(super) fn parse_paste_buffer(a: &Args<'_>) -> Result<MuxCommand, String> {
    let a = a.with_value_flags(&["-t"]);
    reject_leftovers(&a, &[])?;
    Ok(MuxCommand::PasteBuffer {
        pane: a.pane("-t")?,
    })
}

pub(super) fn parse_version(a: &Args<'_>) -> Result<MuxCommand, String> {
    reject_leftovers(a, &[])?;
    Ok(MuxCommand::Version)
}

/// `doctor`: no arguments; the daemon probes its own attribution.
pub(super) fn parse_doctor(a: &Args<'_>) -> Result<MuxCommand, String> {
    reject_leftovers(a, &[])?;
    Ok(MuxCommand::Doctor)
}

/// `list-commands [-J]`: `-J` selects the JSON schema reply. tmux's own
/// `-F format` is not taken: the reply rows have no format variables.
pub(super) fn parse_list_commands(a: &Args<'_>) -> Result<MuxCommand, String> {
    for word in a.args {
        if *word != "-J" {
            return Err(format!("{}: unknown flag {word}", a.name));
        }
    }
    Ok(MuxCommand::ListCommands {
        schema: a.has_flag("-J"),
    })
}

/// cap: Characters of a `show-notification` title (herdr's 80); longer is truncated.
pub const NOTIFICATION_TITLE_MAX: usize = 80;

/// cap: Characters of a `show-notification` body (herdr's 240); longer is truncated.
pub const NOTIFICATION_BODY_MAX: usize = 240;

/// `show-notification [-b body] [--] <title>`: the title is the rest of
/// the line (one quoted word is unquoted, like `agent-prompt`'s text), so
/// a title starting with `-` follows `--`. Control characters fold to
/// spaces and both fields are trimmed and truncated to their caps.
pub(super) fn parse_show_notification(a: &Args<'_>) -> Result<MuxCommand, String> {
    use LeadingFlag::Valued;
    let lead = split_leading_flags(a.line, a.name, &[Valued("-b")])?;
    let raw = unquote_lone_quoted_word(lead.tail);
    // IMP-004: the cut is at a grapheme-cluster boundary at or before the
    // cap — `chars().take(cap)` split the 80th code point out of a ZWJ
    // family emoji and rendered a dangling joiner in every toast. One
    // cluster longer than the cap itself rides whole rather than emptying
    // the field.
    let clean = |text: &str, max: usize| -> String {
        let folded: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let mut out = String::new();
        for cluster in folded.trim().graphemes(true) {
            if !out.is_empty() && out.chars().count() + cluster.chars().count() > max {
                break;
            }
            out.push_str(cluster);
        }
        out.trim_end().to_string()
    };
    let title = clean(&raw, NOTIFICATION_TITLE_MAX);
    if title.is_empty() {
        return Err(format!("{} requires a title", a.name));
    }
    let body = clean(lead.value("-b").unwrap_or_default(), NOTIFICATION_BODY_MAX);
    Ok(MuxCommand::ShowNotification { title, body })
}

/// `reload-config` takes no arguments — it always re-reads the canonical
/// config path; keeping it argument-free keeps the daemon's resolution
/// (env included) the single source of truth.
pub(super) fn parse_reload_config(a: &Args<'_>) -> Result<MuxCommand, String> {
    reject_leftovers(a, &[])?;
    Ok(MuxCommand::ReloadConfig)
}
