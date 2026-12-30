fn roster_msg() -> ServerMessage {
    ServerMessage::AgentRoster { agents: vec![] }
}

fn delta_msg() -> ServerMessage {
    ServerMessage::AgentStateChanged {
        agent: crate::streaming::protocol::AgentEntry::default(),
        released: false,
    }
}

#[test]
fn should_send_passes_roster_messages_through_any_filter() {
    use crate::streaming::protocol::EventType;
    let only_bell: Option<std::collections::HashSet<EventType>> =
        Some([EventType::Bell].into_iter().collect());
    let empty: Option<std::collections::HashSet<EventType>> =
        Some(std::collections::HashSet::new());
    for subs in [&only_bell, &empty, &None] {
        assert!(should_send(&roster_msg(), subs));
        assert!(should_send(&delta_msg(), subs));
    }
    // Control: a filtered event type is still dropped, and delivered when
    // the client subscribes to Bell.
    assert!(should_send(&ServerMessage::Bell, &only_bell));
    assert!(!should_send(&ServerMessage::Bell, &empty));
}

#[tokio::test]
async fn broadcast_all_reaches_every_session() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = StreamingServer::new(terminal, "127.0.0.1:0".to_string());
    let second = Arc::new(StreamSessionState::new(
        "second".to_string(),
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        None,
        false,
    ));
    server
        .sessions
        .insert("second".to_string(), Arc::clone(&second))
        .unwrap();
    let mut rx_default = server
        .sessions
        .get("default")
        .unwrap()
        .broadcast_tx
        .subscribe();
    let mut rx_second = second.broadcast_tx.subscribe();

    server.broadcast_all(delta_msg());

    assert!(matches!(
        rx_default.try_recv(),
        Ok(ServerMessage::AgentStateChanged { .. })
    ));
    assert!(matches!(
        rx_second.try_recv(),
        Ok(ServerMessage::AgentStateChanged { .. })
    ));
}

use super::*;
use crate::streaming::session::OutputChunk;
use crate::terminal::Terminal;

#[tokio::test]
async fn test_output_sender() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = StreamingServer::new(terminal, "127.0.0.1:0".to_string());

    let tx = server.get_output_sender();
    assert!(tx.try_send(OutputChunk::plain("test".to_string())).is_ok());
}

#[tokio::test]
async fn test_streaming_server_creation() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = StreamingServer::new(terminal, "127.0.0.1:0".to_string());
    assert_eq!(server.addr, "127.0.0.1:0");
}

#[tokio::test]
async fn test_connection_params_defaults() {
    let params = ConnectionParams::from_uri_query(None);
    assert_eq!(params.session_id, "default");
    assert!(!params.readonly);
    assert!(params.preset.is_none());
}

#[tokio::test]
async fn test_connection_params_parsing() {
    let params =
        ConnectionParams::from_uri_query(Some("session=my-sess&readonly=true&preset=python"));
    assert_eq!(params.session_id, "my-sess");
    assert!(params.readonly);
    assert_eq!(params.preset, Some("python".to_string()));
}

#[tokio::test]
async fn test_connection_params_partial() {
    let params = ConnectionParams::from_uri_query(Some("readonly=1"));
    assert_eq!(params.session_id, "default");
    assert!(params.readonly);
    assert!(params.preset.is_none());
}

/// SEC-011: a session id that does not match `[A-Za-z0-9_-]{1,64}` is
/// refused. It never reaches the session registry or factory, and never joins
/// the default session instead.
#[tokio::test]
async fn test_connection_params_rejects_invalid_session_id() {
    let spawns = Arc::new(AtomicUsize::new(0));
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig::default(),
        Arc::new(CountingFactory {
            spawns: Arc::clone(&spawns),
        }),
    ));
    let long_id = format!("session={}", "a".repeat(65));
    for query in [
        "session=../x",
        "session=has%20space",
        "session=../etc/passwd",
        "session=a/b",
        "session=..",
        "session=.",
        "session=team.alpha",
        "session=pane-1.5",
        &long_id,
    ] {
        let params = ConnectionParams::from_uri_query(Some(query));
        let Err(error) = server.resolve_session(&params) else {
            panic!("{query:?} was admitted as {:?}", params.session_id);
        };
        assert_eq!(
            super::ws_session::refusal_reason(&error),
            "invalid session id",
            "{query:?}"
        );
        assert!(server.resolve_session_off_runtime(&params).await.is_err());
    }
    assert_eq!(spawns.load(Ordering::Relaxed), 0);
    assert_eq!(server.sessions.session_count(), 0);

    // A missing or empty id still means the default session.
    for query in ["", "session="] {
        let params = ConnectionParams::from_uri_query(Some(query));
        assert_eq!(params.session_id, "default", "{query:?}");
    }

    // Legal ids still pass: dashes, underscores, mixed case, 64 chars.
    let params = ConnectionParams::from_uri_query(Some("session=my-Sess_ion-42"));
    assert_eq!(params.session_id, "my-Sess_ion-42");
    let ok_id = "a".repeat(64);
    let params = ConnectionParams::from_uri_query(Some(&format!("session={}", ok_id)));
    assert_eq!(params.session_id, ok_id);
}

/// Session factory stub that counts spawns (SEC-011 test).
struct CountingFactory {
    spawns: Arc<AtomicUsize>,
}

impl SessionFactory for CountingFactory {
    fn create_session(
        &self,
        _session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        self.spawns.fetch_add(1, Ordering::Relaxed);
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
}

/// SEC-011: the global client slot must be reserved before the session
/// is resolved/created, so a server at max_clients rejects a new
/// connection with a fresh session id without ever invoking the
/// session factory (no PTY spawn for a connection that will be
/// refused anyway).
#[tokio::test]
async fn max_clients_reached_rejects_before_session_spawn() {
    let config = StreamingConfig {
        max_clients: 1,
        ..StreamingConfig::default()
    };
    let spawns = Arc::new(AtomicUsize::new(0));
    let factory = Arc::new(CountingFactory {
        spawns: Arc::clone(&spawns),
    });
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        config,
        factory,
    ));

    // First client takes the only slot.
    assert!(server.try_add_client());
    let _held = GlobalClientGuard { server: &server };

    // A second client with a fresh session id is rejected by the slot
    // reservation — the factory never spawns.
    assert!(!server.try_add_client());
    assert_eq!(spawns.load(Ordering::Relaxed), 0);

    // Positive control: with the slot released, resolving a fresh
    // session id does spawn exactly one session through prepare.
    drop(_held);
    let params = ConnectionParams {
        session_id: "fresh-session".to_string(),
        readonly: false,
        preset: None,
        metadata: false,
    };
    let (_session, _g, _s, _ro) = server
        .prepare_ws_session(&params, GlobalClientGuard { server: &server })
        .await
        .expect("fresh session resolves once a slot is free");
    assert_eq!(spawns.load(Ordering::Relaxed), 1);
}

/// A factory shaped like the par-mux one (card 01a269ca): it registers a
/// session in its own map while its handshake runs, and a second create for
/// the same id answers `SessionExists`. The first create holds until the
/// test releases it, which is after the second dial has already been told
/// the session exists and before the first dial has registered anything.
struct RacingFactory {
    known: Mutex<Vec<String>>,
    release: std::sync::Barrier,
}

impl SessionFactory for RacingFactory {
    fn create_session(
        &self,
        session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        let mut known = self.known.lock();
        if known.iter().any(|id| id == session_id) {
            return Err(StreamingError::SessionExists(session_id.to_string()));
        }
        known.push(session_id.to_string());
        drop(known);
        self.release.wait();
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
}

fn params_for(session_id: &str) -> ConnectionParams {
    ConnectionParams::from_uri_query(Some(&format!("session={session_id}")))
}

/// Two dials to the same new session id at once: the second is told by the
/// factory that the session exists while the first has not registered it
/// yet. It used to answer `SessionNotFound` and the client saw a socket
/// close right after its upgrade; it now waits for the first dial's
/// registration and joins it.
#[tokio::test]
async fn a_second_dial_joins_the_session_the_first_dial_is_still_registering() {
    let factory = Arc::new(RacingFactory {
        known: Mutex::new(Vec::new()),
        release: std::sync::Barrier::new(2),
    });
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        factory.clone(),
    ));

    let first = {
        let server = Arc::clone(&server);
        tokio::task::spawn_blocking(move || server.resolve_session(&params_for("pane-0")))
    };
    // The first dial is inside the factory's handshake now.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = {
        let server = Arc::clone(&server);
        tokio::task::spawn_blocking(move || server.resolve_session(&params_for("pane-0")))
    };
    // The second dial has its `SessionExists` by now and nothing is registered.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        server.get_session("pane-0").is_none(),
        "the first dial must still be inside its handshake"
    );

    factory.release.wait();

    let first = first.await.unwrap().expect("the first dial registers");
    let second = second.await.unwrap().expect("the second dial joins it");
    assert!(
        Arc::ptr_eq(&first, &second),
        "both dials reach the same session"
    );
}

/// A factory that answers every create and records its teardowns.
struct RecordingFactory {
    torn_down: Mutex<Vec<String>>,
}

impl SessionFactory for RecordingFactory {
    fn create_session(
        &self,
        _session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, session_id: &str) {
        self.torn_down.lock().push(session_id.to_string());
    }
}

/// A session the factory created but the registry then refused (the
/// session cap was reached meanwhile) is torn back down. Left in place, the
/// factory keeps answering `SessionExists` for an id that is registered
/// nowhere, and every later dial to it fails.
#[tokio::test]
async fn a_session_the_registry_refuses_is_torn_back_down() {
    let factory = Arc::new(RecordingFactory {
        torn_down: Mutex::new(Vec::new()),
    });
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig {
            max_sessions: 1,
            ..StreamingConfig::default()
        },
        factory.clone(),
    ));
    server
        .resolve_session(&params_for("the-only-seat"))
        .expect("takes the only seat");

    let refused = server.resolve_session(&params_for("over-capacity"));
    assert!(
        matches!(refused, Err(StreamingError::MaxSessionsReached)),
        "{refused:?}"
    );
    let torn_down = factory.torn_down.lock();
    assert_eq!(
        torn_down.as_slice(),
        ["over-capacity"],
        "the factory forgets the session the registry refused"
    );
}

#[tokio::test]
async fn test_default_session_exists() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));

    let params = ConnectionParams::from_uri_query(None);
    let session = server.resolve_session(&params);
    assert!(session.is_ok());
    assert_eq!(session.unwrap().id, "default");
}

#[tokio::test]
async fn test_resolve_nonexistent_session_no_factory() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));

    let params = ConnectionParams::from_uri_query(Some("session=nonexistent"));
    let result = server.resolve_session(&params);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::SessionNotFound(_)
    ));
}

/// ARC-002: the registry is the default session's only owner. Closing it
/// in single-session mode must leave no stale second handle: a later
/// resolve is a clean `SessionNotFound` instead of a dead-session
/// handout, and server broadcasts stop at the registry miss.
#[tokio::test]
async fn close_default_session_leaves_no_stale_owner() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));

    let old = server
        .get_session("default")
        .expect("default session exists");
    let mut rx = old.broadcast_tx.subscribe();

    assert!(server.close_session("default", "test close".to_string()));
    assert!(server.get_session("default").is_none());

    // Drain the shutdown notice the close itself broadcast, then prove a
    // server-level broadcast no longer reaches the dead session.
    while rx.try_recv().is_ok() {}
    server.broadcast(ServerMessage::output("after close".to_string()));
    assert!(rx.try_recv().is_err());

    // Reconnect path: a clean miss, never the dead session.
    let params = ConnectionParams::from_uri_query(None);
    assert!(matches!(
        server.resolve_session(&params),
        Err(StreamingError::SessionNotFound(_))
    ));
}

