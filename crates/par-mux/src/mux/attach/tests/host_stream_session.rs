//! What passthrough writes to the host for pane output that cannot go there
//! verbatim, checked against a model of the host terminal.

use super::*;
use par_term_emu_core::terminal::Terminal;

const PANE_ROWS: u16 = 23;

fn session(tag: &str) -> Session {
    let (_rx, mut session) = scripted_passthrough(tag, &[]);
    session.emulator = render::PaneEmulator::shadow(80, PANE_ROWS);
    let _ = HOST_BYTES.take();
    session
}

fn send_to(session: &mut Session, pane: &str, data: &[u8]) {
    let event = TmuxNotification::Output {
        pane_id: pane.to_string(),
        data: data.to_vec(),
        generation: None,
    };
    assert!(session.handle_event(&event, &mut StatusDirty(false)));
}

fn send(session: &mut Session, data: &[u8]) {
    send_to(session, "%0", data);
}

/// A host terminal as the attach finds it, then set up for the pane.
fn host() -> Terminal {
    let mut host = Terminal::new(80, usize::from(PANE_ROWS) + 1);
    host.process(b"\x1b]2;OUTER\x07");
    host.process(TITLE_SAVE);
    host.process(format!("\x1b[1;{PANE_ROWS}r").as_bytes());
    host
}

fn pane_rows_of(term: &Terminal) -> Vec<String> {
    (0..usize::from(PANE_ROWS))
        .map(|row| {
            let cells = term.active_grid().row(row).expect("a row");
            let text: String = cells.iter().map(|cell| cell.get_grapheme()).collect();
            text.trim_end().to_string()
        })
        .collect()
}

/// Feed `data` to the session in one chunk; the host and a pane of the same
/// size must then show the same rows and cursor.
fn assert_host_matches_pane(tag: &str, data: &[u8]) {
    let mut session = session(tag);
    let mut host = host();
    let mut pane = Terminal::new(80, usize::from(PANE_ROWS));
    send(&mut session, data);
    host.process(&HOST_BYTES.take());
    pane.process(data);
    assert_eq!(pane_rows_of(&host), pane_rows_of(&pane), "{tag}");
    assert_eq!(
        (host.cursor().row, host.cursor().col),
        (pane.cursor().row, pane.cursor().col),
        "{tag}: cursor"
    );
}

fn lines(count: usize) -> String {
    (1..=count).map(|n| format!("\r\nline{n}")).collect()
}

/// Queries the daemon answers for every client.
const ANSWERED: &[&[u8]] = &[
    b"\x1b[c",
    b"\x1b[0c",
    b"\x1b[?c",
    b"\x1b[>c",
    b"\x1b[5n",
    b"\x1b[6n",
    b"\x1b[?5n",
    b"\x1b[?6n",
    b"\x1b[>q",
    b"\x1b[x",
    b"\x1b[1x",
    b"\x1b[1;1;1;1;2;2*y",
    b"\x1b[4$p",
    b"\x1b[?2004$p",
    b"\x1b[?u",
    b"\x1b[?4m",
    b"\x1b[#R",
    b"\x1b[11t",
    b"\x1b[13;2t",
    b"\x1b[14t",
    b"\x1b[16t",
    b"\x1b[18t",
    b"\x1b[19t",
    b"\x1b]10;?\x07",
    b"\x1b]11;?\x1b\\",
    b"\x1b]12; ?\x07",
    b"\x1bP+q544e\x1b\\",
    b"\x1bP$qm\x1b\\",
];

/// Queries the daemon leaves alone, and sequences that only look like the
/// ones above.
const KEPT: &[&[u8]] = &[
    b"\x1b]4;1;?\x07",
    b"\x1b]52;c;?\x07",
    b"\x1b]22;?\x07",
    b"\x1b]11;#102030\x07",
    b"\x1b]112\x07",
    b"\x1b[=c",
    b"\x1b[?996n",
    b"\x1b[?1;1;0S",
    b"\x1b[20t",
    b"\x1b[21t",
    b"\x1b[8;30;100t",
    b"\x1b[0$x",
    b"\x1b[?25h",
    b"\x1b[31;1mX\x1b[0m",
    b"\x1b[3\n1m",
    b"\x1b[5;3H",
    b"\x1b[u",
    b"\x1b[>4;1m",
    b"\x1b[#P",
    b"\x1bPq#0;2;100;0;0#0~~\x1b\\",
    b"\x1bP1+bcell-border;pen;3;16;fg;0;1\x1b\\",
    b"\x1b_Ga=q,i=1,s=1,v=1,f=24;AAAA\x1b\\",
    b"\x1b]0;a [6n title\x07",
    b"\x1b(B\x1b7\x1b8",
];

