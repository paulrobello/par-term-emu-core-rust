//! The mirror's daemon-connection plumbing: the ordered line reader,
//! the request/reply `command` helper, and the `pane-info` reply parser.

use crate::mux::LocalStream;
use interprocess::TryClone as _;
use std::cell::RefCell;
use std::io::{self, BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often a blocked input write looks at whether it is still wanted.
const INPUT_SEND_TIMEOUT: Duration = Duration::from_millis(200);

/// Which daemon is at the other end of a connection. Pane numbers start over
/// with a new daemon, so a connection to another one must not be used for the
/// same pane. The peer pid where the platform gives it (not macOS), and on
/// Unix the socket file, which every daemon creates anew. Its birth time, not
/// its change time: a `chmod` or `touch` must not make it another daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct DaemonId {
    pid: Option<i64>,
    socket: Option<(u64, u64, Option<std::time::SystemTime>)>,
}

impl DaemonId {
    pub(super) fn of(stream: &LocalStream, socket: &std::path::Path) -> Self {
        #[cfg(unix)]
        use interprocess::local_socket::traits::StreamCommon as _;
        let creds = stream.peer_creds().ok();
        #[cfg(unix)]
        let socket = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(socket)
                .ok()
                .map(|m| (m.dev(), m.ino(), m.created().ok()))
        };
        #[cfg(not(unix))]
        let socket = {
            let _ = socket;
            None
        };
        Self {
            pid: creds.and_then(|creds| creds.pid()).map(i64::from),
            socket,
        }
    }
}

/// The connection a mirror's input goes out on, apart from the one its drain
/// reads. The daemon runs `send-keys` on the connection's reader thread, and
/// that blocks while the program does not read its input (STREAMSTATE-02).
pub(super) struct InputConn {
    writer: LocalStream,
    replies: Arc<ExpectedReplies>,
    pub(super) daemon: DaemonId,
}

/// What an [`InputConn`]'s reader still waits for. Closing the connection
/// loses the commands the daemon has not read, so the reader stays until each
/// whole command has its reply.
#[derive(Default)]
struct ExpectedReplies {
    /// Commands written in full.
    sent: AtomicUsize,
    /// The connection is dropped: stop once `sent` replies are in.
    dropped: AtomicBool,
}

impl InputConn {
    pub(super) fn open(socket: &std::path::Path) -> io::Result<Self> {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Stream as _;
        let mut writer = crate::mux::ipc::connect_local_stream_bounded(
            socket,
            Instant::now() + super::MUX_REPLY_TIMEOUT,
        )?;
        let reader = writer.try_clone()?;
        let daemon = DaemonId::of(&writer, socket);
        // Named pipes take no timeout; there a blocked write just blocks.
        let _ = writer.set_send_timeout(Some(INPUT_SEND_TIMEOUT));
        // The prelude is one.
        let replies = Arc::new(ExpectedReplies {
            sent: AtomicUsize::new(1),
            dropped: AtomicBool::new(false),
        });
        let expected = Arc::clone(&replies);
        std::thread::Builder::new()
            .name("mux-input-reader".to_string())
            .spawn(move || discard_replies(reader, &expected))?;
        // An older daemon refuses the flag and pushes output to be discarded.
        writeln!(writer, "{}", crate::mux::client::COMMAND_ONLY_PRELUDE)?;
        Ok(Self {
            writer,
            replies,
            daemon,
        })
    }

