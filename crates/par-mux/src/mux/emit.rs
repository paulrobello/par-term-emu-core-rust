//! Control-mode emitter: `TmuxNotification` values onto the wire.

use par_term_emu_core::tmux_control::TmuxNotification;

/// Current time as epoch seconds, used for notification timestamps.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Escape raw PTY bytes for a `%output` line.
///
/// tmux renders any byte that is not printable ASCII as a three-digit octal
/// escape, and escapes the backslash itself so decoding is unambiguous. The
/// parser in [`par_term_emu_core::tmux_control`] decodes exactly this form.
pub fn escape_output(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'\\' => out.push_str("\\134"),
            0x20..=0x7e => out.push(byte as char),
            other => {
                out.push('\\');
                out.push_str(&format!("{other:03o}"));
            }
        }
    }
    out
}

/// Text for a name-bearing field of a notification line. A name is the rest
/// of its line, and any process in a pane (a pane title) or any client (a
/// rename) can put control bytes in one: a newline forges a whole
/// notification for every client, and ESC or NUL reaches a client's
/// terminal live. Every control character is octal-escaped byte by byte,
/// the way `%output` escapes its payload, so none survives to the wire.
fn wire_text(text: &str) -> std::borrow::Cow<'_, str> {
    escape_controls(text, true)
}

/// [`wire_text`] for a reply body: a body is multi-line by design, so
/// `\n` is kept and every other control character is escaped.
fn wire_body(text: &str) -> std::borrow::Cow<'_, str> {
    escape_controls(text, false)
}

fn escape_controls(text: &str, escape_newline: bool) -> std::borrow::Cow<'_, str> {
    let hostile = |c: char| c.is_control() && (escape_newline || c != '\n');
    if !text.chars().any(hostile) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut utf8 = [0u8; 4];
    for c in text.chars() {
        if hostile(c) {
            for byte in c.encode_utf8(&mut utf8).bytes() {
                out.push_str(&format!("\\{byte:03o}"));
            }
        } else {
            out.push(c);
        }
    }
    std::borrow::Cow::Owned(out)
}

/// The optional trailing `source=`, `ws=` and `msg=` tokens of an
/// `%agent-state-changed` line, in wire order (see the field comments at the
/// call site for the compatibility reasoning behind that order).
fn agent_state_tail(source: &str, ws: &str, msg: &str) -> String {
    let mut tail = String::new();
    if !source.is_empty() {
        tail.push_str(&format!(" source={source}"));
    }
    if !ws.is_empty() {
        tail.push_str(&format!(" ws={ws}"));
    }
    if !msg.is_empty() {
        use base64::Engine as _;
        tail.push_str(&format!(
            " msg={}",
            base64::engine::general_purpose::STANDARD.encode(msg.as_bytes())
        ));
    }
    tail
}

