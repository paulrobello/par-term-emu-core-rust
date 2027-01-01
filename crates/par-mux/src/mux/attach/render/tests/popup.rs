//! Popup command windows: the open/close key routing, the wire
//! sequence, the fake-stream mirror and its paint, input capture, the
//! exit close, and the config reload.

// The fake-stream helpers serve the unix-only tests (the launcher path
// is unix-only), so they are compiled there alone.
#[cfg(unix)]
use super::super::popup::{PopupControl, PopupEvent, PopupLink};
use super::*;
use crate::mux::attach::conn::AttachConn;
#[cfg(unix)]
use crate::mux::pane_stream::StreamEvent;
#[cfg(unix)]
use std::cell::RefCell;
#[cfg(unix)]
use std::sync::mpsc::Sender;

/// The size reports a fake stream recorded.
#[cfg(unix)]
type Sizes = std::rc::Rc<RefCell<Vec<(u16, u16)>>>;

#[cfg(unix)]
thread_local! {
    /// The fake stream's event sender and the size reports it got.
    static FAKE: RefCell<Option<(Sender<PopupEvent>, Sizes)>> = const { RefCell::new(None) };
}

#[cfg(unix)]
struct FakeControl(Sizes);

#[cfg(unix)]
impl PopupControl for FakeControl {
    fn resize(&mut self, cols: u16, rows: u16) -> std::io::Result<()> {
        self.0.borrow_mut().push((cols, rows));
        Ok(())
    }
}

/// The test opener: a channel the test feeds, size reports recorded.
#[cfg(unix)]
fn fake_opener(_socket: Option<&std::path::Path>, _pane: &str) -> std::io::Result<PopupLink> {
    let (tx, events) = std::sync::mpsc::channel();
    let sizes = std::rc::Rc::new(RefCell::new(Vec::new()));
    FAKE.with(|f| *f.borrow_mut() = Some((tx, sizes.clone())));
    Ok(PopupLink {
        events,
        control: Box::new(FakeControl(sizes)),
    })
}

#[cfg(unix)]
fn fake_send(event: StreamEvent) {
    FAKE.with(|f| {
        f.borrow()
            .as_ref()
            .expect("stream opened")
            .0
            .send(event.into())
            .expect("send");
    });
}

#[cfg(unix)]
fn fake_sizes() -> Vec<(u16, u16)> {
    FAKE.with(|f| {
        f.borrow()
            .as_ref()
            .expect("stream opened")
            .1
            .borrow()
            .clone()
    })
}

/// A two-pane session with one popup on `t` (60% x 50%), the fake
/// daemon answering the popup's `new-window` and `list-panes`.
#[cfg(unix)]
fn popup_session(
    tag: &str,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
    WindowSession,
) {
    popup_session_with(tag, std::collections::HashMap::new())
}

/// [`popup_session`] with more canned replies for the fake daemon.
#[cfg(unix)]
fn popup_session_with(
    tag: &str,
    mut replies: std::collections::HashMap<String, String>,
) -> (
    std::sync::mpsc::Receiver<(String, String)>,
    crate::mux::attach::conn::AttachConn,
    WindowSession,
) {
    replies.insert("new-window *".to_string(), "@7".to_string());
    replies.insert("list-panes -t @7".to_string(), "%9 0 *".to_string());
    let (rx, conn, mut session) = two_pane_session(
        tag,
        FakeScript {
            replies,
            ..FakeScript::default()
        },
    );
    session.modals.popups = crate::mux::popup::validate(&[crate::mux::popup::PopupEntry {
        key: "t".to_string(),
        command: "lazygit".to_string(),
        width: Some(crate::mux::popup::PopupSize::Percent(60).into()),
        height: Some(crate::mux::popup::PopupSize::Percent(50).into()),
        description: Some("git".to_string()),
    }])
    .expect("valid");
    session.modals.popup_opener = fake_opener;
    (rx, conn, session)
}