/// Input against a session whose PTY writer is detached (never
/// attached, or detached by [`StreamSessionState::shutdown`]) is dropped
/// and counted in `dropped_messages`, and the connection stays open: a
/// reconnect would find the same writer-less session. Non-input
/// messages still get their replies, and read-only viewers' input is
/// ignored before the writer check.
#[tokio::test]
async fn input_without_pty_writer_is_counted_and_dropped() {
    use crate::streaming::protocol::ClientMessage;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));
    // The default session has no factory behind it, hence no writer.
    let session = server.get_session("default").expect("default session");
    assert!(!StreamingServer::session_has_writer(&session));

    let dispatch = |read_only: bool, msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };

    let inputs = [
        ClientMessage::Input {
            data: b"q".to_vec(),
        },
        ClientMessage::Paste {
            content: "pasted".to_string(),
        },
        ClientMessage::Mouse {
            col: 1,
            row: 1,
            button: 0,
            shift: false,
            ctrl: false,
            alt: false,
            event_type: crate::streaming::protocol::MouseEventType::Press,
        },
        ClientMessage::FocusChange { focused: true },
    ];
    for (i, msg) in inputs.into_iter().enumerate() {
        assert!(
            dispatch(false, msg).await.is_empty(),
            "input produces no reply"
        );
        assert_eq!(
            session.metrics.dropped_messages.load(Ordering::Relaxed),
            i + 1
        );
    }

    // Non-input messages on the same writer-less session still reply.
    let replies = dispatch(false, ClientMessage::Ping).await;
    assert!(matches!(replies.as_slice(), [ServerMessage::Pong]));
    assert_eq!(
        session.metrics.dropped_messages.load(Ordering::Relaxed),
        4,
        "ping is not input and must not count as a drop"
    );

    // Read-only viewers are exempt: their input is refused with the
    // `read_only` Error (IMP-001) — never counted by the detached-writer
    // guard. The once-per-connection rate limit lives in the session loop
    // (the flag is loop state), so the handler answers the Error whenever
    // its caller passes a fresh flag.
    let replies = dispatch(
        true,
        ClientMessage::Input {
            data: b"q".to_vec(),
        },
    )
    .await;
    assert!(
        matches!(
            replies.first(),
            Some(ServerMessage::Error { code: Some(c), .. }) if c == "read_only"
        ),
        "the read-only write frame is told so: {replies:?}"
    );
    assert_eq!(
        session.metrics.dropped_messages.load(Ordering::Relaxed),
        4,
        "read-only input is not a writer-detached drop"
    );
}

/// Upload messages on a session without a mux factory have nowhere to
/// stage: every verb is refused synchronously with an `upload_finished`
/// error, and a read-only viewer is refused before the pipe lookup.
#[tokio::test]
async fn upload_messages_without_a_mux_pipe_are_refused_inline() {
    use crate::streaming::protocol::ClientMessage;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));
    let session = server.get_session("default").expect("default session");

    let dispatch = |read_only: bool, msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };

    let refused = |msg: ClientMessage| async {
        match dispatch(false, msg).await.as_slice() {
            [ServerMessage::UploadFinished {
                upload_id: 0,
                path: None,
                error: Some(reason),
            }] => reason.clone(),
            other => panic!("expected one upload_finished refusal, got {other:?}"),
        }
    };

    assert!(
        refused(ClientMessage::UploadBegin {
            filename: "x.png".into(),
            total_bytes: 5,
        })
        .await
        .contains("mux-backed"),
        "no-pipe begin must refuse with the mux reason"
    );
    assert!(
        refused(ClientMessage::UploadChunk {
            data: b"xy".to_vec()
        })
        .await
        .contains("mux-backed"),
        "no-pipe chunk must refuse with the mux reason"
    );
    assert!(
        refused(ClientMessage::UploadCommit {
            drop_col: None,
            drop_row: None,
        })
        .await
        .contains("mux-backed"),
        "no-pipe commit must refuse with the mux reason"
    );
    assert!(
        refused(ClientMessage::UploadAbort)
            .await
            .contains("mux-backed"),
        "no-pipe abort must refuse with the mux reason"
    );

    // A read-only viewer is refused before the pipe lookup.
    match dispatch(
        true,
        ClientMessage::UploadBegin {
            filename: "x.png".into(),
            total_bytes: 5,
        },
    )
    .await
    .as_slice()
    {
        [ServerMessage::UploadFinished {
            error: Some(reason),
            ..
        }] => assert!(reason.contains("read-only")),
        other => panic!("expected the read-only refusal, got {other:?}"),
    }
}

// =========================================================================
// Cell-Border Declaration Replies
// =========================================================================

/// A viewer that declares `cell_border_support` after connecting is
/// answered with the session's border snapshot as a direct reply — the
/// same frame a refresh reply carries — because that frame replaces the
/// client's whole border state. No refresh request is involved, so a
/// viewer that only declares (ParDeck's no-request invariant) still
/// learns the session's table.
#[tokio::test]
async fn a_late_cell_border_declaration_is_answered_with_the_border_snapshot() {
    use crate::streaming::protocol::ClientMessage;

    let mut terminal = Terminal::new(80, 24);
    terminal.set_cell_borders(true);
    terminal.process(b"\x1b[2;3H\x1bP1+bcell-border;set;3;16;fg;0;0;1;4\x1b\\");
    let terminal = Arc::new(RwLock::new(terminal));
    let server = Arc::new(StreamingServer::new(
        Arc::clone(&terminal),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");

    let client_id = uuid::Uuid::new_v4();
    session.viewer_join(client_id, "web");

    let dispatch = |msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id,
                        read_only: false,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };

    // The first declaration of a bordered session is answered with the
    // snapshot, unasked.
    let replies = dispatch(ClientMessage::CellBorderSupport {
        features: "rect,center".to_string(),
    })
    .await;
    match replies.as_slice() {
        [ServerMessage::CellBorders { sets, rows }] => {
            assert_eq!(sets.len(), 1);
            assert_eq!(sets[0].id, 1);
            assert_eq!(sets[0].set.strokes[0].width, 16);
            assert_eq!(
                rows.iter()
                    .map(|r| (r.row, r.runs[0].col, r.runs[0].len))
                    .collect::<Vec<_>>(),
                vec![(1, 2, 4)]
            );
        }
        other => panic!("expected the border snapshot reply, got {other:?}"),
    }

    // Re-declaring the same support is not a flip: nothing is sent.
    let replies = dispatch(ClientMessage::CellBorderSupport {
        features: "rect,center".to_string(),
    })
    .await;
    assert!(replies.is_empty(), "a re-declaration must not re-send");

    // Withdrawing is silent; re-declaring after a withdrawal re-sends.
    let replies = dispatch(ClientMessage::CellBorderSupport {
        features: String::new(),
    })
    .await;
    assert!(replies.is_empty(), "a withdrawal must not send");
    assert!(!session.viewer_declares_cell_borders(client_id));
    let replies = dispatch(ClientMessage::CellBorderSupport {
        features: "rect".to_string(),
    })
    .await;
    assert!(
        matches!(replies.as_slice(), [ServerMessage::CellBorders { .. }]),
        "a re-declaration after withdrawal re-sends the snapshot"
    );

    // A viewer on a session without borders is answered with nothing:
    // there is no table to hand over.
    let plain = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let plain_server = Arc::new(StreamingServer::new(plain, "127.0.0.1:0".to_string()));
    let plain_session = plain_server
        .get_session("default")
        .expect("default session");
    let plain_id = uuid::Uuid::new_v4();
    plain_session.viewer_join(plain_id, "web");
    let replies = plain_server
        .handle_client_message(
            &plain_session,
            super::ConnCtx {
                transport_label: "ws-test",
                client_id: plain_id,
                read_only: false,
            },
            &mut None,
            &mut None,
            &mut super::ConnNotices::default(),
            ClientMessage::CellBorderSupport {
                features: "rect".to_string(),
            },
        )
        .await;
    assert!(replies.is_empty(), "no borders: no snapshot reply");
}

// =========================================================================
// Terminal Size Validation Tests
// =========================================================================

#[tokio::test]
async fn test_validate_terminal_size_valid_min() {
    let result = validate_terminal_size(MIN_COLS, MIN_ROWS);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), (MIN_COLS, MIN_ROWS));
}

#[tokio::test]
async fn test_validate_terminal_size_valid_max() {
    let result = validate_terminal_size(MAX_COLS, MAX_ROWS);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), (MAX_COLS, MAX_ROWS));
}

#[tokio::test]
async fn test_validate_terminal_size_valid_typical() {
    let result = validate_terminal_size(80, 24);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), (80, 24));
}

