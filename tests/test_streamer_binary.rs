//! End-to-end checks against the built `par-term-streamer` binary.
#![cfg(all(unix, feature = "streaming-bin"))]

use futures_util::{SinkExt, StreamExt};
use par_term_emu_core_rust::streaming::proto::{decode_server_message, encode_client_message};
use par_term_emu_core_rust::streaming::{ClientMessage, ServerMessage};
use par_term_emu_core_rust::terminal::Terminal;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

struct Server(Child, String);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start the server on an ephemeral port and read its address off the banner.
fn serve(home: &std::path::Path, extra: &[&str]) -> Server {
    let args = ["--host", "127.0.0.1", "--port", "0", "--shell", "/bin/sh"];
    let mut server = Server(start(home, &[&args[..], extra].concat()), String::new());
    let log = read_banner(&mut server, home, "WebSocket URL: ", Duration::MAX);
    let url = log.rsplit_once("WebSocket URL: ").expect("marker").1;
    server.1 = url.trim_end().to_string();
    server
}

/// The server's stdout up to the line holding `marker`, waiting `patience` for
/// each line. A thread goes on draining the rest.
fn read_banner(
    server: &mut Server,
    home: &std::path::Path,
    marker: &str,
    patience: Duration,
) -> String {
    let stdout = server.0.stdout.take().expect("stdout");
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let failed = line.is_err();
            let _ = sender.send(line);
            if failed {
                break;
            }
        }
    });
    let mut log = String::new();
    loop {
        let line = match lines.recv_timeout(patience) {
            Ok(Ok(line)) => line,
            other => {
                let what = format!("no {marker:?} line: {other:?}");
                start_failed(server, home, &what, &log)
            }
        };
        log.push_str(&line);
        log.push('\n');
        if line.contains(marker) {
            return log;
        }
    }
}

/// Fail with how the server ended and what it wrote.
fn start_failed(server: &mut Server, home: &std::path::Path, what: &str, stdout: &str) -> ! {
    // timing: observation window: the server must keep running.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let status = loop {
        match server.0.try_wait().expect("status") {
            Some(status) => break status.to_string(),
            None if std::time::Instant::now() >= deadline => break "still running".into(),
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let stderr = std::fs::read(home.join(STDERR)).expect("stderr file");
    let stderr = String::from_utf8_lossy(&stderr);
    // The clear-text password tests use values holding "notareal".
    let shown = |text: &str| -> String {
        text.lines()
            .map(|line| match line.contains("notareal") {
                true => "<line withheld: password value>\n".to_string(),
                false => format!("{line}\n"),
            })
            .collect()
    };
    let (stdout, stderr) = (shown(stdout), shown(&stderr));
    panic!("{what}; server: {status}\n--- stdout ---\n{stdout}--- stderr ---\n{stderr}");
}

/// Connect a viewer and apply what it receives until `done`.
async fn view(url: &str, done: impl Fn(&Terminal, &str) -> bool) {
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect");
    let mut screen = Terminal::with_scrollback(80, 24, 1000);
    let mut streamed = String::new();
    let watched = tokio::time::timeout(Duration::from_secs(30), async {
        while !done(&screen, &streamed) {
            let frame = socket.next().await.expect("open").expect("frame");
            let Message::Binary(data) = frame else {
                continue;
            };
            match decode_server_message(&data).expect("decode") {
                ServerMessage::Connected { initial_screen, .. } => {
                    screen.process(initial_screen.unwrap_or_default().as_bytes());
                }
                ServerMessage::Output { data, .. } => {
                    screen.process(data.as_bytes());
                    streamed.push_str(&data);
                }
                _ => {}
            }
        }
    })
    .await;
    assert!(watched.is_ok(), "timed out: {}", screen.content());
}

fn rows_reading(screen: &Terminal, text: &str) -> usize {
    screen
        .content()
        .lines()
        .filter(|line| line.trim_end() == text)
        .count()
}

/// A macro that types `keys` and presses enter.
fn macro_file(keys: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().expect("temp file");
    writeln!(file, "name: t\ncreated: 0\nduration: 0\nevents:").expect("write");
    writeln!(file, "- type: delay\n  duration: 500\n  timestamp: 0").expect("write");
    for key in keys.chars().map(String::from).chain(["enter".into()]) {
        let key = match key.as_str() {
            " " => "space".into(),
            _ => key,
        };
        let key = key.replace('\'', "''");
        writeln!(file, "- type: key\n  key: '{key}'\n  timestamp: 0").expect("write");
    }
    file
}

#[tokio::test]
async fn a_looping_macro_plays_to_a_viewer_again_and_again() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_file("echo h''i");
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &["--macro-file", path, "--macro-loop"]);
    view(&server.1, |screen, _| rows_reading(screen, "hi") >= 2).await;
}

