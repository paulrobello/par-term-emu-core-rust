//! A refresh or a lag resync draws nothing twice: what its snapshot holds is
//! cut from the rest of the viewer's stream, and everything else arrives.

use super::*;
use crate::streaming::session::OutputCut;
use std::time::Duration;
use tokio::sync::broadcast;

/// What a viewer's xterm would hold.
pub(crate) struct Viewer {
    screen: Terminal,
    pub(crate) rx: broadcast::Receiver<ServerMessage>,
    cut: OutputCut,
}

impl Viewer {
    pub(crate) fn join(session: &StreamSessionState) -> Self {
        let (connect, rx, cut) = session.join_output("viewer", false, false);
        let ServerMessage::Connected {
            cols,
            rows,
            initial_screen,
            ..
        } = connect
        else {
            panic!("connect message");
        };
        let screen = drawn(cols, rows, initial_screen.as_deref().unwrap_or_default());
        Self { screen, rx, cut }
    }

    pub(crate) fn refresh(&mut self, session: &StreamSessionState) {
        let (replies, cut) = StreamingServer::refresh_replies(session, false, &self.rx);
        self.cut = cut;
        replies.into_iter().for_each(|msg| self.draw(msg));
    }

    fn resync(&mut self, session: &StreamSessionState) {
        let (frames, cut) = session.lag_resync(&self.rx);
        self.cut = cut;
        frames.into_iter().for_each(|msg| self.draw(msg));
    }

    fn draw(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::Refresh {
                cols,
                rows,
                screen_content,
            } => self.screen = drawn(cols, rows, &screen_content),
            ServerMessage::Resize { cols, rows } => self.screen.resize(cols.into(), rows.into()),
            ServerMessage::Output { data, .. } => self.screen.process(data.as_bytes()),
            _ => {}
        }
    }

    /// Run the session loop's receive arm over everything sent so far,
    /// returning the other messages passed through.
    pub(crate) async fn catch_up(&mut self, session: &StreamSessionState) -> Vec<ServerMessage> {
        let mut others = Vec::new();
        mark_end(session).await;
        loop {
            let received = tokio::time::timeout(std::time::Duration::from_secs(90), self.rx.recv())
                .await
                .unwrap_or_else(|_| panic!("no END: {}", text(&self.screen)));
            match received {
                Ok(msg) => match self.cut.apply(msg) {
                    Some(msg @ (ServerMessage::Output { .. } | ServerMessage::Resize { .. })) => {
                        self.draw(msg)
                    }
                    Some(ServerMessage::Title { title }) if title == "fin" => break,
                    Some(msg) => others.push(msg),
                    None => {}
                },
                Err(broadcast::error::RecvError::Lagged(_)) => self.resync(session),
                Err(broadcast::error::RecvError::Closed) => panic!("closed"),
            }
        }
        others
    }

    /// Size, then scrollback and screen text, equal the session's.
    pub(crate) fn assert_matches(&self, terminal: &RwLock<Terminal>) {
        let terminal = terminal.read();
        assert_eq!(self.screen.size(), terminal.size(), "size");
        assert_eq!(text(&self.screen), text(&terminal), "scrollback and screen");
    }
}

/// Once the broadcaster has sent all output, send a title after it.
async fn mark_end(session: &StreamSessionState) {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while !session.all_sent() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("all output broadcast");
    session.broadcast(ServerMessage::title("fin".to_string()));
}

fn drawn(cols: u16, rows: u16, content: &str) -> Terminal {
    let mut screen = Terminal::with_scrollback(cols.into(), rows.into(), 10_000);
    screen.process(content.as_bytes());
    screen
}

