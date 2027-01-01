//! Raw pane streams for local clients: the client half of `observe-pane`
//! (read-only, any number of observers per pane) and `control-pane`
//! (writable: stdin bytes become `send-keys -H`, size reports become
//! `refresh-client -t %N -C WxH`).
//!
//! The wire is the control socket's own grammar — the stream reply's body
//! is `pane %N COLSxROWS[ exited=CODE]` then the pane's screen-restore
//! seed, and after it the connection carries only that pane's `%output`,
//! `%pane-exited`, `%pane-respawned`, `%exit`, and the connection's own
//! reply blocks. `%output` that arrives BEFORE the stream reply's `%end`
//! is already in the seed (the daemon queues the seed and the narrowing
//! atomically against pushes), so a consumer drops it and applies only
//! what follows. [`MuxClient`](crate::mux::MuxClient) splits replies and
//! notifications onto separate channels and loses that order, so this
//! module reads the socket itself.

use crate::mux::client::{
    closing_flags, colors_token, hidden_keyboard_token, keyboard_stack_token,
};
use crate::mux::host_stream::{HostFilter, Target};
use crate::mux::ipc::{connect_local_stream_bounded, LocalStream};
use crate::mux::server::{fill_line_bounded, is_poll_wake, LineFill};
use interprocess::TryClone as _;
use par_term_emu_core::terminal::Terminal;
use par_term_emu_core::tmux_control::{TmuxControlParser, TmuxNotification};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Per-line byte budget for the stream reader: a seed reply carries the
/// pane's whole scrollback, so this is larger than the command client's.
/// cap: Bytes accumulated from one daemon line by a pane stream client before it closes the connection.
const MAX_STREAM_LINE_BYTES: usize = 64 * 1024 * 1024;

/// The largest stdin chunk one `send-keys -H` carries: the hex form
/// triples it, keeping each line far under the daemon's 1 MiB budget.
/// cap: Stdin bytes a control-pane client forwards per send-keys line.
const CONTROL_CHUNK: usize = 4096;

/// How often `control` re-reads the controlling terminal's size.
const SIZE_POLL: Duration = Duration::from_millis(250);

/// One event of a pane stream, in wire order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// The stream reply: the pane, its grid at seed time, its exit code if
    /// it was already held dead, and the screen-restore seed bytes.
    Seed {
        /// `%N`.
        pane: String,
        /// The pane's grid at seed time.
        size: (u16, u16),
        /// `Some` when the pane was held dead at seed time (`None` inside
        /// = the code was unreadable).
        exited: Option<Option<i32>>,
        /// Bytes that reproduce the pane's screen and scrollback.
        seed: Vec<u8>,
    },
    /// Raw PTY output that followed the seed.
    Output(Vec<u8>),
    /// The pane's process exited (it may be held for a respawn).
    Exited(Option<i32>),
    /// The pane's process was respawned in place: a fresh terminal.
    Respawned,
    /// One of the connection's own later commands was answered.
    Reply {
        /// `%end` (true) or `%error` (false).
        ok: bool,
        /// The reply body.
        body: Vec<String>,
    },
    /// The stream ended: `%exit` (the pane closed or the daemon is ending).
    Closed,
}

/// The reader side of a pane stream: decodes the socket into
/// [`StreamEvent`]s in wire order.
pub struct StreamReader {
    reader: BufReader<LocalStream>,
    decoder: StreamDecoder,
}

/// The line-to-event half of [`StreamReader`], transport-free.
#[derive(Default)]
pub struct StreamDecoder {
    parser: Option<TmuxControlParser>,
    seeded: bool,
    open: Option<(u32, Vec<String>)>,
    keyboard: Option<(u16, u8)>,
    colors: Option<String>,
    hidden_keyboard: Option<(Vec<u16>, u16)>,
    /// The export generation of the last replay reply that named one.
    fence: Option<u64>,
    /// What the last later reply's closing line said, if it was a replay.
    replay: Option<ReplayFlags>,
}

/// What a `refresh-client -t <pane>` reply says about the pane it redraws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplayFlags {
    /// The pane resizes the xterm.js way.
    pub(crate) reflow: bool,
    /// Its Kitty keyboard flags and modifyOtherKeys level.
    pub(crate) keyboard: Option<(u16, u8)>,
    /// The flag stack under those flags (`kbdstack=`), oldest first; empty
    /// when the line names none.
    // Read by the attach popup, which not every build has.
    #[cfg_attr(not(feature = "attach"), allow(dead_code))]
    pub(crate) keyboard_stack: Vec<u16>,
    /// Its program colours, see [`StreamDecoder::colors`].
    pub(crate) colors: Option<String>,
    /// The main screen's keyboard state, see
    /// [`StreamDecoder::hidden_keyboard`].
    // Read by the attach popup, which not every build has.
    #[cfg_attr(not(feature = "attach"), allow(dead_code))]
    pub(crate) hidden_keyboard: Option<(Vec<u16>, u16)>,
}

impl StreamReader {
    /// See [`StreamDecoder::replay_flags`].
    // The attach popup's, which not every build has.
    #[cfg_attr(not(feature = "attach"), allow(dead_code))]
    pub(crate) fn replay_flags(&self) -> Option<ReplayFlags> {
        self.decoder.replay_flags()
    }

    /// See [`StreamDecoder::keyboard`].
    pub fn keyboard(&self) -> Option<(u16, u8)> {
        self.decoder.keyboard()
    }

    /// See [`StreamDecoder::colors`].
    pub fn colors(&self) -> Option<&str> {
        self.decoder.colors()
    }

    /// See [`StreamDecoder::hidden_keyboard`].
    pub fn hidden_keyboard(&self) -> Option<(&[u16], u16)> {
        self.decoder.hidden_keyboard()
    }

