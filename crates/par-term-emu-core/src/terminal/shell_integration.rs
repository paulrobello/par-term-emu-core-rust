//! Shell integration data types
//!
//! Provides types for tracking command execution and shell integration statistics.

/// Information about a command execution
#[derive(Debug, Clone)]
pub struct CommandExecution {
    /// Command that was executed
    pub command: String,
    /// Current working directory when command was run
    pub cwd: Option<String>,
    /// Start timestamp (milliseconds since epoch)
    pub start_time: u64,
    /// End timestamp (milliseconds since epoch)
    pub end_time: Option<u64>,
    /// Exit code
    pub exit_code: Option<i32>,
    /// Command duration in milliseconds
    pub duration_ms: Option<u64>,
    /// Whether command succeeded (exit code 0)
    pub success: Option<bool>,
    /// Absolute start row of the output zone
    pub output_start_row: Option<usize>,
    /// Absolute end row of the output zone
    pub output_end_row: Option<usize>,
}

/// Command output record combining execution metadata with extracted output text
#[derive(Debug, Clone)]
pub struct CommandOutput {
    /// Command that was executed
    pub command: String,
    /// Current working directory when command was run
    pub cwd: Option<String>,
    /// Exit code
    pub exit_code: Option<i32>,
    /// Extracted output text
    pub output: String,
}

/// Shell integration statistics
#[derive(Debug, Clone)]
pub struct ShellIntegrationStats {
    /// Total commands executed
    pub total_commands: usize,
    /// Successful commands (exit code 0)
    pub successful_commands: usize,
    /// Failed commands (non-zero exit code)
    pub failed_commands: usize,
    /// Average command duration (milliseconds)
    pub avg_duration_ms: f64,
    /// Total execution time (milliseconds)
    pub total_duration_ms: u64,
}

use crate::terminal::{BadgeState, CommandHistoryState, EventBroker, ShellState, Terminal};

impl CommandHistoryState {
    /// Move or forget the output rows of the commands: `map` gets a command's
    /// start and end (`None` while it runs) and returns where they are now,
    /// or `None` when its output is gone. A start past its end means the
    /// command printed nothing.
    pub(crate) fn map_output_rows(
        &mut self,
        mut map: impl FnMut(usize, Option<usize>) -> Option<(usize, Option<usize>)>,
    ) {
        for execution in self
            .command_history
            .iter_mut()
            .chain(self.current_command.as_mut())
        {
            let Some(start) = execution.output_start_row else {
                continue;
            };
            let rows = map(start, execution.output_end_row);
            (execution.output_start_row, execution.output_end_row) = match rows {
                Some((start, end)) => (Some(start), end),
                None => (None, None),
            };
        }
    }

    /// Move the output rows through a resize: `first` says where a row's
    /// first cell went, `None` when it is gone, and `last` where its last did.
    pub(crate) fn move_output_rows(
        &mut self,
        first: impl Fn(usize) -> Option<usize>,
        last: impl Fn(usize) -> Option<usize>,
    ) {
        self.map_output_rows(|start, end| {
            let new_start = first(start)?;
            let new_end = match end {
                // Printed nothing: the end stays above the start.
                Some(end) if start > end => Some(new_start.checked_sub(1)?),
                Some(end) => Some(last(end)?),
                None => None,
            };
            Some((new_start, new_end))
        });
    }

    /// Forget the output of every command.
    pub(crate) fn forget_output_rows(&mut self) {
        self.map_output_rows(|_, _| None);
    }

    /// Count the output rows from row `top`, the screen's first, after the
    /// saved lines above it were dropped. Output that began in them is
    /// forgotten.
    pub(crate) fn drop_output_rows_above(&mut self, top: usize) {
        self.map_output_rows(|start, end| {
            // Printed nothing: the end stays above the start.
            let empty = end.is_some_and(|end| end < start);
            let start = start.checked_sub(top)?.max(usize::from(empty));
            let end = end.map(|end| if empty { start - 1 } else { end - top });
            Some((start, end))
        });
    }

    /// Forget the output of the commands whose output reaches row `top` or
    /// below, which an erase of the screen removed. A running command's output
    /// reaches the screen; `finished_only` keeps it.
    pub(crate) fn forget_output_rows_from(&mut self, top: usize, finished_only: bool) {
        self.map_output_rows(|start, end| {
            let erased = match end {
                // Printed nothing: nothing to lose above the screen.
                Some(end) if start > end => start >= top,
                Some(end) => end >= top,
                None => !finished_only,
            };
            (!erased).then_some((start, end))
        });
    }
}

impl Terminal {
    // === Feature 31: Shell Integration++ ===

