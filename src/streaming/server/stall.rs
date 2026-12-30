//! The bound on sends to a viewer: a send during which the peer takes no more
//! bytes ends the connection. A viewer that is slow but still reading keeps
//! resetting it.

use super::*;
use http2_idle::Http2Activity;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::OnceLock;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

/// cap: Seconds a send to a viewer may make no progress before it is dropped.
/// Progress on a WebSocket is the peer acknowledging bytes on Linux and macOS,
/// and the socket accepting them elsewhere; on an HTTP response it is always
/// the socket accepting them. The keepalive deadline is used when it is shorter.
const MAX_SEND_STALL_SECS: u64 = 60;
/// The bound when keepalive is disabled.
const SEND_STALL_WITHOUT_KEEPALIVE: Duration = Duration::from_secs(30);
/// How long a shut down server still waits for queued frames to leave.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(2);

/// cap: Bytes handed to a viewer's socket in one write.
/// Windows accepts a write of any size at once, however slowly the peer reads,
/// so one large frame would show no progress until the peer had drained it.
const MAX_SOCKET_WRITE: usize = 64 * 1024;

/// Bytes a connection's socket has accepted so far, whether it refused the
/// last write, and the bytes read from it.
#[derive(Debug, Clone, Default)]
pub(super) struct Progress(
    Arc<AtomicU64>,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
    Arc<OnceLock<RawHandle>>,
    Arc<AtomicU64>,
);

impl Progress {
    pub(super) fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    /// The bytes read from the peer so far.
    pub(super) fn received(&self) -> u64 {
        self.4.load(Ordering::Relaxed)
    }

    /// The bytes the peer has acknowledged: those the socket accepted, less
    /// what the kernel still holds. A full socket accepts more only after much
    /// of its buffer has drained, so the accepted count alone stands still
    /// while a slow peer reads. Where the kernel is not asked, or refuses,
    /// this is the accepted count.
    fn taken(&self) -> u64 {
        // Read first: a write in between then lowers the result, never raises it.
        let accepted = self.get();
        let held = self.3.get().and_then(|&socket| unsent(socket));
        accepted.saturating_sub(held.unwrap_or(0))
    }

    /// Note the connection's socket, for [`Self::linger`].
    pub(super) fn set_socket(&self, stream: &TcpStream) {
        #[cfg(unix)]
        let raw = std::os::fd::AsRawFd::as_raw_fd(stream);
        #[cfg(windows)]
        let raw = std::os::windows::io::AsRawSocket::as_raw_socket(stream);
        let _ = self.3.set(raw);
    }

    /// A second handle on the socket, to take before the server closes a
    /// WebSocket. Call it only while the connection is held: the noted handle
    /// is not valid after it.
    ///
    /// [`Linger::finish`] ends the whole TCP stream's output, so a WebSocket
    /// must have its connection to itself: do not enable HTTP/2 extended
    /// CONNECT (RFC 8441) on either listener.
    pub(super) fn linger(&self) -> Linger {
        Linger(self.3.get().and_then(|&raw| {
            // SAFETY: by this method's contract the connection, which owns
            // the socket, is alive for the duration of the call.
            #[cfg(unix)]
            let owned = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw) }.try_clone_to_owned();
            #[cfg(windows)]
            let owned = unsafe { std::os::windows::io::BorrowedSocket::borrow_raw(raw) }
                .try_clone_to_owned();
            owned.ok().map(std::net::TcpStream::from)
        }))
    }

    /// The connection became a WebSocket, whose sends [`Bounded`] bounds.
    pub(super) fn upgraded(&self) {
        self.2.store(true, Ordering::Relaxed);
    }

    /// Output is waiting for the peer to read what was sent before it.
    pub(super) fn blocked(&self) -> bool {
        self.1.load(Ordering::Relaxed)
    }

    fn add(&self, written: &Poll<std::io::Result<usize>>) {
        self.1.store(written.is_pending(), Ordering::Relaxed);
        if let Poll::Ready(Ok(n)) = written {
            self.0.fetch_add(*n as u64, Ordering::Relaxed);
        }
    }
}