/// prefix + the popup's key opens it: a `new-window` beside the shown
/// window running the quoted launcher (which holds the command), then
/// the pane lookup and the stream; the seed builds the mirror and the
/// size report is the box's inner grid.
#[cfg(unix)]
#[test]
fn popup_key_opens_a_scratch_window_and_mirrors_its_stream() {
    let (rx, mut conn, mut session) = popup_session("popupopen");
    chord(&mut session, &mut conn, b't');
    assert!(session.modals.popup_active(), "the popup owns the input");
    let new_window = wait_recorded(&rx, "new-window");
    // The command runs inline now (the start-command cut stops the flag
    // scan at the `--`), so the line carries it verbatim.
    assert_eq!(new_window, "new-window -t @0 -n popup -- lazygit");
    settle(&mut session, &mut conn);
    assert_eq!(wait_recorded(&rx, "list-panes"), "list-panes -t @7");
    settle(&mut session, &mut conn);
    assert_eq!(session.modals.popup_window(), Some("@7"));

    // The box: 60% x 50% of the 80x23 pane area, centered.
    let outer = session
        .renderer
        .popup
        .as_ref()
        .map(|p| p.outer)
        .expect("box");
    assert_eq!((outer.width, outer.height), (48, 11));
    assert_eq!((outer.x, outer.y), (16, 6));
    fake_send(StreamEvent::Seed {
        pane: "%9".to_string(),
        size: (80, 24),
        exited: None,
        seed: b"HELLO-POPUP".to_vec(),
    });
    session.drain_popup(&mut conn);
    assert_eq!(fake_sizes(), vec![(46, 9)], "the inner grid is reported");
    fake_send(StreamEvent::Output(b" more".to_vec()));
    session.drain_popup(&mut conn);
    session.renderer.render_frame();
    let row: String = (outer.x + 1..outer.x + 20)
        .map(|x| {
            session
                .renderer
                .cell(x, outer.y + 1)
                .expect("cell")
                .symbol()
                .to_string()
        })
        .collect();
    assert!(
        row.starts_with("HELLO-POPUP more"),
        "the box paints the mirror: {row:?}"
    );
    let title: String = (outer.x..outer.x + 10)
        .map(|x| {
            session
                .renderer
                .cell(x, outer.y)
                .expect("cell")
                .symbol()
                .to_string()
        })
        .collect();
    assert!(
        title.contains("git"),
        "the border carries the title: {title:?}"
    );
}

/// A daemon that announces `new-window transient` gets the scratch
/// window marked; the line for one that does not is pinned above.
#[cfg(unix)]
#[test]
fn a_popup_window_is_transient_where_the_daemon_knows_the_flag() {
    let replies = std::collections::HashMap::from([(
        "list-commands".to_string(),
        "new-window detached transient\nfeatures replay-held-state".to_string(),
    )]);
    let (rx, mut conn, mut session) = popup_session_with("popuptransient", replies);
    chord(&mut session, &mut conn, b't');
    assert_eq!(
        wait_recorded(&rx, "new-window"),
        "new-window -t @0 -n popup --transient -- lazygit"
    );
}

/// While the popup is up, plain bytes, keys, and pastes go to the
/// popup's pane, never the focused tiled pane; other prefix chords are
/// consumed; prefix prefix sends the literal; prefix + the key closes
/// it and kills the scratch window.
#[cfg(unix)]
#[test]
fn popup_captures_input_and_its_key_closes_it() {
    let (rx, mut conn, mut session) = popup_session("popupkeys");
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    drained(&rx);
    session.route_stdin_bytes(&mut conn, b"ab");
    settle(&mut session, &mut conn);
    assert_eq!(
        wait_recorded(&rx, "send-keys"),
        "send-keys -t %9 -H 61 62",
        "typing reaches the popup pane"
    );
    // A management chord (split) is consumed, not run.
    session.route_stdin_bytes(&mut conn, &[crate::mux::attach::C_B, b'%']);
    settle(&mut session, &mut conn);
    assert!(
        !drained(&rx).iter().any(|l| l.starts_with("split-window")),
        "chords are consumed while the popup is up"
    );
    // prefix prefix: the literal reaches the popup.
    session.route_stdin_bytes(
        &mut conn,
        &[crate::mux::attach::C_B, crate::mux::attach::C_B],
    );
    settle(&mut session, &mut conn);
    assert_eq!(wait_recorded(&rx, "send-keys"), "send-keys -t %9 -H 02");
    // An arrow re-encodes against the POPUP's input modes: its seed
    // turned DECCKM on, so Up is SS3 A (the tiled pane would send CSI).
    fake_send(StreamEvent::Seed {
        pane: "%9".to_string(),
        size: (46, 9),
        exited: None,
        seed: b"\x1b[?1h".to_vec(),
    });
    session.drain_popup(&mut conn);
    session.route_stdin_bytes(&mut conn, b"\x1b[A");
    settle(&mut session, &mut conn);
    assert_eq!(
        wait_recorded(&rx, "send-keys"),
        "send-keys -t %9 -H 1b 4f 41"
    );
    // prefix t closes it.
    session.route_stdin_bytes(&mut conn, &[crate::mux::attach::C_B, b't']);
    settle(&mut session, &mut conn);
    assert!(!session.modals.popup_active(), "the key closes the popup");
    assert!(session.renderer.popup.is_none(), "the box is cleared");
    assert_eq!(wait_recorded(&rx, "kill-window"), "kill-window -t @7");
    // Typing reaches the tiled pane again.
    session.renderer.focus(1);
    session.route_stdin_bytes(&mut conn, b"z");
    settle(&mut session, &mut conn);
    assert_eq!(wait_recorded(&rx, "send-keys"), "send-keys -t %1 -H 7a");
}