#[tokio::test]
async fn a_finished_macro_leaves_the_server_and_its_screen_up() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_file("echo h''i");
    let path = file.path().to_str().expect("path");
    let mut server = serve(home.path(), &["--macro-file", path]);
    view(&server.1, |screen, _| rows_reading(screen, "hi") == 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.0.try_wait().expect("status").is_none(), "exited");
    view(&server.1, |screen, _| rows_reading(screen, "hi") == 1).await;
}

/// Far more multi-byte text than one PTY read holds arrives unchanged.
#[tokio::test]
async fn long_non_ascii_output_is_not_cut_into_replacement_characters() {
    let home = tempfile::tempdir().expect("home");
    let script = home.path().join("p.sh");
    std::fs::write(
        &script,
        "i=0; while [ $i -lt 2000 ]; do printf '\\342\\224\\200%.0s' 1 2 3 4 5 6 7 8 9 0; \
         i=$((i+1)); done; echo; echo D''ONE\n",
    )
    .expect("script");
    let file = macro_file(&format!("sh {}", script.display()));
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &["--macro-file", path]);
    view(&server.1, |_, streamed| {
        assert!(!streamed.contains('\u{FFFD}'), "a character was cut");
        streamed.contains("DONE") && streamed.matches('\u{2500}').count() == 20_000
    })
    .await;
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_message(socket: &mut Socket) -> ServerMessage {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(30), socket.next())
            .await
            .expect("a message")
            .expect("open")
            .expect("frame");
        if let Message::Binary(data) = frame {
            return decode_server_message(&data).expect("decode");
        }
    }
}

/// Connect to a shell-mode server; returns the socket and its snapshot.
async fn join(url: &str) -> (Socket, String) {
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("connect");
    loop {
        if let ServerMessage::Connected { initial_screen, .. } = next_message(&mut socket).await {
            return (socket, initial_screen.unwrap_or_default());
        }
    }
}

async fn send(socket: &mut Socket, message: ClientMessage) {
    let wire = encode_client_message(&message).expect("encode");
    socket
        .send(Message::Binary(wire.into()))
        .await
        .expect("send");
}

/// Shell output far longer than one PTY read reaches the viewer unchanged.
#[tokio::test]
async fn shell_output_is_not_cut_into_replacement_characters() {
    let home = tempfile::tempdir().expect("home");
    let script = home.path().join("p.sh");
    std::fs::write(
        &script,
        "i=0; while [ $i -lt 2000 ]; do printf '\\342\\224\\200%.0s' 1 2 3 4 5 6 7 8 9 0; \
         i=$((i+1)); done; echo; echo D''ONE\n",
    )
    .expect("script");
    let server = serve(home.path(), &["--read-write"]);
    let (mut socket, _) = join(&server.1).await;
    let command = format!("sh {}\n", script.display());
    send(&mut socket, ClientMessage::input(command)).await;
    let mut streamed = String::new();
    while !streamed.contains("DONE") {
        if let ServerMessage::Output { data, .. } = next_message(&mut socket).await {
            streamed.push_str(&data);
        }
    }
    assert!(!streamed.contains('\u{FFFD}'), "a character was cut");
    assert_eq!(streamed.matches('\u{2500}').count(), 20_000);
}