fn assert_host_receives(sequence: &[u8], expected: &[u8]) {
    let stream = [b"a".as_slice(), sequence, b"b"].concat();
    let expected = [b"a".as_slice(), expected, b"b"].concat();
    let mut session = session("hs-split");
    for split in 0..=stream.len() {
        send(&mut session, &stream[..split]);
        send(&mut session, &stream[split..]);
        assert_eq!(
            HOST_BYTES.take().escape_ascii().to_string(),
            expected.escape_ascii().to_string(),
            "split at {split}"
        );
    }
    for byte in &stream {
        send(&mut session, std::slice::from_ref(byte));
    }
    assert_eq!(HOST_BYTES.take(), expected, "byte at a time: {sequence:?}");
}

#[test]
fn a_query_the_daemon_answers_never_reaches_the_host() {
    for query in ANSWERED {
        assert_host_receives(query, b"");
    }
    // A control inside a dropped sequence still acts.
    assert_host_receives(b"\x1b[6\nn", b"\n");
}

#[test]
fn everything_else_passes_byte_for_byte() {
    for sequence in KEPT {
        assert_host_receives(sequence, sequence);
    }
}

#[test]
fn the_hosts_probe_and_graphics_replies_never_reach_the_pane() {
    let replies: &[&[u8]] = &[
        b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\",
        b"\x1b]11;rgb:ff/ff/ff\x07",
        b"\x1b[6;16;8t",
        b"\x1b[?62;4c",
    ];
    let all = replies.concat();
    for split in 0..=all.len() {
        let mut filter = input::BorderProbeInput {
            awaiting_da1: true,
            ..Default::default()
        };
        let mut out = filter.feed(&all[..split]);
        out.extend(filter.feed(&all[split..]));
        out.extend(filter.feed(b"hi\x1b[6;5~"));
        assert_eq!(out, b"hi\x1b[6;5~", "split at {split}");
    }
    // A graphics reply comes at any time. A split before the `G` passes: a
    // lone Esc is never held.
    let reply: &[u8] = b"\x1b_Gi=31;OK\x1b\\";
    for split in [0].into_iter().chain(3..=reply.len()) {
        let mut filter = input::BorderProbeInput::default();
        let mut out = filter.feed(&reply[..split]);
        out.extend(filter.feed(&reply[split..]));
        out.extend(filter.feed(b"x"));
        assert_eq!(out, b"x", "split at {split}");
    }
    let mut filter = input::BorderProbeInput::default();
    for typed in [&b"\x1b"[..], b"\x1b_", b"\x1b_x"] {
        assert_eq!(filter.feed(typed), typed, "{typed:?}");
    }
    // An opener whose terminator never comes is handed back.
    assert!(filter.feed(b"\x1b_Gx").is_empty());
    let later = std::time::Instant::now() + 2 * REPLY_WAIT;
    assert_eq!(filter.expire(later), b"\x1b_Gx");
    // Late probe replies still carry the host's answers.
    let mut filter = input::BorderProbeInput {
        awaiting_da1: true,
        ..Default::default()
    };
    assert!(filter
        .feed(b"\x1b]11;rgb:fafa/fbfb/fcfc\x07\x1b[6;18;9t")
        .is_empty());
    assert_eq!(filter.background, Some((0xfa, 0xfb, 0xfc)));
    assert_eq!(filter.cell_pixels, Some((9, 18)));
}