/// Render one notification as a control-mode line, newline-terminated.
///
/// Control mode is line-based: every line must carry its terminator or the
/// client blocks waiting for it.
pub fn emit(notification: &TmuxNotification) -> String {
    match notification {
        TmuxNotification::Output {
            pane_id,
            generation,
            data,
        } => {
            // The `gen=` token rides only when set: a pre-fence emitter
            // (or an unparsed hand-constructed notification) emits the
            // tmux shape unchanged. Residual ambiguity: pane output that
            // itself starts with `gen=<digits>` misparses on the receiving
            // side (same-binary pairing is the deployment model,
            // docs/MUX.md).
            let tail = generation.map_or_else(String::new, |g| format!(" gen={g}"));
            format!("%output {pane_id}{tail} {}\n", escape_output(data))
        }
        TmuxNotification::OutputDamage {
            pane_id,
            generation,
            ranges,
        } => {
            // Rendered as one line, never adjacent lines: the daemon's pane
            // output sink writes `%output` + `%pane-damage` together as ONE
            // fan-out string, which is what makes the pair atomic on every
            // client queue and socket (the adjacency contract, docs/MUX.md).
            let mut line = format!("%pane-damage {pane_id} {generation}");
            {
                use std::fmt::Write as _;
                for (start, end) in ranges {
                    let _ = write!(line, " {start}-{end}");
                }
            }
            line.push('\n');
            line
        }
        TmuxNotification::WindowAdd {
            window_id,
            window_layout,
            window_visible_layout,
            window_raw_flags,
        } => {
            // The triple rides only when set: a bare-id notification emits
            // the shape real tmux writes, and the parser reads a missing
            // triple back as empty fields.
            let triple = if window_layout.is_empty()
                && window_visible_layout.is_empty()
                && window_raw_flags.is_empty()
            {
                String::new()
            } else {
                format!(" {window_layout} {window_visible_layout} {window_raw_flags}")
            };
            format!("%window-add {window_id}{triple}\n")
        }
        TmuxNotification::WindowClose { window_id } => {
            format!("%window-close {window_id}\n")
        }
        TmuxNotification::UnlinkedWindowClose { window_id } => {
            format!("%unlinked-window-close {window_id}\n")
        }
        TmuxNotification::WindowPaneChanged { window_id, pane_id } => {
            format!("%window-pane-changed {window_id} {pane_id}\n")
        }
        TmuxNotification::PaneModeChanged { pane_id } => {
            format!("%pane-mode-changed {pane_id}\n")
        }
        TmuxNotification::WindowRenamed { window_id, name } => {
            format!("%window-renamed {window_id} {}\n", wire_text(name))
        }
        TmuxNotification::SessionChanged { session_id, name } => {
            format!("%session-changed {session_id} {}\n", wire_text(name))
        }
        // The name is the rest of the line (no quoting): the parser reads
        // it back with splitn, so a name with spaces round-trips.
        TmuxNotification::SessionRenamed { session_id, name } => {
            format!("%session-renamed {session_id} {}\n", wire_text(name))
        }
        // The session set changed (one created or destroyed) — tmux's own
        // argument-less shape: clients re-query `list-sessions` rather than
        // parsing ids off the line.
        TmuxNotification::SessionsChanged => "%sessions-changed\n".to_string(),
        TmuxNotification::WorkspacesChanged => "%workspaces-changed\n".to_string(),
        TmuxNotification::ConfigChanged => "%config-changed\n".to_string(),
        TmuxNotification::LayoutChange {
            window_id,
            window_layout,
            window_visible_layout,
            window_raw_flags,
        } => {
            format!(
                "%layout-change {window_id} {window_layout} {window_visible_layout} {window_raw_flags}\n"
            )
        }
        TmuxNotification::Begin {
            timestamp,
            command_number,
            flags,
        } => format!("%begin {timestamp} {command_number} {flags}\n"),
        TmuxNotification::End {
            timestamp,
            command_number,
            flags,
        } => format!("%end {timestamp} {command_number} {flags}\n"),
        TmuxNotification::Error {
            timestamp,
            command_number,
            flags,
        } => format!("%error {timestamp} {command_number} {flags}\n"),
        // Sent to every client on a graceful shutdown, before the sockets
        // close, so a client learns the daemon ended deliberately rather
        // than inferring death from a dropped connection.
        TmuxNotification::Exit { reason: None } => "%exit\n".to_string(),
        TmuxNotification::Exit {
            reason: Some(reason),
        } => format!("%exit {reason}\n"),
        TmuxNotification::AgentStateChanged {
            pane_id,
            agent,
            state,
            source,
            ws,
            msg,
        } => {
            // The source token rides only when set, so a hand-constructed
            // notification with no provenance emits the Phase 5 line shape
            // unchanged. ws comes after source: a pre-ENH-061 parser then
            // drops the line (empty source) rather than accepting `ws=` as
            // part of a hook-attributed state. msg comes after ws: a
            // pre-message parser ignores the unknown key (the trailing
            // key=value contract), and the reason rides the standard
            // base64 of the whitespace-collapsed text — one whitespace-free
            // token, any text.
            let tail = agent_state_tail(source, ws, msg);
            format!("%agent-state-changed {pane_id} {agent} {state}{tail}\n")
        }
        // No provenance token by construction: a release can only come from
        // a hook report, never a scrape guess.
        TmuxNotification::AgentReleased { pane_id, agent } => {
            format!("%agent-released {pane_id} {agent}\n")
        }
        // Identity only, no values: the fresh blob lives on the roster, so
        // a client re-queries `list-agents` — the same shape
        // `%sessions-changed` teaches (keeps the push line constant-size
        // whatever the telemetry carries).
        TmuxNotification::AgentTelemetryChanged { pane_id, agent } => {
            format!("%agent-telemetry-changed {pane_id} {agent}\n")
        }
        TmuxNotification::ClientSessionChanged {
            client,
            session_id,
            name,
        } => {
            format!(
                "%client-session-changed {} {session_id} {}\n",
                wire_text(client),
                wire_text(name)
            )
        }
        TmuxNotification::SessionWindowChanged {
            session_id,
            window_id,
        } => {
            format!("%session-window-changed {session_id} {window_id}\n")
        }
        TmuxNotification::ClientAttached { client } => {
            format!("%client-attached {client}\n")
        }
        TmuxNotification::ClientLeft {
            client,
            session_id,
            window_id,
        } => {
            // The displayed view rides along only when the client reported
            // one; the pair is all-or-nothing.
            match (session_id, window_id) {
                (Some(session), Some(window)) => {
                    format!("%client-left {client} {session} {window}\n")
                }
                _ => format!("%client-left {client}\n"),
            }
        }
        TmuxNotification::PaneTitleChanged { pane_id, title } => {
            // The separator is omitted for an empty title (the clear
            // operation) so the wire never carries a trailing space; the
            // parser reads a missing title token as empty.
            let tail = if title.is_empty() {
                String::new()
            } else {
                format!(" {}", wire_text(title))
            };
            format!("%pane-title-changed {pane_id}{tail}\n")
        }
        TmuxNotification::PaneBorderColor { pane_id, color } => {
            // The same rule as a cleared title: no separator for an empty
            // color, so the wire never carries a trailing space.
            let tail = if color.is_empty() {
                String::new()
            } else {
                format!(" {}", wire_text(color))
            };
            format!("%pane-border-color {pane_id}{tail}\n")
        }
        TmuxNotification::PaneExited { pane_id, exit_code } => {
            // A missing code token means unreadable (reaped before the pass
            // saw it) — the parser reads it back as None.
            let tail = exit_code.map(|c| format!(" {c}")).unwrap_or_default();
            format!("%pane-exited {pane_id}{tail}\n")
        }
        TmuxNotification::CellSize { width, height } => {
            format!("%cell-size {width} {height}\n")
        }
        TmuxNotification::PaneRespawned { pane_id } => {
            format!("%pane-respawned {pane_id}\n")
        }
        TmuxNotification::Notification { title, body } => {
            // Title and body ride the standard base64 of their text: one
            // whitespace-free token each, any text. The body token rides
            // only when set, as a trailing key=value a parser may skip.
            use base64::Engine as _;
            let b64 =
                |text: &str| base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
            let tail = if body.is_empty() {
                String::new()
            } else {
                format!(" body={}", b64(body))
            };
            format!("%notification {}{tail}\n", b64(title))
        }
        // Parser-only variants the daemon never constructs. Listed, not
        // wildcarded: a new `TmuxNotification` variant fails to compile here
        // until someone decides whether the daemon emits it (ARC-094). Real
        // tmux clients ignore `%` lines they do not recognise (this parser
        // maps them to `Unknown`, which still reaches the client), so a
        // custom variant like `%agent-state-changed` is backward compatible
        // by construction.
        TmuxNotification::ReplyBody { .. }
        | TmuxNotification::UnlinkedWindowAdd { .. }
        | TmuxNotification::UnlinkedWindowRenamed { .. }
        | TmuxNotification::ClientDetached { .. }
        | TmuxNotification::Pause { .. }
        | TmuxNotification::ExtendedOutput { .. }
        | TmuxNotification::Continue { .. }
        | TmuxNotification::SubscriptionChanged { .. }
        | TmuxNotification::PasteBufferChanged { .. }
        | TmuxNotification::PasteBufferDeleted { .. }
        | TmuxNotification::Unknown { .. }
        | TmuxNotification::TerminalOutput { .. } => String::new(),
    }
}

