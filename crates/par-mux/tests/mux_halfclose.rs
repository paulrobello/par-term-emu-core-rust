//! The half-close close path over the wire (PM-022): a client that writes
//! its line(s) and immediately half-closes (`shutdown(SHUT_WR)`, the
//! `nc -N` shape) must still receive every reply queued for it before the
//! socket closes. Card 01a27052ec9a7214a47c6d38d7b98afc (half-close
//! replies lost to the teardown race).
//!
//! Each scenario runs a tight loop of fresh connections: on the pre-fix
//! writer the queued reply raced the teardown and was dropped, so one loop
//! of 20 fails on the old code with near-certainty while the fixed close
//! path delivers every iteration deterministically.
//!
//! Unix-only: the half-close is a stream shutdown, and the clients here are
//! plain `std` Unix streams (not [`par_mux::mux::connect_local_stream`])
//! for `set_read_timeout` and `shutdown`, the same choice `mux_hooks.rs`
//! makes. Every server binds a private socket inside its own `MuxFixture`
//! temp dir; the user's daemon is never touched.

#![cfg(all(feature = "mux", unix))]

mod common;

use common::{wait_listening, MuxFixture};
use std::io::{BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

/// How many fresh connections each race scenario runs: on the pre-fix
/// writer each connection delivered its reply only about half the time, so
/// a loop this long fails on the old code with probability
/// `1 - 0.5^20 ≈ 1 - 1e-6` per scenario, and on the fixed drain it is just
/// 20 fast round trips.
const RACE_ROUNDS: usize = 20;

/// The read poll slice, in the shared harness's positive-wait style.
const POLL: Duration = Duration::from_millis(250);

/// An in-process server on the fixture's private socket.
fn start_server(path: &Path) {
    let server = par_mux::mux::MuxServer::bind(path).expect("bind");
    std::thread::spawn(move || server.run());
    wait_listening(path);
}

/// A control client that creates one session (one live pane `%0`) so hook
/// reports have a real pane to claim — the shape herdr's scripts drive.
/// The client leaves after the reply block; the pane stays.
fn create_session(path: &Path, name: &str) {
    let stream = UnixStream::connect(path).expect("daemon accepts control client");
    let mut writer = stream.try_clone().expect("clone");
    let mut reader = BufReader::new(stream);
    let reply = common::command(&mut writer, &mut reader, &format!("new-session -s {name}"));
    assert!(
        reply.last().is_some_and(|l| l.starts_with("%end")),
        "new-session did not complete: {reply:?}"
    );
    let _ = writer.shutdown(Shutdown::Both);
}

/// Write a request, optionally half-close, and collect all replies through EOF.
fn write_then_read_to_eof(path: &Path, payload: &[u8], half_close: bool) -> Vec<u8> {
    let mut stream = UnixStream::connect(path).expect("daemon accepts client");
    stream
        .set_read_timeout(Some(POLL))
        .expect("read timeout installs");
    stream.write_all(payload).expect("write full request");
    if half_close {
        stream.shutdown(Shutdown::Write).expect("half-close");
    }

    let deadline = Instant::now() + common::CEILING;
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return out,
            // A reset still means the daemon closed: what arrived is what
            // the test judges.
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => return out,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.kind() == std::io::ErrorKind::TimedOut =>
            {
                assert!(
                    Instant::now() < deadline,
                    "daemon never closed the socket; {} bytes so far",
                    out.len()
                );
            }
            Err(err) => panic!("read error: {err}"),
        }
    }
}

/// A well-formed agent-state hook frame for pane `pane` (herdr's shape).
fn hook_frame(pane: &str, seq: u64, id: &str) -> String {
    format!(
        "{{\"id\":\"{id}\",\"method\":\"pane.report_agent\",\"params\":{{\"pane_id\":\"\
         {pane}\",\"agent\":\"kimi\",\"state\":\"working\",\"seq\":{seq},\"source\":\"\
         par-mux:test\"}}}}\n"
    )
}

#[test]
fn a_control_command_before_a_half_close_is_answered_before_eof() {
    let fixture = MuxFixture::new("pm22c");
    let path = fixture.socket();
    start_server(path);
    for round in 0..RACE_ROUNDS {
        let reply = write_then_read_to_eof(path, b"list-sessions\n", true);
        assert!(
            reply.windows(7).any(|w| w == b"%begin ") && reply.windows(5).any(|w| w == b"%end "),
            "round {round}: the half-closed control client got {} bytes, \
             not its reply block",
            reply.len()
        );
    }
}

#[test]
fn a_hook_frame_before_a_half_close_is_answered_before_eof() {
    let fixture = MuxFixture::new("pm22h");
    let path = fixture.socket();
    start_server(path);
    create_session(path, "hook22");
    for round in 0..RACE_ROUNDS {
        let frame = hook_frame("%0", 1000 + round as u64, &format!("probe-{round}"));
        let reply = write_then_read_to_eof(path, frame.as_bytes(), true);
        let text = String::from_utf8_lossy(&reply);
        assert!(
            reply.starts_with(b"{") && text.contains(&format!("\"probe-{round}\"")),
            "round {round}: the half-closed hook client got {} bytes, \
             not the reply echoing its id: {text}",
            reply.len()
        );
    }
}