/// The command's exit (or the stream ending) closes the popup and
/// kills the scratch window; prefix d with a popup up closes it and
/// detaches.
#[cfg(unix)]
#[test]
fn popup_closes_when_its_command_exits_and_on_detach() {
    let (rx, mut conn, mut session) = popup_session("popupexit");
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    fake_send(StreamEvent::Seed {
        pane: "%9".to_string(),
        size: (46, 9),
        exited: None,
        seed: Vec::new(),
    });
    fake_send(StreamEvent::Exited(Some(0)));
    session.drain_popup(&mut conn);
    assert!(!session.modals.popup_active(), "the exit closes the popup");
    assert_eq!(wait_recorded(&rx, "kill-window"), "kill-window -t @7");

    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    assert!(session.modals.popup_active());
    let detached = session.route_stdin_bytes(&mut conn, &[crate::mux::attach::C_B, b'd']);
    assert!(detached, "prefix d still detaches");
    assert!(!session.modals.popup_active(), "and closes the popup first");
}

/// A key no popup claims stays unbound; a pane area under the 6x4
/// minimum refuses with a flash; a refused `new-window` drops the
/// popup with the reason.
#[cfg(unix)]
#[test]
fn popup_refusals_flash_and_leave_the_panes_in_charge() {
    let (rx, mut conn, mut session) = popup_session("popuprefuse");
    chord(&mut session, &mut conn, b'q');
    assert!(
        !session.modals.popup_active(),
        "an unclaimed key opens nothing"
    );
    session.refit_renderer(5, 3);
    chord(&mut session, &mut conn, b't');
    assert!(!session.modals.popup_active());
    assert_eq!(
        session.chrome.flash_text(),
        Some("popup: the pane area is too small")
    );
    assert!(
        !drained(&rx).iter().any(|l| l.starts_with("new-window")),
        "nothing reaches the daemon"
    );

    let mut failing = std::collections::HashSet::new();
    failing.insert("new-window *".to_string());
    let mut replies = std::collections::HashMap::new();
    replies.insert("new-window *".to_string(), "no such session".to_string());
    let (_rx, mut conn, mut session) = two_pane_session(
        "popupfail",
        FakeScript {
            replies,
            failing,
            ..FakeScript::default()
        },
    );
    session.modals.popups = crate::mux::popup::validate(&[crate::mux::popup::PopupEntry {
        key: "t".to_string(),
        command: "true".to_string(),
        ..Default::default()
    }])
    .expect("valid");
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    assert!(
        !session.modals.popup_active(),
        "a refused window drops the popup"
    );
    assert_eq!(
        session.chrome.flash_text(),
        Some("popup failed: no such session")
    );
}

/// The settings dialog's general tab lists every popup plus an add row
/// (the project rule: every TUI `[client]` key is editable there). The
/// add row's prompt takes `KEY [WxH] COMMAND` and writes a
/// `[[client.popup]]` table that applies live; editing a row rewrites
/// it; a bad spelling or a duplicate key flashes and writes nothing; an
/// empty commit deletes the popup.
#[test]
fn settings_popup_rows_add_edit_and_delete() {
    let (rx, mut conn, mut session) = command_menu_session("popupsettings");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\nresize-step = 2\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    // The general tab (two Tabs): its fixed rows (the tab-width and pane
    // relay rows included), then the add row — reach it before asserting, the
    // panel scrolls.
    session.route_stdin_bytes(&mut conn, b"\t\t");
    session.route_stdin_bytes(&mut conn, b"jjjjjjjjjjjjjjjj");
    let rows = overlay_text(&session);
    assert!(
        rows.iter()
            .any(|r| r.contains("+ add popup") && r.contains("KEY [WxH] COMMAND")),
        "the add row is listed: {rows:#?}"
    );
    session.route_stdin_bytes(&mut conn, b"\r");
    assert!(session.is_prompt(), "the add row opens the prompt");
    type_and_commit(&mut session, &mut conn, "t 80%x20 lazygit -p .");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("resize-step = 2"),
        "other keys survive: {written}"
    );
    assert!(written.contains("[[client.popup]]"), "{written}");
    assert!(written.contains("key = \"t\""), "{written}");
    assert!(written.contains("command = \"lazygit -p .\""), "{written}");
    assert!(written.contains("width = \"80%\""), "{written}");
    assert!(written.contains("height = 20"), "{written}");
    assert_eq!(wait_recorded(&rx, "reload-config"), "reload-config");
    assert_eq!(session.modals.popups.len(), 1, "applied live");
    assert_eq!(session.modals.popups[0].key, b't');
    let rows = overlay_text(&session);
    assert!(
        rows.iter()
            .any(|r| r.contains("popup") && r.contains("t 80%x20 lazygit -p .")),
        "the new popup is a row: {rows:#?}"
    );

    // A bad spelling flashes and keeps the prompt; a clash with the
    // existing popup's key is refused too.
    session.route_stdin_bytes(&mut conn, b"j\r");
    type_and_commit(&mut session, &mut conn, "t htop");
    assert!(session.is_prompt(), "a duplicate key keeps the prompt up");
    assert!(
        session
            .chrome
            .flash_text()
            .is_some_and(|f| f.contains("earlier popup")),
        "{:?}",
        session.chrome.flash_text()
    );
    session.leave_prompt();

    // Edit the popup row (index 6): its size and command change.
    session.route_stdin_bytes(&mut conn, b"k\r");
    assert_eq!(session.prompt_mut().text, "t 80%x20 lazygit -p .");
    type_and_commit(&mut session, &mut conn, "t htop");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("command = \"htop\""), "{written}");
    assert!(!written.contains("width"), "{written}");
    assert_eq!(session.modals.popups[0].entry.command, "htop");

    // An empty commit deletes it: the key is gone from the file.
    session.route_stdin_bytes(&mut conn, b"\r");
    type_and_commit(&mut session, &mut conn, "");
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("popup = []"), "{written}");
    assert!(session.modals.popups.is_empty(), "deleted live");
}

