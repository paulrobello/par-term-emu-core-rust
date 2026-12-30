//! Passthrough window/session/workspace switching and paste handling.

use super::*;

/// The wire lines a passthrough action sent that select or land
/// (the status re-query burst filtered out), in order.
fn switch_lines(rx: &std::sync::mpsc::Receiver<String>) -> Vec<String> {
    rx.try_iter()
        .filter(|l| {
            l.starts_with("select-")
                || l.starts_with("switch-client")
                || l.starts_with("list-panes -t")
                || l.starts_with("list-windows -t")
                || l.starts_with("list-sessions -t")
        })
        .collect()
}

/// Passthrough prefix n / p: the neighbor window (wrapping) is
/// landed on (`switch-client`, ARC-124) and the pump attaches its `*`-marked pane; an unlisted
/// shown window moves nowhere.
#[test]
fn passthrough_window_switch_wraps_and_attaches_the_marked_pane() {
    let (rx, mut session) = scripted_passthrough(
        "pt-win",
        &[
            ("list-sessions", "$0: work"),
            ("list-windows -t $0", "@0 * a\n@1 - b\n@2 - c"),
            ("list-panes -t @2", "%4 0 -\n%5 1 *"),
            ("pane-info -t %5", "%5 @2 80x24"),
        ],
    );
    assert!(!session.route_bytes(&[0x02, b'p']));
    assert_eq!(
        switch_lines(&rx)[..4].to_vec(),
        vec![
            "list-windows -t $0",
            "switch-client -t @2",
            "list-panes -t @2",
            "select-pane -t %5"
        ],
        "p from the first window wraps to the last"
    );
    assert_eq!(session.window, "@2");
    assert_eq!(session.pane, "%5", "the pump follows the marked pane");

    assert_eq!(session.session_id.as_deref(), Some("$0"));
    session.window = "@9".to_string();
    assert!(!session.route_bytes(&[0x02, b'n']));
    assert_eq!(switch_lines(&rx), vec!["list-windows -t $0".to_string()]);
    assert_eq!(session.pane, "%5", "an unlisted window moves nowhere");
}

/// Passthrough prefix ( / ): the neighbor session in roster order
/// (wrapping), its `*` window, that window's marked pane. The current
/// session counts only while it owns the shown window (the
/// `list-windows -t <current>` probe, ARC-139 — the render mode's rule);
/// a stale or unknown current falls back to the roster head.
#[test]
fn passthrough_session_switch_lands_on_the_neighbors_active_pane() {
    let (rx, mut session) = scripted_passthrough(
        "pt-sess",
        &[
            ("list-sessions", "$0: work\n$1: lab"),
            ("list-windows -t $0", "@0 * a"),
            ("list-windows -t $1", "@3 - x\n@4 * y"),
            ("list-panes -t @4", "%8 0 *"),
        ],
    );
    assert!(!session.route_bytes(&[0x02, b'(']));
    let lines = switch_lines(&rx);
    assert_eq!(
        lines[..4].to_vec(),
        vec![
            "list-windows -t $0",
            "list-windows -t $1",
            "switch-client -t @4",
            "list-panes -t @4"
        ],
        "( from the head wraps to $1: {lines:?}"
    );
    assert_eq!(session.session_id.as_deref(), Some("$1"));
    assert_eq!(session.window, "@4");
    assert_eq!(session.pane, "%8");

    // A stale current ($7 owns nothing): the head ($0) is the base, so
    // ( wraps to $1 again rather than freezing the view.
    session.session_id = Some("$7".to_string());
    assert!(!session.route_bytes(&[0x02, b'(']));
    let lines = switch_lines(&rx);
    assert_eq!(
        lines[..3].to_vec(),
        vec![
            "list-windows -t $7",
            "list-windows -t $1",
            "switch-client -t @4"
        ],
        "a stale current falls back to the head: {lines:?}"
    );
    assert_eq!(session.session_id.as_deref(), Some("$1"));
}

/// ARC-124: a landing the daemon refuses (`switch-client` AND the
/// `select-window` fallback both error) leaves the pump's window,
/// session, and pane put — the session switch used to discard the
/// select reply and move local state anyway.
#[test]
fn passthrough_refused_landing_leaves_local_state_put() {
    let (rx, mut session) = scripted_passthrough(
        "pt-refused",
        &[
            ("list-sessions", "$0: work\n$1: lab"),
            ("list-windows -t $0", "@0 * a"),
            ("list-windows -t $1", "@4 * y"),
            ("switch-client -t @4", "!err"),
            ("select-window -t @4", "!err"),
        ],
    );
    assert!(!session.route_bytes(&[0x02, b')']));
    let lines = switch_lines(&rx);
    assert_eq!(
        lines,
        vec![
            "list-windows -t $0",
            "list-windows -t $1",
            "switch-client -t @4",
            "select-window -t @4"
        ],
        "both landings tried, nothing after: {lines:?}"
    );
    assert_eq!(session.session_id.as_deref(), Some("$0"));
    assert_eq!(session.window, "@0");
    assert_eq!(session.pane, "%0");
}

