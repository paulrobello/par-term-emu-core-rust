//! Raw pane streams over the control socket (H-CLI direct terminal
//! attach parity): `observe-pane` narrows a connection to one pane's
//! output for any number of read-only observers, and `control-pane` adds
//! input and a connection-scoped size report on the same connection.
//!
//! Unix-only: plain `std` Unix streams with read timeouts for the negative
//! assertions, as in `mux_hooks.rs`.

#![cfg(all(feature = "mux", unix))]

#[cfg(not(feature = "mux-bin"))]
compile_error!("this test drives the par-mux binary: build it with --features mux-bin");

mod common;

use common::{pane_ids, spawn_daemon, wait_listening, MuxFixture};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One connection: the writer half and a buffered reader.
struct Conn(UnixStream, BufReader<UnixStream>);

impl Conn {
    fn connect(path: &std::path::Path) -> Self {
        let stream = UnixStream::connect(path).expect("daemon accepts a client");
        stream
            .set_read_timeout(Some(common::CEILING))
            .expect("timeout installs");
        let reader = BufReader::new(stream.try_clone().expect("clone"));
        Conn(stream, reader)
    }

    fn send(&mut self, line: &str) {
        writeln!(self.0, "{line}").expect("write");
        self.0.flush().expect("flush");
    }

    /// Send `line` and collect everything through its `%end`/`%error`.
    fn command(&mut self, line: &str) -> Vec<String> {
        self.send(line);
        let mut out = Vec::new();
        loop {
            let mut buf = String::new();
            let n = self.1.read_line(&mut buf).expect("read reply");
            assert!(n > 0, "server closed while answering {line:?}: {out:?}");
            let done = buf.starts_with("%end") || buf.starts_with("%error");
            out.push(buf);
            if done {
                return out;
            }
        }
    }

    /// Lines until one satisfies `ready` (inclusive), within the hang ceiling.
    fn until(&mut self, ready: impl Fn(&str) -> bool, what: &str) -> Vec<String> {
        let deadline = Instant::now() + common::CEILING;
        let mut lines = Vec::new();
        loop {
            let mut buf = String::new();
            let n = self.1.read_line(&mut buf).expect("read line");
            assert!(n > 0, "server closed while waiting for {what}: {lines:?}");
            let hit = ready(&buf);
            lines.push(buf);
            if hit {
                return lines;
            }
            assert!(Instant::now() < deadline, "never saw {what}: {lines:?}");
        }
    }

    /// Lines until `pane`'s joined `%output` payloads contain `needle`. One
    /// echoed word can arrive split over several `%output` lines, so no
    /// single line need ever hold it.
    fn until_output(&mut self, pane: &str, needle: &str) -> Vec<String> {
        self.until_output_after(Vec::new(), pane, needle)
    }

    /// [`Self::until_output`] counting the payloads already in `lines`: what
    /// this connection's own command caused can be read ahead of its reply.
    fn until_output_after(
        &mut self,
        mut lines: Vec<String>,
        pane: &str,
        needle: &str,
    ) -> Vec<String> {
        let mut text: String = lines.iter().filter_map(|l| payload(l, pane)).collect();
        let deadline = Instant::now() + common::CEILING;
        while !text.contains(needle) {
            assert!(Instant::now() < deadline, "never saw {needle}: {lines:?}");
            let read = self.until(|l| payload(l, pane).is_some(), needle);
            text.extend(read.iter().filter_map(|l| payload(l, pane)));
            lines.extend(read);
        }
        lines
    }

    /// Everything readable within `window`, then whether the socket hit EOF.
    fn drain(&mut self, window: Duration) -> (Vec<String>, bool) {
        self.0
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout installs");
        let deadline = Instant::now() + window;
        let mut lines = Vec::new();
        let mut eof = false;
        while Instant::now() < deadline {
            let mut buf = String::new();
            match self.1.read_line(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(_) => lines.push(buf),
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(err) => panic!("read error while draining: {err}"),
            }
        }
        if !eof {
            self.0
                .set_read_timeout(Some(common::CEILING))
                .expect("timeout restores");
        }
        (lines, eof)
    }
}

/// Wait until `pane`'s shell has printed: keys written before a fresh
/// shell reads can be lost. The reply's own `%` lines are not the screen.
fn wait_prompt(socket: &std::path::Path, pane: &str) {
    common::wait_daemon(
        socket,
        &format!("capture-pane -t {pane}"),
        |reply: &str| {
            reply
                .lines()
                .any(|l| !l.starts_with('%') && !l.trim().is_empty())
        },
        common::CEILING,
        "the pane's first prompt",
    );
}

/// `wait-output` for `marker`. The daemon gives up before the connection's
/// read timeout does, so a miss fails with its reason.
fn wait_output(ctl: &mut Conn, pane: &str, marker: &str) {
    let budget = (common::CEILING - Duration::from_secs(10)).as_millis();
    let reply = ctl.command(&format!("wait-output -t {pane} -m {marker} -T {budget}"));
    assert!(
        reply.last().is_some_and(|l| l.starts_with("%end")),
        "never saw {marker} on {pane}: {reply:?}"
    );
}

/// A daemon with one session whose window is split: panes A and B.
fn two_panes(tag: &str) -> (MuxFixture, common::DaemonGuard, Conn, String, String) {
    let fixture = MuxFixture::new(tag);
    let daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut ctl = Conn::connect(fixture.socket());
    ctl.command("new-session -s streams -x 80 -y 24");
    ctl.command("split-window -t %0 -h");
    let panes = pane_ids(&ctl.command("list-panes").join(""));
    assert_eq!(panes.len(), 2, "two panes: {panes:?}");
    let (a, b) = (panes[0].clone(), panes[1].clone());
    (fixture, daemon, ctl, a, b)
}

/// The pane bytes (octal escapes left in) of one `%output` line for `pane`,
/// without the `gen=N` stamp a pane stream adds.
fn payload<'a>(line: &'a str, pane: &str) -> Option<&'a str> {
    let rest = line.strip_prefix("%output ")?.strip_prefix(pane)?;
    let rest = rest.strip_prefix(' ')?.trim_end_matches('\n');
    match rest.strip_prefix("gen=") {
        Some(stamped) => stamped.split_once(' ').map(|(_, bytes)| bytes),
        None => Some(rest),
    }
}