    /// The next event, or `Ok(None)` at EOF.
    pub fn next_event(&mut self) -> io::Result<Option<StreamEvent>> {
        loop {
            let mut buf = Vec::new();
            loop {
                match fill_line_bounded(&mut self.reader, &mut buf, MAX_STREAM_LINE_BYTES) {
                    Ok(LineFill::Complete) => break,
                    Ok(LineFill::Eof) if buf.is_empty() => return Ok(None),
                    Ok(LineFill::Eof) => break,
                    Ok(LineFill::Oversize) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "daemon line exceeded the stream budget",
                        ));
                    }
                    Err(err) if is_poll_wake(&err) => continue,
                    Err(err) => return Err(err),
                }
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            if let Some(event) = self.decoder.on_line(&String::from_utf8_lossy(&buf)) {
                return Ok(Some(event));
            }
        }
    }
}

impl StreamDecoder {
    /// The pane's Kitty keyboard flags and modifyOtherKeys level as the seed
    /// reply named them. The seed bytes do not carry either. `None` before
    /// the seed, and from a daemon that does not say.
    pub fn keyboard(&self) -> Option<(u16, u8)> {
        self.keyboard
    }

    /// The colours a program set in the pane as the seed reply's header
    /// named them (`colors=`): OSC 4, 10, 11 and 12 sequences, empty when it
    /// set none. The seed bytes do not carry them. `None` before the seed,
    /// from an older daemon, and for a token that is not only colours.
    pub fn colors(&self) -> Option<&str> {
        self.colors.as_deref()
    }

    /// The main screen's keyboard flag stack (oldest first) and flags as the
    /// seed reply's header named them (`kbdmain=`), which the pane holds back
    /// while its alternate screen is shown. `None` when there is none, before
    /// the seed, from an older daemon, and for a malformed token.
    pub fn hidden_keyboard(&self) -> Option<(&[u16], u16)> {
        self.hidden_keyboard
            .as_ref()
            .map(|(stack, flags)| (stack.as_slice(), *flags))
    }

    /// The flags of the [`StreamEvent::Reply`] just returned, `Some` when
    /// that reply is a replay: its body is the screen, where the replies to
    /// size reports and input have none.
    // The attach popup's, which not every build has.
    #[cfg_attr(not(feature = "attach"), allow(dead_code))]
    pub(crate) fn replay_flags(&self) -> Option<ReplayFlags> {
        self.replay.clone()
    }

    /// Decode one line (its `\n` stripped): `Some` when it completes an
    /// event. Seed body lines keep any `\r` — the restore stream's bytes
    /// join back exactly.
    pub fn on_line(&mut self, line: &str) -> Option<StreamEvent> {
        match framing(line) {
            Some(("%begin", number)) if self.open.is_none() => {
                self.open = Some((number, Vec::new()));
                return None;
            }
            Some((kind @ ("%end" | "%error"), number))
                if self.open.as_ref().is_some_and(|(n, _)| *n == number) =>
            {
                let (_, body) = self.open.take().expect("guarded open block");
                let ok = kind == "%end";
                if self.seeded {
                    self.replay = None;
                    if ok && !body.is_empty() {
                        let (generation, reflow, keyboard) = closing_flags(line);
                        // Without one, nothing proves what the screen covers.
                        self.fence = generation;
                        let colors = colors_token(line.split_whitespace().skip(3));
                        self.replay = Some(ReplayFlags {
                            reflow,
                            keyboard,
                            keyboard_stack: keyboard_stack_token(line.split_whitespace().skip(3)),
                            colors,
                            hidden_keyboard: hidden_keyboard_token(line.split_whitespace().skip(3)),
                        });
                    }
                    return Some(StreamEvent::Reply { ok, body });
                }
                if !ok {
                    return Some(StreamEvent::Reply { ok, body });
                }
                self.seeded = true;
                self.keyboard = body.first().and_then(|header| keyboard_state(header));
                self.colors = body
                    .first()
                    .and_then(|header| colors_token(header.split_whitespace()));
                self.hidden_keyboard = body
                    .first()
                    .and_then(|header| hidden_keyboard_token(header.split_whitespace()));
                return Some(seed_event(&body));
            }
            _ => {}
        }
        if let Some((_, body)) = self.open.as_mut() {
            body.push(line.to_string());
            return None;
        }
        let mut framed = line.trim_end_matches('\r').as_bytes().to_vec();
        framed.push(b'\n');
        let notification = self
            .parser
            .get_or_insert_with(|| TmuxControlParser::new(true))
            .parse(&framed)
            .into_iter()
            .next()?;
        match notification {
            // Already in the seed: the daemon queued it ahead of the reply.
            TmuxNotification::Output { .. } if !self.seeded => None,
            // Already on the replayed screen.
            TmuxNotification::Output { generation, .. }
                if generation
                    .zip(self.fence)
                    .is_some_and(|(chunk, fence)| chunk <= fence) =>
            {
                None
            }
            TmuxNotification::Output { data, .. } => Some(StreamEvent::Output(data)),
            TmuxNotification::PaneExited { exit_code, .. } if self.seeded => {
                Some(StreamEvent::Exited(exit_code))
            }
            TmuxNotification::PaneRespawned { .. } if self.seeded => {
                // A new terminal counts its generations from the start.
                self.fence = None;
                Some(StreamEvent::Respawned)
            }
            TmuxNotification::Exit { .. } => Some(StreamEvent::Closed),
            _ => None,
        }
    }
}

/// The `kbd=` and `mok=` fields of the seed reply's header line.
fn keyboard_state(header: &str) -> Option<(u16, u8)> {
    let field = |name| header.split_whitespace().find_map(|f| f.strip_prefix(name));
    field("kbd=")?.parse().ok().zip(field("mok=")?.parse().ok())
}

/// `%begin`/`%end`/`%error` with its command number.
fn framing(line: &str) -> Option<(&str, u32)> {
    let mut fields = line.split_whitespace();
    let kind = fields.next()?;
    if !matches!(kind, "%begin" | "%end" | "%error") {
        return None;
    }
    let _timestamp = fields.next()?;
    Some((kind, fields.next()?.parse().ok()?))
}