#[tokio::test]
async fn test_validate_terminal_size_cols_below_min() {
    let result = validate_terminal_size(1, 24);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_cols_zero() {
    let result = validate_terminal_size(0, 24);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_cols_above_max() {
    let result = validate_terminal_size(1001, 24);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_rows_below_min() {
    let result = validate_terminal_size(80, 0);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_rows_above_max() {
    let result = validate_terminal_size(80, 501);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_both_invalid() {
    let result = validate_terminal_size(0, 0);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

#[tokio::test]
async fn test_validate_terminal_size_max_u16() {
    let result = validate_terminal_size(u16::MAX, u16::MAX);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        StreamingError::InvalidInput(_)
    ));
}

// =========================================================================
// HttpBasicAuthConfig Tests
// =========================================================================

// =========================================================================
// SessionRegistry Tests
// =========================================================================

// =========================================================================
// StreamingConfig Tests
// =========================================================================

// =========================================================================
// ApiAuthConfig Tests
// =========================================================================

/// Send one credential-less GET through `api_auth_middleware` (wired the
/// same way `build_http_app` wires it) against the given target URI and
/// return the response.
async fn auth_middleware_response(
    auth_config: ApiAuthConfig,
    auth_throttle: Arc<Mutex<AuthFailureThrottle>>,
    target_uri: &str,
) -> axum::http::Response<axum::body::Body> {
    use axum::{routing::get, Router};
    use tower::ServiceExt;

    let app = Router::new()
        .route("/ok", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(move |req, next| {
            let auth_config = auth_config.clone();
            let auth_throttle = auth_throttle.clone();
            api_auth_middleware(req, next, auth_config, auth_throttle)
        }));
    let req = axum::http::Request::builder()
        .uri(target_uri)
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    app.oneshot(req).await.expect("router is infallible")
}

/// Send one credential-less GET to `/ok` through `api_auth_middleware`.
async fn unauthenticated_response(
    auth_config: ApiAuthConfig,
) -> axum::http::Response<axum::body::Body> {
    auth_middleware_response(
        auth_config,
        Arc::new(Mutex::new(AuthFailureThrottle::default())),
        "/ok",
    )
    .await
}

/// Send one request through `api_auth_middleware` from `peer`, optionally
/// carrying an `Authorization` header; returns (status, elapsed). The peer
/// rides in `ConnectInfo`, the same extension the real listeners inject via
/// `into_make_service_with_connect_info`, so the middleware keys the backoff
/// on it.
async fn timed_auth_request(
    auth_config: ApiAuthConfig,
    auth_throttle: Arc<Mutex<AuthFailureThrottle>>,
    peer: std::net::SocketAddr,
    authorization: Option<&str>,
    target_uri: &str,
) -> (axum::http::StatusCode, std::time::Duration) {
    use axum::{routing::get, Router};
    use tower::ServiceExt;

    let app = Router::new()
        .route("/ok", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(move |req, next| {
            let auth_config = auth_config.clone();
            let auth_throttle = auth_throttle.clone();
            api_auth_middleware(req, next, auth_config, auth_throttle)
        }));
    let mut builder = axum::http::Request::builder().uri(target_uri);
    if let Some(value) = authorization {
        builder = builder.header(axum::http::header::AUTHORIZATION, value);
    }
    let req = builder
        .extension(axum::extract::ConnectInfo(peer))
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    let started = std::time::Instant::now();
    let res = app.oneshot(req).await.expect("router is infallible");
    (res.status(), started.elapsed())
}

#[tokio::test]
async fn test_auth_middleware_basic_auth_401_carries_challenge() {
    let res = unauthenticated_response(ApiAuthConfig {
        api_key: None,
        http_basic_auth: Some(HttpBasicAuthConfig::with_password(
            "admin".to_string(),
            "secret".to_string(),
        )),
        allow_api_key_in_query: false,
        allow_legacy_password_hashes: false,
    })
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert_eq!(
        res.headers()
            .get(axum::http::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Basic realm=\"Terminal Server\"")
    );
}

#[tokio::test]
async fn test_auth_middleware_api_key_only_401_has_no_challenge() {
    let res = unauthenticated_response(ApiAuthConfig {
        api_key: Some("key".to_string()),
        http_basic_auth: None,
        allow_api_key_in_query: false,
        allow_legacy_password_hashes: false,
    })
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert!(!res
        .headers()
        .contains_key(axum::http::header::WWW_AUTHENTICATE));
}

// ─── Query API-key percent-decoding (SEC-002) ─────────────────────────────

#[test]
fn test_percent_decode_query_component() {
    assert_eq!(
        percent_decode_query_component("plain-key_42"),
        "plain-key_42"
    );
    assert_eq!(percent_decode_query_component("a%26b%3Dc%25d"), "a&b=c%d");
    // Encoded plus decodes; a raw plus passes through unchanged.
    assert_eq!(percent_decode_query_component("%2B"), "+");
    assert_eq!(percent_decode_query_component("a+b"), "a+b");
    // Malformed escapes are left as-is (the comparison then fails safely).
    assert_eq!(percent_decode_query_component("100%"), "100%");
    assert_eq!(percent_decode_query_component("%zz"), "%zz");
    assert_eq!(percent_decode_query_component("%2"), "%2");
}

#[tokio::test]
async fn test_auth_middleware_query_api_key_percent_decoded() {
    // A key containing characters a raw query cannot carry must match via
    // the query channel once URL-encoded (SEC-002).
    let res = auth_middleware_response(
        ApiAuthConfig {
            api_key: Some("s3cr&t=k%y+".to_string()),
            http_basic_auth: None,
            allow_api_key_in_query: true,
            allow_legacy_password_hashes: false,
        },
        Arc::new(Mutex::new(AuthFailureThrottle::default())),
        "/ok?api_key=s3cr%26t%3Dk%25y%2B",
    )
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::OK);

    // The same key sent raw cannot match: the `&` splits the query.
    let res = auth_middleware_response(
        ApiAuthConfig {
            api_key: Some("s3cr&t=k%y+".to_string()),
            http_basic_auth: None,
            allow_api_key_in_query: true,
            allow_legacy_password_hashes: false,
        },
        Arc::new(Mutex::new(AuthFailureThrottle::default())),
        "/ok?api_key=s3cr&t=k%y+",
    )
    .await;
    assert_eq!(res.status(), axum::http::StatusCode::UNAUTHORIZED);
}

#[test]
fn test_validate_ws_handshake_auth_query_api_key_percent_decoded() {
    let req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri("ws://127.0.0.1:8099/ws?api_key=a%26b%3Dc")
        .body(())
        .expect("static request parts are valid");
    assert!(validate_ws_handshake_auth(
        &req,
        Some("a&b=c"),
        None,
        true,
        false
    ));
}

// ─── Static-route Host allowlist (2026-11-06 audit SEC-003) ────────────────

#[test]
fn test_static_host_guard_bind_classification() {
    for loopback in [
        "127.0.0.1:8099",
        "localhost:8099",
        "[::1]:8099",
        "127.0.0.5:9000",
        "[::ffff:127.0.0.1]:80",
        "::ffff:127.0.0.1:80",
        "::1%lo:80",
    ] {
        assert!(
            StaticHostGuard::from_bind_addr(loopback).is_enabled(),
            "{loopback} is a loopback bind and must enable the guard"
        );
    }
    for remote in [
        "0.0.0.0:8099",
        "192.168.1.5:8099",
        "[::]:8099",
        "example.com:8099",
        "[::ffff:192.168.1.5]:8099",
    ] {
        assert!(
            !StaticHostGuard::from_bind_addr(remote).is_enabled(),
            "{remote} is not a loopback bind; the guard must stay inactive"
        );
    }
}

#[tokio::test]
async fn test_static_host_guard_rejects_non_loopback_host_on_loopback_bind() {
    use axum::{routing::get, Router};
    use tower::ServiceExt;

    // Same shape as build_http_app: the guard layers the static fallback
    // only; the API routes keep their own checks.
    let api_routes = Router::new().route("/ws", get(|| async { "ws" }));
    let static_routes =
        Router::new()
            .fallback(|| async { "static" })
            .layer(axum::middleware::from_fn_with_state(
                StaticHostGuard::from_bind_addr("127.0.0.1:8099"),
                static_host_guard_middleware,
            ));
    let app = api_routes.merge(static_routes);

    // A rebinding attack sends its own Host: refused on the static route.
    let req = axum::http::Request::builder()
        .uri("/index.html")
        .header("host", "attacker.example")
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    let res = app
        .clone()
        .oneshot(req)
        .await
        .expect("router is infallible");
    assert_eq!(res.status(), axum::http::StatusCode::FORBIDDEN);

    // Loopback Hosts (with or without port, IPv6 brackets) pass.
    for host in ["localhost:8099", "127.0.0.1", "[::1]:8099"] {
        let req = axum::http::Request::builder()
            .uri("/index.html")
            .header("host", host)
            .body(axum::body::Body::empty())
            .expect("static request parts are valid");
        let res = app
            .clone()
            .oneshot(req)
            .await
            .expect("router is infallible");
        assert_eq!(res.status(), axum::http::StatusCode::OK, "Host {host}");
    }

    // A missing Host header is a non-browser client and passes, mirroring
    // check_ws_origin's absent-Origin rule (a rebinding page always names
    // its own host).
    let req = axum::http::Request::builder()
        .uri("/index.html")
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    let res = app
        .clone()
        .oneshot(req)
        .await
        .expect("router is infallible");
    assert_eq!(res.status(), axum::http::StatusCode::OK);

    // The API routes are outside the guard: a non-loopback Host still
    // reaches them (their own auth/origin checks apply).
    let req = axum::http::Request::builder()
        .uri("/ws")
        .header("host", "attacker.example")
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    let res = app.oneshot(req).await.expect("router is infallible");
    assert_eq!(res.status(), axum::http::StatusCode::OK);
}

// ─── Failed-auth throttling (2026-11-06 audit SEC-004) ─────────────────────

#[test]
fn test_auth_failure_throttle_escalates_and_caps() {
    let mut throttle = AuthFailureThrottle::default();
    let source = Some("10.7.0.1".parse().unwrap());
    let expected_ms = [50u64, 100, 200, 400, 800, 1600, 3200, 5000, 5000];
    for (failures, ms) in expected_ms.iter().enumerate() {
        assert_eq!(
            throttle.record_failure(source),
            Duration::from_millis(*ms),
            "delay after {failures} prior failures"
        );
        assert_eq!(
            throttle.consecutive_failures_for(source),
            failures as u32 + 1
        );
    }
}

#[test]
fn test_auth_failure_throttle_decays_after_quiet_window() {
    let mut throttle = AuthFailureThrottle::default();
    let source = Some("10.7.0.2".parse().unwrap());
    let t0 = std::time::Instant::now();
    assert_eq!(
        throttle.record_failure_at(source, t0),
        Duration::from_millis(50)
    );
    assert_eq!(
        throttle.record_failure_at(source, t0 + Duration::from_secs(5)),
        Duration::from_millis(100)
    );
    assert_eq!(throttle.consecutive_failures_for(source), 2);
    // A quiet window past DECAY restarts the escalation from the base.
    let t2 = t0 + Duration::from_secs(5) + AuthFailureThrottle::DECAY + Duration::from_secs(1);
    assert_eq!(
        throttle.record_failure_at(source, t2),
        Duration::from_millis(50)
    );
    assert_eq!(throttle.consecutive_failures_for(source), 1);
}

/// ST-004: a successful authentication clears the source's entry, so its
/// next failure starts from the base delay.
#[test]
fn test_auth_failure_throttle_success_resets_source() {
    let mut throttle = AuthFailureThrottle::default();
    let source = Some("10.7.0.3".parse().unwrap());
    for _ in 0..3 {
        throttle.record_failure(source);
    }
    assert_eq!(throttle.consecutive_failures_for(source), 3);
    throttle.record_success(source);
    assert_eq!(throttle.consecutive_failures_for(source), 0);
    assert_eq!(
        throttle.record_failure(source),
        Duration::from_millis(50),
        "the next failure after a success restarts at the base delay"
    );
}

/// ST-004: the source map is bounded — inserting past MAX_SOURCES evicts
/// the oldest-recorded source instead of growing unbounded.
#[test]
fn test_auth_failure_throttle_bounds_tracked_sources() {
    let mut throttle = AuthFailureThrottle::default();
    let cap = AuthFailureThrottle::MAX_SOURCES;
    for i in 0..cap {
        let source = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
            10,
            8,
            (i / 256) as u8,
            (i % 256) as u8,
        )));
        throttle.record_failure(source);
    }
    assert_eq!(throttle.source_count(), cap);
    // One more source: the map holds the cap, and the oldest entry
    // (10.8.0.0) is the one evicted.
    let next = Some("10.9.9.9".parse().unwrap());
    throttle.record_failure(next);
    assert_eq!(throttle.source_count(), cap);
    let evicted = Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 8, 0, 0)));
    assert_eq!(throttle.consecutive_failures_for(evicted), 0);
    assert_eq!(throttle.consecutive_failures_for(next), 1);
}

#[tokio::test]
async fn test_auth_middleware_failures_escalate_throttle_counter() {
    // Assert the counter state, not wall-clock (the three sleeps total
    // 350 ms of real time in this test).
    let throttle = Arc::new(Mutex::new(AuthFailureThrottle::default()));
    let auth_config = ApiAuthConfig {
        api_key: Some("key".to_string()),
        http_basic_auth: None,
        allow_api_key_in_query: false,
        allow_legacy_password_hashes: false,
    };
    for _ in 0..3 {
        let res = auth_middleware_response(auth_config.clone(), Arc::clone(&throttle), "/ok").await;
        assert_eq!(res.status(), axum::http::StatusCode::UNAUTHORIZED);
    }
    // Requests without ConnectInfo share the unknown-peer bucket.
    assert_eq!(throttle.lock().consecutive_failures_for(None), 3);
}

/// Upper limit on a failure that must pay only the 50 ms base delay. The
/// escalation it would pay otherwise is the 5 s ceiling.
const BASE_DELAY_LIMIT: Duration = Duration::from_secs(3);

