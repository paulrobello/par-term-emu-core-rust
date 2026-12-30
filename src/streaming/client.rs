//! WebSocket client connection handling

use crate::streaming::error::{Result, StreamingError};
use crate::streaming::proto::{decode_client_message, encode_server_message};
use crate::streaming::protocol::{ClientMessage, ServerMessage};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use uuid::Uuid;

/// The wire bytes of one server message, with the encode time recorded.
pub(crate) fn encode_frame(msg: &ServerMessage) -> Result<Vec<u8>> {
    let encode_started = std::time::Instant::now();
    let data = encode_server_message(msg)?;
    crate::streaming::metrics::Metrics::global()
        .record_encode_latency_ms(encode_started.elapsed().as_secs_f64() * 1000.0);
    Ok(data)
}

/// Represents a connected WebSocket client.
///
/// Generic over the underlying transport stream `S` so the same client
/// abstraction serves both plain TCP (`Client<TcpStream>`) and TLS
/// (`Client<tokio_rustls::server::TlsStream<TcpStream>>`) WebSocket
/// connections. All protobuf encode/decode and ping/pong handling lives here.
pub struct Client<S> {
    /// Unique client identifier
    id: Uuid,
    /// WebSocket stream
    ws: WebSocketStream<S>,
    /// Whether this client is read-only (cannot send input)
    read_only: bool,
    /// A frame of any kind arrived since [`Self::take_heard`] last asked
    heard: bool,
    /// The newest pong's payload, until [`Self::take_pong`] asks for it
    pong: Option<Vec<u8>>,
}