/// The daemon answers the pane with what the last handshake or report said,
/// so a new connection is told the host's values again.
#[test]
fn a_reconnect_reports_the_hosts_colors_again() {
    let path = test_socket("hs-reconnect");
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let (named, lines) = channel();
                std::thread::spawn(move || {
                    for (_, line) in lines {
                        let _ = tx.send(line);
                    }
                });
                serve_one(stream, named, "list-commands\n");
            });
        }
    });
    let conn = conn::AttachConn::connect(&path).expect("connect");
    let mut session = passthrough_session(conn, "@0", "%0");
    session.socket_path = path;
    session.conn.report_host(Some((1, 2, 3)), Some((9, 18)));
    assert!(session.reconnect(&mut || false).is_ok());
    let told: Vec<String> =
        std::iter::from_fn(|| rx.recv_timeout(std::time::Duration::from_secs(1)).ok())
            .filter(|line| line.contains("-b 010203") || line.contains("-p 9x18"))
            .collect();
    assert_eq!(told.len(), 4, "{told:?}");
}

/// A colour the host never reported is not guessed, at the handshake or on
/// a reconnect: the daemon would give it to every pane.
#[test]
fn a_reconnect_reports_no_color_the_host_never_gave() {
    let path = test_socket("hs-unknown");
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for _ in 0..2 {
            let Ok(stream) = listener.accept() else {
                return;
            };
            let tx = tx.clone();
            std::thread::spawn(move || serve_one(stream, tx, "list-commands\n"));
        }
    });
    let conn = conn::AttachConn::connect(&path).expect("connect");
    let mut session = passthrough_session(conn, "@0", "%0");
    session.socket_path = path;
    assert!(session.reconnect(&mut || false).is_ok());
    let told: Vec<String> =
        std::iter::from_fn(|| rx.recv_timeout(std::time::Duration::from_secs(1)).ok())
            .filter(|(name, _)| name == "set-client-colors")
            .map(|(_, line)| line)
            .collect();
    assert_eq!(told, Vec::<String>::new());
}

#[test]
fn a_region_reset_keeps_the_status_row_out_of_the_region() {
    for (tag, head) in [
        ("hs-r", "\x1b[r"),
        ("hs-r00", "\x1b[0;0r"),
        ("hs-r5", "\x1b[5r"),
        ("hs-r999", "\x1b[1;999r"),
        ("hs-str", "\x1b[!p"),
        ("hs-ris", "\x1bc"),
        ("hs-decaln", "\x1b#8"),
    ] {
        let data = format!("{head}\x1b[{PANE_ROWS};1H{}", lines(30));
        assert_host_matches_pane(tag, data.as_bytes());
    }
    // A pair the pane refuses stays refused.
    let data = format!("\x1b[23;24r\x1b[1;1Htop{}", lines(30));
    assert_host_matches_pane("hs-invalid", data.as_bytes());
}

#[test]
fn a_soft_reset_keeps_the_cursor() {
    assert_host_matches_pane("hs-str-mid", b"\x1b[5;7Habc\x1b[!pdef");
    assert_host_matches_pane(
        "hs-str-sync",
        b"\x1b[?2026h\x1b[5;7Habc\x1b[!pdef\x1b[?2026l",
    );
}

#[test]
fn a_cursor_move_past_the_last_row_stays_in_the_pane() {
    for (tag, head) in [
        ("hs-cup", "\x1b[999;1H"),
        ("hs-hvp", "\x1b[999;999f"),
        ("hs-vpa", "\x1b[999d"),
    ] {
        let data = format!("{head}BOTTOM{}", lines(3));
        assert_host_matches_pane(tag, data.as_bytes());
    }
}

/// The host's title after `steps`, and after the attach gives its title back.
fn titles(steps: &[&[u8]]) -> (String, String) {
    let mut session = session("hs-title");
    let mut host = host();
    for step in steps {
        send(&mut session, step);
    }
    host.process(&HOST_BYTES.take());
    let shown = host.title().to_string();
    host.process(TITLE_RESTORE);
    (shown, host.title().to_string())
}

#[test]
fn the_attach_gives_back_the_title_it_found() {
    const PUSH: &[u8] = b"\x1b[22;0;0t";
    const POP: &[u8] = b"\x1b[23;0;0t";
    const SHELL: &[u8] = b"\x1b]2;SHELL\x07";
    const EDITOR: &[u8] = b"\x1b]2;EDITOR\x07";
    let cases: &[(&str, &[&[u8]], &str)] = &[
        ("no push", &[SHELL], "SHELL"),
        ("one open", &[SHELL, PUSH, EDITOR], "EDITOR"),
        ("two open", &[SHELL, PUSH, EDITOR, PUSH], "EDITOR"),
        ("restored", &[SHELL, PUSH, EDITOR, POP], "SHELL"),
        ("extra pop", &[SHELL, POP], "SHELL"),
        ("push before any title", &[PUSH, EDITOR, POP], "OUTER"),
        (
            "push and pop at once",
            &[SHELL, b"\x1b[22t\x1b]2;E\x07\x1b[23t"],
            "SHELL",
        ),
    ];
    for (name, steps, shown) in cases {
        assert_eq!(
            titles(steps),
            (shown.to_string(), "OUTER".to_string()),
            "{name}"
        );
    }
}