/// The config's `[[client.popup]]` tables reach the session on reload,
/// and the tab strip leaves an open popup's scratch window out.
#[test]
fn popup_tables_apply_on_reload() {
    let (_rx, _conn, mut session) = two_pane_session("popupreload", FakeScript::default());
    let file: crate::mux::config::ConfigFile =
        toml::from_str("[client]\n[[client.popup]]\nkey = \"t\"\ncommand = \"htop\"\nwidth = 30\n")
            .expect("parses");
    let chords = crate::mux::config::reload_client_chords(
        &file,
        &crate::mux::config::Chords::with_defaults(),
    )
    .expect("chords");
    session.apply_chords(&chords, &file);
    assert_eq!(session.modals.popups.len(), 1);
    assert_eq!(session.modals.popups[0].key, b't');
    assert!(session.modals.popup_for_key(b't').is_some());
}

/// The popup encodes keys against its mirror, so the seed reply's keyboard
/// state must reach it: the seed bytes do not carry it.
#[cfg(unix)]
#[test]
fn the_popup_mirror_takes_the_keyboard_state_the_seed_names() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let daemon = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut line = String::new();
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut line)
            .expect("command");
        stream
            .write_all(b"%begin 1 1 1\npane %9 80x24 gen=1 kbd=1 mok=2\nSEED\n%end 1 1 1\n")
            .expect("reply");
    });
    let link = super::super::popup::open_stream(Some(&socket), "%9").expect("stream");
    let event = link
        .events
        .recv_timeout(crate::mux::test_wait::CEILING)
        .expect("seed")
        .event;
    daemon.join().expect("daemon");
    let StreamEvent::Seed { seed, .. } = event else {
        panic!("not a seed: {event:?}");
    };
    let mut mirror = par_term_emu_core::terminal::Terminal::new(80, 24);
    mirror.process(&seed);
    assert_eq!(
        (mirror.keyboard_flags(), mirror.modify_other_keys_mode()),
        (1, 2)
    );
}

#[cfg(unix)]
#[test]
fn a_paste_past_the_hold_cap_is_one_paste_in_a_popup() {
    let (rx, mut conn, mut session) = popup_session("popup-big-paste");
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    fake_send(StreamEvent::Seed {
        pane: "%9".to_string(),
        size: (46, 9),
        exited: None,
        seed: b"\x1b[?2004h".to_vec(),
    });
    session.drain_popup(&mut conn);
    drained(&rx);
    let (payload, framed) = big_paste();
    let got = paste_in_reads(&mut session, &mut conn, &rx, "%9", &payload, 5);
    assert_same_bytes(&got, &framed);
}

#[cfg(any(target_os = "linux", windows))]
mod busy_pipe {
    #[cfg(windows)]
    use crate::mux::ipc::busy_pipe::{answered, listener};
    #[cfg(target_os = "linux")]
    use crate::mux::ipc::full_backlog::{answered, listener};

    #[test]
    fn the_popup_stream_gives_up_within_the_interactive_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("s.sock");
        let _busy = listener(&socket);
        let err = answered(move || {
            crate::mux::attach::render::popup::open_stream(Some(&socket), "%0").err()
        })
        .expect("no daemon takes the connection");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
        assert!(err.to_string().ends_with("within 1000ms"), "{err}");
    }
}

const POPUPS: &str = "# top\n[client]\nresize-step = 2 # step\n\n# first\n[[client.popup]]\nkey = \"a\" # ka\ncommand = \"one\"\nextra = 1\n\n# second\n[[client.popup]]\nkey = \"b\"\n# about b\ncommand = \"two\" # cmd\n\n[daemon]\nexit-empty = false\n";

const THIRD: &str = "\n# third\n[[client.popup]]\nkey = \"c\"\ncommand = \"three\"\n";