fn line_numbers(text: &str) -> impl Iterator<Item = u64> + '_ {
    text.split('\n')
        .filter_map(|line| line.trim().strip_prefix('L')?.parse().ok())
}

/// A viewer joining while the shell prints is not sent what its snapshot
/// already holds.
#[tokio::test]
async fn a_joiner_of_a_printing_shell_gets_no_line_twice() {
    let home = tempfile::tempdir().expect("home");
    let script = home.path().join("p.sh");
    std::fs::write(
        &script,
        "n=0; while [ $n -lt 40000 ]; do o=''; i=0; while [ $i -lt 20 ]; do n=$((n+1)); \
         o=\"${o}L$n\\n\"; i=$((i+1)); done; printf \"$o\"; sleep 0.007; done\n",
    )
    .expect("script");
    let server = serve(home.path(), &["--read-write"]);
    let (mut first, _) = join(&server.1).await;
    let command = format!("sh {}\n", script.display());
    send(&mut first, ClientMessage::input(command)).await;
    let mut printed = String::new();
    while !printed.contains("L100") {
        if let ServerMessage::Output { data, .. } = next_message(&mut first).await {
            printed.push_str(&data);
        }
    }
    tokio::spawn(async move { while first.next().await.is_some() {} });
    for _ in 0..15 {
        let (mut socket, snapshot) = join(&server.1).await;
        let mut screen = Terminal::with_scrollback(80, 24, 1000);
        screen.process(snapshot.as_bytes());
        let held = line_numbers(&screen.content()).max().expect("lines");
        let mut streamed = String::new();
        while streamed.matches('\n').count() < 3 {
            if let ServerMessage::Output { data, .. } = next_message(&mut socket).await {
                streamed.push_str(&data);
            }
        }
        let after_partial = streamed.split_once('\n').expect("a line").1;
        let next = line_numbers(after_partial).next().expect("a number");
        assert!(
            (held..=held + 2).contains(&next),
            "snapshot ends at L{held}, stream goes on at L{next}"
        );
    }
}

/// A client's resize is announced once; asking for the same size again is
/// not news.
#[tokio::test]
async fn each_resize_is_announced_once() {
    let home = tempfile::tempdir().expect("home");
    let server = serve(home.path(), &["--read-write"]);
    let (mut socket, _) = join(&server.1).await;
    send(&mut socket, ClientMessage::resize(100, 30)).await;
    let mut sizes = Vec::new();
    while sizes.is_empty() {
        if let ServerMessage::Resize { cols, rows } = next_message(&mut socket).await {
            sizes.push((cols, rows));
        }
    }
    send(&mut socket, ClientMessage::resize(100, 30)).await;
    // Past the forwarder's idle wake, which must not repeat it either.
    tokio::time::sleep(Duration::from_secs(2)).await;
    send(&mut socket, ClientMessage::input("echo D''ONE\n".into())).await;
    let mut streamed = String::new();
    while !streamed.contains("DONE") {
        match next_message(&mut socket).await {
            ServerMessage::Output { data, .. } => streamed.push_str(&data),
            ServerMessage::Resize { cols, rows } => sizes.push((cols, rows)),
            _ => {}
        }
    }
    assert_eq!(sizes, [(100, 30)]);
}

async fn read_until(socket: &mut Socket, streamed: &mut String, needle: &str) {
    while !streamed.contains(needle) {
        if let ServerMessage::Output { data, .. } = next_message(socket).await {
            streamed.push_str(&data);
        }
    }
}