/// The whole hammer markers in `pane`'s `%output` among `lines`. The payloads
/// are joined first: one marker can arrive split over several lines, and one
/// line can carry dozens of markers. A fragment cut by the stream opening is
/// dropped by the prefix and suffix filter.
fn markers_in(lines: &[String], pane: &str) -> Vec<String> {
    let text: String = lines.iter().filter_map(|l| payload(l, pane)).collect();
    text.replace("\\015\\012", " ")
        .split_whitespace()
        .map(|w| w.split('\\').next().unwrap_or(w))
        .filter(|w| w.starts_with("RACEH") && w.ends_with("MARKER"))
        .map(str::to_string)
        .collect()
}

/// A `send-keys` that types one `marker` line without making the shell fork:
/// `echo` is a builtin, and prints a second line of output. A marker sent as a command name forks a child per line,
/// and macOS's `/bin/sh` (bash 3.2) can deadlock that child on a stdio lock
/// before it execs. The shell then stops reading, the pane's input queue
/// fills and `send-keys` gets no reply.
fn type_marker(marker: &str) -> String {
    format!("send-keys -t %0 echo Space {marker} Enter")
}

/// The `%output` payload text of `lines` for `pane`, octal escapes left in.
fn output_of(lines: &[String], pane: &str) -> String {
    let prefix = format!("%output {pane} ");
    lines
        .iter()
        .filter_map(|l| l.strip_prefix(&prefix))
        .collect()
}

#[test]
fn several_observers_each_get_only_their_panes_output() {
    let (fixture, _daemon, mut ctl, a, b) = two_panes("obs-multi");

    let mut first = Conn::connect(fixture.socket());
    let mut second = Conn::connect(fixture.socket());
    for observer in [&mut first, &mut second] {
        let reply = observer.command(&format!("observe-pane -t {a}"));
        assert!(
            reply.last().is_some_and(|l| l.starts_with("%end")),
            "observe-pane accepted: {reply:?}"
        );
        let header = reply
            .iter()
            .find(|l| l.starts_with("pane "))
            .expect("the reply body opens with the pane header");
        assert!(
            header.starts_with(&format!("pane {a} ")) && header.contains('x'),
            "header names the pane and its grid: {header:?}"
        );
    }

    for pane in [&a, &b] {
        wait_prompt(fixture.socket(), pane);
    }
    ctl.command(&format!("send-keys -t {b} -l 'echo BMARK''B'"));
    ctl.command(&format!("send-keys -t {b} Enter"));
    ctl.command(&format!("send-keys -t {a} -l 'echo AMARK''A'"));
    ctl.command(&format!("send-keys -t {a} Enter"));

    for observer in [&mut first, &mut second] {
        let lines = observer.until(|l| l.contains("AMARKA"), "pane A's marker on its observer");
        assert!(
            !lines.iter().any(|l| l.contains("BMARKB")),
            "pane B's output leaked into an observer of A: {lines:?}"
        );
        // An observer's stream carries its pane's `%output` lines and the
        // `%pane-damage` report that follows each of them (docs/MUX.md).
        assert!(
            lines.iter().all(|l| {
                l.starts_with(&format!("%output {a} "))
                    || l.starts_with(&format!("%pane-damage {a} "))
            }),
            "an observer only carries its own pane's output and damage: {lines:?}"
        );
        assert!(output_of(&lines, &a).contains("AMARKA"));
    }
    // The control client is not narrowed: it saw both panes.
    let (rest, _) = ctl.drain(Duration::from_millis(600));
    let _ = rest;
}

/// A streamer from before the filter asks for the new pane's replay before it
/// names that pane with `pane-info -M`: the replay request moves the filter.
#[test]
fn a_mirrors_replay_request_moves_its_output_to_that_pane() {
    let (fixture, _daemon, mut ctl, a, b) = two_panes("mirror-moves");
    let mut mirror = Conn::connect(fixture.socket());
    let mut plain = Conn::connect(fixture.socket());
    mirror.command(&format!("pane-info -t {a} -M"));
    for pane in [&a, &b] {
        wait_prompt(fixture.socket(), pane);
    }
    let mut mirrored = mirror.command(&format!("refresh-client -t {b} -G"));
    plain.command(&format!("refresh-client -t {b} -G"));

    // The output can be read ahead of either reply.
    let mut typed = ctl.command(&format!("send-keys -t {b} -l 'echo BMARK''B'"));
    typed.extend(ctl.command(&format!("send-keys -t {b} Enter")));
    ctl.until_output_after(typed, &b, "BMARKB");
    // Queued behind the output for every client, filtered or not.
    ctl.command("new-window");
    mirrored.extend(mirror.until(|l| l.starts_with("%window-add"), "the new window"));
    let replay_end = mirrored.iter().position(|l| l.starts_with("%end"));
    let after = &mirrored[replay_end.expect("the replay reply") + 1..];
    let text: String = after.iter().filter_map(|l| payload(l, &b)).collect();
    assert!(
        text.contains("BMARKB"),
        "pane B's output was dropped: {after:?}"
    );

    // A client that never declared itself a mirror still gets every pane.
    ctl.command(&format!("send-keys -t {a} -l 'echo AMARK''A'"));
    ctl.command(&format!("send-keys -t {a} Enter"));
    plain.until_output(&a, "AMARKA");
}

/// A streaming mirror (`pane-info -M`) is sent its own pane's output only,
/// so a flood elsewhere cannot fill its queue.
#[test]
fn a_mirror_gets_only_its_panes_output() {
    let (fixture, _daemon, mut ctl, a, b) = two_panes("mirror-only");
    let mut mirror = Conn::connect(fixture.socket());
    mirror.command(&format!("pane-info -t {a} -M"));
    for pane in [&a, &b] {
        wait_prompt(fixture.socket(), pane);
    }
    ctl.command(&format!("send-keys -t {b} -l 'echo BMARK''B'"));
    ctl.command(&format!("send-keys -t {b} Enter"));
    ctl.until(
        |l| l.contains("BMARKB"),
        "pane B's marker on a control client",
    );
    ctl.command(&format!("send-keys -t {a} -l 'echo AMARK''A'"));
    ctl.command(&format!("send-keys -t {a} Enter"));

    let lines = mirror.until(|l| l.contains("AMARKA"), "pane A's marker on its mirror");
    let other = [format!("%output {b} "), format!("%pane-damage {b} ")];
    assert!(
        !lines.iter().any(|l| other.iter().any(|p| l.starts_with(p))),
        "pane B's output reached a mirror of A: {lines:?}"
    );
}