/// Passthrough prefix o: the next pane of the window (wrapping) by
/// the daemon's list; a single-pane window does nothing.
#[test]
fn passthrough_cycle_moves_to_the_next_listed_pane() {
    let (rx, mut session) =
        scripted_passthrough("pt-cycle", &[("list-panes -t @0", "%0 0 *\n%1 1 -")]);
    assert!(!session.route_bytes(&[0x02, b'o']));
    assert_eq!(
        switch_lines(&rx)[..2].to_vec(),
        vec!["list-panes -t @0", "select-pane -t %1"]
    );
    assert_eq!(session.pane, "%1");
    assert!(!session.route_bytes(&[0x02, b'o']));
    assert_eq!(switch_lines(&rx)[1], "select-pane -t %0", "wraps");

    let (rx, mut session) = scripted_passthrough("pt-cycle1", &[("list-panes -t @0", "%0 0 *")]);
    assert!(!session.route_bytes(&[0x02, b'o']));
    assert_eq!(switch_lines(&rx), vec!["list-panes -t @0".to_string()]);
    assert_eq!(session.pane, "%0");
}

/// Passthrough prefix W: the next workspace is selected and the pump
/// lands in its first session's active window's marked pane; a
/// workspace with no sessions only moves the selection.
#[test]
fn passthrough_workspace_switch_lands_in_the_next_workspace() {
    let (rx, mut session) = scripted_passthrough(
        "pt-ws",
        &[
            ("list-workspaces", "+0: main active\n+1: lab"),
            ("list-sessions -t +1", "+1: lab: $2: build"),
            ("list-sessions", "+1: lab: $2: build"),
            ("switch-client", "$2"),
            ("list-windows -t $2", "@6 * logs"),
            ("list-panes -t @6", "%9 0 *"),
        ],
    );
    assert!(!session.route_bytes(&[0x02, b'W']));
    assert_eq!(
        switch_lines(&rx)[..6].to_vec(),
        vec![
            "select-workspace -t +1",
            "list-sessions -t +1",
            "switch-client",
            "list-windows -t $2",
            "switch-client -t @6",
            "list-panes -t @6"
        ]
    );
    assert_eq!(session.session_id.as_deref(), Some("$2"));
    assert_eq!(session.window, "@6");
    assert_eq!(session.pane, "%9");

    let (rx, mut session) = scripted_passthrough(
        "pt-ws-empty",
        &[("list-workspaces", "+0: main active\n+1: lab")],
    );
    assert!(!session.route_bytes(&[0x02, 0x17]));
    let lines = switch_lines(&rx);
    assert_eq!(
        lines[..2].to_vec(),
        vec!["select-workspace -t +1", "list-sessions -t +1"],
        "C-w from +0 wraps to +1: {lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("select-window")),
        "an empty workspace lands nowhere: {lines:?}"
    );
    assert_eq!(session.pane, "%0");
}

/// ARC-139 decision 3 (card 01a11bd1): a workspace landing goes to the
/// session `select-workspace` resumed (the bare `switch-client` query),
/// not the first listed one — the render mode's rule, now shared.
#[test]
fn passthrough_workspace_switch_lands_on_the_resumed_session() {
    let (rx, mut session) = scripted_passthrough(
        "pt-ws-resumed",
        &[
            ("list-workspaces", "+0: main active\n+1: lab"),
            (
                "list-sessions -t +1",
                "+1: lab: $2: build\n+1: lab: $3: deploy",
            ),
            ("list-sessions", "+1: lab: $3: deploy"),
            ("switch-client", "$3"),
            ("list-windows -t $3", "@7 * shell"),
            ("list-panes -t @7", "%11 0 *"),
        ],
    );
    assert!(!session.route_bytes(&[0x02, b'W']));
    let lines = switch_lines(&rx);
    assert!(
        lines.contains(&"list-windows -t $3".to_string())
            && !lines.contains(&"list-windows -t $2".to_string()),
        "the resumed session, not the first listed: {lines:?}"
    );
    assert_eq!(session.session_id.as_deref(), Some("$3"));
    assert_eq!(session.window, "@7");
    assert_eq!(session.pane, "%11");
}