/// A shell that exits is restarted and takes input again; the character its
/// last output cut in two is dropped.
#[tokio::test]
async fn an_exited_shell_is_restarted_after_its_cut_off_tail() {
    let home = tempfile::tempdir().expect("home");
    let server = serve(home.path(), &["--read-write"]);
    let (mut socket, _) = join(&server.1).await;
    // The cut byte must be the child's last output: bash prints `exit` when an
    // interactive shell leaves, and after it U+FFFD is the right decoding.
    send(
        &mut socket,
        ClientMessage::input("exec printf 'C''UT\\342'\n".into()),
    )
    .await;
    let mut streamed = String::new();
    // Typing before the new shell's prompt can echo behind the cut byte on
    // the old terminal, where it rightly reads as U+FFFD.
    while !streamed
        .split_once("CUT")
        .is_some_and(|(_, after)| after.contains("$ "))
    {
        if let ServerMessage::Output { data, .. } = next_message(&mut socket).await {
            streamed.push_str(&data);
        }
    }
    let restarted = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        // Input sent before the new shell is attached is lost: send again.
        while !streamed.contains("BACK") {
            send(&mut socket, ClientMessage::input("echo BA''CK\n".into())).await;
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                read_until(&mut socket, &mut streamed, "BACK"),
            )
            .await;
        }
    })
    .await;
    assert!(restarted.is_ok(), "no restarted shell: {streamed}");
    assert!(!streamed.contains('\u{FFFD}'), "the cut byte was sent");
}

/// Without restart, an exited shell is reaped and leaves no zombie.
#[tokio::test]
async fn an_exited_shell_without_restart_leaves_no_zombie() {
    let home = tempfile::tempdir().expect("home");
    let server = serve(home.path(), &["--read-write", "--no-restart-shell"]);
    let (mut socket, _) = join(&server.1).await;
    send(
        &mut socket,
        ClientMessage::input("echo P''ID=$$=; exit\n".into()),
    )
    .await;
    let mut streamed = String::new();
    read_until(&mut socket, &mut streamed, "PID=").await;
    while !streamed
        .split("PID=")
        .nth(1)
        .is_some_and(|s| s.contains('='))
    {
        if let ServerMessage::Output { data, .. } = next_message(&mut socket).await {
            streamed.push_str(&data);
        }
    }
    let pid = streamed
        .split("PID=")
        .nth(1)
        .and_then(|s| s.split('=').next());
    let pid: libc::pid_t = pid.expect("pid").parse().expect("number");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    // SAFETY: signal 0 only asks whether the pid still exists.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(std::time::Instant::now() < deadline, "{pid} not reaped");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `--macro-speed` scales the delays: a minute-long pause at speed 100 ends
/// within the test's patience.
#[tokio::test]
async fn macro_speed_shortens_the_delays() {
    let home = tempfile::tempdir().expect("home");
    let mut file = macro_file("echo h''i");
    writeln!(file, "- type: delay\n  duration: 60000\n  timestamp: 0").expect("write");
    for key in ["e", "x", "i", "t", "enter"] {
        writeln!(file, "- type: key\n  key: {key}\n  timestamp: 0").expect("write");
    }
    let path = file.path().to_str().expect("path");
    let mut server = serve(home.path(), &["--macro-file", path, "--macro-speed", "100"]);
    let exited = tokio::time::timeout(Duration::from_secs(30), async {
        while server.0.try_wait().expect("status").is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(exited.is_ok(), "the delay was not scaled");
    let status = server.0.wait().expect("status");
    assert!(status.success(), "the shell exiting is no error: {status}");
}

/// A preset session whose program exits gets that program again, not the
/// default shell.
#[tokio::test]
async fn a_restarted_preset_session_runs_its_preset_again() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("home");
    let script = home.path().join("preset.sh");
    std::fs::write(&script, "#!/bin/sh\necho PRESET-$$\nread line\n").expect("script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let preset = format!("p={}", script.display());
    let server = serve(home.path(), &["--read-write", "--preset", &preset]);
    let url = format!("{}/?session=a&preset=p", server.1);
    let (mut socket, snapshot) = join(&url).await;
    let mut streamed = snapshot;
    read_until(&mut socket, &mut streamed, "PRESET-").await;
    streamed.clear();
    let restarted = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        // Each line ends the running program; the next one must be the preset.
        while !streamed.contains("PRESET-") {
            send(&mut socket, ClientMessage::input("go\n".into())).await;
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                read_until(&mut socket, &mut streamed, "PRESET-"),
            )
            .await;
        }
    })
    .await;
    assert!(restarted.is_ok(), "the preset did not return: {streamed:?}");
}

