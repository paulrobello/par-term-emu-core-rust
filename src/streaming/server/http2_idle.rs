//! The bounds on an HTTP/2 connection with no request in flight, and on one
//! whose response the client stops taking. HTTP/1 has `header_read_timeout`
//! for the first; hyper has no such timer for HTTP/2, and its PING keepalive
//! only drops a peer that stops answering.

use super::stall::Progress;
use super::{Duration, WS_HANDSHAKE_TIMEOUT};
use axum::body::Bytes;
use axum::body::HttpBody as _;
use axum::extract::Request;
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use axum_server::ConnectionShutdown;
use futures_util::StreamExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long a graceful close may go without a write before the connection is
/// dropped: a peer that never acknowledges the GOAWAY would hold it open.
const GOAWAY_GRACE: Duration = Duration::from_secs(2);
/// The longest a graceful close may take while it is still writing.
const GOAWAY_LIMIT: Duration = Duration::from_secs(60);

/// Bytes of a response body handed to HTTP/2 at a time. Each piece taken
/// is the response's progress.
const BODY_PIECE: usize = 16 * 1024;

/// One connection's requests in flight, added to each of its requests.
#[derive(Debug, Clone)]
pub(super) struct Http2Activity(Arc<Inner>);

#[derive(Debug)]
struct Inner {
    in_flight: watch::Sender<usize>,
    watched: AtomicBool,
}

impl Default for Http2Activity {
    fn default() -> Self {
        Self(Arc::new(Inner {
            in_flight: watch::Sender::new(0),
            watched: AtomicBool::new(false),
        }))
    }
}

/// Counts one request until its response body is dropped.
struct InFlight(Http2Activity);

impl InFlight {
    fn new(activity: Http2Activity) -> Self {
        activity.0.in_flight.send_modify(|count| *count += 1);
        Self(activity)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0 .0.in_flight.send_modify(|count| *count -= 1);
    }
}

/// The router layer. Other protocol versions, and requests that did not come
/// through the server's acceptor, pass untouched.
///
/// A response no piece of which is taken for `stall` ends its connection. The
/// socket's byte count cannot say this: a client's PINGs are answered on it.
/// The time starts once the handler has answered, and every body is complete
/// by then.
///
/// As the outermost layer it also takes the content off every answer to HEAD:
/// axum does that for method routes only, and HTTP/2 forbids the DATA. The
/// length axum would name is put in first: it measures the body it gets from
/// here.
pub(super) async fn track(stall: Duration, request: Request, next: Next) -> Response {
    let head = request.method() == axum::http::Method::HEAD;
    let without_content = |response: Response| match head {
        true => {
            let (mut parts, body) = response.into_parts();
            if let Some(length) = body.size_hint().exact() {
                parts
                    .headers
                    .entry(header::CONTENT_LENGTH)
                    .or_insert_with(|| length.into());
            }
            Response::from_parts(parts, axum::body::Body::empty())
        }
        false => response,
    };
    let extensions = request.extensions();
    let socket = extensions.get::<Progress>().cloned();
    let connection = (request.version() == axum::http::Version::HTTP_2)
        .then(|| {
            Some((
                extensions.get::<Http2Activity>()?.clone(),
                extensions.get::<Progress>()?.clone(),
                extensions.get::<ConnectionShutdown>()?.clone(),
            ))
        })
        .flatten();
    let Some((activity, progress, shutdown)) = connection else {
        let response = next.run(request).await;
        if response.status() == axum::http::StatusCode::SWITCHING_PROTOCOLS {
            socket.iter().for_each(Progress::upgraded);
        }
        return without_content(response);
    };
    let in_flight = InFlight::new(activity.clone());
    if !activity.0.watched.swap(true, Ordering::Relaxed) {
        let count = activity.0.in_flight.subscribe();
        tokio::spawn(close_when_idle(count, stall, progress, shutdown.clone()));
    }
    let response = without_content(next.run(request).await);
    response.map(|body| {
        let (taken, watched) = watch::channel(());
        tokio::spawn(close_when_stalled(watched, stall, shutdown));
        let pieces = body.into_data_stream().flat_map(|chunk| {
            let (mut rest, failed) = match chunk {
                Ok(bytes) => (bytes, None),
                Err(error) => (Bytes::new(), Some(error)),
            };
            // The last byte goes alone: HTTP/2 takes it only once the
            // client's window covers what went before, so the request stays
            // in flight while the end of its response waits for window.
            let pieces = std::iter::from_fn(move || {
                let most = rest.len().saturating_sub(1).clamp(1, BODY_PIECE);
                (!rest.is_empty()).then(|| Ok(rest.split_to(most)))
            });
            futures_util::stream::iter(pieces.chain(failed.map(Err)))
        });
        axum::body::Body::from_stream(pieces.map(move |piece| {
            let _held = &in_flight;
            taken.send_replace(());
            piece
        }))
    })
}

/// Ends with the response body, which holds the sender of `taken`.
async fn close_when_stalled(
    mut taken: watch::Receiver<()>,
    stall: Duration,
    shutdown: ConnectionShutdown,
) {
    loop {
        match tokio::time::timeout(stall, taken.changed()).await {
            Ok(Ok(())) => continue,
            Ok(Err(_)) => return,
            Err(_) => return shutdown.shutdown(),
        }
    }
}

/// Ends with the connection, which holds the only sender of `count`.
///
/// HTTP/2 can still hold the end of a response whose body is gone, so a socket
/// that refuses writes is not idle until it has accepted nothing for `stall`.
async fn close_when_idle(
    mut count: watch::Receiver<usize>,
    stall: Duration,
    progress: Progress,
    shutdown: ConnectionShutdown,
) {
    loop {
        if count.wait_for(|&n| n == 0).await.is_err() {
            return;
        }
        match tokio::time::timeout(WS_HANDSHAKE_TIMEOUT, count.changed()).await {
            Ok(Ok(())) => continue,
            Ok(Err(_)) => return,
            Err(_) if !progress.blocked() => break,
            Err(_) => {}
        }
        let (mut written, mut moved) = (progress.get(), Instant::now());
        while progress.blocked() && *count.borrow() == 0 {
            if moved.elapsed() >= stall {
                return shutdown.shutdown();
            }
            // The connection, and with it the sender, may end meanwhile.
            if count.has_changed().is_err() {
                return;
            }
            tokio::time::sleep(GOAWAY_GRACE).await;
            if progress.get() != written {
                (written, moved) = (progress.get(), Instant::now());
            }
        }
    }
    shutdown.graceful_shutdown();
    let closing = Instant::now();
    let mut written = progress.get();
    while closing.elapsed() < GOAWAY_LIMIT {
        // The sender going away is the connection ending.
        let waited = tokio::time::timeout(GOAWAY_GRACE, count.wait_for(|_| false))
            .await
            .map(drop);
        if waited.is_ok() {
            return;
        }
        // A request that crossed the GOAWAY is left to finish.
        if progress.get() == written && !progress.blocked() && *count.borrow() == 0 {
            break;
        }
        written = progress.get();
    }
    shutdown.shutdown();
}
