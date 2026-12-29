//! The real `par-mux attach` passthrough client attaching to a pane stopped
//! inside an escape sequence: its status row draws, and the rest of the
//! sequence does not show as text.

#![cfg(all(unix, feature = "mux-bin", feature = "attach"))]

mod common;

use common::{send, spawn_daemon, wait_listening, MuxFixture, CEILING};
use par_term_emu_core::terminal::Terminal;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const SESSION: &str = "splitstatus";

/// Feed the client's output to `host`, a stand-in for its terminal, until
/// `done` holds for the screen.
fn host_until(
    host: &mut Terminal,
    output: &Receiver<Vec<u8>>,
    what: &str,
    done: impl Fn(&str) -> bool,
) {
    let deadline = Instant::now() + CEILING;
    while !done(&host.content()) {
        assert!(
            Instant::now() < deadline,
            "never saw {what}: {:?}",
            host.content()
        );
        match output.recv_timeout(Duration::from_millis(100)) {
            Ok(bytes) => host.process(&bytes),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("client gone before {what}"),
        }
    }
}

fn status_row_has_session(screen: &str) -> bool {
    screen
        .lines()
        .nth(23)
        .is_some_and(|row| row.contains(SESSION))
}

/// The pane prints `opener`, waits, then prints `rest`; a client attaches in
/// between. Both are `printf` formats.
fn attach_mid_sequence(tag: &str, opener: &str, rest: &str) {
    let fixture = MuxFixture::new(tag);
    let _daemon = spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let dir = fixture.dir().to_path_buf();
    let (printed, resume) = (dir.join("printed"), dir.join("resume"));
    let script = dir.join("pane.sh");
    std::fs::write(
        &script,
        format!(
            "printf 'before-split\\n{opener}'\n: > '{}'\n\
             while [ ! -e '{}' ]; do sleep 0.05; done\n\
             printf '{rest}after-split\\n'\nsleep 600\n",
            printed.display(),
            resume.display()
        ),
    )
    .expect("pane script");
    let mut control = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    send(
        &mut control,
        &format!("new-session -s {SESSION} -- sh {}", script.display()),
    )
    .expect("new-session");
    common::test_wait::until(
        "the opener",
        CEILING,
        || printed.exists().then_some(()),
        String::new,
    );
    // The marker file can land before the daemon has read the bytes.
    common::test_wait::until(
        "the pane's screen",
        CEILING,
        || {
            send(&mut control, "capture-pane -t %0")
                .ok()
                .filter(|body| body.iter().any(|line| line.contains("before-split")))
        },
        String::new,
    );

    std::fs::write(
        fixture.client_config_path(),
        "[client]\nsidebar-on-launch = false\n",
    )
    .expect("client config");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_par-mux"));
    command.arg("attach");
    command.arg("--socket");
    command.arg(fixture.socket());
    command.args(["--mode", "passthrough"]);
    command.env("PAR_MUX_CONFIG", fixture.client_config_path());
    let mut child = pair.slave.spawn_command(command).expect("spawn attach");
    let mut writer = pair.master.take_writer().expect("master writer");
    let mut reader = pair.master.try_clone_reader().expect("master reader");
    let (tx, output) = channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        let mut pending = Vec::new();
        while let Ok(n @ 1..) = reader.read(&mut buf) {
            pending.extend_from_slice(&buf[..n]);
            // Answer the launch probe as a terminal would.
            while let Some(at) = pending.windows(3).position(|w| w == b"\x1b[c") {
                let _ = writer.write_all(b"\x1b[?62;22c");
                let _ = writer.flush();
                pending.drain(..at + 3);
            }
            if pending.len() > 256 {
                pending.drain(..pending.len() - 256);
            }
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });

    let mut host = Terminal::new(80, 24);
    host_until(&mut host, &output, "the status row", |screen| {
        screen.contains("before-split") && status_row_has_session(screen)
    });
    std::fs::write(&resume, b"").expect("resume the pane");
    host_until(&mut host, &output, "the rest of the output", |screen| {
        screen.contains("after-split")
    });
    let screen = host.content();
    let _ = child.kill();
    let _ = child.wait();
    // The status row shows the pane's title, which the finished OSC sets.
    let pane: Vec<&str> = screen.lines().take(23).collect();
    assert!(
        !pane.iter().any(|row| row.contains("hidden")),
        "printed as text: {screen:?}"
    );
    assert!(status_row_has_session(&screen), "status row: {screen:?}");
}

#[test]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
fn passthrough_attach_inside_an_osc_draws_the_status_row() {
    attach_mid_sequence("ssosc", "\\033]0;tit", "hidden\\007");
}

#[test]
#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
fn passthrough_attach_inside_a_dcs_draws_the_status_row() {
    attach_mid_sequence("ssdcs", "\\033P0;0|17/", "hidden\\033\\\\");
}
