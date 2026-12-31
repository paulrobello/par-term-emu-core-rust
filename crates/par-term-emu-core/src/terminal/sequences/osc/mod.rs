//! OSC (Operating System Command) sequence handling dispatcher

mod clipboard;
mod color;
mod iterm;
mod notify;
mod pointer;
mod shell;
mod title;

use crate::debug;
use crate::terminal::{
    EventBroker, HyperlinkState, SecurityFlagsState, Terminal, FOLDED_SEMICOLON,
};
use std::num::NonZeroU32;

impl Terminal {
    /// VTE OSC dispatch - handle OSC sequences. The root of the OSC
    /// fan-out: every family's handler is reached from here, so this is the
    /// one OSC function that holds `Terminal`.
    pub(in crate::terminal) fn osc_dispatch_impl(
        &mut self,
        params: &[&[u8]],
        _bell_terminated: bool,
    ) {
        debug::log_osc_dispatch(params);
        // SEC-003: the incremental guard in `advance_parser` already dropped
        // the over-cap payload bytes; drop the truncated dispatch whole.
        if self.security_state.osc_discard_dispatch {
            self.security_state.osc_discard_dispatch = false;
            self.report_oversize_iterm_image(params);
            return;
        }
        if params.is_empty() {
            return;
        }

        // Reject excessively large OSC data to prevent memory exhaustion (QA-012).
        let max = self.security_state.max_osc_data_length;
        let total_len: usize = params.iter().map(|p| p.len()).sum();
        if total_len > max {
            crate::debug_log!(
                "OSC",
                "OSC data too large: {} bytes (max {}), ignoring",
                total_len,
                max
            );
            self.report_oversize_iterm_image(params);
            return;
        }

        if let Ok(command) = std::str::from_utf8(params[0]) {
            if is_insecure_osc(&self.security_state, command) {
                crate::debug_log!(
                    "SECURITY",
                    "Blocked insecure OSC {} (disable_insecure_sequences=true)",
                    command
                );
                return;
            }

            match command {
                "0" | "2" | "21" | "23" => title::handle_osc_title(
                    &mut self.title_state,
                    &mut self.events,
                    command,
                    params,
                ),
                // OSC 22 is the pointer shape in its kitty/ghostty/iTerm2
                // meaning; xterm's icon-label pop stays on OSC 23.
                "22" => {
                    pointer::handle_osc_pointer(&mut self.pointer_state, &mut self.events, params)
                }
                "7" | "133" => shell::handle_osc_shell(shell::shell_ctx(self), command, params),
                "8" if self.hyperlinks_need_sweep(params) => {
                    self.sweep_hyperlinks();
                    handle_osc_hyperlink(
                        &mut self.hyperlink_state,
                        &mut self.events,
                        (self.cursor.row, self.cursor.col),
                        params,
                    )
                }
                "8" => handle_osc_hyperlink(
                    &mut self.hyperlink_state,
                    &mut self.events,
                    (self.cursor.row, self.cursor.col),
                    params,
                ),
                "9" | "777" | "934" | "99" => notify::handle_osc_notify(
                    &mut self.notifications_state,
                    &mut self.progress_state,
                    &mut self.events,
                    command,
                    params,
                ),
                "52" => {
                    if let Some((operation, mut content)) = clipboard::handle_osc_clipboard(
                        &mut self.clipboard_state,
                        &mut self.response_buffer,
                        params,
                    ) {
                        // The log's history keeps what it is given, so bound
                        // it as the event is bounded.
                        if let Some(text) = &mut content {
                            crate::terminal::sanitize_clipboard_content(
                                text,
                                self.clipboard_sync.max_event_bytes,
                            );
                        }
                        self.record_clipboard_sync(
                            crate::terminal::ClipboardTarget::Clipboard,
                            operation,
                            content,
                            false,
                        );
                    }
                }
                "4" | "104" | "10" | "11" | "12" | "110" | "111" | "112" => {
                    let before = self.theme.cell_colors();
                    self.change_defaults(|term| {
                        color::handle_osc_color(
                            &mut term.theme,
                            &mut term.response_buffer,
                            term.security_state.disable_insecure_sequences,
                            command,
                            params,
                        );
                    });
                    // Every cell naming a changed colour reads back differently.
                    if before != self.theme.cell_colors() {
                        self.invalidate_visible_screen();
                    }
                }
                "1337" => self.handle_osc_iterm(command, params),
                _ => {
                    crate::debug_log!("OSC", "Unsupported OSC command: {}", command);
                }
            }
        }
    }
}