#[test]
fn a_return_to_a_pane_shows_the_title_it_restored() {
    let mut session = session("hs-title-switch");
    let mut host = host();
    send(&mut session, b"\x1b]2;SHELL\x07\x1b[22t\x1b]2;EDITOR\x07");
    // A resize replaces the shadow between the save and the restore.
    session.redraw_at_grid((80, PANE_ROWS + 1), true);
    send(&mut session, b"\x1b[23t");
    session.switch_to_pane("%1");
    session.switch_to_pane("%0");
    host.process(&HOST_BYTES.take());
    assert_eq!(host.title(), "SHELL");

    // Saved and restored while hidden.
    send(&mut session, b"\x1b[22t\x1b]2;EDITOR\x07");
    session.switch_to_pane("%1");
    send_to(&mut session, "%0", b"\x1b[23t");
    session.switch_to_pane("%0");
    host.process(&HOST_BYTES.take());
    assert_eq!(host.title(), "SHELL");

    // A save from before a resize, restored after it: a stop and `fg` show
    // the restored title, not the one the new shadow last saw.
    send(&mut session, b"\x1b[22t");
    session.redraw_at_grid((80, PANE_ROWS + 1), true);
    send(&mut session, b"\x1b]2;EDITOR\x07\x1b[23t");
    session.resume_after_stop();
    host.process(&HOST_BYTES.take());
    assert_eq!(host.title(), "SHELL");
}

/// The link of each cell of `row` in `host`.
fn links(host: &Terminal, row: usize) -> Vec<Option<String>> {
    host.active_grid()
        .row(row)
        .expect("a row")
        .iter()
        .map(|cell| {
            cell.flags()
                .hyperlink_id
                .and_then(|id| host.get_hyperlink_url(id.get()))
        })
        .collect()
}

#[test]
fn the_status_row_is_outside_the_panes_open_link() {
    const URL: &str = "http://pane.example/";
    let open = format!("\x1b]8;;{URL}\x1b\\");
    for (tag, text) in [("hs-link", "ab"), ("hs-link-wrap", &"x".repeat(80))] {
        let mut session = session(tag);
        let mut host = host();
        send(&mut session, format!("{open}{text}").as_bytes());
        host.process(&HOST_BYTES.take());
        host.process(&session.status_draw_bytes(PANE_ROWS + 1, 80));
        let row = links(&host, usize::from(PANE_ROWS));
        assert!(row.iter().all(Option::is_none), "{tag}: {row:?}");
        send(&mut session, b"cd");
        host.process(&HOST_BYTES.take());
        let cursor = (host.cursor().row, host.cursor().col);
        assert_eq!(
            links(&host, cursor.0)[cursor.1 - 1].as_deref(),
            Some(URL),
            "{tag}: the pane's text lost its link"
        );
    }
}

#[test]
fn a_redraw_is_not_printed_inside_the_panes_open_link() {
    const URL: &str = "http://pane.example/";
    let (_rx, mut session) =
        scripted_passthrough("hs-link-redraw", &[("refresh-client -t %0", "replayed")]);
    session.emulator = render::PaneEmulator::shadow(80, PANE_ROWS);
    let _ = HOST_BYTES.take();
    let mut host = host();
    send(&mut session, format!("\x1b]8;;{URL}\x1b\\ab").as_bytes());
    session.redraw_at_grid((80, PANE_ROWS + 1), true);
    send(&mut session, b"cd");
    host.process(&HOST_BYTES.take());
    let row = links(&host, 0);
    assert_eq!(&row[..8], vec![None; 8].as_slice(), "the replay");
    assert_eq!(row[8].as_deref(), Some(URL), "the pane's next text");
}