/// Where [`start`] puts the server's stderr, under its home.
const STDERR: &str = "server-stderr.log";

/// Start the server with exactly `args`, stdout piped. Stderr goes to a file,
/// which never blocks the server.
fn start(home: &std::path::Path, args: &[&str]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_par-term-streamer"))
        .args(args)
        .env("HOME", home)
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(home.join(STDERR)).expect("stderr file"))
        .spawn()
        .expect("start the server")
}

/// The port a server started with `--port 0` got, from its banner line. A port
/// picked here and released could be taken before the server binds it.
fn banner_port(line: &str) -> Option<String> {
    let url = line.split_once("WebSocket URL: ")?.1;
    let port = url.trim_end_matches("/ws").rsplit_once(':')?.1;
    Some(port.to_string())
}

/// A named host must be listened on over HTTPS, not only over the others.
#[tokio::test]
async fn https_listens_on_a_named_host() {
    let home = tempfile::tempdir().expect("home");
    let cert = home.path().join("cert.pem");
    let key = home.path().join("key.pem");
    let made = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        ])
        .args(["-subj", "/CN=localhost"])
        .args(["-addext", "subjectAltName=DNS:localhost"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stderr(Stdio::null())
        .status()
        .expect("openssl");
    assert!(made.success(), "openssl made no certificate");
    let child = start(
        home.path(),
        &[
            "--host",
            "localhost",
            "--port",
            "0",
            "--shell",
            "/bin/sh",
            "--enable-http",
            "--tls-cert",
            cert.to_str().expect("path"),
            "--tls-key",
            key.to_str().expect("path"),
        ],
    );
    let mut server = Server(child, String::new());
    let patience = Duration::from_secs(30);
    let log = read_banner(&mut server, home.path(), "WebSocket URL: ", patience);
    let port = log.lines().find_map(banner_port).expect("the port");
    let address = format!("localhost:{port}");
    let connected = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    if connected.is_err() {
        let what = format!("nothing listens on {address}");
        start_failed(&mut server, home.path(), &what, &log);
    }
}

/// A macro file with these event lines.
fn macro_events(events: &str) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().expect("temp file");
    writeln!(file, "name: t\ncreated: 0\nduration: 0\nevents:\n{events}").expect("write");
    file
}

fn signal_server(server: &Server, signal: libc::c_int) {
    // SAFETY: kill takes no pointers; the pid is this test's child.
    unsafe { libc::kill(server.0.id() as libc::pid_t, signal) };
}

