//! The bound on sends to a viewer: a send that makes no progress on the
//! socket ends the connection. A viewer that is slow but still reading keeps
//! resetting it.

use super::*;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Instant;

/// cap: Seconds a send to a viewer may go without the socket accepting a byte.
/// Longest a send may go without the socket accepting a byte. The keepalive
/// deadline is used when it is shorter.
const MAX_SEND_STALL_SECS: u64 = 60;
/// The bound when keepalive is disabled.
const SEND_STALL_WITHOUT_KEEPALIVE: Duration = Duration::from_secs(30);
/// How long a shut down server still waits for queued frames to leave.
const SHUTDOWN_DRAIN: Duration = Duration::from_secs(2);

/// cap: Bytes handed to a viewer's socket in one write.
/// Windows accepts a write of any size at once, however slowly the peer reads,
/// so one large frame would show no progress until the peer had drained it.
const MAX_SOCKET_WRITE: usize = 64 * 1024;

/// Bytes a connection's socket has accepted so far.
#[derive(Debug, Clone, Default)]
pub(super) struct Progress(Arc<AtomicU64>);

impl Progress {
    fn get(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn add(&self, written: &Poll<std::io::Result<usize>>) {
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
}

impl<S> ProgressIo<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            inner,
            progress: Progress::default(),
        }
    }

    pub(super) fn progress(&self) -> Progress {
        self.progress.clone()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for ProgressIo<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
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
        self.progress.add(&written);
        written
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
        self.progress.add(&written);
        written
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

/// The stall bound for a `keepalive_interval` deadline.
pub(super) fn send_stall_limit(keepalive_deadline: Option<Duration>) -> Duration {
    keepalive_deadline.map_or(SEND_STALL_WITHOUT_KEEPALIVE, |deadline| {
        deadline.min(Duration::from_secs(MAX_SEND_STALL_SECS))
    })
}

/// Drive `send` while the socket keeps accepting bytes. `None` once it has
/// accepted none for `limit`, or [`SHUTDOWN_DRAIN`] after a shutdown.
pub(super) async fn while_progressing<F: Future>(
    send: F,
    progress: &Progress,
    limit: Duration,
    shutdown: &tokio::sync::watch::Receiver<Option<String>>,
) -> Option<F::Output> {
    tokio::pin!(send);
    let sample = (limit / 4).min(Duration::from_millis(250));
    let mut seen = progress.get();
    let mut moved = Instant::now();
    let mut shut_down = None;
    loop {
        tokio::select! {
            biased;
            output = &mut send => return Some(output),
            _ = tokio::time::sleep(sample) => {}
        }
        let now = progress.get();
        if now != seen {
            seen = now;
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

    pub(super) async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        bounded!(self, self.inner.send(msg))
    }

    pub(super) async fn ping(&mut self) -> Result<()> {
        bounded!(self, self.inner.ping())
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

/// The HTTP listener: each accepted socket counts its writes.
pub(super) struct ProgressListener(pub(super) TcpListener);

impl axum::serve::Listener for ProgressListener {
    type Io = ProgressIo<TcpStream>;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = axum::serve::Listener::accept(&mut self.0).await;
        set_nodelay(&stream);
        (ProgressIo::new(stream), addr)
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

/// What the plain HTTP listener knows about a connection.
#[derive(Debug, Clone)]
pub(super) struct PeerInfo {
    addr: std::net::SocketAddr,
    progress: Progress,
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, ProgressListener>>
    for PeerInfo
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, ProgressListener>) -> Self {
        Self {
            addr: *stream.remote_addr(),
            progress: stream.io().progress(),
        }
    }
}

/// Split [`PeerInfo`] into the two request extensions the handlers read.
pub(super) async fn peer_info_middleware(
    mut req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::extract::ConnectInfo;
    if let Some(ConnectInfo(peer)) = req.extensions().get::<ConnectInfo<PeerInfo>>().cloned() {
        req.extensions_mut().insert(ConnectInfo(peer.addr));
        req.extensions_mut().insert(peer.progress);
    }
    next.run(req).await
}

/// The HTTPS counterpart of [`ProgressListener`], run before the TLS accept.
#[derive(Debug, Clone, Copy)]
pub(super) struct ProgressAcceptor;

impl<S> axum_server::accept::Accept<TcpStream, S> for ProgressAcceptor {
    type Stream = ProgressIo<TcpStream>;
    type Service = axum::middleware::AddExtension<S, Progress>;
    type Future = std::future::Ready<std::io::Result<(Self::Stream, Self::Service)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        use tower::Layer;
        set_nodelay(&stream);
        let io = ProgressIo::new(stream);
        let service = axum::Extension(io.progress()).layer(service);
        std::future::ready(Ok((io, service)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
        use axum::serve::Listener;
        use axum_server::accept::Accept;
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        let mut plain = ProgressListener(listener);
        let _client = TcpStream::connect(addr).await.expect("connect");
        let (io, _) = plain.accept().await;
        assert!(io.inner.nodelay().expect("nodelay"), "plain HTTP");

        let _client = TcpStream::connect(addr).await.expect("connect");
        let (stream, _) = plain.0.accept().await.expect("accept");
        let (io, _) = ProgressAcceptor.accept(stream, ()).await.expect("acceptor");
        assert!(io.inner.nodelay().expect("nodelay"), "HTTPS");
    }
}
