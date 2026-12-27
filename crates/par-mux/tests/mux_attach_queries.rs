//! Two passthrough attaches on hosts that answer queries: the program in
//! the pane reads one reply to each, the daemon's.

#![cfg(all(unix, feature = "mux-bin", feature = "attach"))]

mod common;

use common::{wait_listening, MuxFixture, CEILING};
use par_term_emu_core::terminal::Terminal;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// An attach client on a PTY whose master side is a light-background
/// terminal that answers what it is asked.
struct Host {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
    output: Receiver<Vec<u8>>,
    seen: Vec<u8>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Host {
    fn attach(fixture: &MuxFixture) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_par-mux"));
        command.args(["attach", "--mode", "passthrough", "-t", "att", "--socket"]);
        command.arg(fixture.socket());
        command.env("PAR_MUX_CONFIG", fixture.client_config_path());
        let child = pair.slave.spawn_command(command).expect("spawn attach");
        let input = Arc::new(Mutex::new(pair.master.take_writer().expect("writer")));
        let mut from_child = pair.master.try_clone_reader().expect("reader");
        let replies = Arc::clone(&input);
        let (tx, output) = channel();
        std::thread::spawn(move || {
            let mut terminal = Terminal::new(80, 24);
            terminal.process(b"\x1b]11;#f0e0d0\x1b\\");
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = from_child.read(&mut buf) {
                terminal.process(&buf[..n]);
                // Written before the output is handed on, so what the test
                // types afterwards comes behind it.
                let answer = terminal.drain_responses();
                let mut writer = replies.lock().expect("writer lock");
                let _ = writer.write_all(&answer).and_then(|()| writer.flush());
                drop(writer);
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output,
            seen: Vec::new(),
            _master: pair.master,
        }
    }

    fn wait_for(&mut self, needle: &[u8]) {
        let deadline = Instant::now() + CEILING;
        while !self.seen.windows(needle.len()).any(|w| w == needle) {
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = self.output.recv_timeout(left).unwrap_or_else(|e| {
                panic!(
                    "{e}: no {} in {}",
                    needle.escape_ascii(),
                    self.seen.escape_ascii()
                )
            });
            self.seen.extend_from_slice(&chunk);
        }
    }

    fn type_bytes(&mut self, bytes: &[u8]) {
        let mut writer = self.input.lock().expect("writer lock");
        writer
            .write_all(bytes)
            .and_then(|()| writer.flush())
            .expect("type");
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn two_passthrough_clients_leave_one_reply_to_each_query() {
    let fixture = MuxFixture::new("attach-queries");
    let _daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    common::send(&mut client, "new-session -s att").expect("new-session");
    std::fs::write(fixture.client_config_path(), "[client]\n").expect("client config");

    let replies = fixture.dir().join("replies");
    let script = fixture.dir().join("ask.sh");
    std::fs::write(
        &script,
        format!(
            r#"stty raw -echo
printf '\033[c\033[99;99H\033[6n\033]11;?\007AS''KED'
got=
while :; do
    c=$(dd bs=1 count=1 2>/dev/null; echo x)
    got=$got${{c%x}}
    case $got in *END1*END2* | *END2*END1*) break ;; esac
done
printf %s "$got" >'{out}.tmp'
stty sane
mv '{out}.tmp' '{out}'
"#,
            out = replies.display()
        ),
    )
    .expect("script");

    let mut hosts = [Host::attach(&fixture), Host::attach(&fixture)];
    for host in &mut hosts {
        host.wait_for(b"\x1b[1;23r");
    }
    hosts[0].type_bytes(format!("sh '{}'\r", script.display()).as_bytes());
    for host in &mut hosts {
        host.wait_for(b"ASKED");
    }
    hosts[0].type_bytes(b"END1");
    hosts[1].type_bytes(b"END2");

    let got = common::test_wait::until(
        "the program's replies",
        CEILING,
        || std::fs::read(&replies).ok(),
        || "no replies file".to_string(),
    );
    let text = String::from_utf8_lossy(&got);
    assert_eq!(text.matches("\x1b[?").count(), 1, "DA1: {text:?}");
    assert_eq!(text.matches('R').count(), 1, "CPR: {text:?}");
    assert!(
        text.contains("\x1b[23;80R"),
        "the pane's last row: {text:?}"
    );
    assert_eq!(text.matches("]11;").count(), 1, "OSC 11: {text:?}");
    assert!(text.contains("]11;rgb:f0f0/e0e0/d0d0"), "{text:?}");
}