/// Decode the stream reply's body: the `pane %N COLSxROWS[ exited=CODE]`
/// header line, then the seed. The seed's own lines join back exactly
/// (the restore stream's line feeds are the newlines the wire split on).
fn seed_event(body: &[String]) -> StreamEvent {
    let header = body.first().map(String::as_str).unwrap_or_default();
    let mut fields = header.split_whitespace().skip(1);
    let pane = fields.next().unwrap_or_default().to_string();
    let size = fields
        .next()
        .and_then(|dims| dims.split_once('x'))
        .and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)))
        .unwrap_or((0, 0));
    let exited = fields
        .find_map(|field| field.strip_prefix("exited="))
        .map(|code| code.parse().ok());
    let seed = body.get(1..).unwrap_or_default().join("\n").into_bytes();
    StreamEvent::Seed {
        pane,
        size,
        exited,
        seed,
    }
}

/// Open a pane stream on the daemon at `socket`: `control = false` sends
/// `observe-pane -t <target>`, `true` sends `control-pane -t <target>`.
/// Returns the reader and, for a control stream, the writer the input and
/// size reports go through. A daemon that is there but takes no connection
/// within [`REPLY_TIMEOUT`](crate::mux::client::REPLY_TIMEOUT) is a
/// `TimedOut` error.
pub fn open(
    socket: &Path,
    target: &str,
    control: bool,
) -> io::Result<(StreamReader, Option<StreamWriter>)> {
    open_within(socket, target, control, crate::mux::client::REPLY_TIMEOUT)
}

/// [`open`] with `budget` as the wait for the connection.
pub(crate) fn open_within(
    socket: &Path,
    target: &str,
    control: bool,
    budget: Duration,
) -> io::Result<(StreamReader, Option<StreamWriter>)> {
    // PM-001: the wire is line-based; an unvalidated target with a newline
    // pasted a second command line onto the daemon connection and the
    // daemon executed it. The shared grammar refuses it before the
    // connect, so a bad target contributes no bytes to any socket.
    let wire = crate::mux::ipc::wire_target(target)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    let deadline = std::time::Instant::now() + budget;
    let stream = connect_local_stream_bounded(socket, deadline).map_err(|err| {
        if err.kind() == io::ErrorKind::TimedOut {
            crate::mux::client::not_taken(socket, budget)
        } else {
            err
        }
    })?;
    let mut writer = stream.try_clone()?;
    let verb = if control {
        "control-pane"
    } else {
        "observe-pane"
    };
    writeln!(writer, "{verb} -t {wire}")?;
    writer.flush()?;
    let reader = StreamReader {
        reader: BufReader::new(stream),
        decoder: StreamDecoder::default(),
    };
    let writer = control.then(|| StreamWriter {
        writer,
        pane: String::new(),
        written: Arc::default(),
    });
    Ok((reader, writer))
}

/// The writer side of a `control-pane` stream.
pub struct StreamWriter {
    writer: LocalStream,
    pane: String,
    /// Command lines written and sent, each of which the daemon answers
    /// with one reply block. The runner compares it with the replies it
    /// has read, so a controller's exit waits for every forwarded line.
    written: Arc<AtomicUsize>,
}

impl StreamWriter {
    /// Address later writes at `pane` (`%N`, from the seed).
    pub fn set_pane(&mut self, pane: &str) {
        self.pane = pane.to_string();
    }

    /// Forward raw input bytes to the pane, chunked into `send-keys -H`
    /// lines.
    pub fn input(&mut self, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(CONTROL_CHUNK) {
            let mut line = format!("send-keys -t {} -H", self.pane);
            for byte in chunk {
                line.push_str(&format!(" {byte:02x}"));
            }
            self.send(&line)?;
        }
        self.writer.flush()
    }

    /// Report the controller's grid: the pane's window takes the minimum
    /// over every client viewing it, and this contribution is withdrawn
    /// when the connection closes.
    pub fn resize(&mut self, cols: u16, rows: u16) -> io::Result<()> {
        self.send(&format!("refresh-client -t {} -C {cols}x{rows}", self.pane))
    }

    /// Ask for the pane's screen again, as it is after the lines before.
    // The attach popup's, which not every build has.
    #[cfg_attr(not(feature = "attach"), allow(dead_code))]
    pub(crate) fn replay(&mut self) -> io::Result<()> {
        self.send(&format!("refresh-client -t {}", self.pane))
    }

    /// Write one command line, flush it, and count it as awaiting a reply.
    fn send(&mut self, line: &str) -> io::Result<()> {
        writeln!(self.writer, "{line}")?;
        self.writer.flush()?;
        self.written.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// What `par-mux observe`/`par-mux control` do with the stream.
#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    /// `control-pane` instead of `observe-pane`.
    pub control: bool,
    /// A fixed size report (`--size WxH`) instead of following the
    /// controlling terminal.
    pub size: Option<(u16, u16)>,
    /// Write no seed: stdout carries only the output that follows.
    pub no_seed: bool,
    /// Bound the wait for the seed reply (PM-007); the client's normal
    /// reply budget applies when `None`. Test seam.
    pub seed_timeout: Option<Duration>,
}

/// Refuse a `--size` the daemon's `refresh-client -C` would refuse, so the
/// controller fails before streaming instead of continuing unsized.
pub fn check_size(size: (u16, u16)) -> Result<(u16, u16), String> {
    use crate::mux::command::{MAX_CLIENT_COLS, MAX_CLIENT_ROWS};
    if size.0 > MAX_CLIENT_COLS || size.1 > MAX_CLIENT_ROWS {
        return Err(format!(
            "--size exceeds {MAX_CLIENT_COLS}x{MAX_CLIENT_ROWS}: {}x{}",
            size.0, size.1
        ));
    }
    Ok(size)
}

/// What the stream runner's main loop waits on.
enum Wake {
    Event(io::Result<Option<StreamEvent>>),
    /// A controller's stdin reached EOF.
    InputDone,
    /// A termination signal arrived while streaming to a terminal.
    #[cfg_attr(not(unix), allow(dead_code))]
    Signal(i32),
}

/// Puts a terminal back when a stream that wrote to it ends, however it ends.
struct HostRestore {
    wrote: bool,
    /// The pane's terminal as the stream's bytes leave it, kept while they
    /// reach a terminal: it says whether the pane moved the tab stops.
    shadow: Option<Terminal>,
    tabs_moved: bool,
    /// What keeps the daemon's queries from the terminal.
    filter: HostFilter,
}

/// A terminal that only follows modes. A temp-file image is read, and then
/// deleted, by the terminal the bytes go to, never by this one.
fn shadow_terminal(cols: usize, rows: usize) -> Terminal {
    let mut shadow = Terminal::new(cols, rows);
    shadow.set_allow_file_media(par_term_emu_core::graphics::kitty::FileMediaMode::Off);
    shadow
}

impl HostRestore {
    fn new() -> Self {
        Self {
            wrote: false,
            shadow: None,
            tabs_moved: false,
            filter: HostFilter::default(),
        }
    }

