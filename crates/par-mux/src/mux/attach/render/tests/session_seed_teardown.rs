//! WindowSession suites: settings toggles and seeds with dying targets.

use super::*;

/// The settings dialog's `general` tab lists `session picker` (default
/// off) and its toggle writes `session-picker = true` into the file and
/// applies it to the session, for the next target-less attach to read.
#[test]
fn settings_row_toggles_the_session_picker() {
    let (_rx, mut conn, mut session) = command_menu_session("pickersettings");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t");
    // The general tab scrolls — reach the picker row before asserting.
    session.route_stdin_bytes(&mut conn, b"jjjjjjjjjjj");
    let rows = overlay_text(&session);
    assert!(
        rows.iter()
            .any(|r| r.contains("session picker") && r.contains("off")),
        "the row shows the default in force: {rows:#?}"
    );
    assert!(!session.session_picker);
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("session-picker = true"), "{written}");
    assert!(session.session_picker, "applied to the session");
}

/// The settings dialog's `general` tab lists `git status badge` (default
/// on) and its toggle writes `git-status = false` into the file and
/// applies it to the session (the badge's render and poll gate).
#[test]
fn settings_row_toggles_the_git_badge() {
    let (_rx, mut conn, mut session) = command_menu_session("gitbadgesettings");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[client]\n").unwrap();
    session.settings_path = Some(path.clone());
    session.enter_settings();
    session.route_stdin_bytes(&mut conn, b"\t\t");
    // The general tab now carries ten fixed rows (the tab-width rows
    // included) and the panel scrolls — reach the git row before
    // asserting on it.
    session.route_stdin_bytes(&mut conn, b"jjjjjjjjjjjjj");
    let rows = overlay_text(&session);
    assert!(
        rows.iter()
            .any(|r| r.contains("git status badge") && r.contains("on")),
        "the row shows the default in force: {rows:#?}"
    );
    assert!(session.git_status);
    session.route_stdin_bytes(&mut conn, b"\r");
    settle(&mut session, &mut conn);
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.contains("git-status = false"), "{written}");
    assert!(!session.git_status, "applied to the session");
}

/// The daemon side of a seed whose target `%1` (window `@0`) resolved
/// and whose workspace is then torn down, leaving workspace `+1` with
/// session `$1` and its window `@5` (pane `%7`): the cascade landing's
/// replies and `@5`'s size-report layout.
fn torn_down_seed_script() -> FakeScript {
    let mut script = FakeScript::default();
    let replies = &mut script.replies;
    replies.insert("pane-info -t %1".to_string(), "%1 @0 80x23".to_string());
    replies.insert(
        "list-workspaces".to_string(),
        "+1: other active".to_string(),
    );
    replies.insert("list-sessions -t +1".to_string(), "$1: other".to_string());
    replies.insert("list-sessions".to_string(), "$1: other".to_string());
    replies.insert("list-windows -t $1".to_string(), "@5 * main".to_string());
    replies.insert("list-panes -t @5".to_string(), "%7 0 *".to_string());
    script.notify.insert(
        "refresh-client -t %7 -C 80x23".to_string(),
        "%layout-change @5 0000,80x23,0,0,7 0000,80x23,0,0,7 *".to_string(),
    );
    script
}

/// Card 01a15b6f: the shown workspace dies between the seed's target
/// resolution and its size report. The daemon refuses the report (the
/// pane is gone), so no `%layout-change` comes — the seed used to read
/// that as a pre-layout daemon and exit 1. It lands on the survivor.
#[test]
fn seed_lands_on_the_survivor_when_the_target_dies_before_its_size_report() {
    let mut script = torn_down_seed_script();
    script
        .failing
        .insert("refresh-client -t %1 -C 80x23".to_string());
    script.failing.insert("list-panes -t @0".to_string());
    let (rx, mut conn) = fake_daemon("seed-gone-report", script);
    let mut session = WindowSession::new(80, 25);
    let shown = session
        .seed(&mut conn, Some("%1"), &mut RecordingSink::default())
        .expect("a vanished target lands instead of failing the attach");
    assert!(shown, "a survivor exists, so the view is shown");
    assert_eq!(session.window, "@5", "the view landed on the survivor");
    let panes: Vec<u32> = session.renderer.layout().iter().map(|r| r.pane).collect();
    assert_eq!(panes, vec![7], "the survivor's layout is installed");
    assert!(
        drained(&rx).contains(&"refresh-client -t %7 -C 80x23".to_string()),
        "the survivor got its own size report"
    );
}