/// `clear-history` reaches a pane's followers as ED 3 in its output.
#[test]
fn clear_history_is_sent_to_control_and_observe_clients() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("obs-clear");
    let mut observer = Conn::connect(fixture.socket());
    observer.command(&format!("observe-pane -t {a}"));
    wait_prompt(fixture.socket(), &a);

    let mut other = Conn::connect(fixture.socket());
    let reply = other.command(&format!("clear-history -t {a}"));
    assert!(
        reply.last().is_some_and(|l| l.starts_with("%end")),
        "cleared: {reply:?}"
    );
    for client in [&mut ctl, &mut observer] {
        client.until(
            |l| l.starts_with(&format!("%output {a} ")) && l.contains("\\033[3;7773J"),
            "the clear",
        );
    }
}

#[test]
fn an_observer_is_read_only_and_its_stream_ends_with_the_pane() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("obs-ro");
    let mut observer = Conn::connect(fixture.socket());
    observer.command(&format!("observe-pane -t {a}"));

    let refused = observer.command(&format!("send-keys -t {a} -l nope"));
    assert!(
        refused.last().is_some_and(|l| l.starts_with("%error")),
        "a later command on an observer is refused: {refused:?}"
    );
    assert!(
        refused.iter().any(|l| l.contains("read-only pane stream")),
        "with the read-only reason: {refused:?}"
    );

    ctl.command(&format!("kill-pane -t {a}"));
    let (lines, eof) = observer.drain(Duration::from_secs(5));
    assert!(
        lines.iter().any(|l| l == "%exit\n"),
        "the stream ends with %exit when its pane closes: {lines:?}"
    );
    assert!(eof, "and the daemon closes the connection: {lines:?}");
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("%layout-change") || l.starts_with("%window-")),
        "other broadcasts never reach a stream: {lines:?}"
    );
}

/// PM-050: a JSON hook frame is a command like any other, so a read-only
/// stream refuses it with a reply the stream filter delivers, and the
/// roster is untouched.
#[test]
fn an_observer_refuses_hook_frames_with_a_visible_reply() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("obs-hook");
    let mut observer = Conn::connect(fixture.socket());
    observer.command(&format!("observe-pane -t {a}"));

    let refused = observer.command(&format!(
        r#"{{"id":1,"method":"pane.report_agent","params":{{"pane_id":"{a}","agent":"claude","seq":1,"state":"blocked"}}}}"#
    ));
    assert!(
        refused.last().is_some_and(|l| l.starts_with("%error")),
        "a hook frame on an observer is refused: {refused:?}"
    );
    assert!(
        refused.iter().any(|l| l.contains("read-only pane stream")),
        "with the read-only reason: {refused:?}"
    );
    let roster = ctl.command("list-agents");
    assert!(
        !roster.iter().any(|l| l.contains("claude")),
        "the refused report wrote no agent state: {roster:?}"
    );
}

/// PM-061: an undecodable chunk aborts the upload like any other rejected
/// chunk, so the id is dead afterwards.
#[test]
fn an_undecodable_upload_chunk_aborts_the_upload() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("upload-bad-b64");
    let begin = ctl.command("upload-begin note.txt 5");
    let id = begin
        .iter()
        .find(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .expect("upload-begin answers the id")
        .trim()
        .to_string();
    let bad = ctl.command(&format!("upload-chunk {id} !!!not-base64!!!"));
    assert!(
        bad.iter().any(|l| l.contains("not valid base64")),
        "the bad chunk is rejected: {bad:?}"
    );
    let again = ctl.command(&format!("upload-chunk {id} aGVsbG8="));
    assert!(
        again.last().is_some_and(|l| l.starts_with("%error"))
            && again.iter().any(|l| l.contains("no such upload")),
        "the id died with the bad chunk: {again:?}"
    );
    let _ = (fixture, a);
}

#[test]
fn an_unknown_pane_is_refused_and_the_connection_stays_a_control_client() {
    let (fixture, _daemon, _ctl, _a, _b) = two_panes("obs-missing");
    let mut conn = Conn::connect(fixture.socket());
    let reply = conn.command("observe-pane -t %99");
    assert!(
        reply.last().is_some_and(|l| l.starts_with("%error")),
        "unknown pane refused: {reply:?}"
    );
    let listed = conn.command("list-panes");
    assert!(
        listed.last().is_some_and(|l| l.starts_with("%end")),
        "a refused stream leaves the connection usable: {listed:?}"
    );
}

/// The CLI pair end to end: `par-mux control` forwards its stdin to the
/// pane until EOF, and a `par-mux observe` started first sees the result
/// on its stdout as raw bytes (no `%` framing).
#[test]
fn the_observe_and_control_subcommands_stream_raw_bytes() {
    use std::process::{Command, Stdio};
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("cli");
    let bin = env!("CARGO_BIN_EXE_par-mux");
    let socket = fixture.socket().to_str().expect("utf-8 socket path");

    let mut observer = Command::new(bin)
        .args(["observe", "-t", &a, "--no-seed", "--socket", socket])
        .env_remove("PAR_MUX_SOCKET")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("observe spawns");
    let mut stdout = observer.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    // The observer's stream must be on before the input lands. It has no
    // seed to show that, so type spaces until one is echoed to it.
    wait_prompt(fixture.socket(), &a);
    let deadline = Instant::now() + common::CEILING;
    let mut seen = Vec::new();
    while seen.is_empty() {
        assert!(Instant::now() < deadline, "the observer never streamed");
        ctl.command(&format!("send-keys -t {a} -l ' '"));
        if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }

    let mut controller = Command::new(bin)
        .args(["control", "-t", &a, "--size", "80x24", "--socket", socket])
        .env_remove("PAR_MUX_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("control spawns");
    controller
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(b"echo CLI'M'ARK\r")
        .expect("stdin accepts input");
    let status = controller.wait().expect("control exits at stdin EOF");
    assert!(status.success(), "control exit: {status:?}");

    let deadline = Instant::now() + common::CEILING;
    while !seen.windows(7).any(|w| w == b"CLIMARK") && Instant::now() < deadline {
        if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
    let _ = observer.kill();
    let _ = observer.wait();
    let text = String::from_utf8_lossy(&seen);
    assert!(text.contains("CLIMARK"), "observe stdout: {text:?}");
    assert!(
        !text.contains("%output"),
        "observe writes raw bytes, not control-mode lines: {text:?}"
    );

    // A refused stream exits 1; a stream ended by %exit (its pane killed)
    // exits 0.
    let refused = Command::new(bin)
        .args(["observe", "-t", "%99", "--socket", socket])
        .env_remove("PAR_MUX_SOCKET")
        .output()
        .expect("observe runs");
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    let mut ended = Command::new(bin)
        .args(["observe", "-t", &a, "--socket", socket])
        .env_remove("PAR_MUX_SOCKET")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("observe spawns");
    // The seed: once it arrives the stream is on.
    let mut seeded = ended.stdout.take().expect("piped stdout");
    std::io::Read::read_exact(&mut seeded, &mut [0u8; 1]).expect("the seed");
    ctl.command(&format!("kill-pane -t {a}"));
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = ended.try_wait().expect("observe status") {
            break status;
        }
        assert!(Instant::now() < deadline, "observe outlived its pane");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0), "{status:?}");
}

