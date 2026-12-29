//! WindowSession suites: custom themes (`[themes.<name>]`) — loading, the
//! settings dialog's editor, and what reaches the file and the daemon.

use super::*;
use crate::mux::attach::conn::AttachConn;
use crate::mux::attach::input::HostReport;
use crate::mux::theme::{palette, Palette};
use std::sync::mpsc::Receiver;

struct Rig {
    rx: Receiver<(String, String)>,
    conn: AttachConn,
    session: WindowSession,
    path: std::path::PathBuf,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(tag: &str, config: &str) -> Self {
        let (rx, conn) = recording_conn(tag);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let mut session = WindowSession::new(80, 25);
        session.settings_path = Some(path.clone());
        session
            .renderer
            .apply_layout(parse_layout(TWO_PANE_LAYOUT).expect("parses"));
        let mut rig = Self {
            rx,
            conn,
            session,
            path,
            _dir: dir,
        };
        rig.reload(config);
        rig
    }

    fn reload(&mut self, config: &str) -> Vec<String> {
        std::fs::write(&self.path, config).expect("config");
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

    fn keys(&mut self, bytes: &[u8]) {
        self.session.route_stdin_bytes(&mut self.conn, bytes);
        settle(&mut self.session, &mut self.conn);
    }

    fn selected(&self) -> String {
        overlay_text(&self.session)
            .into_iter()
            .find(|row| row.contains('\u{25B8}'))
            .unwrap_or_default()
    }

    /// Walk the selection from the top to the row labelled `label`.
    fn go(&mut self, label: &str) {
        self.keys(&[b'k'; 40]);
        for _ in 0..40 {
            if self
                .selected()
                .trim_start_matches([' ', '\u{25B8}'])
                .starts_with(label)
            {
                return;
            }
            self.keys(b"j");
        }
        panic!("no row {label:?}: {:?}", overlay_text(&self.session));
    }

    /// Open the dialog on its borders tab.
    fn borders_tab(&mut self) {
        self.session.enter_settings();
        self.keys(b"\t");
    }

    /// Type `text` over the prompt's seed and commit it.
    fn answer(&mut self, text: &str) {
        self.keys(b"\x03");
        self.keys(text.as_bytes());
        self.keys(b"\r");
    }

    /// Set the selected colour row through the picker's typed-hex entry.
    fn type_color(&mut self, label: &str, hex: &str) {
        self.go(label);
        self.keys(b"\r");
        self.keys(b"jjjjjjjjjjjj");
        self.keys(b"\r");
        self.answer(hex);
    }

    fn screen(&self) -> String {
        overlay_text(&self.session).join("\n")
    }

    fn file(&self) -> String {
        std::fs::read_to_string(&self.path).expect("config")
    }

    fn painted(&self) -> Option<Palette> {
        self.session.renderer.palette()
    }

    fn flash(&self) -> String {
        self.session
            .chrome
            .flash_text()
            .unwrap_or_default()
            .to_string()
    }
}

fn with(base: &str, edit: impl FnOnce(&mut Palette)) -> Option<Palette> {
    let mut colors = palette(base).expect("preset");
    edit(&mut colors);
    Some(colors)
}

const MINE: &str = "[themes.mine]\nbase = \"nord\"\naccent = \"#010203\"\nbg = \"#040506\"\n";

#[test]
fn a_custom_theme_works_in_all_three_keys_and_reloads_live() {
    let mut rig = Rig::new("th-load", "");
    let mine = with("nord", |p| {
        p.accent = (1, 2, 3);
        p.bg = (4, 5, 6);
    });
    let sent = rig.reload(&format!("[client]\ntheme = \"Mine\"\n{MINE}"));
    assert_eq!(rig.painted(), mine);
    assert_eq!(sent, ["set-client-colors -f eceff4 -b 040506"]);
    let auto = "[client]\ntheme = \"auto\"\ntheme-dark = \"mine\"\ntheme-light = \"day\"\n";
    let day = "[themes.day]\nbase = \"one-light\"\ntext = \"#111111\"\n";
    rig.reload(&format!("{auto}{MINE}{day}"));
    assert_eq!(rig.painted(), mine, "the dark host's pick");
    rig.session
        .observe_host_appearance(crate::mux::theme::Appearance::Light);
    assert_eq!(
        rig.painted(),
        with("one-light", |p| p.text = (0x11, 0x11, 0x11))
    );
    // No `base` reads catppuccin.
    rig.reload("[client]\ntheme = \"mine\"\n[themes.mine]\nred = \"#ff0000\"\n");
    assert_eq!(rig.painted(), with("catppuccin", |p| p.red = (255, 0, 0)));
    rig.reload("[client]\ntheme = \"mine\"\n");
    assert_eq!(rig.painted(), None, "a removed theme is gone");
    assert!(rig.flash().contains("mine"), "{}", rig.flash());
}

#[test]
fn a_bad_theme_entry_costs_only_itself() {
    let mut config = String::from(
        "[client]\ntheme = \"good\"\nprefix = \"C-a\"\n\
         [themes.good]\nbase = \"nord\"\n\
         [themes.Upper]\n\
         [themes.nord]\n\
         [themes.latte]\n\
         [themes.auto]\n\
         [themes.abcdefghijklmnopqrstuvwxyz]\n\
         [themes.\"e\\u001b[31m\"]\n\
         [themes.bad-color]\nbg = \"red\"\n\
         [themes.bad-base]\nbase = \"good\"\n\
         [themes.bad-key]\nbackground = \"#000000\"\n",
    );
    let rig = Rig::new("th-bad", &config);
    assert_eq!(rig.painted(), palette("nord"));
    assert_eq!(rig.session.chords.input_route.prefix, 0x01);
    let (_, ignored) = crate::mux::config::load_file_reporting(&rig.path)
        .expect("parses")
        .expect("present");
    for name in [
        "Upper",
        "nord",
        "latte",
        "auto",
        "abcdefghijklmnopqrstuvwxyz",
        "e\\u{1b}",
        "bad-color",
        "bad-base",
        "bad-key",
    ] {
        assert!(
            ignored.iter().any(|line| line.contains(name)),
            "{name}: {ignored:?}"
        );
    }
    assert_eq!(ignored.len(), 9, "{ignored:?}");
    assert!(
        ignored
            .iter()
            .all(|line| !line.chars().any(char::is_control)),
        "{ignored:?}"
    );
    for i in 0..40 {
        config.push_str(&format!("[themes.z{i:02}]\n"));
    }
    std::fs::write(&rig.path, config).unwrap();
    let (_, ignored) = crate::mux::config::load_file_reporting(&rig.path)
        .expect("parses")
        .expect("present");
    let over = ignored
        .iter()
        .filter(|line| line.contains("too many"))
        .count();
    assert_eq!(over, 41 - 32, "{ignored:?}");
}

/// Another client's edit of `[themes]` alone arrives as `%config-changed`.
#[test]
fn a_change_to_themes_alone_re_applies() {
    let config = format!("[client]\ntheme = \"mine\"\n{MINE}");
    let mut rig = Rig::new("th-broadcast", &config);
    std::fs::write(&rig.path, config.replace("#040506", "#070809")).unwrap();
    rig.session.on_config_changed();
    assert_eq!(rig.painted().map(|p| p.bg), Some((7, 8, 9)));
}

#[test]
fn the_theme_rows_cycle_through_custom_themes() {
    let mut rig = Rig::new("th-cycle", &format!("[client]\ntheme = \"vesper\"\n{MINE}"));
    rig.borders_tab();
    rig.go("theme");
    rig.keys(b"\r");
    assert!(rig.file().contains("theme = \"mine\""), "{}", rig.file());
    assert!(
        rig.selected().trim_end().ends_with("mine"),
        "{}",
        rig.screen()
    );
    rig.keys(b"\r");
    assert!(rig.file().contains("theme = \"default\""), "{}", rig.file());
}

/// A preview paints the panes and nothing else: no write, no report —
/// not even from the paths that report on their own — and leaving puts
/// the old look back.
#[test]
fn a_preview_is_never_written_or_reported_and_escape_restores_it() {
    let config = "# keep\n[client]\ntheme = \"nord\"\n";
    let mut rig = Rig::new("th-preview", config);
    rig.borders_tab();
    rig.go("new theme");
    rig.keys(b"\r");
    rig.answer("mine");
    assert_eq!(
        rig.painted(),
        palette("nord"),
        "a copy of the theme in force"
    );
    rig.type_color("bg", "#010101");
    assert_eq!(rig.painted().map(|p| p.bg), Some((1, 1, 1)));
    assert_eq!(
        rig.session.renderer.background(),
        Some(RtColor::Rgb(1, 1, 1))
    );
    // The picker previews as its selection moves, and Escape undoes it.
    rig.go("accent");
    rig.keys(b"\r");
    rig.keys(b"l");
    let hovered = rig.painted().map(|p| p.accent);
    assert_ne!(hovered, palette("nord").map(|p| p.accent));
    rig.keys(b"q");
    assert_eq!(
        rig.painted().map(|p| p.accent),
        palette("nord").map(|p| p.accent)
    );
    assert_eq!(rig.reports(), Vec::<String>::new());
    rig.session
        .on_host_report(&mut rig.conn, HostReport::Background((9, 9, 9)));
    rig.session.report_colors(&mut rig.conn, true);
    let sent = rig.reports();
    assert!(!sent.is_empty(), "the forced report");
    assert!(
        sent.iter()
            .all(|line| line.ends_with("-f eceff4 -b 2e3440")),
        "only the saved theme's colors: {sent:?}"
    );
    assert_eq!(
        rig.painted().map(|p| p.bg),
        Some((1, 1, 1)),
        "still previewing"
    );
    rig.keys(b"q");
    assert_eq!(rig.painted(), palette("nord"));
    assert_eq!(rig.reports(), Vec::<String>::new());
    assert_eq!(rig.file(), config);
    assert!(matches!(rig.session.modals.current, Modal::Settings(_)));
}

/// A reconnect or anything else that drops the dialog takes its preview.
#[test]
fn closing_the_dialog_from_outside_drops_the_preview() {
    let mut rig = Rig::new("th-dropped", "[client]\ntheme = \"nord\"\n");
    rig.borders_tab();
    rig.go("new theme");
    rig.keys(b"\r");
    rig.answer("mine");
    rig.type_color("bg", "#010101");
    rig.session.leave_settings();
    assert_eq!(rig.painted(), palette("nord"));
}

#[test]
fn saving_a_new_theme_keeps_the_file_and_takes_it_into_use() {
    let config = "# head\n[client]\n# why nord\ntheme = \"nord\" # inline\nfuture-key = 1\n\n\
                  [other]\nx = 1\n";
    let mut rig = Rig::new("th-new", config);
    rig.borders_tab();
    rig.go("new theme");
    rig.keys(b"\r");
    rig.answer("mine");
    rig.type_color("bg", "#010101");
    rig.go("save");
    rig.keys(b"\r");
    let file = rig.file();
    for kept in [
        "# head",
        "# why nord",
        "# inline",
        "future-key = 1",
        "[other]\nx = 1",
    ] {
        assert!(file.contains(kept), "{kept}: {file}");
    }
    assert!(file.contains("theme = \"mine\" # inline"), "{file}");
    assert!(
        file.contains("[themes.mine]\nbase = \"nord\"\nbg = \"#010101\""),
        "{file}"
    );
    assert!(!file.contains("[themes]\n"), "{file}");
    assert_eq!(rig.painted(), with("nord", |p| p.bg = (1, 1, 1)));
    assert!(matches!(rig.session.modals.current, Modal::Settings(_)));
    assert!(rig.flash().contains("saved"), "{}", rig.flash());
}

/// Presets cannot be edited: the edit row asks for a name and copies.
#[test]
fn editing_a_preset_makes_a_copy_and_auto_saves_into_the_slot_in_use() {
    let mut rig = Rig::new(
        "th-preset",
        "[client]\ntheme = \"auto\"\ntheme-dark = \"dracula\"\n",
    );
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.answer("night");
    rig.type_color("accent", "#020202");
    rig.go("save");
    rig.keys(b"\r");
    let file = rig.file();
    assert!(file.contains("theme = \"auto\""), "{file}");
    assert!(file.contains("theme-dark = \"night\""), "{file}");
    assert!(file.contains("base = \"dracula\""), "{file}");
    assert_eq!(palette("dracula").map(|p| p.accent), Some((189, 147, 249)));
}

const COMMENTED: &str = "# head\n[client]\ntheme = \"My_Theme\" # one\ntheme-dark = \"my-theme\"\n\
    theme-light = \"my-theme\"\n\n# about my theme\n[themes.my-theme] # header\nbase = \"nord\"\n\
    # the accent\naccent = \"#010203\" # blue-ish\ntext = \"#0a0b0c\"\n\n[daemon]\nexit-empty = false\n";

#[test]
fn editing_a_custom_theme_changes_only_the_edited_color() {
    let mut rig = Rig::new("th-edit", COMMENTED);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.type_color("accent", "#030303");
    rig.go("save");
    rig.keys(b"\r");
    assert_eq!(rig.file(), COMMENTED.replace("#010203", "#030303"));
    assert_eq!(rig.painted().map(|p| p.accent), Some((3, 3, 3)));
}

#[test]
fn rename_updates_every_key_that_names_the_theme() {
    let mut rig = Rig::new("th-rename", COMMENTED);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.go("rename");
    rig.keys(b"\r");
    rig.answer("dusk");
    assert_eq!(rig.file(), COMMENTED, "nothing is written before save");
    rig.go("save");
    rig.keys(b"\r");
    let want = COMMENTED
        .replace("\"My_Theme\"", "\"dusk\"")
        .replace("\"my-theme\"", "\"dusk\"")
        .replace("[themes.my-theme]", "[themes.dusk]");
    assert_eq!(rig.file(), want);
    assert_eq!(rig.painted().map(|p| p.accent), Some((1, 2, 3)));
}

#[test]
fn delete_asks_first_then_falls_back_to_the_base() {
    let config = "# file head\n\n# about mine\n[themes.mine]\nbase = \"gruvbox\"\n\
                  bg = \"#010101\"\n\n[client]\ntheme = \"mine\" # pick\n";
    let mut rig = Rig::new("th-delete", config);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.go("delete");
    rig.keys(b"\r");
    assert!(rig.screen().contains("delete mine?"), "{}", rig.screen());
    rig.keys(b"n");
    assert_eq!(rig.file(), config);
    rig.go("delete");
    rig.keys(b"\r");
    rig.keys(b"\r");
    assert_eq!(rig.file(), config, "enter does not confirm");
    rig.go("delete");
    rig.keys(b"\r");
    rig.keys(b"y");
    let file = rig.file();
    assert!(!file.contains("themes"), "{file}");
    assert!(file.contains("# file head"), "{file}");
    assert!(file.contains("theme = \"gruvbox\" # pick"), "{file}");
    assert_eq!(rig.painted(), palette("gruvbox"));
    let sent = rig.reports();
    assert_eq!(
        sent.last().map(String::as_str),
        Some("set-client-colors -f ebdbb2 -b 282828"),
        "{sent:?}"
    );
}

#[test]
fn a_failed_save_shows_the_error_and_keeps_the_edit() {
    let mut rig = Rig::new("th-fail", "[client]\ntheme = \"nord\"\n");
    rig.borders_tab();
    rig.go("new theme");
    rig.keys(b"\r");
    rig.answer("mine");
    rig.type_color("bg", "#010101");
    let broken = "[client\nbroken";
    std::fs::write(&rig.path, broken).unwrap();
    rig.go("save");
    rig.keys(b"\r");
    assert_eq!(rig.file(), broken);
    assert!(rig.flash().contains("not saved"), "{}", rig.flash());
    assert!(rig.screen().contains("theme editor"), "{}", rig.screen());
    rig.go("bg");
    assert!(rig.screen().contains("#010101"), "{}", rig.screen());
    assert_eq!(rig.painted().map(|p| p.bg), Some((1, 1, 1)));
}

#[test]
fn a_typed_name_is_checked_before_anything_is_written() {
    let config = format!("[client]\ntheme = \"nord\"\n{MINE}[themes.broken]\nbg = 1\n");
    let mut rig = Rig::new("th-names", &config);
    rig.borders_tab();
    rig.go("new theme");
    rig.keys(b"\r");
    for bad in [
        "Upper",
        "nord",
        "auto",
        "a b",
        "mine",
        "abcdefghijklmnopqrstuvwxyz",
    ] {
        rig.answer(bad);
        assert!(
            matches!(rig.session.modals.current, Modal::Prompt(_)),
            "{bad} accepted: {}",
            rig.screen()
        );
    }
    // A name the loader skipped is still taken: saving over it would
    // destroy the user's entry.
    rig.answer("broken");
    assert!(matches!(rig.session.modals.current, Modal::Prompt(_)));
    assert_eq!(rig.file(), config);
}

/// Editing the theme in use keeps it in use, inline tables are written in
/// place, and `base` picked in the picker leaves the colour to the base.
#[test]
fn an_inline_theme_is_edited_in_place_and_base_clears_a_color() {
    let config = "[themes]\nmine = { base = \"nord\", accent = \"#010203\" } # k\n\
                  [client]\ntheme = \"mine\"\n";
    let mut rig = Rig::new("th-inline", config);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.go("accent");
    rig.keys(b"\r");
    // The picker opens on `custom…`; four rows up is `base`.
    rig.keys(b"kkkkkkhhh\r");
    assert_eq!(rig.painted(), palette("nord"));
    rig.go("save");
    rig.keys(b"\r");
    assert!(
        rig.file()
            .starts_with("[themes]\nmine = { base = \"nord\" } # k\n"),
        "{}",
        rig.file()
    );
}

#[test]
fn a_failed_delete_is_not_reported_as_done() {
    let mut rig = Rig::new(
        "th-nodelete",
        &format!("[client]\ntheme = \"mine\"\n{MINE}"),
    );
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    let broken = "[client\nbroken";
    std::fs::write(&rig.path, broken).unwrap();
    rig.go("delete");
    rig.keys(b"\r");
    rig.keys(b"y");
    assert_eq!(rig.file(), broken);
    assert!(rig.flash().contains("not deleted"), "{}", rig.flash());
    assert!(rig.screen().contains("theme editor"), "{}", rig.screen());
}

#[test]
fn delete_keeps_the_file_header_of_a_crlf_file() {
    let config = "# file head\r\n\r\n[themes.mine]\r\nbase = \"nord\"\r\n\r\n\
                  [client]\r\ntheme = \"mine\"\r\n";
    let mut rig = Rig::new("th-crlf", config);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.go("delete");
    rig.keys(b"\r");
    rig.keys(b"y");
    assert!(rig.file().contains("# file head"), "{:?}", rig.file());
    assert!(!rig.file().contains("themes"), "{:?}", rig.file());
}

#[test]
fn renaming_an_inline_theme_keeps_its_comments_and_place() {
    let config = "[themes]\n# about mine\nmine = { base = \"nord\" } # k\n\
                  other = { base = \"nord\" }\n[client]\ntheme = \"mine\"\n";
    let mut rig = Rig::new("th-rename-inline", config);
    rig.borders_tab();
    rig.go("edit theme");
    rig.keys(b"\r");
    rig.go("rename");
    rig.keys(b"\r");
    rig.answer("dusk");
    rig.go("save");
    rig.keys(b"\r");
    let want = config
        .replace("mine = {", "dusk = {")
        .replace("theme = \"mine\"", "theme = \"dusk\"");
    assert_eq!(rig.file(), want);
}

#[test]
fn an_unknown_theme_with_control_characters_stays_off_the_screen() {
    let mut rig = Rig::new("th-ctrl", "[client]\ntheme = \"a\\u001b[31mb\"\n");
    assert!(
        !rig.flash().chars().any(char::is_control),
        "{:?}",
        rig.flash()
    );
    rig.borders_tab();
    rig.go("theme");
    assert!(
        !rig.screen().replace('\n', "").chars().any(char::is_control),
        "{:?}",
        rig.screen()
    );
}

/// r2-attach-09: a save writes only the colours the editor changed, so
/// one added to the file meanwhile survives, also through a rename.
#[test]
fn a_save_keeps_colours_added_while_the_editor_was_open() {
    for rename in [false, true] {
        let mut rig = Rig::new(
            "themeforeign",
            &format!("[client]\ntheme = \"mine\"\n\n{MINE}"),
        );
        rig.borders_tab();
        rig.go("edit theme");
        rig.keys(b"\r");
        rig.type_color("green", "#111213");
        rig.go("bg");
        rig.keys(b"\r");
        rig.keys(&[b'k'; 40]);
        rig.keys(b"\r");
        if rename {
            rig.go("rename");
            rig.keys(b"\r");
            rig.answer("other");
        }
        std::fs::write(&rig.path, format!("{}yellow = \"#212223\"\n", rig.file())).unwrap();
        rig.go("save");
        rig.keys(b"\r");
        let file = rig.file();
        assert!(file.contains("green = \"#111213\""), "{file}");
        assert!(file.contains("yellow = \"#212223\""), "{file}");
        assert!(file.contains("accent = \"#010203\""), "{file}");
    }
}