/// The same race one step later: the size report and its layout went
/// through, then the status refresh finds no session owning `@0`. The
/// seed used to end with "the target's session is gone"; it lands.
#[test]
fn seed_lands_on_the_survivor_when_the_target_session_dies_mid_seed() {
    let mut script = torn_down_seed_script();
    script.notify.insert(
        "refresh-client -t %1 -C 80x23".to_string(),
        "%layout-change @0 0000,80x23,0,0,1 0000,80x23,0,0,1 *".to_string(),
    );
    let (_rx, mut conn) = fake_daemon("seed-gone-status", script);
    let mut session = WindowSession::new(80, 25);
    let shown = session
        .seed(&mut conn, Some("%1"), &mut RecordingSink::default())
        .expect("a vanished session lands instead of failing the attach");
    assert!(shown);
    assert_eq!(session.window, "@5");
    assert_eq!(session.status.session_id.as_deref(), Some("$1"));
}

/// The all-gone boundary: the target died mid-seed and the daemon lists
/// nothing to land on, so the seed reports an empty view (a clean end),
/// not an attach failure.
#[test]
fn seed_with_nothing_left_after_the_target_dies_ends_cleanly() {
    let mut script = FakeScript::default();
    script
        .replies
        .insert("pane-info -t %1".to_string(), "%1 @0 80x23".to_string());
    script
        .failing
        .insert("refresh-client -t %1 -C 80x23".to_string());
    script.failing.insert("list-panes -t @0".to_string());
    let (_rx, mut conn) = fake_daemon("seed-gone-all", script);
    let mut session = WindowSession::new(80, 25);
    let shown = session
        .seed(&mut conn, Some("%1"), &mut RecordingSink::default())
        .expect("nothing left is a clean end, not an error");
    assert!(!shown, "nothing to show");
}

/// A two-pane window `@1` (`%5` first in layout order, `%6` second and the
/// daemon's `*`-marked active pane) as a fresh attach sees it.
fn two_pane_seed_script() -> FakeScript {
    let layout = "0000,80x23,0,0{40x23,0,0,5,40x23,40,0,6}";
    let mut script = FakeScript::default();
    let replies = &mut script.replies;
    replies.insert("pane-info -t %5".to_string(), "%5 @1 40x23".to_string());
    replies.insert("pane-info -t %6".to_string(), "%6 @1 40x23".to_string());
    replies.insert("list-panes -t @1".to_string(), "%5 0 -\n%6 1 *".to_string());
    replies.insert("list-windows -t $1".to_string(), "@1 * main".to_string());
    replies.insert(
        "list-workspaces".to_string(),
        "+1: other active".to_string(),
    );
    replies.insert("list-sessions -t +1".to_string(), "$1: main".to_string());
    replies.insert("list-sessions".to_string(), "$1: main".to_string());
    for report in [
        "refresh-client -t %5 -C 80x23",
        "refresh-client -t %6 -C 80x23",
    ] {
        script.notify.insert(
            report.to_string(),
            format!("%layout-change @1 {layout} {layout} *"),
        );
    }
    script
}