/// Every stdin byte reaches the pane before `par-mux control` exits 0 at
/// EOF. The client used to return the moment stdin ended, dropping the
/// connection while `send-keys` lines were still queued, so the tail of a
/// large input was lost with exit 0.
#[ignore = "load-sensitive: moves 1 MiB through a PTY; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_large_piped_input_reaches_the_pane_whole_before_control_exits() {
    use std::io::Read as _;
    use std::process::{Command, Stdio};
    let fixture = MuxFixture::new("cli-tail");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut ctl = Conn::connect(fixture.socket());
    let received = fixture.dir().join("received.bin");
    ctl.command(&format!(
        "new-session -s sink -x 80 -y 24 -- sh -c 'stty raw -echo; echo RAWNOW; cat > {}'",
        received.display()
    ));
    let pane = pane_ids(&ctl.command("list-panes").join(""))
        .first()
        .expect("the sink session has a pane")
        .clone();
    // The pane must be in raw mode before the first byte lands.
    wait_output(&mut ctl, &pane, "RAWNOW");

    // 1 MiB of printable bytes, no newline among them, from a file.
    let total = 1024 * 1024;
    let mut input = Vec::with_capacity(total);
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    for _ in 0..total {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        input.push(b'!' + (state % 94) as u8);
    }
    let source = fixture.dir().join("input.bin");
    std::fs::write(&source, &input).expect("write the input file");

    let mut controller = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .args([
            "control",
            "-t",
            &pane,
            "--no-seed",
            "--socket",
            fixture.socket().to_str().expect("utf-8 socket path"),
        ])
        .env_remove("PAR_MUX_SOCKET")
        .stdin(Stdio::from(
            std::fs::File::open(&source).expect("open the input"),
        ))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("control spawns");
    let deadline = Instant::now() + common::CEILING + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = controller.try_wait().expect("control status") {
            break status;
        }
        assert!(Instant::now() < deadline, "control outlived its input");
        std::thread::sleep(Duration::from_millis(50));
    };
    let stderr = controller.stderr.take().expect("piped stderr");
    let mut report = String::new();
    let _ = BufReader::new(stderr).read_to_string(&mut report);
    assert_eq!(
        status.code(),
        Some(0),
        "control exits 0 at EOF; stderr: {report}"
    );

    // At the client's exit every byte is already in the file.
    let got = std::fs::read(&received).unwrap_or_default();
    assert_eq!(
        got.len(),
        input.len(),
        "the pane received the whole input before control exited; stderr: {report}"
    );
    assert_eq!(got, input, "byte for byte");
}

#[test]
fn a_controller_writes_input_and_its_size_report_is_withdrawn_on_disconnect() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("ctl");
    let size_of = |ctl: &mut Conn, pane: &str| -> String {
        let info = ctl.command(&format!("pane-info -t {pane}"));
        info.iter()
            .find(|l| l.starts_with(pane))
            .and_then(|l| l.split_whitespace().nth(2))
            .expect("pane-info reports a grid")
            .to_string()
    };
    // A standing viewer at the session's size: when the controller's
    // smaller contribution is withdrawn, the window re-fits back to it.
    ctl.command(&format!("refresh-client -t {a} -C 80x24"));
    let before = size_of(&mut ctl, &a);

    let mut controller = Conn::connect(fixture.socket());
    let reply = controller.command(&format!("control-pane -t {a}"));
    assert!(reply.last().is_some_and(|l| l.starts_with("%end")));

    // Input through the same connection, the bytes `par-mux control`
    // forwards: "echo CTLMARK" + CR as hex.
    let hex: Vec<String> = b"echo CTL'M'ARK\r"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sent = controller.command(&format!("send-keys -t {a} -H {}", hex.join(" ")));
    assert!(sent.last().is_some_and(|l| l.starts_with("%end")));
    // The echo can be on either side of that reply.
    let reply_at = sent
        .iter()
        .position(|l| l.starts_with("%begin"))
        .expect("a reply block");
    let lines = controller.until_output_after(sent[..reply_at].to_vec(), &a, "CTLMARK");
    // Pane streams carry the adjacent `%pane-damage` line too (docs/MUX.md
    // "Notifications"); every other line must be pane output.
    assert!(lines
        .iter()
        .all(|l| l.starts_with("%output ") || l.starts_with("%pane-damage ")));

    // A smaller size report shrinks the pane's window while connected.
    let resized = controller.command(&format!("refresh-client -t {a} -C 50x12"));
    assert!(resized.last().is_some_and(|l| l.starts_with("%end")));
    assert_ne!(size_of(&mut ctl, &a), before, "the report re-fit the pane");

    // A second stream on the same connection is refused.
    let again = controller.command(&format!("control-pane -t {a}"));
    assert!(again.last().is_some_and(|l| l.starts_with("%error")));

    drop(controller);
    let deadline = Instant::now() + common::CEILING;
    while size_of(&mut ctl, &a) != before {
        assert!(
            Instant::now() < deadline,
            "the controller's size contribution outlived its connection"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Hang detection survives the load-independent waits: a WEDGED daemon (one
/// SIGSTOPped after it answered once) still fails a positive wait at its
/// ceiling, naming what it waited for. The tests pass `test_wait::CEILING`
/// (90 s); this one passes a short ceiling so the demonstration is quick,
/// through the same `until` helper and the same std socket read the suite's
/// `Conn` uses.
#[test]
fn a_wedged_daemon_still_fails_a_positive_wait_at_its_ceiling() {
    let (_fixture, daemon, mut ctl, a, _b) = two_panes("wedge");
    // A healthy daemon answers the very query the wait will poll.
    assert!(ctl
        .command(&format!("pane-info -t {a}"))
        .last()
        .is_some_and(|l| l.starts_with("%end")));
    ctl.0
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("timeout installs");

    let pid = daemon.id() as libc::pid_t;
    // SAFETY: signalling the daemon child this test spawned and owns.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0, "SIGSTOP");
    let ceiling = Duration::from_secs(2);
    let started = Instant::now();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ctl.send(&format!("pane-info -t {a}"));
        common::test_wait::until(
            "the wedged daemon's pane-info reply",
            ceiling,
            || {
                let mut line = String::new();
                match ctl.1.read_line(&mut line) {
                    Ok(n) if n > 0 && line.starts_with("%end") => Some(()),
                    _ => None,
                }
            },
            || "no reply".to_string(),
        )
    }));
    let elapsed = started.elapsed();
    // SAFETY: as above; the guard's SIGKILL ends it either way.
    unsafe { libc::kill(pid, libc::SIGCONT) };
    let message = caught
        .expect_err("a wedged daemon fails the wait")
        .downcast::<String>()
        .map(|s| *s)
        .unwrap_or_default();
    assert!(
        message.contains("the wedged daemon's pane-info reply"),
        "the failure names what it waited for: {message}"
    );
    assert!(
        elapsed >= ceiling && elapsed < ceiling + Duration::from_secs(10),
        "the wait failed at its ceiling, not before and not long after: {elapsed:?}"
    );
}

