//! Client uploads: [`MuxUploadPipe`], the per-session [`UploadForwarder`]
//! that drives the daemon's upload verbs over its own control connection.

use super::control::{command, MuxLines};
use super::mirror::MirrorLink;
use crate::mux::client::COMMAND_ONLY_PRELUDE;
use crate::mux::ipc::connect_local_stream_bounded;
use crate::mux::LocalStream;
use crate::streaming::server::UploadForwarder;
use base64::Engine as _;
use interprocess::TryClone as _;
use parking_lot::Mutex;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One session's client-upload pipe ([`UploadForwarder`]). The upload
/// verbs run on their OWN short-lived daemon control connection — the
/// mirror link's connection is read solely by its drain thread, so a
/// request/reply verb cannot share it (the same shape
/// `follow_active_workspace` resolves over).
///
/// Ordering is the point: a client may send `upload_chunk` and
/// `upload_commit` back-to-back, so the verbs are serialized through ONE
/// bounded op queue drained by ONE worker thread (spawned with the first
/// verb). The worker alone owns the daemon connection, every verb's reply
/// block is read there, and the pane is resolved at COMMIT time from the
/// link so a retargeted workspace-active mirror pastes into the pane it
/// currently mirrors. Callers block (bounded by the reply deadline) on a
/// one-shot reply channel — the same bounded-wait shape the input path's
/// blocking writer accepts.
pub struct MuxUploadPipe {
    link: Arc<MirrorLink>,
    socket: PathBuf,
    reply_timeout: Duration,
    /// The op queue + its worker, created lazily by the first verb.
    ops: Mutex<Option<OpsHandle>>,
    /// The daemon-side id of the current/last upload: written by the
    /// worker, read by the handlers for the `upload_finished` reports.
    upload_id: Arc<Mutex<Option<u64>>>,
}

struct OpsHandle {
    sender: std::sync::mpsc::SyncSender<UploadOp>,
    _worker: std::thread::JoinHandle<()>,
}

/// One queued verb. `reply` is the caller's one-shot channel; the worker
/// sends exactly once per op.
enum UploadOp {
    Begin {
        filename: String,
        total_bytes: u64,
        reply: std::sync::mpsc::SyncSender<io::Result<u64>>,
    },
    Chunk {
        data: Vec<u8>,
        reply: std::sync::mpsc::SyncSender<io::Result<()>>,
    },
    Commit {
        drop_cell: Option<(u16, u16)>,
        reply: std::sync::mpsc::SyncSender<io::Result<String>>,
    },
    Abort {
        reply: std::sync::mpsc::SyncSender<io::Result<()>>,
    },
}

/// Verbs queued ahead of the worker before a producer blocks — dozens of
/// full-size chunks of slack; the producer (the session's ws task) is the
/// backpressure point past that.
const UPLOAD_OP_QUEUE_DEPTH: usize = 64;

/// The worker's exclusive daemon connection pair for one upload's
/// lifetime.
struct PipeConn {
    writer: LocalStream,
    reader: MuxLines,
}

/// The worker's exclusive daemon state: one connection pair for the
/// upload's lifetime and the shared id slot.
struct UploadWorker {
    conn: Option<PipeConn>,
    upload_id: Arc<Mutex<Option<u64>>>,
    link: Arc<MirrorLink>,
    socket: PathBuf,
    reply_timeout: Duration,
}

impl UploadWorker {
    /// A connection that declines pane output: nothing reads it between
    /// verbs, and the daemon evicts a connection that falls behind.
    fn connect(&mut self, deadline: Instant) -> io::Result<PipeConn> {
        let stream = connect_local_stream_bounded(&self.socket, deadline).inspect_err(|_| {
            crate::streaming::metrics::Metrics::global().mux_socket_error("upload-connect");
        })?;
        let mut writer = stream.try_clone()?;
        let reader = MuxLines::spawn(stream)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        match command(&mut writer, &reader, COMMAND_ONLY_PRELUDE, remaining) {
            Ok(_) => {}
            // An older daemon's %error: it pushes output all the same.
            Err(err) if err.kind() == io::ErrorKind::Other => {}
            Err(err) => return Err(err),
        }
        Ok(PipeConn { writer, reader })
    }