#[test]
fn a_query_split_between_the_replay_and_the_output_is_dropped() {
    let (_rx, mut session) = scripted_passthrough(
        "hs-replay-split",
        &[("refresh-client -t %0", "replayed\x1b[6")],
    );
    session.emulator = render::PaneEmulator::shadow(80, PANE_ROWS);
    let _ = HOST_BYTES.take();
    session.redraw_at_grid((80, PANE_ROWS + 1), true);
    send(&mut session, b"nafter");
    let written = HOST_BYTES.take();
    assert!(
        written.ends_with(b"replayedafter"),
        "{:?}",
        written.escape_ascii().to_string()
    );
}

#[test]
fn a_return_to_a_pane_that_restored_no_title_gives_back_the_hosts() {
    let mut session = session("hs-title-none");
    let mut host = host();
    send(&mut session, b"\x1b[22t\x1b]2;EDITOR\x07\x1b[23t");
    session.switch_to_pane("%1");
    send_to(&mut session, "%1", b"\x1b]2;OTHER\x07");
    session.switch_to_pane("%0");
    host.process(&HOST_BYTES.take());
    assert_eq!(host.title(), "OUTER");
}

#[test]
fn a_pane_switch_with_an_open_title_push_leaves_the_hosts_to_give_back() {
    let mut session = session("hs-title-open");
    let mut host = host();
    send(&mut session, b"\x1b]2;SHELL\x07\x1b[22t\x1b]2;EDITOR\x07");
    session.switch_to_pane("%1");
    send_to(&mut session, "%1", b"\x1b]2;OTHER\x07");
    session.switch_to_pane("%0");
    host.process(&HOST_BYTES.take());
    assert_eq!(host.title(), "EDITOR");
    host.process(TITLE_RESTORE);
    assert_eq!(host.title(), "OUTER");
}

#[test]
fn a_full_reset_forgets_the_saved_titles() {
    let mut session = session("hs-title-reset");
    send(&mut session, b"\x1b]2;SHELL\x07\x1b[22t\x1bc");
    assert_eq!(session.reporting.shown.title(), None);
    let _ = HOST_BYTES.take();
    send(&mut session, b"\x1b[23t");
    assert_eq!(HOST_BYTES.take(), b"");
}

#[cfg(target_os = "linux")]
mod busy_daemon {
    use super::*;
    use crate::mux::attach::tests::prefix_and_resync::test_dead_conn;
    use crate::mux::ipc::full_backlog::{answered, listener};

    fn assert_not_taken(message: &str, budget: &str) {
        assert!(
            message.contains("is there but did not take the connection within"),
            "{message}"
        );
        assert!(message.ends_with(budget), "{message}");
    }