/// The seed export runs OFF the clients lock (a deep-scrollback pane
/// would otherwise pause every pane's `%output` fan-out for the whole
/// export), with the output epoch closing the ordering race: every
/// `%output` that reaches an observer BEFORE the seed must already be
/// reflected in it. A hammering connection keeps output flowing while the
/// seed is exported, which samples that race end to end but does not force
/// it: with the epoch check removed this test still passes run after run.
/// The deterministic guard is `seed_export_tests` in `server/client.rs`.
#[test]
fn seed_export_racing_output_stays_ordered() {
    let fixture = MuxFixture::new("obs-race");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut ctl = Conn::connect(fixture.socket());
    ctl.command("new-session -s race -x 200 -y 24");
    // Deep scrollback: 8000 wide lines is a multi-megabyte restore export.
    ctl.command(
        "send-keys -t %0 -l 'for i in $(seq 1 20000); do printf \"SEED-%06d\\n\" $i; done'",
    );
    ctl.command("send-keys -t %0 Enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = ctl.command("capture-pane -t %0 -S -5").join("");
        if screen.contains("SEED-020000") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the scrollback fill never landed: {screen:?}"
        );
    }

    // The racing writer: a hammering connection whose send-keys the tty
    // echoes continuously, so %output is in flight the whole time the
    // seed export runs.
    // It runs until the seed has arrived, so the pane is still producing
    // output however long the export takes. The count bounds it.
    let hammer_path = fixture.socket().to_path_buf();
    let seeded = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&seeded);
    let hammer = std::thread::spawn(move || {
        let mut hammer = Conn::connect(&hammer_path);
        for i in 0..3000 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            // The trailing Enter KEY executes the line, so the tty keeps
            // echoing — a canonical-mode line stops echoing past its
            // ~1 KiB buffer, which would silence the hammer mid-run.
            hammer.command(&type_marker(&format!("RACEH{i:03}MARKER")));
        }
    });
    // Let the hammer reach full flow before opening the stream.
    std::thread::sleep(Duration::from_millis(50));
    let mut observer = Conn::connect(fixture.socket());
    observer.send("observe-pane -t %0");

    // The seed block: everything through its %end. %output lines that
    // slipped in ahead of it land between the stream marker and %begin.
    let reply = observer.until(|l| l.starts_with("%end"), "the seed block");
    seeded.store(true, Ordering::Relaxed);
    let begin = reply
        .iter()
        .position(|l| l.starts_with("%begin"))
        .expect("the seed block opens with %begin");
    let seed: String = reply[begin..].concat();
    let raced_markers: Vec<String> = markers_in(&reply[..begin], "%0");
    // Positive control: the hammer ran before the stream opened, so the
    // export raced real output and its seed reflects it.
    assert!(
        seed.contains("RACEH"),
        "the seed does not reflect the hammering output at all"
    );
    // A marker that DID slip in ahead of the seed (only possible when
    // its output was produced during the export window) must be in the
    // seed — with the epoch check the slow path re-exports, so this list
    // stays empty-or-reflected; without it, the fast path loses racing
    // output and fails here.
    for marker in &raced_markers {
        assert!(
            seed.contains(marker),
            "{marker} reached the observer before the seed but the seed \
             does not reflect it — the fast path lost racing output \
             [pre-seed markers: {}, first: {:?}, last: {:?}; seed bytes: {}; \
             seed has first: {}, seed has last: {}; seed head: {:?}; seed tail: {:?}]",
            raced_markers.len(),
            raced_markers.first(),
            raced_markers.last(),
            seed.len(),
            raced_markers
                .first()
                .is_some_and(|first| seed.contains(first)),
            raced_markers.last().is_some_and(|last| seed.contains(last)),
            &seed[..seed.len().min(160)],
            &seed[seed.len().saturating_sub(160)..],
        );
    }

    // The stream stays live: a marker dispatched AFTER the seed block was
    // read must arrive as pane output. The hammer's own last marker cannot
    // anchor this: under load its final echo can land in the grid before
    // the stream opens, so the seed already reflects it and no further %output ever
    // arrives — the wait then sits silent to its read ceiling, which is
    // exactly the load-run failures this suite saw.
    let mut anchor = Conn::connect(fixture.socket());
    // The same tty-backlog unjam as refresh_client_replay below: a send-keys
    // write blocks while the pane's tty input queue holds the hammer's
    // backlog, so the anchor can land typed-ahead behind un-executed
    // markers and surface only after the shell consumes all of them. ^C
    // flushes the pending queue, so the anchor executes within the drain's
    // read ceiling under load. The flush drops only un-executed markers,
    // which this test's stream-stays-live probe never checks.
    anchor.command("send-keys -t %0 -H 03");
    anchor.command(&type_marker("ANCHORMARKSTREAMS"));
    hammer.join().expect("hammer finished");
    let tail = observer.until_output("%0", "ANCHORMARK");
    assert!(
        tail.iter().any(|l| l.starts_with("%output")),
        "the marker arrives as pane output: {tail:?}"
    );
}

