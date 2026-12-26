//! The `par-term-streamer` binary as an operator sees it.
#![cfg(all(unix, feature = "streaming-bin"))]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run the streamer until it exits or prints its ready line, and return what
/// it printed on both streams.
fn run(args: &[&str], envs: &[(&str, &str)]) -> (Option<i32>, String) {
    let dir = tempfile::tempdir().expect("dir");
    let log = dir.path().join("log");
    let out = std::fs::File::create(&log).expect("log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_par-term-streamer"))
        .args(["--port", "0"])
        .args(args)
        .envs(envs.iter().copied())
        .env("HOME", dir.path())
        .stdin(Stdio::null())
        .stdout(out.try_clone().expect("clone"))
        .stderr(out)
        .spawn()
        .expect("spawn");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status.code();
        }
        let text = String::from_utf8_lossy(&std::fs::read(&log).expect("read")).into_owned();
        if text.contains("Press Ctrl+C") || Instant::now() > deadline {
            child.kill().expect("kill");
            child.wait().expect("wait");
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = String::from_utf8_lossy(&std::fs::read(&log).expect("read")).into_owned();
    (status, text)
}

/// R3-072: no option value reaches the terminal with its control bytes.
#[test]
fn startup_output_escapes_option_values() {
    const EVIL: &str = "\x1b]0;PWN\x07";
    let root = tempfile::tempdir().expect("dir");
    let web = root.path().join(EVIL);
    std::fs::create_dir(&web).expect("web root");
    let web = web.to_str().expect("utf8").to_string();
    let command = format!("true {EVIL}");
    let preset = format!("{EVIL}={EVIL}");
    let cases: &[&[&str]] = &[
        &["--host", EVIL],
        &["--web-root", &web, "--enable-http", "--shell", "/bin/sh"],
        &["--command", &command, "--shell", "/bin/sh"],
        &["--preset", &preset, "--shell", "/bin/sh"],
        &["--theme", EVIL],
        &["--shell", EVIL],
        &["--api-key-file", EVIL],
        &["--tls-pem", EVIL],
        &["--tls-cert", EVIL, "--tls-key", EVIL],
        &["--http-user", "u", "--http-password-file", EVIL],
        &["--mux-socket", EVIL],
        &["--macro-file", EVIL, "--shell", "/bin/sh"],
        &["--size", EVIL],
    ];
    let mut raw = Vec::new();
    for args in cases {
        let (_, text) = run(args, &[]);
        if text.contains(EVIL) {
            raw.push(format!("{args:?}"));
        }
    }
    let (_, text) = run(&["--shell", "/bin/sh"], &[("PAR_TERM_HOST", EVIL)]);
    if text.contains(EVIL) {
        raw.push("PAR_TERM_HOST".to_string());
    }
    assert!(raw.is_empty(), "raw control bytes from {raw:#?}");
}