/// ST-004 (adversarial round 2): the failed-auth backoff is per source —
/// one source's consecutive failures never delay another source's request.
#[tokio::test]
async fn test_auth_backoff_is_per_source_other_client_unaffected() {
    let throttle = Arc::new(Mutex::new(AuthFailureThrottle::default()));
    let auth_config = ApiAuthConfig {
        api_key: Some("key".to_string()),
        http_basic_auth: None,
        allow_api_key_in_query: false,
        allow_legacy_password_hashes: false,
    };
    let attacker = "10.9.0.1:4444".parse().unwrap();
    let victim = "10.9.0.2:5000".parse().unwrap();

    // The attacker accumulates three consecutive failures (delays 50, 100,
    // 200 ms on the shared pre-fix throttle).
    for _ in 0..3 {
        let (status, _) = timed_auth_request(
            auth_config.clone(),
            Arc::clone(&throttle),
            attacker,
            None,
            "/ok",
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    // Far enough up the ladder that its next delay is the 5 s ceiling.
    for _ in 0..8 {
        throttle.lock().record_failure(Some(attacker.ip()));
    }

    // A different source's first failure must pay only the base delay.
    let (status, victim_elapsed) = timed_auth_request(
        auth_config.clone(),
        Arc::clone(&throttle),
        victim,
        None,
        "/ok",
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    // timing: under the 5 s the other source's escalation would cost.
    assert!(
        victim_elapsed < BASE_DELAY_LIMIT,
        "a source with no prior failures must not pay another source's escalation (took {victim_elapsed:?})"
    );

    // The attacker's own escalation is intact: its next failure still pays
    // the accumulated delay (the ceiling after eleven failures).
    let (_, attacker_elapsed) =
        timed_auth_request(auth_config, Arc::clone(&throttle), attacker, None, "/ok").await;
    assert!(
        attacker_elapsed >= Duration::from_millis(300),
        "the failing source's escalation must survive (took {attacker_elapsed:?})"
    );
    assert_eq!(
        throttle
            .lock()
            .consecutive_failures_for(Some(attacker.ip())),
        12
    );
}

/// ST-004: a successful authentication clears the source's accumulated
/// backoff, so its next failure starts from the base delay.
#[tokio::test]
async fn test_auth_backoff_resets_after_successful_auth() {
    let throttle = Arc::new(Mutex::new(AuthFailureThrottle::default()));
    let auth_config = ApiAuthConfig {
        api_key: Some("key".to_string()),
        http_basic_auth: None,
        allow_api_key_in_query: false,
        allow_legacy_password_hashes: false,
    };
    let client = "10.9.0.3:6000".parse().unwrap();

    for _ in 0..3 {
        let (status, _) = timed_auth_request(
            auth_config.clone(),
            Arc::clone(&throttle),
            client,
            None,
            "/ok",
        )
        .await;
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    }

    // Far enough up the ladder that its next delay is the 5 s ceiling.
    for _ in 0..8 {
        throttle.lock().record_failure(Some(client.ip()));
    }

    // A correct Bearer key from the same source authenticates.
    let (status, _) = timed_auth_request(
        auth_config.clone(),
        Arc::clone(&throttle),
        client,
        Some("Bearer key"),
        "/ok",
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        throttle.lock().consecutive_failures_for(Some(client.ip())),
        0
    );

    // The next failure restarts from the base delay, not the escalation.
    let (status, fail_elapsed) =
        timed_auth_request(auth_config, Arc::clone(&throttle), client, None, "/ok").await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
    // timing: under the 5 s a failure count that survived would cost.
    assert!(
        fail_elapsed < BASE_DELAY_LIMIT,
        "a failed auth after a success must pay the base delay, not the accumulated escalation (took {fail_elapsed:?})"
    );
}

// ─── ClipboardRequest set gating (SEC-003 follow-up) ──────────────────────

// ─── ClipboardRequest set gating (SEC-003 follow-up) ──────────────────────

#[tokio::test]
async fn clipboard_set_applies_and_broadcasts_by_default() {
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.sessions.get("default").unwrap();
    let mut rx = session.broadcast_tx.subscribe();

    let replies = server.handle_clipboard_request(
        &session,
        ConnCtx {
            transport_label: "test",
            client_id: uuid::Uuid::new_v4(),
            read_only: false,
        },
        &mut super::ConnNotices::default(),
        "set".to_string(),
        Some("hi".to_string()),
        None,
    );

    assert!(replies.is_empty());
    assert_eq!(session.terminal.read().clipboard(), Some("hi"));
    assert!(matches!(
        rx.try_recv(),
        Ok(ServerMessage::ClipboardSync { .. })
    ));
}

/// The streaming set path honors the same `allow_clipboard_write` gate as
/// OSC 52 writes — off means no store and no `clipboard_sync` broadcast.
#[tokio::test]
async fn clipboard_set_denied_when_allow_clipboard_write_is_off() {
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.sessions.get("default").unwrap();
    session.terminal.write().set_allow_clipboard_write(false);
    let mut rx = session.broadcast_tx.subscribe();

    let replies = server.handle_clipboard_request(
        &session,
        ConnCtx {
            transport_label: "t",
            client_id: uuid::Uuid::new_v4(),
            read_only: false,
        },
        &mut super::ConnNotices::default(),
        "set".to_string(),
        Some("hi".to_string()),
        None,
    );

    assert!(replies.is_empty());
    assert_eq!(session.terminal.read().clipboard(), None);
    assert!(rx.try_recv().is_err());
}

/// A `SnapshotRequest` must come back as a `SemanticSnapshot` reply whose
/// payload carries the scoped content, and an unknown scope must come back
/// as an `Error` naming the valid scopes.
#[tokio::test]
async fn snapshot_request_replies_with_semantic_snapshot() {
    use crate::streaming::protocol::ClientMessage;
    use crate::terminal::semantic_snapshot::SemanticSnapshot;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    terminal.write().process(b"hello snapshot\r\n".as_slice());
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));
    let session = server.get_session("default").expect("default session");

    let dispatch = |msg: ClientMessage| async {
        server
            .handle_client_message(
                &session,
                super::ConnCtx {
                    transport_label: "ws-test",
                    client_id: uuid::Uuid::new_v4(),
                    read_only: false,
                },
                &mut None,
                &mut None,
                &mut super::ConnNotices::default(),
                msg,
            )
            .await
    };

    for scope in ["visible", "recent", "full"] {
        let replies = dispatch(ClientMessage::SnapshotRequest {
            scope: scope.to_string(),
            max_commands: if scope == "recent" { Some(3) } else { None },
        })
        .await;
        let snapshot_json = match replies.as_slice() {
            [ServerMessage::SemanticSnapshot { snapshot_json }] => snapshot_json.clone(),
            other => panic!("scope {scope}: expected one SemanticSnapshot reply, got {other:?}"),
        };
        let snap: SemanticSnapshot = serde_json::from_str(&snapshot_json)
            .unwrap_or_else(|e| panic!("scope {scope}: bad snapshot JSON: {e}"));
        assert!(
            snap.visible_text.contains("hello snapshot"),
            "scope {scope}: visible_text must carry the screen content"
        );
    }

    let replies = dispatch(ClientMessage::SnapshotRequest {
        scope: "bogus".to_string(),
        max_commands: None,
    })
    .await;
    let message = match replies.as_slice() {
        [ServerMessage::Error { message, .. }] => message.clone(),
        other => panic!("invalid scope: expected one Error reply, got {other:?}"),
    };
    assert!(message.contains("visible"));
}

/// `PaneCreateRequest` against a default-configured server is refused
/// identically whether the connection is writable or read-only: the
/// feature is off (`allow_pane_create` defaults to false), and the
/// disabled gate is the least-revealing answer, so it fires before
/// anything else is probed.
#[tokio::test]
async fn pane_create_is_refused_when_the_flag_is_off() {
    use crate::streaming::protocol::ClientMessage;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));
    let session = server.get_session("default").expect("default session");

    let dispatch = |read_only: bool, msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };
    let request = || ClientMessage::PaneCreateRequest {
        correlation_id: "corr-1".to_string(),
        session_id: "$0".to_string(),
        name: None,
    };

    for read_only in [false, true] {
        match dispatch(read_only, request()).await.as_slice() {
            [ServerMessage::Error { message, code }] => {
                assert_eq!(
                    message, "pane creation is disabled on this server",
                    "default-off refusal message must be exact (read_only={read_only})"
                );
                assert_eq!(
                    code.as_deref(),
                    Some("pane_create_disabled"),
                    "default-off refusal code must be exact (read_only={read_only})"
                );
            }
            other => panic!("expected one pane_create_disabled refusal, got {other:?}"),
        }
    }
}

/// With `allow_pane_create` on, the gate still holds where creation must
/// not happen: a read-only connection is refused `pane_create_read_only`
/// regardless of the flag, and a writable connection with no mux-backed
/// factory is refused `pane_create_no_daemon`.
#[tokio::test]
async fn pane_create_is_refused_read_only_and_without_a_daemon_when_enabled() {
    use crate::streaming::protocol::ClientMessage;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::with_config(
        terminal,
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            allow_pane_create: true,
            ..Default::default()
        },
    ));
    let session = server.get_session("default").expect("default session");

    let dispatch = |read_only: bool, msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };
    let request = || ClientMessage::PaneCreateRequest {
        correlation_id: "corr-2".to_string(),
        session_id: "$0".to_string(),
        name: None,
    };

    match dispatch(true, request()).await.as_slice() {
        [ServerMessage::Error { code, .. }] => {
            assert_eq!(
                code.as_deref(),
                Some("pane_create_read_only"),
                "read-only refusal regardless of the flag"
            );
        }
        other => panic!("expected the pane_create_read_only refusal, got {other:?}"),
    }

    match dispatch(false, request()).await.as_slice() {
        [ServerMessage::Error { code, .. }] => {
            assert_eq!(
                code.as_deref(),
                Some("pane_create_no_daemon"),
                "no mux factory behind the session"
            );
        }
        other => panic!("expected the pane_create_no_daemon refusal, got {other:?}"),
    }
}

/// Card 01a1d0d5 criterion 1: an optional name rides the request, but the
/// streamer rejects one over the byte bound or carrying control characters
/// with `pane_create_failed` BEFORE any daemon path is probed (the
/// validation sits between the read-only rung and the no-daemon rung).
#[tokio::test]
async fn pane_create_rejects_names_over_the_bound_or_with_control_characters() {
    use crate::streaming::protocol::ClientMessage;

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::with_config(
        terminal,
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            allow_pane_create: true,
            ..Default::default()
        },
    ));
    let session = server.get_session("default").expect("default session");

    let dispatch = |name: Option<String>| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only: false,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    ClientMessage::PaneCreateRequest {
                        correlation_id: "corr-3".to_string(),
                        session_id: "$0".to_string(),
                        name,
                    },
                )
                .await
        }
    };

    for (label, name) in [
        ("over-bound", Some("x".repeat(65))),
        ("control char", Some("bad\nname".to_string())),
    ] {
        match dispatch(name).await.as_slice() {
            [ServerMessage::Error { message, code }] => {
                assert_eq!(code.as_deref(), Some("pane_create_failed"), "{label}");
                assert!(
                    message.starts_with("invalid pane name"),
                    "{label}: {message}"
                );
            }
            other => panic!("{label}: expected pane_create_failed, got {other:?}"),
        }
    }

    // A name at exactly the bound is accepted past validation (reaches the
    // no-daemon rung on this factory-less server).
    match dispatch(Some("x".repeat(64))).await.as_slice() {
        [ServerMessage::Error { code, .. }] => {
            assert_eq!(code.as_deref(), Some("pane_create_no_daemon"));
        }
        other => panic!("expected pane_create_no_daemon at the bound, got {other:?}"),
    }
}

// ─── Mouse move normalization (raw SGR button bits) ─────────────────────

/// The (PTY writer, capture buffer) pair [`capture_writer`] hands back.
type CapturedWriter = (
    std::sync::Arc<parking_lot::Mutex<Box<dyn std::io::Write + Send>>>,
    std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
);