    fn run(mut self, receiver: std::sync::mpsc::Receiver<UploadOp>) {
        while let Ok(op) = receiver.recv() {
            match op {
                UploadOp::Begin {
                    filename,
                    total_bytes,
                    reply,
                } => {
                    let result = self.begin(&filename, total_bytes);
                    let opened = result.is_ok();
                    // A caller that gave up was told the begin failed, so
                    // nothing may stay open.
                    if reply.send(result).is_err() && opened {
                        let _ = self.abort();
                        *self.upload_id.lock() = None;
                    }
                }
                UploadOp::Chunk { data, reply } => {
                    let result = self.chunk(&data);
                    let stored = result.is_ok();
                    // The handler drops its claim on a chunk it saw fail. The
                    // id stays: it still reads it for that report.
                    if reply.send(result).is_err() && stored {
                        let _ = self.abort();
                    }
                }
                UploadOp::Commit { drop_cell, reply } => {
                    let _ = reply.send(self.commit(drop_cell));
                }
                UploadOp::Abort { reply } => {
                    let _ = reply.send(self.abort());
                }
            }
        }
        // The pipe is gone, as a killed pane's is: nothing will finish an
        // upload, and the daemon holds its slot until told.
        let _ = self.abort();
    }

    fn begin(&mut self, filename: &str, total_bytes: u64) -> io::Result<u64> {
        if self.conn.is_some() {
            return Err(io::Error::other(
                "an upload is already in progress on this session",
            ));
        }
        // The name is the client's and rides a line-based control channel.
        if filename.contains(['\n', '\r']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "upload filename must not contain line breaks",
            ));
        }
        let line = format!("upload-begin {} {total_bytes}", quote_upload_word(filename));
        let deadline = Instant::now() + self.reply_timeout;
        let conn = self.connect(deadline)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (upload_id, fresh) = begin_on(conn, line, remaining)?;
        *self.upload_id.lock() = Some(upload_id);
        self.conn = Some(fresh);
        Ok(upload_id)
    }

    fn chunk(&mut self, data: &[u8]) -> io::Result<()> {
        let Some(upload_id) = *self.upload_id.lock() else {
            return Err(io::Error::other("no upload id"));
        };
        if self.conn.is_none() {
            return Err(io::Error::other("no upload in progress on this session"));
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(data);
        let result = {
            let Some(conn) = self.conn.as_mut() else {
                unreachable!("checked above");
            };
            command(
                &mut conn.writer,
                &conn.reader,
                &format!("upload-chunk {upload_id} {encoded}"),
                self.reply_timeout,
            )
        };
        if let Err(err) = result {
            // ST-010: MUX.md's contract — any rejected chunk aborts the
            // upload and invalidates the id, so a client cannot keep a
            // half-broken staging slot open. The daemon does not enforce
            // this itself for every rejection, so the pipe does: abort the
            // daemon-side slot on the still-open connection, then drop it
            // so later chunk/commit verbs fail cleanly.
            let mut conn = self.conn.take();
            if let Some(conn) = conn.as_mut() {
                let _ = command(
                    &mut conn.writer,
                    &conn.reader,
                    &format!("upload-abort {upload_id}"),
                    self.reply_timeout,
                );
            }
            return Err(err);
        }
        Ok(())
    }

    fn commit(&mut self, drop_cell: Option<(u16, u16)>) -> io::Result<String> {
        let Some(mut conn) = self.conn.take() else {
            return Err(io::Error::other("no upload in progress on this session"));
        };
        let Some(upload_id) = *self.upload_id.lock() else {
            return Err(io::Error::other("no upload id"));
        };
        let pane = self.link.pane();
        // The daemon refuses a cell of 0, and an older one the flag itself;
        // the path still goes in.
        let drop = drop_cell
            .filter(|&(col, row)| {
                // u16::MAX is what an out-of-range cell decodes to.
                let in_range = |n: u16| n > 0 && n < u16::MAX;
                self.link.drop_commits && in_range(col) && in_range(row)
            })
            .map_or_else(String::new, |(col, row)| format!(" -D {col},{row}"));
        let reply = command(
            &mut conn.writer,
            &conn.reader,
            // The commit grammar reads LEADING flags only, then
            // the upload id (MUX.md's Command Reference row).
            &format!("upload-commit -t %{pane}{drop} {upload_id}"),
            self.reply_timeout,
        );
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                // The daemon keeps a refused upload staged, and this
                // settles it for the client. For an id the commit already
                // consumed the abort is refused and the file stays.
                let _ = command(
                    &mut conn.writer,
                    &conn.reader,
                    &format!("upload-abort {upload_id}"),
                    self.reply_timeout,
                );
                return Err(err);
            }
        };
        let path = reply.first().cloned().unwrap_or_default();
        if path.is_empty() {
            return Err(io::Error::other("upload-commit reply carried no path"));
        }
        Ok(path)
    }

    fn abort(&mut self) -> io::Result<()> {
        let Some(mut conn) = self.conn.take() else {
            return Err(io::Error::other("no upload in progress on this session"));
        };
        if let Some(upload_id) = *self.upload_id.lock() {
            let _ = command(
                &mut conn.writer,
                &conn.reader,
                &format!("upload-abort {upload_id}"),
                self.reply_timeout,
            );
        }
        Ok(())
    }
}