    #[test]
    fn attach_gives_up_on_a_daemon_that_takes_no_connection() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _full = listener(&path);
        let err = answered(move || conn::AttachConn::connect(&path).err())
            .expect("no daemon takes the connection");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
        assert_not_taken(&err.to_string(), "5000ms");
    }

    #[test]
    fn the_picker_reports_a_busy_daemon_as_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _full = listener(&path);
        let picked = answered(move || {
            crate::mux::attach::picker::picked_target_on_host(&path, None, false, true)
        });
        let message = picked
            .expect_err("no daemon takes the connection")
            .expect("a busy daemon is not \"no daemon\"");
        assert_not_taken(&message, "5000ms");
    }

    #[test]
    fn a_reconnect_to_a_busy_daemon_ends_saying_it_is_there() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _full = listener(&path);
        let (ended, waited) = answered(move || {
            let mut session = passthrough_session(test_dead_conn("busy"), "@0", "%0");
            session.socket_path = path;
            let start = std::time::Instant::now();
            (session.reconnect(&mut || false), start.elapsed())
        });
        assert_eq!(ended, Err(PumpOutcome::DaemonBusy));
        assert!(waited >= std::time::Duration::from_secs(9), "{waited:?}");
    }

    #[test]
    fn a_reconnect_wait_ends_on_an_interrupt() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _full = listener(&path);
        let (kind, waited) = answered(move || {
            let start = std::time::Instant::now();
            let mut interrupted = || start.elapsed() > std::time::Duration::from_millis(300);
            let err = conn::AttachConn::reconnect(&path, &mut interrupted).err();
            (err.map(|err| err.kind()), start.elapsed())
        });
        assert_eq!(kind, Some(std::io::ErrorKind::Interrupted));
        // timing: under the 10 s reconnect wait an ignored interrupt sits out.
        assert!(waited < std::time::Duration::from_secs(8), "{waited:?}");
    }

    #[test]
    fn a_reconnect_reaches_a_daemon_that_frees_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let full = listener(&path);
        let reconnected = answered(move || {
            let serving = path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(1));
                // Renamed over the full one, so the path is never absent.
                let next = serving.with_extension("next");
                let listener = crate::mux::bind_local_listener(&next).expect("bind");
                std::fs::rename(&next, &serving).expect("rename");
                let stream = listener.accept().expect("accept");
                let (named, _lines) = channel();
                serve_one(stream, named, "list-commands\n");
                drop(full);
            });
            conn::AttachConn::reconnect(&path, &mut || false).map(|_| ())
        });
        reconnected.expect("retried until the daemon took the connection");
    }

    #[test]
    fn the_detach_chord_ends_a_reconnect_wait() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("s.sock");
        let _full = listener(&path);
        let (ended, waited) = answered(move || {
            let mut session = passthrough_session(test_dead_conn("detach"), "@0", "%0");
            session.socket_path = path;
            let (tx, mut stdin) = typed();
            tx.send(Ok(vec![C_B, b'd'])).expect("typed");
            let start = std::time::Instant::now();
            let ended = session.reconnect(&mut || stdin.ends_while_waiting(C_B, false));
            (ended, start.elapsed())
        });
        assert_eq!(ended, Err(PumpOutcome::Detached));
        // timing: under the 10 s reconnect wait an ignored interrupt sits out.
        assert!(waited < std::time::Duration::from_secs(8), "{waited:?}");
    }
}

fn typed() -> (crossbeam_channel::Sender<StdinMsg>, Stdin) {
    let (tx, rx) = crossbeam_channel::bounded(8);
    (tx, Stdin { rx, front: None })
}

#[test]
fn a_wait_keeps_what_was_typed_in_order() {
    let (tx, mut stdin) = typed();
    tx.send(Ok(b"ls".to_vec())).expect("typed");
    assert!(!stdin.ends_while_waiting(C_B, false));
    tx.send(Err(std::io::ErrorKind::WouldBlock.into()))
        .expect("idle");
    assert!(!stdin.ends_while_waiting(C_B, false));
    tx.send(Ok(b" -l\r".to_vec())).expect("typed");
    assert!(!stdin.ends_while_waiting(C_B, false));
    let held = stdin.read_available().expect("held").expect("bytes");
    assert_eq!(held, b"ls -l\r");
    tx.send(Ok(Vec::new())).expect("end of input");
    assert!(stdin.ends_while_waiting(C_B, false));
}

#[test]
fn the_detach_chord_is_read_in_every_spelling() {
    let detaches = |bytes: &[u8]| keys::types_detach(bytes, C_B, false);
    assert!(detaches(b"ls\x02d"));
    assert!(detaches(b"\x1b[98;5u\x1b[98;5:3u\x1b[100u"));
    assert!(keys::types_detach(b"d", C_B, true));
    assert!(!detaches(b"d\x03"));
    assert!(!detaches(b"\x02\x02d"));
    assert!(!detaches(b"\x02nd"));
    assert!(!detaches(b"\x1b[200~\x02d\x1b[201~"));
}

#[cfg(windows)]
mod busy_pipe {
    use super::*;
    use crate::mux::ipc::busy_pipe::{answered, listener};
    use std::io::ErrorKind;

    fn not_taken(path: &std::path::Path, budget: &str) -> String {
        format!(
            "the daemon on {} is there but did not take the connection within {budget}",
            path.display()
        )
    }

    #[test]
    fn attach_gives_up() {
        let path = test_socket("bp-attach");
        let _busy = listener(&path);
        let connecting = path.clone();
        let err = answered(move || conn::AttachConn::connect(&connecting).err())
            .expect("no daemon takes the connection");
        assert_eq!(err.kind(), ErrorKind::TimedOut, "{err}");
        assert_eq!(err.to_string(), not_taken(&path, "5000ms"));
    }