/// ARC-139: the shared switch resolvers — window and session cycles
/// wrap both ways, an unlisted shown window or an empty roster resolves
/// to nothing, and a stale current session falls back to the head.
#[test]
fn passthrough_switch_resolvers_wrap_and_fall_back() {
    let (_rx, mut session) = scripted_passthrough(
        "pt-resolvers",
        &[
            ("list-windows -t $0", "@0 * a\n@1 - b\n@2 - c"),
            ("list-sessions", "$0: work\n$1: lab\n$2: ops"),
            ("list-windows -t $1", "@4 * y"),
            ("list-windows -t $2", "@8 * z"),
        ],
    );
    let conn = &mut session.conn;
    let window = |w: &str| Landing {
        window: w.to_string(),
        session: None,
    };
    assert_eq!(
        window_switch_target(conn, "$0", "@0", true).unwrap(),
        Some(window("@1"))
    );
    assert_eq!(
        window_switch_target(conn, "$0", "@0", false).unwrap(),
        Some(window("@2"))
    );
    assert_eq!(
        window_switch_target(conn, "$0", "@2", true).unwrap(),
        Some(window("@0"))
    );
    assert_eq!(
        window_switch_target(conn, "$0", "@9", true).unwrap(),
        None,
        "unlisted"
    );
    assert_eq!(
        window_switch_target(conn, "$5", "@0", true).unwrap(),
        None,
        "no windows"
    );

    let landed = |w: &str, s: &str| Landing {
        window: w.to_string(),
        session: Some(s.to_string()),
    };
    assert_eq!(
        session_switch_target(conn, Some("$0"), "@0", true).unwrap(),
        Some(landed("@4", "$1"))
    );
    assert_eq!(
        session_switch_target(conn, Some("$0"), "@0", false).unwrap(),
        Some(landed("@8", "$2")),
        "wraps backward"
    );
    assert_eq!(
        session_switch_target(conn, Some("$1"), "@0", true).unwrap(),
        Some(landed("@4", "$1")),
        "$1 does not own @0: stale, so the head ($0) is the base"
    );
    assert_eq!(
        session_switch_target(conn, None, "@0", true).unwrap(),
        Some(landed("@4", "$1")),
        "no current: the head is the base"
    );

    let (_rx, mut empty) = scripted_passthrough("pt-resolvers-empty", &[]);
    assert_eq!(
        session_switch_target(&mut empty.conn, Some("$0"), "@0", true).unwrap(),
        None,
        "empty roster"
    );
    assert_eq!(
        workspace_session(&mut empty.conn, "+1").unwrap(),
        WorkspaceLanding::Empty
    );
}

/// The prefix chord is visible in passthrough too: the status line
/// says `prefix` while the second key is pending (tmux's status-line
/// prefix indication) and drops the cue once the chord completes.
#[test]
fn passthrough_prefix_arms_the_status_row_cue() {
    let (_rx, mut session) = management_session("prefix-cue");
    assert!(!session.route_bytes(&[0x02]));
    assert!(session.prefix_pending, "the chord is armed");
    assert!(
        session.status_line().contains(" prefix |"),
        "the armed prefix leads the line: {}",
        session.status_line()
    );
    assert!(!session.route_bytes(b"Q"));
    assert!(
        !session.prefix_pending,
        "the unbound key consumed the chord"
    );
    assert!(
        !session.status_line().contains("prefix"),
        "the completed chord clears the cue"
    );
}

/// SEC-208 (d): passthrough tracks bracketed paste over the raw stream —
/// a paste split across two bursts forwards whole (markers included, the
/// pane's own framing) and its embedded prefix + `x` never kills a pane.
#[test]
fn passthrough_paste_body_skips_the_prefix_scan() {
    let (rx, mut session) = management_session("paste-pt");
    assert!(!session.route_bytes(b"\x1b[200~ab"));
    assert!(!session.route_bytes(b"\x02xcd\x1b[201~"));
    assert!(
        !session.prefix_pending,
        "a pasted prefix byte never arms the prefix"
    );
    // After the paste closes, the prefix routes again.
    assert!(
        session.route_bytes(&[0x02, b'd']),
        "prefix d detaches after the paste"
    );
    // `send_checked` returns after the reply, and the fake records each
    // line before replying, so every line is already queued.
    let lines: Vec<String> = rx.try_iter().map(|(_, line)| line).collect();
    assert!(
        !lines.iter().any(|l| l.starts_with("kill-pane")),
        "the pasted chord did not fire: {lines:?}"
    );
    let sends: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert_eq!(
        sends,
        vec![
            "send-keys -t %0 -H 1b 5b 32 30 30 7e 61 62",
            "send-keys -t %0 -H 02 78 63 64 1b 5b 32 30 31 7e",
        ],
        "{lines:?}"
    );
}

