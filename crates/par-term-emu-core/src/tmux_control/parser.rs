//! [`TmuxControlParser`]: the control-mode line buffer and parse state machine.

use super::TmuxNotification;

/// What `tmux -CC` puts directly in front of its first `%begin`.
const DCS_OPENER: &[u8] = b"\x1bP1000p";
const BEGIN: &[u8] = b"%begin";

/// A line that arrives whole in one call is not held, so it has no limit.
///
/// cap: Bytes of an unended control mode line kept between reads; a longer line is dropped.
const MAX_UNENDED_LINE: usize = 16 * 1024 * 1024;

/// Where auto-detection stands after looking at the unconsumed bytes.
enum Opener {
    /// The control protocol starts at `control`; terminal output ends at
    /// `output` (the DCS opener between them is consumed).
    Found {
        output: usize,
        control: usize,
    },
    /// The bytes from here on may still become an opener.
    Partial(usize),
    Absent,
}

/// Parser for tmux control protocol messages
pub struct TmuxControlParser {
    /// Buffer for accumulating incomplete lines
    line_buffer: Vec<u8>,
    /// The command number of the reply block the stream is inside: every
    /// line up to its `%end` or `%error` is the command's output.
    reply: Option<u32>,
    /// How much of `line_buffer` is known to hold no newline.
    searched: usize,
    /// Whether the rest of an over-long line is being thrown away.
    skipping: bool,
    /// Whether we're currently in control mode
    control_mode: bool,
    /// Whether to auto-detect control mode when we see %begin
    /// This helps handle race conditions where data arrives before
    /// set_control_mode(true) is called
    auto_detect: bool,
    /// The start of a possible opener that a read ended inside.
    held: Vec<u8>,
    /// Whether the terminal output passed through so far ends a line.
    at_line_start: bool,
}

impl TmuxControlParser {
    /// Create a new tmux control protocol parser
    pub fn new(control_mode: bool) -> Self {
        Self {
            line_buffer: Vec::new(),
            reply: None,
            searched: 0,
            skipping: false,
            control_mode,
            auto_detect: false,
            held: Vec::new(),
            at_line_start: true,
        }
    }

    /// Enable or disable control mode
    ///
    /// Enabling it also enables auto-detect, so the mode ends at `%exit` (see
    /// [`parse`](Self::parse)).
    pub fn set_control_mode(&mut self, enabled: bool) {
        self.control_mode = enabled;
        if !enabled {
            self.reply = None;
        }
        self.at_line_start = true;
        // When explicitly enabling control mode, also enable auto-detect
        // so we catch the %begin even if there's a race condition
        if enabled {
            self.auto_detect = true;
        }
    }

    /// Check if control mode is enabled
    pub fn is_control_mode(&self) -> bool {
        self.control_mode
    }

    /// Enable auto-detection of control mode
    ///
    /// When enabled, the parser will automatically switch to control mode
    /// when it sees a `%begin` notification. This helps handle race conditions
    /// where tmux output arrives before set_control_mode(true) is called.
    pub fn set_auto_detect(&mut self, enabled: bool) {
        if enabled && !self.auto_detect {
            self.at_line_start = true;
        }
        self.auto_detect = enabled;
    }

    /// Hand back the bytes held for a possible opener, for a caller that is
    /// turning detection off and has to show them.
    pub(crate) fn take_held(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }

    /// Check if auto-detection is enabled
    pub fn is_auto_detect(&self) -> bool {
        self.auto_detect
    }

    /// Parse incoming data and extract notifications
    ///
    /// Returns a vector of notifications parsed from the data.
    /// Any unparsed data is buffered for the next call.
    ///
    /// When auto-detect is enabled and control mode is off, the parser will
    /// scan for `%begin` in the data. If found, it will:
    /// 1. Return any data before `%begin` as TerminalOutput
    /// 2. Switch to control mode
    /// 3. Parse the remaining data as tmux control protocol
    ///
    /// With auto-detect on, control mode ends at a `%exit` line outside a
    /// reply block: what follows it, in the same read or a later one, is
    /// terminal output again, and a later opener switches the mode back on.
    /// Without auto-detect (a parser from `new(true)` that never had the mode
    /// or detection set) every byte stays control protocol.
    pub fn parse(&mut self, data: &[u8]) -> Vec<TmuxNotification> {
        if !self.control_mode && !self.auto_detect {
            if data.is_empty() {
                return Vec::new();
            }
            let mut output = self.take_held();
            output.extend_from_slice(data);
            return vec![TmuxNotification::TerminalOutput { data: output }];
        }

        let mut notifications = Vec::new();
        let mut buf;
        // How much of `buf` is known to hold no newline.
        let mut searched = 0;
        if self.control_mode {
            let mut data = data;
            buf = std::mem::take(&mut self.line_buffer);
            searched = self.searched;
            buf.append(&mut self.held);
            if self.skipping {
                match data.iter().position(|&b| b == b'\n') {
                    Some(newline) => {
                        data = &data[newline + 1..];
                        self.skipping = false;
                    }
                    None => data = &[],
                }
            }
            buf.extend_from_slice(data);
        } else {
            buf = std::mem::take(&mut self.held);
            buf.extend_from_slice(data);
        }

        // One read may hold any number of control sessions: walk `buf` by
        // offset, switching between detection and parsing.
        let mut at = 0;
        loop {
            if !self.control_mode {
                match self.detect(&buf[at..], &mut notifications) {
                    Some(control) => at += control,
                    None => break,
                }
            }
            let consumed = self.parse_control_data(&buf[at..], searched, &mut notifications);
            at += consumed;
            searched = 0;
            if self.control_mode {
                buf.drain(..at);
                self.keep_unended(buf);
                break;
            }
        }
        notifications
    }