impl<S> Client<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// Create a new client from a WebSocket stream
    pub fn new(ws: WebSocketStream<S>, read_only: bool) -> Self {
        Self {
            id: Uuid::new_v4(),
            ws,
            read_only,
            heard: false,
            pong: None,
        }
    }

    /// Get the client's unique ID
    pub fn id(&self) -> Uuid {
        self.id
    }

    /// Check if this client is read-only
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Whether any frame, pongs included, arrived since the last call.
    pub(crate) fn take_heard(&mut self) -> bool {
        std::mem::take(&mut self.heard)
    }

    /// The payload of the newest pong since the last call.
    pub(crate) fn take_pong(&mut self) -> Option<Vec<u8>> {
        self.pong.take()
    }

    /// Send a message to this client using binary protobuf encoding
    pub async fn send(&mut self, msg: ServerMessage) -> Result<()> {
        let data = encode_frame(&msg)?;
        self.send_encoded(data).await
    }

    /// Send a message [`encode_frame`] has already encoded.
    pub(crate) async fn send_encoded(&mut self, data: Vec<u8>) -> Result<()> {
        self.ws
            .send(Message::Binary(data.into()))
            .await
            .map_err(|e| StreamingError::WebSocketError(e.to_string()))?;
        Ok(())
    }

    /// Receive the next message from the client using binary protobuf decoding
    ///
    /// Returns `Ok(None)` if the client has disconnected gracefully
    pub async fn recv(&mut self) -> Result<Option<ClientMessage>> {
        loop {
            let frame = self.ws.next().await;
            self.heard = true;
            match frame {
                Some(Ok(Message::Binary(data))) => {
                    match decode_client_message(&data) {
                        Ok(msg) => return Ok(Some(msg)),
                        Err(e) if e.to_string().contains("Empty client message") => {
                            // ST-019: a ClientMessage that decodes cleanly
                            // but names no known member is valid protobuf
                            // (unknown fields are skipped) and must not
                            // tear down the connection — a newer client
                            // talking to this server degrades, not breaks.
                            crate::debug_log!(
                                "STREAMING",
                                "skipping a client message with no known member"
                            );
                        }
                        Err(e) => return Err(e),
                    }
                }
                Some(Ok(Message::Close(_))) => {
                    return Ok(None); // Graceful close
                }
                Some(Ok(Message::Ping(data))) => {
                    // Automatically respond to ping
                    self.ws
                        .send(Message::Pong(data))
                        .await
                        .map_err(|e| StreamingError::WebSocketError(e.to_string()))?;
                    // Continue loop to get next message
                }
                Some(Ok(Message::Pong(data))) => {
                    self.pong = Some(data.to_vec());
                }
                Some(Ok(Message::Text(_))) => {
                    // Text messages are not supported in the binary protocol;
                    // log and skip so a client's control text frame does not
                    // tear down the session (same behavior as AxumTransport).
                    crate::debug_error!(
                        "STREAMING",
                        "Text messages not supported, use binary protocol"
                    );
                }
                Some(Ok(Message::Frame(_))) => {
                    // Raw frames shouldn't happen in high-level API, continue loop
                }
                Some(Err(e)) => return Err(StreamingError::WebSocketError(e.to_string())),
                None => return Ok(None), // Connection closed
            }
        }
    }

    /// Close the connection to this client
    ///
    /// Two paths, because tokio-tungstenite's `close()` is just
    /// `send(Message::Close)`:
    ///
    /// * Server-initiated (peer still active): the send queues our Close frame
    ///   and flushes it — the normal closing handshake.
    /// * Peer-initiated (we already read their Close frame): tungstenite
    ///   auto-queued our reply when it decoded theirs, and any further send is
    ///   rejected as a send-after-close. The reply reaches the wire only via
    ///   `flush()`, which has no state check — so on send failure we flush.
    ///
    /// Without this, dropping the stream sends a bare TCP FIN and well-behaved
    /// clients report abnormal closure (1006) instead of completing the
    /// handshake (1005).
    pub async fn close(mut self, code: Option<(u16, &'static str)>) -> Result<()> {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        let frame = code
            .map(|(c, r)| {
                Message::Close(Some(tokio_tungstenite::tungstenite::protocol::CloseFrame {
                    code: CloseCode::Iana(c),
                    reason: r.into(),
                }))
            })
            .unwrap_or(Message::Close(None));
        if self.ws.send(frame).await.is_err() {
            self.ws
                .flush()
                .await
                .map_err(|e| StreamingError::WebSocketError(e.to_string()))?;
        }
        Ok(())
    }

    /// Send a ping to the client
    pub async fn ping(&mut self) -> Result<()> {
        self.ping_with(Vec::new()).await
    }

    /// [`Self::ping`] with a payload, which the peer's pong echoes.
    pub(crate) async fn ping_with(&mut self, payload: Vec<u8>) -> Result<()> {
        self.ws
            .send(Message::Ping(payload.into()))
            .await
            .map_err(|e| StreamingError::WebSocketError(e.to_string()))?;
        Ok(())
    }
}

impl<S> std::fmt::Debug for Client<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("id", &self.id)
            .field("read_only", &self.read_only)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression (pardeck, 2026-10-24): a ws client that sends one control
    /// TEXT frame on connect must not have its session torn down. The axum
    /// path (`AxumTransport::recv`) logs and skips text frames; this
    /// tungstenite path used to return `InvalidMessage`, which the
    /// ws_session loop treats as fatal.
    #[tokio::test]
    async fn recv_skips_text_frames_instead_of_closing_session() {
        use tokio_tungstenite::tungstenite::protocol::Role;

        let (peer_io, server_io) = tokio::io::duplex(4096);
        let mut peer = WebSocketStream::from_raw_socket(peer_io, Role::Client, None).await;
        let mut client = Client::new(
            WebSocketStream::from_raw_socket(server_io, Role::Server, None).await,
            false,
        );

        peer.send(Message::Text("probe".into())).await.unwrap();
        peer.send(Message::Close(None)).await.unwrap();

        // Text is skipped, then the graceful close is reported as Ok(None).
        assert!(matches!(client.recv().await, Ok(None)));
    }

    #[test]
    fn test_client_id_uniqueness() {
        // We can't easily test WebSocket functionality without a real connection,
        // but we can test that IDs are unique
        let ids: Vec<Uuid> = (0..100).map(|_| Uuid::new_v4()).collect();
        let unique_ids: std::collections::HashSet<_> = ids.iter().collect();
        assert_eq!(ids.len(), unique_ids.len());
    }
}