/// A fresh attach with an explicit pane target starts with THAT pane
/// focused. The seed reported the target's size but never gave it to the
/// renderer, which fell back to the window's first pane in layout order:
/// the promote, kill, split and rename chords then acted on the wrong pane.
#[test]
fn a_fresh_seed_focuses_the_targeted_pane() {
    let (rx, mut conn) = fake_daemon("seed-focus-pane", two_pane_seed_script());
    let mut session = WindowSession::new(80, 25);
    let shown = session
        .seed(&mut conn, Some("%5"), &mut RecordingSink::default())
        .expect("seed");
    assert!(shown, "wire: {:?}", drained(&rx));
    assert_eq!(session.renderer.focused(), Some(5), "the targeted pane");
    let (_rx, mut conn) = fake_daemon("seed-focus-pane-second", two_pane_seed_script());
    let mut session = WindowSession::new(80, 25);
    session
        .seed(&mut conn, Some("%6"), &mut RecordingSink::default())
        .expect("seed");
    assert_eq!(
        session.renderer.focused(),
        Some(6),
        "the second pane in layout order, not the first"
    );
}

/// A fresh attach with a window or session target focuses the daemon's
/// `*`-marked active pane, the rule a re-seed already follows.
#[test]
fn a_fresh_seed_of_a_window_or_session_focuses_the_active_pane() {
    for target in ["@1", "$1"] {
        let mut script = two_pane_seed_script();
        script.failing.insert(format!("pane-info -t {target}"));
        if target == "@1" {
            // A window id is neither a pane nor a session.
            script.failing.insert("list-windows -t @1".to_string());
        }
        let (_rx, mut conn) = fake_daemon("seed-focus-active", script);
        let mut session = WindowSession::new(80, 25);
        session
            .seed(&mut conn, Some(target), &mut RecordingSink::default())
            .expect("seed");
        assert_eq!(
            session.renderer.focused(),
            Some(6),
            "{target}: the daemon's active pane"
        );
    }
}

/// A target that does not exist when the seed first asks stays an
/// attach error: only a landing that vanished after it resolved walks
/// to a survivor.
#[test]
fn seed_of_a_target_missing_at_resolution_is_still_an_error() {
    let mut script = torn_down_seed_script();
    for line in ["pane-info -t %1", "list-windows -t %1", "list-panes -t %1"] {
        script.failing.insert(line.to_string());
    }
    let (_rx, mut conn) = fake_daemon("seed-missing", script);
    let mut session = WindowSession::new(80, 25);
    let err = session
        .seed(&mut conn, Some("%1"), &mut RecordingSink::default())
        .expect_err("an unknown explicit target is an error");
    assert!(err.contains("no such target: %1"), "{err}");
}

/// A `pane-info` reply past the 10 s bound proves nothing about the
/// target's kind. The resolver used to fall through to the window probe,
/// which `list-panes -t %1` passes (it accepts pane targets), and adopt
/// `%1` as the window id; the seed then waited for a `%layout-change
/// %1` no daemon sends ("no %layout-change for %0" under host load).
#[test]
fn a_timed_out_pane_info_never_adopts_the_pane_as_a_window() {
    let mut script = FakeScript::default();
    script.delays.insert(
        "pane-info -t %1".to_string(),
        std::time::Duration::from_millis(10_500),
    );
    script.failing.insert("list-windows -t %1".to_string());
    script
        .replies
        .insert("list-panes -t %1".to_string(), "%1 0 *".to_string());
    let (_rx, mut conn) = fake_daemon("paneinfo-timeout", script);
    let err = resolve_window_and_pane(&mut conn, Some("%1"))
        .expect_err("a timed-out pane-info is not a window");
    assert!(err.contains("pane-info failed"), "{err}");
}

/// The window-name lookup both attach modes send: one `@N <name>` row per
/// window the daemon lists.
const WINDOW_NAMES: &str = "list-windows -F '#{window_id} #{window_name}'";

/// The scripted probes a window NAME runs through: pane-info and
/// `list-windows -t` refuse it (it is neither a pane nor a session), the
/// lookup answers, and `panes` lists the resolved window.
fn window_name_script(lookup: &str, panes: &str) -> FakeScript {
    let mut script = FakeScript::default();
    script.failing.insert("list-windows -t solo".to_string());
    script
        .replies
        .insert(WINDOW_NAMES.to_string(), lookup.to_string());
    script
        .replies
        .insert("list-panes -t solo".to_string(), panes.to_string());
    script
        .replies
        .insert("list-panes -t @5".to_string(), panes.to_string());
    script
}