/// IME / CJK input after the prefix (passthrough): a non-ASCII chord
/// key is swallowed whole, even split across bursts, so no torn UTF-8
/// tail reaches the pane; a fullwidth form (an IME in fullwidth mode)
/// folds to its ASCII chord; CJK typed without the prefix forwards
/// verbatim.
#[test]
fn passthrough_non_ascii_chord_key_is_swallowed_whole_or_folded() {
    let (rx, mut session) = management_session("cjk-prefix-pt");
    let kanji = "中".as_bytes();
    assert!(!session.route_bytes(&[0x02, kanji[0]]));
    assert!(!session.route_bytes(&kanji[1..]));
    assert!(!session.prefix_pending, "the character ends the chord");
    let shown = session.flash.as_ref().map(|f| f.text.clone());
    assert!(
        shown.as_deref().is_some_and(|f| f.contains("ASCII")),
        "the hint names the fix: {shown:?}"
    );
    // A second hint late in the first one's life gets its own lifetime,
    // and still clears.
    for _ in 0..super::super::Flash::POLLS {
        session.age_flash();
    }
    assert!(!session.route_bytes(&[0x02]));
    assert!(!session.route_bytes("中".as_bytes()));
    for _ in 0..super::super::Flash::POLLS {
        session.age_flash();
    }
    assert!(session.flash.is_some(), "the second hint is still up");
    session.age_flash();
    assert!(session.flash.is_none(), "and then clears");
    assert!(!session.route_bytes("日本".as_bytes()));
    // Fullwidth ｄ (U+FF44) after the prefix is prefix d: detach.
    let mut chord = vec![0x02];
    chord.extend_from_slice("ｄ".as_bytes());
    assert!(session.route_bytes(&chord), "fullwidth d detaches");
    let lines: Vec<String> = rx.try_iter().map(|(_, line)| line).collect();
    let sends: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("send-keys"))
        .collect();
    assert_eq!(
        sends,
        vec!["send-keys -t %0 -H e6 97 a5 e6 9c ac"],
        "only the unprefixed CJK reached the pane: {lines:?}"
    );
}

/// The passthrough status row fills its width in CELLS: a CJK session
/// name (two columns per glyph) is truncated and padded so the row
/// never wraps past the host's last column.
#[test]
fn passthrough_status_row_fits_cjk_names_by_display_width() {
    let (_rx, mut session) = management_session("cjk-status-pt");
    session.session_name = "日本語のセッション".repeat(8);
    let bytes = session.status_draw_bytes(24, 40);
    let text = String::from_utf8(bytes).expect("utf-8");
    let row = text
        .split("\x1b[7m")
        .nth(1)
        .and_then(|rest| rest.split("\x1b[0m").next())
        .expect("the reverse-video row");
    assert_eq!(
        crate::mux::attach::text_input::display_width(row),
        39,
        "{row:?}"
    );
}

/// SEC-208 (d'): a marker split across bursts still flips the paste
/// state (the five-byte carry), and the carry stays bounded.
#[test]
fn passthrough_paste_markers_split_across_bursts_are_recognized() {
    let mut tracker = PasteTracker::default();
    for &b in b"\x1b[20" {
        tracker.observe(b);
    }
    assert!(!tracker.in_paste);
    for &b in b"0~" {
        tracker.observe(b);
    }
    assert!(tracker.in_paste, "split opener recognized");
    for &b in b"body\x1b[2" {
        tracker.observe(b);
    }
    assert!(tracker.in_paste);
    for &b in b"01~" {
        tracker.observe(b);
    }
    assert!(!tracker.in_paste, "split terminator recognized");
    assert!(
        tracker.carry.len() < PASTE_START.len(),
        "the carry stays bounded"
    );
}

/// SEC-209 defence in depth: an OSC 0/2 pane title (pane output, not
/// sanitized at the daemon) and names carrying controls never reach the
/// host through the passthrough status row.
#[test]
fn status_line_strips_control_characters() {
    let (_rx, mut session) = management_session("status-strip");
    session.session_name = "wo\x1b[2Jrk".to_string();
    session.workspaces = vec![("+0".to_string(), "ma\x07in".to_string())];
    session.active_workspace = Some("+0".to_string());
    session.pane_title = "t\x1b]52;c;aGk=\x07\u{9b}x".to_string();
    let line = session.status_line();
    assert!(!line.chars().any(char::is_control), "{line:?}");
    assert!(
        line.contains("[main]") && line.contains("wo[2Jrk") && line.contains("t]52;c;aGk=x"),
        "{line:?}"
    );
}

fn output(pane: &str, data: &[u8]) -> TmuxNotification {
    TmuxNotification::Output {
        pane_id: pane.to_string(),
        data: data.to_vec(),
        generation: None,
    }
}