/// Render a complete command response block.
///
/// Every control-mode command reply is bracketed: `%begin`, the body, then
/// `%end` on success or `%error` on failure. `command_number` ties the reply to
/// the request and must match across the opening and closing lines.
pub fn emit_block(command_number: u32, body: &str, ok: bool) -> String {
    emit_block_flags(command_number, body, ok, "1")
}

/// [`emit_block`] with non-default closing flags. The replay reply's
/// export-time damage generation rides here — ` gen=<N>` on the closing
/// line, never in the body: the body is the seed byte stream, and every
/// consumer (the attach client, par-term) feeds it to an emulator
/// verbatim (card 01a205ba).
pub fn emit_block_flags(command_number: u32, body: &str, ok: bool, flags: &str) -> String {
    let timestamp = now_secs();
    let mut out = String::new();
    out.push_str(&emit(&TmuxNotification::Begin {
        timestamp,
        command_number,
        flags: "1".to_string(),
    }));
    // An error body echoes caller text (an unknown command's name, a target
    // that did not resolve), so its control characters are escaped; an ok
    // body is the command's real output (styled screen content) and is not.
    let body = if ok { body.into() } else { wire_body(body) };
    let body = body.as_ref();
    if !body.is_empty() {
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
    }
    let closing = if ok {
        TmuxNotification::End {
            timestamp,
            command_number,
            flags: flags.to_string(),
        }
    } else {
        TmuxNotification::Error {
            timestamp,
            command_number,
            flags: "1".to_string(),
        }
    };
    out.push_str(&emit(&closing));
    out
}