    /// Start tracking a command execution
    pub fn start_command_execution(&mut self, command: String) {
        let execution = CommandExecution {
            command,
            cwd: self
                .shell_state
                .shell_integration
                .cwd()
                .map(|s| s.to_string()),
            start_time: crate::text_utils::unix_millis(),
            end_time: None,
            exit_code: None,
            duration_ms: None,
            success: None,
            output_start_row: None, // Will be set when Output zone opens
            output_end_row: None,
        };
        self.command_history_state.current_command = Some(execution);
    }

    /// End tracking the current command execution
    pub fn end_command_execution(&mut self, exit_code: Option<i32>) {
        if let Some(mut execution) = self.command_history_state.current_command.take() {
            let now = crate::text_utils::unix_millis();
            execution.end_time = Some(now);
            // `start_time` is wall-clock time, which can be set back.
            execution.duration_ms = Some(now.saturating_sub(execution.start_time));
            execution.exit_code = exit_code;
            execution.success = exit_code.map(|c| c == 0);

            // Only set end row if we had a start row (i.e. an Output zone was opened)
            if execution.output_start_row.is_some() {
                // At column 0 nothing is on the cursor row yet: it is where
                // the next prompt goes, so the output ends on the row above.
                let row = self.grid.screen_top_row() + self.cursor.row;
                execution.output_end_row =
                    Some(row.saturating_sub(usize::from(self.cursor.col == 0)));
            }

            self.record_command(execution);
        }
    }

    /// Record a command execution in history
    pub fn record_command(&mut self, execution: CommandExecution) {
        self.command_history_state.command_history.push(execution);
        if self.command_history_state.command_history.len() > self.host.max_command_history {
            self.command_history_state.command_history.remove(0);
        }
    }

    /// Get command history
    pub fn get_command_history(&self) -> &[CommandExecution] {
        &self.command_history_state.command_history
    }

    /// Get the currently executing command
    pub fn get_current_command(&self) -> Option<&CommandExecution> {
        self.command_history_state.current_command.as_ref()
    }

    /// Get shell integration statistics
    pub fn get_shell_stats(&self) -> ShellIntegrationStats {
        let total = self.command_history_state.command_history.len();
        let successful = self
            .command_history_state
            .command_history
            .iter()
            .filter(|c| c.success == Some(true))
            .count();
        let failed = self
            .command_history_state
            .command_history
            .iter()
            .filter(|c| c.success == Some(false))
            .count();
        let total_ms: u64 = self
            .command_history_state
            .command_history
            .iter()
            .filter_map(|c| c.duration_ms)
            .sum();

        ShellIntegrationStats {
            total_commands: total,
            successful_commands: successful,
            failed_commands: failed,
            avg_duration_ms: if total > 0 {
                total_ms as f64 / total as f64
            } else {
                0.0
            },
            total_duration_ms: total_ms,
        }
    }

    /// Alias for get_shell_stats
    pub fn get_shell_integration_stats(&self) -> ShellIntegrationStats {
        self.get_shell_stats()
    }

    /// Record a CWD change
    pub fn record_cwd_change(&mut self, change: crate::terminal::CwdChange) {
        record_cwd_change(
            &mut self.shell_state,
            &mut self.badge_state,
            &mut self.events,
            &mut self.command_history_state,
            self.host.max_cwd_history,
            change,
        );
    }

    /// Get CWD change history
    pub fn get_cwd_history(&self) -> &[crate::terminal::event::CwdChange] {
        &self.command_history_state.cwd_changes
    }

    /// Alias for get_cwd_history
    pub fn get_cwd_changes(&self) -> &[crate::terminal::event::CwdChange] {
        self.get_cwd_history()
    }

    /// Set the maximum number of command history entries to retain
    pub fn set_max_command_history(&mut self, max: usize) {
        self.host.max_command_history = max;
        if self.command_history_state.command_history.len() > max {
            self.command_history_state
                .command_history
                .drain(0..self.command_history_state.command_history.len() - max);
        }
    }

    /// Set the maximum number of CWD change entries to retain
    pub fn set_max_cwd_history(&mut self, max: usize) {
        self.host.max_cwd_history = max;
        if self.command_history_state.cwd_changes.len() > max {
            self.command_history_state
                .cwd_changes
                .drain(0..self.command_history_state.cwd_changes.len() - max);
        }
    }

    /// Clear command execution history
    pub fn clear_command_history(&mut self) {
        self.command_history_state.command_history.clear();
    }

    /// Clear CWD change history
    pub fn clear_cwd_history(&mut self) {
        self.command_history_state.cwd_changes.clear();
    }