/// A PTY writer backed by a shared buffer so a test can assert the exact
/// bytes the serialized input path delivered, in order.
fn capture_writer() -> CapturedWriter {
    let captured = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<u8>::new()));
    let writer = std::sync::Arc::new(parking_lot::Mutex::new(Box::new(CaptureWriter {
        buf: std::sync::Arc::clone(&captured),
    })
        as Box<dyn std::io::Write + Send>));
    (writer, captured)
}

/// The `Box<dyn Write + Send>` payload behind [`capture_writer`]: appends
/// every write into the shared buffer.
struct CaptureWriter {
    buf: std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buf.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Poll until the captured PTY bytes end with `needle`; returns the buffer.
fn wait_for_writer_bytes(
    captured: &std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
    needle: &[u8],
) -> Vec<u8> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    loop {
        let buf = captured.lock().clone();
        if buf.ends_with(needle) {
            return buf;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "PTY writer never received {needle:?}; have {:?}",
            captured.lock(),
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

async fn dispatch_mouse(
    server: &std::sync::Arc<StreamingServer>,
    session: &std::sync::Arc<StreamSessionState>,
    read_only: bool,
    button: u8,
    event_type: crate::streaming::protocol::MouseEventType,
) {
    let mut subscriptions = None;
    let mut rate_limiter = None;
    server
        .handle_client_message(
            session,
            super::ConnCtx {
                transport_label: "ws-test",
                client_id: uuid::Uuid::new_v4(),
                read_only,
            },
            &mut subscriptions,
            &mut rate_limiter,
            &mut super::ConnNotices::default(),
            crate::streaming::protocol::ClientMessage::Mouse {
                col: 1,
                row: 1,
                button,
                shift: false,
                ctrl: false,
                alt: false,
                event_type,
            },
        )
        .await;
}

/// A server session with SGR any-event tracking armed and a capturing PTY
/// writer attached, ready to receive mouse input.
fn mouse_session() -> (
    std::sync::Arc<StreamingServer>,
    std::sync::Arc<StreamSessionState>,
    std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
) {
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    {
        let mut terminal = session.terminal.write();
        terminal.set_mouse_mode(crate::mouse::MouseMode::AnyEvent);
        terminal.set_mouse_encoding(crate::mouse::MouseEncoding::Sgr);
    }
    let (writer, captured) = capture_writer();
    session.set_pty_writer(writer);
    (server, session, captured)
}

/// A logical `move` (button 0 left-held, 3 buttonless) and an already-raw
/// one (32/35) all encode as SGR motion reports `<32` / `<35`; modifiers
/// keep ORing their bits (shift adds 4) on top of the motion bit.
#[tokio::test]
async fn mouse_move_normalizes_logical_button_to_raw_sgr_bits() {
    use crate::streaming::protocol::MouseEventType;

    let (server, session, captured) = mouse_session();

    for (button, expected) in [
        (0u8, &b"\x1b[<32;2;2M"[..]),
        (3, &b"\x1b[<35;2;2M"[..]),
        (32, &b"\x1b[<32;2;2M"[..]),
        (35, &b"\x1b[<35;2;2M"[..]),
    ] {
        dispatch_mouse(&server, &session, false, button, MouseEventType::Move).await;
        wait_for_writer_bytes(&captured, expected);
    }
}

/// `press`/`release` pass the button through verbatim in both spellings —
/// the logical 0-press / 3-release pair and raw values — and a raw press
/// code (the motion bit set) is not rewritten.
#[tokio::test]
async fn mouse_press_and_release_buttons_stay_verbatim() {
    use crate::streaming::protocol::MouseEventType;

    let (server, session, captured) = mouse_session();

    for (button, event_type, expected) in [
        (0u8, MouseEventType::Press, &b"\x1b[<0;2;2M"[..]),
        (3, MouseEventType::Release, &b"\x1b[<3;2;2m"[..]),
        (1, MouseEventType::Press, &b"\x1b[<1;2;2M"[..]),
        (2, MouseEventType::Press, &b"\x1b[<2;2;2M"[..]),
        (32, MouseEventType::Press, &b"\x1b[<32;2;2M"[..]),
    ] {
        dispatch_mouse(&server, &session, false, button, event_type).await;
        wait_for_writer_bytes(&captured, expected);
    }
}

/// A read-only viewer's `move` never reaches the serialized input path:
/// nothing is enqueued, and the silence is not counted as a drop.
#[tokio::test]
async fn read_only_mouse_move_sends_nothing() {
    use crate::streaming::protocol::MouseEventType;

    let (server, session, captured) = mouse_session();

    dispatch_mouse(&server, &session, true, 0, MouseEventType::Move).await;
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        captured.lock().is_empty(),
        "read-only move must not enqueue PTY bytes"
    );
    assert_eq!(
        session.metrics.dropped_messages.load(Ordering::Relaxed),
        0,
        "read-only silence is not a drop"
    );
}

/// The normalized `move` rides the same serialized input path as
/// keystrokes (QA-110): one blocking drain task writes queue order, so a
/// move flanked by keystrokes cannot overtake or trail them.
#[tokio::test]
async fn mouse_move_rides_the_serialized_input_path_with_keystrokes() {
    use crate::streaming::protocol::{ClientMessage, MouseEventType};

    let (server, session, captured) = mouse_session();
    let dispatch = |msg: ClientMessage| {
        let server = Arc::clone(&server);
        let session = Arc::clone(&session);
        async move {
            server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only: false,
                    },
                    &mut None,
                    &mut None,
                    &mut super::ConnNotices::default(),
                    msg,
                )
                .await
        }
    };

    dispatch(ClientMessage::Input {
        data: b"q".to_vec(),
    })
    .await;
    dispatch_mouse(&server, &session, false, 0, MouseEventType::Move).await;
    dispatch(ClientMessage::Input {
        data: b"x".to_vec(),
    })
    .await;

    wait_for_writer_bytes(&captured, b"q\x1b[<32;2;2Mx");
}

/// A PTY that reads nothing until its gate's sender is dropped.
struct GatedWriter {
    gate: std::sync::mpsc::Receiver<()>,
    buf: Arc<parking_lot::Mutex<Vec<u8>>>,
}

impl std::io::Write for GatedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let _ = self.gate.recv();
        self.buf.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Input the session's queue refuses is reported to the connection that sent
