//! Control-line plumbing: bounded line reads, the read outcome enum,
//! log summaries, eviction-aware writes, and reply classification.

use super::*;

/// How one bounded fill attempt ended (SEC-127).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LineFill {
    /// `buf` ends in `\n`.
    Complete,
    /// `buf` grew past `max`; the caller answers %error and closes.
    Oversize,
    /// EOF; `buf` holds any unterminated final line.
    Eof,
}

/// Append bytes from `reader` to `buf` until a newline, EOF, or the budget
/// trips. Errors (a recv-timeout poll wake above all) propagate with `buf`
/// intact: the bytes stay raw until the line completes, so a wake that
/// splits a multi-byte UTF-8 char loses nothing.
pub(crate) fn fill_line_bounded<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<LineFill> {
    loop {
        if let Some(fill) = fill_line_step(reader, buf, max)? {
            return Ok(fill);
        }
    }
}

/// Take from `chunk` into `line` by the bounded rule: up to the newline, never
/// past `max` bytes plus the one that proves it oversize. Returns how many
/// bytes were taken and whether that settled the line.
fn absorb(chunk: &[u8], line: &mut Vec<u8>, max: usize) -> (usize, Option<LineFill>) {
    // max + 1 - len >= 1 while len <= max, and the Oversize return below
    // stops a caller the moment len exceeds max.
    let budget = max + 1 - line.len();
    let newline = chunk.iter().position(|&b| b == b'\n');
    let take = newline.map_or(chunk.len(), |i| i + 1).min(budget);
    line.extend_from_slice(&chunk[..take]);
    if line.len() > max {
        return (take, Some(LineFill::Oversize));
    }
    if line.last() == Some(&b'\n') {
        return (take, Some(LineFill::Complete));
    }
    (take, None)
}

/// One step of [`fill_line_bounded`]: take what `reader` has buffered or
/// can read once. `Ok(None)` means the line needs more bytes, and the
/// reader's buffer is empty, so the next `fill_buf` would block.
fn fill_line_step<R: BufRead>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Option<LineFill>> {
    let chunk = match reader.fill_buf() {
        Ok(chunk) => chunk,
        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => return Ok(None),
        Err(err) => return Err(err),
    };
    if chunk.is_empty() {
        return Ok(Some(LineFill::Eof));
    }
    let (take, fill) = absorb(chunk, buf, max);
    reader.consume(take);
    Ok(fill)
}

/// What [`read_control_line`] produced for one line of a connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ControlLine {
    /// A complete line (still carrying its `\n` when it had one), or an
    /// unterminated final line read before EOF.
    Line(String),
    /// The line passed the budget; the caller answers %error and closes.
    Oversize,
    /// A line that is not UTF-8, read through its newline so framing
    /// survives; carries its byte length.
    Undecodable(usize, Option<u8>),
    /// EOF with nothing pending, a read fault, or eviction: stop serving.
    Closed,
}

/// Read one control line (SEC-127's bounded accumulation). Bytes stay raw
/// across recv-timeout wakes — `read_line` would discard a partial whose
/// tail splits a multi-byte char — so a healthy sender's pause costs
/// nothing and only an evicted connection ends; the budget is checked per
/// chunk, so an unterminated stream trips it without a newline; UTF-8 is
/// decoded once, after the line is complete. An unterminated final line is
/// returned before EOF, matching `Lines`' last-item behavior.
/// [`read_control_line_waking`] runs `on_wake` at each recv-timeout wake: a
/// poll wake that finds a partly received line unchanged for `stall` ends
/// the connection, and a wake that finds new bytes restarts the clock.
#[cfg(test)]
pub(super) fn read_control_line<R: BufRead>(reader: &mut R, evicted: &AtomicBool) -> ControlLine {
    read_control_line_waking(reader, evicted, PARTIAL_LINE_STALL, || {})
}

/// [`read_control_line`] with the partial-line stall bound injected.
#[cfg(test)]
pub(super) fn read_control_line_within<R: BufRead>(
    reader: &mut R,
    evicted: &AtomicBool,
    stall: Duration,
) -> ControlLine {
    read_control_line_waking(reader, evicted, stall, || {})
}

