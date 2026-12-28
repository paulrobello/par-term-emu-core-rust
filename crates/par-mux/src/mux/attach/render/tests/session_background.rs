//! WindowSession suites: `[client] background-color`, the theme
//! backgrounds, and what is reported to the daemon for them.

use super::*;
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::input::HostReport;
use std::sync::mpsc::Receiver;

struct Rig {
    rx: Receiver<(String, String)>,
    conn: AttachConn,
    session: WindowSession,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(tag: &str) -> Self {
        let (rx, conn) = recording_conn(tag);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let mut session = WindowSession::new(80, 25);
        session.settings_path = Some(path.clone());
        session
            .renderer
            .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
        Self {
            rx,
            conn,
            session,
            path,
            _dir: dir,
        }
    }

    /// Write `[client]` keys and reload, then return the colour reports
    /// that reload sent.
    fn reload(&mut self, keys: &str) -> Vec<String> {
        std::fs::write(&self.path, format!("[client]\n{keys}")).expect("config");
        self.session.reload_config(&mut self.conn);
        self.reports()
    }

    /// The colour reports sent so far. The marker command bounds the read.
    fn reports(&mut self) -> Vec<String> {
        let _ = self.conn.send_forget("list-sessions");
        let mut out = Vec::new();
        loop {
            let (name, line) = self
                .rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the marker");
            match name.as_str() {
                "list-sessions" => return out,
                "set-client-colors" => out.push(line),
                _ => {}
            }
        }
    }

    fn host(&mut self, rgb: (u8, u8, u8)) -> Vec<String> {
        self.session
            .on_host_report(&mut self.conn, HostReport::Background(rgb));
        self.reports()
    }

    /// The first pane's cells 0..n of its first row after painting `bytes`.
    fn paint(&mut self, bytes: &str, n: u16) -> Vec<(RtColor, RtColor)> {
        self.session
            .renderer
            .feed_output(1, format!("\x1b[0m\x1b[H\x1b[2J{bytes}").as_bytes());
        self.session.renderer.render_frame();
        (0..n)
            .map(|x| {
                let cell = &self.session.renderer.frames.buffer[(x, 0)];
                (cell.fg, cell.bg)
            })
            .collect()
    }

    fn fill(&mut self) -> RtColor {
        self.paint("", 1)[0].1
    }
}

const fn c(r: u8, g: u8, b: u8) -> RtColor {
    RtColor::Rgb(r, g, b)
}

#[test]
fn the_default_config_reports_only_the_hosts_answer() {
    let mut rig = Rig::new("bg-default");
    assert_eq!(rig.reload(""), Vec::<String>::new(), "no reply yet");
    assert_eq!(
        rig.paint("a", 1),
        vec![(RtColor::Indexed(7), RtColor::Reset)]
    );
    assert_eq!(
        rig.host((1, 2, 3)),
        ["set-client-colors -f e5e5e5 -b 010203"]
    );
    assert_eq!(rig.paint("a", 1), vec![(RtColor::Indexed(7), c(1, 2, 3))]);
}

/// The host never answers, then answers late with another colour: the
/// setting holds. Clearing it goes back to what the host said meanwhile.
#[test]
fn background_color_outranks_the_host_until_cleared() {
    let mut rig = Rig::new("bg-set");
    assert_eq!(
        rig.reload("background-color = \"#102030\"\n"),
        ["set-client-colors -f ffffff -b 102030"]
    );
    assert_eq!(
        rig.paint("a", 1),
        vec![(c(255, 255, 255), c(0x10, 0x20, 0x30))]
    );
    assert_eq!(rig.host((1, 2, 3)), Vec::<String>::new());
    assert_eq!(
        rig.reload("background-color = \"#102030\"\n"),
        ["set-client-colors -f ffffff -b 102030"],
        "every reload reports the setting again"
    );
    assert_eq!(rig.fill(), c(0x10, 0x20, 0x30));
    // A background the program set itself is its own.
    assert_eq!(rig.paint("\x1b[48;2;9;9;9ma", 1)[0].1, c(9, 9, 9));
    assert_eq!(rig.reload(""), ["set-client-colors -f e5e5e5 -b 010203"]);
    assert_eq!(rig.paint("a", 1), vec![(RtColor::Indexed(7), c(1, 2, 3))]);
}