fn host_bytes() -> String {
    String::from_utf8_lossy(&HOST_BYTES.take()).into_owned()
}

/// A switch takes back the reporting the pane being left asked for, and sets
/// what the pane being shown asked for, whether it asked while shown or
/// hidden.
#[test]
fn a_pane_switch_moves_the_hosts_reporting_with_the_pane() {
    let (_rx, mut session) = scripted_passthrough("pt-report", &[]);
    let mut dirty = StatusDirty(false);
    session.handle_event(
        &output("%0", b"\x1b[?2048h\x1b[?2031h\x1b[>4;1m\x1b[>1u"),
        &mut dirty,
    );
    let _ = host_bytes();

    session.switch_to_pane("%1");
    let left = host_bytes();
    let replay = left.find("\x1b[2J").expect("a replay");
    for off in ["\x1b[<99u", "\x1b[>4m", "\x1b[?2048l", "\x1b[?2031l"] {
        assert!(
            left.find(off).is_some_and(|at| at < replay),
            "{off:?} precedes the replay: {left:?}"
        );
    }
    for on in ["\x1b[?2048h", "\x1b[?2031h", "\x1b[>4;1m", "\x1b[>1u"] {
        assert!(!left.contains(on), "{on:?} is not %1's: {left:?}");
    }

    // %0 turns pixel mouse reports on while hidden, split across two chunks.
    session.handle_event(&output("%0", b"\x1b[?10"), &mut dirty);
    session.handle_event(&output("%0", b"16h"), &mut dirty);
    let _ = host_bytes();

    session.switch_to_pane("%0");
    let back = host_bytes();
    let replay = back.find("\x1b[2J").expect("a replay");
    for on in [
        "\x1b[?2048h",
        "\x1b[?2031h",
        "\x1b[?1016h",
        "\x1b[>4;1m",
        "\x1b[>1u",
    ] {
        assert!(
            back.rfind(on).is_some_and(|at| at > replay),
            "{on:?} follows the replay: {back:?}"
        );
    }
    assert_eq!(session.emulator.terminal().keyboard_flags(), 1);
    assert_eq!(session.emulator.terminal().modify_other_keys_mode(), 1);

    // The same pane again keeps what it has.
    session.switch_to_pane("%0");
    assert!(!host_bytes().contains("\x1b[>4m"));

    // A replacement process starts with nothing.
    session.switch_to_pane("%1");
    session.handle_event(
        &TmuxNotification::PaneRespawned {
            pane_id: "%0".to_string(),
        },
        &mut dirty,
    );
    let _ = host_bytes();
    session.switch_to_pane("%0");
    assert!(!host_bytes().contains("\x1b[?2048h"));
}

/// The shadow of a resized pane still honors the application's pop, so a
/// later switch does not set flags the application turned off.
#[test]
fn a_pop_after_a_resize_leaves_no_flags_to_restore() {
    let (_rx, mut session) = scripted_passthrough("pt-pop", &[]);
    let mut dirty = StatusDirty(false);
    session.handle_event(&output("%0", b"\x1b[>1u"), &mut dirty);
    session.redraw_at_grid((90, 30), true);
    assert_eq!(session.emulator.terminal().keyboard_flags(), 1);
    session.handle_event(&output("%0", b"\x1b[<u"), &mut dirty);
    assert_eq!(session.emulator.terminal().keyboard_flags(), 0);
}

/// A pane's colors are taken back with the switch away and set again on the
/// return, resizes in between included; a replacement process has none.
#[test]
fn a_panes_colors_leave_and_return_with_it() {
    let (_rx, mut session) = scripted_passthrough("pt-colors", &[]);
    let mut dirty = StatusDirty(false);
    session.handle_event(
        &output("%0", b"\x1b]11;#400000\x07\x1b]4;1;#00ff00\x07"),
        &mut dirty,
    );
    session.redraw_at_grid((90, 30), true);
    let _ = host_bytes();

    session.switch_to_pane("%1");
    let left = host_bytes();
    assert!(left.contains("\x1b]111"), "{left:?}");
    assert!(!left.contains("#400000"), "{left:?}");

    session.switch_to_pane("%0");
    let back = host_bytes();
    let replay = back.find("\x1b[2J").expect("a replay");
    for on in ["\x1b]11;#400000", "\x1b]4;1;#00ff00"] {
        assert!(
            back.rfind(on).is_some_and(|at| at > replay),
            "{on:?} follows the replay: {back:?}"
        );
    }

    session.handle_event(
        &TmuxNotification::PaneRespawned {
            pane_id: "%0".to_string(),
        },
        &mut dirty,
    );
    let _ = host_bytes();
    session.switch_to_pane("%1");
    session.switch_to_pane("%0");
    assert!(!host_bytes().contains("#400000"));
}

