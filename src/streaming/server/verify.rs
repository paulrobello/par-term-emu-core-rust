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

/// The credentials of an `Authorization` value using `scheme`, whose name is
/// matched without case (RFC 9110 §11.1).
/// Bytes, not text: a key may hold bytes that `HeaderValue::to_str` refuses.
pub(super) fn scheme_value<'a>(authorization: &'a [u8], scheme: &str) -> Option<&'a [u8]> {
    let space = authorization.iter().position(|b| *b == b' ')?;
    let (name, value) = authorization.split_at(space);
    name.eq_ignore_ascii_case(scheme.as_bytes())
        .then(|| value.trim_ascii())
}

/// The user name and password of a `Basic` authorization value.
pub(super) fn basic_credentials(authorization: &[u8]) -> Option<(String, String)> {
    let encoded = scheme_value(authorization, "Basic")?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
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

/// cap: Bytes of a request head read ahead of the WebSocket handshake.
/// Most bytes read ahead of the WebSocket handshake; tungstenite's own limit.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// cap: Reads that request head may arrive in.
/// Most reads that head may arrive in; tungstenite's own limit.
const MAX_HEAD_READS: usize = 512;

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
    /// credentials. `None` only when the stored password is not a hash. A
    /// head with nothing to verify is `Some(false)`, so the handshake callback
    /// never hashes on a runtime worker; so is one `settled` without the
    /// password, which the callback decides by itself.
    ///
    /// `limit` bounds the peer's side only. The wait for a hash slot and the
    /// hash are the server's time, and a valid login must not fail on them.
    pub(super) async fn preverify(
        &mut self,
        config: Option<&HttpBasicAuthConfig>,
        allow_legacy: bool,
        limit: Duration,
        settled: impl Fn(&WsHandshakeRequest) -> bool,
    ) -> std::result::Result<Option<bool>, tokio::time::error::Elapsed> {
        let Some(config) = config.filter(|c| matches!(c.password, PasswordConfig::Hash(_))) else {
            return Ok(None);
        };
        let login = tokio::time::timeout(limit, self.read_credentials(settled)).await?;
        Ok(Some(match login {
            Some((username, password)) => {
                verify_basic(config, username, password, allow_legacy).await
            }
            None => false,
        }))
    }

    /// Read up to the end of the request head, keeping every byte.
    async fn read_credentials(
        &mut self,
        settled: impl Fn(&WsHandshakeRequest) -> bool,
    ) -> Option<(String, String)> {
        use tokio_tungstenite::tungstenite::handshake::machine::TryParse;
        let mut chunk = [0u8; 4096];
        for _ in 0..MAX_HEAD_READS {
            // A failed read recurs in the handshake, which reports it.
            let read = self.inner.read(&mut chunk).await.ok()?;
            if read == 0 || self.head.len() + read > MAX_HEAD_BYTES {
                self.head.extend_from_slice(&chunk[..read]);
                return None;
            }
            let from = self.head.len().saturating_sub(3);
            self.head.extend_from_slice(&chunk[..read]);
            // Parse only once a blank line is in, not on every read.
            let new = &self.head[from..];
            if !new.windows(2).any(|w| w == b"\n\n") && !new.windows(3).any(|w| w == b"\n\r\n") {
                continue;
            }
            if let Some((_, request)) = WsHandshakeRequest::try_parse(&self.head).ok()? {
                if settled(&request) {
                    return None;
                }
                let authorization = request.headers().get("Authorization")?;
                return basic_credentials(authorization.as_bytes());
            }
        }
        None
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// STREAMCONN-09: with a hashed password the handshake callback must
    /// always get a verdict, or it hashes on a runtime worker itself.
    #[tokio::test]
    async fn every_request_head_gets_a_verdict() {
        let hash = bcrypt::hash("pass", 4).expect("hash");
        let config = HttpBasicAuthConfig::with_hash("user".into(), hash);
        let login = "GET /ws HTTP/1.1\r\nAuthorization: Basic dXNlcjpwYXNz\r\n\r\n";
        for (head, expected) in [
            (login.to_string(), true),
            // The parser skips leading blank lines.
            (format!("\r\n\r\n{login}"), true),
            ("GET /ws HTTP/1.1\r\n\r\n".to_string(), false),
            ("garbage\r\n\r\n".to_string(), false),
        ] {
            let (mut peer, server) = tokio::io::duplex(8192);
            peer.write_all(head.as_bytes()).await.expect("send");
            drop(peer);
            let verdict = Prefixed::new(server)
                .preverify(Some(&config), false, Duration::from_secs(5), |_| false)
                .await;
            assert_eq!(verdict, Ok(Some(expected)), "{head:?}");
        }
    }
}