/// How long an `upload-begin` waits for its id after its caller gave up. The
/// daemon drops an upload nobody feeds after 30 s anyway.
const BEGIN_REPLY_LIMIT: Duration = Duration::from_secs(60);

/// Run `upload-begin` on its own thread and wait `wait` for its id. The daemon
/// runs a line already written however late, and only the reply names the
/// upload, so the thread outlives the wait and aborts what nobody takes.
fn begin_on(mut conn: PipeConn, line: String, wait: Duration) -> io::Result<(u64, PipeConn)> {
    // A rendezvous: the send fails exactly when nobody takes the upload.
    let (sender, receiver) = std::sync::mpsc::sync_channel(0);
    std::thread::Builder::new()
        .name("mux-upload-begin".to_string())
        .spawn(move || {
            let id = command(&mut conn.writer, &conn.reader, &line, BEGIN_REPLY_LIMIT).and_then(
                |reply| {
                    reply
                        .first()
                        .and_then(|line| line.trim().parse::<u64>().ok())
                        .ok_or_else(|| {
                            io::Error::other(format!("upload-begin reply was not an id: {reply:?}"))
                        })
                },
            );
            if let Err(std::sync::mpsc::SendError(Ok((id, mut conn)))) =
                sender.send(id.map(|id| (id, conn)))
            {
                let _ = command(
                    &mut conn.writer,
                    &conn.reader,
                    &format!("upload-abort {id}"),
                    wait,
                );
            }
        })
        .map_err(|err| io::Error::other(format!("cannot spawn upload begin: {err}")))?;
    receiver.recv_timeout(wait).map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "no upload-begin reply within the deadline",
        )
    })?
}

impl MuxUploadPipe {
    pub(super) fn new(link: Arc<MirrorLink>, socket: PathBuf, reply_timeout: Duration) -> Self {
        Self {
            link,
            socket,
            reply_timeout,
            ops: Mutex::new(None),
            upload_id: Arc::new(Mutex::new(None)),
        }
    }

    /// Queue one op and wait (bounded) for the worker's reply. The op
    /// queue and its worker are created by the first call; the worker is
    /// a plain thread (the verbs block on daemon I/O) that exits when the
    /// pipe — and with it the sender — drops.
    fn call<T>(
        &self,
        make: impl FnOnce(std::sync::mpsc::SyncSender<io::Result<T>>) -> UploadOp,
    ) -> io::Result<T> {
        // A rendezvous: the worker's send fails exactly when the caller no
        // longer takes the reply.
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(0);
        {
            let mut ops = self.ops.lock();
            if ops.is_none() {
                let (sender, receiver) =
                    std::sync::mpsc::sync_channel::<UploadOp>(UPLOAD_OP_QUEUE_DEPTH);
                let worker = UploadWorker {
                    conn: None,
                    upload_id: Arc::clone(&self.upload_id),
                    link: Arc::clone(&self.link),
                    socket: self.socket.clone(),
                    reply_timeout: self.reply_timeout,
                };
                let handle = std::thread::Builder::new()
                    .name("mux-upload-worker".to_string())
                    .spawn(move || worker.run(receiver))
                    .map_err(|err| {
                        io::Error::other(format!("cannot spawn upload worker: {err}"))
                    })?;
                *ops = Some(OpsHandle {
                    sender,
                    _worker: handle,
                });
            }
            ops.as_ref()
                .expect("just initialized")
                .sender
                .send(make(reply_tx))
                .map_err(|_| io::Error::other("the upload worker is gone"))?;
        }
        reply_rx.recv_timeout(self.reply_timeout).map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "no upload verb reply within the deadline",
            )
        })?
    }
}