/// A socket that counts what it writes. It sits below TLS, so a large
/// encrypted flush still shows as progress.
pub(super) struct ProgressIo<S> {
    inner: S,
    progress: Progress,
    /// Set on an HTTP connection, which has no other bound on its responses.
    limit: Option<Duration>,
    /// Runs while the socket refuses output.
    stalled: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<S> ProgressIo<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            progress: Progress::default(),
            limit: None,
            stalled: None,
        }
    }

    /// [`Self::new`] counting into `progress`.
    pub(super) fn with_progress(inner: S, progress: Progress) -> Self {
        Self {
            progress,
            ..Self::new(inner)
        }
    }

    pub(super) fn progress(&self) -> Progress {
        self.progress.clone()
    }

    /// Fail a write once the socket has accepted nothing for the limit.
    fn bound(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<std::io::Result<usize>>,
    ) -> Poll<std::io::Result<usize>> {
        self.progress.add(&written);
        let limit = self
            .limit
            .filter(|_| !self.progress.2.load(Ordering::Relaxed));
        let (Some(limit), true) = (limit, written.is_pending()) else {
            self.stalled = None;
            return written;
        };
        let timer = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        timer
            .as_mut()
            .poll(cx)
            .map(|()| Err(std::io::ErrorKind::TimedOut.into()))
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ProgressIo<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.inner).poll_read(cx, buf);
        let added = (buf.filled().len() - before) as u64;
        self.progress.4.fetch_add(added, Ordering::Relaxed);
        read
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ProgressIo<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let buf = &buf[..buf.len().min(MAX_SOCKET_WRITE)];
        let written = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.bound(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        // Whole buffers up to the cap; one that is over it goes alone, in part.
        let start = bufs.iter().take_while(|buf| buf.is_empty()).count();
        let bufs = &bufs[start..];
        let mut total = 0;
        let whole = bufs
            .iter()
            .take_while(|buf| {
                total += buf.len();
                total <= MAX_SOCKET_WRITE
            })
            .count();
        if let (0, Some(first)) = (whole, bufs.first()) {
            return self.poll_write(cx, first);
        }
        let written = Pin::new(&mut self.inner).poll_write_vectored(cx, &bufs[..whole]);
        self.bound(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(unix)]
type RawHandle = std::os::fd::RawFd;
#[cfg(windows)]
type RawHandle = std::os::windows::io::RawSocket;

/// The bytes `socket` has accepted and its peer has not acknowledged. A stale
/// descriptor gives a wrong number or `None`, nothing worse.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn unsent(socket: RawHandle) -> Option<u64> {
    let mut held: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one int through the pointer, which is valid.
    let done = unsafe { libc::ioctl(socket, libc::TIOCOUTQ as _, &mut held) };
    (done == 0).then(|| u64::try_from(held).ok()).flatten()
}

#[cfg(target_vendor = "apple")]
fn unsent(socket: RawHandle) -> Option<u64> {
    let mut held: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the value and its size are valid for the call to write.
    let done = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_SOCKET,
            libc::SO_NWRITE,
            std::ptr::addr_of_mut!(held).cast(),
            &mut size,
        )
    };
    (done == 0).then(|| u64::try_from(held).ok()).flatten()
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn unsent(_: RawHandle) -> Option<u64> {
    None
}

/// The longest a closed connection's input is read and discarded, in all. It
/// is inside [`SHUTDOWN_DRAIN`].
const CLOSE_DRAIN: Duration = Duration::from_secs(1);

/// What keeps a socket open after its WebSocket is dropped (RFC 6455
/// §7.1.1). A socket closed with input unread sends a reset, and the peer then
/// discards what it had not read, the Close frame included.
pub(super) struct Linger(Option<std::net::TcpStream>);

impl Linger {
    /// End the output, then discard input until the peer's end of stream or
    /// [`CLOSE_DRAIN`]. Call it with the Close frame sent and the WebSocket
    /// dropped.
    pub(super) async fn finish(self) {
        let Some(stream) = self.0 else { return };
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let Ok(stream) = TcpStream::from_std(stream) else {
            return;
        };
        let mut discard = [0u8; 4096];
        let _ = tokio::time::timeout(CLOSE_DRAIN, async {
            while stream.readable().await.is_ok() {
                match stream.try_read(&mut discard) {
                    Ok(0) => break,
                    Ok(_) => tokio::task::yield_now().await,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(_) => break,
                }
            }
        })
        .await;
    }
}

/// The stall bound for a `keepalive_interval` deadline.
pub(super) fn send_stall_limit(keepalive_deadline: Option<Duration>) -> Duration {
    keepalive_deadline.map_or(SEND_STALL_WITHOUT_KEEPALIVE, |deadline| {
        deadline.min(Duration::from_secs(MAX_SEND_STALL_SECS))
    })
}