#[test]
fn an_invalid_background_color_warns_and_is_ignored() {
    let mut rig = Rig::new("bg-invalid");
    rig.host((1, 2, 3));
    assert_eq!(
        rig.reload("background-color = \"teal\"\n"),
        Vec::<String>::new()
    );
    assert_eq!(rig.fill(), c(1, 2, 3));
    let flash = rig.session.chrome.flash_text().unwrap_or_default();
    assert!(flash.contains("background-color"), "{flash}");
}

#[test]
fn a_light_background_color_takes_black_text() {
    let mut rig = Rig::new("bg-light");
    assert_eq!(
        rig.reload("background-color = \"#fafafa\"\n"),
        ["set-client-colors -f 000000 -b fafafa"]
    );
}

/// Setting, then theme, then host; a theme change repaints and reports, and
/// default text takes the theme's text
/// colour, and so does SGR 37, which the core stores as the same value.
#[test]
fn a_themes_background_outranks_the_host_and_changes_live() {
    let mut rig = Rig::new("bg-theme");
    rig.host((1, 2, 3));
    assert_eq!(
        rig.reload("theme = \"gruvbox-light\"\n"),
        ["set-client-colors -f 3c3836 -b fbf1c7"]
    );
    let (text, paper) = (c(0x3c, 0x38, 0x36), c(0xfb, 0xf1, 0xc7));
    assert_eq!(
        rig.paint("a\x1b[37mw\x1b[39mb", 4),
        vec![(text, paper), (text, paper), (text, paper), (text, paper)]
    );
    assert_eq!(
        rig.reload("theme = \"nord\"\n"),
        ["set-client-colors -f eceff4 -b 2e3440"]
    );
    assert_eq!(rig.fill(), c(0x2e, 0x34, 0x40));
    assert_eq!(
        rig.reload("theme = \"nord\"\nbackground-color = \"#000000\"\n"),
        ["set-client-colors -f eceff4 -b 000000"]
    );
    assert_eq!(rig.fill(), c(0, 0, 0));
    assert_eq!(
        rig.reload("theme = \"default\"\n"),
        ["set-client-colors -f e5e5e5 -b 010203"]
    );
    assert_eq!(rig.fill(), c(1, 2, 3));
}

/// A foreground or background a program set is painted as it is.
#[test]
fn a_programs_own_colors_stay_under_a_theme() {
    let mut rig = Rig::new("bg-program");
    rig.reload("theme = \"gruvbox-light\"\n");
    assert_eq!(
        rig.paint("\x1b[38;2;4;5;6;48;2;7;8;9ma\x1b[31;44mb", 2),
        vec![
            (c(4, 5, 6), c(7, 8, 9)),
            (RtColor::Indexed(1), RtColor::Indexed(4))
        ]
    );
}

/// `auto` reads the setting, else the host, never the theme's own
/// background.
#[test]
fn auto_never_follows_the_themes_own_background() {
    let mut rig = Rig::new("bg-auto");
    rig.host((1, 2, 3));
    let keys = "theme = \"auto\"\ntheme-dark = \"gruvbox-light\"\ntheme-light = \"nord\"\n";
    rig.reload(keys);
    assert_eq!(rig.fill(), c(0xfb, 0xf1, 0xc7), "the dark host's pick");
    rig.reload(keys);
    assert_eq!(rig.fill(), c(0xfb, 0xf1, 0xc7), "and it stays");
    rig.reload(&format!("{keys}background-color = \"#ffffff\"\n"));
    assert_eq!(rig.session.theme.effective(), "nord");
    // A host report does not outrank the setting.
    rig.session
        .observe_host_appearance(crate::mux::theme::Appearance::Dark);
    assert_eq!(rig.session.theme.effective(), "nord");
    rig.reload(keys);
    assert_eq!(rig.session.theme.effective(), "gruvbox-light");
}