/// A pane that reset a color itself leaves nothing to set again.
#[test]
fn a_reset_color_is_not_set_again() {
    let mut term = par_term_emu_core::terminal::Terminal::new(10, 2);
    term.process(b"\x1b]11;#400000\x07\x1b]111\x07\x1b]110\x07\x1b]104\x07\x1b]112\x07");
    assert_eq!(
        String::from_utf8_lossy(&crate::mux::attach::reporting::colors(&term)),
        ""
    );
}

/// A held-dead pane reached by a switch shows its exit and can be respawned.
#[test]
fn a_switch_to_a_held_dead_pane_shows_the_exit_and_respawns() {
    let (rx, mut session) = scripted_passthrough(
        "pt-dead",
        &[
            (
                "list-commands",
                "list-commands\nclient-snapshot v1\nfeatures replay-held-state\n",
            ),
            ("client-snapshot -t @0", "snapshot 1\npane %1 sh"),
            ("pane-info -t %1", "%1 @0 80x24 exited=3"),
        ],
    );
    session.switch_to_pane("%1");
    assert_eq!(session.exited, Some(Some(3)));
    assert!(session.status_line().contains("exited 3"));
    let _ = rx.try_iter().count();
    assert!(!session.route_bytes(&[0x02, b'r']));
    let lines: Vec<String> = rx.try_iter().collect();
    assert!(
        lines.iter().any(|l| l.starts_with("respawn-pane -t %1")),
        "{lines:?}"
    );
}

/// The host terminal reads a temp-file image, and the daemon retains the file
/// for it: the client's shadows, shown and hidden, leave it alone.
#[test]
fn a_shadow_leaves_a_temp_file_image_for_the_host() {
    use base64::Engine as _;
    let (_rx, mut session) = scripted_passthrough("pt-tempimage", &[]);
    let mut dirty = StatusDirty(false);
    let mut lost: Vec<&str> = Vec::new();
    let kept = |session: &mut Session, dirty: &mut StatusDirty, pane: &str, tag: &str| {
        let file = std::env::temp_dir().join(format!(
            "tty-graphics-protocol-{tag}-{}",
            std::process::id()
        ));
        std::fs::write(&file, [0u8; 4]).expect("temp image");
        let path =
            base64::engine::general_purpose::STANDARD.encode(file.to_str().expect("utf-8 path"));
        let image = format!("\x1b_Ga=T,t=t,f=32,s=1,v=1;{path}\x1b\\");
        session.handle_event(&output(pane, image.as_bytes()), dirty);
        let kept = file.exists();
        let _ = std::fs::remove_file(&file);
        kept
    };
    if !kept(&mut session, &mut dirty, "%0", "shown") {
        lost.push("the shown pane");
    }
    session.redraw_at_grid((90, 30), true);
    if !kept(&mut session, &mut dirty, "%0", "redrawn") {
        lost.push("after a redraw");
    }
    session.switch_to_pane("%1");
    if !kept(&mut session, &mut dirty, "%0", "hidden") {
        lost.push("a hidden pane");
    }
    if !kept(&mut session, &mut dirty, "%1", "switched") {
        lost.push("after a switch");
    }
    session.handle_event(
        &TmuxNotification::PaneRespawned {
            pane_id: "%0".to_string(),
        },
        &mut dirty,
    );
    if !kept(&mut session, &mut dirty, "%0", "respawned") {
        lost.push("a respawned hidden pane");
    }
    assert_eq!(lost, Vec::<&str>::new());
}

/// The shadow follows a temp-file image as the host does: the cursor, which
/// the status draw puts the host's back at, ends below it.
#[test]
fn a_shadow_follows_a_temp_file_image_and_keeps_the_file() {
    use base64::Engine as _;
    let (_rx, mut session) = scripted_passthrough("pt-tempcursor", &[]);
    let mut dirty = StatusDirty(false);
    let mut check = |session: &mut Session, tag: &str| {
        let file = std::env::temp_dir().join(format!(
            "tty-graphics-protocol-{tag}-{}",
            std::process::id()
        ));
        std::fs::write(&file, vec![0u8; 10 * 100 * 4]).expect("temp image");
        let path =
            base64::engine::general_purpose::STANDARD.encode(file.to_str().expect("utf-8 path"));
        let image = format!("\x1b[H\x1b_Ga=T,t=t,f=32,s=10,v=100;{path}\x1b\\");
        session.handle_event(&output("%0", image.as_bytes()), &mut dirty);
        let row = session.emulator.terminal().cursor().row;
        let kept = file.exists();
        let _ = std::fs::remove_file(&file);
        assert!(row >= 4, "{tag}: the cursor is at row {row}");
        assert!(kept, "{tag}: the file is gone");
    };
    check(&mut session, "cursor-shown");
    session.redraw_at_grid((90, 30), true);
    check(&mut session, "cursor-redrawn");
}