/// A dialog on its general tab over `config`, its popups loaded.
fn popup_dialog(
    tag: &str,
    config: &str,
) -> (
    AttachConn,
    WindowSession,
    std::path::PathBuf,
    tempfile::TempDir,
) {
    let (_rx, mut conn, mut session) = command_menu_session(tag);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, config).unwrap();
    session.settings_path = Some(path.clone());
    session.reload_config(&mut conn);
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t");
    (conn, session, path, dir)
}

/// Open popup row `at` (`2` = the add row of a two-popup dialog; 16 fixed rows).
fn open_popup_row(session: &mut WindowSession, conn: &mut AttachConn, at: usize) {
    session.route_stdin_bytes(conn, &[b'k'; 40]);
    session.route_stdin_bytes(conn, &vec![b'j'; 16 + at]);
    session.route_stdin_bytes(conn, b"\r");
    assert!(session.is_prompt(), "row {at}");
}

/// r2-attach-06: adding, changing and deleting one popup leaves every
/// other byte of the file alone.
#[test]
fn a_popup_write_keeps_the_other_tables() {
    let (mut conn, mut session, path, _dir) = popup_dialog("popupbytes", POPUPS);
    let file = || std::fs::read_to_string(&path).unwrap();
    open_popup_row(&mut session, &mut conn, 2);
    type_and_commit(&mut session, &mut conn, "c three");
    let added = POPUPS.replace(
        "\n[daemon]",
        "\n[[client.popup]]\nkey = \"c\"\ncommand = \"three\"\n\n[daemon]",
    );
    assert_eq!(file(), added);
    open_popup_row(&mut session, &mut conn, 1);
    type_and_commit(&mut session, &mut conn, "b 50x10 htop");
    let edited = added.replace(
        "command = \"two\" # cmd\n",
        "command = \"htop\" # cmd\nwidth = 50\nheight = 10\n",
    );
    assert_eq!(file(), edited);
    open_popup_row(&mut session, &mut conn, 2);
    type_and_commit(&mut session, &mut conn, "");
    assert_eq!(
        file(),
        edited.replace("\n[[client.popup]]\nkey = \"c\"\ncommand = \"three\"\n", "")
    );
}

/// r2-attach-05: a dialog opened before another writer added a popup
/// changes only the entry it edits, and renews its list.
#[test]
fn a_stale_popup_dialog_keeps_what_others_added() {
    let keys = |session: &WindowSession| {
        session
            .modals
            .popups
            .iter()
            .map(|p| format!("{} {}", p.entry.key, p.entry.command))
            .collect::<Vec<_>>()
    };
    let grown = POPUPS.replace("\n[daemon]", &format!("{THIRD}\n[daemon]"));
    for (row, text, want) in [
        (2, "d four", vec!["a one", "b two", "c three", "d four"]),
        (0, "a uno", vec!["a uno", "b two", "c three"]),
        (0, "", vec!["b two", "c three"]),
    ] {
        let (mut conn, mut session, path, _dir) = popup_dialog("popupstale", POPUPS);
        std::fs::write(&path, &grown).unwrap();
        open_popup_row(&mut session, &mut conn, row);
        type_and_commit(&mut session, &mut conn, text);
        assert_eq!(keys(&session), want, "{text:?}");
    }
    // Added under the dialog: a clash keeps the prompt up.
    let (mut conn, mut session, path, _dir) = popup_dialog("popupclash", POPUPS);
    std::fs::write(&path, &grown).unwrap();
    open_popup_row(&mut session, &mut conn, 2);
    type_and_commit(&mut session, &mut conn, "c mine");
    assert!(session.is_prompt(), "clash");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), grown);
    session.leave_prompt();
    // Gone under the dialog: nothing is written.
    let gone = grown.replace("key = \"a\" # ka", "key = \"q\"");
    for text in ["a uno", ""] {
        std::fs::write(&path, POPUPS).unwrap();
        session.reload_config(&mut conn);
        session.enter_settings();
        session.route_stdin_bytes(&mut conn, b"\t\t");
        open_popup_row(&mut session, &mut conn, 0);
        std::fs::write(&path, &gone).unwrap();
        type_and_commit(&mut session, &mut conn, text);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), gone, "{text:?}");
        assert!(!session.is_prompt());
        assert!(
            session
                .chrome
                .flash_text()
                .is_some_and(|f| f.contains("no longer")),
            "{:?}",
            session.chrome.flash_text()
        );
        session.leave_settings();
    }
    // Another client's reload renews an open dialog's rows.
    let (_conn, mut session, path, _dir) = popup_dialog("popuprenew", POPUPS);
    std::fs::write(&path, &grown).unwrap();
    session.on_config_changed();
    let rows = overlay_text(&session).join("\n");
    assert!(
        matches!(&session.modals.current, Modal::Settings(s) if s.popups.len() == 3),
        "{rows}"
    );
}

