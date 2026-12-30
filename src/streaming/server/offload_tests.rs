//! A whole-history reply is built off the runtime: a viewer that asks for one
//! does not occupy a worker that other viewers need.

use super::*;
use crate::streaming::proto::{decode_server_message, encode_client_message};
use futures_util::{SinkExt, StreamExt};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::io::DuplexStream;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

/// Only ends a hung test.
const CEILING: Duration = Duration::from_secs(90);

async fn next_message(phone: &mut WebSocketStream<DuplexStream>) -> ServerMessage {
    match tokio::time::timeout(CEILING, phone.next())
        .await
        .expect("a frame")
    {
        Some(Ok(Message::Binary(bytes))) => decode_server_message(&bytes).expect("decodes"),
        other => panic!("unexpected frame: {other:?}"),
    }
}

/// Run `ask` while another thread holds the terminal, so that building its
/// reply blocks whichever thread does it. The runtime has one thread: this
/// task runs on only if that is not the one.
async fn runtime_stays_free_during(
    ask: Option<ClientMessage>,
    wanted: impl Fn(&ServerMessage) -> bool,
) {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::with_config(
        Arc::clone(&terminal),
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            keepalive_interval: 0,
            ..Default::default()
        },
    ));
    let session = server.sessions.get("default").expect("default session");

    let (phone_io, connection_io) = tokio::io::duplex(1 << 20);
    let mut phone = WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await;
    let connection = WebSocketStream::from_raw_socket(connection_io, Role::Server, None).await;
    let serving = Arc::clone(&server);
    let params = ConnectionParams::from_uri_query(Some("session=default"));
    let task = tokio::spawn(async move { serving.handle_test_ws(connection, &params).await });
    while !matches!(
        next_message(&mut phone).await,
        ServerMessage::ViewerPresence { .. }
    ) {}

    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held_tx, held) = std::sync::mpsc::channel::<()>();
    let gave_up = Arc::new(AtomicBool::new(false));
    let holder = {
        let terminal = Arc::clone(&terminal);
        let gave_up = Arc::clone(&gave_up);
        std::thread::spawn(move || {
            let guard = terminal.write();
            held_tx.send(()).expect("test waits");
            gave_up.store(released.recv_timeout(CEILING).is_err(), Ordering::SeqCst);
            drop(guard);
        })
    };
    held.recv_timeout(CEILING).expect("terminal held");

    match ask {
        Some(msg) => {
            let bytes = encode_client_message(&msg).expect("encodes");
            phone
                .send(Message::Binary(bytes.into()))
                .await
                .expect("request leaves");
        }
        // Overrun the viewer's receiver: a lag resync.
        None => {
            for _ in 0..20_000 {
                session.broadcast(ServerMessage::bell());
            }
        }
    }
    // The server task is ready, so it runs ahead of this one.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let _ = release.send(());
    holder.join().expect("holder");
    assert!(
        !gave_up.load(Ordering::SeqCst),
        "the reply was built on the runtime thread"
    );

    while !wanted(&next_message(&mut phone).await) {}
    drop(phone);
    let _ = tokio::time::timeout(CEILING, task).await.expect("ends");
}

#[tokio::test]
async fn a_refresh_is_built_off_the_runtime() {
    runtime_stays_free_during(Some(ClientMessage::request_refresh()), |msg| {
        matches!(msg, ServerMessage::Refresh { .. })
    })
    .await;
}

#[tokio::test]
async fn a_snapshot_is_built_off_the_runtime() {
    runtime_stays_free_during(
        Some(ClientMessage::snapshot_request("full".to_string(), None)),
        |msg| matches!(msg, ServerMessage::SemanticSnapshot { .. }),
    )
    .await;
}

#[tokio::test]
async fn a_lag_resync_is_built_off_the_runtime() {
    runtime_stays_free_during(None, |msg| matches!(msg, ServerMessage::Output { .. })).await;
}

#[tokio::test]
async fn a_join_is_built_off_the_runtime() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::with_config(
        Arc::clone(&terminal),
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            keepalive_interval: 0,
            ..Default::default()
        },
    ));
    let session = server.sessions.get("default").expect("default session");

    let (release, released) = std::sync::mpsc::channel::<()>();
    let (held_tx, held) = std::sync::mpsc::channel::<()>();
    let gave_up = Arc::new(AtomicBool::new(false));
    let holder = {
        let terminal = Arc::clone(&terminal);
        let gave_up = Arc::clone(&gave_up);
        std::thread::spawn(move || {
            let guard = terminal.write();
            held_tx.send(()).expect("test waits");
            gave_up.store(released.recv_timeout(CEILING).is_err(), Ordering::SeqCst);
            drop(guard);
        })
    };
    held.recv_timeout(CEILING).expect("terminal held");

    let (phone_io, connection_io) = tokio::io::duplex(1 << 20);
    let mut phone = WebSocketStream::from_raw_socket(phone_io, Role::Client, None).await;
    let connection = WebSocketStream::from_raw_socket(connection_io, Role::Server, None).await;
    let serving = Arc::clone(&server);
    let params = ConnectionParams::from_uri_query(Some("session=default"));
    let task = tokio::spawn(async move { serving.handle_test_ws(connection, &params).await });
    // The join follows the viewer's registration without yielding unless it
    // is built elsewhere.
    tokio::time::timeout(CEILING, async {
        while !matches!(
            session.viewer_presence(),
            ServerMessage::ViewerPresence { viewers, .. } if !viewers.is_empty()
        ) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the connection never registered its viewer");
    let _ = release.send(());
    holder.join().expect("holder");
    assert!(
        !gave_up.load(Ordering::SeqCst),
        "the join was built on the runtime thread"
    );

    assert!(matches!(
        next_message(&mut phone).await,
        ServerMessage::Connected { .. }
    ));
    drop(phone);
    let _ = tokio::time::timeout(CEILING, task).await.expect("ends");
}
