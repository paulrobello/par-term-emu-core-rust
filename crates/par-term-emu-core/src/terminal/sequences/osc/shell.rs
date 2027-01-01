//! Shell integration OSC sequence handling

use super::iterm::CwdCapability;
use crate::grid::Grid;
use crate::shell_integration::ShellIntegrationMarker;
use crate::terminal::zone_api::close_row;
use crate::terminal::{CommandHistoryState, EventBroker, ShellState, Terminal};
use crate::zone::{Zone, ZoneType};
use percent_encoding::percent_decode_str;
use url::Url;

pub(super) struct ShellCtx<'a> {
    cwd: CwdCapability<'a>,
    grid: &'a mut Grid,
    alt_screen_active: bool,
    active_scrollback_len: usize,
    primary_screen_top: usize,
    cursor_row: usize,
    cursor_col: usize,
    accept_osc7: bool,
}

pub(super) fn shell_ctx(term: &mut Terminal) -> ShellCtx<'_> {
    let active_scrollback_len = term.active_grid().scrollback_len();
    ShellCtx {
        cwd: CwdCapability::new(
            &mut term.shell_state,
            &mut term.badge_state,
            &mut term.events,
            &mut term.command_history_state,
            term.host.max_cwd_history,
        ),
        primary_screen_top: term.grid.screen_top_row(),
        grid: &mut term.grid,
        alt_screen_active: term.alt_screen_active,
        active_scrollback_len,
        cursor_row: term.cursor.row,
        cursor_col: term.cursor.col,
        accept_osc7: term.security_state.accept_osc7,
    }
}

/// OSC 7 and OSC 133.
pub(super) fn handle_osc_shell(mut ctx: ShellCtx<'_>, command: &str, params: &[&[u8]]) {
    match command {
        "7"
            // Set current working directory (OSC 7)
            if ctx.accept_osc7 && params.len() >= 2 => {
                if let Ok(cwd_url) = std::str::from_utf8(&super::join_params(params, 1)) {
                    handle_osc7(&mut ctx.cwd, cwd_url);
                }
            }
        "133"
            // Shell integration (iTerm2/VSCode)
            if params.len() >= 2 => {
                // Two numberings: the events report the cursor's line in the
                // buffer, zones and command rows count lines since the start.
                let cursor_line = ctx.active_scrollback_len + ctx.cursor_row;
                let abs_line = ctx.primary_screen_top + ctx.cursor_row;
                handle_osc133(
                    ctx.cwd.shell,
                    ctx.grid,
                    ctx.cwd.events,
                    ctx.cwd.history,
                    ctx.alt_screen_active,
                    (cursor_line, abs_line, ctx.cursor_col),
                    params,
                );
            }
        _ => {}
    }
}

impl Terminal {
    /// Parse OSC 7 payload and return decoded path, hostname, username.
    ///
    /// A decoded path containing NUL or any control character is rejected
    /// outright (SEC-117): the cwd feeds C-string FFI fields and
    /// line-oriented consumers that treat those bytes as structure.
    pub(crate) fn parse_osc7_url(
        url_str: &str,
    ) -> Option<(String, Option<String>, Option<String>)> {
        if let Ok(url) = Url::parse(url_str) {
            if url.scheme() == "file" {
                let raw_path = url.path();
                if !raw_path.is_empty() && raw_path.starts_with('/') {
                    let path = percent_decode_str(raw_path).decode_utf8_lossy().to_string();
                    if path.chars().any(char::is_control) {
                        return None;
                    }
                    let username = url.username();
                    let username = if username.is_empty() {
                        None
                    } else {
                        Some(percent_decode_str(username).decode_utf8_lossy().to_string())
                    };
                    let hostname = url
                        .host_str()
                        .map(|h| h.to_string())
                        .filter(|h| !(h.is_empty() || h.eq_ignore_ascii_case("localhost")));
                    if path.starts_with('/') {
                        return Some((path, hostname, username));
                    }
                }
            }
        }

        if !url_str.starts_with("file://") {
            return None;
        }

        let mut remainder = &url_str[7..];
        if remainder.is_empty() {
            return None;
        }

        if let Some(idx) = remainder.find(['?', '#']) {
            remainder = &remainder[..idx];
        }

        let mut username = None;
        let hostname: Option<String>;
        let path: String;

        if remainder.starts_with('/') {
            path = percent_decode_str(remainder)
                .decode_utf8_lossy()
                .to_string();
            hostname = None;
        } else {
            let slash_idx = remainder.find('/')?;
            let authority = &remainder[..slash_idx];
            let path_part = &remainder[slash_idx..];

            let (user_part, host_part) = match authority.rsplit_once('@') {
                Some((user, host)) => (Some(user), host),
                None => (None, authority),
            };

            if let Some(user) = user_part {
                let decoded = percent_decode_str(user).decode_utf8_lossy().to_string();
                if !decoded.is_empty() {
                    username = Some(decoded);
                }
            }

            let host_only = host_part.split(':').next().unwrap_or("");
            if host_only.is_empty() || host_only.eq_ignore_ascii_case("localhost") {
                hostname = None;
            } else {
                hostname = Some(host_only.to_string());
            }

            path = percent_decode_str(path_part)
                .decode_utf8_lossy()
                .to_string();
        }

        if path.is_empty() || !path.starts_with('/') || path.chars().any(char::is_control) {
            return None;
        }

        Some((path, hostname, username))
    }
}