    /// Pass terminal output through until an opener switches control mode on,
    /// and say where in `data` the control protocol starts. An opener may
    /// arrive over any number of reads.
    fn detect(&mut self, data: &[u8], notifications: &mut Vec<TmuxNotification>) -> Option<usize> {
        let (output, control) = match self.find_opener(data) {
            Opener::Found { output, control } => (output, Some(control)),
            Opener::Partial(at) => {
                self.held = data[at..].to_vec();
                (at, None)
            }
            Opener::Absent => (data.len(), None),
        };

        if output > 0 {
            self.at_line_start = data[output - 1] == b'\n';
            notifications.push(TmuxNotification::TerminalOutput {
                data: data[..output].to_vec(),
            });
        }
        if control.is_some() {
            self.control_mode = true;
            // A new session owes nothing to a line the last one never ended.
            self.skipping = false;
        }
        control
    }

    /// The first opener, or possible start of one: `%begin` at the start of a
    /// line, or anywhere behind the DCS sequence that announces control mode.
    fn find_opener(&self, data: &[u8]) -> Opener {
        for (at, &byte) in data.iter().enumerate() {
            let line_start = match at {
                0 => self.at_line_start,
                _ => data[at - 1] == b'\n',
            };
            let prefix: &[u8] = match byte {
                b'\x1b' => DCS_OPENER,
                b'%' if line_start => b"",
                _ => continue,
            };
            let rest = &data[at..];
            let len = prefix.len() + BEGIN.len();
            if !prefix.iter().chain(BEGIN).zip(rest).all(|(a, b)| a == b) {
                continue;
            }
            match rest.get(len) {
                Some(b' ' | b'\n') => {
                    return Opener::Found {
                        output: at,
                        control: at + prefix.len(),
                    }
                }
                Some(_) => {}
                None => return Opener::Partial(at),
            }
        }
        Opener::Absent
    }

    /// Where the control protocol starts in `data`, if a whole opener is there.
    #[cfg(test)]
    pub(super) fn find_control_mode_start(&self, data: &[u8]) -> Option<usize> {
        match self.find_opener(data) {
            Opener::Found { control, .. } => Some(control),
            _ => None,
        }
    }

    /// Parse the complete lines of `data` as tmux control protocol and return
    /// how many bytes they took. With auto-detect on, a `%exit` line outside
    /// a reply block ends control mode and nothing behind it is read here.
    fn parse_control_data(
        &mut self,
        data: &[u8],
        searched: usize,
        notifications: &mut Vec<TmuxNotification>,
    ) -> usize {
        // Process complete lines
        let mut start = 0;
        let mut from = searched;
        while let Some(found) = data[from..].iter().position(|&b| b == b'\n') {
            let newline = from + found;
            // Without the newline, and without the \r tmux sends before it
            let line = &data[start..newline];
            let line = line.strip_suffix(b"\r").unwrap_or(line);

            if let Some(open) = self.reply {
                match closing_line(line, open) {
                    Some(closing) => {
                        self.reply = None;
                        notifications.push(closing);
                    }
                    None => notifications.push(TmuxNotification::ReplyBody {
                        command_number: open,
                        data: line.to_vec(),
                    }),
                }
            } else {
                let line = line.strip_prefix(DCS_OPENER).unwrap_or(line);
                if let Some(notification) = super::line::parse_line(line) {
                    if let TmuxNotification::Begin { command_number, .. } = notification {
                        self.reply = Some(command_number);
                    }
                    let exit = matches!(notification, TmuxNotification::Exit { .. });
                    notifications.push(notification);
                    if exit && self.auto_detect {
                        self.control_mode = false;
                        self.searched = 0;
                        self.at_line_start = true;
                        return newline + 1;
                    }
                }
            }
            start = newline + 1;
            from = start;
        }
        start
    }

    /// Keep the unended line for the next read.
    fn keep_unended(&mut self, line: Vec<u8>) {
        self.line_buffer = line;
        self.searched = self.line_buffer.len();

        if self.line_buffer.len() > MAX_UNENDED_LINE {
            self.line_buffer = Vec::new();
            self.searched = 0;
            self.skipping = true;
        }
    }

    /// Unescape tmux output data (octal escape sequences)
    #[cfg(test)]
    pub(super) fn unescape_output(s: &[u8]) -> Vec<u8> {
        super::line::unescape_output(s)
    }

    /// Clear the internal line buffer and forget an open reply block
    pub fn clear_buffer(&mut self) {
        self.reply = None;
        self.line_buffer.clear();
        self.searched = 0;
        self.skipping = false;
        self.held.clear();
    }

    /// Get the current size of the internal line buffer
    pub fn buffer_len(&self) -> usize {
        self.line_buffer.len()
    }
}

/// `line` as the `%end` or `%error` that closes reply block `open`.
fn closing_line(line: &[u8], open: u32) -> Option<TmuxNotification> {
    if !line.starts_with(b"%end ") && !line.starts_with(b"%error ") {
        return None;
    }
    super::line::parse_line(line).filter(|closing| {
        matches!(
            closing,
            TmuxNotification::End { command_number, .. }
            | TmuxNotification::Error { command_number, .. }
                if *command_number == open
        )
    })
}