fn text(terminal: &Terminal) -> String {
    let grid = terminal.active_grid();
    let line = |cells: &[par_term_emu_core::cell::Cell]| {
        let line: String = cells.iter().map(|cell| cell.c()).collect();
        line.trim_end().to_string()
    };
    let history = (0..grid.scrollback_len()).filter_map(|i| grid.scrollback_line(i).map(line));
    let screen = (0..grid.rows()).filter_map(|i| grid.row(i).map(line));
    let mut lines: Vec<String> = history.chain(screen).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// A shell session with its broadcaster not yet running.
struct Shell {
    session: Arc<StreamSessionState>,
    terminal: Arc<RwLock<Terminal>>,
    producer: Arc<crate::streaming::session::OutputProducer>,
}

impl Shell {
    fn new() -> Self {
        let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 10_000)));
        let session = Arc::new(StreamSessionState::new(
            "shell".into(),
            Arc::clone(&terminal),
            None,
            true,
        ));
        let producer = session.output_producer();
        Self {
            session,
            terminal,
            producer,
        }
    }

    fn print(&self, text: &str) {
        let mut term = self.terminal.write();
        term.process(text.as_bytes());
        self.producer.applied(text.as_bytes(), term.size());
    }

    fn resize(&self, cols: usize, rows: usize) {
        let mut term = self.terminal.write();
        term.resize(cols, rows);
        self.producer.applied(&[], term.size());
    }

    async fn pump(&self) {
        let producer = Arc::clone(&self.producer);
        tokio::task::spawn_blocking(move || producer.pump())
            .await
            .expect("pump");
    }

    fn broadcast(&self) {
        let session = Arc::clone(&self.session);
        tokio::spawn(async move { session.output_broadcaster_loop().await });
    }

    /// Print `END`, deliver everything and compare.
    async fn finish(&self, viewer: &mut Viewer) -> Vec<ServerMessage> {
        self.print("END\r\n");
        self.pump().await;
        let others = viewer.catch_up(&self.session).await;
        viewer.assert_matches(&self.terminal);
        others
    }

    fn history(&self) {
        for n in 0..40 {
            self.print(&format!("line {n}\r\n"));
        }
    }
}

async fn waiting(rx: &broadcast::Receiver<ServerMessage>, frames: usize) {
    while rx.len() < frames {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_refresh_cuts_output_and_a_resize_not_yet_broadcast() {
    let shell = Shell::new();
    let mut viewer = Viewer::join(&shell.session);
    shell.history();
    shell.resize(100, 30);
    shell.print("after\r\n");
    viewer.refresh(&shell.session);
    shell.broadcast();
    shell.finish(&mut viewer).await;
}

#[tokio::test]
async fn a_refresh_cuts_frames_waiting_in_the_receiver_and_keeps_the_rest() {
    let shell = Shell::new();
    let mut viewer = Viewer::join(&shell.session);
    shell.broadcast();
    shell.history();
    shell.pump().await;
    waiting(&viewer.rx, 1).await;
    shell
        .session
        .broadcast(ServerMessage::title("kept".to_string()));
    shell.resize(100, 30);
    shell.print("after\r\n");
    shell.pump().await;
    waiting(&viewer.rx, 4).await;
    // Plus output the broadcaster may or may not have sent yet.
    shell.print("tail\r\n");
    viewer.refresh(&shell.session);
    let others = shell.finish(&mut viewer).await;
    assert!(
        matches!(&others[..], [ServerMessage::Title { title }] if title == "kept"),
        "{others:?}"
    );
}

/// The page resets on a refresh, so the reply must bring the pictures back.
#[tokio::test]
async fn a_refresh_carries_the_images_oldest_first() {
    let shell = Shell::new();
    let viewer = Viewer::join(&shell.session);
    shell.print("\x1b_Ga=T,f=24,s=1,v=1,i=1;/wD/\x1b\\");
    shell.print("\r\n\x1b_Ga=T,f=24,s=1,v=1,i=2;/wD/\x1b\\");
    let (replies, _) = StreamingServer::refresh_replies(&shell.session, false, &viewer.rx);
    let ids: Vec<u64> = replies
        .iter()
        .filter_map(|msg| match msg {
            ServerMessage::InlineImage { image_id, .. } => Some(*image_id),
            _ => None,
        })
        .collect();
    assert!(matches!(replies[0], ServerMessage::Refresh { .. }));
    assert_eq!(ids.len(), 2, "{replies:?}");
    assert!(ids[0] < ids[1], "oldest first: {ids:?}");
}

/// The first refresh's cut is still unused when the second arrives.
#[tokio::test]
async fn a_second_refresh_replaces_the_first_cut() {
    let shell = Shell::new();
    let mut viewer = Viewer::join(&shell.session);
    shell.history();
    viewer.refresh(&shell.session);
    shell.print("between\r\n");
    viewer.refresh(&shell.session);
    shell.broadcast();
    shell.finish(&mut viewer).await;
}

#[tokio::test]
async fn a_lag_resync_cuts_what_it_already_holds() {
    let shell = Shell::new();
    let mut viewer = Viewer::join(&shell.session);
    shell.broadcast();
    // A frame of text and a resize each round: far past the channel.
    for n in 0..120 {
        shell.print(&format!("line {n}\r\n"));
        shell.resize(80 + n % 7, 24);
        shell.pump().await;
    }
    while shell.session.output_tx.capacity() < shell.session.output_tx.max_capacity() {
        tokio::task::yield_now().await;
    }
    shell.print("unsent\r\n");
    shell.finish(&mut viewer).await;
}

/// A session nobody counts for keeps every later frame.
#[tokio::test]
async fn an_uncounted_session_cuts_nothing() {
    let session = Arc::new(StreamSessionState::new(
        "plain".into(),
        Arc::new(RwLock::new(Terminal::new(80, 24))),
        None,
        true,
    ));
    let viewer = Viewer::join(&session);
    session.broadcast(ServerMessage::output("queued".to_string()));
    let (_, mut cut) = StreamingServer::refresh_replies(&session, false, &viewer.rx);
    let queued = ServerMessage::output("queued".to_string());
    assert!(cut.apply(queued).is_some());
    assert_eq!(session.lag_resync(&viewer.rx).0.len(), 2, "no size frame");
}

/// Over a socket, on the plain listener and on the HTTP route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_socket_refresh_is_followed_by_no_repeat() {
    for enable_http in [false, true] {
        socket_refresh(enable_http).await;
    }
}

async fn socket_refresh(enable_http: bool) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("port")
        .port();
    let terminal = Arc::new(RwLock::new(Terminal::with_scrollback(80, 24, 10_000)));
    let server = Arc::new(StreamingServer::with_config(
        Arc::clone(&terminal),
        format!("127.0.0.1:{port}"),
        StreamingConfig {
            enable_http,
            ..StreamingConfig::default()
        },
    ));
    let session = server.get_session("default").expect("default");
    let shell = Shell {
        producer: session.output_producer(),
        session,
        terminal,
    };
    let serve = tokio::spawn(Arc::clone(&server).start());
    let url = if enable_http {
        format!("ws://127.0.0.1:{port}/ws")
    } else {
        format!("ws://127.0.0.1:{port}")
    };
    let mut socket = loop {
        match tokio_tungstenite::connect_async(&url).await {
            Ok((socket, _)) => break socket,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    let mut screen = drawn(80, 24, "");
    let mut refreshed = false;
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(90), socket.next())
            .await
            .unwrap_or_else(|_| panic!("no END: {}", text(&screen)))
            .expect("open")
            .expect("frame");
        let Message::Binary(data) = frame else {
            continue;
        };
        match crate::streaming::proto::decode_server_message(&data).expect("decode") {
            ServerMessage::Connected { .. } => {
                // Held by the producer, so unsent when the refresh is taken.
                shell.history();
                shell.resize(100, 30);
                let request =
                    crate::streaming::proto::encode_client_message(&ClientMessage::RequestRefresh)
                        .expect("encode");
                socket
                    .send(Message::Binary(request.into()))
                    .await
                    .expect("send");
            }
            ServerMessage::Refresh {
                cols,
                rows,
                screen_content,
            } => {
                screen = drawn(cols, rows, &screen_content);
                refreshed = true;
                shell.print("END\r\n");
                shell.pump().await;
                mark_end(&shell.session).await;
            }
            ServerMessage::Title { title } if title == "fin" => break,
            ServerMessage::Resize { cols, rows } => screen.resize(cols.into(), rows.into()),
            ServerMessage::Output { data, .. } => screen.process(data.as_bytes()),
            _ => {}
        }
    }
    assert!(refreshed);
    let terminal = shell.terminal.read();
    assert_eq!(screen.size(), terminal.size(), "http={enable_http}");
    assert_eq!(text(&screen), text(&terminal), "http={enable_http}");
    server.shutdown("done".to_string());
    serve.abort();
}