#[test]
fn the_borders_tab_edits_and_clears_background_color() {
    use super::super::modal_settings::SettingsSection;
    let mut rig = Rig::new("bg-dialog");
    rig.reload("background-color = \"#102030\"\n");
    rig.session.enter_settings();
    rig.session.route_stdin_bytes(&mut rig.conn, b"\t");
    let Modal::Settings(state) = &rig.session.modals.current else {
        panic!("dialog open");
    };
    assert_eq!(state.section, SettingsSection::Borders);
    let selected = |session: &WindowSession| {
        overlay_text(session)
            .into_iter()
            .find(|row| row.contains('\u{25B8}'))
            .unwrap_or_default()
    };
    for _ in 0..state.section.row_count(state) {
        if selected(&rig.session).contains("background") {
            break;
        }
        rig.session.route_stdin_bytes(&mut rig.conn, b"j");
    }
    let row = selected(&rig.session);
    assert!(row.contains("#102030"), "{row}");
    rig.session.route_stdin_bytes(&mut rig.conn, b"\r");
    for _ in 0..7 {
        rig.session.route_stdin_bytes(&mut rig.conn, b"\x7f");
    }
    rig.session.route_stdin_bytes(&mut rig.conn, b"\r");
    settle(&mut rig.session, &mut rig.conn);
    let written = std::fs::read_to_string(&rig.path).unwrap();
    assert!(written.contains("background-color = \"\""), "{written}");
    assert_eq!(rig.fill(), RtColor::Reset);
}

/// Without an answer from the host, clearing a configured background still
/// takes it back from the daemon.
#[test]
fn clearing_with_a_silent_host_returns_the_built_in_colors() {
    let mut rig = Rig::new("bg-silent");
    assert_eq!(
        rig.reload("background-color = \"#fafafa\"\n"),
        ["set-client-colors -f 000000 -b fafafa"]
    );
    assert_eq!(rig.reload(""), ["set-client-colors -f e5e5e5 -b 000000"]);
    assert_eq!(rig.fill(), RtColor::Reset);
}

/// The daemon keeps one pair for every client: a client with no theme
/// replaces the text colour a themed one left.
#[test]
fn a_plain_client_replaces_a_themed_clients_text_color() {
    let mut themed = Rig::new("bg-first");
    themed.reload("theme = \"gruvbox-light\"\n");
    let mut plain = Rig::new("bg-second");
    assert_eq!(
        plain.host((1, 2, 3)),
        ["set-client-colors -f e5e5e5 -b 010203"]
    );
    let (_rx, mut passthrough) = recording_conn("bg-passthrough");
    assert_eq!(
        passthrough.background_report((1, 2, 3)),
        "set-client-colors -f e5e5e5 -b 010203"
    );
}

#[test]
fn a_reconnect_reports_the_setting() {
    use std::io::{BufRead, BufReader, Write};
    let path = std::env::temp_dir().join(format!("par-mux-bg-re-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Listener as _;
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let mut lines = BufReader::new(stream).lines();
        let mut number = 0;
        while let Some(Ok(line)) = lines.next() {
            number += 1;
            let _ = tx.send(line);
            let _ =
                writer.write_all(format!("%begin 0 {number} 0\n%end 0 {number} 0\n").as_bytes());
        }
    });
    let mut rig = Rig::new("bg-reconnect");
    rig.reload("background-color = \"#102030\"\n");
    rig.session.modals.socket = Some(path);
    let mut sink = RecordingSink::default();
    rig.session
        .reconnect(&mut rig.conn, &mut sink, &mut || false);
    let told = std::iter::from_fn(|| rx.recv_timeout(std::time::Duration::from_secs(5)).ok())
        .find(|line| line.starts_with("set-client-colors"));
    assert_eq!(
        told.as_deref(),
        Some("set-client-colors -f ffffff -b 102030")
    );
}

/// Reconnect to a daemon that takes no connection: what it returns, and why
/// the view would end.
#[cfg(target_os = "linux")]
fn reconnect_to_a_busy_daemon(tag: &'static str, interrupt: bool) -> (bool, Option<EndReason>) {
    use crate::mux::ipc::full_backlog::{answered, listener};
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("s.sock");
    let _full = listener(&path);
    answered(move || {
        let mut rig = Rig::new(tag);
        rig.session.modals.socket = Some(path);
        rig.session.end_reason = Some(EndReason::ServerLost);
        let mut sink = RecordingSink::default();
        let back = rig
            .session
            .reconnect(&mut rig.conn, &mut sink, &mut || interrupt);
        (back, rig.session.end_reason)
    })
}

#[cfg(target_os = "linux")]
#[test]
fn a_reconnect_to_a_busy_daemon_ends_the_view_as_busy() {
    assert_eq!(
        reconnect_to_a_busy_daemon("bg-busy", false),
        (false, Some(EndReason::DaemonBusy))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn an_interrupted_reconnect_ends_the_view_as_a_detach() {
    assert_eq!(
        reconnect_to_a_busy_daemon("bg-busy-interrupt", true),
        (false, None)
    );
}