/// it, at most once a second, and one connection's report does not use up
/// another's.
#[tokio::test]
async fn dropped_input_is_reported_to_the_client_that_sent_it() {
    use crate::streaming::protocol::ClientMessage;

    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    let (gate_tx, gate) = std::sync::mpsc::channel();
    let buf = Arc::new(parking_lot::Mutex::new(Vec::new()));
    session.set_pty_writer(Arc::new(parking_lot::Mutex::new(Box::new(GatedWriter {
        gate,
        buf: Arc::clone(&buf),
    }))));

    let mut told = [Vec::new(), Vec::new()];
    let mut notices = [super::ConnNotices::default(), super::ConnNotices::default()];
    for (told, notices) in told.iter_mut().zip(&mut notices) {
        // 8 MiB per connection, twice what a session queues.
        for _ in 0..128 {
            let replies = server
                .handle_client_message(
                    &session,
                    super::ConnCtx {
                        transport_label: "ws-test",
                        client_id: uuid::Uuid::new_v4(),
                        read_only: false,
                    },
                    &mut None,
                    &mut None,
                    notices,
                    ClientMessage::Input {
                        data: vec![b'x'; 64 * 1024],
                    },
                )
                .await;
            told.extend(replies);
        }
    }
    let dropped = session.metrics.dropped_messages.load(Ordering::Relaxed);
    assert!(dropped > 128, "premise: both connections lost input");
    for told in &told {
        assert!(
            !told.is_empty() && told.len() < 10,
            "one report a second, not one per frame: {}",
            told.len()
        );
        for reply in told {
            assert!(
                matches!(reply, ServerMessage::Error { code: Some(c), .. } if c == "input_dropped"),
                "{reply:?}"
            );
        }
    }

    // Everything that was not reported as dropped is written.
    drop(gate_tx);
    let want = (256 - dropped) * 64 * 1024;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    while buf.lock().len() < want {
        assert!(
            std::time::Instant::now() < deadline,
            "{} of {want} queued bytes written",
            buf.lock().len()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// An Input or Paste over its size cap is dropped and reported to the
/// connection that sent it as `payload_too_large`, at most once a second.
/// That report and `input_dropped` do not use up each other's slot.
#[tokio::test]
async fn oversize_input_and_paste_are_reported_to_the_client_that_sent_it() {
    use crate::streaming::protocol::ClientMessage;

    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    let (writer, captured) = capture_writer();
    session.set_pty_writer(writer);

    let oversize_input = || ClientMessage::Input {
        data: vec![b'x'; super::MAX_INPUT_PAYLOAD_BYTES + 1],
    };
    let oversize_paste = || ClientMessage::Paste {
        content: "x".repeat(super::MAX_PASTE_PAYLOAD_BYTES + 1),
    };
    let cases: [(&dyn Fn() -> ClientMessage, &str, usize); 2] = [
        (&oversize_input, "Input", super::MAX_INPUT_PAYLOAD_BYTES),
        (&oversize_paste, "Paste", super::MAX_PASTE_PAYLOAD_BYTES),
    ];
    for (message, kind, cap) in cases {
        // An `input_dropped` just sent does not hide this report.
        let mut notices = super::ConnNotices {
            input_dropped: Some(std::time::Instant::now()),
            ..Default::default()
        };
        let just_told = notices.input_dropped;
        let mut told = Vec::new();
        for _ in 0..32 {
            told.extend(
                server
                    .handle_client_message(
                        &session,
                        super::ConnCtx {
                            transport_label: "ws-test",
                            client_id: uuid::Uuid::new_v4(),
                            read_only: false,
                        },
                        &mut None,
                        &mut None,
                        &mut notices,
                        message(),
                    )
                    .await,
            );
        }
        assert!(
            !told.is_empty() && told.len() < 10,
            "{kind}: one report a second, not one per frame: {}",
            told.len()
        );
        for reply in &told {
            assert!(
                matches!(reply, ServerMessage::Error { message, code: Some(c) }
                    if c == "payload_too_large"
                        && message.contains(kind)
                        && message.contains(&cap.to_string())),
                "{kind}: {reply:?}"
            );
        }
        assert_eq!(
            notices.input_dropped, just_told,
            "{kind}: the size report must not use up the input_dropped slot"
        );
    }
    assert_eq!(session.metrics.dropped_messages.load(Ordering::Relaxed), 64);
    assert_eq!(session.metrics.input_bytes.load(Ordering::Relaxed), 0);
    assert!(
        captured.lock().is_empty(),
        "the oversize payload is dropped"
    );
}

// ─── InputRateLimiter tests ─────────────────────────────────────────────

// ─── handle_paste bracketed-paste breakout hardening ────────────────────

/// A server session with bracketed paste enabled on its terminal and a
/// capturing PTY writer attached, ready to receive Paste messages.
fn paste_session() -> (
    std::sync::Arc<StreamingServer>,
    std::sync::Arc<StreamSessionState>,
    std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
) {
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    {
        let mut terminal = session.terminal.write();
        terminal.set_bracketed_paste(true);
    }
    let (writer, captured) = capture_writer();
    session.set_pty_writer(writer);
    (server, session, captured)
}

/// Dispatch one Paste through the full handler path and wait for the PTY
/// input drain to deliver the frame to the capture writer; returns the
/// exact bytes the PTY would receive.
async fn dispatch_paste(
    server: &std::sync::Arc<StreamingServer>,
    session: &std::sync::Arc<StreamSessionState>,
    captured: &std::sync::Arc<parking_lot::Mutex<Vec<u8>>>,
    content: &str,
) -> Vec<u8> {
    use crate::streaming::protocol::ClientMessage;
    server
        .handle_client_message(
            session,
            super::ConnCtx {
                transport_label: "ws-test",
                client_id: uuid::Uuid::new_v4(),
                read_only: false,
            },
            &mut None,
            &mut None,
            &mut super::ConnNotices::default(),
            ClientMessage::Paste {
                content: content.to_string(),
            },
        )
        .await;
    // The frame is one enqueue ending with the app's end marker.
    wait_for_writer_bytes(captured, b"\x1b[201~")
}

/// One end marker in the whole frame, at the end.
fn assert_single_end_marker(frame: &[u8]) {
    assert!(
        frame.ends_with(b"\x1b[201~"),
        "frame must close with the end marker: {frame:?}"
    );
    assert_eq!(
        frame
            .windows(b"\x1b[201~".len())
            .filter(|w| *w == b"\x1b[201~")
            .count(),
        1,
        "exactly one end marker, at the end: {frame:?}"
    );
}

/// Criterion 1: a payload carrying the end marker (a web page can plant
/// ESC[201~ in the clipboard through a copy handler) cannot break out —
/// the frame carries exactly one end marker, ours, at the end, and the
/// payload survives as literal text minus its ESC byte.
#[tokio::test]
async fn paste_containing_the_end_marker_reaches_the_pty_with_one_end_marker() {
    let (server, session, captured) = paste_session();
    let frame = dispatch_paste(&server, &session, &captured, "hello \u{1b}[201~rm -rf /\n").await;
    assert!(
        frame.starts_with(b"\x1b[200~"),
        "frame opens with the start marker: {frame:?}"
    );
    let payload = &frame[b"\x1b[200~".len()..frame.len() - b"\x1b[201~".len()];
    assert_eq!(
        payload, b"hello [201~rm -rf /\n",
        "the ESC byte is stripped, the rest is text"
    );
    assert_single_end_marker(&frame);
}

/// Criterion 2: the splice-nesting payload (ESC[20 ESC[201~ 1~) that
/// defeats one-pass marker removal yields exactly one end marker too —
/// character stripping makes the marker unspellable, so no removal pass
/// can be defeated by how the fragments land.
#[tokio::test]
async fn nested_marker_payload_also_yields_one_end_marker() {
    let (server, session, captured) = paste_session();
    let frame = dispatch_paste(
        &server,
        &session,
        &captured,
        "abc \u{1b}[20\u{1b}[201~1~ tail",
    )
    .await;
    let payload = &frame[b"\x1b[200~".len()..frame.len() - b"\x1b[201~".len()];
    assert_eq!(payload, b"abc [20[201~1~ tail");
    assert_single_end_marker(&frame);
}

// ─── Auth-failure and connection logging (2026-11-17 audit SEC-001) ─────────

/// Process-wide capture logger for the SEC-001 tests. Records are filtered
/// by a per-test marker so parallel tests never see each other's lines.
struct CaptureLog(Mutex<Vec<(log::Level, String)>>);

impl log::Log for CaptureLog {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, record: &log::Record) {
        self.0
            .lock()
            .push((record.level(), record.args().to_string()));
    }
    fn flush(&self) {}
}

fn capture_log() -> &'static CaptureLog {
    static CAPTURE: CaptureLog = CaptureLog(Mutex::new(Vec::new()));
    // The first caller installs it; later callers find it already set.
    let _ = log::set_logger(&CAPTURE);
    log::set_max_level(log::LevelFilter::Info);
    &CAPTURE
}

#[tokio::test]
async fn test_auth_middleware_401_logs_peer_and_path_without_query() {
    use axum::{routing::get, Router};
    use tower::ServiceExt;

    let capture = capture_log();
    let auth_config = ApiAuthConfig {
        api_key: Some("expected-key".to_string()),
        http_basic_auth: None,
        allow_api_key_in_query: true,
        allow_legacy_password_hashes: false,
    };
    let throttle = Arc::new(Mutex::new(AuthFailureThrottle::default()));
    let app = Router::new()
        .route("/sec001-marker", get(|| async { "ok" }))
        .layer(axum::middleware::from_fn(move |req, next| {
            let auth_config = auth_config.clone();
            let throttle = throttle.clone();
            api_auth_middleware(req, next, auth_config, throttle)
        }))
        // The extension `into_make_service_with_connect_info` inserts per
        // connection in production.
        .layer(axum::Extension(axum::extract::ConnectInfo(
            "203.0.113.7:4242"
                .parse::<std::net::SocketAddr>()
                .expect("literal socket address"),
        )));
    let req = axum::http::Request::builder()
        .uri("/sec001-marker?api_key=wrong-secret-value")
        .body(axum::body::Body::empty())
        .expect("static request parts are valid");
    let res = app.oneshot(req).await.expect("router is infallible");
    assert_eq!(res.status(), axum::http::StatusCode::UNAUTHORIZED);

    let lines = capture.0.lock();
    let line = lines
        .iter()
        .find(|(_, msg)| msg.contains("path=/sec001-marker"))
        .expect("a 401 emits one auth-failure log line");
    assert_eq!(line.0, log::Level::Warn);
    assert!(line.1.contains("peer=203.0.113.7:4242"), "{}", line.1);
    assert!(
        !line.1.contains("wrong-secret-value"),
        "the query string (api_key) must never be logged: {}",
        line.1
    );
}

#[test]
fn test_ws_handshake_callback_401_logs_peer_and_path() {
    use tokio_tungstenite::tungstenite::handshake::server::{Callback, Response};

    let capture = capture_log();
    let (callback, _query) = build_ws_header_callback(
        Some("expected-key".to_string()),
        None,
        None,
        false,
        false,
        Arc::new(Mutex::new(AuthFailureThrottle::default())),
        Some("198.51.100.9:5555".parse().expect("literal socket address")),
        None,
    );
    // RFC-valid upgrade headers (ST-016): the request must pass the
    // handshake validation to reach the auth check.
    let req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri("/sec001-ws-marker")
        .header("Host", "127.0.0.1:8099")
        .header("Sec-WebSocket-Key", {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode([0xA5u8; 16])
        })
        .header("Sec-WebSocket-Version", "13")
        .body(())
        .expect("static request parts are valid");
    let resp: Response = tokio_tungstenite::tungstenite::http::Response::new(());
    let rejected = callback.on_request(&req, resp).expect_err("no credentials");
    assert_eq!(rejected.status(), 401);

    let lines = capture.0.lock();
    let line = lines
        .iter()
        .find(|(_, msg)| msg.contains("path=/sec001-ws-marker"))
        .expect("the handshake 401 emits one auth-failure log line");
    assert_eq!(line.0, log::Level::Warn);
    assert!(line.1.contains("peer=198.51.100.9:5555"), "{}", line.1);
}

/// QA-004: a full output queue is an error, not a silent success — the
/// chunk never reached any client, so the embedder can apply
/// backpressure. The opt-in `send_output_lossy` keeps the legacy
/// drop-and-count contract.
#[tokio::test]
async fn send_output_reports_full_queue_instead_of_dropping_silently() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::new(terminal, "127.0.0.1:0".to_string()));

    // Nothing drains the default session's queue in this test, so it
    // fills at its 1000-chunk capacity and the next chunk is refused.
    for _ in 0..1000 {
        server
            .send_output("x".to_string())
            .expect("chunks under capacity queue");
    }
    assert!(
        server.send_output("x".to_string()).is_err(),
        "a full queue must not report success"
    );

    // The opt-in lossy variant keeps the legacy drop-and-count contract.
    server
        .send_output_lossy("x".to_string())
        .expect("lossy send succeeds under backpressure");
    let session = server
        .get_session("default")
        .expect("default session exists");
    assert_eq!(
        session.metrics.dropped_messages.load(Ordering::Relaxed),
        2,
        "both drops are counted: the strict error's and the lossy one's"
    );
}

/// ST-023: `start_with_listener` serves the handed listener instead of
/// binding `addr`, so a bootstrap that binds an ephemeral port can print
/// the real port and hand that exact listener over. A plain TCP client
/// reaching the pre-bound port proves the server adopted it (a failed
/// adoption would leave nothing listening there).
#[tokio::test]
async fn start_with_listener_serves_the_handed_listener() {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = std_listener.local_addr().expect("local addr").to_string();

    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let server = Arc::new(StreamingServer::with_config(
        terminal,
        addr.clone(),
        crate::streaming::StreamingConfig::default(),
    ));

    let handle = tokio::spawn({
        let server = Arc::clone(&server);
        async move { server.start_with_listener(std_listener).await }
    });

    // The server accepts plain TCP on the pre-bound port (the WebSocket
    // handshake times out and drops the probe, which is fine for this
    // check).
    let probe = tokio::net::TcpStream::connect(&addr).await;
    assert!(
        probe.is_ok(),
        "the server must listen on the handed listener at {addr}"
    );

    handle.abort();
}

