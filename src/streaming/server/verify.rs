//! Password verification kept off the runtime workers. A password hash is
//! deliberately expensive and runs for unauthenticated requests, so it goes
//! to the blocking pool, a bounded number at a time.

use super::*;
use crate::streaming::PasswordConfig;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

/// Half the cores stay free for serving viewers.
static HASH_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    Arc::new(tokio::sync::Semaphore::new((cores / 2).max(1)))
});

/// The user name and password of a `Basic` authorization value.
pub(super) fn basic_credentials(authorization: &str) -> Option<(String, String)> {
    let encoded = authorization.strip_prefix("Basic ")?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded.trim()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (username, password) = text.split_once(':')?;
    Some((username.to_string(), password.to_string()))
}

/// [`HttpBasicAuthConfig::verify_with_policy`], off the runtime when the
/// stored password is a hash.
pub(super) async fn verify_basic(
    config: &HttpBasicAuthConfig,
    username: String,
    password: String,
    allow_legacy: bool,
) -> bool {
    if matches!(config.password, PasswordConfig::ClearText(_)) {
        return config.verify_with_policy(&username, &password, allow_legacy);
    }
    let Ok(slot) = Arc::clone(&HASH_SLOTS).acquire_owned().await else {
        return false;
    };
    let config = config.clone();
    tokio::task::spawn_blocking(move || {
        // Held by the hash itself: a caller that goes away must not free
        // the slot while its hash still runs.
        let _slot = slot;
        config.verify_with_policy(&username, &password, allow_legacy)
    })
    .await
    .unwrap_or(false)
}

/// Most bytes read ahead of the WebSocket handshake; tungstenite's own limit.
const MAX_HEAD_BYTES: usize = 64 * 1024;

/// A stream that hands out bytes already read from it, then reads on.
pub(super) struct Prefixed<S> {
    head: Vec<u8>,
    used: usize,
    inner: S,
}

impl<S: AsyncRead + Unpin> Prefixed<S> {
    pub(super) fn new(inner: S) -> Self {
        Self {
            head: Vec::new(),
            used: 0,
            inner,
        }
    }

    /// Read the request head ahead of the handshake and verify its Basic
    /// credentials. `None` when there is nothing to hash; the handshake then
    /// judges the request by itself.
    pub(super) async fn preverify(
        &mut self,
        config: Option<&HttpBasicAuthConfig>,
        allow_legacy: bool,
    ) -> Option<bool> {
        use tokio_tungstenite::tungstenite::handshake::machine::TryParse;
        let config = config.filter(|c| matches!(c.password, PasswordConfig::Hash(_)))?;
        let mut chunk = [0u8; 4096];
        loop {
            // A failed read recurs in the handshake, which reports it.
            let read = self.inner.read(&mut chunk).await.ok()?;
            if read == 0 {
                return None;
            }
            let from = self.head.len().saturating_sub(3);
            self.head.extend_from_slice(&chunk[..read]);
            // Parse only once the blank line is in, not on every read.
            let new = &self.head[from..];
            if new.windows(2).any(|w| w == b"\n\n") || new.windows(3).any(|w| w == b"\n\r\n") {
                break;
            }
            if self.head.len() >= MAX_HEAD_BYTES {
                return None;
            }
        }
        let (_, request) = WsHandshakeRequest::try_parse(&self.head).ok()??;
        let authorization = request.headers().get("Authorization")?.to_str().ok()?;
        let (username, password) = basic_credentials(authorization)?;
        Some(verify_basic(config, username, password, allow_legacy).await)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = &mut *self;
        if this.used < this.head.len() {
            let take = buf.remaining().min(this.head.len() - this.used);
            buf.put_slice(&this.head[this.used..this.used + take]);
            this.used += take;
            if this.used == this.head.len() {
                this.head = Vec::new();
                this.used = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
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