/// OSC 7 working-directory update. The `accept_osc7` gate is checked by
/// the caller (the match guard in `handle_osc_shell`).
///
/// Capability boundary (ARC-002): takes only the cwd-change capability.
pub(crate) fn handle_osc7(cwd: &mut CwdCapability<'_>, cwd_url: &str) {
    if let Some((path, hostname, username)) = Terminal::parse_osc7_url(cwd_url) {
        // record_cwd_change handles setting shell_integration state
        // and reads old values before updating
        let old_cwd = cwd.shell.shell_integration.cwd().map(|s| s.to_string());
        cwd.record(crate::terminal::event::CwdChange {
            old_cwd,
            new_cwd: path.clone(),
            hostname: hostname.clone(),
            username,
            timestamp: crate::text_utils::unix_millis(),
        });
        crate::debug_log!(
            "OSC7",
            "Set directory to: {} (hostname: {:?})",
            path,
            hostname
        );
    }
}

/// Close the newest zone at `close_row` and publish it, unless `D` closed it
/// already: that close holds the zone's end row and exit code.
fn close_open_zone(
    shell_state: &ShellState,
    grid: &mut Grid,
    events: &mut EventBroker,
    close_row: usize,
) {
    let Some(zone) = grid.zones().last() else {
        return;
    };
    if shell_state.closed_zone_id == Some(zone.id) {
        return;
    }
    let (zone_id, zone_type, abs_row_start) = (zone.id, zone.zone_type, zone.abs_row_start);
    let close_row = grid.sealed_end().unwrap_or(close_row);
    grid.close_current_zone(close_row);
    events.push(crate::terminal::TerminalEvent::ZoneClosed {
        zone_id,
        zone_type,
        abs_row_start,
        abs_row_end: close_row,
        exit_code: None,
    });
}

/// The zones of the prompt still waiting for its command: the list ends in a
/// Prompt zone, or in one and its Command zone, and `D` closed neither.
fn waiting_prompt<'a>(
    shell_state: &ShellState,
    grid: &'a Grid,
) -> Option<(&'a Zone, Option<&'a Zone>)> {
    let zones = grid.zones();
    let last = zones.last()?;
    if shell_state.closed_zone_id == Some(last.id) || grid.sealed_end().is_some() {
        return None;
    }
    match last.zone_type {
        ZoneType::Prompt => Some((last, None)),
        ZoneType::Command => {
            let prompt = zones.len().checked_sub(2).map(|i| &zones[i])?;
            (prompt.zone_type == ZoneType::Prompt).then_some((prompt, Some(last)))
        }
        _ => None,
    }
}

/// The command named by the text of `133;C`. The text is the command itself,
/// unless it is a list of semantic-prompt options, where only `cmdline_url=`
/// (percent-encoded; fish 4 sends it) and `cmdline=` name one.
fn osc133_command(text: &str) -> Option<String> {
    // An option value is one token, so `k=1 ./run` stays a command.
    let is_option = |field: &str| {
        field.is_empty()
            || field.split_once('=').is_some_and(|(key, value)| {
                matches!(
                    key,
                    "aid" | "cl" | "k" | "err" | "redraw" | "special_key" | "click_events"
                ) && !value.contains(char::is_whitespace)
            })
    };
    let mut at = 0;
    for field in text.split(';') {
        if let Some(value) = field.strip_prefix("cmdline_url=") {
            return printable_command(&percent_decode_str(value).decode_utf8_lossy());
        }
        // Unencoded, so its own `;` belong to it.
        if let Some(value) = text[at..].strip_prefix("cmdline=") {
            return printable_command(value);
        }
        if !is_option(field) {
            return (!text.is_empty()).then(|| text.to_string());
        }
        at += field.len() + 1;
    }
    None
}