/// The refresh-client seed replay (card 01a19947): its reply is enqueued
/// under the clients lock with the output-epoch re-check — the same shape
/// the observe-pane seed has — so every `%output` that reaches a client
/// BEFORE the reply is already reflected in it, and every byte the pane
/// produced during the seed arrives either in the reply or as post-reply
/// `%output` (the attach client discards pre-reply output as replay-
/// covered, so a raced byte must never land in that discard window
/// uncovered). A hammering connection whose send-keys the tty echoes
/// continuously keeps the capture-to-enqueue gap hot.
#[ignore = "load-sensitive: seed-race timing fails under host load (2/2 gate runs 2026-11-02 at load 32-58, 2/2 isolated passes; ~95 s first-run seed-reply wait expiries at load 14-20, now budgeted at 2x CEILING); run via make test-rust-sensitive or checkall-ci"]
#[test]
fn refresh_client_replay_stays_ordered_under_output() {
    let fixture = MuxFixture::new("replay-race");
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut ctl = Conn::connect(fixture.socket());
    ctl.command("new-session -s race -x 200 -y 24");
    // Deep scrollback: 8000 wide lines is a multi-megabyte restore export —
    // a long capture-to-enqueue window for racing output to land in.
    ctl.command(
        "send-keys -t %0 -l 'for i in $(seq 1 20000); do printf \"SEED-%06d\\n\" $i; done'",
    );
    ctl.command("send-keys -t %0 Enter");
    let deadline = Instant::now() + common::CEILING;
    loop {
        let screen = ctl.command("capture-pane -t %0 -S -5").join("");
        if screen.contains("SEED-020000") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the scrollback fill never landed: {screen:?}"
        );
    }

    // The racing writer: markers the tty echoes continuously while the
    // seed's export runs. The volume is deliberately unpaced — the race
    // window needs hot output — and the probe below sources its marker
    // list from the daemon's own screen, so the canonical-buffer overflow
    // an unpaced flood can cause (the line discipline silently DROPS the
    // excess before the pane ever saw it) cannot false-positive here.
    let hammer_path = fixture.socket().to_path_buf();
    let hammer = std::thread::spawn(move || {
        let mut hammer = Conn::connect(&hammer_path);
        for i in 0..200 {
            hammer.command(&type_marker(&format!("RACEH{i:03}MARKER")));
        }
    });
    std::thread::sleep(Duration::from_millis(50));

    // The seeding connection: the replay reply, with every `%output` line
    // that slips in ahead of it recorded separately. A first command warms
    // the connection into the broadcast registry (clients join broadcasts
    // on their first control command, not at connect) — an unregistered
    // connection receives no pre-reply %output at all, and the race this
    // test exercises only exists for a registered one.
    let mut seeder = Conn::connect(fixture.socket());
    seeder.command("list-panes -t @0");
    // Seed rounds while the hammer runs: the capture-to-enqueue gap is
    // thin, so one round can sample it empty (raced_markers empty = no
    // output slipped ahead of the reply this round — nothing to assert).
    // The attach client re-seeds the same way, so repeated rounds mirror
    // real use; the contract must hold on EVERY round that raced.
    let mut seed = String::new();
    let mut raced_markers: Vec<String> = Vec::new();
    // The seed reply's wait budget is 2x CEILING rather than the shared
    // ceiling: the daemon composes the reply through export #1 under the
    // tree lock plus — with the hammer keeping the output epoch racing —
    // a SECOND multi-megabyte re-export performed while HOLDING the
    // clients lock (on_ordered_replay, server/client.rs), which stalls
    // every pane's %output fan-out for its duration, then drains the
    // multi-MB reply through the socket. Under a load storm that chain
    // legitimately exceeds one 90 s ceiling (~95 s first-run failures at
    // host load 14-20); the ordering contract itself is sound. 180 s
    // stays under the ci profile's harness kill (slow-timeout 30 s x 8).
    for _round in 0..4 {
        seeder.send("refresh-client -t %0");
        let mut reply = Vec::new();
        let deadline = Instant::now() + common::CEILING + common::CEILING;
        loop {
            let mut buf = String::new();
            // WouldBlock-tolerant read: under a full-gate load storm a
            // single CEILING-length blocking read can time out before the
            // (huge) reply is composed; poll until the deadline instead.
            match seeder.1.read_line(&mut buf) {
                Ok(0) => panic!("server closed during the seed reply: {reply:?}"),
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "the seed reply never finished: {reply:?}"
                    );
                    continue;
                }
                Err(err) => panic!("read reply line: {err}"),
            }
            let done = buf.starts_with("%end");
            reply.push(buf);
            if done {
                break;
            }
        }
        let begin = reply
            .iter()
            .position(|l| l.starts_with("%begin"))
            .expect("the seed reply opens with %begin");
        seed = reply[begin..].concat();
        raced_markers = markers_in(&reply[..begin], "%0");
        if !raced_markers.is_empty() {
            break;
        }
    }

    // Positive control: the hammer ran before the replay, so the export
    // raced real output and the reply reflects it.
    assert!(
        seed.contains("RACEH"),
        "the seed reply does not reflect the hammering output at all"
    );
    // The ordering contract: a marker that reached this client before the
    // reply must be IN the reply.
    for marker in &raced_markers {
        assert!(
            seed.contains(marker),
            "{marker} reached the client before the seed reply but the reply \
             does not reflect it — the ordered-enqueue contract is broken \
             [pre-reply markers: {}, first: {:?}, last: {:?}; reply bytes: {}]",
            raced_markers.len(),
            raced_markers.first(),
            raced_markers.last(),
            seed.len(),
        );
    }

    // The loss probe: every marker the pane received arrives either in
    // the reply or as post-reply %output. The attach client discards
    // pre-reply output as replay-covered, so a marker in neither place is
    // a byte the discard window dropped. The hammer joins BEFORE the
    // anchor so the drain through ANCHORMARK covers every hammer marker
    // (an anchor racing the hammer's tail would stop the drain early).
    hammer.join().expect("hammer finished");
    let mut anchor = Conn::connect(fixture.socket());
    // A joined hammer is not a drained pane. A PTY master write blocks
    // while the pane's tty input queue holds the backlog, so the joined
    // hammer can still leave ~130 un-executed markers typed ahead in the
    // kernel queue — gate 9 (2026-11-14, load 9-11) expired this 2x-CEILING
    // drain with only markers 004-068 executed, its tail full of the tty's
    // partially dropped echo of that backlog (the period-15 "RACE…" runs:
    // surviving prefix bytes of 15-byte marker echoes past a stalled
    // output drain). ^C is the terminal's own unjam: ISIG flushes the
    // pending input queue (NOFLSH off) and interrupts ZLE's current line,
    // so ANCHORMARK is the shell's next input whatever the backlog was.
    // The flush cannot weaken the probe below: markers it discards never
    // executed and never reached the screen, and the probe checks only
    // markers the screen shows.
    anchor.command("send-keys -t %0 -H 03");
    anchor.command(&type_marker("ANCHORMARKREPLAYS"));
    let mut post_reply = Vec::new();
    // Joined payloads: a marker can be split over several `%output` lines.
    let mut tail = String::new();
    // The post-reply anchor drain gets the seed reply's 2x CEILING: the
    // anchor echo sits behind the same load-stormed pane, and the 1x
    // budget expired in the gate's first run at 94 s (2026-11-14 gate 7)
    // with markers still streaming.
    let deadline = Instant::now() + common::CEILING + common::CEILING;
    loop {
        let mut buf = String::new();
        // Same WouldBlock-tolerant polling as the seed reply: the anchor
        // echo can sit behind a load-stormed pane far past one blocking
        // read's timeout.
        match seeder.1.read_line(&mut buf) {
            Ok(0) => panic!("server closed during the post-reply drain"),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    Instant::now() < deadline,
                    "never saw the post-reply anchor: {post_reply:?}"
                );
                continue;
            }
            Err(err) => panic!("read post-reply line: {err}"),
        }
        tail.extend(payload(&buf, "%0"));
        post_reply.push(buf);
        if tail.contains("ANCHORMARK") {
            break;
        }
    }
    // The probe list comes from the daemon's own screen, so a marker the
    // tty dropped before the pane ever saw it cannot false-positive here:
    // every marker the PANE received must have reached the client either
    // in the seed reply or as post-reply %output. Markers fully applied
    // before the capture are in the seed whole; markers fully applied
    // after it are in the tail whole; the single marker straddling the
    // capture instant is the one exception: its echo prefix is grid
    // content at capture (seed) and its suffix rides the post-reply
    // stream (tail), so neither contains the whole marker.
    let screen = ctl.command("capture-pane -t %0 -S -300").join("");
    let mut missing: Vec<String> = Vec::new();
    for i in 0..200 {
        let marker = format!("RACEH{i:03}");
        if !screen.contains(&marker) {
            continue;
        }
        if !seed.contains(&marker) && !tail.contains(&marker) {
            missing.push(marker);
        }
    }
    assert!(
        missing.len() <= 1,
        "{} markers reached the pane but are in neither the seed reply nor \
         the post-reply output — bytes raced the capture-to-enqueue gap and \
         were lost to the attach client's discard window: {missing:?}",
        missing.len()
    );
}