    #[test]
    fn the_picker_says_the_daemon_is_there() {
        let path = test_socket("bp-picker");
        let _busy = listener(&path);
        let connecting = path.clone();
        let picked = answered(move || {
            crate::mux::attach::picker::picked_target_on_host(&connecting, None, false, true)
        });
        assert_eq!(picked, Err(Some(not_taken(&path, "5000ms"))));
    }

    #[test]
    fn a_reconnect_gives_up() {
        let path = test_socket("bp-reconnect");
        let _busy = listener(&path);
        let connecting = path.clone();
        let err = answered(move || conn::AttachConn::reconnect(&connecting, &mut || false).err())
            .expect("no daemon takes the connection");
        assert_eq!(err.kind(), ErrorKind::TimedOut, "{err}");
        assert_eq!(err.to_string(), not_taken(&path, "10000ms"));
    }

    #[test]
    fn a_reconnect_wait_ends_on_an_interrupt() {
        let path = test_socket("bp-interrupt");
        let _busy = listener(&path);
        let (kind, waited) = answered(move || {
            let start = std::time::Instant::now();
            let mut interrupted = || start.elapsed() > std::time::Duration::from_millis(300);
            let err = conn::AttachConn::reconnect(&path, &mut interrupted).err();
            (err.map(|err| err.kind()), start.elapsed())
        });
        assert_eq!(kind, Some(ErrorKind::Interrupted));
        // timing: under the 10 s reconnect wait an ignored interrupt sits out.
        assert!(waited < std::time::Duration::from_secs(8), "{waited:?}");
    }

    /// The exact message is the proof that nothing was spawned: a spawn
    /// attempt ends in an error that names the daemon binary.
    #[test]
    fn connect_or_spawn_starts_no_second_daemon() {
        let path = test_socket("bp-spawn");
        let _busy = listener(&path);
        let connecting = path.clone();
        let err = answered(move || crate::mux::MuxClient::connect_or_spawn_at(&connecting).err())
            .expect("no client from a daemon that takes no connection");
        assert_eq!(err.kind(), ErrorKind::TimedOut, "{err}");
        assert_eq!(err.to_string(), not_taken(&path, "10000ms"));
    }
}

/// A passthrough Session on an 80x24 terminal showing a pane that another
/// viewer keeps at `size`, and the host after the redraw.
fn smaller_pane(tag: &str, size: &str) -> (Session, Terminal) {
    let info = format!("%0 @0 {size}");
    let (_rx, mut session) = scripted_passthrough(tag, &[("pane-info -t %0", &info)]);
    let _ = HOST_BYTES.take();
    let mut host = host();
    session.redraw_at_grid((80, PANE_ROWS + 1), false);
    host.process(&HOST_BYTES.take());
    (session, host)
}

#[test]
fn a_pane_shorter_than_the_host_scrolls_at_its_own_last_row() {
    for (tag, reset) in [
        ("sp-plain", ""),
        ("sp-region", "\x1b[r"),
        ("sp-ris", "\x1bc"),
        ("sp-soft", "\x1b[!p"),
    ] {
        let (mut session, mut host) = smaller_pane(tag, "80x10");
        let mut pane = Terminal::new(80, 10);
        for data in [
            format!("{reset}{}\x1b[99;1Hlast\x1b[1;1HTITLE\x1b[10;1H", lines(30)),
            lines(3),
        ] {
            send(&mut session, data.as_bytes());
            pane.process(data.as_bytes());
            host.process(&HOST_BYTES.take());
            host.process(&session.status_draw_bytes(PANE_ROWS + 1, 80));
            let rows = pane_rows_of(&host);
            let want: Vec<String> = (0..10)
                .map(|row| {
                    let cells = pane.active_grid().row(row).expect("a row");
                    let text: String = cells.iter().map(|cell| cell.get_grapheme()).collect();
                    text.trim_end().to_string()
                })
                .collect();
            assert_eq!(rows[..10], want[..], "{tag}");
            assert!(rows[10..].iter().all(String::is_empty), "{tag}: {rows:?}");
            assert_eq!(
                (host.cursor().row, host.cursor().col),
                (pane.cursor().row, pane.cursor().col),
                "{tag}: cursor"
            );
        }
    }
}