/// `attach -t <window name>` in render mode resolves the name to the
/// window's ID — the token the seed matches `%layout-change` against. The
/// name used to ride through as the window token, so the seed waited for a
/// `%layout-change <name>` no daemon sends and every attach by window name
/// failed with "the daemon predates layout broadcast".
#[test]
fn a_window_name_target_resolves_to_the_windows_id() {
    let (rx, mut conn) = fake_daemon(
        "seed-window-name",
        window_name_script("@0 main\n@5 solo", "%7 0 *"),
    );
    let (window, pane) =
        resolve_window_and_pane(&mut conn, Some("solo")).expect("a window name resolves");
    assert_eq!(
        (window.as_str(), pane.as_str()),
        ("@5", "%7"),
        "the window token is the id, the pane its marked one"
    );
    let lines = drained(&rx);
    assert!(
        lines.contains(&"list-panes -t @5".to_string()),
        "the panes come from the resolved window: {lines:?}"
    );
}

/// A window name two windows hold refuses the attach naming both ids in
/// id order — never a silent pick, and never the layout-change text.
#[test]
fn a_window_name_two_windows_hold_is_refused_with_both() {
    let (rx, mut conn) = fake_daemon(
        "seed-window-twin",
        window_name_script("@3 solo\n@5 solo", "%7 0 *"),
    );
    let err =
        resolve_window_and_pane(&mut conn, Some("solo")).expect_err("two windows hold the name");
    assert_eq!(err, "ambiguous window target: solo (matching: @3, @5)");
    assert!(
        drained(&rx)
            .iter()
            .all(|line| !line.starts_with("list-panes")),
        "a refused name lists nothing"
    );
}

/// A name no window holds keeps the plain refusal, and a window ID never
/// needs the lookup.
#[test]
fn an_unknown_window_name_refuses_and_an_id_skips_the_lookup() {
    let mut script = window_name_script("@0 main", "%7 0 *");
    script.failing.insert("list-windows -t nope".to_string());
    script.failing.insert("list-panes -t nope".to_string());
    script.failing.insert("list-windows -t @5".to_string());
    let (rx, mut conn) = fake_daemon("seed-window-unknown", script);
    let err = resolve_window_and_pane(&mut conn, Some("nope")).expect_err("no such window");
    assert_eq!(err, "no such target: nope");
    drained(&rx);

    let (window, pane) =
        resolve_window_and_pane(&mut conn, Some("@5")).expect("a window id resolves");
    assert_eq!((window.as_str(), pane.as_str()), ("@5", "%7"));
    assert!(
        !drained(&rx).contains(&WINDOW_NAMES.to_string()),
        "an id target never asks for the name listing"
    );
}