/// The inline spellings the loader accepts are edited in place too.
#[test]
fn a_popup_write_edits_inline_spellings_in_place() {
    for config in [
        "[client]\npopup = [{ key = \"a\", command = \"one\" }, { key = \"b\", command = \"two\" }]\n",
        "client = { popup = [{ key = \"a\", command = \"one\" }, { key = \"b\", command = \"two\" }] }\n",
    ] {
        let (mut conn, mut session, path, _dir) = popup_dialog("popupinline", config);
        let file = || std::fs::read_to_string(&path).unwrap();
        open_popup_row(&mut session, &mut conn, 1);
        type_and_commit(&mut session, &mut conn, "b htop");
        assert_eq!(file(), config.replace("\"two\"", "\"htop\""));
        open_popup_row(&mut session, &mut conn, 0);
        type_and_commit(&mut session, &mut conn, "");
        assert_eq!(
            file(),
            config.replace("{ key = \"a\", command = \"one\" }, { key = \"b\", command = \"two\" }", "{ key = \"b\", command = \"htop\" }")
        );
        open_popup_row(&mut session, &mut conn, 1);
        type_and_commit(&mut session, &mut conn, "c three");
        assert_eq!(session.modals.popups.len(), 2, "{}", file());
    }
}

/// Counts the screen clears and keeps the rows each frame flushed.
#[derive(Default)]
struct RepaintSink {
    repaints: usize,
    rows: std::collections::BTreeSet<u16>,
    raw: Vec<u8>,
}

impl super::super::FlushSink for RepaintSink {
    fn flush(
        &mut self,
        diff: &[(u16, u16, ratatui::buffer::Cell)],
        _borders: &[(u32, crate::mux::attach::render::CellBorder)],
        _links: &[(u32, crate::mux::attach::render::CellLink)],
    ) {
        self.rows.extend(diff.iter().map(|(_, y, _)| *y));
    }
    fn write_raw(&mut self, bytes: &[u8]) {
        self.raw.extend_from_slice(bytes);
    }
    fn repaint_all(&mut self) {
        self.repaints += 1;
        self.rows.clear();
    }
    fn anchor_hidden_cursor(&mut self, _x: u16, _y: u16) {}
    fn place_cursor(
        &mut self,
        _cursor: Option<(u16, u16, par_term_emu_core::cursor::CursorStyle)>,
    ) {
    }
}

/// r3-attach-10: a shrink undone within one poll leaves the size on record,
/// and only the signal tells that the host cut its screen.
#[test]
fn a_resize_signal_with_an_unchanged_size_repaints_once() {
    use crate::mux::attach::lifecycle;
    let _flag = lifecycle::RESIZE_TESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_rx, mut conn, mut session) = two_pane_session("winch", FakeScript::default());
    let mut sink = RepaintSink::default();
    let mut size = (0, 0);
    lifecycle::take_resize();
    let _ = session.pump_resize(&mut conn, &mut sink, &mut size);
    assert_eq!(sink.repaints, 1, "the first tick paints");
    let _ = session.pump_resize(&mut conn, &mut sink, &mut size);
    assert_eq!(sink.repaints, 1, "nothing moved");

    lifecycle::raise_resize();
    let _ = session.pump_resize(&mut conn, &mut sink, &mut size);
    let _ = session.pump_resize(&mut conn, &mut sink, &mut size);
    assert_eq!(sink.repaints, 2, "one repaint");
    let last = session.geometry.frame_size().1;
    assert!(
        sink.rows.len() >= usize::from(last),
        "rows: {:?}",
        sink.rows
    );
}

/// A popup open over the fake stream, its mirror seeded with `seed`.
#[cfg(unix)]
fn seeded_popup(tag: &str, seed: &[u8]) -> (AttachConn, WindowSession) {
    let (_rx, mut conn, mut session) = popup_session(tag);
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    fake_send(StreamEvent::Seed {
        pane: "%9".to_string(),
        size: (46, 9),
        exited: None,
        seed: seed.to_vec(),
    });
    session.drain_popup(&mut conn);
    (conn, session)
}