    /// Before the seed: the pane's screen goes to a fresh terminal. The
    /// seed writes no blanks, so what is on the screen is cleared.
    fn seed(&mut self, size: (u16, u16), out: &mut impl Write) -> io::Result<()> {
        self.enter(true, out)?;
        self.shadow = Some(shadow_terminal(size.0.max(1).into(), size.1.max(1).into()));
        out.write_all(&crate::mux::host_reset::passthrough_host_reset(0, false))?;
        out.write_all(b"\x1b[2J\x1b[H")
    }

    /// Write the pane's bytes to a terminal. A control stream reads no list
    /// of the daemon's features, so the cell border query is dropped for one
    /// that does not answer it too.
    fn pass(&mut self, bytes: &[u8], out: &mut impl Write) -> io::Result<()> {
        let target = Target {
            rows: None,
            cell_borders: true,
        };
        let filtered = self.filter.feed(bytes, target);
        let (mut followed, mut copied) = (0, 0);
        for edit in &filtered.edits {
            let title = self.follow_to_pop(&bytes[followed..edit.input]);
            out.write_all(&filtered.bytes[copied..edit.output])?;
            out.write_all(&title)?;
            (followed, copied) = (edit.input, edit.output);
        }
        self.follow(&bytes[followed..]);
        out.write_all(&filtered.bytes[copied..])
    }

    /// Follow bytes that end in a title pop, and say what gives the terminal
    /// the title it brought back.
    fn follow_to_pop(&mut self, bytes: &[u8]) -> Vec<u8> {
        // The final byte is held back to read the title before the pop.
        let (head, last) = bytes.split_at(bytes.len().saturating_sub(1));
        self.follow(head);
        let Some(before) = self.shadow.as_ref().map(|s| s.title().to_string()) else {
            return Vec::new();
        };
        self.follow(last);
        let Some(shadow) = self.shadow.as_ref() else {
            return Vec::new();
        };
        match shadow.title() {
            title if title == before => Vec::new(),
            // The title from before the stream, saved again for its end.
            "" => [
                crate::mux::host_reset::TITLE_RESTORE,
                crate::mux::host_reset::TITLE_SAVE,
            ]
            .concat(),
            title => format!("\x1b]2;{title}\x07").into_bytes(),
        }
    }

    /// Follow bytes written to the terminal.
    fn follow(&mut self, bytes: &[u8]) {
        let Some(shadow) = self.shadow.as_mut() else {
            return;
        };
        shadow.process(bytes);
        // Its replies belong to the pane's own terminal, not to anyone.
        let _ = shadow.drain_responses();
        let (cols, _) = shadow.size();
        self.tabs_moved |= shadow.get_tab_stops() != (0..cols).step_by(8).collect::<Vec<_>>();
    }

    /// The pane's process was replaced: take back what the old one turned
    /// on, and clear its screen for the new one.
    fn respawn(&mut self, out: &mut impl Write) -> io::Result<()> {
        if !self.wrote {
            return Ok(());
        }
        out.write_all(&self.reset())?;
        out.write_all(b"\x1b[2J\x1b[H")?;
        self.filter = HostFilter::default();
        if let Some(shadow) = self.shadow.as_mut() {
            let (cols, rows) = shadow.size();
            *shadow = shadow_terminal(cols, rows);
        }
        Ok(())
    }

    /// The reset for the terminal's modes, tab stops included if moved.
    fn reset(&mut self) -> Vec<u8> {
        let cols = terminal_size().map_or(0, |(cols, _)| cols);
        let tabs = std::mem::take(&mut self.tabs_moved);
        crate::mux::host_reset::passthrough_exit_reset(cols, tabs && cols > 0)
    }