/// A refresh sends its images only to a viewer that takes graphics events.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_sends_no_image_to_a_viewer_without_graphics() {
    use crate::streaming::proto::{decode_server_message, encode_client_message};
    use crate::streaming::protocol::EventType;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    for (events, images) in [
        (vec![EventType::Output], 0),
        (vec![EventType::Output, EventType::Graphics], 1),
    ] {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("port")
            .port();
        let terminal = Arc::new(RwLock::new(Terminal::new(80, 24)));
        terminal
            .write()
            .process(b"\x1b_Ga=T,f=24,s=1,v=1,i=1;/wD/\x1b\\");
        let server = Arc::new(StreamingServer::with_config(
            terminal,
            format!("127.0.0.1:{port}"),
            StreamingConfig::default(),
        ));
        let serve = tokio::spawn(Arc::clone(&server).start());
        let url = format!("ws://127.0.0.1:{port}");
        let mut socket = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            loop {
                match tokio_tungstenite::connect_async(&url).await {
                    Ok((socket, _)) => break socket,
                    Err(_) => tokio::task::yield_now().await,
                }
            }
        })
        .await
        .expect("connect");
        for request in [
            ClientMessage::Subscribe { events },
            ClientMessage::RequestRefresh,
            ClientMessage::Ping,
        ] {
            let data = encode_client_message(&request).expect("encode");
            socket
                .send(Message::Binary(data.into()))
                .await
                .expect("send");
        }
        // The pong follows every reply of the refresh.
        let mut seen = 0;
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(90), socket.next())
                .await
                .expect("frame in time")
                .expect("open")
                .expect("frame");
            let Message::Binary(data) = frame else {
                continue;
            };
            match decode_server_message(&data).expect("decode") {
                ServerMessage::InlineImage { .. } => seen += 1,
                ServerMessage::Pong => break,
                _ => {}
            }
        }
        assert_eq!(seen, images);
        server.shutdown("done".to_string());
        serve.abort();
    }
}