/// r3-attach-04: an image without `c=`/`r=` moves the cursor by the cells it
/// covers, so the mirror needs the daemon's cell size, also a later one.
#[cfg(unix)]
#[test]
fn the_popup_mirror_places_text_after_an_image_as_its_pane_does() {
    // 10x40 pixels, no `c=`/`r=`: two rows of 10x20 cells.
    let image = {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 10 * 40 * 4]);
        format!("\x1b_Ga=T,f=32,s=10,v=40;{data}\x1b\\x")
    };
    let row_after = |cell_px, late: bool| {
        let (_rx, mut conn, mut session) = popup_session("popupcells");
        session.renderer.set_daemon_cell_px(Some((10, 20)));
        chord(&mut session, &mut conn, b't');
        settle(&mut session, &mut conn);
        settle(&mut session, &mut conn);
        fake_send(StreamEvent::Seed {
            pane: "%9".to_string(),
            size: (46, 9),
            exited: None,
            seed: Vec::new(),
        });
        session.drain_popup(&mut conn);
        if late {
            session.renderer.set_daemon_cell_px(Some(cell_px));
        }
        fake_send(StreamEvent::Output(image.clone().into_bytes()));
        session.drain_popup(&mut conn);
        session
            .renderer
            .popup_terminal()
            .expect("popup")
            .cursor()
            .row
    };
    assert_eq!(row_after((10, 20), false), 2, "two rows of 20 pixels");
    assert_eq!(row_after((10, 10), true), 4, "four rows of 10 pixels");
}

/// What the pump's clipboard step wrote to the host since the last call.
#[cfg(unix)]
fn clipboard_writes(session: &mut WindowSession) -> usize {
    let out = std::mem::take(&mut session.notify.outbox);
    out.windows(5).filter(|w| w == b"\x1b]52;").count()
}

#[cfg(unix)]
const COPY: &[u8] = b"\x1b]52;c;aGk=\x07";

/// r3-attach-05: a popup program's clipboard write reaches the host once,
/// and not at all with `pane-clipboard` off.
#[cfg(unix)]
#[test]
fn a_popups_clipboard_write_reaches_the_host_once() {
    for (relay, want) in [(true, 1), (false, 0)] {
        let (mut conn, mut session) = seeded_popup("popupclip", b"");
        session.relay_clipboard = relay;
        fake_send(StreamEvent::Output(COPY.to_vec()));
        session.drain_popup(&mut conn);
        session.bridge_pane_clipboard();
        session.bridge_pane_clipboard();
        assert_eq!(clipboard_writes(&mut session), want, "relay {relay}");
        session.close_popup(&mut conn);
        assert_eq!(clipboard_writes(&mut session), 0, "not again on close");
    }
}

/// r3-attach-05: a command that copies and exits at once, in one drain, and
/// a detach right after the write.
#[cfg(unix)]
#[test]
fn a_popups_clipboard_write_survives_its_close_and_a_detach() {
    let (mut conn, mut session) = seeded_popup("popupcopyexit", b"");
    fake_send(StreamEvent::Output(COPY.to_vec()));
    fake_send(StreamEvent::Exited(Some(0)));
    session.drain_popup(&mut conn);
    assert!(!session.modals.popup_active());
    assert_eq!(clipboard_writes(&mut session), 1, "bridged before the drop");

    let (mut conn, mut session) = seeded_popup("popupcopydetach", b"");
    fake_send(StreamEvent::Output(COPY.to_vec()));
    session.drain_popup(&mut conn);
    let mut sink = RepaintSink::default();
    session.popup_teardown(&mut conn, &mut sink);
    assert!(sink.raw.starts_with(b"\x1b]52;"), "bridged at the detach");

    // `prefix d` closes the popup first: its write leaves with the teardown.
    let (mut conn, mut session) = seeded_popup("popupcopyd", b"");
    fake_send(StreamEvent::Output(COPY.to_vec()));
    session.drain_popup(&mut conn);
    assert!(session.route_stdin_bytes(&mut conn, &[crate::mux::attach::C_B, b'd']));
    let mut sink = RepaintSink::default();
    session.popup_teardown(&mut conn, &mut sink);
    assert!(sink.raw.starts_with(b"\x1b]52;"), "after prefix d");
}