#[cfg(test)]
mod tests {
    /// PM-020: no byte below 0x20 other than the `\n` terminator reaches
    /// the wire through a name-bearing notification or an error body.
    #[test]
    fn control_bytes_never_reach_the_wire_raw() {
        let hostile = "a\u{0}b\u{1b}]0;PWNED\u{7}c\u{1b}[2J\u{9b}d";
        let lines = [
            emit(&TmuxNotification::SessionRenamed {
                session_id: "$0".to_string(),
                name: hostile.to_string(),
            }),
            emit(&TmuxNotification::WindowRenamed {
                window_id: "@0".to_string(),
                name: hostile.to_string(),
            }),
            emit(&TmuxNotification::SessionChanged {
                session_id: "$0".to_string(),
                name: hostile.to_string(),
            }),
            emit(&TmuxNotification::ClientSessionChanged {
                client: "c".to_string(),
                session_id: "$0".to_string(),
                name: hostile.to_string(),
            }),
            emit_block(1, &format!("unknown command: {hostile}"), false),
        ];
        for line in lines {
            let body = line.strip_suffix('\n').expect("newline terminated");
            assert!(
                !body.chars().any(|c| c.is_control() && c != '\n'),
                "a raw control character rode the wire: {line:?}"
            );
        }
        // A successful reply body carries styled screen content and is untouched.
        assert!(emit_block(1, "\u{1b}[31mred", true).contains('\u{1b}'));
    }

    use super::*;
    use par_term_emu_core::tmux_control::{TmuxControlParser, TmuxNotification};

    /// Feed an emitted line back through the real parser. This is the
    /// conformance oracle: it checks the emitter against the decoder
    /// `par-term-tmux` actually uses, not against a hand-written fixture.
    fn round_trip(notification: &TmuxNotification) -> Vec<TmuxNotification> {
        let line = emit(notification);
        let mut parser = TmuxControlParser::new(true);
        parser.parse(line.as_bytes())
    }