/// One shell-quoted word for a control line (the bounded quoting grammar
/// the daemon parses: single quotes with the close-escape-reopen idiom),
/// so a filename with spaces survives the wire.
pub(super) fn quote_upload_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl UploadForwarder for MuxUploadPipe {
    fn begin(&self, filename: &str, total_bytes: u64) -> io::Result<u64> {
        self.call(|reply| UploadOp::Begin {
            filename: filename.to_string(),
            total_bytes,
            reply,
        })
    }

    fn chunk(&self, data: &[u8]) -> io::Result<()> {
        self.call(|reply| UploadOp::Chunk {
            data: data.to_vec(),
            reply,
        })
    }

    fn commit(&self, drop_cell: Option<(u16, u16)>) -> io::Result<String> {
        self.call(|reply| UploadOp::Commit { drop_cell, reply })
    }

    fn abort(&self) -> io::Result<()> {
        self.call(|reply| UploadOp::Abort { reply })
    }

    fn upload_id(&self) -> Option<u64> {
        *self.upload_id.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// STREAMSTATE-11: a begin reported as failed leaves nothing open. The
    /// begin waits behind a slow abort, so its caller gives up while the
    /// daemon goes on to accept it.
    #[test]
    fn a_begin_that_timed_out_in_the_queue_leaves_no_upload_open() {
        const DEADLINE: Duration = Duration::from_secs(2);
        const SLOW: Duration = Duration::from_millis(1400);
        let dir = tempfile::Builder::new()
            .prefix("par-up-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let (aborting, abort_seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut begins = 0;
            let mut aborts = 0;
            while let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while matches!(reader.read_line(&mut line), Ok(1..)) {
                    if line.starts_with("upload-begin") {
                        begins += 1;
                        if begins == 2 {
                            std::thread::sleep(SLOW);
                        }
                    } else if line.starts_with("upload-abort") {
                        aborts += 1;
                        if aborts == 1 {
                            let _ = aborting.send(());
                            std::thread::sleep(SLOW);
                        }
                    } else if !line.starts_with(crate::mux::client::COMMAND_ONLY_PRELUDE) {
                        break;
                    }
                    let reply = format!("%begin 0 1 1\n{begins}\n%end 0 1 1\n");
                    let _ = reader.get_mut().write_all(reply.as_bytes());
                    line.clear();
                }
            }
        });
        let link = super::super::stream::tests::buffering_link();
        let pipe = Arc::new(MuxUploadPipe::new(link, socket, DEADLINE));
        pipe.begin("a", 1).expect("first begin");
        let aborter = {
            let pipe = Arc::clone(&pipe);
            std::thread::spawn(move || pipe.abort())
        };
        abort_seen.recv_timeout(DEADLINE).expect("abort sent");
        let late = pipe.begin("b", 1).expect_err("behind a slow abort");
        assert_eq!(late.kind(), io::ErrorKind::TimedOut, "{late}");
        aborter.join().expect("join").expect("abort");
        pipe.begin("c", 1).expect("a later begin");
    }

    /// A pipe dropped with an upload open, as a killed pane's is, frees the
    /// daemon's slot.
    #[test]
    fn a_dropped_pipe_aborts_its_open_upload() {
        const DEADLINE: Duration = Duration::from_secs(5);
        let dir = tempfile::Builder::new()
            .prefix("par-up-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let (lines, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while matches!(reader.read_line(&mut line), Ok(1..)) {
                    let _ = lines.send(line.trim_end().to_string());
                    let _ = reader.get_mut().write_all(b"%begin 0 1 1\n7\n%end 0 1 1\n");
                    line.clear();
                }
            }
        });
        let link = super::super::stream::tests::buffering_link();
        let pipe = MuxUploadPipe::new(link, socket, DEADLINE);
        assert_eq!(pipe.begin("a", 1).expect("begin"), 7);
        // The connection declines pane output before anything else, or the
        // daemon evicts it for the output nobody reads between verbs.
        assert_eq!(
            seen.recv_timeout(DEADLINE).expect("first line"),
            crate::mux::client::COMMAND_ONLY_PRELUDE
        );
        assert!(seen
            .recv_timeout(DEADLINE)
            .expect("begin")
            .starts_with("upload-begin"));
        drop(pipe);
        assert_eq!(
            seen.recv_timeout(DEADLINE).expect("abort"),
            "upload-abort 7"
        );
    }

    /// A daemon too old for the prelude refuses it, and uploads still work.
    #[test]
    fn a_daemon_that_refuses_the_prelude_still_takes_an_upload() {
        const DEADLINE: Duration = Duration::from_secs(60);
        let dir = tempfile::Builder::new()
            .prefix("par-up-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        std::thread::spawn(move || {
            while let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while matches!(reader.read_line(&mut line), Ok(1..)) {
                    let reply: &[u8] = if line.starts_with("upload-") {
                        b"%begin 0 1 1\n7\n%end 0 1 1\n"
                    } else {
                        b"%begin 0 1 1\nunknown flag\n%error 0 1 1\n"
                    };
                    let _ = reader.get_mut().write_all(reply);
                    line.clear();
                }
            }
        });
        let link = super::super::stream::tests::buffering_link();
        let pipe = MuxUploadPipe::new(link, socket, DEADLINE);
        assert_eq!(pipe.begin("a", 1).expect("begin"), 7);
        pipe.abort().expect("abort");
    }

    /// A begin the daemon answers after the caller gave up is aborted on the
    /// same connection: nobody else learns its id.
    #[test]
    fn a_begin_the_daemon_answers_late_is_aborted() {
        const DEADLINE: Duration = Duration::from_millis(500);
        const WAIT: Duration = Duration::from_secs(5);
        let dir = tempfile::Builder::new()
            .prefix("par-up-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let (answer, answered) = std::sync::mpsc::channel::<()>();
        let (lines, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) else {
                return;
            };
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while matches!(reader.read_line(&mut line), Ok(1..)) {
                if line.starts_with("upload-begin") {
                    let _ = answered.recv_timeout(WAIT);
                } else if line.starts_with("upload-") {
                    let _ = lines.send(line.trim_end().to_string());
                }
                let _ = reader.get_mut().write_all(b"%begin 0 1 1\n7\n%end 0 1 1\n");
                line.clear();
            }
        });
        let link = super::super::stream::tests::buffering_link();
        let pipe = MuxUploadPipe::new(link, socket, DEADLINE);
        let late = pipe.begin("a", 1).expect_err("answered too late");
        assert_eq!(late.kind(), io::ErrorKind::TimedOut, "{late}");
        // Returns once the worker has given the begin up too.
        pipe.abort().expect_err("nothing open");
        answer.send(()).expect("daemon waiting");
        assert_eq!(seen.recv_timeout(WAIT).expect("abort"), "upload-abort 7");
    }

    /// A chunk that succeeds after its caller gave up is reported as failed,
    /// so the upload is closed and the session can begin another.
    #[test]
    fn a_chunk_reply_nobody_takes_closes_the_upload() {
        const DEADLINE: Duration = Duration::from_secs(5);
        let dir = tempfile::Builder::new()
            .prefix("par-up-")
            .tempdir()
            .expect("temp dir");
        let socket = dir.path().join("s");
        let listener = crate::mux::ipc::bind_local_listener(&socket).expect("bind");
        let (lines, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = crate::mux::ipc::accept_connection(&listener) {
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                while matches!(reader.read_line(&mut line), Ok(1..)) {
                    if line.starts_with("upload-") {
                        let _ = lines.send(line.trim_end().to_string());
                    }
                    let _ = reader.get_mut().write_all(b"%begin 0 1 1\n7\n%end 0 1 1\n");
                    line.clear();
                }
            }
        });
        let link = super::super::stream::tests::buffering_link();
        let pipe = MuxUploadPipe::new(link, socket, DEADLINE);
        pipe.begin("a", 1).expect("begin");
        let (reply, gave_up) = std::sync::mpsc::sync_channel(0);
        drop(gave_up);
        pipe.ops
            .lock()
            .as_ref()
            .expect("worker")
            .sender
            .send(UploadOp::Chunk {
                data: vec![0],
                reply,
            })
            .expect("queue");
        let next = || seen.recv_timeout(DEADLINE).expect("a verb");
        assert!(next().starts_with("upload-begin"));
        assert!(next().starts_with("upload-chunk 7 "));
        // Queued behind the chunk, so it tells whether the upload stayed open.
        pipe.begin("b", 1).expect("a later begin");
        assert_eq!(next(), "upload-abort 7");
    }
}
