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
    assert_eq!(rig.host((1, 2, 3)), ["set-client-colors -b 010203"]);
    assert_eq!(rig.paint("a", 1), vec![(RtColor::Indexed(7), c(1, 2, 3))]);
}

/// The host never answers, then answers late with another colour: the
/// setting holds. Clearing it goes back to what the host said meanwhile.
#[test]
fn background_color_outranks_the_host_until_cleared() {
    let mut rig = Rig::new("bg-set");
    assert_eq!(
        rig.reload("background-color = \"#102030\"\n"),
        ["set-client-colors -b 102030"]
    );
    assert_eq!(
        rig.paint("a", 1),
        vec![(RtColor::Indexed(7), c(0x10, 0x20, 0x30))]
    );
    assert_eq!(rig.host((1, 2, 3)), Vec::<String>::new());
    assert_eq!(
        rig.reload("background-color = \"#102030\"\n"),
        ["set-client-colors -b 102030"],
        "every reload reports the setting again"
    );
    assert_eq!(rig.fill(), c(0x10, 0x20, 0x30));
    // A background the program set itself is its own.
    assert_eq!(rig.paint("\x1b[48;2;9;9;9ma", 1)[0].1, c(9, 9, 9));
    assert_eq!(rig.reload(""), ["set-client-colors -b 010203"]);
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