    #[test]
    fn output_notification_round_trips() {
        let original = TmuxNotification::Output {
            pane_id: "%3".to_string(),
            generation: None,
            data: b"hello".to_vec(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        match &parsed[0] {
            TmuxNotification::Output { pane_id, data, .. } => {
                assert_eq!(pane_id, "%3");
                assert_eq!(data, b"hello");
            }
            other => panic!("expected Output, got {other:?}"),
        }
    }

    /// Card 01a205ba: the `gen=` token round-trips through the real
    /// parser with full equality (present and absent), and the absent
    /// form emits the exact pre-fence wire shape.
    #[test]
    fn output_generation_round_trips() {
        let original = TmuxNotification::Output {
            pane_id: "%1".to_string(),
            generation: Some(42),
            data: b"payload with space".to_vec(),
        };
        let line = emit(&original);
        assert!(
            line.starts_with("%output %1 gen=42 payload with space\n"),
            "the generation token precedes the data: {line:?}"
        );
        let parsed = round_trip(&original);
        assert_eq!(
            parsed,
            vec![original],
            "full equality through the real parser"
        );

        let unfenced = TmuxNotification::Output {
            pane_id: "%1".to_string(),
            generation: None,
            data: b"plain".to_vec(),
        };
        assert_eq!(
            emit(&unfenced),
            "%output %1 plain\n",
            "the pre-fence wire shape, unchanged"
        );
        assert_eq!(round_trip(&unfenced), vec![unfenced]);
    }

    /// Card 01a19ca4: the damage line renders `%pane-damage %N <generation>
    /// <start>-<end>…`, newline-terminated, and decodes back to the same
    /// generation and ascending ranges.
    #[test]
    fn output_damage_round_trips() {
        let original = TmuxNotification::OutputDamage {
            pane_id: "%7".to_string(),
            generation: 42,
            ranges: vec![(0, 5), (9, 9), (20, 23)],
        };
        let line = emit(&original);
        assert!(
            line.starts_with("%pane-damage %7 42 0-5 9-9 20-23\n"),
            "exact grammar: {line:?}"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0], original);
    }

    /// The empty-range form (generation only) round-trips too — a chunk
    /// that advanced the generation but changed no viewport row.
    #[test]
    fn output_damage_empty_ranges_round_trips() {
        let original = TmuxNotification::OutputDamage {
            pane_id: "%1".to_string(),
            generation: 8,
            ranges: Vec::new(),
        };
        let line = emit(&original);
        assert_eq!(
            line, "%pane-damage %1 8\n",
            "generation only, no range tokens"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed, vec![original]);
    }

    #[test]
    fn output_with_control_bytes_round_trips_through_octal_escaping() {
        // Agent TUIs emit escape sequences constantly; if this does not survive
        // the round trip, nothing renders.
        let payload = b"\x1b[31mred\x1b[0m\r\n".to_vec();
        let original = TmuxNotification::Output {
            pane_id: "%0".to_string(),
            generation: None,
            data: payload.clone(),
        };
        let parsed = round_trip(&original);
        match &parsed[0] {
            TmuxNotification::Output { data, .. } => assert_eq!(data, &payload),
            other => panic!("expected Output, got {other:?}"),
        }
    }

    #[test]
    fn escape_output_uses_three_digit_octal() {
        assert_eq!(escape_output(b"a"), "a");
        assert_eq!(escape_output(b"\x1b"), "\\033");
        assert_eq!(escape_output(b"\r"), "\\015");
        assert_eq!(escape_output(b"\n"), "\\012");
        // Backslash itself must be escaped or decoding is ambiguous.
        assert_eq!(escape_output(b"\\"), "\\134");
    }

    #[test]
    fn window_add_round_trips() {
        // The daemon's shape (card 01a0ef3b): the id plus the layout
        // triple, so a client lays the new window out without waiting for
        // a follow-up %layout-change. An unzoomed window's flags field is
        // empty, so the wire ends with the field separator.
        let original = TmuxNotification::WindowAdd {
            window_id: "@2".to_string(),
            window_layout: "0000,80x24,0,0,1".to_string(),
            window_visible_layout: "0000,80x24,0,0,1".to_string(),
            window_raw_flags: String::new(),
        };
        let line = emit(&original);
        assert_eq!(
            line, "%window-add @2 0000,80x24,0,0,1 0000,80x24,0,0,1 \n",
            "the wire shape"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn window_add_bare_id_round_trips() {
        // The backward-compatible shape: a bare id (real tmux's line, and
        // this daemon's pre-triple emission) parses with all three layout
        // fields empty and emits back without a triple or trailing space.
        let original = TmuxNotification::WindowAdd {
            window_id: "@2".to_string(),
            window_layout: String::new(),
            window_visible_layout: String::new(),
            window_raw_flags: String::new(),
        };
        let line = emit(&original);
        assert_eq!(
            line, "%window-add @2\n",
            "the bare-id shape: no triple, no trailing space"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn every_phase_one_notification_round_trips() {
        // The nine variants Phase 1 emits, each serialized and fed back through
        // the real parser, asserting full equality — not just the two the plan
        // spot-checks. Field order and separator count are load-bearing.
        let flags = || "1".to_string();
        let originals = vec![
            TmuxNotification::Begin {
                timestamp: 1234567890,
                command_number: 4,
                flags: flags(),
            },
            TmuxNotification::End {
                timestamp: 1234567890,
                command_number: 4,
                flags: flags(),
            },
            TmuxNotification::Error {
                timestamp: 1234567890,
                command_number: 4,
                flags: flags(),
            },
            TmuxNotification::Output {
                pane_id: "%1".to_string(),
                generation: None,
                data: Vec::new(),
            },
            // A single space of data: separator space plus data space on the wire.
            TmuxNotification::Output {
                pane_id: "%1".to_string(),
                generation: None,
                data: b" ".to_vec(),
            },
            TmuxNotification::PaneModeChanged {
                pane_id: "%2".to_string(),
            },
            TmuxNotification::WindowPaneChanged {
                window_id: "@0".to_string(),
                pane_id: "%2".to_string(),
            },
            TmuxNotification::WindowClose {
                window_id: "@0".to_string(),
            },
            TmuxNotification::UnlinkedWindowClose {
                window_id: "@3".to_string(),
            },
        ];
        for original in &originals {
            let parsed = round_trip(original);
            assert_eq!(
                parsed.len(),
                1,
                "one line in, one notification out for {original:?}"
            );
            assert_eq!(&parsed[0], original, "round trip changed the notification");
        }
    }

    #[test]
    fn window_renamed_round_trips() {
        let original = TmuxNotification::WindowRenamed {
            window_id: "@1".to_string(),
            name: "scratch".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    /// The telemetry push, serialize-then-parse through the real parser
    /// with full equality (card 01a0e3f11e287f038dadcf332a1af961
    /// criterion 2 — the T5.5 conformance pattern).
    #[test]
    fn agent_telemetry_changed_round_trips() {
        let original = TmuxNotification::AgentTelemetryChanged {
            pane_id: "%5".to_string(),
            agent: "claude".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
        // And the wire shape itself, spelled out: identity only.
        assert_eq!(
            emit(&original),
            "%agent-telemetry-changed %5 claude\n",
            "the push carries no values — clients re-query the roster"
        );
    }

    #[test]
    fn session_changed_round_trips() {
        let original = TmuxNotification::SessionChanged {
            session_id: "$0".to_string(),
            name: "main".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn layout_change_round_trips() {
        let original = TmuxNotification::LayoutChange {
            window_id: "@0".to_string(),
            window_layout: "0000,89x24,0,0,1".to_string(),
            window_visible_layout: "0000,89x24,0,0,1".to_string(),
            window_raw_flags: "*".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn task_2_6_notifications_round_trip_with_full_field_equality() {
        // Same shape as every_phase_one_notification_round_trips: every
        // variant this task adds, serialized and fed back through the real
        // parser, asserting full equality rather than a spot check.
        let originals = vec![
            TmuxNotification::WindowRenamed {
                window_id: "@2".to_string(),
                name: "logs".to_string(),
            },
            TmuxNotification::SessionChanged {
                session_id: "$1".to_string(),
                name: "work".to_string(),
            },
            TmuxNotification::LayoutChange {
                window_id: "@3".to_string(),
                window_layout: "0000,89x24,0,0{44x24,0,0,1,44x24,45,0,2}".to_string(),
                window_visible_layout: "0000,89x24,0,0{44x24,0,0,1,44x24,45,0,2}".to_string(),
                window_raw_flags: "0".to_string(),
            },
        ];
        for original in &originals {
            let parsed = round_trip(original);
            assert_eq!(
                parsed.len(),
                1,
                "one line in, one notification out for {original:?}"
            );
            assert_eq!(&parsed[0], original, "round trip changed the notification");
        }
    }

    #[test]
    fn client_lifecycle_notifications_round_trip() {
        // The attach line is the id alone; the left line carries the
        // displayed session and window when the client reported a view,
        // and is the bare id when it never did.
        let attached = TmuxNotification::ClientAttached {
            client: "7".to_string(),
        };
        assert_eq!(emit(&attached), "%client-attached 7\n");
        let left = TmuxNotification::ClientLeft {
            client: "7".to_string(),
            session_id: Some("$1".to_string()),
            window_id: Some("@2".to_string()),
        };
        assert_eq!(emit(&left), "%client-left 7 $1 @2\n");
        let bare = TmuxNotification::ClientLeft {
            client: "8".to_string(),
            session_id: None,
            window_id: None,
        };
        assert_eq!(emit(&bare), "%client-left 8\n");
        for original in [&attached, &left, &bare] {
            assert_eq!(round_trip(original), vec![original.clone()]);
        }
    }

    #[test]
    fn unemitted_variants_produce_nothing_rather_than_panicking() {
        // Seam S3: the parser-only arm. Adding a notification later is one
        // new arm here, never a change at call sites; a variant listed in
        // the parser-only arm emits nothing. SessionRenamed left this set
        // when rename-session (card 01a0ea74ec2e) made it a wire
        // notification.
        assert_eq!(
            emit(&TmuxNotification::ClientDetached {
                client: "c1".to_string(),
            }),
            ""
        );
    }

    #[test]
    fn session_window_changed_round_trips() {
        // The shared-selection tab-switch push: session then window.
        let original = TmuxNotification::SessionWindowChanged {
            session_id: "$0".to_string(),
            window_id: "@1".to_string(),
        };
        assert_eq!(
            emit(&original),
            "%session-window-changed $0 @1\n",
            "the wire shape"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn client_session_changed_round_trips_with_a_workspace_id_as_the_client() {
        // The workspace-switch push: the `client` field carries the
        // workspace the display moved to, the name is the rest of the line
        // (a spaced name round-trips).
        let original = TmuxNotification::ClientSessionChanged {
            client: "+0".to_string(),
            session_id: "$1".to_string(),
            name: "my session".to_string(),
        };
        assert_eq!(
            emit(&original),
            "%client-session-changed +0 $1 my session\n",
            "the wire shape"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn sessions_changed_round_trips() {
        let original = TmuxNotification::SessionsChanged;
        let line = emit(&original);
        assert_eq!(line, "%sessions-changed\n", "the wire shape: no arguments");
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn notification_round_trips_any_text() {
        for (title, body) in [
            ("build failed", "see the log: 3 errors"),
            ("only a title", ""),
            ("caf\u{e9} \u{b7} done", "line one\nline two"),
        ] {
            let original = TmuxNotification::Notification {
                title: title.to_string(),
                body: body.to_string(),
            };
            let line = emit(&original);
            assert!(line.starts_with("%notification "), "{line:?}");
            assert_eq!(line.matches('\n').count(), 1, "one wire line: {line:?}");
            let parsed = round_trip(&original);
            assert_eq!(parsed, vec![original], "round trip changed it");
        }
    }

    #[test]
    fn config_changed_round_trips() {
        let original = TmuxNotification::ConfigChanged;
        assert_eq!(
            emit(&original),
            "%config-changed\n",
            "the wire shape: no arguments"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn session_renamed_round_trips_with_spaces() {
        // A session name legitimately contains spaces; the parser takes the
        // rest of the line (splitn), so the emitter must not quote or
        // truncate it.
        let original = TmuxNotification::SessionRenamed {
            session_id: "$1".to_string(),
            name: "my renamed session".to_string(),
        };
        let line = emit(&original);
        assert_eq!(line, "%session-renamed $1 my renamed session\n");
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn pane_title_changed_round_trips_with_spaces() {
        // A title legitimately contains spaces; the parser must take the
        // rest of the line rather than one token.
        let original = TmuxNotification::PaneTitleChanged {
            pane_id: "%3".to_string(),
            title: "My build pane".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn pane_border_color_round_trips_set_and_clear() {
        let original = TmuxNotification::PaneBorderColor {
            pane_id: "%3".to_string(),
            color: "#ff8800".to_string(),
        };
        assert_eq!(emit(&original), "%pane-border-color %3 #ff8800\n");
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");

        // A cleared color emits no separator, so the wire never carries a
        // trailing space; the parser reads the missing token as empty.
        let original = TmuxNotification::PaneBorderColor {
            pane_id: "%3".to_string(),
            color: String::new(),
        };
        assert_eq!(emit(&original), "%pane-border-color %3\n");
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn pane_title_changed_clear_round_trips_as_a_missing_token() {
        // Clear emits no separator; the parser reads the missing token as
        // an empty title, so the round trip is exact.
        let original = TmuxNotification::PaneTitleChanged {
            pane_id: "%3".to_string(),
            title: String::new(),
        };
        let line = emit(&original);
        assert_eq!(
            line, "%pane-title-changed %3\n",
            "no trailing space: {line:?}"
        );
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn agent_state_changed_round_trips() {
        let original = TmuxNotification::AgentStateChanged {
            pane_id: "%3".to_string(),
            agent: "kimi".to_string(),
            state: "working".to_string(),
            source: "hook".to_string(),
            ws: "+1".to_string(),
            msg: String::new(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }

    #[test]
    fn agent_state_changed_message_round_trips() {
        // The blocked reason rides `msg=` as the standard base64 of the
        // whitespace-collapsed text: one whitespace-free token, any text.
        let original = TmuxNotification::AgentStateChanged {
            pane_id: "%3".to_string(),
            agent: "claude".to_string(),
            state: "blocked".to_string(),
            source: "hook".to_string(),
            ws: "+1".to_string(),
            msg: "needs approval to run tests".to_string(),
        };
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(
            &parsed[0], &original,
            "the msg token did not survive the round trip"
        );
    }

    #[test]
    fn agent_state_changed_without_a_source_round_trips() {
        // Both wire shapes must survive: the Phase 5 three-token line (no
        // provenance) and the four-token form. The parser treats a missing
        // `source=` as empty rather than folding the token into the state.
        let mut parser = TmuxControlParser::new(true);
        let parsed = parser.parse(b"%agent-state-changed %4 claude blocked\n");
        match parsed.as_slice() {
            [TmuxNotification::AgentStateChanged {
                pane_id,
                agent,
                state,
                source,
                ws,
                msg,
            }] => {
                assert_eq!(
                    (pane_id.as_str(), agent.as_str(), state.as_str()),
                    ("%4", "claude", "blocked")
                );
                assert!(source.is_empty(), "no source token on the wire");
                assert!(ws.is_empty(), "no ws token on the wire either");
                assert!(msg.is_empty(), "no message token on the wire either");
            }
            other => panic!("unexpected parse: {other:?}"),
        }
    }

    #[test]
    fn agent_state_changed_line_reaches_an_unupgraded_client() {
        // The backward-compatibility mechanism itself: BEFORE the parse arm
        // existed (and for any FUTURE variant), an unrecognized `%` line
        // parses to Unknown { line } and still reaches the client — a client
        // that never learns %agent-state-changed sees the raw line rather
        // than a parse error or a dropped notification.
        let mut parser = TmuxControlParser::new(true);
        let parsed = parser.parse(b"%agent-state-changed %3 kimi working\n");
        match parsed.as_slice() {
            [TmuxNotification::Unknown { line }] => {
                assert!(
                    line.contains("%agent-state-changed %3 kimi working"),
                    "the raw line survives: {line}"
                );
            }
            [TmuxNotification::AgentStateChanged { .. }] => {
                // The parse arm exists now, so this path is taken — the
                // Unknown tolerance is still proven by an unrecognized line:
                let parsed2 = parser.parse(b"%some-future-variant x y\n");
                assert!(
                    matches!(parsed2.as_slice(), [TmuxNotification::Unknown { .. }]),
                    "an unrecognized variant still reaches the client as Unknown"
                );
            }
            other => panic!("unexpected parse: {other:?}"),
        }
    }

    #[test]
    fn exit_round_trips() {
        let parsed = round_trip(&TmuxNotification::Exit { reason: None });
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(parsed[0], TmuxNotification::Exit { reason: None });
        let with_reason = TmuxNotification::Exit {
            reason: Some("too far behind".to_string()),
        };
        assert_eq!(round_trip(&with_reason), [with_reason]);
    }

    #[test]
    fn command_block_emits_begin_and_end() {
        let block = emit_block(7, "pane_one\npane_two", true);
        assert!(block.starts_with("%begin "), "block opens with %begin");
        assert!(
            block.contains("pane_one\npane_two"),
            "body is carried verbatim"
        );
        assert!(block.contains("%end "), "successful block closes with %end");
        assert!(!block.contains("%error"), "successful block has no %error");
    }

    #[test]
    fn failed_command_block_emits_error() {
        let block = emit_block(8, "no such pane", false);
        assert!(block.starts_with("%begin "));
        assert!(block.contains("%error "), "failed block closes with %error");
        assert!(
            !block.contains("%end "),
            "failed block does not also close with %end"
        );
    }

    #[test]
    fn begin_and_end_carry_the_same_command_number() {
        let block = emit_block(42, "body", true);
        let numbers: Vec<&str> = block
            .lines()
            .filter(|l| l.starts_with("%begin") || l.starts_with("%end"))
            .filter_map(|l| l.split_whitespace().nth(2))
            .collect();
        assert_eq!(
            numbers.len(),
            2,
            "both %begin and %end carry a command number"
        );
        assert_eq!(numbers[0], numbers[1], "the numbers must match: {block:?}");
        assert_eq!(numbers[0], "42");
    }

    #[test]
    fn every_emitted_line_ends_with_a_newline() {
        // Control mode is line-based; a missing terminator stalls the client.
        let n = TmuxNotification::WindowClose {
            window_id: "@1".to_string(),
        };
        assert!(emit(&n).ends_with('\n'));
        assert!(emit_block(1, "x", true).ends_with('\n'));
    }

    #[test]
    fn agent_released_round_trips() {
        let original = TmuxNotification::AgentReleased {
            pane_id: "%3".to_string(),
            agent: "pi".to_string(),
        };
        let line = emit(&original);
        assert_eq!(line, "%agent-released %3 pi\n", "the wire shape");
        let parsed = round_trip(&original);
        assert_eq!(parsed.len(), 1, "one line in, one notification out");
        assert_eq!(&parsed[0], &original, "round trip changed the notification");
    }
}
