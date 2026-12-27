//! Socket path, prefix parsing, and target resolution.

use super::*;

/// AttachOptions resolves --socket over NAME and falls back to the env
/// var in the documented precedence.
#[test]
fn socket_path_precedence() {
    let explicit = AttachOptions {
        socket: Some(PathBuf::from("/tmp/explicit.sock")),
        name: Some("work".to_string()),
        target: None,
        prefix: None,
        reload: None,
        mode: None,
    };
    assert_eq!(explicit.socket_path(), PathBuf::from("/tmp/explicit.sock"));
    let named = AttachOptions {
        socket: None,
        name: Some("work".to_string()),
        target: None,
        prefix: None,
        reload: None,
        mode: None,
    };
    assert_eq!(named.socket_path(), crate::mux::default_socket_path("work"));
    let fallback = AttachOptions {
        socket: None,
        name: None,
        target: None,
        prefix: None,
        reload: None,
        mode: None,
    };
    // No env var in the test harness -> the unnamed default.
    if std::env::var_os("PAR_MUX_SOCKET").is_none() {
        assert_eq!(
            fallback.socket_path(),
            crate::mux::default_socket_path("default")
        );
    }
}

/// The `--prefix` grammar: control spellings and a literal single
/// character; anything else refuses rather than silently misrouting.
#[test]
fn prefix_parsing_covers_tmux_spellings_and_literals() {
    assert_eq!(parse_prefix("C-b"), Some(0x02));
    assert_eq!(parse_prefix("C-a"), Some(0x01));
    assert_eq!(parse_prefix("C-Z"), Some(0x1a));
    assert_eq!(parse_prefix("C-Space"), Some(0x00));
    assert_eq!(parse_prefix("q"), Some(b'q'));
    assert_eq!(parse_prefix(""), None);
    assert_eq!(parse_prefix("C-"), None);
    assert_eq!(parse_prefix("C-1"), None);
    assert_eq!(parse_prefix("C-bb"), None);
}

/// The default target: the only session's active window's marked pane,
/// via the target-less rule (list-sessions picks the single session — no
/// create, no refusal). A fake daemon scripts the roster.
#[test]
fn default_target_is_the_only_sessions_active_pane() {
    let (daemon, path) = FakeDaemon::bind("resolve");
    {
        let mut conn = conn::AttachConn::connect(&path).expect("connect");
        let pane = resolve_target(&mut conn, None).expect("resolve");
        assert_eq!(pane, "%0");
        // The fake saw list-sessions, list-windows -t $0, and
        // list-panes -t @0 after the handshake's three lines — and no
        // new-workspace, because a session already existed.
        let lines = recorded(&daemon.received, 6);
        let names: Vec<&str> = lines.iter().map(|(n, _)| n.as_str()).collect();
        assert!(
            !names.contains(&"new-workspace"),
            "one existing session must attach without a create: {lines:?}"
        );
        let windows_line = &lines[4].1;
        assert_eq!(
            windows_line, "list-windows -t $0",
            "the session narrows through its active window: {lines:?}"
        );
        let panes_line = &lines[5].1;
        assert_eq!(
            panes_line, "list-panes -t @0",
            "the window narrows to its marked pane: {lines:?}"
        );
    }
}

/// The `list-sessions` / bare `list-windows` wire shape `$N: name`
/// parses to a colon-less id plus the name — the shape the daemon's
/// id parser (SessionId::from_str) accepts, and the reason a plain
/// whitespace split (`$0:`) breaks every downstream `-t $N:` query.
#[test]
fn parse_session_line_strips_the_sigil_colon() {
    assert_eq!(
        parse_session_line("$0: work"),
        Some(("$0".to_string(), "work".to_string()))
    );
    assert_eq!(
        parse_session_line("$12: spaced name"),
        Some(("$12".to_string(), "spaced name".to_string()))
    );
    assert_eq!(parse_session_line("$12"), None, "no colon-space, no parse");
    assert_eq!(parse_session_line(""), None);
}

/// One `list-workspaces` line parses into id, name, and the active
/// marker; a line without the `+N:` shape does not parse.
#[test]
fn parse_workspace_line_splits_the_id_name_and_active_marker() {
    assert_eq!(
        parse_workspace_line("+0: main active"),
        Some(("+0".to_string(), "main".to_string(), true))
    );
    assert_eq!(
        parse_workspace_line("+1: lab"),
        Some(("+1".to_string(), "lab".to_string(), false))
    );
    assert_eq!(
        parse_workspace_line("+2: spaced name"),
        Some(("+2".to_string(), "spaced name".to_string(), false))
    );
    assert_eq!(parse_workspace_line("0: x"), None, "no + sigil, no parse");
    assert_eq!(parse_workspace_line("+2"), None, "no colon-space, no parse");
    assert_eq!(parse_workspace_line(""), None);
}