/// The shared reader behind the wrappers: `on_wake` runs at each
/// recv-timeout wake — a wake that finds a partly received line unchanged
/// for `stall` ends the connection ([`PARTIAL_LINE_STALL`]), and a wake
/// that finds new bytes restarts the clock. The wake already exists for
/// eviction and the stall bound; a raw pane stream's watch rides it
/// instead of a thread of its own.
pub(super) fn read_control_line_waking<R: BufRead>(
    reader: &mut R,
    evicted: &AtomicBool,
    stall: Duration,
    mut on_wake: impl FnMut(),
) -> ControlLine {
    let mut buf: Vec<u8> = Vec::new();
    let mut last_len = 0;
    let mut last_progress = std::time::Instant::now();
    loop {
        match fill_line_bounded(reader, &mut buf, MAX_CONTROL_LINE_BYTES) {
            Ok(LineFill::Eof) if buf.is_empty() => return ControlLine::Closed,
            Ok(LineFill::Eof) => break,
            Ok(LineFill::Oversize) => return ControlLine::Oversize,
            Ok(LineFill::Complete) => break,
            Err(err) if is_poll_wake(&err) => {
                on_wake();
                if evicted.load(Ordering::Relaxed) {
                    return ControlLine::Closed;
                }
                if buf.len() != last_len {
                    last_len = buf.len();
                    last_progress = std::time::Instant::now();
                } else if !buf.is_empty() && last_progress.elapsed() >= stall {
                    log::warn!(
                        "par-mux: closing a client that left a {}-byte line unterminated for {}s",
                        buf.len(),
                        stall.as_secs()
                    );
                    return ControlLine::Closed;
                }
            }
            Err(_) => return ControlLine::Closed,
        }
    }
    decode(buf)
}

/// How a polled reader's wait ended.
#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Polled {
    /// The socket can be read.
    Readable,
    /// The connection's wake pipe was poked (an eviction).
    Woken,
    /// Nothing happened for the whole wait.
    TimedOut,
}

/// How much a polled reader takes from its socket at a time.
#[cfg(unix)]
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// The bytes a polled reader took from its socket and has not turned into
/// lines yet: one read can carry several commands.
#[cfg(unix)]
#[derive(Debug)]
pub(super) struct PolledLines {
    chunk: Vec<u8>,
    start: usize,
    end: usize,
}

#[cfg(unix)]
impl PolledLines {
    /// An empty accumulator with room for one socket read.
    pub(super) fn new() -> Self {
        Self {
            chunk: vec![0; READ_CHUNK_BYTES],
            start: 0,
            end: 0,
        }
    }

    /// The next control line from `src`, for a reader that parks in `poll(2)`
    /// on its socket and a wake pipe instead of waking on a recv timeout, so
    /// a connection with nothing to read has no timer at all (Unix).
    ///
    /// `wait` parks for at most the given time (`None`: no deadline) and
    /// says how it ended; `tick` is a period at which `on_timeout` runs
    /// anyway (a raw pane stream's watch keeps its cadence that way), and a
    /// partly received line still ends the connection once `stall` passes
    /// without new bytes. The socket is read only after `wait` reported it
    /// readable, so the read never blocks; bytes already read are used
    /// first.
    pub(super) fn read_line<R: std::io::Read, W, T>(
        &mut self,
        src: &mut R,
        evicted: &AtomicBool,
        stall: Duration,
        tick: Option<Duration>,
        mut wait: W,
        mut on_timeout: T,
    ) -> ControlLine
    where
        W: FnMut(Option<Duration>) -> Polled,
        T: FnMut(),
    {
        let mut buf: Vec<u8> = Vec::new();
        let mut last_progress = std::time::Instant::now();
        loop {
            if self.start < self.end {
                let (take, fill) = absorb(
                    &self.chunk[self.start..self.end],
                    &mut buf,
                    MAX_CONTROL_LINE_BYTES,
                );
                self.start += take;
                last_progress = std::time::Instant::now();
                match fill {
                    Some(LineFill::Complete) => break,
                    Some(LineFill::Oversize) => return ControlLine::Oversize,
                    Some(LineFill::Eof) => {}
                    None => continue,
                }
            }
            // The deadline is the end of a partly received line's stall
            // bound, and the tick when the caller has periodic work.
            let stall_left =
                (!buf.is_empty()).then(|| stall.saturating_sub(last_progress.elapsed()));
            let timeout = match (stall_left, tick) {
                (Some(stall_left), Some(tick)) => Some(stall_left.min(tick)),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            };
            match wait(timeout) {
                Polled::Readable => {}
                Polled::Woken => {
                    if evicted.load(Ordering::Relaxed) {
                        return ControlLine::Closed;
                    }
                    continue;
                }
                Polled::TimedOut => {
                    if evicted.load(Ordering::Relaxed) {
                        return ControlLine::Closed;
                    }
                    on_timeout();
                    if evicted.load(Ordering::Relaxed) {
                        return ControlLine::Closed;
                    }
                    if !buf.is_empty() && last_progress.elapsed() >= stall {
                        log::warn!(
                            "par-mux: closing a client that left a {}-byte line unterminated for {}s",
                            buf.len(),
                            stall.as_secs()
                        );
                        return ControlLine::Closed;
                    }
                    continue;
                }
            }
            let read = match src.read(&mut self.chunk) {
                Ok(read) => read,
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return ControlLine::Closed,
            };
            if read == 0 {
                // EOF: an unterminated final line is still a line.
                return if buf.is_empty() {
                    ControlLine::Closed
                } else {
                    decode(buf)
                };
            }
            self.start = 0;
            self.end = read;
        }
        decode(buf)
    }
}