async fn exits_within(server: &mut Server, limit: Duration) -> bool {
    tokio::time::timeout(limit, async {
        while server.0.try_wait().expect("status").is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok()
}

/// A program that does not read its input must not stop Ctrl+C.
#[tokio::test]
async fn a_macro_blocked_on_input_does_not_stop_ctrl_c() {
    let home = tempfile::tempdir().expect("home");
    let mut events = String::from("- type: key\n  key: 'sleep 3600'\n  timestamp: 500\n");
    events.push_str("- type: key\n  key: enter\n  timestamp: 600\n");
    // Whole lines: an unfinished one over the limit is dropped, not held.
    let long = "x".repeat(100);
    // About 100 KB: Linux buffers tens of KiB before a write blocks.
    for _ in 0..1000 {
        events.push_str(&format!("- type: key\n  key: {long}\n  timestamp: 1000\n"));
        events.push_str("- type: key\n  key: enter\n  timestamp: 1000\n");
    }
    let file = macro_events(&events);
    let path = file.path().to_str().expect("path");
    let mut server = serve(home.path(), &["--macro-file", path]);
    let (mut socket, _) = join(&server.1).await;
    // The echo stops once the terminal takes no more input.
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_secs(5)
        || tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .is_ok_and(|frame| frame.is_some())
    {
        // timing: hang guard.
        assert!(started.elapsed() < Duration::from_secs(30), "never quiet");
        let _ = tokio::time::timeout(Duration::from_millis(200), socket.next()).await;
    }
    signal_server(&server, libc::SIGINT);
    assert!(
        exits_within(&mut server, std::time::Duration::from_secs(90)).await,
        "still running 10 s after SIGINT"
    );
}

/// Macro mode takes the same signals as the other modes.
#[tokio::test]
async fn macro_mode_ignores_sighup_and_shuts_down_on_sigterm() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_file("echo h''i");
    let path = file.path().to_str().expect("path");
    let mut server = serve(home.path(), &["--macro-file", path]);
    let (mut socket, mut streamed) = join(&server.1).await;
    read_until(&mut socket, &mut streamed, "hi").await;
    signal_server(&server, libc::SIGHUP);
    assert!(
        !exits_within(&mut server, Duration::from_secs(1)).await,
        "SIGHUP ended the server"
    );
    signal_server(&server, libc::SIGTERM);
    let told = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while let Some(Ok(frame)) = socket.next().await {
            if let Message::Binary(data) = frame {
                if let Ok(ServerMessage::Shutdown { .. }) = decode_server_message(&data) {
                    return true;
                }
            }
        }
        false
    })
    .await;
    assert_eq!(told, Ok(true), "no Shutdown message");
    assert!(exits_within(&mut server, std::time::Duration::from_secs(90)).await);
    let status = server.0.wait().expect("status");
    assert!(status.success(), "{status}");
}

/// A delay written by `add_delay` is waited for once.
#[tokio::test]
async fn a_macro_delay_is_waited_for_once() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_events(
        "- type: delay\n  duration: 1000\n  timestamp: 1000\n\
         - type: key\n  key: QQQ\n  timestamp: 1000\n\
         - type: delay\n  duration: 6000\n  timestamp: 7000\n\
         - type: key\n  key: ZZZ\n  timestamp: 7000",
    );
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &["--macro-file", path]);
    let (mut socket, mut streamed) = join(&server.1).await;
    read_until(&mut socket, &mut streamed, "QQQ").await;
    let first = std::time::Instant::now();
    read_until(&mut socket, &mut streamed, "ZZZ").await;
    let gap = first.elapsed();
    assert!(
        // timing: a delay waited twice makes this 11 s.
        gap > Duration::from_millis(5500) && gap < Duration::from_millis(9000),
        "a 6 s delay took {gap:?}"
    );
}

/// Stats messages received over `window`.
async fn stats_within(socket: &mut Socket, window: Duration) -> usize {
    let mut count = 0;
    let _ = tokio::time::timeout(window, async {
        loop {
            if let ServerMessage::SystemStats { .. } = next_message(socket).await {
                count += 1;
            }
        }
    })
    .await;
    count
}

const STATS: [&str; 3] = ["--enable-system-stats", "--system-stats-interval", "1"];

#[tokio::test]
async fn macro_viewers_get_system_stats() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_file("true");
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &[&STATS[..], &["--macro-file", path]].concat());
    let (mut socket, _) = join(&server.1).await;
    let told = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        while !matches!(
            next_message(&mut socket).await,
            ServerMessage::SystemStats { .. }
        ) {}
    })
    .await;
    assert!(told.is_ok(), "no system stats");
}

/// A session that ended leaves no collector behind, so a reused id gets one
/// message per interval.
#[tokio::test]
async fn an_ended_session_stops_collecting_stats() {
    let home = tempfile::tempdir().expect("home");
    let server = serve(
        home.path(),
        &[&STATS[..], &["--read-write", "--no-restart-shell"]].concat(),
    );
    let url = format!("{}/?session=a", server.1);
    for _ in 0..3 {
        let (mut socket, _) = join(&url).await;
        send(&mut socket, ClientMessage::input("exit\n".into())).await;
        let ended = tokio::time::timeout(std::time::Duration::from_secs(90), async {
            while let Some(Ok(_)) = socket.next().await {}
        })
        .await;
        assert!(ended.is_ok(), "the session did not end");
    }
    let (mut socket, _) = join(&url).await;
    let count = stats_within(&mut socket, Duration::from_millis(4500)).await;
    assert!((1..=6).contains(&count), "{count} stats messages in 4.5 s");
}