    /// Before the stream's first write to a terminal: save its title.
    fn enter(&mut self, terminal: bool, out: &mut impl Write) -> io::Result<()> {
        if !terminal || self.wrote {
            return Ok(());
        }
        self.wrote = true;
        out.write_all(crate::mux::host_reset::TITLE_SAVE)
    }
}

impl Drop for HostRestore {
    fn drop(&mut self) {
        if !self.wrote {
            return;
        }
        let mut out = self.reset();
        out.extend_from_slice(crate::mux::host_reset::TITLE_RESTORE);
        // Leaving the scroll region homes the cursor; the shell's prompt
        // belongs below the output.
        out.extend_from_slice(b"\x1b[999;1H\r\n");
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(&out).and_then(|()| stdout.flush());
    }
}

/// The termination signal [`watch_signals`] caught, 0 while none has.
static SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Report TERM, HUP, INT and QUIT to the runner, so a signalled stream
/// still restores the terminal. Each handler is one-shot: a second signal
/// takes the default action, for a runner blocked on a stalled terminal. A
/// signal the parent set to be ignored (`nohup`) stays ignored.
#[cfg(unix)]
fn watch_signals(wake: std::sync::mpsc::Sender<Wake>) {
    use nix::sys::signal::{sigaction, SaFlags, SigAction, SigHandler, SigSet, Signal};
    use std::os::fd::IntoRawFd as _;
    use std::os::unix::net::UnixStream;

    /// The handler's end of the pair the watching thread is blocked on.
    static WAKE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

    extern "C" fn record(signal: std::ffi::c_int) {
        SIGNAL.store(signal, Ordering::Relaxed);
        // SAFETY: `write` is async-signal-safe and the descriptor is never
        // closed. A failure means the watcher was already woken: the buffer
        // is full, or the thread has read its byte and gone.
        unsafe { libc::write(WAKE_FD.load(Ordering::Relaxed), [0u8].as_ptr().cast(), 1) };
    }

    let Ok((mut woken, waker)) = UnixStream::pair() else {
        return;
    };
    if waker.set_nonblocking(true).is_err() {
        return;
    }
    WAKE_FD.store(waker.into_raw_fd(), Ordering::Relaxed);

    let action = SigAction::new(
        SigHandler::Handler(record),
        SaFlags::SA_RESETHAND | SaFlags::SA_RESTART,
        SigSet::empty(),
    );
    for signal in [
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
    ] {
        // SAFETY: the handler only stores to an atomic, which is
        // async-signal-safe.
        let Ok(previous) = (unsafe { sigaction(signal, &action) }) else {
            continue;
        };
        if matches!(previous.handler(), SigHandler::SigIgn) {
            // SAFETY: restores the disposition read just above.
            let _ = unsafe { sigaction(signal, &previous) };
        }
    }
    std::thread::spawn(move || {
        if woken.read_exact(&mut [0u8]).is_ok() {
            let _ = wake.send(Wake::Signal(SIGNAL.load(Ordering::Relaxed)));
        }
    });
}

#[cfg(not(unix))]
fn watch_signals(_wake: std::sync::mpsc::Sender<Wake>) {}

/// Run a pane stream to stdout until it ends, returning the process exit
/// code: 0 when the daemon ended it with `%exit` (the pane closed, or a
/// shutdown) or a controller's stdin reached EOF and the daemon has
/// answered every line forwarded from it; 1 when it was refused (no
/// daemon, no such pane, a hook-only socket) or a forwarded line was
/// refused; 2 when the connection dropped mid-stream without `%exit`
/// (eviction, a killed daemon), the daemon stopped answering a
/// controller's forwarded lines, or a read failed. The caller exits with
/// it; returning drops the connection, which withdraws a controller's
/// size contribution daemon-side.
///
/// When stdout is a terminal, the modes the pane turned on there are reset
/// as the stream ends, and a termination signal ends it with `128 + N`.
pub fn run(socket: &Path, target: &str, options: &StreamOptions) -> i32 {
    // Refuse a bad target before the connect with a message naming it —
    // the open() error path would otherwise read as "no daemon" (PM-001).
    if let Err(message) = crate::mux::ipc::wire_target(target) {
        eprintln!("par-mux: {message}");
        return 1;
    }
    let budget = options
        .seed_timeout
        .unwrap_or(crate::mux::client::REPLY_TIMEOUT);
    let (mut reader, mut writer) = match open_within(socket, target, options.control, budget) {
        Ok(opened) => opened,
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            eprintln!("par-mux: {err}");
            return 2;
        }
        Err(err) => {
            eprintln!("par-mux: no daemon running on {} ({err})", socket.display());
            return 1;
        }
    };
    let (wake_tx, wake) = std::sync::mpsc::channel::<Wake>();
    let events = wake_tx.clone();
    std::thread::spawn(move || loop {
        let event = reader.next_event();
        let last = !matches!(event, Ok(Some(_)));
        if events.send(Wake::Event(event)).is_err() || last {
            return;
        }
    });
    let mut seeded = false;
    // The control side counts the command lines it sends, this loop the
    // replies it reads back. A controller's stdin EOF ends the stream only
    // once the two agree: returning earlier dropped the connection with
    // `send-keys` lines still queued, and a Unix close discards what the
    // daemon has not read yet.
    let mut written: Option<Arc<AtomicUsize>> = None;
    let mut answered = 0usize;
    let mut refused = false;
    let mut draining = false;
    // Redirected output gets the stream's bytes and nothing else, and keeps
    // the default signal behaviour.
    let terminal = io::IsTerminal::is_terminal(&io::stdout());
    let mut host = HostRestore::new();
    if terminal {
        watch_signals(wake_tx.clone());
    }
    let mut stdout = io::stdout().lock();
    loop {
        // Ahead of any queued output: a flood must not delay Ctrl+C.
        let signal = SIGNAL.load(Ordering::Relaxed);
        if signal != 0 {
            return 128 + signal;
        }
        let received = if draining {
            wake.recv_timeout(DRAIN_TIMEOUT).map_err(|_| ())
        } else if seeded {
            wake.recv().map_err(|_| ())
        } else {
            // PM-007: a daemon that accepts but never sends the seed reply
            // must not park the observe/control client forever — the
            // prelude shares the client's 10s reply budget (exit 2).
            let budget = options
                .seed_timeout
                .unwrap_or(crate::mux::client::REPLY_TIMEOUT);
            match wake.recv_timeout(budget) {
                Ok(wake) => Ok(wake),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    eprintln!(
                        "par-mux: no stream reply from {} within {:?}",
                        socket.display(),
                        budget
                    );
                    return 2;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(()),
            }
        };
        let event = match received {
            Ok(Wake::Signal(signal)) => return 128 + signal,
            Ok(Wake::Event(Ok(Some(event)))) => event,
            Ok(Wake::InputDone) => {
                if outstanding(&written, answered) == 0 {
                    return i32::from(refused);
                }
                draining = true;
                continue;
            }
            // The daemon ends every stream it ends on purpose with %exit
            // (handled below), so a bare EOF is a refusal (a hook-only
            // pane endpoint answers a command with one JSON line and
            // closes) or a lost connection (eviction, a killed daemon).
            Ok(Wake::Event(Ok(None))) | Err(_) if !seeded => {
                eprintln!(
                    "par-mux: the daemon closed the connection without a stream reply — a \
                     hook-only pane socket refuses streams; pass --socket for the daemon's \
                     control socket"
                );
                return 1;
            }
            Ok(Wake::Event(Ok(None))) => {
                eprintln!("par-mux: the stream's connection closed without %exit");
                return 2;
            }
            Err(_) if draining => {
                eprintln!(
                    "par-mux: the daemon did not answer the last {} forwarded line(s) within \
                     {:?}; the pane may be missing input",
                    outstanding(&written, answered),
                    DRAIN_TIMEOUT
                );
                return 2;
            }
            Err(_) => {
                eprintln!("par-mux: the stream's connection closed without %exit");
                return 2;
            }
            Ok(Wake::Event(Err(err))) => {
                eprintln!("par-mux: stream failed: {err}");
                return 2;
            }
        };
        let wrote = match event {
            StreamEvent::Seed {
                pane, size, seed, ..
            } => {
                seeded = true;
                if let Some(writer) = writer.take() {
                    written = Some(start_control(writer, &pane, options.size, wake_tx.clone()));
                }
                if options.no_seed {
                    Ok(())
                } else if terminal {
                    host.seed(size, &mut stdout)
                        .and_then(|()| host.pass(&seed, &mut stdout))
                } else {
                    stdout.write_all(&seed)
                }
            }
            StreamEvent::Output(bytes) => host.enter(terminal, &mut stdout).and_then(|()| {
                if terminal {
                    host.pass(&bytes, &mut stdout)
                } else {
                    stdout.write_all(&bytes)
                }
            }),
            StreamEvent::Reply { ok: false, body } => {
                eprintln!("par-mux: {}", body.join(" "));
                if !seeded {
                    return 1;
                }
                answered += 1;
                refused = true;
                Ok(())
            }
            StreamEvent::Closed => return i32::from(refused),
            StreamEvent::Reply { .. } => {
                answered += 1;
                Ok(())
            }
            StreamEvent::Exited(_) => Ok(()),
            StreamEvent::Respawned => host.respawn(&mut stdout),
        };
        // A closed stdout (`| head`) ends the stream quietly; any other
        // write failure is reported.
        if let Err(err) = wrote.and_then(|()| stdout.flush()) {
            if err.kind() == std::io::ErrorKind::BrokenPipe {
                return 0;
            }
            eprintln!("par-mux: write error: {err}");
            return 2;
        }
        if draining && outstanding(&written, answered) == 0 {
            return i32::from(refused);
        }
    }
}

