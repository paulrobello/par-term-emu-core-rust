//! What counts as a sign of life: any byte a viewer sends, not only a whole
//! frame, since no pong may go inside an unfinished one.

use super::*;
use crate::streaming::proto::encode_client_message;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::WebSocketStream;

/// The clock is paused: these are simulated seconds.
#[tokio::test(start_paused = true)]
async fn a_frame_arriving_slowly_keeps_its_viewer_and_silence_does_not() {
    let server = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            keepalive_interval: 1,
            ..Default::default()
        },
    ));
    let session = server.sessions.get("default").expect("default session");

    let (phone_io, connection_io) = tokio::io::duplex(1 << 20);
    let connection_io = stall::ProgressIo::new(connection_io);
    let progress = connection_io.progress();
    let connection = WebSocketStream::from_raw_socket(connection_io, Role::Server, None).await;
    let serving = Arc::clone(&server);
    let params = ConnectionParams::from_uri_query(Some("session=default"));
    let task = tokio::spawn(async move {
        assert!(serving.try_add_client());
        let guard = GlobalClientGuard { server: &serving };
        serving
            .handle_ws_connection(connection, &params, guard, progress, "test", None)
            .await
    });
    let (mut from_server, mut to_server) = tokio::io::split(phone_io);
    let drain = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while from_server.read(&mut buf).await.unwrap_or(0) > 0 {}
    });

    // One masked binary frame, its mask all zero.
    let payload = encode_client_message(&ClientMessage::ping()).expect("encodes");
    let mut frame = vec![0x82, 0x80 | payload.len() as u8, 0, 0, 0, 0];
    frame.extend_from_slice(&payload);
    // The deadline is 10 s; the frame takes well over twice that.
    assert!(frame.len() * 5 > 30, "{}", frame.len());
    for byte in frame {
        to_server.write_all(&[byte]).await.expect("viewer is open");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!task.is_finished(), "closed while its bytes arrived");
    }
    assert_eq!(session.client_count(), 1);

    tokio::time::timeout(Duration::from_secs(120), task)
        .await
        .expect("a silent viewer is closed")
        .expect("serving task")
        .expect("websocket session serves");
    assert_eq!(session.client_count(), 0);
    drain.abort();
}