/// Drive `send` while the peer keeps taking bytes. `None` once it has taken
/// no more for `limit`, or [`SHUTDOWN_DRAIN`] after a shutdown.
pub(super) async fn while_progressing<F: Future>(
    send: F,
    progress: &Progress,
    limit: Duration,
    shutdown: &tokio::sync::watch::Receiver<Option<String>>,
) -> Option<F::Output> {
    tokio::pin!(send);
    let sample = (limit / 4).min(Duration::from_millis(250));
    let mut most = progress.taken();
    let mut moved = Instant::now();
    let mut shut_down = None;
    loop {
        tokio::select! {
            biased;
            output = &mut send => return Some(output),
            _ = tokio::time::sleep(sample) => {}
        }
        // Only a new high counts: a write and the query of it can be apart.
        let now = progress.taken();
        if now > most {
            most = now;
            moved = Instant::now();
        }
        if shutdown.borrow().is_some() {
            shut_down.get_or_insert_with(Instant::now);
        }
        if moved.elapsed() >= limit || shut_down.is_some_and(|at| at.elapsed() >= SHUTDOWN_DRAIN) {
            return None;
        }
    }
}

/// A transport whose sends are all bounded. After one stall nothing more is
/// written and the socket is dropped without a closing handshake: the
/// cancelled send may have left half a frame behind.
pub(super) struct Bounded<T> {
    pub(super) inner: T,
    pub(super) progress: Progress,
    pub(super) limit: Duration,
    pub(super) shutdown: tokio::sync::watch::Receiver<Option<String>>,
    pub(super) stalled: bool,
}

fn stalled_error() -> StreamingError {
    StreamingError::ClientDisconnected("viewer stopped reading".to_string())
}

macro_rules! bounded {
    ($self:ident, $send:expr) => {{
        if $self.stalled {
            return Err(stalled_error());
        }
        match while_progressing($send, &$self.progress, $self.limit, &$self.shutdown).await {
            Some(sent) => sent,
            None => {
                $self.stalled = true;
                log::warn!(
                    "[STREAMING] viewer {} stopped reading; dropping it",
                    $self.inner.id()
                );
                Err(stalled_error())
            }
        }
    }};
}

impl<T: WsTransport> Bounded<T> {
    pub(super) fn stalled(&self) -> bool {
        self.stalled
    }

    pub(super) fn id(&self) -> uuid::Uuid {
        self.inner.id()
    }

    pub(super) async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        self.inner.recv().await
    }

    pub(super) fn take_heard(&mut self) -> bool {
        self.inner.take_heard()
    }

    pub(super) fn take_pong(&mut self) -> Option<Vec<u8>> {
        self.inner.take_pong()
    }

    /// The bytes the socket has accepted so far.
    pub(super) fn accepted(&self) -> u64 {
        self.progress.get()
    }

    /// The bytes read from the peer so far.
    pub(super) fn received(&self) -> u64 {
        self.progress.received()
    }

    /// The linger for this connection, or none after a stall, whose socket is
    /// dropped on purpose.
    pub(super) fn linger(&self) -> Option<Linger> {
        (!self.stalled).then(|| self.progress.linger())
    }

    pub(super) async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        bounded!(self, self.inner.send(msg))
    }

    pub(super) async fn send_encoded(&mut self, bytes: Vec<u8>) -> Result<()> {
        bounded!(self, self.inner.send_encoded(bytes))
    }

    pub(super) async fn ping(&mut self, payload: [u8; 8]) -> Result<()> {
        bounded!(self, self.inner.ping(payload))
    }

    pub(super) async fn close(self, code: Option<(u16, &'static str)>) -> Result<()> {
        if self.stalled {
            return Ok(());
        }
        while_progressing(
            self.inner.close(code),
            &self.progress,
            self.limit,
            &self.shutdown,
        )
        .await
        .unwrap_or_else(|| Err(stalled_error()))
    }
}

/// Echo frames must not wait for the previous frame's ACK.
pub(super) fn set_nodelay(stream: &TcpStream) {
    if let Err(e) = stream.set_nodelay(true) {
        crate::debug_error!("STREAMING", "Failed to set TCP_NODELAY: {}", e);
    }
}

/// The HTTP and HTTPS acceptor: each accepted socket counts its writes, and
/// is closed once it has refused them for the given time, unless it was
/// upgraded. On HTTPS it runs before the TLS accept.
#[derive(Debug, Clone, Copy)]
pub(super) struct ProgressAcceptor(pub(super) Duration);