/// Command lines a controller has written that the runner has not read a
/// reply for yet.
fn outstanding(written: &Option<Arc<AtomicUsize>>, answered: usize) -> usize {
    written
        .as_ref()
        .map_or(0, |count| count.load(Ordering::Relaxed))
        .saturating_sub(answered)
}

/// How long a finished controller waits for the daemon to answer the
/// lines it forwarded.
const DRAIN_TIMEOUT: Duration = crate::mux::client::REPLY_TIMEOUT;

/// The control stream's input side: stdin bytes forwarded until EOF, and
/// size reports — the fixed `--size`, or the controlling terminal's size
/// re-read every [`SIZE_POLL`] and reported when it changes. Stdin EOF
/// wakes the runner, which returns once the daemon has answered every
/// line written here. Returns the count of lines written.
fn start_control(
    mut writer: StreamWriter,
    pane: &str,
    fixed: Option<(u16, u16)>,
    wake: std::sync::mpsc::Sender<Wake>,
) -> Arc<AtomicUsize> {
    writer.set_pane(pane);
    let initial = fixed.or_else(terminal_size);
    if let Some((cols, rows)) = initial {
        let _ = writer.resize(cols, rows);
    }
    let done = Arc::new(AtomicBool::new(false));
    if fixed.is_none() {
        if let Ok(stream) = writer.writer.try_clone() {
            let mut resizer = StreamWriter {
                writer: stream,
                pane: pane.to_string(),
                written: Arc::clone(&writer.written),
            };
            let done = Arc::clone(&done);
            std::thread::spawn(move || {
                let mut last = initial;
                while !done.load(Ordering::Relaxed) {
                    std::thread::sleep(SIZE_POLL);
                    let now = terminal_size();
                    if let Some((cols, rows)) = now.filter(|_| now != last) {
                        if resizer.resize(cols, rows).is_err() {
                            return;
                        }
                        last = now;
                    }
                }
            });
        }
    }
    let written = Arc::clone(&writer.written);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; CONTROL_CHUNK];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if writer.input(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        done.store(true, Ordering::Relaxed);
        let _ = wake.send(Wake::InputDone);
    });
    written
}

/// The controlling terminal's grid, read from stdout (then stdin) —
/// `None` when neither is a terminal.
#[cfg(unix)]
fn terminal_size() -> Option<(u16, u16)> {
    for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO] {
        let mut ws = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: valid winsize out-pointer for TIOCGWINSZ.
        if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) } == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return Some((ws.ws_col, ws.ws_row));
        }
    }
    None
}