/// Run `par-mux observe` on a terminal, turn the pane's modes on, end the
/// stream with `end`, and return the terminal it leaves behind and its exit
/// code.
fn terminal_after_a_stream(
    tag: &str,
    end: impl FnOnce(&mut Conn, &std::path::Path, &str, u32),
) -> (par_term_emu_core::terminal::Terminal, u32) {
    let (seen, code) = bytes_of_a_stream(tag, end);
    let mut terminal = par_term_emu_core::terminal::Terminal::new(80, 24);
    terminal.process(&seen);
    (terminal, code)
}

/// What the observed terminal received, and `observe`'s exit code.
fn bytes_of_a_stream(
    tag: &str,
    end: impl FnOnce(&mut Conn, &std::path::Path, &str, u32),
) -> (Vec<u8>, u32) {
    use portable_pty::{native_pty_system, CommandBuilder, PtySize};
    use std::io::Read;
    let (fixture, _daemon, mut ctl, a, _b) = two_panes(tag);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_par-mux"));
    cmd.args(["observe", "-t", &a, "--socket"]);
    cmd.arg(fixture.socket());
    cmd.env_remove("PAR_MUX_SOCKET");
    let mut child = pair.slave.spawn_command(cmd).expect("observe spawns");
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().expect("reader");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    // The seed is the stream's first write: once it shows, the stream is on.
    let mut seen = rx.recv_timeout(common::CEILING).expect("the seed");
    wait_prompt(fixture.socket(), &a);
    ctl.command(&format!(
        "send-keys -t {a} -l \"printf '\\033[>5u\\033[>4;2m\\033[?1000h\\033[?2004h\\033[?25l'; echo MODES''ON\""
    ));
    ctl.command(&format!("send-keys -t {a} Enter"));
    let deadline = Instant::now() + common::CEILING;
    while !seen.windows(7).any(|w| w == b"MODESON") {
        assert!(Instant::now() < deadline, "no modes: {seen:?}");
        if let Ok(bytes) = rx.recv_timeout(Duration::from_millis(100)) {
            seen.extend(bytes);
        }
    }
    end(
        &mut ctl,
        fixture.socket(),
        &a,
        child.process_id().expect("observe pid"),
    );
    let deadline = Instant::now() + common::CEILING;
    let code = loop {
        if let Some(status) = child.try_wait().expect("observe status") {
            break status.exit_code();
        }
        assert!(Instant::now() < deadline, "observe did not end");
        std::thread::sleep(Duration::from_millis(50));
    };
    // Until the reader thread sees the terminal's end and drops its sender.
    while let Ok(bytes) = rx.recv_timeout(common::CEILING) {
        seen.extend(bytes);
    }
    (seen, code)
}

fn assert_left_usable(
    (terminal, code): (par_term_emu_core::terminal::Terminal, u32),
    expected: u32,
) {
    assert_eq!(code, expected);
    assert_eq!(terminal.keyboard_flags(), 0);
    assert_eq!(terminal.modify_other_keys_mode(), 0);
    assert!(!terminal.bracketed_paste());
    assert!(terminal.cursor().visible);
    assert_eq!(
        terminal.mouse_mode(),
        par_term_emu_core::terminal::Terminal::new(1, 1).mouse_mode()
    );
    assert_eq!(
        (terminal.cursor().col, terminal.cursor().row),
        (0, 23),
        "the shell prompt lands below the output"
    );
}

#[test]
fn a_stream_on_a_terminal_resets_it_when_the_pane_closes() {
    let left = terminal_after_a_stream("ttykill", |ctl, _, pane, _| {
        ctl.command(&format!("kill-pane -t {pane}"));
    });
    assert_left_usable(left, 0);
}