/// The promote flow's naming read: a `list-panes -F '#{pane_id}
/// #{pane_user_title}'` reply yields the pane's own row's title — spaces
/// intact — and `None` for an unnamed pane, a pane the reply does not
/// list, or the bare id a daemon older than the variable expands to.
#[test]
fn pane_user_title_reads_the_panes_own_row() {
    use crate::mux::attach::targets::pane_user_title;
    let body = |lines: &[&str]| lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    assert_eq!(
        pane_user_title(&body(&["%2 ", "%1 build tool"]), 1),
        Some("build tool".to_string()),
        "the pane's own row, not the first"
    );
    assert_eq!(
        pane_user_title(&body(&["%1 ", "%2 "]), 1),
        None,
        "an unnamed pane"
    );
    assert_eq!(
        pane_user_title(&body(&["%1"]), 1),
        None,
        "a bare id carries no title token"
    );
    assert_eq!(
        pane_user_title(&body(&["%2 named"]), 1),
        None,
        "the pane is not listed"
    );
    assert_eq!(pane_user_title(&body(&[]), 1), None, "an empty reply");
}

/// `-t` with a pane id passes through; a window target resolves to the
/// window's marked pane via the targeted list-panes query.
#[test]
fn explicit_targets_resolve_through_the_daemon() {
    // Scripted daemon: pane-info %5 ok; list-panes -t @1 replies a
    // two-pane roster with pane %7 marked active.
    let path = test_socket("targets");
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let mut number = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            // A window-shaped target is NOT a session: the real daemon
            // errors `list-windows -t @N`, and the resolver's
            // session-before-window probe order depends on that.
            if trimmed == "list-windows -t @1" {
                number += 1;
                tx.send(("list-windows".to_owned(), trimmed.to_owned()))
                    .ok();
                writer
                    .write_all(
                        crate::mux::emit_block(number, "no such session: @1", false).as_bytes(),
                    )
                    .ok();
                writer.flush().ok();
                continue;
            }
            let name = trimmed.split_whitespace().next().unwrap_or("").to_owned();
            number += 1;
            let reply = match trimmed {
                "version" => "9.9.9+deadbeef".to_string(),
                "list-commands" => String::new(),
                "pane-info -t %5" => "%5 @0 80x24".to_string(),
                "list-panes -t @1" => "%6 0 -\n%7 1 *".to_string(),
                _ => String::new(),
            };
            tx.send((name, trimmed.to_owned())).ok();
            writer
                .write_all(crate::mux::emit_block(number, &reply, true).as_bytes())
                .ok();
            writer.flush().ok();
        }
    });
    let mut conn = conn::AttachConn::connect(&path).expect("connect");
    drop(rx);
    assert_eq!(
        resolve_target(&mut conn, Some("%5")).expect("pane id"),
        "%5"
    );
    assert_eq!(
        resolve_target(&mut conn, Some("@1")).expect("window"),
        "%7",
        "the marked active pane wins over the first row"
    );
    assert!(
        resolve_target(&mut conn, Some("@nope")).is_err(),
        "an unresolvable target errors"
    );
}

/// The window-name lookup's body reader: a `list-windows -F '#{window_id}
/// #{window_name}'` reply yields the one id holding the name — a spaced
/// name intact — `None` for a name no window holds, and an error naming
/// every holder in id order for a name two windows hold (never a pick).
#[test]
fn window_named_in_reads_the_id_rows() {
    use crate::mux::attach::targets::window_named_in;
    let body = |lines: &[&str]| lines.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    assert_eq!(
        window_named_in(&body(&["@0 main", "@5 solo"]), "solo"),
        Ok(Some("@5".to_string()))
    );
    assert_eq!(
        window_named_in(&body(&["@0 main", "@5 my notes"]), "my notes"),
        Ok(Some("@5".to_string())),
        "a spaced name"
    );
    assert_eq!(
        window_named_in(&body(&["@0 main", "@5 solo"]), "solo "),
        Ok(None),
        "names match exactly"
    );
    assert_eq!(
        window_named_in(&body(&["@0 main", "@3 "]), "main"),
        Ok(Some("@0".to_string())),
        "an unnamed window's bare id row is no name"
    );
    assert_eq!(
        window_named_in(&body(&["@0 main"]), "solo"),
        Ok(None),
        "no window holds the name"
    );
    assert_eq!(
        window_named_in(&body(&["@3 build", "@0 build"]), "build"),
        Err("ambiguous window target: build (matching: @0, @3)".to_string()),
        "two holders are named in id order"
    );
}