/// A session and how its output reaches it: applied to the terminal, then
/// queued for the broadcaster.
pub(crate) type Source = (
    Arc<StreamSessionState>,
    Arc<RwLock<Terminal>>,
    Box<dyn Fn(&str)>,
);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Point {
    Join,
    Refresh,
    Lag,
}

/// Split each sequence at every byte around a join, a refresh and a lag
/// resync; the viewer must end up as the session's terminal.
pub(crate) async fn split_everywhere(source: impl Fn() -> Source) {
    const SEQUENCES: &[&str] = &[
        "\x1b[31;1mX",
        "\x1b[3\n1mX",
        "\x1b]0;title\x07X",
        "\x1bP$qm\x1b\\X",
        "\x1b_Ga=q,i=1,s=1,v=1;AAAA\x1b\\X",
        "\x1b_Yjunk\x1b\\X",
        "\x1b[?2026hsync\x1b[?2026lX",
    ];
    for sequence in SEQUENCES {
        for at in 1..sequence.len() {
            for point in [Point::Join, Point::Refresh, Point::Lag] {
                // Whether the first part is broadcast before the snapshot.
                for sent in [false, true] {
                    split_once(&source, sequence, at, point, sent).await;
                }
            }
        }
    }
}

async fn split_once(
    source: &impl Fn() -> Source,
    sequence: &str,
    at: usize,
    point: Point,
    sent: bool,
) {
    let what = format!("{sequence:?} at {at}, {point:?}, sent={sent}");
    let (session, terminal, print) = source();
    let print = |text: &str| tokio::task::block_in_place(|| print(text));
    let broadcast = || {
        let session = Arc::clone(&session);
        tokio::spawn(async move { session.output_broadcaster_loop().await });
    };
    let all_sent = || async {
        while !session.all_sent() {
            tokio::task::yield_now().await;
        }
    };
    let mut viewer = Viewer::join(&session);
    if sent {
        broadcast();
    }
    print("a");
    // Text is buffered only in reads after the one that began the update.
    let begin = "\x1b[?2026h";
    match sequence[..at].strip_prefix(begin) {
        Some(buffered) => {
            print(begin);
            print(buffered);
        }
        None => print(&sequence[..at]),
    }
    if sent {
        all_sent().await;
    }
    match point {
        Point::Join => viewer = Viewer::join(&session),
        // The second finds the first's cut unused.
        Point::Refresh => {
            viewer.refresh(&session);
            viewer.refresh(&session);
        }
        Point::Lag => {
            // Push the viewer off the channel, its first part with it.
            for _ in 0..150 {
                session.broadcast(ServerMessage::bell());
            }
            let lagged = viewer.rx.try_recv();
            assert!(
                matches!(lagged, Err(broadcast::error::TryRecvError::Lagged(_))),
                "{what}: {lagged:?}"
            );
            viewer.resync(&session);
            // Take what is still queued now: a second lag later would resync
            // from the finished screen and hide the split.
            while let Ok(msg) = viewer.rx.try_recv() {
                if let Some(msg) = viewer.cut.apply(msg) {
                    viewer.draw(msg);
                }
            }
        }
    }
    session.broadcast(ServerMessage::title("between".to_string()));
    if !sent {
        broadcast();
    }
    print(&sequence[at..]);
    viewer.catch_up(&session).await;
    let terminal = terminal.read();
    assert_eq!(viewer.screen.size(), terminal.size(), "{what}");
    assert_eq!(text(&viewer.screen), text(&terminal), "{what}");
    assert_eq!(
        viewer.screen.export_screen_restore_sequence(),
        terminal.export_screen_restore_sequence(),
        "{what}"
    );
    session.shutdown("done".into());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shell_viewer_completes_a_split_sequence() {
    split_everywhere(|| {
        let shell = Shell::new();
        let session = Arc::clone(&shell.session);
        let terminal = Arc::clone(&shell.terminal);
        let print = move |text: &str| {
            shell.print(text);
            shell.producer.pump();
        };
        (session, terminal, Box::new(print))
    })
    .await;
}