/// r3-attach-03: a resize asks for the pane's screen again, and the mirror
/// takes the reply's reflow mode, keyboard state and fence.
#[cfg(unix)]
#[test]
fn a_popup_resize_replays_the_pane_and_fences_its_output() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let (read_all, held) = std::sync::mpsc::channel::<()>();
    let daemon = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(crate::mux::test_wait::CEILING))
            .expect("timeout");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut next = move || {
            let mut line = String::new();
            reader.read_line(&mut line).expect("a command");
            line.trim_end().to_string()
        };
        assert_eq!(next(), "control-pane -t %9");
        let seed = crate::mux::emit_block(1, "pane %9 46x9 gen=1 kbd=1 mok=0\nSEED", true);
        stream.write_all(seed.as_bytes()).expect("seed");
        assert_eq!(next(), "refresh-client -t %9 -C 46x9");
        let empty = crate::mux::emit_block(2, "", true);
        stream.write_all(empty.as_bytes()).expect("size reply");
        assert_eq!(next(), "refresh-client -t %9");
        let replay = crate::mux::emit_block_flags(
            3,
            "\x1b[H\x1b[2JREPLAYED",
            true,
            "1 gen=10 reflow=1 kbdstack=3 kbd=5 mok=2",
        );
        stream.write_all(replay.as_bytes()).expect("replay");
        stream
            .write_all(b"%output %9 gen=10 STALE\n%output %9 gen=11 +fresh\n")
            .expect("output");
        // Held open until the client has read everything.
        let _ = held.recv_timeout(crate::mux::test_wait::CEILING);
    });

    let (_rx, mut conn, mut session) = popup_session("popupreplay");
    session.modals.popup_opener = super::super::popup::open_stream;
    session.modals.socket = Some(socket);
    chord(&mut session, &mut conn, b't');
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    let screen = |session: &WindowSession| {
        session
            .renderer
            .popup_terminal()
            .map(|t| t.content())
            .unwrap_or_default()
    };
    let deadline = std::time::Instant::now() + crate::mux::test_wait::CEILING;
    while !screen(&session).contains("fresh") && std::time::Instant::now() < deadline {
        session.drain_popup(&mut conn);
        std::thread::yield_now();
    }
    assert_eq!(screen(&session).trim_end(), "REPLAYED+fresh");
    let term = session.renderer.popup_terminal().expect("mirror");
    assert!(term.xterm_resize(), "reflow=1");
    assert_eq!(
        (term.keyboard_flags(), term.modify_other_keys_mode()),
        (5, 2)
    );
    assert_eq!(term.keyboard_stack(), [3], "kbdstack=");
    session.close_popup(&mut conn);
    drop(session);
    drop(read_all);
    daemon.join().expect("daemon");
}

/// r5-new-code-02: the seed of a pane on its alternate screen names the main
/// screen's keyboard state, which leaving that screen brings back.
#[cfg(unix)]
#[test]
fn the_popup_mirror_takes_the_main_screens_keyboard_state_the_seed_names() {
    use std::io::{BufRead, BufReader, Write};
    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("s.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let daemon = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut line = String::new();
        BufReader::new(stream.try_clone().expect("clone"))
            .read_line(&mut line)
            .expect("command");
        stream
            .write_all(b"%begin 1 1 1\npane %9 80x24 gen=1 kbdmain=0,5 colors= kbd=0 mok=0\n\x1b[?1049h\n%end 1 1 1\n")
            .expect("reply");
    });
    let link = super::super::popup::open_stream(Some(&socket), "%9").expect("stream");
    let event = link
        .events
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("seed")
        .event;
    daemon.join().expect("daemon");
    let StreamEvent::Seed { seed, .. } = event else {
        panic!("not a seed: {event:?}");
    };
    let mut mirror = par_term_emu_core::terminal::Terminal::new(80, 24);
    mirror.process(&seed);
    assert!(mirror.is_alt_screen_active());
    assert_eq!(mirror.keyboard_flags(), 0);
    mirror.process(b"\x1b[?1049l");
    assert_eq!(mirror.keyboard_flags(), 5);
    assert_eq!(mirror.keyboard_stack(), [0]);
}

/// r6-attach-15: text, a key and a paste typed while the popup is still
/// opening reach its pane, in order; a popup that fails to open takes them
/// with it.
#[cfg(unix)]
#[test]
fn input_typed_while_a_popup_opens_reaches_its_pane() {
    use par_term_emu_core::keyboard::{TermKey, TermKeyEvent};
    let (rx, mut conn, mut session) = popup_session("popupearly");
    session.route_stdin_bytes(&mut conn, b"\x02tls");
    session.popup_route_key(&mut conn, &TermKeyEvent::functional(TermKey::Up, 0));
    session.route_stdin_bytes(&mut conn, b"\x1b[200~hi\x1b[201~");
    settle(&mut session, &mut conn);
    settle(&mut session, &mut conn);
    session.route_stdin_bytes(&mut conn, b"!");
    settle(&mut session, &mut conn);
    let typed: Vec<String> = drained(&rx)
        .into_iter()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert_eq!(
        typed,
        [
            "send-keys -t %9 -H 6c 73 1b 5b 41 68 69",
            "send-keys -t %9 -H 21"
        ]
    );

    let failing = std::collections::HashSet::from(["new-window *".to_string()]);
    let (rx, mut conn, mut session) = two_pane_session(
        "popupearlyfail",
        FakeScript {
            failing,
            ..FakeScript::default()
        },
    );
    session.modals.popups = crate::mux::popup::validate(&[crate::mux::popup::PopupEntry {
        key: "t".to_string(),
        command: "true".to_string(),
        ..Default::default()
    }])
    .expect("valid");
    session.route_stdin_bytes(&mut conn, b"\x02trm -rf x\r");
    settle(&mut session, &mut conn);
    assert!(!session.modals.popup_active());
    session.route_stdin_bytes(&mut conn, b"a");
    settle(&mut session, &mut conn);
    let typed: Vec<String> = drained(&rx)
        .into_iter()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert_eq!(typed, ["send-keys -t %1 -H 61"], "nothing tiled got it");
}