/// Drop the control characters an encoding can smuggle into a command.
fn printable_command(command: &str) -> Option<String> {
    let clean: String = command
        .chars()
        .map(|c| if matches!(c, '\n' | '\t') { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

/// OSC 133 shell-integration markers (A prompt start, B command start,
/// C command executed, D command finished): updates shell-integration state,
/// opens/closes semantic zones on the primary grid, and publishes the
/// matching events.
///
/// Capability boundary (ARC-002): takes the shell state, primary grid, event
/// broker, and command history explicitly rather than `&mut Terminal`.
/// `cursor_line` is the cursor's line in the active grid's buffer (scrollback
/// length plus cursor row); `abs_line` is its absolute row on the primary grid,
/// and `col` its column.
fn handle_osc133(
    shell_state: &mut ShellState,
    grid: &mut Grid,
    events: &mut EventBroker,
    command_history: &mut CommandHistoryState,
    alt_screen_active: bool,
    (cursor_line, abs_line, col): (usize, usize, usize),
    params: &[&[u8]],
) {
    if let Ok(marker) = std::str::from_utf8(params[1]) {
        let ts = crate::text_utils::unix_millis();
        match marker.chars().next() {
            Some('A') => {
                shell_state
                    .shell_integration
                    .set_marker(ShellIntegrationMarker::PromptStart);
                events.push(crate::terminal::TerminalEvent::ShellIntegrationEvent {
                    event_type: "prompt_start".to_string(),
                    command: None,
                    exit_code: None,
                    timestamp: Some(ts),
                    cursor_line: Some(cursor_line),
                });
                if shell_state.in_command_output && shell_state.shell_depth > 0 {
                    shell_state.shell_depth += 1;
                    events.push(crate::terminal::TerminalEvent::SubShellDetected {
                        depth: shell_state.shell_depth,
                        shell_type: None,
                    });
                } else if shell_state.shell_depth == 0 {
                    shell_state.shell_depth = 1;
                }
                shell_state.in_command_output = false;
                // A redraw of the waiting prompt on its row keeps its zones.
                let redraw = waiting_prompt(shell_state, grid)
                    .is_some_and(|(prompt, _)| prompt.abs_row_start == abs_line);
                if !alt_screen_active && !redraw {
                    let close_row = if abs_line > 0 { abs_line - 1 } else { 0 };
                    close_open_zone(shell_state, grid, events, close_row);
                    let zone_id = events.alloc_zone_id();
                    grid.push_zone(crate::zone::Zone::new(
                        zone_id,
                        crate::zone::ZoneType::Prompt,
                        abs_line,
                        Some(ts),
                    ));
                    events.push(crate::terminal::TerminalEvent::ZoneOpened {
                        zone_id,
                        zone_type: crate::zone::ZoneType::Prompt,
                        abs_row_start: abs_line,
                    });
                }
            }
            Some('B') => {
                let after_prompt_start = shell_state.shell_integration.in_prompt();
                shell_state
                    .shell_integration
                    .set_marker(ShellIntegrationMarker::CommandStart);
                events.push(crate::terminal::TerminalEvent::ShellIntegrationEvent {
                    event_type: "command_start".to_string(),
                    command: shell_state
                        .shell_integration
                        .running_command()
                        .map(|s| s.to_string()),
                    exit_code: None,
                    timestamp: Some(ts),
                    cursor_line: Some(cursor_line),
                });
                // A redrawn prompt may now end on another row. Without a new
                // `A`, only a `B` on the same row is a redraw.
                let redraw = waiting_prompt(shell_state, grid).is_some_and(|(_, command)| {
                    command.is_some_and(|c| after_prompt_start || c.abs_row_start == abs_line)
                });
                if !alt_screen_active && redraw {
                    grid.restart_last_zone(abs_line);
                    if let Some(zone) = grid.last_zone_mut() {
                        zone.command = shell_state
                            .shell_integration
                            .running_command()
                            .map(|s| s.to_string());
                    }
                } else if !alt_screen_active {
                    let close_row = if abs_line > 0 { abs_line - 1 } else { 0 };
                    close_open_zone(shell_state, grid, events, close_row);
                    let zone_id = events.alloc_zone_id();
                    let mut zone = crate::zone::Zone::new(
                        zone_id,
                        crate::zone::ZoneType::Command,
                        abs_line,
                        Some(ts),
                    );
                    zone.command = shell_state
                        .shell_integration
                        .running_command()
                        .map(|s| s.to_string());
                    grid.push_zone(zone);
                    events.push(crate::terminal::TerminalEvent::ZoneOpened {
                        zone_id,
                        zone_type: crate::zone::ZoneType::Command,
                        abs_row_start: abs_line,
                    });
                }
            }
            Some('C') => {
                // Extract optional command text from params[2]
                // Shell scripts send: \033]133;C;<command>\007
                // An empty text means the command is not to be named; a mark
                // with no text field leaves what the host set.
                if params.len() > 2 {
                    let text = super::join_params(params, 2);
                    match osc133_command(String::from_utf8_lossy(&text).trim()) {
                        Some(cmd) => shell_state.shell_integration.set_command(cmd),
                        None => shell_state.shell_integration.clear_command(),
                    }
                }
                shell_state
                    .shell_integration
                    .set_marker(ShellIntegrationMarker::CommandExecuted);
                events.push(crate::terminal::TerminalEvent::ShellIntegrationEvent {
                    event_type: "command_executed".to_string(),
                    command: shell_state
                        .shell_integration
                        .running_command()
                        .map(|s| s.to_string()),
                    exit_code: None,
                    timestamp: Some(ts),
                    cursor_line: Some(cursor_line),
                });

                // Record output start row in current command execution
                if let Some(ref mut execution) = command_history.current_command {
                    execution.output_start_row = Some(abs_line);
                }

                if !alt_screen_active {
                    let close_row = if abs_line > 0 { abs_line - 1 } else { 0 };
                    close_open_zone(shell_state, grid, events, close_row);
                    let zone_id = events.alloc_zone_id();
                    let mut zone = crate::zone::Zone::new(
                        zone_id,
                        crate::zone::ZoneType::Output,
                        abs_line,
                        Some(ts),
                    );
                    zone.command = shell_state
                        .shell_integration
                        .running_command()
                        .map(|s| s.to_string());
                    grid.push_zone(zone);
                    events.push(crate::terminal::TerminalEvent::ZoneOpened {
                        zone_id,
                        zone_type: crate::zone::ZoneType::Output,
                        abs_row_start: abs_line,
                    });
                }
                shell_state.in_command_output = true;
            }
            Some('D') => {
                shell_state
                    .shell_integration
                    .set_marker(ShellIntegrationMarker::CommandFinished);
                shell_state.shell_integration.finish_command();
                let exit_param = params.get(2).or_else(|| params.get(1));
                let mut parsed_code: Option<i32> = None;
                if let Some(code_bytes) = exit_param {
                    if let Ok(code_str) = std::str::from_utf8(code_bytes) {
                        if let Ok(code) = code_str.parse::<i32>() {
                            shell_state.shell_integration.set_exit_code(code);
                            parsed_code = Some(code);
                        }
                    }
                }
                events.push(crate::terminal::TerminalEvent::ShellIntegrationEvent {
                    event_type: "command_finished".to_string(),
                    command: None,
                    exit_code: parsed_code,
                    timestamp: Some(ts),
                    cursor_line: Some(cursor_line),
                });
                // Only a command still running takes the result: a Command
                // zone that saw no `C`, or an Output zone.
                let running = grid.zones().last().filter(|z| {
                    z.zone_type != crate::zone::ZoneType::Prompt
                        && z.exit_code.is_none()
                        && shell_state.closed_zone_id != Some(z.id)
                });
                if let Some(zone) = running.filter(|_| !alt_screen_active) {
                    let (id, zt, start) = (zone.id, zone.zone_type, zone.abs_row_start);
                    let end = grid
                        .sealed_end()
                        .unwrap_or_else(|| close_row(zone, abs_line, col));
                    shell_state.closed_zone_id = Some(id);
                    grid.close_current_zone(end);
                    if let Some(zone) = grid.last_zone_mut() {
                        zone.exit_code = parsed_code;
                    }
                    events.push(crate::terminal::TerminalEvent::ZoneClosed {
                        zone_id: id,
                        zone_type: zt,
                        abs_row_start: start,
                        abs_row_end: end,
                        exit_code: parsed_code,
                    });
                }
                shell_state.in_command_output = false;
                if shell_state.shell_depth > 1 {
                    shell_state.shell_depth -= 1;
                    events.push(crate::terminal::TerminalEvent::SubShellDetected {
                        depth: shell_state.shell_depth,
                        shell_type: None,
                    });
                }
            }
            _ => {}
        }
    }
}