fn decode(buf: Vec<u8>) -> ControlLine {
    // PM-021: whether the frame looked like JSON ({ ... }) — a hook
    // reporter's first frame — so the refusal speaks JSON.
    let first = buf.first().copied();
    match String::from_utf8(buf) {
        Ok(line) => ControlLine::Line(line),
        Err(err) => ControlLine::Undecodable(err.as_bytes().len(), first),
    }
}

/// True when a dispatch reply block ends in `%error` — the daemon's
/// rejection shape ([`emit_block`] with `ok: false`).
pub(super) fn reply_is_error(reply: &str) -> bool {
    reply
        .lines()
        .last()
        .is_some_and(|l| l.starts_with("%error"))
}

/// Commands whose arguments carry user data (typed input, clipboard):
/// logged as name, target and size only (SEC-132).
pub(super) const PAYLOAD_COMMANDS: &[&str] = &["send-keys", "set-buffer"];

/// A command line reduced for logging. A [`PAYLOAD_COMMANDS`] line keeps
/// only its name, a leading `-t` target and its size, so it is safe to log
/// whether or not it parses; an environment-setting line keeps its variable
/// names with every value redacted (SEC-006); any other line keeps its head
/// and size, cut on a char boundary.
pub(super) fn summarize_line(line: &str) -> String {
    const HEAD: usize = 120;
    let mut tokens = line.split_whitespace();
    let name = tokens.next();
    if let Some(name) = name.filter(|name| PAYLOAD_COMMANDS.contains(name)) {
        // The target is read only from the leading flag, so a `-t` quoted
        // inside a payload can never pull a payload token into the log.
        let target = match (tokens.next(), tokens.next()) {
            (Some("-t"), Some(value)) => format!(" -t {value}"),
            _ => String::new(),
        };
        return format!("{name}{target} [payload redacted, {} bytes]", line.len());
    }
    let redacted = name.and_then(|name| redact_env_values(name, line));
    let shown = redacted.as_deref().unwrap_or(line);
    if shown.len() <= HEAD {
        return match redacted {
            Some(r) => format!("{r} ({} bytes)", line.len()),
            None => line.to_string(),
        };
    }
    let cut = shown
        .char_indices()
        .take_while(|(i, _)| *i < HEAD)
        .map(|(i, _)| i)
        .last()
        .unwrap_or(0);
    format!("{}... ({} bytes total)", &shown[..cut], line.len())
}

/// Log form of a line that can carry environment values (SEC-006), or
/// `None` for any other command. Words are split with the parser's own
/// quoting grammar so a quoted value never leaks a fragment.
///
/// - `set-environment`: flags and the variable name survive; every word
///   after the name is replaced (after `--`, the next word is the name).
/// - `new-session`: each `-e NAME=VALUE` keeps `NAME=` with the value
///   replaced; an `-e` word without `=` is replaced whole.
///
/// The caller applies the same head cut as for any other line.
fn redact_env_values(name: &str, line: &str) -> Option<String> {
    const REDACTED: &str = "[redacted]";
    let words = crate::mux::command::shell_split(line);
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    match name {
        "set-environment" => {
            let mut iter = words.into_iter();
            out.extend(iter.next());
            let mut seen_name = false;
            let mut flags_done = false;
            while let Some(word) = iter.next() {
                if seen_name {
                    out.push(REDACTED.to_string());
                } else if flags_done {
                    out.push(word);
                    seen_name = true;
                } else if word == "--" {
                    out.push(word);
                    flags_done = true;
                } else if word == "-t" {
                    out.push(word);
                    out.extend(iter.next());
                } else if word.starts_with('-') {
                    out.push(word);
                } else {
                    out.push(word);
                    seen_name = true;
                }
            }
        }
        "new-session" => {
            let mut iter = words.into_iter();
            while let Some(word) = iter.next() {
                let is_env = word == "-e";
                out.push(word);
                if is_env {
                    if let Some(assignment) = iter.next() {
                        out.push(match assignment.split_once('=') {
                            Some((key, _)) => format!("{key}={REDACTED}"),
                            None => REDACTED.to_string(),
                        });
                    }
                }
            }
        }
        _ => return None,
    }
    Some(out.join(" "))
}

/// Write one line, tolerating send-timeout wakes: a healthy slow consumer's
/// buffer-full pause retries the remaining bytes, while an evicted client's
/// pause abandons the line — the connection is being torn down.
pub(super) fn write_line(
    writer: &mut LocalStream,
    line: &str,
    evicted: &AtomicBool,
) -> std::io::Result<()> {
    let mut buf = line.as_bytes();
    loop {
        match writer.write(buf) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "the client socket wrote zero bytes",
                ));
            }
            Ok(n) => {
                buf = &buf[n..];
                if buf.is_empty() {
                    return writer.flush();
                }
            }
            Err(err) if is_poll_wake(&err) => {
                if evicted.load(Ordering::Relaxed) {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

/// Whether an I/O error is a send/recv-timeout wake rather than a fault —
/// the timeout-driven poll loop's transient, to be retried or examined.
pub(crate) fn is_poll_wake(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}