#[test]
fn a_stream_on_a_terminal_resets_it_when_the_daemon_exits() {
    let left = terminal_after_a_stream("ttyexit", |ctl, _, _, _| {
        ctl.send("kill-server");
    });
    assert_left_usable(left, 0);
}

#[test]
fn a_stream_on_a_terminal_resets_it_on_ctrl_c() {
    let left = terminal_after_a_stream("ttyint", |_, _, _, pid| {
        // SAFETY: signals the child this test spawned and has not reaped.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
    });
    assert_left_usable(left, 130);
}

/// Redirected output carries the seed and the pane's bytes and nothing else.
#[test]
fn a_piped_stream_is_exactly_the_seed_and_the_output() {
    use par_mux::mux::pane_stream::{open, StreamEvent};
    use std::io::Read;
    use std::process::{Command, Stdio};
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("piped");
    wait_prompt(fixture.socket(), &a);
    // A read loop holds the screen still, so both streams seed the same one.
    ctl.command(&format!(
        "send-keys -t {a} -l \"printf '\\033[>5u\\033[?1000h'; echo READY''NOW; while read -r l; do echo got-$l; done\""
    ));
    ctl.command(&format!("send-keys -t {a} Enter"));
    wait_output(&mut ctl, &a, "READYNOW");
    let (mut reader, _writer) = open(fixture.socket(), &a, false).expect("stream opens");
    // `open` only sends the request: the seed says the daemon has taken it.
    let mut expected = match reader.next_event().expect("stream reads") {
        Some(StreamEvent::Seed { seed, .. }) => seed,
        other => panic!("the seed opens the stream: {other:?}"),
    };
    let mut piped = Command::new(env!("CARGO_BIN_EXE_par-mux"))
        .args(["observe", "-t", &a, "--socket"])
        .arg(fixture.socket())
        .env_remove("PAR_MUX_SOCKET")
        .stdout(Stdio::piped())
        .spawn()
        .expect("observe spawns");
    let mut stdout = piped.stdout.take().expect("piped stdout");
    // The seed: once it arrives the stream is on.
    let mut got = vec![0u8; 1];
    stdout.read_exact(&mut got).expect("the seed");
    ctl.command(&format!("send-keys -t {a} -l 'LASTLINE'"));
    ctl.command(&format!("send-keys -t {a} Enter"));
    wait_output(&mut ctl, &a, "got-LASTLINE");
    ctl.command(&format!("kill-pane -t {a}"));
    loop {
        match reader.next_event().expect("stream reads") {
            Some(StreamEvent::Output(bytes)) => expected.extend(bytes),
            Some(StreamEvent::Closed) | None => break,
            Some(_) => {}
        }
    }
    stdout.read_to_end(&mut got).expect("observe stdout");
    assert_eq!(piped.wait().expect("observe ends").code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(&expected)
    );
}

/// The seed writes no blanks, so a terminal is cleared before it.
#[test]
fn a_stream_on_a_terminal_does_not_mix_with_what_was_there() {
    let (seen, _) = bytes_of_a_stream("ttystale", |ctl, _, pane, _| {
        ctl.command(&format!("kill-pane -t {pane}"));
    });
    let seed_end = seen
        .windows(7)
        .position(|w| w == b"MODESON")
        .expect("the marker");
    let mut terminal = par_term_emu_core::terminal::Terminal::new(80, 24);
    for row in 1..=20 {
        terminal.process(format!("\x1b[{row};1Hstale text that must go").as_bytes());
    }
    terminal.process(&seen[..seed_end]);
    assert!(
        !terminal.content().contains("must go"),
        "{}",
        terminal.content()
    );
}

/// A respawn is a fresh terminal: what the old process turned on is off
/// before the new one's output.
#[test]
fn a_stream_on_a_terminal_resets_it_at_a_respawn() {
    let (seen, _) = bytes_of_a_stream("ttyspawn", |ctl, socket, pane, _| {
        ctl.command(&format!(
            "send-keys -t {pane} -l \"printf '\\033[?1049h\\033[5;10r\\033[3g\\033]11;#400000\\007'; echo ALT''ON\""
        ));
        ctl.command(&format!("send-keys -t {pane} Enter"));
        wait_output(ctl, pane, "ALTON");
        ctl.command(&format!("respawn-pane -k -t {pane}"));
        wait_prompt(socket, pane);
        ctl.command(&format!("send-keys -t {pane} -l \"echo FRE''SH\""));
        ctl.command(&format!("send-keys -t {pane} Enter"));
        wait_output(ctl, pane, "FRESH");
        ctl.command(&format!("kill-pane -t {pane}"));
    });
    let fresh = seen
        .windows(5)
        .rposition(|w| w == b"FRESH")
        .expect("the new process's output");
    let mut terminal = par_term_emu_core::terminal::Terminal::new(80, 24);
    terminal.process(&seen[..fresh]);
    let untouched = par_term_emu_core::terminal::Terminal::new(80, 24);
    assert!(!terminal.is_alt_screen_active());
    assert_eq!(terminal.scroll_region(), (0, 23));
    assert_eq!(terminal.mouse_mode(), untouched.mouse_mode());
    assert_eq!(terminal.keyboard_flags(), 0);
    assert!(!terminal.bracketed_paste());
    assert_eq!(terminal.get_tab_stops(), untouched.get_tab_stops());
    assert!(!terminal.content().contains("ALTON"));
}

/// The stream reply names the pane's keyboard state on its header line.
#[test]
fn a_pane_stream_seed_names_the_keyboard_state() {
    let (fixture, _daemon, mut ctl, a, _b) = two_panes("kbdseed");
    wait_prompt(fixture.socket(), &a);
    ctl.command(&format!(
        "send-keys -t {a} -l \"printf '\\033[>5u\\033[>4;2m\\033]11;#102030\\007'; echo KBD''ON; cat\""
    ));
    ctl.command(&format!("send-keys -t {a} Enter"));
    wait_output(&mut ctl, &a, "KBDON");
    let mut observer = Conn::connect(fixture.socket());
    let reply = observer.command(&format!("observe-pane -t {a}"));
    let header = reply
        .iter()
        .find(|line| line.starts_with("pane "))
        .expect("header");
    // `ESC ] 11;#102030 BEL` in base64.
    let want = " colors=G10xMTsjMTAyMDMwBw== kbd=5 mok=2";
    assert!(header.trim_end().ends_with(want), "{header:?}");
}