    /// Write one command line, all of `bytes`, waiting as long as `abandoned`
    /// says no.
    pub(super) fn send(
        &mut self,
        mut bytes: &[u8],
        abandoned: impl Fn() -> bool,
    ) -> io::Result<()> {
        use io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
        while !bytes.is_empty() {
            match self.writer.write(bytes) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(sent) => bytes = &bytes[sent..],
                Err(err) if matches!(err.kind(), Interrupted | TimedOut | WouldBlock) => {
                    if abandoned() {
                        return Err(io::ErrorKind::BrokenPipe.into());
                    }
                }
                Err(err) => return Err(err),
            }
        }
        self.replies.sent.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

impl Drop for InputConn {
    fn drop(&mut self) {
        // One more reply, which also wakes the reader. A command cut short
        // and this one make one line, and so one reply.
        self.replies.sent.fetch_add(1, Ordering::Release);
        self.replies.dropped.store(true, Ordering::Release);
        if writeln!(self.writer, "list-panes").is_err() {
            self.replies.sent.fetch_sub(1, Ordering::Release);
        }
    }
}

/// Read the input connection so the daemon never evicts it, logging the
/// commands it refused: a rejected `send-keys` has no other trace.
fn discard_replies(stream: LocalStream, expected: &ExpectedReplies) {
    let mut reply = Vec::new();
    let mut answered = 0usize;
    for line in BufReader::new(stream).split(b'\n') {
        let Ok(line) = line else { break };
        if line.starts_with(b"%begin") {
            reply.clear();
        } else if line.starts_with(b"%end") || line.starts_with(b"%error") {
            answered += 1;
            // The first reply is the prelude's.
            if line.starts_with(b"%error") && answered > 1 {
                crate::debug_error!(
                    "STREAMING",
                    "mux daemon rejected pane input: {}",
                    reply.join(" | ")
                );
            }
        } else if !line.starts_with(b"%") && reply.len() < 4 {
            reply.push(String::from_utf8_lossy(&line).into_owned());
        }
        if expected.dropped.load(Ordering::Acquire)
            && answered >= expected.sent.load(Ordering::Acquire)
        {
            break;
        }
    }
}

/// Daemon lines buffered between the reader thread and their consumer. When
/// full, the reader stops reading and the socket pushes back on the daemon,
/// as it did when the drain read the socket directly.
const MUX_LINE_BACKLOG: usize = 256;

/// The daemon connection's lines, read in order by one thread.
///
/// Named pipes reject I/O timeouts, so a reply deadline cannot be a socket
/// read timeout; it is a `recv_timeout` on this channel instead. The same
/// receiver moves to the drain thread after the handshake, so no line is
/// lost at the hand-off. The reader thread exits at EOF, on a read error,
/// or at its first send after the receiver drops.
pub(super) struct MuxLines {
    pub(super) rx: Receiver<io::Result<String>>,
    stopped: Arc<AtomicBool>,
    wake: LocalStream,
    /// While `Some`, the notifications [`command`] reads past on its way to
    /// a reply are kept here for the drain. Pane output is not: the seed
    /// shows it.
    pub(super) pushed: RefCell<Option<Vec<String>>>,
}

impl Drop for MuxLines {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        // A quiet pane otherwise leaves the reader blocked in read forever.
        let _ = writeln!(self.wake, "list-panes");
        let _ = self.wake.flush();
    }
}

impl MuxLines {
    /// Start the reader thread over `stream` (the connection's read half).
    pub(super) fn spawn(stream: LocalStream) -> io::Result<Self> {
        let (tx, rx): (SyncSender<io::Result<String>>, _) =
            std::sync::mpsc::sync_channel(MUX_LINE_BACKLOG);
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopped);
        let wake = stream.try_clone()?;
        std::thread::Builder::new()
            .name("mux-mirror-reader".to_string())
            .spawn(move || {
                // Split on the line feed alone: `lines()` would also drop a
                // `\r` before it, which a screen replay ends blank history
                // rows with.
                for line in BufReader::new(stream).split(b'\n') {
                    let line = line.and_then(|bytes| {
                        String::from_utf8(bytes)
                            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
                    });
                    let failed = line.is_err();
                    if stop.load(Ordering::Relaxed) || tx.send(line).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self {
            rx,
            stopped,
            wake,
            pushed: RefCell::new(None),
        })
    }
}

/// Send one command and read its reply block, setting pushed lines read
/// along the way aside (see [`MuxLines::pushed`]). `%error` becomes an `Err`, and so does a reply block that
/// has not closed within `timeout` of the send: pushed `%output` interleaved
/// with the reply cannot extend that deadline.
pub(super) fn command(
    writer: &mut LocalStream,
    reader: &MuxLines,
    line: &str,
    timeout: Duration,
) -> io::Result<Vec<String>> {
    command_with_closing(writer, reader, line, timeout).map(|(body, _)| body)
}

/// The number after `name=` on a reply's closing line, whose flags follow
/// `%end <ts> <n>`: `gen=` is a seed's replay fence (card 01a205ba), `kbd=`
/// and `mok=` the keyboard state its body does not carry.
pub(super) fn closing_flag(closing: &str, name: &str) -> Option<u64> {
    closing
        .split_whitespace()
        .find_map(|token| token.strip_prefix(name)?.strip_prefix('='))
        .and_then(|value| value.parse().ok())
}

/// [`command`], plus the reply's `%end` line.
pub(super) fn command_with_closing(
    writer: &mut LocalStream,
    reader: &MuxLines,
    line: &str,
    timeout: Duration,
) -> io::Result<(Vec<String>, String)> {
    // One call is one command: a line break would start a second one. The
    // line is not echoed, since it may carry text from a viewer.
    if line.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "control command contains a line break",
        ));
    }
    writeln!(writer, "{line}")?;
    writer.flush()?;
    let deadline = Instant::now() + timeout;
    let mut body: Option<(u32, Vec<String>)> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let next = match reader.rx.recv_timeout(remaining) {
            Ok(next) => next?,
            Err(RecvTimeoutError::Timeout) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("no reply to {line:?} within {timeout:?}"),
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the daemon closed the connection",
                ));
            }
        };
        let Some((number, lines)) = body.as_mut() else {
            match block_number(&next, "%begin") {
                Some(number) => body = Some((number, Vec::new())),
                None if next.starts_with("%output ") || next.starts_with("%pane-damage ") => {}
                None => {
                    if let Some(pushed) = reader.pushed.borrow_mut().as_mut() {
                        pushed.push(next);
                    }
                }
            }
            continue;
        };
        if block_number(&next, "%end") == Some(*number) {
            return Ok((std::mem::take(lines), next));
        } else if block_number(&next, "%error") == Some(*number) {
            return Err(io::Error::other(format!(
                "{line:?} failed: {}",
                lines.join(" ")
            )));
        }
        lines.push(next);
    }
}