/// Windows: the size follows `--size` only.
#[cfg(not(unix))]
fn terminal_size() -> Option<(u16, u16)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The terminal the bytes go to reads a temp-file image itself.
    #[test]
    fn a_terminal_gets_no_query_the_daemon_answers() {
        let mut host = HostRestore::new();
        let mut out = Vec::new();
        host.seed((80, 24), &mut out).expect("a seed");
        out.clear();
        for part in [&b"a\x1b[c\x1b[6"[..], b"nb\x1b]11;?\x07\x1b[r\x1b[999;1H"] {
            host.pass(part, &mut out).expect("a write");
        }
        // No row below the pane: regions and moves are the pane's own.
        assert_eq!(out, b"ab\x1b[r\x1b[999;1H");

        // The terminal's title stack holds the stream's own save alone.
        out.clear();
        let titles: &[u8] = b"\x1b]2;SHELL\x07\x1b[22t\x1b]2;EDITOR\x07\x1b[23t\x1b[23t";
        host.pass(titles, &mut out).expect("a write");
        assert_eq!(
            out.escape_ascii().to_string(),
            b"\x1b]2;SHELL\x07\x1b]2;EDITOR\x07\x1b]2;SHELL\x07"
                .escape_ascii()
                .to_string()
        );
        // A save from before any title goes back to the terminal's own.
        out.clear();
        host.respawn(&mut Vec::new()).expect("a respawn");
        host.pass(b"\x1b[22t\x1b]2;E\x07\x1b[23t", &mut out)
            .expect("a write");
        assert_eq!(out, b"\x1b]2;E\x07\x1b[23;0t\x1b[22;0t");
    }

    #[test]
    fn following_the_stream_leaves_a_temp_file_image_alone() {
        use base64::Engine as _;
        let file = std::env::temp_dir().join(format!(
            "tty-graphics-protocol-follow-{}",
            std::process::id()
        ));
        std::fs::write(&file, [0u8; 4]).expect("temp image");
        let path =
            base64::engine::general_purpose::STANDARD.encode(file.to_str().expect("utf-8 path"));
        let mut host = HostRestore::new();
        host.seed((80, 24), &mut Vec::new()).expect("seed");
        host.follow(format!("\x1b_Ga=T,t=t,f=32,s=1,v=1;{path}\x1b\\").as_bytes());
        // Nothing to restore on the test's own output.
        host.wrote = false;
        let kept = file.exists();
        let _ = std::fs::remove_file(&file);
        assert!(kept);
    }

    #[test]
    fn a_size_past_the_daemons_cap_is_refused_client_side() {
        assert_eq!(check_size((1000, 500)), Ok((1000, 500)));
        assert!(check_size((1001, 500)).unwrap_err().contains("1000x500"));
        assert!(check_size((80, 501)).is_err());
    }

    /// PM-001: a target with a control byte is refused by the shared wire
    /// grammar before any socket work; the injection line from round 2's
    /// control -t finding contributes no bytes to any connection.
    #[test]
    fn a_target_with_a_control_byte_is_refused_before_connecting() {
        let injection = "%0\nnew-session -d -s INJ2";
        // The shared grammar refuses it.
        assert!(crate::mux::ipc::wire_target(injection).is_err());
        // open() surfaces it as InvalidInput even though the socket path is
        // nonexistent — proof the refusal happens before the connect (a
        // connect failure on a missing socket would be NotFound).
        let err = match open(Path::new("/nonexistent/pm001.sock"), injection, true) {
            Err(err) => err,
            Ok(_) => panic!("injected target not refused"),
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("invalid pane target"));
        // run() refuses it with exit 1 without touching any socket.
        assert_eq!(
            run(
                Path::new("/nonexistent/pm001.sock"),
                injection,
                &StreamOptions::default()
            ),
            1
        );
        // The empty target refuses the same way.
        let err = match open(Path::new("/nonexistent/pm001.sock"), "", false) {
            Err(err) => err,
            Ok(_) => panic!("empty target not refused"),
        };
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    /// PM-007: a daemon that accepts the connection but never sends the
    /// seed reply must not park the observe/control client forever — the
    /// prelude shares the client's reply budget and exits 2.
    #[test]
    fn a_daemon_that_never_seeds_does_not_park_observe_forever() {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Listener as _;
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("silent.sock");
        let listener = crate::mux::bind_local_listener(&path).unwrap();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let held = std::thread::spawn(move || {
            let _conn = listener.accept().unwrap();
            let _ = released.recv_timeout(crate::mux::test_wait::CEILING);
        });
        let started = std::time::Instant::now();
        let code = run(
            &path,
            "%0",
            &StreamOptions {
                control: false,
                size: None,
                no_seed: false,
                seed_timeout: Some(std::time::Duration::from_millis(400)),
            },
        );
        assert_eq!(code, 2);
        // timing: under the 10 s reply timeout a lost budget falls back to.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(8),
            "the call outlived its own budget: {:?}",
            started.elapsed()
        );
        // The peer still holds: the call ended on its own deadline.
        assert!(
            !held.is_finished(),
            "the call waited for the peer to hang up"
        );
        drop(release);
        held.join().unwrap();
    }

    fn feed(decoder: &mut StreamDecoder, lines: &[&str]) -> Vec<StreamEvent> {
        lines.iter().filter_map(|l| decoder.on_line(l)).collect()
    }

    #[test]
    fn output_before_the_seed_reply_is_dropped_and_after_it_is_delivered() {
        let mut decoder = StreamDecoder::default();
        let events = feed(
            &mut decoder,
            &[
                "%output %3 early",
                "%begin 1 1 1",
                "pane %3 80x24",
                "\x1b[Hseed\r",
                "line two",
                "%end 1 1 1",
                "%output %3 late\\015\\012",
                "%pane-exited %3 7",
                "%pane-respawned %3",
                "%exit",
            ],
        );
        assert_eq!(
            events,
            vec![
                StreamEvent::Seed {
                    pane: "%3".to_string(),
                    size: (80, 24),
                    exited: None,
                    seed: b"\x1b[Hseed\r\nline two".to_vec(),
                },
                StreamEvent::Output(b"late\r\n".to_vec()),
                StreamEvent::Exited(Some(7)),
                StreamEvent::Respawned,
                StreamEvent::Closed,
            ]
        );
    }

    /// r3-attach-03: only a replay reply with `gen=` fences the output that
    /// follows it, so `observe` and `control` drop nothing.
    #[test]
    fn a_replay_reply_fences_the_output_it_covers() {
        let mut decoder = StreamDecoder::default();
        feed(
            &mut decoder,
            &["%begin 1 1 1", "pane %3 80x24 gen=9", "%end 1 1 1"],
        );
        let output = |decoder: &mut StreamDecoder, gen: u64| {
            !feed(decoder, &[&format!("%output %3 gen={gen} x")]).is_empty()
        };
        assert!(output(&mut decoder, 5), "a seed reply fences nothing");
        feed(&mut decoder, &["%begin 1 2 1", "%end 1 2 1 gen=20"]);
        assert_eq!(decoder.replay_flags(), None, "an empty reply");
        assert!(output(&mut decoder, 5));
        let replay = ["%begin 1 3 1", "screen", "%end 1 3 1 gen=7 reflow=1"];
        feed(&mut decoder, &replay);
        assert_eq!(
            decoder.replay_flags(),
            Some(ReplayFlags {
                reflow: true,
                keyboard: None,
                keyboard_stack: Vec::new(),
                colors: None,
                hidden_keyboard: None
            })
        );
        assert!(!output(&mut decoder, 7));
        assert!(output(&mut decoder, 8));
        feed(&mut decoder, &["%begin 1 4 1", "screen", "%end 1 4 1"]);
        assert!(output(&mut decoder, 1), "no gen=, no fence");
        feed(&mut decoder, &replay);
        feed(&mut decoder, &["%pane-respawned %3"]);
        assert!(output(&mut decoder, 1), "a respawn starts over");
    }

    #[test]
    fn program_colours_ride_the_seed_header_and_the_replay_close() {
        // OSC 10;#aabbcc BEL
        let token = "colors=G10xMDsjYWFiYmNjBw==";
        let sequences = "\x1b]10;#aabbcc\x07";
        let mut decoder = StreamDecoder::default();
        assert_eq!(decoder.colors(), None);
        let header = format!("pane %3 80x24 kbd=0 mok=0 {token}");
        feed(&mut decoder, &["%begin 1 1 1", &header, "%end 1 1 1"]);
        assert_eq!(decoder.colors(), Some(sequences));
        let close = format!("%end 1 2 1 gen=7 {token}");
        feed(&mut decoder, &["%begin 1 2 1", "screen", &close]);
        let replay = decoder.replay_flags().expect("a replay");
        assert_eq!(replay.colors.as_deref(), Some(sequences));
        feed(
            &mut decoder,
            &["%begin 1 3 1", "screen", "%end 1 3 1 colors="],
        );
        let replay = decoder.replay_flags().expect("a replay");
        assert_eq!(replay.colors.as_deref(), Some(""));
    }

    #[test]
    fn the_main_screens_keyboard_state_rides_the_seed_header_and_the_replay_close() {
        let mut decoder = StreamDecoder::default();
        let header = "pane %3 80x24 gen=1 kbdmain=0,5 colors= kbd=0 mok=0";
        feed(&mut decoder, &["%begin 1 1 1", header, "%end 1 1 1"]);
        assert_eq!(decoder.hidden_keyboard(), Some((&[0][..], 5)));
        let close = "%end 1 2 1 gen=7 kbdmain=3 colors= kbd=1 mok=0";
        feed(&mut decoder, &["%begin 1 2 1", "screen", close]);
        let replay = decoder.replay_flags().expect("a replay");
        assert_eq!(replay.hidden_keyboard, Some((vec![], 3)));
        assert_eq!(replay.keyboard_stack, Vec::<u16>::new(), "none named");
        let close = "%end 1 3 1 gen=8 kbdstack=3,1 kbd=1 mok=0";
        feed(&mut decoder, &["%begin 1 3 1", "screen", close]);
        let replay = decoder.replay_flags().expect("a replay");
        assert_eq!(replay.keyboard_stack, [3, 1]);
        let close = "%end 1 3 1 gen=8 kbdmain=x kbd=1 mok=0";
        feed(&mut decoder, &["%begin 1 3 1", "screen", close]);
        let replay = decoder.replay_flags().expect("a replay");
        assert_eq!(replay.hidden_keyboard, None, "malformed");
    }

    #[test]
    fn a_refused_stream_is_an_error_reply_and_a_held_pane_reports_its_code() {
        let mut refused = StreamDecoder::default();
        assert_eq!(
            feed(
                &mut refused,
                &[
                    "%begin 1 1 1",
                    "observe-pane: no such pane: %9",
                    "%error 1 1 1"
                ]
            ),
            vec![StreamEvent::Reply {
                ok: false,
                body: vec!["observe-pane: no such pane: %9".to_string()],
            }]
        );
        let mut held = StreamDecoder::default();
        let events = feed(
            &mut held,
            &["%begin 1 1 1", "pane %0 40x10 exited=?", "%end 1 1 1"],
        );
        assert!(matches!(
            &events[0],
            StreamEvent::Seed {
                exited: Some(None),
                size: (40, 10),
                ..
            }
        ));
    }
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod busy_pipe {
    use super::*;
    #[cfg(windows)]
    use crate::mux::ipc::busy_pipe::{answered, listener};
    #[cfg(target_os = "linux")]
    use crate::mux::ipc::full_backlog::{answered, listener};

    #[test]
    fn a_pane_stream_gives_up_saying_the_daemon_is_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("s.sock");
        let _busy = listener(&socket);
        let path = socket.clone();
        let err = answered(move || open(&path, "%0", true).err())
            .expect("no daemon takes the connection");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
        assert_eq!(
            err.to_string(),
            format!(
                "the daemon on {} is there but did not take the connection within 10000ms",
                socket.display()
            )
        );
    }

    #[test]
    fn observe_exits_2_against_a_busy_daemon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("s.sock");
        let _busy = listener(&socket);
        let options = StreamOptions {
            seed_timeout: Some(Duration::from_millis(300)),
            ..Default::default()
        };
        assert_eq!(answered(move || run(&socket, "%0", &options)), 2);
    }
}