/// `-t` with a window NAME in passthrough mode: the name resolves to its
/// window id first and then the window's marked pane, and a name two
/// windows hold is refused naming both — the daemon's bare "no such
/// target" never hid a silent pick, but it never said why either.
#[test]
fn a_window_name_target_resolves_and_a_twin_name_is_refused() {
    let path = test_socket("targets-name");
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let mut number = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            number += 1;
            // A window NAME is not a session either: the real daemon
            // errors `list-windows -t <window name>`.
            let (reply, ok) = match trimmed {
                "version" => ("9.9.9+deadbeef".to_string(), true),
                "list-commands" => (String::new(), true),
                "list-windows -t solo" | "list-windows -t build" => (
                    format!(
                        "no such session: {}",
                        trimmed.trim_start_matches("list-windows -t ")
                    ),
                    false,
                ),
                "list-windows -F '#{window_id} #{window_name}'" => {
                    ("@0 build\n@3 build\n@5 solo".to_string(), true)
                }
                // What the daemon answers a UNIQUE name on its own: the
                // resolver's own listing finds the pane either way, so the
                // refusal below is the behavior under test.
                "list-panes -t solo" => ("%7 0 *".to_string(), true),
                "list-panes -t @5" => ("%7 0 *".to_string(), true),
                _ => (String::new(), true),
            };
            writer
                .write_all(crate::mux::emit_block(number, &reply, ok).as_bytes())
                .ok();
            writer.flush().ok();
        }
    });
    let mut conn = conn::AttachConn::connect(&path).expect("connect");
    assert_eq!(
        resolve_target(&mut conn, Some("solo")).expect("a window name resolves"),
        "%7",
        "the resolved window's marked pane"
    );
    let err = resolve_target(&mut conn, Some("build")).expect_err("two windows hold the name");
    assert_eq!(
        err, "ambiguous window target: build (matching: @0, @3)",
        "the refusal names both holders"
    );
}

/// A daemon stand-in that records every command line and answers
/// `list-windows -t 'a b'` for a session named `a b`, as the real daemon's
/// quoted-flag parse does.
fn recording_daemon(tag: &str) -> (Receiver<String>, conn::AttachConn) {
    let path = test_socket(tag);
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let mut reader = BufReader::new(stream);
        let mut number = 0u32;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            tx.send(trimmed.to_owned()).ok();
            number += 1;
            let (reply, ok) = match trimmed {
                "version" => ("9.9.9+deadbeef".to_string(), true),
                "list-windows -t 'a b'" => ("@4 * main".to_string(), true),
                "list-panes -t @4" => ("%9 0 *".to_string(), true),
                _ => ("no such target".to_string(), false),
            };
            writer
                .write_all(crate::mux::emit_block(number, &reply, ok).as_bytes())
                .ok();
            writer.flush().ok();
        }
    });
    (rx, conn::AttachConn::connect(&path).expect("connect"))
}

/// PM-029: the `-t` value is one argument. A name with a space was pasted
/// bare into the protocol line, so `attach -t 'a b'` failed for a session
/// `has-session` finds; it now travels quoted.
#[test]
fn a_target_with_a_space_is_quoted_on_the_wire() {
    let (rx, mut conn) = recording_daemon("target-space");
    assert_eq!(
        resolve_target(&mut conn, Some("a b")).expect("the spaced session resolves"),
        "%9"
    );
    let lines: Vec<String> = rx.try_iter().collect();
    assert!(
        lines.contains(&"list-windows -t 'a b'".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|l| !l.contains("-t a b")),
        "no bare spaced target on the wire: {lines:?}"
    );
}

/// PM-029: control bytes and the empty string never reach the wire; the
/// refusal names the problem instead of reading as a session with no
/// windows.
#[test]
fn a_target_with_control_bytes_or_empty_is_refused_before_the_wire() {
    for (bad, want) in [
        ("x\nkill-session -t canary", "invalid pane target"),
        ("x\r", "invalid pane target"),
        ("x\0", "invalid pane target"),
        ("", "empty"),
    ] {
        let (rx, mut conn) = recording_daemon("target-control");
        let err = resolve_target(&mut conn, Some(bad)).expect_err("refused");
        assert!(err.contains(want), "{bad:?}: {err}");
        assert!(
            rx.try_iter().all(|l| !l.contains("kill-session")),
            "{bad:?} reached the wire"
        );
    }
}
