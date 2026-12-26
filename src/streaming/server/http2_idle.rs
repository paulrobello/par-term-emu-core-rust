//! The bound on an HTTP/2 connection with no request in flight. HTTP/1 has
//! `header_read_timeout` for the same thing; hyper has no such timer for
//! HTTP/2, and its PING keepalive only drops a peer that stops answering.

use super::stall::Progress;
use super::{Duration, WS_HANDSHAKE_TIMEOUT};
use axum::extract::Request;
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
pub(super) async fn track(request: Request, next: Next) -> Response {
    let extensions = request.extensions();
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
        return next.run(request).await;
    };
    let in_flight = InFlight::new(activity.clone());
    if !activity.0.watched.swap(true, Ordering::Relaxed) {
        let count = activity.0.in_flight.subscribe();
        tokio::spawn(close_when_idle(count, progress, shutdown));
    }
    let response = next.run(request).await;
    response.map(|body| {
        axum::body::Body::from_stream(body.into_data_stream().map(move |chunk| {
            let _held = &in_flight;
            chunk
        }))
    })
}

/// Ends with the connection, which holds the only sender of `count`.
async fn close_when_idle(
    mut count: watch::Receiver<usize>,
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
            Err(_) => break,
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
        if progress.get() == written && *count.borrow() == 0 {
            break;
        }
        written = progress.get();
    }
    shutdown.shutdown();
}