/// A daemon taking one connection and answering from `script`'s replies,
/// refusals and notifications.
fn reconnect_daemon(
    tag: &str,
    script: FakeScript,
) -> (std::sync::mpsc::Receiver<String>, std::path::PathBuf) {
    let (asked, lines_asked) = std::sync::mpsc::channel();
    use std::io::{BufRead, Write};
    let path = std::env::temp_dir().join(format!("pr-{tag}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = crate::mux::bind_local_listener(&path).expect("bind");
    std::thread::spawn(move || {
        #[cfg(unix)]
        use interprocess::local_socket::traits::Listener as _;
        use interprocess::TryClone as _;
        let Ok(stream) = listener.accept() else {
            return;
        };
        let mut writer = stream.try_clone().expect("clone");
        let lines = std::io::BufReader::new(stream).lines();
        for (number, line) in (1u32..).zip(lines.map_while(Result::ok)) {
            let _ = asked.send(line.clone());
            if let Some(note) = script.notify.get(&line) {
                let _ = writer.write_all(format!("{note}\n").as_bytes());
            }
            let reply = script.replies.get(&line).cloned().unwrap_or_default();
            let ok = !script.failing.contains(&line);
            let block = crate::mux::emit_block(number, &reply, ok);
            if writer.write_all(block.as_bytes()).is_err() {
                return;
            }
        }
    });
    (lines_asked, path)
}

/// A view of window `@0` (session `$0`) that lost its connection.
fn evicted_view(tag: &str, script: FakeScript) -> (bool, WindowSession) {
    let (_rx, mut conn) = fake_daemon("seed-evicted", FakeScript::default());
    let mut session = WindowSession::new(80, 25);
    session.window = "@0".to_string();
    session.status.session_id = Some("$0".to_string());
    session.modals.socket = Some(reconnect_daemon(tag, script).1);
    session.end_reason = Some(EndReason::ServerLost);
    let back = session.reconnect(&mut conn, &mut RecordingSink::default(), &mut || false);
    (back, session)
}

#[test]
fn a_reconnect_after_the_window_closed_lands_on_a_survivor() {
    let mut script = torn_down_seed_script();
    // A window id is no pane and no session.
    for line in [
        "pane-info -t @0",
        "list-windows -t @0",
        "list-panes -t @0",
        "list-windows -t $0",
        "pane-info -t @5",
        "list-windows -t @5",
    ] {
        script.failing.insert(line.to_string());
    }
    let (back, session) = evicted_view("re-land", script);
    assert!(back, "{:?}", session.end_reason);
    assert_eq!(session.window, "@5");
    assert_eq!(session.end_reason, None);
}

#[test]
fn a_reconnect_with_nothing_left_ends_the_session() {
    let mut script = FakeScript::default();
    script.failing.insert("list-panes -t @0".to_string());
    script.failing.insert("list-windows -t $0".to_string());
    let (back, session) = evicted_view("re-none", script);
    assert!(!back);
    assert_eq!(session.end_reason, Some(EndReason::SessionEnded));
}

/// The `kill-window` lines a reconnect sends for a popup recorded as pane `%9`
/// of window `@7`, when the daemon answers `pane-info` and the name lookup so.
fn popup_kills(tag: &str, pane_info: &str, names: &str) -> Vec<String> {
    let mut script = torn_down_seed_script();
    let replies = &mut script.replies;
    replies.insert("pane-info -t %9".to_string(), pane_info.to_string());
    replies.insert(
        crate::mux::attach::targets::WINDOW_NAMES_QUERY.to_string(),
        names.to_string(),
    );
    let (asked, path) = reconnect_daemon(tag, script);
    let (_rx, mut conn) = fake_daemon("seed-popup", FakeScript::default());
    let mut session = WindowSession::new(80, 25);
    session.window = "@0".to_string();
    session.modals.socket = Some(path);
    let popup = crate::mux::popup::validate(&[crate::mux::popup::PopupEntry {
        key: "t".to_string(),
        command: "lazygit".to_string(),
        width: None,
        height: None,
        description: None,
    }])
    .expect("valid")
    .remove(0);
    session.modals.popup = Some(super::super::popup::OpenPopup {
        popup,
        window: Some("@7".to_string()),
        pane: Some(9),
        link: None,
        held: Vec::new(),
        held_full: false,
    });
    session.reconnect(&mut conn, &mut RecordingSink::default(), &mut || false);
    assert!(!session.modals.popup_active(), "the popup is closed");
    asked
        .try_iter()
        .filter(|line| line.starts_with("kill-window"))
        .collect()
}

#[test]
fn a_reconnect_kills_the_popup_window_that_is_still_its_own() {
    assert_eq!(
        popup_kills("re-pop", "%9 @7 46x9", "@0 n\n@7 popup"),
        ["kill-window -t @7"]
    );
}

/// A restarted daemon may have given the ids to something else.
#[test]
fn a_reconnect_leaves_a_window_that_is_not_the_popup_it_opened() {
    let none: [&str; 0] = [];
    assert_eq!(popup_kills("re-pop-name", "%9 @7 46x9", "@7 build"), none);
    assert_eq!(popup_kills("re-pop-pane", "%9 @3 46x9", "@7 popup"), none);
}
