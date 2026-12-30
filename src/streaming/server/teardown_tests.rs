//! A delayed teardown only ever ends the session it was scheduled for.

use super::*;
use std::sync::mpsc;
use std::time::Duration;

/// Keeps one generation per id, as a factory's process map does. Teardown of
/// `a` blocks until the test releases it.
struct Double {
    close_on_last_disconnect: bool,
    live: Mutex<HashMap<String, usize>>,
    next: AtomicUsize,
    ended: Mutex<Vec<usize>>,
    entered: Mutex<mpsc::Sender<()>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl SessionFactory for Double {
    fn create_session(
        &self,
        session_id: &str,
        _cols: u16,
        _rows: u16,
        _shell_command: Option<&str>,
    ) -> std::result::Result<SessionFactoryResult, StreamingError> {
        let generation = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.live.lock().insert(session_id.to_string(), generation);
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
        if session_id == "a" {
            let _ = self.entered.lock().send(());
            // The dropped sender is the panic case.
            self.release.lock().recv().expect("released");
        }
        if let Some(generation) = self.live.lock().remove(session_id) {
            self.ended.lock().push(generation);
        }
    }
    fn close_on_last_disconnect(&self) -> bool {
        self.close_on_last_disconnect
    }
}

struct Setup {
    server: Arc<StreamingServer>,
    factory: Arc<Double>,
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

/// A server with session `a` (generation 1) closed and its teardown held.
fn closing(close_on_last_disconnect: bool) -> Setup {
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let factory = Arc::new(Double {
        close_on_last_disconnect,
        live: Mutex::default(),
        next: AtomicUsize::new(0),
        ended: Mutex::default(),
        entered: Mutex::new(entered_tx),
        release: Mutex::new(release_rx),
    });
    let server = Arc::new(StreamingServer::with_factory(
        "127.0.0.1:0".to_string(),
        StreamingConfig::default(),
        factory.clone(),
    ));
    let session = server.resolve_session(&named("a")).expect("create");
    let mut client = session.broadcast_tx.subscribe();
    // Off the Tokio runtime, where the mux drain thread calls from. The
    // synchronous (mirror) teardown returns only once released.
    let closer = server.clone();
    let closed = std::thread::spawn(move || closer.close_session("a", "bye".to_string()));
    if !close_on_last_disconnect {
        assert!(closed.join().expect("close"), "returns before the teardown");
    }
    entered.recv().expect("teardown started");
    assert!(
        matches!(client.try_recv(), Ok(ServerMessage::Shutdown { .. })),
        "clients are told before the teardown"
    );
    Setup {
        server,
        factory,
        entered,
        release,
    }
}

fn named(id: &str) -> ConnectionParams {
    ConnectionParams::from_uri_query(Some(&format!("session={id}")))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_id_is_not_recreated_under_a_pending_teardown() {
    for mirror in [false, true] {
        let setup = closing(mirror);
        setup.server.set_teardown_wait(Duration::from_millis(50));
        let refused = setup.server.resolve_session(&named("a"));
        assert!(
            matches!(&refused, Err(e) if e.to_string().contains("still closing")),
            "mirror={mirror}: {:?}",
            refused.map(|s| s.id.clone())
        );
        // Another id is not held up.
        setup
            .server
            .resolve_session(&named("b"))
            .expect("unrelated");
        assert_eq!(setup.factory.live.lock()["a"], 1, "not overwritten");

        setup.server.set_teardown_wait(Duration::from_secs(30));
        let dialing: Vec<_> = (0..2)
            .map(|_| {
                let server = setup.server.clone();
                tokio::task::spawn_blocking(move || server.resolve_session(&named("a")))
            })
            .collect();
        // Both are queued before the teardown may finish.
        while setup.server.busy_ids.waiting("a") < 2 {
            std::thread::yield_now();
        }
        setup.release.send(()).expect("release");
        let mut joined = Vec::new();
        for dial in dialing {
            joined.push(dial.await.expect("join").expect("created after teardown"));
        }
        assert!(Arc::ptr_eq(&joined[0], &joined[1]), "one creation");
        assert_eq!(*setup.factory.ended.lock(), [1], "mirror={mirror}");
        assert_eq!(setup.factory.live.lock()["a"], 3, "the new one lives");
        drop(setup.entered);
    }
}

/// A factory that panics must not leave the id refused for ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panicking_teardown_frees_the_id() {
    let setup = closing(false);
    // Makes the held teardown panic.
    drop(setup.release);
    setup.server.set_teardown_wait(Duration::from_secs(30));
    let dial = setup.server.clone();
    tokio::task::spawn_blocking(move || dial.resolve_session(&named("a")))
        .await
        .expect("join")
        .expect("created");
}

/// A mirror's last viewer leaving must not hold up other ids while the factory
/// tears it down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_mirror_teardown_delays_no_other_id() {
    let setup = closing(true);
    setup.release.send(()).expect("release the first");
    let server = setup.server.clone();
    let session = server
        .resolve_session_off_runtime(&named("a"))
        .await
        .expect("again");
    let guard = SessionClientGuard {
        session,
        server: server.clone(),
    };
    let leaving = std::thread::spawn(move || drop(guard));
    setup.entered.recv().expect("teardown started");
    let other = named("b");
    tokio::time::timeout(
        std::time::Duration::from_secs(90),
        server.resolve_session_off_runtime(&other),
    )
    .await
    .expect("not behind the teardown")
    .expect("created");
    setup.release.send(()).expect("release");
    leaving.join().expect("guard");
}

#[test]
fn the_refusal_tells_the_client_to_retry() {
    let error = StreamingError::ServerError("session 'a' is still closing; retry".to_string());
    assert_eq!(
        super::ws_session::refusal_reason(&error),
        "session is closing, retry"
    );
}
