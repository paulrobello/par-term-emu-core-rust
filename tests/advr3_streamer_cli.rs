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
    let deadline = Instant::now() + std::time::Duration::from_secs(90);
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

/// Play a macro that writes what its shell sees into a file.
fn play_macro(size: &str, flags: &[&str]) -> (String, String) {
    let dir = tempfile::tempdir().expect("dir");
    let seen = dir.path().join("seen");
    let command = format!(
        "stty size > {0}.tmp; echo \"Z=$ZED P=$PATH B=$BASH_ENV\" >> {0}.tmp; mv {0}.tmp {0}",
        seen.display()
    );
    let keys: String = command
        .chars()
        .map(|c| c.to_string())
        .chain(["enter".to_string()])
        .map(|key| {
            let key = key.replace('\\', "\\\\").replace('"', "\\\"");
            format!("- {{type: key, key: \"{key}\", timestamp: 0}}\n")
        })
        .collect();
    let file = dir.path().join("m.yaml");
    std::fs::write(
        &file,
        format!(
            "name: m\ncreated: 0\nterminal_size: {size}\nduration: 0\n\
             env: {{ZED: '42', PATH: /made/up, BASH_ENV: /made/up}}\nevents:\n{keys}"
        ),
    )
    .expect("macro");
    let log = dir.path().join("log");
    let out = std::fs::File::create(&log).expect("log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_par-term-streamer"))
        .args(["--port", "0", "--shell", "/bin/sh", "--macro-file"])
        .arg(&file)
        .args(flags)
        .env("HOME", dir.path())
        .env_remove("BASH_ENV")
        .stdin(Stdio::null())
        .stdout(out.try_clone().expect("clone"))
        .stderr(out)
        .spawn()
        .expect("spawn");
    let deadline = Instant::now() + std::time::Duration::from_secs(90);
    while !seen.exists() && Instant::now() < deadline && child.try_wait().expect("wait").is_none() {
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().ok();
    child.wait().expect("wait");
    let read = |path: &std::path::Path| {
        String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned()
    };
    (read(&seen), read(&log))
}

/// R3-087: a macro plays at its recorded size with its recorded variables.
#[test]
fn a_macro_gets_its_size_and_variables() {
    let (seen, log) = play_macro("[100, 30]", &[]);
    assert!(seen.starts_with("30 100\nZ=42 P="), "{seen:?} {log}");
    assert!(!seen.contains("/made/up"), "{seen:?}");
    assert!(log.contains("BASH_ENV") && log.contains("PATH"), "{log}");
    assert!(log.contains("Terminal: 100x30"), "{log}");
}

/// R3-087: a size flag wins over the macro's size.
#[test]
fn a_size_flag_wins_over_the_macro() {
    for flags in [&["--cols", "80"][..], &["--size", "80x24"]] {
        let (seen, log) = play_macro("[100, 30]", flags);
        assert!(seen.starts_with("24 80\n"), "{flags:?}: {seen:?} {log}");
    }
}

/// R3-063: no source of the size can start a terminal outside 2-1000 x 1-500.
#[test]
fn a_startup_size_is_held_to_the_limits() {
    for (size, flags, expected) in [
        ("[100, 30]", &["--cols", "0"][..], "1 2x24"),
        ("[100, 30]", &["--rows", "0"][..], "1 80x1"),
        ("[0, 0]", &[][..], "1 2x1"),
        ("[5000, 5000]", &[][..], "500 1000x500"),
    ] {
        let (seen, log) = play_macro(size, flags);
        let (rows, banner) = expected.split_once(' ').expect("pair");
        assert!(
            log.contains(&format!("Terminal: {banner}")),
            "{flags:?}: {log}"
        );
        assert!(!log.contains("panicked"), "{log}");
        if rows != "1" {
            assert!(seen.starts_with(&format!("{rows} ")), "{seen:?}");
        }
    }
}

/// R3-062: `*` is refused where it ended the HTTP server, and only warned
/// about where the server has always started.
#[test]
fn a_wildcard_origin_is_refused_only_with_the_http_server() {
    let flags = ["--shell", "/bin/sh", "--allowed-origins", "*"];
    let (status, text) = run(&[&flags[..], &["--enable-http"]].concat(), &[]);
    assert_eq!(status, Some(2), "{text}");
    assert!(text.contains("'*' for --allowed-origins"), "{text}");
    assert!(
        !text.contains("Press Ctrl+C") && !text.contains("panicked"),
        "{text}"
    );
    let (status, text) = run(&flags, &[]);
    assert_eq!(status, None, "{text}");
    assert!(
        text.contains("matches no origin") && text.contains("Press Ctrl+C"),
        "{text}"
    );
}