/// `params[from..]` as the text it was before vte split it at every `;`.
///
/// vte keeps 16 parameters. For the commands `osc_folds_semicolon` names, the
/// OSC guard carries the later `;` inside the last one as
/// [`FOLDED_SEMICOLON`], which is turned back here.
fn join_params(params: &[&[u8]], from: usize) -> Vec<u8> {
    let mut text = params[from..].join(&b';');
    if params.len() == 16 {
        for byte in &mut text {
            if *byte == FOLDED_SEMICOLON {
                *byte = b';';
            }
        }
    }
    text
}

/// cap: Seconds between sweeps of dead OSC 8 links.
const HYPERLINK_SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

impl Terminal {
    /// Whether this OSC 8 names a new link the table has no room for, and
    /// the last sweep is old enough to pay for another.
    fn hyperlinks_need_sweep(&self, params: &[&[u8]]) -> bool {
        if params.len() < 3 {
            return false;
        }
        let url = join_params(params, 2);
        let Ok(url) = std::str::from_utf8(&url) else {
            return false;
        };
        let url = url.trim();
        !url.is_empty()
            && self.hyperlink_state.is_full_for(url)
            && self.hyperlink_state.id_of(url).is_none()
            && self
                .hyperlink_state
                .last_sweep
                .is_none_or(|at| at.elapsed() >= HYPERLINK_SWEEP_INTERVAL)
    }

    /// Drop the links no cell of either screen or the scrollback refers to.
    fn sweep_hyperlinks(&mut self) {
        let mut live = std::collections::HashSet::new();
        for grid in [&self.grid, &self.alt_grid] {
            let history = (0..grid.scrollback_len()).filter_map(|i| grid.scrollback_line(i));
            let screen = (0..grid.rows()).filter_map(|i| grid.row(i));
            for line in history.chain(screen) {
                live.extend(line.iter().filter_map(|cell| cell.flags.hyperlink_id));
            }
        }
        self.hyperlink_state
            .retain(|id| NonZeroU32::new(id).is_some_and(|id| live.contains(&id)));
        self.hyperlink_state.last_sweep = Some(std::time::Instant::now());
    }
}

/// Check if an OSC command should be filtered due to security settings
pub(crate) fn is_insecure_osc(security: &SecurityFlagsState, command: &str) -> bool {
    if !security.disable_insecure_sequences {
        return false;
    }

    matches!(command, "52" | "8" | "9" | "777" | "99")
}

/// OSC 8 hyperlink open/close.
///
/// Capability boundary (ARC-002): takes the hyperlink table, the event
/// broker, and the cursor position (row, col) rather than `&mut Terminal`.
pub(crate) fn handle_osc_hyperlink(
    hyperlink_state: &mut HyperlinkState,
    events: &mut EventBroker,
    (row, col): (usize, usize),
    params: &[&[u8]],
) {
    if params.len() >= 3 {
        // The URI is everything after the second `;`. vte splits the OSC at
        // every `;`, so a URI that contains one arrives in several pieces.
        let url = join_params(params, 2);
        if let Ok(url) = std::str::from_utf8(&url) {
            let url = url.trim();

            if url.is_empty() {
                hyperlink_state.current_hyperlink_id = None;
            } else {
                let id = hyperlink_state
                    .id_of(url)
                    .or_else(|| hyperlink_state.insert(url));
                // id >= 1 (next_hyperlink_id starts at 1); store as the
                // niche-optimized NonZeroU32 used on cells (ARC-010).
                hyperlink_state.current_hyperlink_id = id.and_then(NonZeroU32::new);
                let Some(id) = id else {
                    return;
                };

                events.push(crate::terminal::TerminalEvent::HyperlinkAdded {
                    url: url.to_string(),
                    row,
                    col,
                    id: Some(id),
                });
            }
        }
    } else if params.len() == 2 {
        hyperlink_state.current_hyperlink_id = None;
    }
}

#[cfg(test)]
mod tests;