/// The command number of a `%begin`, `%end` or `%error` line (`keyword`). A
/// block ends only on its own number: its body is pane text, which can hold
/// lines that look like framing.
pub(super) fn block_number(line: &str, keyword: &str) -> Option<u32> {
    let mut fields = line.split(' ');
    if fields.next()? != keyword {
        return None;
    }
    fields.nth(1)?.parse().ok()
}

/// The pane's title as the daemon holds it, which a seed reply does not carry.
/// Empty when it has none, or for a daemon that refuses the verb. A timeout is
/// an error: the late reply would be read as the next command's.
pub(super) fn pane_title(
    writer: &mut LocalStream,
    reader: &MuxLines,
    pane: u32,
    timeout: Duration,
) -> io::Result<String> {
    match command(writer, reader, &format!("pane-title -t %{pane}"), timeout) {
        Ok(body) => Ok(body.into_iter().next().unwrap_or_default()),
        Err(err) if err.kind() == io::ErrorKind::Other => Ok(String::new()),
        Err(err) => Err(err),
    }
}

/// The connect-time version exchange (ARC-001): ask the daemon's `version`.
/// `Ok(None)` is a legacy daemon that answered with its unknown-command
/// `%error`: grammar skew is a supported state, so the caller continues in
/// compatibility mode. A timeout or a closed connection is a real failure.
pub(super) fn negotiate_version(
    writer: &mut LocalStream,
    reader: &MuxLines,
    timeout: Duration,
) -> io::Result<Option<String>> {
    match command(writer, reader, "version", timeout) {
        Ok(body) => Ok(Some(body.into_iter().next().unwrap_or_default())),
        Err(err) if err.kind() == io::ErrorKind::Other => Ok(None),
        Err(err) => Err(err),
    }
}

/// Parse `%N @W COLSxROWS` (the `pane-info` reply) into window and size.
pub(super) fn parse_pane_info(line: &str) -> Option<(String, usize, usize)> {
    let mut fields = line.split_whitespace().skip(1);
    let window = fields.next()?.to_string();
    let (cols, rows) = fields.next()?.split_once('x')?;
    Some((window, cols.parse().ok()?, rows.parse().ok()?))
}

/// Decode the `pane-info` row's `cwd=` tail token (base64, card 01a1ce6a).
pub(super) fn parse_cwd_token(line: &str) -> Option<String> {
    let value = line
        .split_whitespace()
        .find_map(|t| t.strip_prefix("cwd="))?;
    decode_b64(value)
}

/// The `cell=WxH` token: the pane terminal's cell pixel size. A daemon that
/// does not report it runs its panes at 10x20.
pub(super) fn parse_cell_token(line: &str) -> (u32, u32) {
    line.split_whitespace()
        .find_map(|t| t.strip_prefix("cell="))
        .and_then(|value| value.split_once('x'))
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .unwrap_or((10, 20))
}

/// Whether the row carries `reflow=1` (ENH-045): the daemon-side pane
/// terminal runs xterm-style resize reflow, so a mirroring terminal must
/// enable the same mode or its grid diverges on every resize. Absent on
/// older daemons and default-mode panes — false either way.
pub(super) fn parse_reflow_token(line: &str) -> bool {
    line.split_whitespace().any(|t| t == "reflow=1")
}