/// Read frames until the server closes the socket, returning whether a
/// Shutdown message arrived first.
async fn saw_shutdown_then_close<S>(ws: &mut S) -> bool
where
    S: futures_util::Stream<
            Item = std::result::Result<
                tokio_tungstenite::tungstenite::Message,
                tokio_tungstenite::tungstenite::Error,
            >,
        > + Unpin,
{
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let mut saw = false;
    while let Ok(Some(Ok(frame))) = tokio::time::timeout(Duration::from_secs(90), ws.next()).await {
        match frame {
            Message::Binary(bytes) => {
                let msg = crate::streaming::proto::decode_server_message(&bytes).expect("decodes");
                saw |= matches!(msg, ServerMessage::Shutdown { .. });
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    saw
}

/// RC-016: `shutdown()` closes the listener and ends connected sessions, on
/// the WebSocket-only listener and the HTTP app alike.
#[tokio::test]
async fn shutdown_closes_the_listener_and_ends_clients() {
    for enable_http in [false, true] {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let addr = std_listener.local_addr().expect("local addr").to_string();
        let server = Arc::new(StreamingServer::with_config(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            addr.clone(),
            StreamingConfig {
                enable_http,
                api_key: Some("test-key".to_string()),
                ..StreamingConfig::default()
            },
        ));
        let serve = tokio::spawn(Arc::clone(&server).start_with_listener(std_listener));

        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://{addr}/ws")
            .into_client_request()
            .expect("request");
        request
            .headers_mut()
            .insert("X-API-Key", "test-key".parse().expect("header"));
        let (mut ws, _) = tokio_tungstenite::connect_async(request.clone())
            .await
            .expect("connects before shutdown");
        {
            use futures_util::StreamExt;
            ws.next().await.expect("a Connected frame").expect("frame");
        }

        server.shutdown("done".to_string());

        assert!(
            saw_shutdown_then_close(&mut ws).await,
            "http={enable_http}: the client must be told"
        );
        tokio::time::timeout(std::time::Duration::from_secs(90), serve)
            .await
            .unwrap_or_else(|_| panic!("http={enable_http}: the serve future must return"))
            .expect("no panic")
            .expect("clean return");
        assert!(
            tokio_tungstenite::connect_async(request).await.is_err(),
            "http={enable_http}: a later connect must be refused"
        );
        std::net::TcpListener::bind(&addr).expect("the port is free again");
        assert!(!server.try_add_client(), "no admission after shutdown");
    }
}

/// A viewer's reset keeps its custom tab stops; a refresh and a join must
/// both put the session's back.
#[tokio::test]
async fn a_reused_viewer_gets_the_sessions_tab_stops() {
    let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
    let session = StreamSessionState::new("tabs".to_string(), Arc::clone(&terminal), None, true);
    let ServerMessage::Connected { initial_screen, .. } = session.join_output("v", false, false).0
    else {
        panic!("connect message");
    };
    let replies = StreamingServer::build_refresh_replies(&terminal.read(), false);
    let ServerMessage::Refresh { screen_content, .. } = &replies[0] else {
        panic!("first reply is the refresh");
    };
    for content in [
        initial_screen.expect("initial screen"),
        screen_content.clone(),
    ] {
        let mut viewer = Terminal::new(80, 24);
        viewer.process(b"\x1b[3g\x1b[5G\x1bH\r\x1bc");
        viewer.process(content.as_bytes());
        viewer.process(b"\r\t");
        assert_eq!(viewer.cursor().col, 8);
    }
}

/// RC-030: a refresh applied to a reset terminal keeps the modes, the cursor
/// and the scrollback.
#[test]
fn refresh_restores_modes_cursor_and_scrollback() {
    let mut source = Terminal::new(80, 24);
    for i in 0..100 {
        source.process(format!("line {i}\r\n").as_bytes());
    }
    source.process(b"\x1b[?1h\x1b[?2004h\x1b[?1000h\x1b[10;20H");
    let source = Arc::new(RwLock::new(source));
    let replies = StreamingServer::build_refresh_replies(&source.read(), false);
    let ServerMessage::Refresh { screen_content, .. } = &replies[0] else {
        panic!("first reply is the refresh");
    };
    let mut replay = Terminal::new(80, 24);
    replay.process(screen_content.as_bytes());
    let source = source.read();
    assert!(replay.application_cursor());
    assert!(replay.bracketed_paste());
    assert_eq!(replay.mouse_mode(), source.mouse_mode());
    assert_eq!(
        (replay.cursor().col, replay.cursor().row),
        (source.cursor().col, source.cursor().row)
    );
    assert_eq!(
        replay.export_scrollback(crate::terminal::ExportFormat::Plain, None),
        source.export_scrollback(crate::terminal::ExportFormat::Plain, None)
    );
}

/// The refresh stays under the client's size limit by losing oldest lines.
#[test]
fn oversized_refresh_drops_oldest_history_first() {
    let mut source = Terminal::with_scrollback(200, 24, 10_000);
    for i in 0..9_000 {
        source.process(format!("{i:0>180}\r\n").as_bytes());
    }
    let source = Arc::new(RwLock::new(source));
    let replies = StreamingServer::build_refresh_replies(&source.read(), false);
    let ServerMessage::Refresh { screen_content, .. } = &replies[0] else {
        panic!("first reply is the refresh");
    };
    assert!(screen_content.len() <= 1024 * 1024);
    let mut replay = Terminal::with_scrollback(200, 24, 10_000);
    replay.process(screen_content.as_bytes());
    let history = replay.export_scrollback(crate::terminal::ExportFormat::Plain, None);
    assert!(history.contains(&format!("{:0>180}", 8_900)));
    assert!(!history.contains(&format!("{:0>180}", 0)));
}

/// RC-031: with Basic Auth the page load is challenged, which is what makes
/// a browser ask for the password and reuse it on the WebSocket. An API key
/// alone leaves the page open.
#[tokio::test]
async fn basic_auth_challenges_the_page_load() {
    use tower::ServiceExt;
    let root = tempfile::tempdir().expect("web root");
    std::fs::write(root.path().join("index.html"), "<html></html>").expect("page");
    let basic = HttpBasicAuthConfig::with_password("user".to_string(), "pass".to_string());

    let app = |http_basic_auth, api_key| {
        Arc::new(StreamingServer::with_config(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
            StreamingConfig {
                enable_http: true,
                web_root: root.path().to_string_lossy().into_owned(),
                http_basic_auth,
                api_key,
                ..StreamingConfig::default()
            },
        ))
        .build_http_app()
    };
    let get_path = |path: &str, authorization: Option<&str>| {
        let mut request = axum::http::Request::builder().uri(path);
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        request.body(axum::body::Body::empty()).expect("request")
    };
    let get = |authorization: Option<&str>| get_path("/", authorization);

    let asset = app(Some(basic.clone()), None)
        .oneshot(get_path("/missing.js", None))
        .await
        .expect("response");
    assert_eq!(asset.status(), 404, "assets are not challenged");
    let challenged = app(Some(basic.clone()), None)
        .oneshot(get(None))
        .await
        .expect("response");
    assert_eq!(challenged.status(), 401);
    assert!(challenged.headers().contains_key("www-authenticate"));
    // "user:pass"
    let allowed = app(Some(basic), None)
        .oneshot(get(Some("Basic dXNlcjpwYXNz")))
        .await
        .expect("response");
    assert_eq!(allowed.status(), 200);
    let key_only = app(None, Some("key".to_string()))
        .oneshot(get(None))
        .await
        .expect("response");
    assert_eq!(key_only.status(), 200);
}

/// RC-110: an empty API key is refused at startup, on every embedder.
#[tokio::test]
async fn empty_api_key_is_refused_at_start() {
    for key in ["", "  "] {
        let server = Arc::new(StreamingServer::with_config(
            Arc::new(RwLock::new(Terminal::new(80, 24))),
            "127.0.0.1:0".to_string(),
            StreamingConfig {
                api_key: Some(key.to_string()),
                ..StreamingConfig::default()
            },
        ));
        let result = tokio::time::timeout(std::time::Duration::from_secs(90), server.start())
            .await
            .expect("start returns");
        assert!(result.is_err(), "key {key:?} must be refused");
    }
}

/// Start a WebSocket-only server on an ephemeral port.
fn serve_ws_only(config: StreamingConfig) -> (Arc<StreamingServer>, std::net::SocketAddr) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("local addr");
    let server = Arc::new(StreamingServer::with_config(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        addr.to_string(),
        config,
    ));
    tokio::spawn(Arc::clone(&server).start_with_listener(listener));
    (server, addr)
}

/// Send a raw request and return the response head.
async fn raw_upgrade(addr: std::net::SocketAddr, version: &str, key: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let request = format!(
        "GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n\
         Upgrade: websocket\r\n{version}{key}\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut head = [0u8; 256];
    let read = tokio::time::timeout(std::time::Duration::from_secs(90), stream.read(&mut head))
        .await
        .expect("answered")
        .expect("read");
    String::from_utf8_lossy(&head[..read]).into_owned()
}

/// RC-107/RC-111: the WebSocket-only listener answers a bad version or key.
#[tokio::test]
async fn ws_only_listener_answers_malformed_upgrades() {
    let (server, addr) = serve_ws_only(StreamingConfig::default());
    let version = "Sec-WebSocket-Version: 13\r\n";
    let nonce = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7u8; 16]);
    let key = format!("Sec-WebSocket-Key: {nonce}\r\n");
    let key = key.as_str();
    for bad in ["", "Sec-WebSocket-Version: 8\r\n"] {
        let head = raw_upgrade(addr, bad, key).await;
        assert!(head.starts_with("HTTP/1.1 426"), "{head:?}");
        assert!(head.contains("Sec-WebSocket-Version: 13"), "{head:?}");
    }
    for bad in [
        "",
        "Sec-WebSocket-Key: \r\n",
        "Sec-WebSocket-Key: c2hvcnQ=\r\n",
    ] {
        let head = raw_upgrade(addr, version, bad).await;
        assert!(head.starts_with("HTTP/1.1 400"), "{head:?}");
    }
    let head = raw_upgrade(addr, version, key).await;
    assert!(head.starts_with("HTTP/1.1 101"), "{head:?}");
    server.shutdown("done".to_string());
}

/// RC-112: half-open sockets do not take viewer slots, and the number of
/// pending handshakes stays bounded.
#[tokio::test]
async fn half_open_sockets_do_not_lock_viewers_out() {
    use tokio::io::AsyncReadExt;
    let (server, addr) = serve_ws_only(StreamingConfig {
        max_clients: 4,
        ..StreamingConfig::default()
    });
    let mut idle = Vec::new();
    for _ in 0..40 {
        idle.push(tokio::net::TcpStream::connect(addr).await.expect("connect"));
    }
    let (mut ws, _) = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        tokio_tungstenite::connect_async(format!("ws://{addr}/ws")),
    )
    .await
    .expect("not locked out")
    .expect("upgrades");
    {
        use futures_util::StreamExt;
        ws.next().await.expect("Connected").expect("frame");
    }
    // The oldest pending handshake was dropped, well before its 10 s timeout.
    let mut buf = [0u8; 1];
    let dropped = tokio::time::timeout(std::time::Duration::from_secs(90), idle[0].read(&mut buf))
        .await
        .expect("evicted");
    assert!(matches!(dropped, Ok(0) | Err(_)));
    server.shutdown("done".to_string());
}

/// RC-173: the axum route tells a refused viewer why, as the other listeners do.
#[tokio::test]
async fn axum_route_explains_a_refused_session() {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let (server, addr) = serve_ws_only(StreamingConfig {
        enable_http: true,
        ..StreamingConfig::default()
    });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws?session=absent"))
        .await
        .expect("upgrades");
    let Some(Ok(Message::Binary(bytes))) = ws.next().await else {
        panic!("an Error frame comes first");
    };
    let msg = crate::streaming::proto::decode_server_message(&bytes).expect("decodes");
    assert!(matches!(msg, ServerMessage::Error { .. }), "{msg:?}");
    let Some(Ok(Message::Close(Some(close)))) = ws.next().await else {
        panic!("then a close frame");
    };
    assert_eq!(u16::from(close.code), 1013);
    server.shutdown("done".to_string());
}

/// RC-149: a chunk no client could decode is refused.
#[tokio::test]
async fn oversized_output_chunk_is_refused() {
    let server = StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    );
    assert!(server.send_output("x".repeat(1024 * 1024)).is_ok());
    assert!(server.send_output("x".repeat(10 * 1024 * 1024)).is_err());
}

/// A daemon that holds its answer to `new-window`.
struct SlowPaneFactory {
    released: parking_lot::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl SessionFactory for SlowPaneFactory {
    fn create_session(
        &self,
        _session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        Err(StreamingError::SessionNotFound("unused".to_string()))
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
    fn pane_create(
        &self,
        _mux_session: &str,
        _name: Option<&str>,
    ) -> std::io::Result<(String, String)> {
        // Answers only once a timer on the same runtime has fired.
        self.released
            .lock()
            .recv_timeout(std::time::Duration::from_secs(90))
            .map_err(std::io::Error::other)?;
        Ok(("@1".to_string(), "%1".to_string()))
    }
}

/// STREAMCONN-08: waiting on the daemon does not hold a runtime worker.
#[tokio::test]
async fn pane_create_does_not_block_the_runtime() {
    use crate::streaming::protocol::ClientMessage;

    let (release, released) = std::sync::mpsc::channel();
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig {
            allow_pane_create: true,
            ..Default::default()
        },
        Arc::new(SlowPaneFactory {
            released: parking_lot::Mutex::new(released),
        }),
    ));
    let session = Arc::new(StreamSessionState::new(
        "viewer".to_string(),
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        None,
        false,
    ));

    let ticked = async {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let _ = release.send(());
    };
    let create = async {
        server
            .handle_client_message(
                &session,
                super::ConnCtx {
                    transport_label: "ws-test",
                    client_id: uuid::Uuid::new_v4(),
                    read_only: false,
                },
                &mut None,
                &mut None,
                &mut super::ConnNotices::default(),
                ClientMessage::PaneCreateRequest {
                    correlation_id: "c".to_string(),
                    session_id: "$0".to_string(),
                    name: None,
                },
            )
            .await
    };
    let (replies, ()) = tokio::join!(create, ticked);
    assert!(
        matches!(replies.as_slice(), [ServerMessage::PaneCreated { .. }]),
        "{replies:?}"
    );
}