#[tokio::test]
async fn macro_viewers_are_sent_the_theme() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_file("true");
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &["--macro-file", path, "--theme", "dracula"]);
    let (mut socket, _) = tokio_tungstenite::connect_async(&server.1)
        .await
        .expect("connect");
    let theme = loop {
        if let ServerMessage::Connected { theme, .. } = next_message(&mut socket).await {
            break theme;
        }
    };
    assert_eq!(theme.map(|t| t.name).as_deref(), Some("dracula"));
}

/// `--read-write` does not let a viewer change the playback terminal.
#[tokio::test]
async fn macro_viewers_stay_read_only() {
    let home = tempfile::tempdir().expect("home");
    let file = macro_events(
        "- type: key\n  key: 'stty size; echo D$((1))NE'\n  timestamp: 3000\n\
         - type: key\n  key: enter\n  timestamp: 3000",
    );
    let path = file.path().to_str().expect("path");
    let server = serve(home.path(), &["--macro-file", path, "--read-write"]);
    let (mut socket, _) = tokio_tungstenite::connect_async(&server.1)
        .await
        .expect("connect");
    let (readonly, mut streamed) = loop {
        if let ServerMessage::Connected {
            readonly,
            initial_screen,
            ..
        } = next_message(&mut socket).await
        {
            break (readonly, initial_screen.unwrap_or_default());
        }
    };
    assert_eq!(readonly, Some(true));
    send(&mut socket, ClientMessage::resize(20, 5)).await;
    read_until(&mut socket, &mut streamed, "D1NE\r").await;
    assert!(streamed.contains("24 80"), "resized: {streamed:?}");
}

/// One HTTP request with Basic credentials; the status line.
async fn status_of(port: &str, user: &str, password: &str) -> String {
    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    let request = format!(
        "GET /sessions HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Authorization: Basic {token}\r\nConnection: close\r\n\r\n"
    );
    let address = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(std::time::Duration::from_secs(90), async {
        loop {
            if let Ok(stream) = tokio::net::TcpStream::connect(&address).await {
                break stream;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("listening");
    stream.write_all(request.as_bytes()).await.expect("request");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.expect("reply");
    reply.lines().next().unwrap_or_default().to_string()
}

/// A hash-shaped value in an unrecognised format still works as the password,
/// and startup says so without printing it.
#[tokio::test]
async fn a_hash_shaped_clear_text_password_is_warned_about() {
    // Not real credentials: the shapes `crypt` and `htpasswd -nB` produce.
    for value in [
        "$6$saltsalt$notarealdigest",
        "$2x$05$notarealsaltnotarealdigest",
        "admin:$2y$05$notarealsaltnotarealdigest",
    ] {
        let home = tempfile::tempdir().expect("home");
        let file = home.path().join("password");
        std::fs::write(&file, format!("{value}\n")).expect("write");
        let child = start(
            home.path(),
            &[
                "--port",
                "0",
                "--shell",
                "/bin/sh",
                "--enable-http",
                "--http-user",
                "admin",
                "--http-password-file",
                file.to_str().expect("path"),
            ],
        );
        let mut server = Server(child, String::new());
        let patience = Duration::from_secs(30);
        let log = read_banner(&mut server, home.path(), "Press Ctrl+C", patience);
        assert!(
            log.lines()
                .any(|l| l.contains("WARN") && l.contains("used as clear text")),
            "no warning for a {value:.3} value:\n{log}"
        );
        assert!(!log.contains("notareal"), "the value was printed");
        let port = log.lines().find_map(banner_port).expect("the port");
        let status = status_of(&port, "admin", value).await;
        assert!(status.contains("200"), "{status}");
    }
}
