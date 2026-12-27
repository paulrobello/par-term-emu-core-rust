//! An attach whose host answers the OSC 11 query late reports no guessed
//! background, so a pane whose program sets none has none.

#![cfg(all(unix, feature = "mux-bin", feature = "attach"))]

mod common;

use common::{wait_listening, MuxFixture, CEILING};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

#[ignore = "load-sensitive: PTY/timing suite; run via make test-rust-sensitive or checkall-ci"]
#[test]
fn a_late_background_reply_leaves_no_black_cells() {
    let fixture = MuxFixture::new("attach-late-bg");
    let _daemon = common::spawn_daemon(&fixture);
    wait_listening(fixture.socket());
    let mut client = par_mux::mux::MuxClient::connect(fixture.socket()).expect("connect");
    common::send(&mut client, "new-session -s att").expect("new-session");
    std::fs::write(fixture.client_config_path(), "[client]\n").expect("client config");

    // Redraws for each line typed. Only the first word resets the pen; after
    // it the program uses `SGR 39` alone.
    let script = fixture.dir().join("draw.sh");
    std::fs::write(
        &script,
        "stty -echo\nprintf 'REA''DY\\n'\nwhile read -r word; do\n\
         [ \"$word\" = reset ] && printf '\\033[0m'\n\
         printf '\\033[39m\\033[2J\\033[Hdrawn-%s\\033[K\\n' \"$word\"\ndone\n",
    )
    .expect("script");
    let pane = common::pane_ids(
        &common::send(&mut client, "list-panes")
            .expect("list-panes")
            .join("\n"),
    )
    .remove(0);
    common::send(
        &mut client,
        &format!("send-keys -t {pane} -l 'exec sh {}'", script.display()),
    )
    .expect("send-keys");
    common::send(&mut client, &format!("send-keys -t {pane} Enter")).expect("enter");

    common::test_wait::until(
        "the script",
        CEILING,
        || {
            let text = common::send(&mut client, &format!("capture-pane -p -t {pane}")).ok()?;
            text.join("\n").contains("READY").then_some(())
        },
        || "no READY in the pane".to_string(),
    );

    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_par-mux"));
    command.args(["attach", "--mode", "render", "-t", "att", "--socket"]);
    command.arg(fixture.socket());
    command.env("PAR_MUX_CONFIG", fixture.client_config_path());
    command.env("TERM", "xterm-256color");
    let mut attach = pair.slave.spawn_command(command).expect("spawn attach");
    let mut input = pair.master.take_writer().expect("writer");
    let mut output = pair.master.try_clone_reader().expect("reader");
    let (queried_tx, queried) = std::sync::mpsc::channel();
    let (reply_tx, reply) = std::sync::mpsc::channel::<()>();
    let host = std::thread::spawn(move || {
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        let mut answered = false;
        while let Ok(n @ 1..) = output.read(&mut buf) {
            seen.extend_from_slice(&buf[..n]);
            if !answered && seen.windows(6).any(|w| w == b"\x1b]11;?") {
                answered = true;
                let asked = Instant::now();
                let _ = queried_tx.send(());
                if reply.recv().is_err() {
                    break;
                }
                // The input under test: a reply far behind the probe's
                // deadline.
                std::thread::sleep(Duration::from_millis(500).saturating_sub(asked.elapsed()));
                let _ = input.write_all(b"\x1b]11;rgb:1414/1919/1e1e\x1b\\");
                let _ = input.flush();
            }
        }
    });
    queried.recv_timeout(CEILING).expect("the OSC 11 query");

    let mut draw = |word: &str| {
        common::send(&mut client, &format!("send-keys -t {pane} -l {word}")).expect("word");
        common::send(&mut client, &format!("send-keys -t {pane} Enter")).expect("enter");
        let wanted = format!("drawn-{word}");
        common::test_wait::until(
            "the redraw",
            CEILING,
            || {
                let text = common::send(&mut client, &format!("capture-pane -p -e -t {pane}"))
                    .ok()?
                    .join("\n");
                text.contains(&wanted).then_some(text)
            },
            || format!("no {wanted} in the pane"),
        )
    };
    let early = draw("reset");
    reply_tx.send(()).expect("host thread");
    let late = draw("two");
    let _ = attach.kill();
    let _ = attach.wait();
    drop(pair);
    drop(reply_tx);
    let _ = host.join();
    for text in [early, late] {
        assert!(!text.contains("48;2;0;0;0"), "{}", text.escape_debug());
    }
}