impl<S> axum_server::accept::Accept<TcpStream, S> for ProgressAcceptor {
    type Stream = ProgressIo<TcpStream>;
    type Service =
        axum::middleware::AddExtension<axum::middleware::AddExtension<S, Progress>, Http2Activity>;
    type Future = std::future::Ready<std::io::Result<(Self::Stream, Self::Service)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        use tower::Layer;
        set_nodelay(&stream);
        let mut io = ProgressIo::new(stream);
        io.limit = Some(self.0);
        io.progress.set_socket(&io.inner);
        let service = axum::Extension(io.progress()).layer(service);
        let service = axum::Extension(Http2Activity::default()).layer(service);
        std::future::ready(Ok((io, service)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A refused write fails at the limit, but not on an upgraded connection.
    #[tokio::test(start_paused = true)]
    async fn only_an_unupgraded_socket_is_bounded() {
        let limit = Duration::from_secs(10);
        for upgraded in [false, true] {
            let (_peer, server) = tokio::io::duplex(8);
            let mut server = ProgressIo::new(server);
            server.limit = Some(limit);
            if upgraded {
                server.progress().upgraded();
            }
            let write = server.write_all(&[0; 64]);
            let ended = tokio::time::timeout(limit * 3, write).await;
            assert_eq!(ended.is_ok(), !upgraded);
        }
    }

    /// STREAMCONN-03: the bound is on lack of progress, not on send time.
    #[tokio::test(start_paused = true)]
    async fn a_slow_reader_outlasting_the_limit_survives() {
        let (mut peer, server) = tokio::io::duplex(64);
        let mut server = ProgressIo::new(server);
        let progress = server.progress();
        let (_tx, shutdown) = tokio::sync::watch::channel(None);
        let limit = Duration::from_secs(10);
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            loop {
                tokio::time::sleep(Duration::from_secs(4)).await;
                if peer.read(&mut buf).await.unwrap_or(0) == 0 {
                    break;
                }
            }
        });
        let started = Instant::now();
        let sent =
            while_progressing(server.write_all(&[7u8; 1024]), &progress, limit, &shutdown).await;
        assert!(matches!(sent, Some(Ok(()))), "slow reader was dropped");
        assert!(started.elapsed() > limit * 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_that_stops_is_given_up_at_the_limit() {
        let (_peer, server) = tokio::io::duplex(64);
        let mut server = ProgressIo::new(server);
        let progress = server.progress();
        let (_tx, shutdown) = tokio::sync::watch::channel(None);
        let limit = Duration::from_secs(10);
        let started = Instant::now();
        let sent =
            while_progressing(server.write_all(&[7u8; 1024]), &progress, limit, &shutdown).await;
        assert!(sent.is_none());
        // timing: paused clock.
        assert!(started.elapsed() < limit + Duration::from_secs(1));
    }

    /// A socket that accepts everything at once, as on Windows, still gets a
    /// large send in steps.
    #[tokio::test]
    async fn one_write_hands_the_socket_a_bounded_piece() {
        let data = vec![7u8; 3 * MAX_SOCKET_WRITE];
        let (_peer, server) = tokio::io::duplex(4 * data.len());
        let mut server = ProgressIo::new(server);
        assert_eq!(server.write(&data).await.expect("write"), MAX_SOCKET_WRITE);
        let one = [std::io::IoSlice::new(&data)];
        let sent = server.write_vectored(&one).await.expect("write");
        assert_eq!(sent, MAX_SOCKET_WRITE);
        let after_empty = [std::io::IoSlice::new(&[]), std::io::IoSlice::new(&data)];
        let sent = server.write_vectored(&after_empty).await.expect("write");
        assert!((1..=MAX_SOCKET_WRITE).contains(&sent), "{sent}");
        let half = std::io::IoSlice::new(&data[..MAX_SOCKET_WRITE / 2]);
        let sent = server.write_vectored(&[half; 3]).await.expect("write");
        assert!((1..=MAX_SOCKET_WRITE).contains(&sent), "{sent}");
    }

    /// STREAMCONN-15: both HTTP accept paths turn Nagle off.
    #[tokio::test]
    async fn http_accept_paths_set_nodelay() {
        use axum_server::accept::Accept;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let _client = TcpStream::connect(addr).await.expect("connect");
        let (stream, _) = listener.accept().await.expect("accept");
        let (io, _) = ProgressAcceptor(Duration::from_secs(10))
            .accept(stream, ())
            .await
            .expect("acceptor");
        assert!(io.inner.nodelay().expect("nodelay"));
    }
}