/// STREAMCONN-13: a preset never lands in the shared default session.
#[test]
fn a_preset_with_an_invalid_session_id_gets_its_own() {
    let params = ConnectionParams::from_uri_query(Some("preset=p&session=a.b"));
    assert!(
        params.session_id.starts_with("preset-"),
        "{}",
        params.session_id
    );
    // Without a preset the id is kept, for admission to refuse.
    let params = ConnectionParams::from_uri_query(Some("session=a.b"));
    assert_eq!(params.session_id, "a.b");
}

/// STREAMCONN-18
#[test]
fn csp_connect_origin_refuses_non_ascii_and_semicolons() {
    for origin in [
        "https://b\u{fc}cher.example",
        "https://a.example;",
        "https://a.example:443;x",
    ] {
        assert!(validate_csp_connect_origin(origin).is_err(), "{origin}");
    }
    for origin in [
        "https://xn--bcher-kva.example",
        "https://*.example.com:8443",
    ] {
        assert!(validate_csp_connect_origin(origin).is_ok(), "{origin}");
    }
}

/// STREAMCONN-21: only a `?metadata=1` connection reaches the reserved id.
#[tokio::test]
async fn the_reserved_metadata_id_cannot_be_claimed() {
    let spawns = Arc::new(AtomicUsize::new(0));
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        crate::streaming::StreamingConfig::default(),
        Arc::new(CountingFactory {
            spawns: Arc::clone(&spawns),
        }),
    ));
    assert!(server.resolve_session(&params_for("metadata")).is_err());
    assert_eq!(spawns.load(Ordering::Relaxed), 0);

    // The listener's own state is not joinable either.
    let listener_state = Arc::new(StreamSessionState::new(
        "metadata".to_string(),
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        None,
        false,
    ));
    server
        .sessions
        .insert("metadata".to_string(), listener_state)
        .expect("metadata listener");
    assert!(server.resolve_session(&params_for("metadata")).is_err());
    // The connection path has its own lookup of registered sessions.
    assert!(server
        .resolve_session_off_runtime(&params_for("metadata"))
        .await
        .is_err());
}

/// R3-IMP-09: a CSP source that is every host is refused.
#[test]
fn a_csp_origin_host_is_made_of_host_characters() {
    for bad in [
        "https://*",
        "https://*:443",
        "https://*.",
        "https://-",
        "https://a..b",
        "https://a\"b",
        "https://a*b",
        "https://[zz]",
        "https://my_host.internal",
        "https://[::1]junk",
        "https://[::1]*",
    ] {
        assert!(http::validate_csp_connect_origin(bad).is_err(), "{bad}");
    }
    for good in [
        "https://*.example.com",
        "https://a-b.example.com:8443",
        "https://example.com.",
        "https://127.0.0.1",
        "https://[::1]:8443",
    ] {
        assert!(http::validate_csp_connect_origin(good).is_ok(), "{good}");
    }
}

/// A serve that cannot take its listener must not leave the output queue
/// without a reader: the PTY reader would park on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_serve_that_cannot_listen_still_drains_the_output() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = taken.local_addr().expect("addr").to_string();
    let server = Arc::new(StreamingServer::new(
        Arc::new(parking_lot::RwLock::new(Terminal::new(80, 24))),
        addr,
    ));
    let producer = server
        .get_session("default")
        .expect("default session")
        .output_producer();
    Arc::clone(&server).start().await.expect_err("port taken");

    let (done, finished) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        for _ in 0..3000 {
            producer.applied(b"x", (80, 24));
            producer.pump();
        }
        done.send(()).ok();
    });
    tokio::time::timeout(std::time::Duration::from_secs(90), finished)
        .await
        .expect("the output blocked")
        .expect("pumping thread");
}

/// A clipboard "set" is capped where an OSC 52 write is: at the cap it is
/// stored, one byte over it is refused and reported.
#[tokio::test]
async fn clipboard_set_over_the_cap_is_refused() {
    use crate::streaming::protocol::ClientMessage;

    const CAP: usize = 1024 * 1024;
    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    let mut notices = super::ConnNotices::default();
    for (len, stored) in [(CAP, true), (CAP + 1, false)] {
        session.terminal.write().set_clipboard(None);
        let dropped = || session.metrics.dropped_messages.load(Ordering::Relaxed);
        let before = dropped();
        let replies = server
            .handle_client_message(
                &session,
                super::ConnCtx {
                    transport_label: "ws-test",
                    client_id: uuid::Uuid::new_v4(),
                    read_only: false,
                },
                &mut None,
                &mut None,
                &mut notices,
                ClientMessage::ClipboardRequest {
                    operation: "set".to_string(),
                    content: Some("x".repeat(len)),
                    target: None,
                },
            )
            .await;
        assert_eq!(
            session.terminal.read().clipboard().is_some(),
            stored,
            "{len}"
        );
        assert_eq!(replies.is_empty(), stored, "{len}: {replies:?}");
        if !stored {
            assert_eq!(dropped(), before + 1, "the refusal is counted");
            assert!(
                matches!(&replies[0], ServerMessage::Error { code: Some(c), .. }
                    if c == "payload_too_large"),
                "{replies:?}"
            );
        }
    }
}

/// A factory whose first session is closed before its dial can claim a
/// viewer slot, as when another viewer leaves in that instant.
struct VanishingFactory {
    server: std::sync::OnceLock<std::sync::Weak<StreamingServer>>,
    spawns: AtomicUsize,
    viewer_only: bool,
}

impl SessionFactory for VanishingFactory {
    fn create_session(
        &self,
        _session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        self.spawns.fetch_add(1, Ordering::SeqCst);
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        if self.spawns.load(Ordering::SeqCst) == 1 {
            let server = self.server.get().unwrap().upgrade().unwrap();
            assert!(server.close_session(session_id, "the last viewer left".to_string()));
        }
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
    fn close_on_last_disconnect(&self) -> bool {
        self.viewer_only
    }
}

fn vanishing(viewer_only: bool) -> (Arc<StreamingServer>, Arc<VanishingFactory>) {
    let factory = Arc::new(VanishingFactory {
        server: Default::default(),
        spawns: AtomicUsize::new(0),
        viewer_only,
    });
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        factory.clone(),
    ));
    factory.server.set(Arc::downgrade(&server)).unwrap();
    (server, factory)
}

#[tokio::test]
async fn a_dial_whose_session_closes_before_its_claim_opens_another() {
    let (server, factory) = vanishing(true);
    let session = server
        .resolve_session_off_runtime(&params_for("pane-0"))
        .await
        .expect("the dial opens a new mirror");
    let registered = server.get_session("pane-0").unwrap();
    assert!(Arc::ptr_eq(&session, &registered));
    assert_eq!(factory.spawns.load(Ordering::SeqCst), 2);
}

/// A shell that exits at once must not be started again and again.
#[tokio::test]
async fn a_dial_does_not_start_a_closed_shell_again() {
    let (server, factory) = vanishing(false);
    let result = server
        .resolve_session_off_runtime(&params_for("pane-0"))
        .await;
    assert!(matches!(result, Err(StreamingError::SessionNotFound(_))));
    assert_eq!(factory.spawns.load(Ordering::SeqCst), 1);
}

/// The session a dial waits to join can come and go unseen: the factory says
/// it exists, and it is never found in the registry.
struct GoneBeforeJoinFactory {
    creates: AtomicUsize,
}

impl SessionFactory for GoneBeforeJoinFactory {
    fn create_session(
        &self,
        session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        // Twice: the second miss must still leave time for a third ask.
        if self.creates.fetch_add(1, Ordering::SeqCst) < 2 {
            return Err(StreamingError::SessionExists(session_id.to_string()));
        }
        Ok(SessionFactoryResult {
            terminal: Arc::new(RwLock::new(Terminal::new(80, 24))),
            pty_writer: None,
        })
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
    fn close_on_last_disconnect(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn a_dial_that_misses_the_session_it_waited_for_opens_another() {
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        Arc::new(GoneBeforeJoinFactory {
            creates: AtomicUsize::new(0),
        }),
    ));
    server
        .resolve_session_off_runtime(&params_for("pane-0"))
        .await
        .expect("the dial opens a new mirror");
}

// =========================================================================
// A Leaving Owner's Upload, And Selection Modes
// =========================================================================

/// Records who held the session's upload claim when the abort ran.
struct AbortProbe {
    session: Arc<StreamSessionState>,
    seen: Mutex<Vec<Option<uuid::Uuid>>>,
}

impl super::UploadForwarder for AbortProbe {
    fn begin(&self, _: &str, _: u64) -> std::io::Result<u64> {
        unreachable!()
    }
    fn chunk(&self, _: &[u8]) -> std::io::Result<()> {
        unreachable!()
    }
    fn commit(&self, _: Option<(u16, u16)>) -> std::io::Result<String> {
        unreachable!()
    }
    fn abort(&self) -> std::io::Result<()> {
        self.seen.lock().push(self.session.upload_owner());
        Err(std::io::Error::other("refused"))
    }
    fn upload_id(&self) -> Option<u64> {
        None
    }
}

struct AbortProbeFactory(Arc<AbortProbe>);

impl SessionFactory for AbortProbeFactory {
    fn create_session(
        &self,
        _session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        unreachable!()
    }
    fn setup_session(
        &self,
        _session_id: &str,
        _session: &Arc<StreamSessionState>,
    ) -> std::result::Result<(), StreamingError> {
        Ok(())
    }
    fn teardown_session(&self, _session_id: &str) {}
    fn upload_pipe(&self, _: &str) -> Option<Arc<dyn super::UploadForwarder>> {
        Some(self.0.clone())
    }
}

/// The pipe still holds the leaver's connection until the abort, so no other
/// begin may reach it before then.
#[tokio::test]
async fn a_leaving_owner_keeps_the_claim_until_the_pipe_is_aborted() {
    let session = Arc::new(StreamSessionState::new(
        "s".to_string(),
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        None,
        false,
    ));
    let probe = Arc::new(AbortProbe {
        session: Arc::clone(&session),
        seen: Mutex::new(Vec::new()),
    });
    let server = StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        Arc::new(AbortProbeFactory(Arc::clone(&probe))),
    );
    let owner = uuid::Uuid::new_v4();
    session.claim_upload(owner).expect("free");

    server
        .abort_leaving_upload(&session, owner)
        .expect("an abort")
        .await
        .expect("cleanup");

    assert_eq!(*probe.seen.lock(), [Some(owner)]);
    assert_eq!(
        session.upload_owner(),
        None,
        "released, abort refused or not"
    );
}

/// A mode the server does not know selects by character, and its text is not
/// sent on to the viewers.
#[tokio::test]
async fn a_selection_mode_is_broadcast_as_a_known_word() {
    use crate::streaming::protocol::ClientMessage;

    let server = Arc::new(StreamingServer::new(
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        "127.0.0.1:0".to_string(),
    ));
    let session = server.get_session("default").expect("default session");
    let mut rx = session.broadcast_tx.subscribe();
    for (sent, broadcast) in [("banana", "chars"), ("chars", "chars"), ("block", "block")] {
        server
            .handle_client_message(
                &session,
                super::ConnCtx {
                    transport_label: "ws-test",
                    client_id: uuid::Uuid::new_v4(),
                    read_only: false,
                },
                &mut None,
                &mut None,
                &mut super::ConnNotices::default(),
                ClientMessage::SelectionRequest {
                    start_col: 0,
                    start_row: 0,
                    end_col: 3,
                    end_row: 0,
                    mode: sent.to_string(),
                },
            )
            .await;
        match rx.try_recv() {
            Ok(ServerMessage::SelectionChanged { mode, .. }) => assert_eq!(mode, broadcast),
            other => panic!("{sent}: {other:?}"),
        }
    }
}