#[test]
fn the_status_row_names_the_size_of_a_narrower_pane_only() {
    let (session, _host) = smaller_pane("sp-narrow", "60x10");
    let line = session.status_line();
    assert!(line.contains("pane 60x10"), "{line}");
    let (session, _host) = smaller_pane("sp-short", "80x10");
    let line = session.status_line();
    assert!(!line.contains("80x10"), "{line}");
}

#[test]
fn a_pane_of_the_hosts_size_is_drawn_as_without_a_size_reply() {
    let draw = |tag: &str, replies: &[(&str, &str)]| {
        let (_rx, mut session) = scripted_passthrough(tag, replies);
        let _ = HOST_BYTES.take();
        session.redraw_at_grid((80, PANE_ROWS + 1), false);
        send(&mut session, b"\x1bc\x1b[r\x1b[99;1Hx");
        let mut written = HOST_BYTES.take();
        written.extend(session.status_draw_bytes(PANE_ROWS + 1, 80));
        written
    };
    assert_eq!(
        draw("sp-same", &[("pane-info -t %0", "%0 @0 80x23")]),
        draw("sp-unsaid", &[])
    );
}

#[test]
fn a_layout_change_moves_the_region_with_the_pane() {
    let (mut session, mut host) = smaller_pane("sp-follow", "80x10");
    assert_eq!(session.emulator.terminal().size(), (80, 10));
    // The other viewer left: the pane is the host's size again.
    let (_rx, grown) = scripted_passthrough("sp-grown", &[("pane-info -t %0", "%0 @0 80x23")]);
    session.conn = grown.conn;
    let change = TmuxNotification::LayoutChange {
        window_id: "@0".to_string(),
        window_layout: String::new(),
        window_visible_layout: String::new(),
        window_raw_flags: String::new(),
    };
    assert!(session.handle_event(&change, &mut StatusDirty(false)));
    session.follow_pane_size();
    send(&mut session, b"\x1b[99;1Hbottom");
    host.process(&HOST_BYTES.take());
    assert_eq!(session.emulator.terminal().size(), (80, 23));
    assert_eq!(pane_rows_of(&host)[22], "bottom");
}

/// A daemon taking one connection, answering each exact line from `replies`
/// (`!err` is a refusal, anything else an ok empty reply).
fn second_daemon(tag: &str, replies: &'static [(&str, &str)]) -> std::path::PathBuf {
    let path = test_socket(tag);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    std::thread::spawn(move || {
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone stream");
        let lines = std::io::BufRead::lines(std::io::BufReader::new(stream));
        for (number, line) in (1u32..).zip(lines.map_while(Result::ok)) {
            let reply = replies
                .iter()
                .find(|(asked, _)| *asked == line)
                .map_or("", |(_, reply)| reply);
            let ok = reply != "!err";
            let reply = if ok { reply } else { "" };
            let block = crate::mux::emit_block(number, reply, ok);
            if std::io::Write::write_all(&mut writer, block.as_bytes()).is_err() {
                return;
            }
        }
    });
    path
}

/// The shown pane and its window went while the client was disconnected: the
/// reconnect lands on the session's active window.
#[test]
fn a_reconnect_after_the_window_closed_lands_on_the_session() {
    let mut session = passthrough_session(prefix_and_resync::test_dead_conn("land"), "@0", "%0");
    session.session_id = Some("$0".to_string());
    session.socket_path = second_daemon(
        "hs-land",
        &[
            ("pane-info -t %0", "!err"),
            ("list-windows -t $0", "@1 * two"),
            ("list-panes -t @1", "%1 0 *"),
            ("pane-info -t %1", "%1 @1 80x23"),
            ("list-sessions", "$0: work"),
        ],
    );
    assert_eq!(session.reconnect(&mut || false), Ok(()));
    assert_eq!(
        (session.window.as_str(), session.pane.as_str()),
        ("@1", "%1")
    );
}

/// With nothing left to show the reconnect is a clean end.
#[test]
fn a_reconnect_to_a_daemon_with_nothing_left_ends_the_session() {
    let mut session = passthrough_session(prefix_and_resync::test_dead_conn("none"), "@0", "%0");
    session.session_id = Some("$0".to_string());
    session.socket_path = second_daemon(
        "hs-none",
        &[("pane-info -t %0", "!err"), ("list-windows -t $0", "!err")],
    );
    assert_eq!(
        session.reconnect(&mut || false),
        Err(PumpOutcome::SessionEnded)
    );
}