/// Whether the row says the pane has a user title (`select-pane -T`). A
/// daemon that pre-dates the token never says so.
pub(super) fn parse_label_token(line: &str) -> bool {
    line.split_whitespace().any(|t| t == "label=1")
}

/// Decode the row's `cwdhost=` tail token: the OSC 7 hostname riding the
/// daemon's cwd. Absent (or a kernel-cwd/spawn-floor cwd) = local by
/// construction.
pub(super) fn parse_cwdhost_token(line: &str) -> Option<String> {
    let value = line
        .split_whitespace()
        .find_map(|t| t.strip_prefix("cwdhost="))?;
    decode_b64(value)
}

fn decode_b64(value: &str) -> Option<String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One scripted daemon connection: answers `version` with `reply`
    /// (`ok` picks `%end` vs the `%error` an old daemon gives an unknown
    /// verb) and returns the streamer-side halves.
    fn scripted_daemon(tag: &str, reply: &'static str, ok: bool) -> (LocalStream, MuxLines) {
        use interprocess::local_socket::traits::Listener as _;
        let dir = tempfile::Builder::new()
            .prefix(tag)
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let stream = listener.accept().expect("accept");
            let mut out = stream.try_clone().expect("clone");
            let mut lines = BufReader::new(stream).lines();
            let _keep_dir = dir;
            while let Some(Ok(line)) = lines.next() {
                if line == "version" {
                    let block = crate::mux::emit_block(1, reply, ok);
                    let _ = out.write_all(block.as_bytes());
                    let _ = out.flush();
                }
            }
        });
        let stream = crate::mux::connect_local_stream(&socket).expect("connect");
        let writer = stream.try_clone().expect("clone");
        (writer, MuxLines::spawn(stream).expect("reader"))
    }

    #[test]
    fn a_current_daemon_serves_its_stamp() {
        let (mut writer, reader) = scripted_daemon("par-mux-ver-", "0.82.0+abc", true);
        let stamp = negotiate_version(&mut writer, &reader, Duration::from_secs(5))
            .expect("the exchange succeeds");
        assert_eq!(stamp.as_deref(), Some("0.82.0+abc"));
    }

    /// ARC-001 legacy fallback: an unknown-command `%error` is a legacy
    /// daemon (version unknown), not a connect failure.
    #[test]
    fn a_legacy_daemon_refusing_version_is_unknown_not_an_error() {
        let (mut writer, reader) =
            scripted_daemon("par-mux-leg-", "unknown command: version", false);
        let stamp = negotiate_version(&mut writer, &reader, Duration::from_secs(5))
            .expect("grammar skew must not fail the session");
        assert_eq!(stamp, None);
    }

    /// A silent daemon is a real failure (the reply deadline), not a
    /// legacy one: it must surface as TimedOut.
    #[test]
    fn a_silent_daemon_is_a_timeout_not_a_legacy_daemon() {
        let (mut writer, reader) = scripted_daemon("par-mux-sil-", "", true);
        // Ask the scripted daemon for something it never answers.
        let err = command(
            &mut writer,
            &reader,
            "list-panes",
            Duration::from_millis(200),
        )
        .expect_err("no reply");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    /// Command output is pane text: a line in it that looks like framing is
    /// body unless it carries the open block's number.
    #[test]
    fn framing_lines_in_a_reply_body_do_not_end_the_block() {
        const BODY: &str = "a\n%end 1 2 1\n%error 1 2 1\n%begin 1 2 1\nlast";
        let (mut writer, reader) = scripted_daemon("par-mux-frm-", BODY, true);
        let body = command(&mut writer, &reader, "version", Duration::from_secs(5))
            .expect("the reply closes on its own number");
        assert_eq!(body, BODY.split('\n').collect::<Vec<_>>());
    }

    #[test]
    fn pane_info_parses() {
        assert_eq!(
            parse_pane_info("%3 @1 120x40"),
            Some(("@1".to_string(), 120, 40))
        );
        assert_eq!(parse_pane_info("%3 @1"), None);
    }

    #[test]
    fn pane_cwd_tokens_decode() {
        let line = "%3 @1 80x24 cwd=L3RtcA== cwdhost=c3NoaG9zdA==";
        assert_eq!(parse_cwd_token(line).as_deref(), Some("/tmp"));
        assert_eq!(parse_cwdhost_token(line).as_deref(), Some("sshhost"));
        assert_eq!(parse_cwd_token("%3 @1 80x24"), None);
        assert_eq!(parse_cwdhost_token("%3 @1 80x24"), None);
    }
}