/// A stop and continue on a held-dead pane leaves its finished process's
/// keyboard reporting off.
#[test]
fn a_continue_on_a_held_dead_pane_leaves_keyboard_reporting_off() {
    let (_rx, mut session) = scripted_passthrough("pt-deadcont", &[]);
    let mut dirty = StatusDirty(false);
    session.handle_event(&output("%0", b"\x1b[>5u\x1b[>4;2m"), &mut dirty);
    session.handle_event(
        &TmuxNotification::PaneExited {
            pane_id: "%0".to_string(),
            exit_code: Some(0),
        },
        &mut dirty,
    );
    let _ = host_bytes();
    session.resume_after_stop();
    let host = host_bytes();
    assert!(!host.contains("\x1b[>5u"), "{host:?}");
    assert!(!host.contains("\x1b[>4;2m"), "{host:?}");
}

const PANE_HOST_STATE: &[u8] =
    b"\x1b]0;PANETITLE\x07\x1b]4;1;#00ff00;200;#010203\x07\x1b]22;wait\x1b\\";
const SET_AGAIN: [&str; 3] = [
    "\x1b]2;PANETITLE\x07",
    "\x1b]4;200;#010203\x07",
    "\x1b]22;wait\x1b\\",
];

fn state_session(tag: &str) -> Session {
    let (_rx, mut session) = scripted_passthrough(tag, &[]);
    session.emulator = render::PaneEmulator::shadow(80, 23);
    let event = TmuxNotification::Output {
        pane_id: "%0".to_string(),
        data: PANE_HOST_STATE.to_vec(),
        generation: None,
    };
    session.handle_event(&event, &mut StatusDirty::dirty());
    session
}

fn set_again(what: &str) {
    let host = HOST_BYTES.with_borrow(|host| String::from_utf8_lossy(host).into_owned());
    for set in SET_AGAIN {
        assert!(host.contains(set), "{what}: {set:?} missing in {host:?}");
    }
}

/// Every return from a stop sets the pane's title, palette and pointer again,
/// with a resize redraw between.
#[test]
fn each_stop_and_fg_sets_the_panes_host_state_again() {
    let mut session = state_session("pt-state-stop");
    for cycle in 1..=3 {
        HOST_BYTES.with_borrow_mut(Vec::clear);
        session.resume_after_stop();
        set_again(&format!("cycle {cycle}"));
        session.redraw_at_grid((80, 24), true);
    }
}

/// So does a switch back to the pane.
#[test]
fn a_switch_back_sets_the_panes_host_state_again() {
    let mut session = state_session("pt-state-switch");
    session.switch_to_pane("%1");
    HOST_BYTES.with_borrow_mut(Vec::clear);
    session.switch_to_pane("%0");
    set_again("switch");
}

/// Resets, queries and split chunks in the record.
#[test]
fn the_host_state_record_follows_resets() {
    let restored = |chunks: &[&[u8]]| {
        let mut modes = reporting::HostModes::default();
        for chunk in chunks {
            modes.feed(chunk);
        }
        String::from_utf8(modes.restore()).expect("utf-8")
    };
    assert_eq!(
        restored(&[b"\x1b]4;20", b"0;red\x1b", b"\\"]),
        "\x1b]4;200;red\x07"
    );
    assert_eq!(restored(&[b"\x1b]4;200;?\x07\x1b]4;3;red\x07"]), "");
    assert_eq!(
        restored(&[b"\x1b]4;20;red;21;blue\x07\x1b]104;20\x07"]),
        "\x1b]4;21;blue\x07"
    );
    assert_eq!(restored(&[b"\x1b]4;20;red\x07\x1b]104\x07"]), "");
    assert_eq!(restored(&[b"\x1b]22;wait\x07\x1b]22;\x07"]), "");
    assert_eq!(restored(&[b"\x1b]4;20;red\x07\x1b]22;wait\x07\x1bc"]), "");
}

/// r3-attach-10: a shrink undone within one poll leaves the size as drawn,
/// and only the signal tells that the host cut its screen.
#[test]
fn a_resize_signal_with_an_unchanged_size_redraws_once() {
    let _flag = lifecycle::RESIZE_TESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (rx, mut session) = scripted_passthrough("pt-winch", &[]);
    lifecycle::take_resize();
    let _ = host_bytes();
    let mut dirty = StatusDirty(false);
    session.follow_host_resize(&mut dirty);
    assert_eq!(host_bytes(), "", "nothing moved");

    lifecycle::raise_resize();
    session.follow_host_resize(&mut dirty);
    session.follow_host_resize(&mut dirty);
    assert_eq!(host_bytes().matches("\x1b[2J").count(), 1, "one repaint");
    assert!(dirty.needs_redraw(), "the status row follows");
    let replays = rx
        .try_iter()
        .filter(|l| l == "refresh-client -t %0")
        .count();
    assert_eq!(replays, 1);
}