    /// Get output for a command by history index
    /// index 0 is the most recent command
    pub fn get_command_output(&self, index: usize) -> Option<CommandOutput> {
        let len = self.command_history_state.command_history.len();
        if index >= len {
            return None;
        }
        let execution = &self.command_history_state.command_history[len - 1 - index];

        // Use destructuring to ensure we have both rows
        let (start, end) = match (execution.output_start_row, execution.output_end_row) {
            (Some(s), Some(e)) => (s, e),
            _ => return None, // Missing output markers
        };

        // Check if output has been evicted from scrollback
        if start < self.grid.oldest_row() {
            return None; // Output partially or fully evicted
        }

        // `end` before `start` means the command printed nothing.
        let output = if start > end {
            String::new()
        } else {
            self.extract_text_from_row_range(start, end)
                .unwrap_or_default()
        };

        Some(CommandOutput {
            command: execution.command.clone(),
            cwd: execution.cwd.clone(),
            exit_code: execution.exit_code,
            output,
        })
    }

    /// Get all command outputs in history, most recent first
    pub fn get_command_outputs(&self) -> Vec<CommandOutput> {
        (0..self.command_history_state.command_history.len())
            .filter_map(|i| self.get_command_output(i))
            .collect()
    }
}

/// Make `hostname`/`username` current and publish what changed. The working
/// directory is not touched.
pub(crate) fn record_host_change(
    shell: &mut ShellState,
    badge: &mut BadgeState,
    events: &mut EventBroker,
    hostname: Option<String>,
    username: Option<String>,
) {
    let old_hostname = std::mem::replace(&mut shell.last_hostname, hostname.clone());
    let old_username = std::mem::replace(&mut shell.last_username, username.clone());
    shell.shell_integration.set_hostname(hostname.clone());
    shell.shell_integration.set_username(username.clone());

    match hostname {
        Some(ref h) => badge.session_variables.set_hostname(h.clone()),
        None => badge.session_variables.hostname = None,
    }
    match username {
        Some(ref u) => badge.session_variables.set_username(u.clone()),
        None => badge.session_variables.username = None,
    }
    badge.changed |= hostname != old_hostname || username != old_username;

    if hostname != old_hostname {
        events.push(crate::terminal::TerminalEvent::EnvironmentChanged {
            key: "hostname".to_string(),
            value: hostname.clone().unwrap_or_default(),
            old_value: old_hostname.clone(),
        });
    }
    if hostname != old_hostname || username != old_username {
        events.push(crate::terminal::TerminalEvent::RemoteHostTransition {
            hostname: hostname.unwrap_or_else(|| "localhost".to_string()),
            username: username.clone(),
            old_hostname,
            old_username: old_username.clone(),
        });
    }
    if username != old_username {
        events.push(crate::terminal::TerminalEvent::EnvironmentChanged {
            key: "username".to_string(),
            value: username.unwrap_or_default(),
            old_value: old_username,
        });
    }
}

/// Apply a working-directory change: update shell-integration and badge
/// session state, publish the CwdChanged / EnvironmentChanged /
/// RemoteHostTransition events, and append to the capped CWD history.
///
/// Capability boundary (ARC-002): shared by `Terminal::record_cwd_change`
/// and the OSC 7 / OSC 1337 CurrentDir / RemoteHost handlers.
pub(crate) fn record_cwd_change(
    shell: &mut ShellState,
    badge: &mut BadgeState,
    events: &mut EventBroker,
    history: &mut CommandHistoryState,
    max_cwd_history: usize,
    change: crate::terminal::CwdChange,
) {
    let old_cwd = shell.shell_integration.cwd().map(|s| s.to_string());

    // Update current state
    shell.shell_integration.set_cwd(change.new_cwd.clone());
    badge.session_variables.set_path(change.new_cwd.clone());
    badge.changed = true;

    // Emit CwdChanged event
    events.push(crate::terminal::TerminalEvent::CwdChanged(change.clone()));

    // Emit EnvironmentChanged event for CWD
    events.push(crate::terminal::TerminalEvent::EnvironmentChanged {
        key: "cwd".to_string(),
        value: change.new_cwd.clone(),
        old_value: old_cwd,
    });

    record_host_change(
        shell,
        badge,
        events,
        change.hostname.clone(),
        change.username.clone(),
    );

    history.cwd_changes.push(change);
    if history.cwd_changes.len() > max_cwd_history {
        history.cwd_changes.remove(0);
    }
}

#[cfg(test)]
mod clock_tests {
    use crate::terminal::Terminal;

    /// v2-12: the wall clock can be set back while a command runs.
    #[test]
    fn a_command_started_in_the_future_has_no_duration() {
        let mut term = Terminal::new(10, 3);
        term.start_command_execution("x".to_string());
        if let Some(running) = term.command_history_state.current_command.as_mut() {
            running.start_time += 60_000;
        }
        term.end_command_execution(Some(0));
        assert_eq!(term.get_command_history()[0].duration_ms, Some(0));
    }
}