/// r3-attach-09: reverse video goes with the pane that set it.
#[test]
fn reverse_video_leaves_with_its_pane_and_returns_with_it() {
    let (_rx, mut session) = scripted_passthrough("pt-decscnm", &[]);
    let mut dirty = StatusDirty(false);
    session.handle_event(&output("%0", b"\x1b[?5h"), &mut dirty);
    let _ = host_bytes();

    session.redraw_at_grid((100, 30), true);
    let resized = host_bytes();
    assert!(
        !resized.contains("\x1b[?5l"),
        "a resize keeps it: {resized:?}"
    );

    session.switch_to_pane("%1");
    let left = host_bytes();
    let replay = left.find("\x1b[2J").expect("a replay");
    assert!(
        left.find("\x1b[?5l").is_some_and(|at| at < replay),
        "%1 is not reversed: {left:?}"
    );
    session.switch_to_pane("%0");
    let back = host_bytes();
    let replay = back.find("\x1b[2J").expect("a replay");
    assert!(
        back.rfind("\x1b[?5h").is_some_and(|at| at > replay),
        "%0 is again: {back:?}"
    );
    session.restore_region();
    let exit = String::from_utf8_lossy(&passthrough_exit_reset(80, false)).into_owned();
    assert!(exit.contains("\x1b[?5l"), "a detach turns it off: {exit:?}");
}

/// Another client kills the window shown here: the view says so, keeps the
/// session while it is listed, and prefix n lands on its active window.
#[test]
fn a_closed_shown_window_shows_the_exit_and_a_window_chord_leaves_it() {
    let (_rx, mut session) = scripted_passthrough(
        "pt-closed",
        &[
            ("pane-info -t %0", "!err"),
            ("list-sessions", "$0: work"),
            ("list-windows -t $0", "@1 * two"),
            ("list-panes -t @1", "%1 0 *"),
        ],
    );
    let closed = TmuxNotification::WindowClose {
        window_id: "@0".to_string(),
    };
    assert!(session.handle_event(&closed, &mut StatusDirty(false)));
    assert_eq!(session.exited, Some(None), "the exit cue");
    session.refresh_status();
    assert_eq!(session.session_id.as_deref(), Some("$0"));
    assert!(!session.route_bytes(&[0x02, b'n']));
    assert_eq!(
        (session.window.as_str(), session.pane.as_str()),
        ("@1", "%1")
    );
}

/// A window's only pane exits by itself: the %window-close that follows keeps
/// the exit code and writes nothing more to the host.
#[test]
fn the_window_close_after_an_exit_keeps_its_code() {
    let (_rx, mut session) = scripted_passthrough("pt-exit3", &[("pane-info -t %0", "!err")]);
    let exited = TmuxNotification::PaneExited {
        pane_id: "%0".to_string(),
        exit_code: Some(3),
    };
    assert!(session.handle_event(&exited, &mut StatusDirty(false)));
    let _ = HOST_BYTES.take();
    let closed = TmuxNotification::WindowClose {
        window_id: "@0".to_string(),
    };
    assert!(session.handle_event(&closed, &mut StatusDirty(false)));
    assert_eq!(session.exited, Some(Some(3)), "the exit cue");
    assert_eq!(HOST_BYTES.take().escape_ascii().to_string(), "");
}

/// The shown pane of a split is killed and the window survives: the layout
/// change moves the view to the window's marked pane.
#[test]
fn a_killed_pane_of_a_split_moves_the_view_to_the_marked_pane() {
    let (_rx, mut session) = scripted_passthrough(
        "pt-split",
        &[("pane-info -t %0", "!err"), ("list-panes -t @0", "%1 0 *")],
    );
    session.layout_changed = true;
    session.follow_pane_size();
    assert_eq!(session.pane, "%1");
}

/// The chord that cycles panes leaves a pane the window no longer lists, even
/// when only one remains.
#[test]
fn prefix_o_leaves_an_unlisted_pane_for_the_only_one_left() {
    let (_rx, mut session) = scripted_passthrough("pt-lone", &[("list-panes -t @0", "%1 0 *")]);
    assert!(!session.route_bytes(&[0x02, b'o']));
    assert_eq!(session.pane, "%1");
}
